import SwiftUI

struct MenuPanel: View {
    @ObservedObject var model: Model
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
                if message.contains("Accessibility") {
                    Button("Open Accessibility Settings…") {
                        NSWorkspace.shared.open(
                            URL(
                                string:
                                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
                            )!)
                    }.buttonStyle(.link)
                }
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
        }.padding(.horizontal, 9).padding(.top, 14).padding(.bottom, 7)
            .frame(width: 328).fixedSize(horizontal: false, vertical: true)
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
