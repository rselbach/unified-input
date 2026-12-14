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
}

struct Layout: Decodable, Equatable {
    var paired: Side
    var position: Position?
    var effective: Position { position ?? Position(side: paired) }
}

struct Screen: Decodable {
    let width, height: CGFloat
    var size: CGSize { CGSize(width: width, height: height) }
}

struct Displays {
    var local: CGSize
    var remote: CGSize
    var other: Layout?

    var remoteOverride: Bool { other?.position != nil }
    func position(_ layout: Layout) -> Position {
        guard layout.position == nil, let override = other?.position else { return layout.effective }
        let extent = override.side.stacked ? remote.width : remote.height
        return Position(
            side: override.side.opposite,
            offset: override.offset.map { Offset(pixels: -Int($0.distance(extent))) })
    }

    func lengths(_ side: Side) -> (CGFloat, CGFloat) {
        side.stacked ? (local.width, remote.width) : (local.height, remote.height)
    }

    func overlaps(_ position: Position) -> Bool {
        let (a, b) = lengths(position.side)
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
    var waiting: Bool?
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
        process.environment = environment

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
    var showAccessSetup: () -> Void = {}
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

    init(hasAccess: @escaping () -> Bool = { InputAccess.check() }) {
        self.hasAccess = hasAccess
        let bounds = NSScreen.screens.reduce(NSRect.null) { $0.union($1.frame) }
        let size = bounds.isEmpty ? CGSize(width: 1440, height: 900) : bounds.size
        displays = Displays(local: size, remote: size)
    }

    var status: String {
        if layout == nil { return "No computer paired" }
        if !sharing { return "Sharing off" }
        if !connected { return "Waiting for computer…" }
        return issue == nil ? "Connected" : "Pointer sharing paused"
    }

    var issue: String? {
        guard connected, let layout else { return nil }
        if displays.remoteOverride && layout.position != nil {
            return "Both computers set a position. Reset one to its pairing."
        }
        if !displays.overlaps(displays.position(layout)) {
            return "The displays don’t overlap. Adjust their position."
        }
        return nil
    }

    @discardableResult
    func checkAccess() -> Bool {
        guard hasAccess() else {
            showAccessSetup()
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
        } else if layout != nil, checkAccess() {
            submit(Request(command: .share))
        }
    }

    func arrange(_ position: Position?) {
        guard position != layout?.position else { return }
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
                            displays = Displays(local: local.size, remote: remote.size, other: event.peer)
                            busy = false
                            connected = true
                        }
                    }
                    if pairing && !Task.isCancelled {
                        displays.other = nil
                        displays.remote = displays.local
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
