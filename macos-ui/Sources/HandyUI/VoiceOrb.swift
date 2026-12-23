import SwiftUI

enum VoiceOrbPhase: String {
    case off, paused, listening, thinking, speaking

    init(active: Bool, paused: Bool = false, speaking: Bool, status: String?) {
        if !active { self = .off }
        else if paused || status == "paused" { self = .paused }
        else if speaking || status == "speaking" { self = .speaking }
        else if status == "thinking" { self = .thinking }
        else { self = .listening }
    }

    func animatesMenuSymbol(level: Float) -> Bool {
        switch self {
        case .listening: level > 0
        case .speaking, .thinking: true
        case .paused, .off: false
        }
    }

    func frameInterval(level: Float) -> TimeInterval? {
        switch self {
        case .off, .paused: nil
        case .listening: level > 0 ? 1.0 / 60 : 1.0 / 15
        case .thinking: 1.0 / 30
        case .speaking: 1.0 / 60
        }
    }

    fileprivate var colors: [Color] {
        let values: [UInt32] = switch self {
        case .listening: [0xE2FAFF, RosePalette.skyBlue, 0x365AE6, 0x182975]
        case .speaking: [0xFFE4F3, 0xFF85B9, 0x9252ED, 0x39227C]
        case .thinking: [0xF1F2FF, 0xA3ABFF, 0x635CE0, 0x263E91]
        case .paused, .off: [0xDFEEFA, 0x95B4CE, 0x49698B, 0x223B56]
        }
        return values.map(RosePalette.color)
    }
}

extension VoiceUiState {
    var orbPhase: VoiceOrbPhase {
        VoiceOrbPhase(active: active, speaking: ttsSpeaking, status: conversationState)
    }
}

/// Studio and the HUD share the same surface and noise-gated microphone level.
struct VoiceOrb: View {
    let phase: VoiceOrbPhase
    let hud: HudState
    var diameter: CGFloat = 46
    var allowsMotion = true
    @Environment(\.roseMotion) private var motion
    @Environment(\.rosePalette) private var palette

    var body: some View {
        let enabled = motion.enabled && allowsMotion
        let level = enabled && phase == .listening ? hud.micRMS : 0
        let interval = enabled ? phase.frameInterval(level: level) : nil
        let colors = phase.colors
        let energy = min(1, CGFloat(level) * 3.4)
        TimelineView(.animation(minimumInterval: interval, paused: interval == nil)) { timeline in
            let time = interval == nil ? 0 : timeline.date.timeIntervalSinceReferenceDate
            let angle = time * (phase == .speaking ? 3.4 : phase == .thinking ? 2 : 0.85)
            let wave = phase == .speaking && enabled ? 0.46 + 0.20 * sin(angle) : energy
            let edge = OrbEdge(angle: time * 5, energy: wave)
            ZStack {
                if !palette.opaque {
                    Circle()
                        .fill(colors[1].opacity(0.16 + wave * 0.15))
                        .shadow(color: colors[1].opacity(0.35 + wave * 0.35), radius: 5 + wave * 3)
                        .frame(width: 41, height: 41)
                        .scaleEffect(1 + wave * 0.13)
                }
                ZStack {
                    Rectangle()
                        .fill(Self.mesh(colors: colors, angle: angle, wave: wave))
                        .id(phase)
                        .transition(.opacity)
                    Circle().fill(.radialGradient(colors: [.clear, colors[3].opacity(0.48)],
                                                  center: .topLeading, startRadius: 18, endRadius: 41))
                    Ellipse()
                        .fill(.linearGradient(colors: [.white.opacity(0.9), .clear],
                                              startPoint: .top, endPoint: .bottom))
                        .frame(width: 15, height: 6)
                        .rotationEffect(.degrees(-28))
                        .offset(x: -5, y: -9)
                }
                .clipShape(edge)
                .overlay {
                    edge.stroke(.linearGradient(colors: [.white.opacity(0.85), .clear, colors[1].opacity(0.66)],
                                                startPoint: .topLeading, endPoint: .bottomTrailing), lineWidth: 1)
                }
                .frame(width: 36, height: 36)
                .scaleEffect(1 + wave * 0.08)
            }
        }
        .animation(enabled ? motion.meter : nil, value: energy)
        .animation(enabled ? motion.reveal : nil, value: phase)
        .frame(width: 46, height: 46)
        .scaleEffect(diameter / 46)
        .frame(width: diameter, height: diameter)
        .accessibilityHidden(true)
    }

    private static func mesh(colors: [Color], angle: Double, wave: CGFloat) -> MeshGradient {
        let x = Float(0.5 + cos(angle) * (0.16 + wave * 0.12))
        let y = Float(0.5 + sin(angle * 1.25) * (0.18 + wave * 0.10))
        return MeshGradient(width: 3, height: 3, points: [
            [0, 0], [1 - x, 0], [1, 0],
            [0, 1 - y], [x, y], [1, y],
            [0, 1], [x, 1], [1, 1],
        ], colors: [
            colors[0], colors[1], colors[2],
            colors[1], colors[1], colors[3],
            colors[3], colors[2], colors[1],
        ])
    }
}

private struct OrbEdge: Shape {
    let angle: Double
    var energy: CGFloat
    var animatableData: CGFloat {
        get { energy }
        set { energy = newValue }
    }

    func path(in rect: CGRect) -> Path {
        let radius = min(rect.width, rect.height) * 0.47
        if energy < 0.001 { return Path(ellipseIn: rect.insetBy(dx: rect.width * 0.03, dy: rect.height * 0.03)) }
        var path = Path()
        for index in 0..<48 {
            let a = Double(index) * .pi / 24
            let ripple = 0.043 * sin(3 * a + angle) + 0.018 * cos(5 * a - angle)
            let distance = radius * (1 + energy * ripple)
            let point = CGPoint(x: rect.midX + distance * cos(a), y: rect.midY + distance * sin(a))
            if index == 0 { path.move(to: point) } else { path.addLine(to: point) }
        }
        path.closeSubpath()
        return path
    }
}
