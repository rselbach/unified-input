import AppKit
import Combine
import SwiftUI

@main
@MainActor
final class Application: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let model = Model()
    private let popover = NSPopover()
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private var window: NSWindow?
    private let guide = SystemSettingsGuide()
    private var observation: AnyCancellable?

    static func main() {
        let app = NSApplication.shared
        let delegate = Application()
        app.delegate = delegate
        app.setActivationPolicy(.accessory)
        withExtendedLifetime(delegate) { app.run() }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // An accessory app needs its own responder-chain shortcuts for the code field.
        let menuBar = NSMenu()
        let edit = NSMenu(title: "Edit")
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        menuBar.addItem(NSMenuItem())
        let editItem = NSMenuItem()
        editItem.submenu = edit
        menuBar.addItem(editItem)
        NSApp.mainMenu = menuBar
        let button = item.button!
        button.target = self
        button.action = #selector(openMenu)
        button.setAccessibilityLabel("Unified Input")
        observation = model.$sharing.sink { sharing in
            button.image = Self.statusIcon(sharing: sharing)
            button.toolTip = sharing ? "Unified Input — Sharing on" : "Unified Input — Sharing off"
        }
        popover.behavior = .transient
        let menu = MenuPanel(
            model: model,
            arrange: { [weak self] in self?.arrange() },
            pair: { [weak self] in self?.pair() },
            quit: { NSApp.terminate(nil) }
        )
        .onGeometryChange(for: CGSize.self) {
            $0.size
        } action: { [weak self] size in
            self?.popover.contentSize = size
        }
        let controller = NSHostingController(rootView: menu)
        popover.contentViewController = controller
        popover.contentSize = controller.view.fittingSize
        model.showAccessSetup = { [weak self] in self?.setup(startSharing: $0) }
        model.refresh()
        model.checkAccess()
    }

    @objc private func openMenu() {
        if guide.restore() { return }
        if let window {
            NSApp.activate(ignoringOtherApps: true)
            window.makeKeyAndOrderFront(nil)
        } else if popover.isShown {
            popover.performClose(nil)
        } else if let button = item.button {
            model.refresh()
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        }
    }

    private func arrange() {
        guard let layout = model.layout else { return }
        present(Arrangement(model: model, layout: layout, close: { [weak self] in self?.window?.close() }))
    }

    private func pair() {
        guard model.checkAccess() else { return }
        present(Pairing(model: model, close: { [weak self] in self?.window?.close() }))
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        !guide.restore()
    }

    private func setup(startSharing: Bool) {
        window?.close()
        present(
            AccessSetup(
                model: model,
                guide: guide,
                startSharing: startSharing,
                close: { [weak self] in self?.window?.close() },
                proceed: { [weak self] in
                    guard let self else { return }
                    window?.close()
                    if model.layout == nil { pair() } else { openMenu() }
                }))
        guide.parent = window
    }

    private func present<V: View>(_ view: V) {
        popover.performClose(nil)
        let panel = NSWindow(
            contentRect: .zero, styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered, defer: false)
        panel.isReleasedWhenClosed = false
        panel.titleVisibility = .hidden
        panel.titlebarAppearsTransparent = true
        panel.isMovableByWindowBackground = false
        for button in [NSWindow.ButtonType.closeButton, .zoomButton, .miniaturizeButton] {
            panel.standardWindowButton(button)?.isHidden = true
        }
        let host = NSHostingView(rootView: view)
        host.safeAreaRegions = []
        panel.contentView = host
        panel.setContentSize(host.fittingSize)
        panel.center()
        panel.delegate = self
        window = panel
        NSApp.activate(ignoringOtherApps: true)
        panel.makeKeyAndOrderFront(nil)
    }

    func windowWillClose(_ notification: Notification) {
        model.closePairing()
        window = nil
    }

    func applicationWillTerminate(_ notification: Notification) {
        model.shutdown()
    }

    private static func statusIcon(sharing: Bool) -> NSImage {
        let icon = NSImage(size: NSSize(width: 21, height: 18), flipped: true) { _ in
            NSColor.black.set()
            for x in [1, 12] {
                let screen = NSBezierPath(
                    roundedRect: NSRect(x: x, y: 3, width: 8, height: 12), xRadius: 1.6, yRadius: 1.6)
                screen.lineWidth = 1.5
                screen.stroke()
            }
            let mark = NSBezierPath()
            if sharing {
                mark.move(to: CGPoint(x: 11, y: 9))
                mark.line(to: CGPoint(x: 20, y: 12.5))
                mark.line(to: CGPoint(x: 16, y: 13.5))
                mark.line(to: CGPoint(x: 14.5, y: 17.5))
                mark.close()
            } else {
                mark.move(to: CGPoint(x: 2, y: 0))
                mark.line(to: CGPoint(x: 19, y: 17))
            }
            NSGraphicsContext.current?.compositingOperation = .clear
            mark.lineWidth = 3.8
            mark.stroke()
            NSGraphicsContext.current?.compositingOperation = .sourceOver
            mark.lineWidth = 1.5
            if sharing { mark.fill() } else { mark.stroke() }
            return true
        }
        icon.isTemplate = true
        return icon
    }
}
