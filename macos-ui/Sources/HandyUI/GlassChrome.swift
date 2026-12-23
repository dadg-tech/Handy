import AppKit
import SwiftUI

// The State property wrapper is available in Command Line Tools without SwiftUIMacros.
typealias ViewState<Value> = State<Value>

struct RoseMotion {
    let reduceMotion: Bool

    var enabled: Bool { !reduceMotion }
    static let feedbackDuration: TimeInterval = 0.10
    var feedback: Animation? { enabled ? .easeOut(duration: Self.feedbackDuration) : nil }
    var snappy: Animation? { enabled ? .spring(duration: 0.22, bounce: 0.10) : nil }
    var glide: Animation? { enabled ? .spring(duration: 0.26, bounce: 0.08) : nil }
    var reveal: Animation? { enabled ? .spring(duration: 0.30, bounce: 0.08) : nil }
    var gentle: Animation? { enabled ? .easeInOut(duration: 0.65) : nil }
    var progress: Animation? { enabled ? .smooth(duration: 0.25) : nil }
    var meter: Animation? { enabled ? .interpolatingSpring(stiffness: 260, damping: 22) : nil }

    @MainActor var interaction: Animation? {
        switch NSApp?.currentEvent?.type {
        case .keyDown, .keyUp: nil
        default: glide
        }
    }

    var cardTransition: AnyTransition {
        enabled ? .asymmetric(insertion: .move(edge: .top).combined(with: .opacity), removal: .opacity) : .identity
    }
}

enum HudGlass {
    static let liveCornerRadius = RoseGlass.outer
    static let menuButtonRadius: CGFloat = 8
    static let background = RosePalette.color(0x070F1B)
    static let symbol = Color.white
}

extension View {
    func hudGlass<S: InsettableShape>(in shape: S, reduceTransparency: Bool) -> some View {
        background {
            if !reduceTransparency {
                shape.fill(.ultraThinMaterial)
            }
            shape.fill(HudGlass.background.opacity(reduceTransparency ? 1 : 0.86))
            shape.strokeBorder(.white.opacity(0.11))
        }
    }
}

extension View {
    @ViewBuilder
    func handyGlassGroup(spacing: CGFloat, opaque: Bool) -> some View {
        #if compiler(>=6.2)
        if #available(macOS 26, *), !opaque {
            GlassEffectContainer(spacing: spacing) { self }
        } else {
            self
        }
        #else
        self
        #endif
    }
}

private struct HudButtonSurface: ViewModifier {
    let opaque: Bool
    @Environment(\.roseMotion) private var motion
    @Environment(\.rosePalette) private var palette

    @ViewBuilder func body(content: Content) -> some View {
        #if compiler(>=6.2)
        if #available(macOS 26, *), !opaque && !palette.opaque {
            content.glassEffect(.regular.interactive(motion.enabled), in: Circle())
        } else {
            content.hudGlass(in: Circle(), reduceTransparency: opaque || palette.opaque)
        }
        #else
        content.hudGlass(in: Circle(), reduceTransparency: opaque || palette.opaque)
        #endif
    }
}

/// Circular HUD control with a 26–28 pt hit target, hover fill, and glass polish.
struct HudGlassIconButton: View {
    let systemName: String
    let accessibilityLabel: String
    var helpText: String? = nil
    var size: CGFloat = 26
    var symbolSize: CGFloat = 10
    var reduceTransparency: Bool
    var action: () -> Void
    @Environment(\.roseMotion) private var motion

    var body: some View {
        Button(action: action) {
            Image(systemName: systemName)
                .contentTransition(motion.enabled ? .symbolEffect(.replace) : .identity)
                .animation(motion.snappy, value: systemName)
                .font(.system(size: symbolSize, weight: .bold))
                .foregroundStyle(HudGlass.symbol)
                .frame(width: size, height: size)
                .contentShape(Circle())
                .modifier(HudButtonSurface(opaque: reduceTransparency))
                .overlay {
                    HoverFillOverlay(kind: .circle, color: NSColor.white.withAlphaComponent(0.10), activeAlways: true)
                }
        }
        .buttonStyle(.plain)
        .help(helpText ?? accessibilityLabel)
        .accessibilityLabel(accessibilityLabel)
    }
}

/// Concentric rounded menu-bar action with hover and press fills.
struct MenuBarHoverButtonStyle: ButtonStyle {
    var fillOpacity: CGFloat = 0.08

    func makeBody(configuration: Configuration) -> some View {
        MenuBarHoverButtonBody(configuration: configuration, fillOpacity: fillOpacity)
    }
}

private struct MenuBarHoverButtonBody: View {
    let configuration: ButtonStyle.Configuration
    let fillOpacity: CGFloat
    @Environment(\.roseMotion) private var motion
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        configuration.label
            .font(.caption)
            .padding(.horizontal, 6)
            .padding(.vertical, 4)
            .frame(minHeight: 24)
            .background {
                RoundedRectangle(cornerRadius: HudGlass.menuButtonRadius, style: .continuous)
                    .fill(isEnabled && configuration.isPressed ? Color.primary.opacity(0.16) : Color.clear)
                if isEnabled && !configuration.isPressed {
                    HoverFillOverlay(
                        kind: .roundedRect(HudGlass.menuButtonRadius),
                        color: NSColor.labelColor.withAlphaComponent(fillOpacity), activeAlways: true
                    )
                }
            }
            .contentShape(RoundedRectangle(cornerRadius: HudGlass.menuButtonRadius, style: .continuous))
            .animation(configuration.isPressed ? nil : motion.feedback, value: configuration.isPressed)
    }
}

enum HoverFillKind {
    case circle
    case roundedRect(CGFloat)
}

/// AppKit hover fill so Command Line Tools builds do not need SwiftUI `@State` macros.
struct HoverFillOverlay: NSViewRepresentable {
    var kind: HoverFillKind
    var color: NSColor
    var border: NSColor? = nil
    var activeAlways = false
    var sheen = false
    @Environment(\.rosePalette) private var palette
    @Environment(\.roseMotion) private var motion

    func makeNSView(context: Context) -> HoverFillView {
        let view = HoverFillView()
        view.activeAlways = activeAlways
        view.alphaValue = 0
        return view
    }

    func updateNSView(_ nsView: HoverFillView, context: Context) {
        nsView.kind = kind
        nsView.fillColor = color
        nsView.borderColor = border
        nsView.animatesHover = motion.enabled
        nsView.tracksSheen = sheen && motion.enabled && !palette.opaque
        if nsView.alphaValue > 0 { nsView.needsDisplay = true }
    }
}

final class HoverFillView: NSView {
    var kind: HoverFillKind = .circle
    var fillColor: NSColor = .clear
    var borderColor: NSColor?
    var activeAlways = false
    var animatesHover = false
    private var tracking: NSTrackingArea?
    private var highlight: CGPoint?
    var tracksSheen = false {
        didSet {
            guard oldValue != tracksSheen else { return }
            highlight = nil
            if let tracking { removeTrackingArea(tracking) }
            tracking = nil
            updateTrackingAreas()
        }
    }

    override var isOpaque: Bool { false }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        super.viewWillMove(toWindow: newWindow)
        NotificationCenter.default.removeObserver(self, name: NSWindow.didResignKeyNotification, object: window)
        clearHover()
        if let newWindow, !activeAlways {
            NotificationCenter.default.addObserver(self, selector: #selector(clearHover),
                                                   name: NSWindow.didResignKeyNotification, object: newWindow)
        }
    }

    @objc private func clearHover() {
        alphaValue = 0
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        guard tracking == nil else { return }
        var options: NSTrackingArea.Options = [
            .mouseEnteredAndExited, activeAlways ? .activeAlways : .activeInKeyWindow, .inVisibleRect
        ]
        if tracksSheen { options.insert(.mouseMoved) }
        let area = NSTrackingArea(
            rect: bounds,
            options: options,
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        if tracksSheen { highlight = convert(event.locationInWindow, from: nil) }
        needsDisplay = true
        showHover(true)
    }

    override func mouseMoved(with event: NSEvent) {
        guard tracksSheen else { return }
        highlight = convert(event.locationInWindow, from: nil)
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        showHover(false)
    }

    private func showHover(_ visible: Bool) {
        let alpha: CGFloat = visible ? 1 : 0
        guard animatesHover else {
            alphaValue = alpha
            return
        }
        NSAnimationContext.runAnimationGroup { context in
            context.duration = RoseMotion.feedbackDuration
            context.timingFunction = CAMediaTimingFunction(name: .easeOut)
            animator().alphaValue = alpha
        }
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        nil
    }

    override func draw(_ dirtyRect: NSRect) {
        fillColor.setFill()
        let path: NSBezierPath
        switch kind {
        case .circle:
            path = NSBezierPath(ovalIn: bounds.insetBy(dx: 0.5, dy: 0.5))
        case .roundedRect(let radius):
            path = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: radius, yRadius: radius)
        }
        path.fill()
        if let borderColor {
            borderColor.setStroke()
            path.lineWidth = 1
            path.stroke()
        }
        guard let highlight, let context = NSGraphicsContext.current?.cgContext else { return }
        let dark = effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let color = dark ? NSColor.white : NSColor.systemBlue
        // Limit pointer redraws to these small AppKit overlays.
        func sheen(_ opacity: CGFloat, border: Bool) {
            guard let gradient = NSGradient(starting: color.withAlphaComponent(opacity),
                                            ending: color.withAlphaComponent(0)) else { return }
            context.saveGState()
            context.addPath(path.cgPath)
            if border {
                context.setLineWidth(1.5)
                context.replacePathWithStrokedPath()
            }
            context.clip()
            gradient.draw(fromCenter: highlight, radius: 0, toCenter: highlight,
                          radius: bounds.width * 0.55, options: [])
            context.restoreGState()
        }
        sheen(dark ? 0.11 : 0.09, border: false)
        sheen(0.42, border: true)
    }
}

/// Drags the hosting NSWindow when clicked in empty custom titlebar/toolbar space.
struct WindowDragArea: NSViewRepresentable {
    func makeNSView(context: Context) -> WindowDragView {
        WindowDragView()
    }

    func updateNSView(_ nsView: WindowDragView, context: Context) {}
}

final class WindowDragView: NSView {
    override var mouseDownCanMoveWindow: Bool { true }

    override func mouseDown(with event: NSEvent) {
        window?.performDrag(with: event)
    }
}

extension EnvironmentValues {
    var rosePalette: RosePalette {
        RosePalette(colorScheme: colorScheme, reduceTransparency: accessibilityReduceTransparency,
                    increasedContrast: colorSchemeContrast == .increased)
    }
}

struct RosePalette {
    static let skyBlue: UInt32 = 0x38BDF8

    enum Accent { case rose, roseDeep, switchTrack, moss, cyan, amber }

    let colorScheme: ColorScheme
    let reduceTransparency: Bool
    var increasedContrast = false
    var opaque: Bool { reduceTransparency || increasedContrast }
    var dark: Bool { colorScheme == .dark }

    func rgb(_ accent: Accent) -> UInt32 {
        switch (accent, dark) {
        case (.rose, true), (.roseDeep, true), (.switchTrack, true): Self.skyBlue
        case (.rose, false), (.roseDeep, false), (.switchTrack, false): 0x005BC5
        case (.moss, true): 0x62DBAB
        case (.moss, false): 0x116445
        case (.cyan, true): 0x69C9FF
        case (.cyan, false): 0x0B6EA8
        case (.amber, true): 0xFBBF24
        case (.amber, false): 0x854D00
        }
    }

    static func color(_ rgb: UInt32) -> Color {
        Color(red: Double((rgb >> 16) & 255) / 255,
              green: Double((rgb >> 8) & 255) / 255,
              blue: Double(rgb & 255) / 255)
    }

    var canvas: Color { Self.color(dark ? 0x07090D : 0xEEF2F8) }
    var label: Color { Self.color(dark ? 0xF3F7FB : 0x092F43) }
    var supportingText: Color {
        increasedContrast ? label : Self.color(dark ? 0xB7C0CF : 0x515C6C)
    }
    var inactiveSwitchTrack: Color { Self.color(dark ? 0x687589 : 0x808B9A) }
    var action: Color { Self.color(rgb(.rose)) }
    var onAction: Color { Self.color(dark ? 0x092137 : 0xFFFFFF) }
    var danger: Color { Self.color(dark ? 0xFB8297 : 0xAA243D) }
    var sidebarFill: Color { cardFill }
    var hairline: Color {
        (dark ? Color.white : .black).opacity(increasedContrast ? 0.48 : (dark ? 0.14 : 0.13))
    }
    var activeFill: Color { action.opacity(dark ? 0.16 : 0.10) }
    var activeBorder: Color { action.opacity(increasedContrast ? 0.85 : 0.40) }
    var activeIcon: Color { action }
    var cardFill: Color { Self.color(dark ? 0x11151E : 0xFFFFFF) }
    var cardBorder: Color {
        (dark ? Color.white : .black).opacity(increasedContrast ? 0.55 : (dark ? 0.10 : 0.08))
    }

    static func adaptive(_ accent: Accent) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            let value = Self(colorScheme: dark ? .dark : .light, reduceTransparency: false).rgb(accent)
            return NSColor(srgbRed: CGFloat((value >> 16) & 255) / 255,
                           green: CGFloat((value >> 8) & 255) / 255,
                           blue: CGFloat(value & 255) / 255, alpha: 1)
        })
    }
}

enum RoseGlass {
    static let rose = RosePalette.adaptive(.rose)
    static let switchTrack = RosePalette.adaptive(.switchTrack)
    static let deepRose = RosePalette.adaptive(.roseDeep)
    static let moss = RosePalette.adaptive(.moss)
    static let cyan = RosePalette.adaptive(.cyan)
    static let amber = RosePalette.adaptive(.amber)
    static let outer: CGFloat = 24
    static let inner: CGFloat = 16
    static let keycap: CGFloat = 5
}

struct RoseGlassCard: ViewModifier {
    var tint: Color = .clear
    var strength: Double = 0.04
    var endTint: Color? = nil
    var highlighted = false
    @Environment(\.rosePalette) private var palette

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: RoseGlass.inner)
        content.background {
            shape.fill(palette.cardFill)
            shape.fill(LinearGradient(colors: [tint.opacity(strength), (endTint ?? tint).opacity(strength)],
                                      startPoint: .topLeading, endPoint: .bottomTrailing))
            shape.strokeBorder(LinearGradient(
                colors: [highlighted ? palette.activeBorder : palette.cardBorder, palette.hairline],
                startPoint: .topLeading, endPoint: .bottomTrailing
            ))
        }
    }
}

struct RoseHoverCard: ViewModifier {
    var sheen = false
    var tint = RoseGlass.rose
    var cornerRadius: CGFloat = RoseGlass.inner
    @Environment(\.isEnabled) private var enabled

    func body(content: Content) -> some View {
        content.overlay {
            if enabled {
                let color = NSColor(tint)
                HoverFillOverlay(kind: .roundedRect(cornerRadius),
                                 color: color.withAlphaComponent(0.045),
                                 border: color.withAlphaComponent(0.32), activeAlways: sheen, sheen: sheen)
                    .accessibilityHidden(true)
            }
        }
    }
}

struct RoseStatusDot: View {
    let color: Color
    let active: Bool
    var size: CGFloat = 8
    var glow = false
    @Environment(\.roseMotion) private var motion

    var body: some View {
        Circle().fill(color)
            .frame(width: size, height: size)
            .shadow(color: glow ? color.opacity(0.65) : .clear, radius: 3)
            .background {
                if active && motion.enabled {
                    TimelineView(.animation(minimumInterval: 1.0 / 24)) { timeline in
                        let pulse = (1 + sin(timeline.date.timeIntervalSinceReferenceDate * 3)) / 2
                        Circle().fill(color.opacity(0.15 + pulse * 0.15))
                            .scaleEffect(1.3 + pulse * 0.45)
                    }
                }
            }
            .accessibilityHidden(true)
    }
}

private struct RoseFocusRing: View {
    @Environment(\.isFocused) private var focused

    var body: some View {
        if focused {
            RoundedRectangle(cornerRadius: 7)
                .strokeBorder(RoseGlass.deepRose, lineWidth: 2)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
        }
    }
}

extension View {
    func rosePlainButton() -> some View {
        buttonStyle(RosePlainButtonStyle()).focusEffectDisabled()
    }
}

private struct RosePlainButtonStyle: ButtonStyle {
    @Environment(\.roseMotion) private var motion
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .opacity(enabled ? (configuration.isPressed ? 0.7 : 1) : 0.45)
            .animation(configuration.isPressed ? nil : motion.feedback, value: configuration.isPressed)
            .overlay { RoseFocusRing().padding(-2) }
    }
}

struct RoseCardButtonStyle: ButtonStyle {
    @Environment(\.roseMotion) private var motion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .contentShape(.rect(cornerRadius: RoseGlass.inner))
            .scaleEffect(motion.enabled && configuration.isPressed ? 0.97 : 1)
            .animation(configuration.isPressed ? nil : motion.feedback, value: configuration.isPressed)
    }
}

struct RoseSettingsPage<Content: View>: View {
    @ViewBuilder var content: () -> Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18, content: content)
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .buttonStyle(RosePillButtonStyle())
    }
}

struct RoseSectionCard<Content: View, Header: View, Footer: View>: View {
    var rowPadding: CGFloat = 7
    @ViewBuilder var content: () -> Content
    @Environment(\.rosePalette) private var palette
    @ViewBuilder var header: () -> Header
    @ViewBuilder var footer: () -> Footer

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            header()
                .font(.system(size: 11, weight: .semibold))
                .textCase(.uppercase)
                .tracking(1)
                .foregroundStyle(palette.supportingText)
                .accessibilityAddTraits(.isHeader)
            VStack(alignment: .leading, spacing: 0) {
                Group(subviews: content()) { rows in
                    ForEach(rows) { row in
                        if row.id != rows.first?.id {
                            Rectangle().fill(palette.hairline).frame(height: 1)
                        }
                        row
                            .padding(.vertical, rowPadding)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 3)
            .modifier(RoseGlassCard())
            footer().foregroundStyle(palette.supportingText).font(.system(size: 11))
        }
    }
}

extension RoseSectionCard where Header == Text, Footer == EmptyView {
    init(_ title: String, @ViewBuilder content: @escaping () -> Content) {
        self.init(content: content, header: { Text(title) }, footer: { EmptyView() })
    }
}

struct RoseSettingRow<Control: View>: View {
    let title: String
    @ViewBuilder var control: () -> Control

    var body: some View {
        HStack(spacing: 12) {
            Text(title)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 8)
            control()
        }
    }
}

struct RoseMenuPickerRow<SelectionValue: Hashable, Content: View>: View {
    let title: String
    @Binding var selection: SelectionValue
    @ViewBuilder var content: () -> Content

    init(_ title: String, selection: Binding<SelectionValue>, @ViewBuilder content: @escaping () -> Content) {
        self.title = title
        self._selection = selection
        self.content = content
    }

    var body: some View {
        RoseSettingRow(title: title) {
            Picker(title, selection: $selection, content: content)
                .labelsHidden()
                .pickerStyle(.menu)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: 250, alignment: .trailing)
        }
    }
}

struct RoseSettingSwitch: View {
    let title: String
    @Binding var isOn: Bool

    var body: some View {
        Toggle(title, isOn: $isOn)
            .controlSize(.small)
            .toggleStyle(RoseSwitchStyle(showsLabel: false))
    }
}

struct RoseToggleRow<Accessory: View>: View {
    let title: String
    @Binding var isOn: Bool
    @ViewBuilder var accessory: () -> Accessory
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        HStack(spacing: 8) {
            // The switch supplies the accessible label and keyboard action.
            Text(title)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
                .contentShape(Rectangle())
                .onTapGesture { if enabled { isOn.toggle() } }
                .accessibilityHidden(true)
            accessory()
            RoseSettingSwitch(title: title, isOn: $isOn)
        }
    }
}

extension RoseToggleRow where Accessory == EmptyView {
    init(title: String, isOn: Binding<Bool>) {
        self.init(title: title, isOn: isOn) { EmptyView() }
    }
}

struct RoseTextFieldStyle: ViewModifier {
    @Environment(\.rosePalette) private var palette

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 7)
        content
            .textFieldStyle(.plain)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background {
                if palette.opaque { shape.fill(palette.cardFill) }
                shape.fill(.primary.opacity(0.05))
                shape.strokeBorder(palette.cardBorder)
            }
    }
}

struct RosePillButtonStyle: ButtonStyle {
    enum Tone { case neutral, rose, moss, amber, destructive }

    var tone: Tone = .neutral
    var glass = false
    @Environment(\.isEnabled) private var enabled
    @Environment(\.rosePalette) private var palette
    @Environment(\.roseMotion) private var motion

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: 8)
        let primary = tone == .rose
        let color: Color = switch tone {
        case .neutral: .primary
        case .rose: palette.onAction
        case .moss: RoseGlass.moss
        case .amber: RoseGlass.amber
        case .destructive: palette.danger
        }
        let interactionColor = primary ? palette.label : color
        return surface(configuration.label
            .font(.caption.weight(.semibold))
            .foregroundStyle(color)
            .lineLimit(1)
            .minimumScaleFactor(0.85)
            .padding(.horizontal, 9)
            .padding(.vertical, 5)
            .background {
                shape.fill(primary ? palette.action : palette.cardFill)
                shape.fill(interactionColor.opacity(configuration.isPressed ? 0.16 : (primary ? 0 : 0.07)))
                shape.strokeBorder(color.opacity(0.18))
                if enabled {
                    HoverFillOverlay(kind: .roundedRect(8),
                                     color: NSColor(interactionColor).withAlphaComponent(0.08),
                                     border: NSColor(color).withAlphaComponent(0.20))
                }
            }, in: shape)
            .contentShape(shape)
            .opacity(enabled ? 1 : 0.45)
            .scaleEffect(motion.enabled && configuration.isPressed ? 0.965 : 1)
            .animation(configuration.isPressed ? nil : motion.feedback, value: configuration.isPressed)
    }

    @ViewBuilder
    private func surface<Label: View>(_ label: Label, in shape: RoundedRectangle) -> some View {
        #if compiler(>=6.2)
        if #available(macOS 26.0, *), glass && tone != .rose && !palette.opaque {
            label.glassEffect(.regular.interactive(enabled && motion.enabled), in: shape)
        } else {
            label
        }
        #else
        label
        #endif
    }
}

struct RoseSwitchStyle: ToggleStyle {
    @Environment(\.roseMotion) private var motion
    var showsLabel = true
    @Environment(\.rosePalette) private var palette

    func makeBody(configuration: Configuration) -> some View {
        HStack {
            if showsLabel {
                configuration.label
                Spacer(minLength: 8)
            }
            Button {
                configuration.isOn.toggle()
            } label: {
                Capsule()
                    .fill(configuration.isOn ? RoseGlass.switchTrack : palette.inactiveSwitchTrack)
                    .frame(width: 36, height: 20)
                    .overlay {
                        Circle().fill(configuration.isOn ? palette.onAction : .white).frame(width: 16, height: 16)
                            .offset(x: configuration.isOn ? 8 : -8)
                    }
                    .animation(motion.glide, value: configuration.isOn)
                    .frame(minHeight: 28)
                    .contentShape(Rectangle())
            }
            .rosePlainButton()
        }
        .accessibilityRepresentation {
            Toggle(isOn: configuration.$isOn) { configuration.label }
                .toggleStyle(.switch)
        }
    }
}

struct RoseSegmentedPill<Value: Hashable>: View {
    let title: String
    @Binding var selection: Value
    let options: [Value]
    let label: (Value) -> String
    @Namespace private var selectionGeometry
    @Environment(\.roseMotion) private var motion
    @Environment(\.rosePalette) private var palette

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options, id: \.self) { value in
                Button { selection = value } label: {
                    Text(label(value))
                        .font(.caption.weight(.medium))
                        .lineLimit(1)
                        .minimumScaleFactor(0.85)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .foregroundStyle(selection == value ? palette.label : Color.secondary)
                        .background {
                            if selection == value {
                                Capsule().fill(palette.activeFill)
                                    .overlay(Capsule().strokeBorder(palette.activeBorder))
                                    .matchedGeometryEffect(id: "selection", in: selectionGeometry)
                                    .transition(.identity)
                            } else {
                                HoverFillOverlay(kind: .roundedRect(20),
                                                 color: NSColor.labelColor.withAlphaComponent(0.07))
                                    .accessibilityHidden(true)
                            }
                        }
                        .contentShape(Capsule())
                }
                .rosePlainButton()
                .accessibilityAddTraits(selection == value ? .isSelected : [])
            }
        }
        .padding(3)
        .background(palette.cardFill, in: Capsule())
        .overlay(Capsule().strokeBorder(palette.cardBorder))
        .animation(motion.glide, value: selection)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(title)
    }
}

struct RoseWaveformMeter: View {
    let level: Float
    let title: String
    @Environment(\.roseMotion) private var motion

    var body: some View {
        let fraction = Double(min(1, max(0, level * 3.4)))
        let contour = [0.25, 0.45, 0.65, 0.85, 1, 0.78, 0.60, 0.42, 0.24]
        HStack(spacing: 3) {
            ForEach(contour.indices, id: \.self) { index in
                Capsule().fill(.linearGradient(colors: [RoseGlass.rose, RoseGlass.deepRose],
                                               startPoint: .top, endPoint: .bottom))
                    .frame(width: 3, height: 3 + 15 * fraction * contour[index])
                    .opacity(fraction > 0 ? 0.9 : 0.35)
                    .shadow(color: RoseGlass.rose.opacity(fraction > 0.17 ? 0.40 : 0), radius: 3)
                    .animation(motion.meter, value: fraction)
            }
        }
        .frame(height: 18)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(title)
        .accessibilityValue(fraction.formatted(.percent))
    }
}

enum CompactRelativeTime {
    static func format(_ date: Date, relativeTo now: Date, language: AppLanguage) -> String {
        let elapsed = max(0, now.timeIntervalSince(date))
        let russian = language == .ru
        if elapsed < 60 { return russian ? "сейчас" : "now" }
        if elapsed < 3600 { return "\(Int(elapsed / 60))" + (russian ? "м" : "m") }
        if elapsed < 86400 { return "\(Int(elapsed / 3600))" + (russian ? "ч" : "h") }
        return "\(Int(elapsed / 86400))" + (russian ? "д" : "d")
    }
}

private enum RoseSuspendedKey: EnvironmentKey {
    static let defaultValue = false
}

struct RecordingElapsed: View {
    @Environment(\.roseMotion) private var motion
    let start: Date
    @Environment(\.roseSuspended) private var suspended

    var body: some View {
        if suspended {
            Text(Self.label(seconds: Date.now.timeIntervalSince(start)))
        } else {
            TimelineView(.periodic(from: start, by: 1)) { tick in
                let seconds = max(0, tick.date.timeIntervalSince(start).rounded(.down))
                Text(Self.label(seconds: seconds))
                    .contentTransition(motion.enabled ? .numericText(value: seconds) : .identity)
                    .animation(motion.snappy, value: seconds)
            }
        }
    }

    static func label(seconds: TimeInterval) -> String {
        let elapsed = max(0, Int(seconds))
        return String(format: "%ld:%02ld", elapsed / 60, elapsed % 60)
    }
}

struct RosePillChip: View {
    let text: String
    var color: Color? = nil
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let color = color ?? (scheme == .dark ? RoseGlass.rose : RoseGlass.deepRose)
        Text(text)
            .font(.caption.weight(.medium))
            .foregroundStyle(color)
            .lineLimit(1)
            .minimumScaleFactor(0.85)
            .help(text)
            .padding(.horizontal, 7)
            .padding(.vertical, 3)
            .background(color.opacity(0.09), in: Capsule())
            .overlay(Capsule().strokeBorder(color.opacity(0.4)))
    }
}

struct KeycapBadge: View {
    let binding: String
    @Environment(\.strings) private var t
    @Environment(\.rosePalette) private var palette

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: RoseGlass.keycap)
        Text(ShortcutKeyFormatter.displayName(for: binding, language: t.language))
            .font(.system(.caption, design: .rounded, weight: .semibold))
            .lineLimit(1).minimumScaleFactor(0.75)
            .padding(.horizontal, 7).padding(.vertical, 3)
            .background {
                shape.fill(palette.cardFill)
                shape.strokeBorder(palette.cardBorder)
            }
    }
}

extension EnvironmentValues {
    var roseSuspended: Bool {
        get { self[RoseSuspendedKey.self] }
        set { self[RoseSuspendedKey.self] = newValue }
    }

    var roseMotion: RoseMotion {
        RoseMotion(reduceMotion: accessibilityReduceMotion || roseSuspended)
    }
}
