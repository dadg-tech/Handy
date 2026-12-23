import SwiftUI

/// The two concave fillets meet the bezel tangent to the top edge.
struct NotchSilhouette: Shape {
    static let ear: CGFloat = 9

    func path(in rect: CGRect) -> Path {
        let ear = min(Self.ear, rect.width / 4, rect.height / 2)
        let left = rect.minX + ear
        let right = rect.maxX - ear
        let top = rect.minY
        let bottom = rect.maxY
        let radius = min(18, (right - left) / 2, rect.height - ear)
        var path = Path()
        path.move(to: CGPoint(x: rect.minX, y: top))
        path.addArc(tangent1End: CGPoint(x: left, y: top),
                    tangent2End: CGPoint(x: left, y: bottom), radius: ear)
        path.addArc(tangent1End: CGPoint(x: left, y: bottom),
                    tangent2End: CGPoint(x: right, y: bottom), radius: radius)
        path.addArc(tangent1End: CGPoint(x: right, y: bottom),
                    tangent2End: CGPoint(x: right, y: top), radius: radius)
        path.addArc(tangent1End: CGPoint(x: right, y: top),
                    tangent2End: CGPoint(x: rect.maxX, y: top), radius: ear)
        path.closeSubpath()
        return path
    }
}

struct HudTransition: ViewModifier {
    let blur: CGFloat

    func body(content: Content) -> some View {
        content.blur(radius: blur)
    }

    static var swap: AnyTransition {
        .modifier(active: Self(blur: 4), identity: Self(blur: 0))
            .combined(with: .opacity)
            .combined(with: .scale(scale: 0.94))
    }
}

struct CompletionMark: View {
    let animated: Bool
    @Environment(\.rosePalette) private var palette
    @ViewState private var appeared = false

    var body: some View {
        Image(systemName: "checkmark")
            .font(.system(size: 13, weight: .bold))
            .foregroundStyle(RoseGlass.rose)
            .scaleEffect(animated && !appeared ? 0.55 : 1)
            .animation(animated ? .spring(duration: 0.28, bounce: 0.32) : nil, value: appeared)
            .background {
                if animated && !palette.opaque {
                    Circle()
                        .fill(.radialGradient(colors: [RoseGlass.rose.opacity(0.65), .clear],
                                              center: .center, startRadius: 0, endRadius: 18))
                        .frame(width: 36, height: 36)
                        .scaleEffect(appeared ? 1 : 0.35)
                        .opacity(appeared ? 0 : 1)
                        .animation(.easeOut(duration: 0.44), value: appeared)
                }
            }
            .onAppear { appeared = true }
            .accessibilityHidden(true)
    }
}
