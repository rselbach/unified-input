import AppKit
import SwiftUI

@main @MainActor
struct Checks {
    static func main() async throws {
        _ = NSApplication.shared
        guideChecks()
        geometry()
        try await updaterChecks()
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        var allowed = false
        var prompts: [Bool] = []
        let troy = Model { allowed }
        troy.showAccessSetup = { prompts.append($0) }
        let abed = Model { true }
        func configure(_ name: String) {
            let folder = dir.appendingPathComponent(name)
            setenv("XDG_CONFIG_HOME", folder.path, 1)
            setenv("XDG_STATE_HOME", folder.path, 1)
            precondition(ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"] == folder.path)
        }
        func until(line: Int = #line, _ check: () -> Bool) async throws {
            let deadline = Date.now.addingTimeInterval(15)
            while !check() && Date.now < deadline { try await Task.sleep(for: .milliseconds(20)) }
            guard check() else {
                throw Failure(
                    message: troy.error ?? abed.error
                        ?? "Helper timed out at \(line). Troy \(troy.status), Abed \(abed.status)")
            }
        }
        configure("troy")
        troy.refresh()
        try await until { !troy.busy }
        precondition(troy.layout == nil && troy.error == nil)
        precondition(!troy.checkAccess() && prompts == [false])
        troy.pair(Request(command: .invite, side: .left))
        troy.pair(Request(command: .join, code: "123456"))
        precondition(prompts == [false, false, false] && !troy.pairing && !troy.busy)
        allowed = true
        precondition(troy.checkAccess() && prompts.count == 3)
        troy.pair(Request(command: .invite, side: .left))
        try await until { troy.invitation != nil }
        troy.closePairing()
        try await until { !troy.busy }
        precondition(!troy.paired && troy.layout == nil)
        troy.pair(Request(command: .invite, side: .right))
        try await until { troy.invitation != nil }
        configure("abed")
        abed.pair(Request(command: .join, code: troy.invitation))
        try await until { troy.paired && abed.paired }
        precondition(troy.layout?.paired == .right && abed.layout?.paired == .left)
        abed.closePairing()
        abed.toggle()
        try await until { abed.sharing && !abed.busy }
        configure("troy")
        troy.closePairing()
        allowed = false
        troy.toggle()
        precondition(prompts.count == 4 && prompts.last == true && !troy.sharing && !troy.busy)
        allowed = true
        if #available(macOS 27.3, *) {
            // Returning before the guide's next poll must still start the requested sharing.
            let setup = AccessSetup(
                model: troy, guide: SystemSettingsGuide(), startSharing: true, close: {}, proceed: {})
            let host = NSHostingView(rootView: setup)
            host.layoutSubtreeIfNeeded()
            NotificationCenter.default.post(name: NSApplication.didBecomeActiveNotification, object: NSApp)
            precondition(troy.sharing)
        } else {
            troy.toggle()
        }
        try await until { troy.connected && abed.connected }
        let position = Position(side: .top, offset: Offset(percent: -20))
        troy.arrange(position)
        try await until { troy.connected && abed.displays.other?.position == position }
        precondition(troy.layout?.position == position)
        precondition(
            abed.displays.position(abed.layout!) == Position(side: .bottom, offset: Offset(pixels: 288)))
        precondition(abed.displays.remoteMonitors.count == 2 && !abed.displays.legacy)
        configure("abed")
        let changed = Position(side: .left, offset: Offset(percent: 15), monitors: [1, 721])
        abed.arrange(changed)
        try await until { abed.connected && troy.layout?.position == changed && troy.connected }
        precondition(
            troy.displays.position(troy.layout!)
                == Position(side: .right, offset: Offset(pixels: -135), monitors: [721, 1]))
        precondition(troy.issue == nil && abed.issue == nil)
        configure("troy")
        troy.arrange(nil)
        try await until { troy.connected && abed.connected && abed.layout?.position == nil }
        precondition(troy.layout?.revision == 3 && abed.layout?.revision == 3)
        allowed = false
        troy.toggle()
        try await until { !troy.busy && !abed.connected }
        precondition(prompts.count == 4 && !troy.sharing && abed.sharing)
        abed.toggle()
        try await until { !abed.busy }
        // Verify stopForUpdate() cleanly terminates active sharing and releases unified-input.lock.
        configure("abed")
        abed.toggle()
        try await until { abed.sharing && !abed.busy }
        await abed.stopForUpdate()
        precondition(!abed.sharing && !abed.connected && !abed.busy)
        abed.refresh()
        try await until { !abed.busy }
        precondition(abed.layout?.revision == 3 && abed.layout?.position == nil && abed.error == nil)
        configure("troy")
        for setting: Position? in [
            Position(side: .left), Position(side: .left, offset: Offset(percent: 0)),
            Position(side: .bottom, offset: Offset(pixels: 80)), nil,
        ] {
            troy.arrange(setting)
            try await until { !troy.busy }
            troy.refresh()
            try await until { !troy.busy }
            precondition(troy.layout?.paired == .right && troy.layout?.position == setting && !troy.sharing)
        }
        print("Permission checks, pairing, sharing, reconnect, position and reset passed.")
    }

    static func geometry() {
        let size = CGSize(width: 1440, height: 900)
        let screens = Displays(local: size, remote: size)
        let right = Position(side: .right)
        for (end, side) in [
            (CGSize(width: -488, height: 0), Side.left), (.zero, .right),
            (CGSize(width: -244, height: -153), .top), (CGSize(width: -244, height: 153), .bottom),
        ] {
            let drag = right.dragged(end, screens: screens)
            precondition(drag == Position(side: side))
        }
        let different = Displays(local: size, remote: CGSize(width: 1280, height: 450))
        var pos = Position(side: .right, offset: Offset(percent: -50))
        precondition(!different.overlaps(pos))
        pos.adjust(-99, screens: different)
        precondition(pos.offset?.percent == -49 && different.overlaps(pos))
        let zero = Diagram(different, Position(side: .right, offset: Offset(percent: 0)))
        let full = Diagram(different, right)
        precondition(zero.home == full.home && zero.peer == full.peer)
        precondition(zero.seams[0].height * 2 == full.seams[0].height)
        var shifted = Position(side: .right, offset: Offset(percent: 33))
        let before = Diagram(different, shifted)
        shifted.useFullEdge(true)
        let after = Diagram(different, shifted)
        precondition(before.home == after.home && before.peer == after.peer && before.seams != after.seams)
        shifted.useFullEdge(false)
        precondition(shifted.offset?.percent == 33 && !shifted.proportional)
        let remote = Layout(
            paired: .left, position: Position(side: .right, offset: Offset(percent: 10)), mirrored: true)
        precondition(different.position(remote) == Position(side: .left, offset: Offset(pixels: -45)))
        let wide = Displays(
            local: CGSize(width: 5120, height: 2560), remote: CGSize(width: 1728, height: 1117),
            monitors: [
                Monitor(id: 1, bounds: Screen(x: 0, y: 0, width: 5120, height: 1280)),
                Monitor(id: 2, bounds: Screen(x: 0, y: 1280, width: 5120, height: 1280)),
            ],
            remoteMonitors: [Monitor(id: 3, bounds: Screen(x: 0, y: 0, width: 1728, height: 1117))])
        let lower = Position(side: .left).selecting(2, other: false, screens: wide)!
        precondition(lower.monitors == [2, 3])
        let diagram = Diagram(wide, lower)
        precondition(abs(diagram.peer.minY - diagram.frame(wide.monitors[1], other: false).minY) < 0.01)
        precondition(diagram.seams.count == 2 && diagram.seams[0].height > diagram.seams[1].height)
        precondition(Position(side: .top).selecting(2, other: false, screens: wide) == nil)
        precondition(!wide.overlaps(Position(side: .left, monitors: [4, 3])))
    }
}
