import AppKit
import Combine

@MainActor
final class SystemSettingsGuide {
    private static let settingsID = "com.apple.systempreferences"
    weak var parent: NSWindow?
    private var panel: StepGuidePanel?
    private var subscriptions = Set<AnyCancellable>()
    private var onReturn: (() -> Void)?
    private var progress = StepGuideProgress()
    private var lastSettings: NSRect?
    private var parkedTopLeft: NSPoint?

    func begin(isGranted: @escaping () -> Bool, onReturn: @escaping () -> Void) {
        guard panel == nil, let parent, let screen = parent.screen ?? NSScreen.main else { return }
        let panel = StepGuidePanel(
            onSelect: { [weak self] step in
                self?.progress.select(step)
                self?.panel?.select(step)
            },
            onBack: { [weak self] in self?.restore() })
        self.panel = panel
        self.onReturn = onReturn
        progress = StepGuideProgress()
        lastSettings = nil
        // Settings may still be launching. Park at the screen edge until its pane appears.
        park(panel, beside: screen.visibleFrame, in: screen.visibleFrame)
        NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didTerminateApplicationNotification)
            .receive(on: RunLoop.main)
            .sink { [weak self] notification in
                let app = notification.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
                if app?.bundleIdentifier == Self.settingsID { self?.restore() }
            }.store(in: &subscriptions)
        Timer.publish(every: 0.25, on: .main, in: .common).autoconnect()
            .sink { [weak self] _ in
                guard let self else { return }
                if isGranted() {
                    restore()
                } else {
                    trackSettings()
                }
            }.store(in: &subscriptions)
        trackSettings()
        panel.show()
        parent.orderOut(nil)
    }

    @discardableResult
    func restore() -> Bool {
        guard let panel else { return false }
        subscriptions.removeAll()
        panel.hide()
        self.panel = nil
        let refresh = onReturn
        onReturn = nil
        refresh?()
        NSApp.activate(ignoringOtherApps: true)
        parent?.makeKeyAndOrderFront(nil)
        return true
    }

    private func park(_ panel: StepGuidePanel, beside settings: NSRect, in visible: NSRect) {
        // Reserve room below for the Step 3 note so the header never needs to jump.
        var available = visible
        let extra = max(0, panel.expandedHeight - panel.frame.height)
        available.origin.y += extra
        available.size.height -= extra
        panel.park(at: Self.frame(for: panel.frame.size, beside: settings, in: available))
        parkedTopLeft = NSPoint(x: panel.frame.minX, y: panel.frame.maxY)
    }

    private func trackSettings() {
        guard let panel,
            let pid = NSRunningApplication.runningApplications(withBundleIdentifier: Self.settingsID).first?
                .processIdentifier,
            let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
                as? [[String: Any]],
            let snapshot = SettingsSnapshot(windows: info.compactMap(ObservedWindow.init(info:)), settingsPID: pid),
            let primary = NSScreen.screens.first
        else { return }

        // Quartz's origin is at the top left of the primary display.
        var settings = snapshot.bounds
        settings.origin.y = primary.frame.height - settings.maxY
        if settings != lastSettings {
            lastSettings = settings
            // A step can change height, but only a drag moves the top left corner.
            if let parkedTopLeft, abs(panel.frame.minX - parkedTopLeft.x) < 1,
                abs(panel.frame.maxY - parkedTopLeft.y) < 1,
                let screen = NSScreen.screens.first(where: {
                    $0.frame.contains(NSPoint(x: settings.midX, y: settings.midY))
                })
                    ?? NSScreen.screens.first(where: { $0.frame.intersects(settings) })
            {
                park(panel, beside: settings, in: screen.visibleFrame)
            }
        }
        progress.observe(snapshot.step)
        panel.select(progress.activeStep)
    }

    static func frame(for size: NSSize, beside settings: NSRect, in visible: NSRect) -> NSRect {
        let gap: CGFloat = 16
        let left = settings.minX - gap - size.width
        let right = settings.maxX + gap
        let x =
            if left >= visible.minX {
                left
            } else if right + size.width <= visible.maxX {
                right
            } else {
                visible.minX + gap
            }
        return NSRect(
            x: max(visible.minX, min(x, visible.maxX - size.width)),
            y: max(visible.minY, min(settings.midY - size.height / 2, visible.maxY - size.height)),
            width: size.width, height: size.height)
    }
}

struct ObservedWindow {
    let pid: pid_t
    let owner: String
    let layer: Int
    let bounds: CGRect
}

extension ObservedWindow {
    // Owner and geometry are available without Screen Recording. Never read titles.
    init?(info: [String: Any]) {
        guard let pid = info[kCGWindowOwnerPID as String] as? pid_t,
            let layer = info[kCGWindowLayer as String] as? Int,
            let rect = info[kCGWindowBounds as String] as? NSDictionary,
            let bounds = CGRect(dictionaryRepresentation: rect)
        else { return nil }
        self.init(pid: pid, owner: info[kCGWindowOwnerName as String] as? String ?? "", layer: layer, bounds: bounds)
    }
}

struct SettingsSnapshot {
    let bounds: CGRect
    let step: Int

    init?(windows: [ObservedWindow], settingsPID: pid_t) {
        let settings = windows.filter { $0.pid == settingsPID && $0.bounds.width >= 100 && $0.bounds.height >= 40 }
        // A warning can be taller than the pane, but is always narrower.
        let panes = settings.filter { $0.layer == 0 && $0.bounds.width >= 200 && $0.bounds.height >= 200 }
        guard
            let pane = panes.max(by: {
                ($0.bounds.width, $0.bounds.height) < ($1.bounds.width, $1.bounds.height)
            })
        else { return nil }
        bounds = pane.bounds
        let authOwners = ["coreautha", "SecurityAgent", "CoreServicesUIAgent", "LocalAuthenticationUIAgent"]
        if windows.contains(where: {
            authOwners.contains($0.owner) && $0.bounds.width >= 200 && $0.bounds.height >= 120
        }) {
            step = 5
            return
        }

        var detected = 1
        for window in settings {
            let rect = window.bounds
            // Ignore overlays that differ from the pane by only a point or two.
            if abs(rect.minX - bounds.minX) <= 2, abs(rect.minY - bounds.minY) <= 2,
                abs(rect.width - bounds.width) <= 2, abs(rect.height - bounds.height) <= 2
            {
                continue
            }
            if rect.intersects(pane.bounds) && rect.width >= 340 && rect.height >= 180 {
                if rect.height >= max(460, pane.bounds.height * 0.68) {
                    detected = 4
                    break
                }
                detected = 3
            } else if window.layer > 0 || (rect.width < 340 && rect.intersects(pane.bounds)) {
                detected = max(detected, 2)
            }
        }
        step = detected
    }
}

struct StepGuideProgress {
    private(set) var activeStep = 1
    private var detected = 1
    private var basePolls = 0

    mutating func select(_ step: Int) {
        activeStep = step
        basePolls = 0
    }

    mutating func observe(_ step: Int) {
        // Give TCC four polls to commit after Touch ID dismisses to the base pane.
        if detected == 5 && step == 1 {
            basePolls += 1
            if basePolls < 4 { return }
        }
        basePolls = 0
        guard step != detected else { return }
        detected = step
        activeStep = step
    }
}
