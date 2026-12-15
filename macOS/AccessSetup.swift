@preconcurrency import ApplicationServices
import SwiftUI

@MainActor
enum InputAccess {
    static var name: String {
        if #available(macOS 27.3, *) { return "System & App Protection Override" }
        if #available(macOS 27, *) { return "Device Control and Data Access" }
        return "Accessibility"
    }

    // Cache only the constants. CoreGraphics event-posting preflight caches a
    // denial for the process lifetime, and untargeted AX accepts per-app grants.
    static let allApplicationsOption: (key: String, value: String)? = {
        guard
            let handle = dlopen(
                "/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices", RTLD_LAZY)
        else { return nil }
        defer { dlclose(handle) }
        guard let key = dlsym(handle, "kAXTrustedCheckOptionTargetBundleIdentifier"),
            let value = dlsym(handle, "kAXTrustedCheckTargetAllApplications")
        else { return nil }
        return (
            key.assumingMemoryBound(to: CFString.self).pointee as String,
            value.assumingMemoryBound(to: CFString.self).pointee as String
        )
    }()

    static func isAccessibilityTrustedForAllApps(prompt: Bool = false) -> Bool {
        guard #available(macOS 27.3, *) else { return AXIsProcessTrusted() }
        guard let option = allApplicationsOption else { return false }
        var options: [String: Any] = [option.key: option.value]
        if prompt { options[kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String] = true }
        return AXIsProcessTrustedWithOptions(options as CFDictionary)
    }
}

struct AccessSetup: View {
    @ObservedObject var model: Model
    let guide: SystemSettingsGuide
    let startSharing: Bool
    let close: () -> Void
    let proceed: () -> Void
    @State private var granted = false
    @State private var waiting = false

    var body: some View {
        VStack(spacing: 18) {
            Image(nsImage: NSApp.applicationIconImage)
                .resizable().frame(width: 88, height: 88)
                .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
                .shadow(color: .black.opacity(0.14), radius: 5, y: 3)
                .overlay(alignment: .bottomTrailing) {
                    Image(systemName: granted ? "checkmark.circle.fill" : "lock.circle.fill")
                        .font(.system(size: 34, weight: .medium))
                        .foregroundStyle(.white, granted ? Color.green : Color.blue)
                        .background(.white, in: Circle()).padding(-5)
                }
                .accessibilityHidden(true)
            VStack(spacing: 7) {
                Text(granted ? "Input control allowed" : "Allow input control")
                    .font(.system(size: 21, weight: .bold))
                Text(description)
                    .foregroundStyle(.secondary).lineSpacing(2)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !granted {
                instructions
                Text("This window updates automatically when you grant access.")
                    .font(.callout).foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            HStack(spacing: 10) {
                Button(granted ? "Done" : "Not Now", action: close).keyboardShortcut(.cancelAction)
                Button(granted ? nextAction : "Open System Settings…", action: granted ? proceed : openSettings)
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction).disabled(granted && model.busy)
            }.controlSize(.large)
        }
        .padding(24).frame(width: 404).fixedSize(horizontal: false, vertical: true)
        .background(.regularMaterial)
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            refreshAccess()
        }
        .task(id: waiting && !granted) {
            while waiting && !granted && !Task.isCancelled {
                granted = model.hasAccess()
                if granted { return }
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }

    private var nextAction: String {
        model.layout == nil ? "Pair Computer…" : "Open Menu"
    }

    private var description: String {
        if !granted {
            return "Unified Input needs permission to share your keyboard and mouse across computers."
        }
        if model.sharing { return "Input Sharing is on. You can turn it off in the menu bar." }
        return model.layout == nil
            ? "You can now pair this Mac with another computer. Sharing stays off until you turn it on."
            : "Your computer is already paired. Turn on Input Sharing in the menu bar when you’re ready."
    }

    private var instructions: some View {
        VStack(alignment: .leading, spacing: 12) {
            if #available(macOS 27.3, *) {
                Text("Open **\(InputAccess.name)** and follow the guide beside System Settings.")
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                step(1, "In **\(InputAccess.name)**, turn on **Unified Input**.")
                step(2, "If it isn’t listed, click **+** to add it.")
            }
        }
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .background(.primary.opacity(0.055), in: RoundedRectangle(cornerRadius: 14))
    }

    private func step(_ number: Int, _ text: LocalizedStringKey) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("\(number)").font(.callout.bold())
                .frame(width: 21, height: 21)
                .background(.primary.opacity(0.09), in: Circle())
            Text(text).lineSpacing(2).fixedSize(horizontal: false, vertical: true)
        }.accessibilityElement(children: .combine)
    }

    private func openSettings() {
        let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!
        if #available(macOS 27.3, *) {
            // Register the full-control request in the + menu before opening the pane.
            if InputAccess.isAccessibilityTrustedForAllApps(prompt: true) {
                accessGranted()
            } else if NSWorkspace.shared.open(url) {
                guide.begin(isGranted: model.hasAccess, onReturn: refreshAccess)
            }
        } else {
            waiting = true
            NSWorkspace.shared.open(url)
        }
    }

    private func refreshAccess() {
        let allowed = model.hasAccess()
        if #available(macOS 27.3, *), allowed {
            accessGranted()
        } else {
            granted = allowed
        }
    }

    private func accessGranted() {
        guard !granted else { return }
        granted = true
        if startSharing && !model.sharing { model.toggle() } else { model.refresh() }
    }
}
