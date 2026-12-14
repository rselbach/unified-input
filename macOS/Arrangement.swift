import SwiftUI

// The meeting line stays in the middle of the board as the pair moves around it.
struct Diagram {
    var home: CGRect
    var peer: CGRect
    var seam: CGRect

    init(_ screens: Displays, _ position: Position) {
        let side = position.side
        let a = screens.local
        // Full-edge sharing maps both edges proportionally, independent of resolution.
        let b = position.offset == nil ? a : screens.remote
        let scale = min(197 / max(a.width, b.width), 102 / max(a.height, b.height))
        let (local, remote) = screens.lengths(side)
        let shift = position.offset?.distance(local) ?? 0
        let start = max(0, shift)
        let end = position.offset == nil ? local : min(local, shift + remote)
        let middle = (start + end) / 2
        let length = max(0, end - start) * scale
        let center = CGPoint(x: 222, y: 118)
        func rect(_ size: CGSize, other: Bool) -> CGRect {
            let negative = side.reversed == other
            let across = negative ? -(side.stacked ? size.height : size.width) : 0
            let along = (other ? shift : 0) - middle
            return CGRect(
                x: center.x + (side.stacked ? along : across) * scale,
                y: center.y + (side.stacked ? across : along) * scale,
                width: size.width * scale, height: size.height * scale)
        }
        home = rect(a, other: false)
        peer = rect(b, other: true)
        seam = CGRect(x: 0, y: 0, width: side.stacked ? length : 5, height: side.stacked ? 5 : length)
        seam.origin = CGPoint(x: center.x - seam.width / 2, y: center.y - seam.height / 2)
    }
}

extension Position {
    mutating func adjust(_ amount: Int, screens: Displays) {
        let (local, remote) = screens.lengths(side)
        let lower = max(-99, 1 - Int(ceil(100 * remote / max(local, 1))))
        offset = Offset(percent: min(99, max(lower, amount)))
    }

    func dragged(_ translation: CGSize, screens: Displays) -> Position {
        let d = Diagram(screens, self)
        let dx = (d.peer.midX - d.home.midX + 2 * translation.width) / (d.home.width + d.peer.width)
        let dy = (d.peer.midY - d.home.midY + 2 * translation.height) / (d.home.height + d.peer.height)
        guard max(abs(dx), abs(dy)) > 0.12 else { return self }
        let stacked = abs(dy) > abs(dx)
        let edge: Side = stacked ? (dy < 0 ? .top : .bottom) : (dx < 0 ? .left : .right)
        var result = Position(side: edge)
        let (a, b) = screens.lengths(edge)
        let along = stacked ? dx : dy
        let shift = offset == nil ? along * 2 * a : along * (a + b) + (a - b) / 2
        let percent = Int((shift * 100 / max(1, a)).rounded())
        if abs(percent) <= 4 {
            if offset != nil { result.offset = Offset(percent: 0) }
        } else {
            result.adjust(percent, screens: screens)
        }
        return result
    }
}

struct Arrangement: View {
    @ObservedObject var model: Model
    let original: Layout
    let close: () -> Void
    @State private var draft: Position?
    @State private var dragStart: Position?
    @FocusState private var focused: Bool

    init(model: Model, layout: Layout, close: @escaping () -> Void) {
        self.model = model
        original = layout
        self.close = close
        _draft = State(initialValue: layout.position)
    }

    private var position: Position { draft ?? Position(side: original.paired) }
    private var remoteOverride: Bool { model.connected && model.displays.remoteOverride }
    private var valid: Bool { model.displays.overlaps(position) }

    var body: some View {
        VStack(spacing: 0) {
            Text("Arrange Displays").font(.system(size: 16, weight: .semibold))
            Text(
                remoteOverride
                    ? "The paired computer sets the position. Reset it there to edit here."
                    : "Drag the paired computer to match your setup."
            )
            .foregroundStyle(.secondary).padding(.top, 5).padding(.bottom, 15)
            board
            HStack(spacing: 6) {
                if valid { Capsule().fill(.blue).frame(width: 14, height: 4) }
                Text(
                    valid
                        ? "The pointer crosses along the blue line."
                        : "Move the displays closer so their edges overlap.")
                if model.displays.other == nil { Text("Sizes estimated.") }
            }
            .font(.system(size: 12)).foregroundStyle(.secondary).padding(.top, 10)
            HStack {
                Picker(
                    "Position",
                    selection: Binding(
                        get: { position.side },
                        set: { side in
                            draft = Position(side: side, offset: position.offset)
                        })
                ) {
                    ForEach(Side.allCases, id: \.self) { Text($0.label).tag($0) }
                }.fixedSize()
                Spacer()
                Toggle(
                    "Use full edge",
                    isOn: Binding(
                        get: { position.offset == nil },
                        set: { full in
                            draft = Position(side: position.side, offset: full ? nil : Offset(percent: 0))
                        }))
            }.padding(.vertical, 15).disabled(remoteOverride)
            Divider()
            HStack {
                Button("Reset to Pairing") { draft = nil }
                    .buttonStyle(.link).disabled(draft == nil)
                Spacer()
                Button("Cancel", action: close).keyboardShortcut(.cancelAction)
                Button("Done") {
                    if draft != original.position { model.arrange(draft) }
                    close()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!valid || (remoteOverride && draft != nil))
            }.padding(.top, 15)
        }
        .padding(20)
        .frame(width: 484)
        .background(.regularMaterial)
    }

    private var board: some View {
        let shown =
            remoteOverride && draft == nil ? model.displays.position(Layout(paired: original.paired)) : position
        let diagram = Diagram(model.displays, shown)
        return ZStack(alignment: .topLeading) {
            Canvas { context, size in
                for x in stride(from: 5, to: size.width, by: 14) {
                    for y in stride(from: 5, to: size.height, by: 14) {
                        context.fill(
                            Path(ellipseIn: CGRect(x: x, y: y, width: 1.6, height: 1.6)),
                            with: .color(.secondary.opacity(0.34)))
                    }
                }
            }
            screen(diagram.home, other: false)
            screen(diagram.peer, other: true)
                .focusable().focused($focused).focusEffectDisabled()
                .onMoveCommand(perform: move)
                .gesture(
                    DragGesture(minimumDistance: 2, coordinateSpace: .named("board"))
                        .onChanged { value in
                            if dragStart == nil { dragStart = position }
                            focused = true
                            draft = dragStart?.dragged(value.translation, screens: model.displays)
                        }.onEnded { _ in dragStart = nil }
                )
                .disabled(remoteOverride)
                .accessibilityLabel("Paired Computer, \(shown.side.label)")
                .accessibilityHint("Use arrow keys to adjust the position.")
            if diagram.seam.width > 0 && diagram.seam.height > 0 {
                Capsule().fill(Color.blue).overlay(Capsule().stroke(.white, lineWidth: 1))
                    .frame(width: diagram.seam.width, height: diagram.seam.height)
                    .shadow(color: .blue.opacity(0.7), radius: 4)
                    .position(x: diagram.seam.midX, y: diagram.seam.midY)
                    .allowsHitTesting(false)
            }
            if dragStart != nil || focused, let offset = position.offset {
                Text(offset.percent.map { "\($0)%" } ?? "\(offset.pixels ?? 0) px")
                    .font(.caption.monospacedDigit()).foregroundStyle(.white)
                    .padding(.horizontal, 8).padding(.vertical, 3).background(
                        .black.opacity(0.76), in: Capsule()
                    )
                    .position(x: 222, y: 221).allowsHitTesting(false)
            }
        }.frame(width: 444, height: 236)
            .coordinateSpace(name: "board")
            .background(.quaternary.opacity(0.45))
            .clipShape(RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary).allowsHitTesting(false))
    }

    private func screen(_ rect: CGRect, other: Bool) -> some View {
        Wallpaper(mountain: other)
            .overlay(alignment: .top) { if !other { Color.white.opacity(0.88).frame(height: 6) } }
            .overlay {
                Text(other ? "Paired Computer" : "This Mac")
                    .font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
                    .padding(.horizontal, 7).padding(.vertical, 4)
                    .background(.black.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
                    .minimumScaleFactor(0.65).lineLimit(1)
            }
            .frame(width: rect.width, height: rect.height)
            .clipShape(RoundedRectangle(cornerRadius: 7))
            .overlay(
                RoundedRectangle(cornerRadius: 7).strokeBorder(
                    other && focused ? Color.blue : .black, lineWidth: 2)
            )
            .shadow(color: .black.opacity(0.17), radius: 5, y: 3)
            .contentShape(Rectangle())
            .offset(x: rect.minX, y: rect.minY)
    }

    private func move(_ direction: MoveCommandDirection) {
        let edge: Side
        switch direction {
        case .left: edge = .left
        case .right: edge = .right
        case .up: edge = .top
        case .down: edge = .bottom
        default: return
        }
        var next = position
        if edge.stacked == next.side.stacked {
            next.side = edge
        } else {
            let length = max(1, model.displays.lengths(next.side).0)
            let initial =
                next.offset?.percent ?? Int(((next.offset?.distance(length) ?? 0) * 100 / length).rounded())
            next.adjust(initial + (edge.reversed ? -1 : 1), screens: model.displays)
        }
        draft = next
    }
}
