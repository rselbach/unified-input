import AppKit

extension Checks {
    static func guideChecks() {
        if #available(macOS 27.3, *) {
            precondition(InputAccess.allApplicationsOption != nil)
            precondition(InputAccess.name == "System & App Protection Override")
        }
        guideLayout()
        guideWindows()
        guideProgress()
        guideSizing()
    }

    private static func guideLayout() {
        let screen = NSRect(x: -1800, y: 30, width: 1800, height: 1000)
        let size = NSSize(width: 272, height: 390)
        func frame(x: CGFloat, y: CGFloat, width: CGFloat = 740) -> NSRect {
            SystemSettingsGuide.frame(
                for: size, beside: NSRect(x: x, y: y, width: width, height: 700), in: screen)
        }
        let left = frame(x: -1300, y: 180)
        precondition(left.maxX == -1316 && left.midY == 530 && left.size == size)
        precondition(frame(x: -1700, y: 180).minX == -944)
        precondition(frame(x: -1700, y: 180, width: 1600).minX == screen.minX + 16)
        precondition(frame(x: -1300, y: -250).minY == screen.minY)
        precondition(frame(x: -1300, y: 620).maxY == screen.maxY)
    }

    private static func guideWindows() {
        func window(_ width: CGFloat, _ height: CGFloat, layer: Int = 0, x: CGFloat = 500) -> ObservedWindow {
            ObservedWindow(
                pid: 42, owner: "System Settings", layer: layer,
                bounds: CGRect(x: x, y: 180, width: width, height: height))
        }
        let pane = window(740, 715)
        func detect(_ windows: ObservedWindow...) -> Int {
            let snapshot = SettingsSnapshot(windows: windows + [pane], settingsPID: 42)!
            precondition(snapshot.bounds == pane.bounds)
            return snapshot.step
        }
        let other = ObservedWindow(pid: 99, owner: "Finder", layer: 0, bounds: window(900, 800).bounds)
        precondition(detect(other, window(500, 500, x: 1600)) == 1)
        precondition(SettingsSnapshot(windows: [window(740, 60)], settingsPID: 42) == nil)
        precondition(detect(window(740, 240, x: 1600), window(739, 714, x: 501)) == 1)
        let menu = window(220, 140, layer: 101)
        precondition(detect(menu) == 2)
        precondition(detect(window(339, 220)) == 2)
        precondition(detect(window(360, 100, layer: 1)) == 2)
        precondition(detect(window(340, 180), menu) == 3)
        precondition(detect(window(560, 480)) == 3)
        precondition(detect(window(560, 487)) == 4)
        let warning = window(560, 960)
        precondition(detect(warning, menu, window(560, 310)) == 4)
        for owner in ["coreautha", "SecurityAgent", "CoreServicesUIAgent", "LocalAuthenticationUIAgent"] {
            let auth = ObservedWindow(pid: 77, owner: owner, layer: 10, bounds: window(200, 120).bounds)
            precondition(detect(auth, warning) == 5)
        }
        let small = ObservedWindow(pid: 77, owner: "coreautha", layer: 10, bounds: window(199, 120).bounds)
        precondition(detect(small) == 1)
    }

    private static func guideProgress() {
        var progress = StepGuideProgress()
        progress.observe(1)
        progress.select(3)
        progress.observe(1)
        precondition(progress.activeStep == 3)
        progress.observe(4)
        precondition(progress.activeStep == 4)
        progress.observe(5)
        for _ in 1...3 {
            progress.observe(1)
            precondition(progress.activeStep == 5)
        }
        progress.observe(1)
        precondition(progress.activeStep == 1)
        progress.observe(5)
        progress.observe(4)
        precondition(progress.activeStep == 4)
        progress.observe(5)
        progress.observe(1)
        progress.select(3)
        for _ in 1...3 { progress.observe(1) }
        precondition(progress.activeStep == 3)
        progress.observe(1)
        precondition(progress.activeStep == 1)
    }

    private static func guideSizing() {
        let panel = StepGuidePanel(onSelect: { _ in }, onBack: {})
        let size = panel.frame.size
        precondition(size.width == 272 && size.height > 260 && size.height < 600, "Unexpected guide size \(size)")
        panel.park(at: NSRect(origin: NSPoint(x: 100, y: 220), size: size))
        let top = panel.frame.maxY
        panel.select(3)
        precondition(panel.frame.height == panel.expandedHeight)
        precondition(panel.frame.height > size.height, "Step 3 did not expand from \(size) to \(panel.frame.size)")
        precondition(abs(panel.frame.maxY - top) < 1)
        panel.select(4)
        precondition(panel.frame.size == size && abs(panel.frame.maxY - top) < 1)
    }
}
