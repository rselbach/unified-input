@preconcurrency import ApplicationServices
import SwiftUI

@MainActor
enum InputAccess {
    static func check(prompt: Bool = false) -> Bool {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        return AXIsProcessTrustedWithOptions([key: prompt] as CFDictionary)
    }
}

struct AccessSetup: View {
    @ObservedObject var model: Model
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
            granted = model.hasAccess()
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
        return model.layout == nil
            ? "You can now pair this Mac with another computer. Sharing stays off until you turn it on."
            : "Your computer is already paired. Turn on Input Sharing in the menu bar when you’re ready."
    }

    private var instructions: some View {
        VStack(alignment: .leading, spacing: 12) {
            if #available(macOS 27.3, *) {
                step(
                    1,
                    "In **System & App Protection Override**, select **Unified Input**. Use **+** if it’s missing."
                )
                step(2, "Turn on **Control Your Entire Mac and All Apps**.")
            } else {
                if #available(macOS 27, *) {
                    step(1, "In **Device Control and Data Access**, turn on **Unified Input**.")
                } else {
                    step(1, "In **Accessibility**, turn on **Unified Input**.")
                }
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
        // On 27.3 the request puts us in the + menu under Recently Requested.
        if #available(macOS 27.3, *), InputAccess.check(prompt: true) {
            granted = true
            return
        }
        waiting = true
        NSWorkspace.shared.open(
            URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!)
    }
}
