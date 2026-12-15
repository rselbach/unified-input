import SwiftUI

private final class NonActivatingPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

private final class FirstMouseHostingView<Content: View>: NSHostingView<Content> {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

@MainActor
final class StepGuidePanel {
    static let width: CGFloat = 272
    let expandedHeight: CGFloat
    private let panel: NonActivatingPanel
    private let hosting: FirstMouseHostingView<StepGuideView>

    init(onSelect: @escaping (Int) -> Void, onBack: @escaping () -> Void) {
        let hosting = FirstMouseHostingView(rootView: StepGuideView(onSelect: onSelect, onBack: onBack, activeStep: 3))
        hosting.sizingOptions = [.intrinsicContentSize]
        expandedHeight = hosting.fittingSize.height
        hosting.rootView.activeStep = 1
        self.hosting = hosting
        panel = NonActivatingPanel(
            contentRect: NSRect(origin: .zero, size: hosting.fittingSize),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.level = .floating
        panel.hidesOnDeactivate = false
        panel.isMovableByWindowBackground = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.contentView = hosting
    }

    var frame: NSRect { panel.frame }

    func park(at frame: NSRect) {
        panel.setFrame(frame, display: true)
    }

    func show() { panel.orderFrontRegardless() }
    func hide() { panel.orderOut(nil) }

    func select(_ step: Int) {
        guard step != hosting.rootView.activeStep else { return }
        let top = frame.maxY
        hosting.rootView.activeStep = step
        hosting.layoutSubtreeIfNeeded()
        let size = hosting.fittingSize
        panel.setFrame(
            NSRect(x: frame.minX, y: top - size.height, width: Self.width, height: size.height), display: true)
        hosting.frame = NSRect(origin: .zero, size: size)
    }
}

private struct StepGuideView: View {
    let onSelect: (Int) -> Void
    let onBack: () -> Void
    var activeStep: Int

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 7) {
                Button(action: onBack) {
                    Image(systemName: "chevron.left").font(.body.bold())
                        .frame(width: 24, height: 24).contentShape(Rectangle())
                }
                .buttonStyle(.plain).help("Back to Unified Input").accessibilityLabel("Back to Unified Input")
                Image(nsImage: NSApp.applicationIconImage)
                    .resizable().frame(width: 24, height: 24).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Input Control").font(.headline)
                    Text(InputAccess.name).font(.system(size: 10.5)).foregroundStyle(.secondary)
                }
            }.padding(10)
            Divider()
            VStack(spacing: 4) {
                step(1, "Click **+** below the app list.")
                step(2, "Choose **Unified Input** under **Recently Requested**.")
                step(3, "Click **Override System Protections**.")
                step(
                    4, "Read and click **OK** for each warning, then click **Allow System & App Protection Override**.")
                step(
                    5,
                    "Use **Touch ID**, or click **Use Password…**, enter your password, and click **Modify Settings**.")
            }.padding(8)
            Divider()
            HStack(spacing: 6) {
                Image(systemName: "checkmark.shield.fill").foregroundStyle(.green).accessibilityHidden(true)
                Text("Controls input without reading personal files.")
                    .font(.system(size: 10.5)).foregroundStyle(activeStep == 4 ? .primary : .secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading).padding(10)
            .background(activeStep == 4 ? Color.green.opacity(0.1) : .clear)
        }
        .frame(width: StepGuidePanel.width).fixedSize(horizontal: false, vertical: true)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 15))
        .clipShape(RoundedRectangle(cornerRadius: 15))
        .overlay(RoundedRectangle(cornerRadius: 15).strokeBorder(.primary.opacity(0.14)))
    }

    private func step(_ number: Int, _ instruction: LocalizedStringKey) -> some View {
        let active = number == activeStep
        return Button {
            onSelect(number)
        } label: {
            HStack(alignment: .top, spacing: 9) {
                Group {
                    if number < activeStep {
                        Image(systemName: "checkmark").foregroundStyle(.green)
                    } else {
                        Text("\(number)").foregroundStyle(active ? Color.white : .secondary)
                    }
                }
                .font(.caption.bold()).frame(width: 20, height: 20)
                .background(active ? Color.accentColor : Color.primary.opacity(0.08), in: Circle())
                .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 3) {
                    Text(instruction).font(.callout)
                    if number == 3 && active {
                        Text("Skip the highlighted “Choose Apps” button. Sharing needs control across all apps.")
                            .font(.system(size: 10.5)).foregroundStyle(.secondary)
                    }
                }
                .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 9).padding(.vertical, 7)
            .background(active ? Color.accentColor.opacity(0.16) : .clear, in: RoundedRectangle(cornerRadius: 9))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}
