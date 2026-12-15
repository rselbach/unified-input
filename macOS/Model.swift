import AppKit
import SwiftUI

enum Side: String, Codable, CaseIterable {
    case left = "Left"
    case right = "Right"
    case top = "Top"
    case bottom = "Bottom"

    var stacked: Bool { self == .top || self == .bottom }
    var reversed: Bool { self == .left || self == .top }
    var label: String { self == .top ? "Above" : self == .bottom ? "Below" : rawValue }
    var opposite: Side {
        switch self {
        case .left: .right
        case .right: .left
        case .top: .bottom
        case .bottom: .top
        }
    }
}

// Match the helper's serde representation. An absent offset means full-edge scaling.
struct Offset: Codable, Equatable {
    var percent: Int?
    var pixels: Int?
    enum CodingKeys: String, CodingKey {
        case percent = "Percent"
        case pixels = "Pixels"
    }

    func distance(_ extent: CGFloat) -> CGFloat {
        if let pixels { return CGFloat(pixels) }
        return CGFloat(Int(extent) * (percent ?? 0) / 100)
    }
}

struct Position: Codable, Equatable {
    var side: Side
    var offset: Offset?
    var monitors: [UInt32]?
    var proportional: Bool

    init(side: Side, offset: Offset? = nil, monitors: [UInt32]? = nil) {
        self.side = side
        self.offset = offset
        self.monitors = monitors
        proportional = offset == nil
    }

    mutating func useFullEdge(_ full: Bool) {
        proportional = full
        if !full && offset == nil { offset = Offset(percent: 0) }
        if full && (offset?.percent == 0 || offset?.pixels == 0) { offset = nil }
    }
}

struct Layout: Decodable, Equatable {
    var paired: Side
    var position: Position?
    var revision: UInt64 = 0
    var mirrored = false
    var effective: Position { position ?? Position(side: paired) }
}

struct Screen: Decodable {
    let x, y, width, height: CGFloat
    var size: CGSize { CGSize(width: width, height: height) }
}

struct Monitor: Decodable, Identifiable {
    let id: UInt32
    let bounds: Screen
    var rect: CGRect { CGRect(x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height) }

    static func normalized(_ monitors: [Monitor], in desktop: Screen) -> [Monitor] {
        monitors.map { m in
            Monitor(
                id: m.id,
                bounds: Screen(
                    x: m.bounds.x - desktop.x, y: m.bounds.y - desktop.y,
                    width: m.bounds.width, height: m.bounds.height))
        }
    }

    func exposed(_ side: Side, among screens: [Monitor]) -> Bool {
        var strip = rect
        switch side {
        case .left:
            strip.origin.x -= 1
            strip.size.width = 1
        case .right:
            strip.origin.x = rect.maxX
            strip.size.width = 1
        case .top:
            strip.origin.y -= 1
            strip.size.height = 1
        case .bottom:
            strip.origin.y = rect.maxY
            strip.size.height = 1
        }
        return !screens.contains { !$0.rect.intersection(strip).isEmpty }
    }
}

struct Displays {
    var local: CGSize
    var remote: CGSize
    var other: Layout?
    var monitors: [Monitor] = []
    var remoteMonitors: [Monitor] = []
    var legacy = false

    func position(_ layout: Layout) -> Position {
        let saved = layout.position
        let mirrored = legacy ? other?.position : (layout.mirrored ? saved : nil)
        guard let override = mirrored else {
            if legacy && (layout.mirrored || saved?.monitors != nil) { return Position(side: layout.paired) }
            return layout.effective
        }
        var result = Position(
            side: override.side.opposite, monitors: override.monitors.map { Array($0.reversed()) })
        let extent = lengths(result).1
        result.proportional = override.proportional
        result.offset = override.offset.map { Offset(pixels: -Int($0.distance(extent))) }
        return result
    }

    func anchors(_ position: Position) -> (CGRect, CGRect)? {
        guard let ids = position.monitors else {
            return (CGRect(origin: .zero, size: local), CGRect(origin: .zero, size: remote))
        }
        guard ids.count == 2, let a = monitors.first(where: { $0.id == ids[0] }),
            let b = remoteMonitors.first(where: { $0.id == ids[1] }),
            a.exposed(position.side, among: monitors), b.exposed(position.side.opposite, among: remoteMonitors)
        else { return nil }
        return (a.rect, b.rect)
    }

    func lengths(_ position: Position) -> (CGFloat, CGFloat) {
        let (a, b) =
            anchors(position) ?? (CGRect(origin: .zero, size: local), CGRect(origin: .zero, size: remote))
        return position.side.stacked ? (a.width, b.width) : (a.height, b.height)
    }

    func overlaps(_ position: Position) -> Bool {
        guard anchors(position) != nil else { return false }
        if position.proportional { return true }
        let (a, b) = lengths(position)
        let shift = position.offset?.distance(a) ?? 0
        return a > 0 && b > 0 && shift < a && shift > -b
    }
}

struct Request: Encodable {
    enum Command: String, Encodable { case status, share, invite, join, position }
    let command: Command
    var side: Side?
    var code: String?
    var position: Position?
}

struct Reply: Decodable {
    var error, code: String?
    var layout, peer: Layout?
    var local, remote: Screen?
    var monitors, remoteMonitors: [Monitor]?
    var waiting, legacy: Bool?
}

struct Failure: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

// Only the bundled child receives the invitation code. Keep stdin open until cancellation.
@MainActor
final class Helper {
    private let input = Pipe()
    private let process = Process()

    func stop() { try? input.fileHandleForWriting.close() }

    func terminate() {
        stop()
        if process.isRunning { process.terminate() }
    }

    func forceKill() {
        stop()
        let pid = process.processIdentifier
        if process.isRunning, pid > 0 { kill(pid, SIGKILL) }
    }

    static func processEnvironment() -> [String: String] {
        var environment = ProcessInfo.processInfo.environment
        // Finder normally omits XDG_CONFIG_HOME. Prefer an existing native identity.
        let home = FileManager.default.homeDirectoryForCurrentUser
        let config = home.appendingPathComponent(".config")
        if environment["XDG_CONFIG_HOME"]?.isEmpty != false,
            !FileManager.default.fileExists(
                atPath: home.appendingPathComponent("Library/Application Support/unified-input/identity").path),
            FileManager.default.fileExists(atPath: config.appendingPathComponent("unified-input/identity").path)
        {
            environment["XDG_CONFIG_HOME"] = config.path
        }
        return environment
    }

    // Read each pipe independently. A long-lived waiting connection must not
    // block a different child's short response on Foundation's file I/O queue.
    private func lines(_ handle: FileHandle) -> AsyncStream<Data> {
        AsyncStream { stream in
            DispatchQueue.global().async {
                var pending = Data()
                while true {
                    let chunk = handle.availableData
                    if chunk.isEmpty { break }
                    pending.append(chunk)
                    while let end = pending.firstIndex(of: 10) {
                        stream.yield(pending[..<end])
                        pending.removeSubrange(...end)
                    }
                }
                stream.finish()
            }
        }
    }

    func run(_ request: Request, receive: (Reply) -> Void) async throws {
        let output = Pipe()
        process.executableURL = Bundle.main.executableURL!.deletingLastPathComponent()
            .appendingPathComponent("unified-input")
        process.arguments = ["--app"]
        process.standardInput = input
        process.standardOutput = output
        process.environment = Self.processEnvironment()

        let data = try JSONEncoder().encode(request) + Data([10])
        try process.run()
        defer { stop() }
        var failure: Error?
        do {
            try input.fileHandleForWriting.write(contentsOf: data)
            for await line in lines(output.fileHandleForReading) {
                let event = try JSONDecoder().decode(Reply.self, from: line)
                if let message = event.error { failure = Failure(message: message) } else { receive(event) }
            }
        } catch {
            failure = error
            stop()
        }
        // Reap before issuing the next operation so the CLI instance lock has been released.
        await Task.detached { [process] in process.waitUntilExit() }.value
        if let failure { throw failure }
        if process.terminationStatus != 0 {
            throw Failure(message: "Unified Input stopped unexpectedly.")
        }
    }
}

@MainActor
final class Model: ObservableObject {
    let hasAccess: () -> Bool
    var showAccessSetup: (_ startSharing: Bool) -> Void = { _ in }
    @Published var layout: Layout?
    @Published var sharing = false
    @Published var connected = false
    @Published var busy = false
    @Published var error: String?
    @Published var invitation: String?
    @Published var paired = false
    @Published var pairing = false
    @Published var displays: Displays
    private var helper: Helper?
    private var operation: Task<Void, Never>?
    private var resume = false

    init(hasAccess: @escaping () -> Bool = { InputAccess.isAccessibilityTrustedForAllApps() }) {
        self.hasAccess = hasAccess
        let screens = NSScreen.screens
        let bounds = screens.reduce(NSRect.null) { $0.union($1.frame) }
        let size = bounds.isEmpty ? CGSize(width: 1440, height: 900) : bounds.size
        let monitors = screens.compactMap { screen -> Monitor? in
            guard let id = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? UInt32 else {
                return nil
            }
            let r = screen.frame
            return Monitor(
                id: id,
                bounds: Screen(
                    x: r.minX - bounds.minX, y: bounds.maxY - r.maxY, width: r.width, height: r.height))
        }
        displays = Displays(local: size, remote: size, monitors: monitors)
    }

    var status: String {
        if layout == nil { return "No computer paired" }
        if !sharing { return "Sharing off" }
        if !connected { return "Waiting for computer…" }
        return issue == nil ? "Connected" : "Pointer sharing paused"
    }

    var issue: String? {
        guard connected, let layout else { return nil }
        if displays.legacy && displays.other?.position != nil && layout.position?.monitors == nil
            && !layout.mirrored && layout.position != nil
        {
            return "Both computers set a position. Reset one to its pairing."
        }
        if displays.anchors(displays.position(layout)) == nil {
            return "A selected edge is unavailable. Choose displays in Arrange Displays."
        }
        if !displays.overlaps(displays.position(layout)) {
            return "The displays don’t overlap. Adjust their position."
        }
        return nil
    }

    @discardableResult
    func checkAccess(startSharing: Bool = false) -> Bool {
        guard hasAccess() else {
            showAccessSetup(startSharing)
            return false
        }
        return true
    }

    func refresh() {
        guard !sharing, !busy, !pairing else { return }
        submit(Request(command: .status))
    }

    func toggle() {
        if sharing {
            submit(nil)
        } else if layout != nil, checkAccess(startSharing: true) {
            submit(Request(command: .share))
        }
    }

    func arrange(_ position: Position?) {
        guard let layout, layout.mirrored || position != layout.position else { return }
        resume = sharing
        submit(Request(command: .position, position: position))
    }

    func pair(_ request: Request) {
        guard checkAccess() else { return }
        resume = sharing
        pairing = true
        submit(request)
    }

    func closePairing() {
        if pairing { submit(nil) }
        paired = false
        invitation = nil
    }

    func shutdown() {
        resume = false
        operation?.cancel()
        helper?.stop()
    }

    // Cancel sharing/pairing, close the --app helper stdin, and wait for it to
    // exit (releasing CGEventTap, cursor state, and unified-input.lock) before
    // the updater swaps the app bundle and relaunches.
    func stopForUpdate() async {
        resume = false
        let current = operation
        let child = helper
        current?.cancel()
        child?.stop()
        if let current {
            let reaper = Task {
                try? await Task.sleep(for: .seconds(3))
                guard !Task.isCancelled else { return }
                child?.terminate()
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled else { return }
                child?.forceKill()
            }
            await current.value
            reaper.cancel()
        }
        helper = nil
        operation = nil
        busy = false
        sharing = false
        connected = false
        pairing = false
        invitation = nil
        paired = false
    }

    private func submit(_ request: Request?) {
        let previous = operation
        previous?.cancel()
        helper?.stop()
        busy = true
        if request?.command != .status { error = nil }
        sharing = request?.command == .share
        connected = false
        invitation = nil
        operation = Task {
            await previous?.value
            guard !Task.isCancelled else { return }
            if let request {
                let child = Helper()
                helper = child
                do {
                    try await child.run(request) { event in
                        guard !Task.isCancelled else { return }
                        if request.command == .status || event.layout != nil {
                            if event.layout != layout { displays.other = nil }
                            layout = event.layout
                        }
                        if let code = event.code { invitation = code }
                        if event.waiting == true {
                            busy = false
                            connected = false
                        }
                        if let local = event.local, let remote = event.remote {
                            guard local.width > 0 && local.height > 0 else {
                                connected = false
                                return
                            }
                            displays = Displays(
                                local: local.size, remote: remote.size, other: event.peer,
                                monitors: Monitor.normalized(event.monitors ?? [], in: local),
                                remoteMonitors: Monitor.normalized(event.remoteMonitors ?? [], in: remote),
                                legacy: event.legacy == true)
                            busy = false
                            connected = true
                        }
                    }
                    if pairing && !Task.isCancelled {
                        displays.other = nil
                        displays.remote = displays.local
                        displays.remoteMonitors = []
                        displays.legacy = false
                        paired = true
                        resume = false
                    }
                } catch {
                    if !Task.isCancelled {
                        if request.command == .status { layout = nil }
                        self.error = error.localizedDescription
                    }
                }
            }
            guard !Task.isCancelled else { return }
            helper = nil
            operation = nil
            busy = false
            sharing = false
            connected = false
            pairing = false
            invitation = nil
            if resume {
                resume = false
                let message = error
                toggle()
                error = message
            }
        }
    }
}
