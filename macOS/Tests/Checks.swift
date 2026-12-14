import AppKit

@main @MainActor
struct Checks {
    static func main() async throws {
        _ = NSApplication.shared
        geometry()
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        var allowed = false
        var prompts = 0
        let troy = Model { allowed }
        troy.showAccessSetup = { prompts += 1 }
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
        precondition(!troy.checkAccess() && prompts == 1)
        troy.pair(Request(command: .invite, side: .left))
        troy.pair(Request(command: .join, code: "123456"))
        precondition(prompts == 3 && !troy.pairing && !troy.busy)
        allowed = true
        precondition(troy.checkAccess() && prompts == 3)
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
        precondition(prompts == 4 && !troy.sharing && !troy.busy)
        allowed = true
        troy.toggle()
        try await until { troy.connected && abed.connected }
        let position = Position(side: .top, offset: Offset(percent: -20))
        troy.arrange(position)
        try await until { troy.connected && abed.displays.other?.position == position }
        precondition(troy.layout?.position == position)
        allowed = false
        troy.toggle()
        try await until { !troy.busy && !abed.connected }
        precondition(prompts == 4 && !troy.sharing && abed.sharing)
        abed.toggle()
        try await until { !abed.busy }
        for setting: Position? in [
            Position(side: .left), Position(side: .left, offset: Offset(percent: 0)),
            Position(side: .bottom, offset: Offset(pixels: 80)), nil,
        ] {
            troy.arrange(setting)
            try await until { !troy.busy }
            troy.refresh()
            try await until { !troy.busy }
            precondition(troy.layout == Layout(paired: .right, position: setting) && !troy.sharing)
        }
        print("Permission checks, pairing, sharing, reconnect, position and reset passed.")
    }

    static func geometry() {
        let size = CGSize(width: 1440, height: 900)
        let screens = Displays(local: size, remote: size)
        let right = Position(side: .right)
        for (end, side) in [
            (CGSize(width: -162, height: 0), Side.left), (.zero, .right),
            (CGSize(width: -81, height: -51), .top), (CGSize(width: -81, height: 51), .bottom),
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
        precondition(zero.seam.height * 2 == Diagram(different, right).seam.height)
        let remote = Layout(paired: .left, position: Position(side: .right, offset: Offset(percent: 10)))
        let inverted = Displays(local: size, remote: different.remote, other: remote).position(
            Layout(paired: .right))
        precondition(inverted == Position(side: .left, offset: Offset(pixels: -45)))
    }
}
