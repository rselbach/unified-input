import SwiftUI

struct Wallpaper: View {
    var mountain: Bool

    var body: some View {
        Canvas { context, size in
            context.scaleBy(x: size.width / 100, y: size.height / 64)
            let rect = CGRect(x: 0, y: 0, width: 100, height: 64)
            func paint(_ path: Path, _ colors: [Color]) {
                let bounds = path.boundingRect
                context.fill(
                    path,
                    with: .linearGradient(
                        Gradient(colors: colors),
                        startPoint: CGPoint(x: 38, y: bounds.minY), endPoint: CGPoint(x: 58, y: bounds.maxY)))
            }
            if mountain {
                paint(Path(rect), [Color(hex: 0xffead1), Color(hex: 0xff805d)])
                context.fill(
                    Path(ellipseIn: CGRect(x: 64, y: 11, width: 18, height: 18)),
                    with: .color(Color(hex: 0xfff6d4)))
                func ridge(_ color: Int, _ heights: [CGFloat]) {
                    var path = Path()
                    path.move(to: CGPoint(x: 0, y: 64))
                    for (i, height) in heights.enumerated() {
                        path.addLine(to: CGPoint(x: CGFloat(i) * 100 / CGFloat(heights.count - 1), y: height))
                    }
                    path.addLine(to: CGPoint(x: 100, y: 64))
                    context.fill(path, with: .color(Color(hex: color)))
                }
                ridge(0xe4697d, [21, 18, 24, 31, 33, 29, 26, 28, 24])
                ridge(0x9c4689, [23, 31, 35, 36, 42, 38, 30])
                ridge(0x563e90, [33, 34, 39, 44, 46, 43, 39, 37])
                ridge(0x242460, [38, 45, 44, 49, 55, 51, 46, 44])
            } else {
                paint(Path(rect), [Color(hex: 0x135ac6), .cyan])
                func wave(_ start: CGFloat, _ end: CGFloat, _ depth: CGFloat, _ colors: [Int]) {
                    var p = Path()
                    p.move(to: CGPoint(x: 0, y: start))
                    p.addCurve(
                        to: CGPoint(x: 100, y: end), control1: CGPoint(x: 55, y: depth),
                        control2: CGPoint(x: 66, y: end))
                    p.addLine(to: CGPoint(x: 100, y: 65))
                    p.addLine(to: CGPoint(x: 0, y: 65))
                    paint(p, colors.map(Color.init(hex:)))
                }
                wave(-38, 15, 87, [0xc9f9fe, 0x42b8ff, 0x143cbb])
                wave(-5, 19, 94, [0x52baf8, 0x102c8a, 0x091956])
                wave(16, 22, 108, [0xbffbff, 0x3294f9, 0x1d4bd0])
                wave(28, 26, 112, [0x2c81dc, 0x05133e])
                wave(57, 29, 97, [0xffd693, 0xff7564, 0xbd196b])
                wave(75, 39, 90, [0xffebce, 0xffb182, 0xfa4a54])
                wave(77, 54, 90, [0xff8559, 0xee3764])
            }
        }.clipped()
    }
}

extension Color {
    fileprivate init(hex: Int) {
        self.init(
            red: Double(hex >> 16) / 255, green: Double((hex >> 8) & 255) / 255, blue: Double(hex & 255) / 255)
    }
}

struct Computer: View {
    let other: Bool

    var body: some View {
        let metal = LinearGradient(
            colors: [.gray, .white, Color(white: 0.7), .white, .gray], startPoint: .leading, endPoint: .trailing
        )
        ZStack(alignment: .bottom) {
            if other {
                Rectangle().fill(metal).frame(width: 13, height: 14)
                Capsule().fill(.gray.gradient).frame(width: 29, height: 3)
            }
            Wallpaper(mountain: other)
                .frame(width: other ? 94 : 86, height: other ? 51 : 53)
                .overlay(alignment: .top) {
                    if !other { Capsule().fill(.black).frame(width: 16, height: 4).offset(y: -2) }
                }
                .padding(3).background(.black.gradient, in: RoundedRectangle(cornerRadius: 4))
                .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(.gray, lineWidth: 0.7))
                .padding(.bottom, other ? 11 : 3)
            if !other {
                UnevenRoundedRectangle(bottomLeadingRadius: 4, bottomTrailingRadius: 4)
                    .fill(metal).frame(width: 108, height: 4)
                    .overlay(alignment: .top) { Capsule().fill(.gray).frame(width: 18, height: 1.5) }
            }
        }
        .frame(width: 108, height: 69, alignment: .bottom)
        .shadow(color: .black.opacity(0.14), radius: 1, y: 1)
        .accessibilityHidden(true)
    }
}

struct DisplayMap: View {
    var displays: Displays
    var position: Position
    var active: Bool

    var body: some View {
        let side = position.side
        let length = displays.lengths(position).0
        let fraction = (position.offset?.distance(length) ?? 0) / max(1, length)
        let shift = min(1, max(-1, fraction)) * (side.stacked ? 46 : 27)
        let layout = side.stacked ? AnyLayout(VStackLayout(spacing: 4)) : AnyLayout(HStackLayout(spacing: 8))
        layout {
            machine(other: side.reversed, shift: shift)
            Image(systemName: "arrow.left.arrow.right")
                .font(.system(size: 17, weight: .medium))
                .foregroundStyle(active ? Color.accentColor : Color.secondary)
                .rotationEffect(.degrees(side.stacked ? 90 : 0))
                .frame(width: 24, height: 22)
            machine(other: !side.reversed, shift: shift)
        }
        .padding(.vertical, 10 + (side.stacked ? 0 : abs(shift)))
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Paired computer, \(side.label)")
    }

    private func machine(other: Bool, shift: CGFloat) -> some View {
        let d = other ? shift : -shift
        return VStack(spacing: 4) {
            Computer(other: other)
            Text(other ? "Paired Computer" : "This Mac").font(.system(size: 11, weight: .medium))
        }
        .saturation(other && !active ? 0.1 : 1)
        .opacity(other && !active ? 0.65 : 1)
        .offset(x: position.side.stacked ? d : 0, y: position.side.stacked ? 0 : d)
    }
}
