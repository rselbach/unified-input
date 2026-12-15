import AppKit
import Combine
import Foundation

struct UpdaterInit: Encodable, Equatable, Sendable {
    let bundlePath: String?
    let version: String
    let build: UInt64
    let parentPID: UInt32
    let osVersion: String
    let packageKind: String?

    enum CodingKeys: String, CodingKey {
        case bundlePath = "bundle_path"
        case version
        case build
        case parentPID = "parent_pid"
        case osVersion = "os_version"
        case packageKind = "package_kind"
    }

    init(
        bundlePath: String?,
        version: String,
        build: UInt64,
        parentPID: UInt32,
        osVersion: String,
        packageKind: String? = nil
    ) {
        self.bundlePath = bundlePath
        self.version = version
        self.build = build
        self.parentPID = parentPID
        self.osVersion = osVersion
        self.packageKind = packageKind
    }

    static func current(bundle: Bundle = .main, processInfo: ProcessInfo = .processInfo) -> UpdaterInit {
        let path = bundle.bundlePath
        let bundlePath = path.hasSuffix(".app") ? path : nil
        let shortVersion = (bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)
            .flatMap { $0.isEmpty ? nil : $0 } ?? "0.0.0"
        let buildNumber = (bundle.object(forInfoDictionaryKey: "CFBundleVersion") as? String)
            .flatMap { UInt64($0) } ?? 0
        let pid = UInt32(max(0, processInfo.processIdentifier))
        let os = processInfo.operatingSystemVersion
        let osVersion = "\(os.majorVersion).\(os.minorVersion).\(os.patchVersion)"
        return UpdaterInit(
            bundlePath: bundlePath,
            version: shortVersion,
            build: buildNumber,
            parentPID: pid,
            osVersion: osVersion,
            packageKind: nil
        )
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(bundlePath, forKey: .bundlePath)
        try container.encode(version, forKey: .version)
        try container.encode(build, forKey: .build)
        try container.encode(parentPID, forKey: .parentPID)
        try container.encode(osVersion, forKey: .osVersion)
        try container.encode(packageKind, forKey: .packageKind)
    }
}

enum UpdaterCommand: Encodable, Equatable, Sendable {
    case check
    case setAutomatic(Bool)
    case restart
    case download

    private enum CodingKeys: String, CodingKey {
        case command
        case automatic
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .check:
            try container.encode("check", forKey: .command)
        case .setAutomatic(let automatic):
            try container.encode("set_automatic", forKey: .command)
            try container.encode(automatic, forKey: .automatic)
        case .restart:
            try container.encode("restart", forKey: .command)
        case .download:
            try container.encode("download", forKey: .command)
        }
    }
}

enum UpdateFailure: Decodable, Equatable, Sendable {
    case check
    case untrusted
    case download
    case verify
    case install
    case relaunch(version: String)
    case requiresNewerOS(version: String, minimumOS: String)

    private enum CodingKeys: String, CodingKey {
        case kind
        case version
        case minimumOS = "minimum_os"
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "check":
            self = .check
        case "untrusted":
            self = .untrusted
        case "download":
            self = .download
        case "verify":
            self = .verify
        case "install":
            self = .install
        case "relaunch":
            self = .relaunch(version: try container.decode(String.self, forKey: .version))
        case "requires_newer_os":
            self = .requiresNewerOS(
                version: try container.decode(String.self, forKey: .version),
                minimumOS: try container.decode(String.self, forKey: .minimumOS)
            )
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind, in: container, debugDescription: "Unknown update failure kind: \(kind)")
        }
    }

    var isActionable: Bool {
        switch self {
        case .install, .relaunch, .requiresNewerOS:
            true
        case .check, .untrusted, .download, .verify:
            false
        }
    }

    var defaultTone: UpdateTone {
        switch self {
        case .untrusted, .verify, .install, .relaunch:
            .warning
        case .check, .download, .requiresNewerOS:
            .secondary
        }
    }

    var fallbackMessage: String {
        switch self {
        case .check:
            "Couldn’t check for updates."
        case .untrusted:
            "Update signature could not be verified."
        case .download:
            "Couldn’t download the update."
        case .verify:
            "Downloaded update could not be verified."
        case .install:
            "Couldn’t install the update."
        case .relaunch(let version):
            "Updated to \(version), but relaunch failed. Reopen Unified Input."
        case .requiresNewerOS(let version, let minimumOS):
            "Unified Input \(version) requires macOS \(minimumOS) or later."
        }
    }
}

enum UpdateStatus: Decodable, Equatable, Sendable {
    case disabled
    case idle
    case checking
    case upToDate
    case downloading(version: String, percent: Int)
    case ready(version: String)
    case installing(version: String)
    case available(version: String)
    case failed(UpdateFailure)

    private enum CodingKeys: String, CodingKey {
        case state
        case version
        case percent
        case failure
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let state = try container.decode(String.self, forKey: .state)
        switch state {
        case "disabled":
            self = .disabled
        case "idle":
            self = .idle
        case "checking":
            self = .checking
        case "up_to_date":
            self = .upToDate
        case "downloading":
            self = .downloading(
                version: try container.decode(String.self, forKey: .version),
                percent: try container.decode(Int.self, forKey: .percent)
            )
        case "ready":
            self = .ready(version: try container.decode(String.self, forKey: .version))
        case "installing":
            self = .installing(version: try container.decode(String.self, forKey: .version))
        case "available":
            self = .available(version: try container.decode(String.self, forKey: .version))
        case "failed":
            self = .failed(try container.decode(UpdateFailure.self, forKey: .failure))
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .state, in: container, debugDescription: "Unknown update status: \(state)")
        }
    }
}

enum UpdateAction: String, Decodable, Equatable, Sendable {
    case check
    case restart
    case download
}

struct UpdateControl: Decodable, Equatable, Sendable {
    let title: String
    let enabled: Bool
    let action: UpdateAction

    static let disabled = UpdateControl(title: "Check for Updates…", enabled: false, action: .check)
}

enum UpdateTone: String, Decodable, Equatable, Sendable {
    case secondary
    case warning
}

struct UpdateCaption: Decodable, Equatable, Sendable {
    let text: String
    let tone: UpdateTone
}

struct UpdateSnapshot: Decodable, Equatable, Sendable {
    let status: UpdateStatus
    let control: UpdateControl
    let caption: UpdateCaption?
    let automatic: Bool
    let lastCheck: UInt64?
    let notesURL: String?

    enum CodingKeys: String, CodingKey {
        case status
        case control
        case caption
        case automatic
        case lastCheck = "last_check"
        case notesURL = "notes_url"
    }
}

enum UpdaterEvent: Decodable, Equatable, Sendable {
    case snapshot(UpdateSnapshot)
    case openURL(String)
    case terminate
    case restartResult(applied: Bool)
    case error(String)

    private enum CodingKeys: String, CodingKey {
        case event
        case url
        case applied
        case message
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let event = try container.decode(String.self, forKey: .event)
        switch event {
        case "snapshot":
            self = .snapshot(try UpdateSnapshot(from: decoder))
        case "open_url":
            self = .openURL(try container.decode(String.self, forKey: .url))
        case "terminate":
            self = .terminate
        case "restart_result":
            self = .restartResult(applied: try container.decode(Bool.self, forKey: .applied))
        case "error":
            self = .error(try container.decode(String.self, forKey: .message))
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .event, in: container, debugDescription: "Unknown updater event: \(event)")
        }
    }
}

private final class LineWriter: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.rselbach.UnifiedInput.updater.stdin")
    private let handle: FileHandle
    private var closed = false

    init(handle: FileHandle) {
        self.handle = handle
    }

    func writeLine(_ data: Data) {
        queue.async { [self] in
            guard !closed else { return }
            var line = data
            line.append(10)
            do {
                try handle.write(contentsOf: line)
            } catch {
                closed = true
                try? handle.close()
            }
        }
    }

    func closeSync() {
        queue.sync { [self] in
            guard !closed else { return }
            closed = true
            try? handle.close()
        }
    }
}

// Persistent client for `unified-input --updater`, completely independent from Model's `--app` helper.
@MainActor
final class UpdateModel: ObservableObject {
    @Published private(set) var status: UpdateStatus = .disabled
    @Published private(set) var control: UpdateControl = .disabled
    @Published private(set) var caption: UpdateCaption?
    @Published private(set) var automatic = true
    @Published private(set) var lastCheck: UInt64?
    @Published private(set) var notesURL: URL?
    @Published private(set) var restarting = false
    @Published private(set) var needsAttention = false
    @Published private(set) var errorMessage: String?
    @Published var showManualFeedback = false

    let currentVersion: String

    private let executableURL: URL?
    private let arguments: [String]
    private let environment: [String: String]?
    private let initPayload: UpdaterInit
    private let prepareRestart: @MainActor () async -> Void
    private let openURL: @MainActor (URL) -> Void
    private let terminate: @MainActor () -> Void

    private var process: Process?
    private var writer: LineWriter?
    private var readerTask: Task<Void, Never>?
    private var restartTask: Task<Void, Never>?

    init(
        executableURL: URL? = nil,
        arguments: [String] = ["--updater"],
        environment: [String: String]? = nil,
        initPayload: UpdaterInit = .current(),
        prepareRestart: @escaping @MainActor () async -> Void = {},
        openURL: @escaping @MainActor (URL) -> Void = { NSWorkspace.shared.open($0) },
        terminate: @escaping @MainActor () -> Void = { NSApp.terminate(nil) }
    ) {
        self.executableURL =
            executableURL
            ?? Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("unified-input")
        self.arguments = arguments
        self.environment = environment
        self.initPayload = initPayload
        self.currentVersion = initPayload.version
        self.prepareRestart = prepareRestart
        self.openURL = openURL
        self.terminate = terminate
    }

    var isDisabled: Bool {
        status == .disabled
    }

    var attentionLabel: String? {
        switch status {
        case .ready: "Update ready"
        case .available: "Update available"
        default: nil
        }
    }

    var showsCard: Bool {
        if errorMessage != nil { return true }
        switch status {
        case .disabled, .idle:
            return false
        case .checking, .upToDate:
            return showManualFeedback
        case .downloading, .ready, .installing, .available:
            return true
        case .failed(let failure):
            return showManualFeedback || failure.isActionable
        }
    }

    static func validatedHTTPSURL(_ raw: String?) -> URL? {
        guard let raw, let url = URL(string: raw),
            url.scheme?.lowercased() == "https",
            let host = url.host, !host.isEmpty
        else { return nil }
        return url
    }

    func start() {
        guard process == nil, let executableURL else { return }
        let child = Process()
        let input = Pipe()
        let output = Pipe()
        child.executableURL = executableURL
        child.arguments = arguments
        child.environment = environment ?? Helper.processEnvironment()
        child.standardInput = input
        child.standardOutput = output

        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        guard let initData = try? encoder.encode(initPayload) else { return }
        do {
            try child.run()
        } catch {
            try? input.fileHandleForWriting.close()
            try? output.fileHandleForReading.close()
            return
        }

        let lineWriter = LineWriter(handle: input.fileHandleForWriting)
        lineWriter.writeLine(initData)
        process = child
        writer = lineWriter

        let readHandle = output.fileHandleForReading
        readerTask = Task { [weak self] in
            let decoder = JSONDecoder()
            for await line in Self.lines(readHandle) {
                guard let self, !Task.isCancelled else { break }
                if line.isEmpty { continue }
                do {
                    let event = try decoder.decode(UpdaterEvent.self, from: line)
                    handle(event)
                } catch {
                    errorMessage = "Received an invalid updater response."
                }
            }
            await Task.detached { child.waitUntilExit() }.value
            guard let self else { return }
            if self.process === child {
                self.process = nil
                self.writer = nil
                self.restarting = false
            }
        }
    }

    func checkForUpdates() {
        guard !isDisabled else { return }
        errorMessage = nil
        showManualFeedback = true
        send(.check)
    }

    func setAutomatic(_ enabled: Bool) {
        guard !isDisabled else { return }
        automatic = enabled
        send(.setAutomatic(enabled))
    }

    func downloadUpdate() {
        guard !isDisabled else { return }
        errorMessage = nil
        showManualFeedback = true
        send(.download)
    }

    func restartToUpdate() {
        guard !restarting, !isDisabled else { return }
        guard writer != nil else {
            showManualFeedback = true
            errorMessage = "The updater is not running. Quit and reopen Unified Input to try again."
            return
        }
        errorMessage = nil
        restarting = true
        restartTask?.cancel()
        restartTask = Task { [weak self] in
            guard let self else { return }
            await prepareRestart()
            guard !Task.isCancelled else {
                restarting = false
                return
            }
            if !send(.restart) {
                restarting = false
                showManualFeedback = true
                errorMessage = "The updater stopped unexpectedly. Quit and reopen Unified Input to try again."
            }
        }
    }

    func performControlAction() {
        guard control.enabled else { return }
        switch control.action {
        case .check:
            checkForUpdates()
        case .restart:
            restartToUpdate()
        case .download:
            downloadUpdate()
        }
    }

    func openReleaseNotes() {
        guard let notesURL else { return }
        openURL(notesURL)
    }

    func clearManualFeedback() {
        showManualFeedback = false
        errorMessage = nil
    }

    func shutdown() {
        restartTask?.cancel()
        restartTask = nil
        writer?.closeSync()
        writer = nil
        readerTask?.cancel()
        readerTask = nil
        if let child = process {
            process = nil
            if child.isRunning {
                let deadline = Date.now.addingTimeInterval(0.5)
                while child.isRunning && Date.now < deadline {
                    Thread.sleep(forTimeInterval: 0.01)
                }
                if child.isRunning { child.terminate() }
            }
        }
    }

    func handle(_ event: UpdaterEvent) {
        switch event {
        case .snapshot(let snapshot):
            apply(snapshot)
        case .openURL(let raw):
            if let url = Self.validatedHTTPSURL(raw) {
                openURL(url)
            }
        case .terminate:
            writer?.closeSync()
            writer = nil
            terminate()
        case .restartResult(let applied):
            if !applied {
                restarting = false
                showManualFeedback = true
            }
        case .error(let message):
            errorMessage = message
            if case .installing = status {
                // Keep restarting flag while install transition is still active.
            } else {
                restarting = false
            }
        }
    }

    private func apply(_ snapshot: UpdateSnapshot) {
        errorMessage = nil
        // Update status before needsAttention so Combine observers reading attentionLabel
        // during $needsAttention's willSet publication observe the new status.
        status = snapshot.status
        control = snapshot.control
        caption = snapshot.caption
        automatic = snapshot.automatic
        lastCheck = snapshot.lastCheck
        notesURL = Self.validatedHTTPSURL(snapshot.notesURL)

        let attention: Bool
        switch snapshot.status {
        case .ready, .available:
            attention = true
        default:
            attention = false
        }
        if needsAttention != attention || attention {
            needsAttention = attention
        }
    }

    @discardableResult
    private func send(_ command: UpdaterCommand) -> Bool {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        guard let writer, let data = try? encoder.encode(command) else { return false }
        writer.writeLine(data)
        return true
    }

    private nonisolated static func lines(_ handle: FileHandle) -> AsyncStream<Data> {
        AsyncStream { stream in
            DispatchQueue.global().async {
                var pending = Data()
                while true {
                    let chunk = handle.availableData
                    if chunk.isEmpty { break }
                    pending.append(chunk)
                    while let end = pending.firstIndex(of: 10) {
                        stream.yield(Data(pending[..<end]))
                        pending.removeSubrange(...end)
                    }
                }
                if !pending.isEmpty {
                    stream.yield(pending)
                }
                stream.finish()
            }
        }
    }
}
