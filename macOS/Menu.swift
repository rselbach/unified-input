import SwiftUI

struct MenuPanel: View {
    @ObservedObject var model: Model
    @ObservedObject var updater: UpdateModel
    let arrange: () -> Void
    let pair: () -> Void
    let quit: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Input Sharing").font(.system(size: 14, weight: .semibold))
                    HStack(spacing: 5) {
                        Circle().fill(
                            !model.sharing
                                ? Color.secondary : model.connected && model.issue == nil ? .green : .orange
                        ).frame(width: 7)
                        Text(model.status).font(.system(size: 12)).foregroundStyle(.secondary)
                    }.fixedSize()
                }
                Spacer()
                Toggle(
                    "Share keyboard, mouse, and clipboard",
                    isOn: Binding(
                        get: { model.sharing }, set: { _ in model.toggle() })
                )
                .labelsHidden().toggleStyle(.switch)
                .help("Share keyboard, mouse, and clipboard in both directions")
                .disabled(model.busy || model.layout == nil)
            }.padding(.horizontal, 8).padding(.bottom, 10)
            VStack(spacing: 0) {
                if let layout = model.layout {
                    DisplayMap(
                        displays: model.displays, position: model.displays.position(layout),
                        active: model.connected && model.issue == nil)
                    Divider()
                    Button(action: arrange) {
                        Label("Arrange Displays…", systemImage: "rectangle.2.swap")
                            .frame(maxWidth: .infinity).frame(height: 30).contentShape(Rectangle())
                    }
                    .font(.system(size: 12, weight: .medium)).buttonStyle(.plain)
                    .foregroundStyle(Color.accentColor).disabled(model.busy)
                } else {
                    VStack(spacing: 7) {
                        Image(systemName: "display.2").font(.system(size: 30))
                        Text("Pair a computer to share input.").font(.callout)
                    }
                    .frame(maxWidth: .infinity, minHeight: 104)
                    .foregroundStyle(.secondary)
                }
            }
            .background(.primary.opacity(0.065), in: RoundedRectangle(cornerRadius: 12))
            .padding(.horizontal, 3)
            if let message = model.error ?? model.issue {
                Text(message).foregroundStyle(.secondary).font(.callout).fixedSize(
                    horizontal: false, vertical: true
                )
                .padding(8)
            }
            if updater.showsCard {
                UpdateCard(model: model, updater: updater)
                    .padding(.horizontal, 3)
                    .padding(.top, 8)
            }
            HStack {
                Button(action: pair) {
                    Label(
                        model.layout == nil ? "Pair Computer…" : "Pair New Computer…",
                        systemImage: "plus.rectangle.on.rectangle")
                }.disabled(model.busy)
                Spacer()
                Button(action: quit) {
                    HStack(spacing: 6) {
                        Text("Quit")
                        Text("⌘Q").foregroundStyle(.secondary)
                    }
                }
                .keyboardShortcut("q")
            }.buttonStyle(MenuButtonStyle()).padding(.top, 6)
            Divider().padding(.horizontal, 8).padding(.top, 5).padding(.bottom, 6)
            UpdateFooter(updater: updater)
                .padding(.horizontal, 8)
                .padding(.bottom, 2)
        }.padding(.horizontal, 9).padding(.top, 14).padding(.bottom, 7)
            .frame(width: 328).fixedSize(horizontal: false, vertical: true)
    }
}

private struct UpdateCard: View {
    @ObservedObject var model: Model
    @ObservedObject var updater: UpdateModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let errorMessage = updater.errorMessage {
                Text(errorMessage)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
                if !updater.isDisabled && updater.control.enabled {
                    actionRow(primaryTitle: "Try Again", prominent: false, disabled: false) {
                        updater.performControlAction()
                    }
                }
            } else {
                statusContent
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 9)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.primary.opacity(0.065), in: RoundedRectangle(cornerRadius: 12))
    }

    @ViewBuilder private var statusContent: some View {
        switch updater.status {
        case .downloading(let version, let percent):
            let clamped = min(max(percent, 0), 100)
            HStack {
                Text("Downloading \(version)…")
                    .font(.system(size: 12, weight: .medium))
                Spacer()
                Text("\(clamped)%")
                    .font(.system(size: 11).monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            ProgressView(value: Double(clamped), total: 100)
                .progressViewStyle(.linear)
                .controlSize(.small)

        case .ready(let version):
            Text("Unified Input \(version) is ready")
                .font(.system(size: 12, weight: .semibold))
            if let note = readyCaption {
                Text(note.text)
                    .font(.system(size: 11.5))
                    .foregroundStyle(note.tone == .warning ? Color.orange : Color.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            actionRow(
                primaryTitle: "Restart to Update",
                prominent: true,
                disabled: model.pairing || updater.restarting || !updater.control.enabled
            ) {
                updater.restartToUpdate()
            }

        case .installing:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Restarting to update…")
                    .font(.system(size: 12, weight: .medium))
            }

        case .available(let version):
            let text = updater.caption?.text ?? "Unified Input \(version) is available."
            let tone = updater.caption?.tone ?? .secondary
            Text(text)
                .font(.system(size: 11.5))
                .foregroundStyle(tone == .warning ? Color.orange : Color.secondary)
                .fixedSize(horizontal: false, vertical: true)
            actionRow(
                primaryTitle: "Download \(version)…",
                prominent: true,
                disabled: !updater.control.enabled
            ) {
                updater.downloadUpdate()
            }

        case .checking:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(updater.caption?.text ?? "Checking for updates…")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }

        case .upToDate:
            HStack(spacing: 8) {
                Text(updater.caption?.text ?? "Unified Input is up to date.")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                Spacer(minLength: 4)
                if updater.notesURL != nil {
                    releaseNotesButton
                }
            }

        case .failed(let failure):
            let text = updater.caption?.text ?? failure.fallbackMessage
            let tone = updater.caption?.tone ?? failure.defaultTone
            Text(text)
                .font(.system(size: 11.5))
                .foregroundStyle(tone == .warning ? Color.orange : Color.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if updater.control.enabled || updater.notesURL != nil {
                HStack(spacing: 8) {
                    if updater.control.enabled {
                        let title = failureActionTitle(for: updater.control)
                        let disabled =
                            updater.control.action == .restart && (model.pairing || updater.restarting)
                        Button(title) {
                            updater.performControlAction()
                        }
                        .controlSize(.small)
                        .disabled(disabled)
                    }
                    Spacer(minLength: 4)
                    if updater.notesURL != nil {
                        releaseNotesButton
                    }
                }
            }

        case .disabled, .idle:
            EmptyView()
        }
    }

    private var readyCaption: UpdateCaption? {
        if model.pairing {
            return UpdateCaption(text: "Finish pairing before restarting to update.", tone: .secondary)
        }
        if model.sharing {
            return UpdateCaption(text: "Sharing will stop briefly while Unified Input restarts.", tone: .secondary)
        }
        return updater.caption
    }

    private func failureActionTitle(for control: UpdateControl) -> String {
        switch control.action {
        case .check: "Try Again"
        case .restart: "Restart to Update"
        case .download: control.title
        }
    }

    @ViewBuilder
    private func actionRow(
        primaryTitle: String,
        prominent: Bool,
        disabled: Bool,
        action: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 8) {
            if prominent {
                Button(primaryTitle, action: action)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(disabled)
            } else {
                Button(primaryTitle, action: action)
                    .controlSize(.small)
                    .disabled(disabled)
            }
            Spacer(minLength: 4)
            if updater.notesURL != nil {
                releaseNotesButton
            }
        }
    }

    private var releaseNotesButton: some View {
        Button("Release Notes…") {
            updater.openReleaseNotes()
        }
        .buttonStyle(.plain)
        .font(.system(size: 11.5))
        .foregroundStyle(Color.accentColor)
    }
}

private struct UpdateFooter: View {
    @ObservedObject var updater: UpdateModel
    @State private var hoveringCheck = false

    private var canCheck: Bool {
        !updater.isDisabled && updater.control.action == .check && updater.control.enabled && !updater.restarting
    }

    var body: some View {
        HStack(spacing: 5) {
            Text("v\(updater.currentVersion)")
                .foregroundStyle(.secondary)
            if !updater.isDisabled {
                Text("·").foregroundStyle(.tertiary)
                Button("Check for Updates") {
                    updater.checkForUpdates()
                }
                .buttonStyle(.plain)
                .foregroundStyle(hoveringCheck && canCheck ? Color.primary : Color.secondary)
                .opacity(canCheck ? 1 : 0.45)
                .disabled(!canCheck)
                .onHover { hoveringCheck = $0 }
            }
            Spacer(minLength: 6)
            if !updater.isDisabled {
                Toggle(
                    "Auto-check",
                    isOn: Binding(
                        get: { updater.automatic },
                        set: { updater.setAutomatic($0) }
                    )
                )
                .toggleStyle(.checkbox)
                .controlSize(.small)
                .foregroundStyle(.secondary)
                .disabled(updater.restarting)
            }
        }
        .font(.system(size: 11))
    }
}

private struct MenuButtonStyle: ButtonStyle {
    @State private var hovered = false
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.padding(.horizontal, 8).padding(.vertical, 5)
            .foregroundStyle(hovered ? Color.white : .primary)
            .background(hovered ? Color.accentColor : .clear, in: RoundedRectangle(cornerRadius: 7))
            .contentShape(Rectangle()).onHover { hovered = $0 }
    }
}

struct Pairing: View {
    @ObservedObject var model: Model
    let close: () -> Void
    @State private var step: Step = .begin
    @State private var code = ""
    @State private var deadline = Date()
    @FocusState private var editing: Bool
    enum Step { case begin, side, enter, pending }

    var body: some View {
        VStack(spacing: 14) {
            if model.paired {
                Image(systemName: "checkmark.circle").font(.system(size: 38)).foregroundStyle(.green)
                heading(
                    "Computer Paired",
                    "Turn on sharing on both computers. New clipboard copies, including sensitive text, transfer both ways."
                )
            } else {
                content
            }
            HStack {
                Button(model.paired ? "Later" : "Cancel", action: close).keyboardShortcut(.cancelAction)
                if model.paired {
                    Button("Start Sharing") {
                        close()
                        model.toggle()
                    }.keyboardShortcut(.defaultAction)
                } else if step == .enter {
                    Button("Pair") {
                        model.pair(Request(command: .join, code: code))
                        step = .pending
                    }.disabled(code.count != 6).keyboardShortcut(.defaultAction)
                } else if step == .pending && !model.pairing {
                    Button("Try Again") {
                        code = ""
                        step = .begin
                    }
                    .keyboardShortcut(.defaultAction).disabled(model.busy)
                }
            }.controlSize(.large)
        }
        .multilineTextAlignment(.center)
        .padding(22).frame(width: 366).fixedSize(horizontal: false, vertical: true)
        .background(.regularMaterial)
        .onChange(of: model.invitation) { _, value in
            if value != nil { deadline = Date().addingTimeInterval(120) }
        }
    }

    @ViewBuilder private var content: some View {
        switch step {
        case .begin:
            heading(
                model.layout == nil ? "Pair a Computer" : "Pair a New Computer",
                "Start pairing on the other computer. Both computers must be on the same network.")
            HStack {
                choice("Show Code", "display", .side)
                choice("Enter Code", "keyboard", .enter)
            }
            if model.layout != nil {
                Text(
                    (model.sharing ? "Sharing will pause. " : "")
                        + "A successful pairing replaces the saved computer and screen position."
                )
                .font(.callout).foregroundStyle(.secondary)
            }
        case .side:
            heading("Where’s the other computer?", "Select the screen edge facing the other computer.")
            VStack(spacing: 5) {
                edge(.top, "up")
                HStack(spacing: 16) {
                    edge(.left, "left")
                    Image(systemName: "display").font(.system(size: 40))
                    edge(.right, "right")
                }
                edge(.bottom, "down")
            }
        case .enter:
            heading("Enter Pairing Code", "Enter the six digits shown on the other computer.")
            TextField("000000", text: $code).font(.system(size: 29, weight: .medium).monospacedDigit())
                .textFieldStyle(.roundedBorder).frame(width: 196).focused($editing)
                .onAppear { editing = true }
                .onChange(of: code) { _, value in
                    code = String(value.filter { $0.isASCII && $0.isNumber }.prefix(6))
                }
        case .pending:
            if let invitation = model.invitation {
                heading("Pairing Code", "Enter this code on the other computer.")
                Text(invitation).font(.system(size: 32, weight: .medium).monospacedDigit()).tracking(5)
                Text(timerInterval: deadline.addingTimeInterval(-120)...deadline, countsDown: true)
                    .monospacedDigit().foregroundStyle(.secondary)
            } else if model.pairing {
                ProgressView().controlSize(.small)
                Text("Waiting for the other computer…")
            } else {
                heading("Couldn’t Pair", model.error ?? "Start pairing again on both computers.")
            }
        }
    }

    private func heading(_ title: String, _ detail: String) -> some View {
        VStack(spacing: 7) {
            Text(title).font(.system(size: 16, weight: .semibold))
            Text(detail).fixedSize(horizontal: false, vertical: true)
        }
    }

    private func choice(_ name: String, _ image: String, _ next: Step) -> some View {
        Button {
            step = next
        } label: {
            VStack(spacing: 9) {
                Image(systemName: image).font(.title)
                Text(name).fontWeight(.medium)
            }
            .frame(maxWidth: .infinity, minHeight: 70)
        }
    }

    private func edge(_ side: Side, _ symbol: String) -> some View {
        Button {
            model.pair(Request(command: .invite, side: side))
            step = .pending
        } label: {
            Image(systemName: "arrow.\(symbol).circle.fill").font(.system(size: 26))
                .foregroundStyle(Color.accentColor)
        }.buttonStyle(.plain).accessibilityLabel(side.label)
    }
}
