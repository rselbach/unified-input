import AppKit
import SwiftUI

extension Checks {
    static func updaterChecks() async throws {
        try updaterEncodingAndDecoding()
        updaterURLValidation()
        updaterDirectStateTransitions()
        try await updaterSubprocessLifecycle()
        try await updaterRealRustBinaryHandshake()
        updaterMenuLayoutChecks()
        print("Updater protocol, state transitions, subprocess handoff and layout checks passed.")
    }

    private static func updaterEncodingAndDecoding() throws {
        let encoder = JSONEncoder()
        let decoder = JSONDecoder()

        let initPayload = UpdaterInit(
            bundlePath: "/Applications/Unified Input.app",
            version: "0.1.0",
            build: 42,
            parentPID: 12345,
            osVersion: "15.4.0",
            packageKind: nil
        )
        let initJSON = try JSONSerialization.jsonObject(with: try encoder.encode(initPayload)) as? [String: Any]
        precondition(initJSON?["bundle_path"] as? String == "/Applications/Unified Input.app")
        precondition(initJSON?["version"] as? String == "0.1.0")
        precondition((initJSON?["build"] as? NSNumber)?.uint64Value == 42)
        precondition((initJSON?["parent_pid"] as? NSNumber)?.uint32Value == 12345)
        precondition(initJSON?["os_version"] as? String == "15.4.0")
        precondition(initJSON?["package_kind"] is NSNull)

        for (command, expectedCommand, expectedAutomatic): (UpdaterCommand, String, Bool?) in [
            (.check, "check", nil),
            (.setAutomatic(true), "set_automatic", true),
            (.setAutomatic(false), "set_automatic", false),
            (.restart, "restart", nil),
            (.download, "download", nil),
        ] {
            let object = try JSONSerialization.jsonObject(with: try encoder.encode(command)) as? [String: Any]
            precondition(object?["command"] as? String == expectedCommand)
            precondition(object?["automatic"] as? Bool == expectedAutomatic)
        }

        let statusCases: [(String, UpdateStatus)] = [
            (#"{"state":"disabled"}"#, .disabled),
            (#"{"state":"idle"}"#, .idle),
            (#"{"state":"checking"}"#, .checking),
            (#"{"state":"up_to_date"}"#, .upToDate),
            (#"{"state":"downloading","version":"0.2.0","percent":42}"#, .downloading(version: "0.2.0", percent: 42)),
            (#"{"state":"ready","version":"0.2.0"}"#, .ready(version: "0.2.0")),
            (#"{"state":"installing","version":"0.2.0"}"#, .installing(version: "0.2.0")),
            (#"{"state":"available","version":"0.2.0"}"#, .available(version: "0.2.0")),
            (#"{"state":"failed","failure":{"kind":"check"}}"#, .failed(.check)),
            (#"{"state":"failed","failure":{"kind":"untrusted","version":null,"minimum_os":null}}"#, .failed(.untrusted)),
            (#"{"state":"failed","failure":{"kind":"download"}}"#, .failed(.download)),
            (#"{"state":"failed","failure":{"kind":"verify"}}"#, .failed(.verify)),
            (#"{"state":"failed","failure":{"kind":"install"}}"#, .failed(.install)),
            (#"{"state":"failed","failure":{"kind":"relaunch","version":"0.2.0"}}"#, .failed(.relaunch(version: "0.2.0"))),
            (
                #"{"state":"failed","failure":{"kind":"requires_newer_os","version":"0.3.0","minimum_os":"16.0"}}"#,
                .failed(.requiresNewerOS(version: "0.3.0", minimumOS: "16.0"))
            ),
        ]
        for (raw, expected) in statusCases {
            let decoded = try decoder.decode(UpdateStatus.self, from: Data(raw.utf8))
            precondition(decoded == expected, "Expected \(expected), got \(decoded)")
        }

        let snapshotJSON = """
            {"event":"snapshot","status":{"state":"ready","version":"0.2.0"},\
            "control":{"title":"Restart to Update","enabled":true,"action":"restart"},\
            "caption":{"text":"Ready to install Greendale edition.","tone":"warning"},\
            "automatic":false,"last_check":1734200000,\
            "notes_url":"https://github.com/rselbach/unified-input/releases/tag/v0.2.0"}
            """
        let snapshotEvent = try decoder.decode(UpdaterEvent.self, from: Data(snapshotJSON.utf8))
        precondition(
            snapshotEvent
                == .snapshot(
                    UpdateSnapshot(
                        status: .ready(version: "0.2.0"),
                        control: UpdateControl(title: "Restart to Update", enabled: true, action: .restart),
                        caption: UpdateCaption(text: "Ready to install Greendale edition.", tone: .warning),
                        automatic: false,
                        lastCheck: 1_734_200_000,
                        notesURL: "https://github.com/rselbach/unified-input/releases/tag/v0.2.0"
                    )))

        let downloadControlJSON = """
            {"event":"snapshot","status":{"state":"available","version":"0.2.0"},\
            "control":{"title":"Download 0.2.0…","enabled":true,"action":"download"},\
            "caption":{"text":"Read-only volume.","tone":"secondary"},\
            "automatic":true,"last_check":null,"notes_url":null}
            """
        let downloadEvent = try decoder.decode(UpdaterEvent.self, from: Data(downloadControlJSON.utf8))
        precondition(
            downloadEvent
                == .snapshot(
                    UpdateSnapshot(
                        status: .available(version: "0.2.0"),
                        control: UpdateControl(title: "Download 0.2.0…", enabled: true, action: .download),
                        caption: UpdateCaption(text: "Read-only volume.", tone: .secondary),
                        automatic: true,
                        lastCheck: nil,
                        notesURL: nil
                    )))

        let eventCases: [(String, UpdaterEvent)] = [
            (
                #"{"event":"open_url","url":"https://github.com/rselbach/unified-input"}"#,
                .openURL("https://github.com/rselbach/unified-input")
            ),
            (#"{"event":"terminate"}"#, .terminate),
            (#"{"event":"restart_result","applied":true}"#, .restartResult(applied: true)),
            (#"{"event":"restart_result","applied":false}"#, .restartResult(applied: false)),
            (#"{"event":"error","message":"Study room B unavailable"}"#, .error("Study room B unavailable")),
        ]
        for (raw, expected) in eventCases {
            let decoded = try decoder.decode(UpdaterEvent.self, from: Data(raw.utf8))
            precondition(decoded == expected, "Expected \(expected), got \(decoded)")
        }

        for invalid in [
            #"{"state":"bogus"}"#,
            #"{"state":"failed","failure":{"kind":"bogus"}}"#,
        ] {
            var failed = false
            do { _ = try decoder.decode(UpdateStatus.self, from: Data(invalid.utf8)) } catch { failed = true }
            precondition(failed)
        }
    }

    private static func updaterURLValidation() {
        precondition(UpdateModel.validatedHTTPSURL("https://github.com/rselbach/unified-input/releases") != nil)
        precondition(UpdateModel.validatedHTTPSURL("http://github.com/rselbach/unified-input") == nil)
        precondition(UpdateModel.validatedHTTPSURL("file:///Applications/Unified%20Input.app") == nil)
        precondition(UpdateModel.validatedHTTPSURL("javascript:alert(1)") == nil)
        precondition(UpdateModel.validatedHTTPSURL("https://") == nil)
        precondition(UpdateModel.validatedHTTPSURL(nil) == nil)
    }

    private static func updaterDirectStateTransitions() {
        var opened: [URL] = []
        var terminated = 0
        let updater = UpdateModel(
            initPayload: UpdaterInit(
                bundlePath: "/Applications/Unified Input.app",
                version: "0.1.0",
                build: 7,
                parentPID: 999,
                osVersion: "15.4.0"
            ),
            openURL: { opened.append($0) },
            terminate: { terminated += 1 }
        )

        precondition(updater.currentVersion == "0.1.0")
        precondition(updater.isDisabled && !updater.showsCard && !updater.needsAttention)

        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .idle,
                    control: UpdateControl(title: "Check for Updates…", enabled: true, action: .check),
                    caption: nil,
                    automatic: true,
                    lastCheck: nil,
                    notesURL: nil
                )))
        precondition(!updater.isDisabled && !updater.showsCard && !updater.needsAttention)

        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .checking,
                    control: UpdateControl(title: "Checking for Updates…", enabled: false, action: .check),
                    caption: nil,
                    automatic: true,
                    lastCheck: nil,
                    notesURL: nil
                )))
        // Silent background checks should not show the card until user manually triggers a check.
        precondition(!updater.showsCard)
        updater.showManualFeedback = true
        precondition(updater.showsCard)

        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .upToDate,
                    control: UpdateControl(title: "Check for Updates…", enabled: true, action: .check),
                    caption: UpdateCaption(text: "Up to date.", tone: .secondary),
                    automatic: true,
                    lastCheck: 1_734_200_100,
                    notesURL: nil
                )))
        precondition(updater.showsCard)
        updater.clearManualFeedback()
        precondition(!updater.showManualFeedback && !updater.showsCard)

        // Background non-actionable check failure stays hidden unless user checked manually.
        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .failed(.check),
                    control: UpdateControl(title: "Check for Updates…", enabled: true, action: .check),
                    caption: UpdateCaption(text: "Offline", tone: .secondary),
                    automatic: true,
                    lastCheck: nil,
                    notesURL: nil
                )))
        precondition(!updater.showsCard)
        updater.showManualFeedback = true
        precondition(updater.showsCard)
        updater.clearManualFeedback()

        // Actionable failures (requires_newer_os, relaunch, install) remain visible without manual feedback.
        for failure: UpdateFailure in [
            .requiresNewerOS(version: "0.3.0", minimumOS: "16.0"),
            .relaunch(version: "0.2.0"),
            .install,
        ] {
            updater.handle(
                .snapshot(
                    UpdateSnapshot(
                        status: .failed(failure),
                        control: UpdateControl(title: "Check for Updates…", enabled: true, action: .check),
                        caption: nil,
                        automatic: true,
                        lastCheck: nil,
                        notesURL: "https://github.com/rselbach/unified-input/releases/tag/v0.3.0"
                    )))
            precondition(updater.showsCard && !updater.needsAttention)
        }

        // Open URL only dispatches valid HTTPS URLs.
        updater.handle(.openURL("http://insecure.example.com/update.zip"))
        updater.handle(.openURL("https://github.com/rselbach/unified-input/releases/download/v0.2.0/UnifiedInput.zip"))
        precondition(opened.count == 1)
        precondition(opened[0].absoluteString == "https://github.com/rselbach/unified-input/releases/download/v0.2.0/UnifiedInput.zip")

        // Protocol error surfaces cleanly and clears on clearManualFeedback or next snapshot.
        updater.handle(.error("Greendale network hiccup"))
        precondition(updater.errorMessage == "Greendale network hiccup" && updater.showsCard)
        updater.clearManualFeedback()
        precondition(updater.errorMessage == nil)

        // Terminate dispatches cleanly.
        updater.handle(.terminate)
        precondition(terminated == 1)
    }

    private static func updaterSubprocessLifecycle() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("updater-tests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let scriptURL = dir.appendingPathComponent("mock-updater.sh")
        let logURL = dir.appendingPathComponent("commands.log")
        let script = """
            #!/bin/sh
            set -eu
            LOG="$1"
            MODE="$2"
            IFS= read -r init_line || exit 0
            printf '%s\\n' "$init_line" >> "$LOG"
            printf '{"event":"snapshot","status":{"state":"idle"},"control":{"title":"Check for Updates…","enabled":true,"action":"check"},"caption":null,"automatic":true,"last_check":null,"notes_url":null}\\n'
            while IFS= read -r line; do
              printf '%s\\n' "$line" >> "$LOG"
              case "$line" in
                *'"command":"check"'*)
                  printf '{"event":"snapshot","status":{"state":"checking"},"control":{"title":"Checking for Updates…","enabled":false,"action":"check"},"caption":null,"automatic":true,"last_check":null,"notes_url":null}\\n'
                  printf '{"event":"snapshot","status":{"state":"downloading","version":"0.2.0","percent":65},"control":{"title":"Downloading Update…","enabled":false,"action":"check"},"caption":null,"automatic":true,"last_check":null,"notes_url":null}\\n'
                  printf '{"event":"snapshot","status":{"state":"ready","version":"0.2.0"},"control":{"title":"Restart to Update","enabled":true,"action":"restart"},"caption":{"text":"Ready to restart.","tone":"secondary"},"automatic":true,"last_check":1734200200,"notes_url":"https://github.com/rselbach/unified-input/releases/tag/v0.2.0"}\\n'
                  ;;
                *'"command":"set_automatic","automatic":false'*)
                  printf '{"event":"snapshot","status":{"state":"ready","version":"0.2.0"},"control":{"title":"Restart to Update","enabled":true,"action":"restart"},"caption":{"text":"Ready to restart.","tone":"secondary"},"automatic":false,"last_check":1734200200,"notes_url":"https://github.com/rselbach/unified-input/releases/tag/v0.2.0"}\\n'
                  ;;
                *'"command":"download"'*)
                  printf '{"event":"open_url","url":"http://rejected.example.com/nope.zip"}\\n'
                  printf '{"event":"open_url","url":"https://github.com/rselbach/unified-input/releases/download/v0.2.0/UnifiedInput.zip"}\\n'
                  ;;
                *'"command":"restart"'*)
                  printf '{"event":"snapshot","status":{"state":"installing","version":"0.2.0"},"control":{"title":"Restarting…","enabled":false,"action":"restart"},"caption":null,"automatic":false,"last_check":1734200200,"notes_url":null}\\n'
                  if [ "$MODE" = "fail" ]; then
                    printf '{"event":"snapshot","status":{"state":"failed","failure":{"kind":"install"}},"control":{"title":"Restart to Update","enabled":true,"action":"restart"},"caption":{"text":"Read-only disk.","tone":"warning"},"automatic":false,"last_check":1734200200,"notes_url":null}\\n'
                    printf '{"event":"restart_result","applied":false}\\n'
                  else
                    printf '{"event":"restart_result","applied":true}\\n'
                    printf '{"event":"terminate"}\\n'
                  fi
                  ;;
              esac
            done
            """
        try script.write(to: scriptURL, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: scriptURL.path)

        // Phase 1: check -> ready -> setAutomatic(false) -> download -> restart_result(applied: false) recovery.
        var opened: [URL] = []
        var terminated = 0
        var eventsOrder: [String] = []
        let failUpdater = UpdateModel(
            executableURL: scriptURL,
            arguments: [logURL.path, "fail"],
            initPayload: UpdaterInit(
                bundlePath: "/Applications/Unified Input.app",
                version: "0.1.0",
                build: 12,
                parentPID: 4242,
                osVersion: "15.4.0"
            ),
            prepareRestart: {
                eventsOrder.append("prepare_begin")
                try? await Task.sleep(for: .milliseconds(40))
                // Verify restart has NOT been written yet while prepareRestart is in flight.
                let logged = (try? String(contentsOf: logURL, encoding: .utf8)) ?? ""
                precondition(!logged.contains(#""command":"restart""#))
                eventsOrder.append("prepare_done")
            },
            openURL: { opened.append($0) },
            terminate: { terminated += 1 }
        )
        defer { failUpdater.shutdown() }
        failUpdater.start()

        try await waitUntil { failUpdater.status == .idle }
        precondition(!failUpdater.needsAttention && !failUpdater.showsCard)

        failUpdater.checkForUpdates()
        precondition(failUpdater.showManualFeedback)
        try await waitUntil { failUpdater.status == .ready(version: "0.2.0") }
        precondition(failUpdater.needsAttention && failUpdater.attentionLabel == "Update ready")
        precondition(failUpdater.showsCard)
        precondition(failUpdater.notesURL?.absoluteString == "https://github.com/rselbach/unified-input/releases/tag/v0.2.0")

        failUpdater.setAutomatic(false)
        try await waitUntil { !failUpdater.automatic }

        failUpdater.downloadUpdate()
        try await waitUntil { opened.count == 1 }
        precondition(opened[0].absoluteString == "https://github.com/rselbach/unified-input/releases/download/v0.2.0/UnifiedInput.zip")

        failUpdater.restartToUpdate()
        precondition(failUpdater.restarting)
        // Duplicate restart call while restarting must be ignored.
        failUpdater.restartToUpdate()
        try await waitUntil { !failUpdater.restarting && failUpdater.status == .failed(.install) }
        precondition(terminated == 0)
        precondition(eventsOrder == ["prepare_begin", "prepare_done"])
        precondition(failUpdater.showManualFeedback && failUpdater.showsCard)
        failUpdater.shutdown()

        let failLog = try String(contentsOf: logURL, encoding: .utf8)
            .split(separator: "\n")
            .map(String.init)
        precondition(failLog.count == 5, "Unexpected command log: \(failLog)")
        precondition(failLog[0].contains(#""bundle_path":"/Applications/Unified Input.app""#))
        precondition(failLog[0].contains(#""build":12"#))
        precondition(failLog[1] == #"{"command":"check"}"#)
        precondition(failLog[2].contains(#""set_automatic""#))
        precondition(failLog[3] == #"{"command":"download"}"#)
        precondition(failLog[4] == #"{"command":"restart"}"#)

        // Phase 2: restart_result(applied: true) -> terminate closes stdin and invokes terminate closure.
        let applyLogURL = dir.appendingPathComponent("apply.log")
        var prepareCount = 0
        var applyTerminated = 0
        let applyUpdater = UpdateModel(
            executableURL: scriptURL,
            arguments: [applyLogURL.path, "apply"],
            initPayload: UpdaterInit(
                bundlePath: "/Applications/Unified Input.app",
                version: "0.1.0",
                build: 12,
                parentPID: 4242,
                osVersion: "15.4.0"
            ),
            prepareRestart: {
                prepareCount += 1
                try? await Task.sleep(for: .milliseconds(30))
                let logged = (try? String(contentsOf: applyLogURL, encoding: .utf8)) ?? ""
                precondition(!logged.contains(#""command":"restart""#))
            },
            terminate: { applyTerminated += 1 }
        )
        defer { applyUpdater.shutdown() }
        applyUpdater.start()

        try await waitUntil { applyUpdater.status == .idle }
        applyUpdater.checkForUpdates()
        try await waitUntil { applyUpdater.status == .ready(version: "0.2.0") }
        applyUpdater.restartToUpdate()
        try await waitUntil { applyTerminated == 1 }
        precondition(prepareCount == 1)

        // Restarting when the updater subprocess is not running must not stick in restarting=true.
        let offline = UpdateModel(
            initPayload: UpdaterInit(
                bundlePath: "/Applications/Unified Input.app",
                version: "0.1.0",
                build: 10,
                parentPID: 100,
                osVersion: "15.4.0"
            ))
        offline.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .ready(version: "0.2.0"),
                    control: UpdateControl(title: "Restart to Update", enabled: true, action: .restart),
                    caption: nil,
                    automatic: true,
                    lastCheck: nil,
                    notesURL: nil
                )))
        offline.restartToUpdate()
        precondition(!offline.restarting)
        precondition(offline.showManualFeedback)
        precondition(offline.errorMessage != nil)
    }

    private static func waitUntil(line: Int = #line, _ predicate: () -> Bool) async throws {
        let deadline = Date.now.addingTimeInterval(5)
        while !predicate() && Date.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        guard predicate() else {
            throw Failure(message: "Updater test timed out at line \(line)")
        }
    }

    private static func updaterRealRustBinaryHandshake() async throws {
        let executable = Bundle.main.executableURL!
            .deletingLastPathComponent()
            .appendingPathComponent("unified-input")
        precondition(FileManager.default.isExecutableFile(atPath: executable.path))

        let tempRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("unified-input-real-updater-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempRoot, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempRoot) }

        let env = [
            "HOME": tempRoot.path,
            "XDG_CONFIG_HOME": tempRoot.appendingPathComponent("config").path,
            "XDG_STATE_HOME": tempRoot.appendingPathComponent("state").path,
        ]

        // Dev build (build == 0) must emit a disabled snapshot from the real Rust binary.
        let devUpdater = UpdateModel(
            executableURL: executable,
            environment: env,
            initPayload: UpdaterInit(
                bundlePath: nil,
                version: "0.1.0",
                build: 0,
                parentPID: UInt32(ProcessInfo.processInfo.processIdentifier),
                osVersion: "15.4.0"
            ))
        devUpdater.start()
        try await waitUntil { devUpdater.caption != nil && devUpdater.status == .disabled }
        precondition(!devUpdater.control.enabled)
        devUpdater.shutdown()

        // Active bundle build must start idle and persist automatic_checks toggle via real Rust IPC.
        let fakeBundle = tempRoot.appendingPathComponent("Unified Input.app")
        try FileManager.default.createDirectory(at: fakeBundle, withIntermediateDirectories: true)
        let activeUpdater = UpdateModel(
            executableURL: executable,
            environment: env,
            initPayload: UpdaterInit(
                bundlePath: fakeBundle.path,
                version: "0.1.0",
                build: 42,
                parentPID: UInt32(ProcessInfo.processInfo.processIdentifier),
                osVersion: "15.4.0"
            ))
        activeUpdater.start()
        try await waitUntil { activeUpdater.status == .idle && activeUpdater.automatic }
        activeUpdater.setAutomatic(false)
        try await waitUntil { !activeUpdater.automatic }
        activeUpdater.shutdown()
    }

    private static func updaterMenuLayoutChecks() {
        let model = Model { true }
        let updater = UpdateModel(
            initPayload: UpdaterInit(
                bundlePath: "/Applications/Unified Input.app",
                version: "0.1.0",
                build: 10,
                parentPID: 100,
                osVersion: "15.4.0"
            ))

        func measureHeight() -> CGFloat {
            let host = NSHostingView(
                rootView: MenuPanel(model: model, updater: updater, arrange: {}, pair: {}, quit: {}))
            let size = host.fittingSize
            precondition(abs(size.width - 328) < 1, "Expected 328px popover width, got \(size.width)")
            return size.height
        }

        let disabledHeight = measureHeight()
        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .idle,
                    control: UpdateControl(title: "Check for Updates…", enabled: true, action: .check),
                    caption: nil,
                    automatic: true,
                    lastCheck: nil,
                    notesURL: nil
                )))
        let idleHeight = measureHeight()
        precondition(abs(idleHeight - disabledHeight) < 8)

        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .ready(version: "0.2.0"),
                    control: UpdateControl(title: "Restart to Update", enabled: true, action: .restart),
                    caption: UpdateCaption(text: "Ready to install.", tone: .secondary),
                    automatic: true,
                    lastCheck: nil,
                    notesURL: "https://github.com/rselbach/unified-input/releases/tag/v0.2.0"
                )))
        let readyHeight = measureHeight()
        precondition(readyHeight > idleHeight + 40, "Ready card should expand popover height")

        updater.handle(
            .snapshot(
                UpdateSnapshot(
                    status: .downloading(version: "0.2.0", percent: 50),
                    control: UpdateControl(title: "Downloading Update…", enabled: false, action: .check),
                    caption: nil,
                    automatic: true,
                    lastCheck: nil,
                    notesURL: nil
                )))
        let downloadingHeight = measureHeight()
        precondition(downloadingHeight > idleHeight + 25)
    }
}
