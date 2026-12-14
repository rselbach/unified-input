import SwiftUI

// The desktop origins stay in Quartz coordinates until the final fit to the board.
struct Diagram {
    static let size = CGSize(width: 536, height: 274)
    let scale: CGFloat
    let home, peer: CGRect
    let seams: [CGRect]

    init(_ screens: Displays, _ position: Position) {
        let local = CGRect(origin: .zero, size: screens.local)
        let remote = CGRect(origin: .zero, size: screens.remote)
        let (a, b) = screens.anchors(position) ?? (local, remote)
        let side = position.side
        let (first, second) = screens.lengths(position)
        let shift = position.offset?.distance(first) ?? 0
        let dx = side.stacked ? a.minX - b.minX + shift : (side.reversed ? a.minX - b.maxX : a.maxX - b.minX)
        let dy = side.stacked ? (side.reversed ? a.minY - b.maxY : a.maxY - b.minY) : a.minY - b.minY + shift
        let moved = remote.offsetBy(dx: dx, dy: dy)
        let bounds = local.union(moved)
        let size = Self.size
        let zoom = min((size.width - 48) / bounds.width, (size.height - 52) / bounds.height)
        scale = zoom
        func fit(_ r: CGRect) -> CGRect {
            CGRect(
                x: (r.minX - bounds.midX) * zoom + size.width / 2,
                y: (r.minY - bounds.midY) * zoom + size.height / 2,
                width: r.width * zoom, height: r.height * zoom)
        }
        home = fit(local)
        peer = fit(moved)
        guard screens.overlaps(position) else {
            seams = []
            return
        }
        // Full edges can have different lengths. Draw a stripe on each actual edge.
        let start = max(0, shift)
        let end = min(first, second + shift)
        let full = position.proportional
        func stripes(
            _ rect: CGRect, _ edge: Side, _ from: CGFloat, _ to: CGFloat,
            _ monitors: [Monitor], _ origin: CGPoint
        ) -> [CGRect] {
            let segment: CGRect
            if edge.stacked {
                segment = CGRect(
                    x: rect.minX + from, y: edge.reversed ? rect.minY : rect.maxY - 1, width: to - from,
                    height: 1)
            } else {
                segment = CGRect(
                    x: edge.reversed ? rect.minX : rect.maxX - 1, y: rect.minY + from, width: 1,
                    height: to - from)
            }
            let areas =
                monitors.isEmpty ? [rect] : monitors.map { $0.rect.offsetBy(dx: origin.x, dy: origin.y) }
            return areas.compactMap { area in
                let r = segment.intersection(area)
                guard !r.isEmpty else { return nil }
                let line = fit(r)
                if edge.stacked {
                    return CGRect(
                        x: line.minX, y: edge.reversed ? line.minY : line.maxY - 3, width: line.width, height: 3
                    )
                }
                return CGRect(
                    x: edge.reversed ? line.minX : line.maxX - 3, y: line.minY, width: 3, height: line.height)
            }
        }
        seams =
            stripes(a, side, full ? 0 : start, full ? first : end, screens.monitors, .zero)
            + stripes(
                b.offsetBy(dx: dx, dy: dy), side.opposite, full ? 0 : start - shift,
                full ? second : end - shift, screens.remoteMonitors, moved.origin)
    }

    func frame(_ monitor: Monitor, other: Bool) -> CGRect {
        let r = monitor.rect
        let desktop = other ? peer : home
        return CGRect(
            x: desktop.minX + r.minX * scale, y: desktop.minY + r.minY * scale,
            width: r.width * scale, height: r.height * scale)
    }
}

extension Position {
    mutating func adjust(_ amount: Int, screens: Displays) {
        let (local, remote) = screens.lengths(self)
        let lower = 1 - Int(ceil(100 * remote / max(local, 1)))
        let value = min(99, max(lower, amount))
        offset =
            value == 0 && proportional
            ? nil : value < -99 ? Offset(pixels: Int(local) * value / 100) : Offset(percent: value)
    }

    mutating func changeSide(_ edge: Side, screens: Displays) {
        side = edge
        if screens.anchors(self) == nil { monitors = nil }
    }

    func selecting(_ id: UInt32, other: Bool, screens: Displays) -> Position? {
        func pick(_ list: [Monitor], _ edge: Side, _ index: Int) -> UInt32? {
            let choices = list.filter { $0.exposed(edge, among: list) }
            if other == (index == 1) { return choices.first(where: { $0.id == id })?.id }
            if let ids = monitors, choices.contains(where: { $0.id == ids[index] }) { return ids[index] }
            return choices.first?.id
        }
        guard let a = pick(screens.monitors, side, 0), let b = pick(screens.remoteMonitors, side.opposite, 1)
        else { return nil }
        var next = self
        next.monitors = [a, b]
        if !screens.overlaps(next) { next.offset = Offset(percent: 0) }
        return next
    }

    func dragged(_ translation: CGSize, screens: Displays) -> Position {
        let d = Diagram(screens, self)
        let (a, b) =
            screens.anchors(self) ?? (
                CGRect(origin: .zero, size: screens.local), CGRect(origin: .zero, size: screens.remote)
            )
        let dx = (d.peer.minX - d.home.minX + translation.width) / d.scale + b.midX - a.midX
        let dy = (d.peer.minY - d.home.minY + translation.height) / d.scale + b.midY - a.midY
        let x = dx / (a.width + b.width)
        let y = dy / (a.height + b.height)
        guard max(abs(x), abs(y)) > 0.06 else { return self }
        let stacked = abs(y) > abs(x)
        let edge: Side = stacked ? (dy < 0 ? .top : .bottom) : (dx < 0 ? .left : .right)
        var result = self
        result.changeSide(edge, screens: screens)
        let (first, second) = screens.lengths(result)
        let shift = (stacked ? dx : dy) + (first - second) / 2
        let percent = Int((shift * 100 / max(1, first)).rounded())
        if abs(percent) <= 3 {
            result.offset = proportional ? nil : Offset(percent: 0)
        } else {
            result.adjust(percent, screens: screens)
        }
        return result
    }
}

struct Arrangement: View {
    @ObservedObject var model: Model
    let close: () -> Void
    @State private var original: Position?
    @State private var draft: Position?
    @State private var dragStart: Position?
    @FocusState private var focused: Bool
    private let paired: Side

    init(model: Model, layout: Layout, close: @escaping () -> Void) {
        self.model = model
        self.close = close
        paired = layout.paired
        let current = layout.position == nil ? nil : model.displays.position(layout)
        _original = State(initialValue: current)
        _draft = State(initialValue: current)
    }

    private var screens: Displays { model.displays }
    private var position: Position {
        if locked { return screens.position(Layout(paired: paired)) }
        return draft ?? Position(side: paired)
    }
    private var multiple: Bool { screens.monitors.count > 1 || screens.remoteMonitors.count > 1 }
    private var valid: Bool { screens.overlaps(position) }
    private var legacy: Bool { model.connected && screens.legacy }
    private var locked: Bool { legacy && screens.other?.position != nil }

    private var hint: String {
        if legacy { return "Update the paired computer to edit from either side and choose displays." }
        if multiple && model.connected {
            return "Click a display to choose its edge. Drag the paired computer to move it."
        }
        return "Drag the paired computer to match your setup."
    }

    var body: some View {
        VStack(spacing: 0) {
            Text("Arrange Displays").font(.system(size: 16, weight: .semibold))
            Text(hint).foregroundStyle(.secondary).padding(.top, 5).padding(.bottom, 15)
            board.disabled(locked)
            HStack(spacing: 6) {
                if valid { Capsule().fill(.blue).frame(width: 14, height: 4) }
                if screens.anchors(position) == nil {
                    Text("Choose an available display or reset to pairing.")
                } else if !valid {
                    Text("Move the displays closer so their edges overlap.")
                } else {
                    Text(
                        position.proportional
                            ? "The pointer crosses along both full edges."
                            : "The pointer crosses where the blue edges meet.")
                }
                if !model.connected { Text("Sizes estimated.") }
            }.font(.system(size: 12)).foregroundStyle(.secondary).padding(.top, 10)
            HStack {
                Picker(
                    "Position",
                    selection: Binding(
                        get: { position.side },
                        set: { side in
                            var next = position
                            next.changeSide(side, screens: screens)
                            draft = next
                        })
                ) {
                    ForEach(Side.allCases, id: \.self) { Text($0.label).tag($0) }
                }.fixedSize()
                Spacer()
                Toggle(
                    "Use full edge",
                    isOn: Binding(
                        get: { position.proportional },
                        set: { full in
                            var next = position
                            next.useFullEdge(full)
                            draft = next
                        }))
            }.padding(.vertical, 15).disabled(locked)
            Divider()
            HStack {
                Button("Reset to Pairing") { draft = nil }.buttonStyle(.link).disabled(draft == nil)
                Spacer()
                Button("Cancel", action: close).keyboardShortcut(.cancelAction)
                Button("Done") {
                    if draft != original { model.arrange(draft) }
                    close()
                }.keyboardShortcut(.defaultAction).disabled(!valid || (locked && draft != nil))
            }.padding(.top, 15)
        }.padding(20).frame(width: Diagram.size.width + 40).background(.regularMaterial)
            .onChange(of: model.layout) { _, layout in
                guard let layout else { return }
                original = layout.position == nil ? nil : screens.position(layout)
                draft = original
                dragStart = nil
            }
    }

    private var board: some View {
        let diagram = Diagram(screens, position)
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
            desktop(diagram, other: false)
            desktop(diagram, other: true)
                .focusable().focused($focused).focusEffectDisabled()
                .onMoveCommand(perform: move)
                .simultaneousGesture(
                    DragGesture(minimumDistance: 3, coordinateSpace: .named("board"))
                        .onChanged { value in
                            if dragStart == nil { dragStart = position }
                            focused = true
                            draft = dragStart?.dragged(value.translation, screens: screens)
                        }.onEnded { _ in dragStart = nil })
            ForEach(diagram.seams.indices, id: \.self) { i in
                let line = diagram.seams[i]
                Capsule().fill(.blue).frame(width: line.width, height: line.height)
                    .shadow(color: .blue.opacity(0.6), radius: 3)
                    .position(x: line.midX, y: line.midY).allowsHitTesting(false)
            }
            if dragStart != nil || focused, let offset = position.offset {
                Text(offset.percent.map { "\($0)%" } ?? "\(offset.pixels ?? 0) px")
                    .font(.caption.monospacedDigit()).foregroundStyle(.white)
                    .padding(.horizontal, 8).padding(.vertical, 3).background(
                        .black.opacity(0.76), in: Capsule()
                    )
                    .position(x: Diagram.size.width / 2, y: Diagram.size.height - 14).allowsHitTesting(false)
            }
        }.frame(width: Diagram.size.width, height: Diagram.size.height)
            .coordinateSpace(name: "board").background(.quaternary.opacity(0.45))
            .clipShape(RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary).allowsHitTesting(false))
    }

    private func desktop(_ diagram: Diagram, other: Bool) -> some View {
        let monitors = other ? screens.remoteMonitors : screens.monitors
        let rect = other ? diagram.peer : diagram.home
        return ZStack(alignment: .topLeading) {
            if monitors.isEmpty {
                screen(rect, other: other, selected: true)
            } else {
                ForEach(Array(monitors.enumerated()), id: \.element.id) { index, monitor in
                    let target = position.selecting(monitor.id, other: other, screens: screens)
                    let selected = position.monitors.map { $0[other ? 1 : 0] == monitor.id } ?? true
                    let number = monitors.count > 1 ? index + 1 : nil
                    screen(
                        diagram.frame(monitor, other: other), other: other, selected: selected, number: number
                    )
                    .onTapGesture {
                        if multiple && model.connected, let target { draft = target }
                    }
                    .accessibilityAction(named: "Use this display") {
                        if multiple && model.connected, let target { draft = target }
                    }
                    .help(
                        target == nil && multiple
                            ? "Choose an outside edge facing the other computer."
                            : (other ? "Paired Computer" : "This Mac"))
                }
            }
        }.frame(width: Diagram.size.width, height: Diagram.size.height, alignment: .topLeading)
    }

    private func screen(_ rect: CGRect, other: Bool, selected: Bool, number: Int? = nil) -> some View {
        let suffix = number.map { " \($0)" } ?? ""
        let name = (other ? "Paired Computer" : "This Mac") + suffix
        let compact = rect.width < (other ? 143 : 96)
        let short = (other ? "Paired" : "Mac") + suffix
        return Wallpaper(mountain: other)
            .saturation(selected ? 1 : 0.25)
            .overlay { if !selected { Color(nsColor: .windowBackgroundColor).opacity(0.38) } }
            .overlay(alignment: .top) { if !other { Color.white.opacity(0.88).frame(height: 5) } }
            .overlay {
                if rect.width >= 50 && rect.height >= 22 {
                    Text(compact ? short : name)
                        .font(.system(size: compact ? 11 : 13, weight: .semibold)).foregroundStyle(.white)
                        .padding(.horizontal, 5).padding(.vertical, 3)
                        .background(.black.opacity(0.34), in: RoundedRectangle(cornerRadius: 6))
                        .minimumScaleFactor(0.8).lineLimit(1)
                }
            }
            .frame(width: rect.width, height: rect.height).clipShape(RoundedRectangle(cornerRadius: 6))
            .overlay(
                RoundedRectangle(cornerRadius: 6).strokeBorder(
                    other && focused && selected ? Color.blue : .black, lineWidth: 2)
            )
            .shadow(color: .black.opacity(0.17), radius: 4, y: 2)
            .contentShape(Rectangle()).accessibilityLabel(name).offset(x: rect.minX, y: rect.minY)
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
            next.changeSide(edge, screens: screens)
        } else {
            let length = max(1, screens.lengths(next).0)
            let initial =
                next.offset?.percent ?? Int(((next.offset?.distance(length) ?? 0) * 100 / length).rounded())
            next.adjust(initial + (edge.reversed ? -1 : 1), screens: screens)
        }
        draft = next
    }
}
