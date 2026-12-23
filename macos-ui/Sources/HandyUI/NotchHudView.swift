import SwiftUI

/// Dark translucent capsule / notch HUD matching Handy's overlay language:
/// audio waveform, live partial + translation, phase chrome, voice controls.
struct NotchHudView: View {
    @Bindable var state: HudState
    let client: ControlApiClient
    @Bindable var chrome: NotchChrome
    var onOpenWindow: (@MainActor (String) -> Void)? = nil
    @Environment(\.roseMotion) private var motion
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    private var t: L10n { state.appearance.strings }
    private let accent = RoseGlass.rose
    private let hairline = Color.white.opacity(0.10)
    private let muted = Color.white.opacity(0.62)

    var body: some View {
        hud
            .contentShape(Rectangle())
            .environment(\.colorScheme, .dark)
            .handyAppearance(state.appearance, darkHUD: true)
    }

    private var hud: some View {
        ZStack {
            hudContent
                .id(state.hudContent)
                .transition(motion.enabled && state.motionEnabled ? HudTransition.swap : .identity)
        }
        .animation(motion.enabled && state.motionEnabled ? NotchLayout.morph : nil, value: state.hudContent)
        .clipped()
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: chrome.hasNotch ? .bottom : .center)
        .padding(.horizontal, chrome.hasNotch ? NotchSilhouette.ear : 0)
        .padding(.top, chrome.hasNotch ? chrome.notchInset : 0)
        .background {
            if chrome.hasNotch {
                NotchSilhouette().fill(.black)
            } else if state.hudContent == .live {
                Color.clear
                    .hudGlass(in: RoundedRectangle(cornerRadius: HudGlass.liveCornerRadius, style: .continuous),
                              reduceTransparency: reduceTransparency)
            } else {
                Color.clear.hudGlass(in: Capsule(), reduceTransparency: reduceTransparency)
            }
        }
    }

    @ViewBuilder
    private var hudContent: some View {
        switch state.hudContent {
        case .hidden:
            EmptyView()
        case .voice:
            voicePill
        case .secure:
            securePill
        case .notice:
            noticePill
        case .working:
            workingPill
        case .completed:
            HStack(spacing: 6) {
                CompletionMark(animated: motion.enabled && state.motionEnabled)
                Text(state.completionLabel)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white)
            }
            .frame(height: 40)
        case .live:
            livePanel
        case .recording:
            recordingPill
        case .correctionSuggestion:
            correctionSuggestionPill
        }
    }

    @ViewBuilder
    private var correctionSuggestionPill: some View {
        if let suggestion = state.correctionSuggestion {
            HStack(spacing: 6) {
                Text("\(suggestion.mistaken) → \(suggestion.corrected)")
                    .font(.callout.weight(.medium))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
                    .truncationMode(.middle)
                Button(t("Add")) {
                    Task {
                        if (try? await client.acceptPassiveCorrection(id: suggestion.id)) != nil {
                            state.dismissCorrectionSuggestionLocally(id: suggestion.id)
                        }
                    }
                }
                .buttonStyle(.plain)
                .font(.caption.weight(.semibold))
                .foregroundStyle(accent)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(Capsule().fill(accent.opacity(0.18)))
                .help(t("Add correction"))
                .accessibilityLabel(t("Add correction"))
                Button {
                    state.dismissCorrectionSuggestionLocally(id: suggestion.id)
                    Task { _ = try? await client.dismissPassiveCorrection(id: suggestion.id) }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(muted)
                        .frame(width: 22, height: 22)
                }
                .buttonStyle(.plain)
                .help(t("Dismiss"))
                .accessibilityLabel(t("Dismiss"))
            }
            .padding(.horizontal, 12)
            .frame(height: 40)
        }
    }

    private var recordingPill: some View {
        HStack(spacing: 8) {
            recordingDot
            waveform
            modeBadges
            cancelButton
        }
        .padding(.horizontal, 12)
        .frame(height: 40)
    }

    private var workingPill: some View {
        HStack(spacing: 8) {
            workingIndicator
            workingDescription
            Spacer(minLength: 0)
            cancelButton
        }
        .padding(.horizontal, 12)
        .frame(height: 40)
    }

    @ViewBuilder
    private var workingDescription: some View {
        Text(state.workingLabel)
            .font(.callout.weight(.medium))
            .foregroundStyle(muted)
            .lineLimit(1)
            .minimumScaleFactor(0.85)
        if state.showLocalBadge { modeBadge(t("Local"), isProfile: false) }
    }

    private var recordingDot: some View {
        RoseStatusDot(color: accent, active: state.motionEnabled && state.isRecordingLike, size: 7)
    }

    @ViewBuilder
    private var workingIndicator: some View {
        if motion.enabled && state.motionEnabled {
            ProgressView()
                .controlSize(.small)
                .tint(accent)
        } else {
            Image(systemName: "arrow.clockwise")
                .foregroundStyle(accent)
        }
    }

    private var livePanel: some View {
        VStack(alignment: .leading, spacing: 0) {
            HudTranscript(state: state)
            Divider().overlay(hairline)
            HStack(spacing: 8) {
                if state.isWorking {
                    workingIndicator
                    workingDescription
                } else {
                    recordingDot
                    waveform
                    modeBadges
                }
                Spacer(minLength: 0)
                if let start = state.recordingStart {
                    RecordingElapsed(start: start)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(muted)
                        .fixedSize()
                }
                if state.noticeVisible {
                    noticeBadge
                }
                cancelButton
            }
            .padding(.horizontal, 12)
            .frame(height: 40)
        }
    }

    private var noticePill: some View {
        Button {
            state.dismissNoticeLocally()
        } label: {
            HStack(spacing: 7) {
                noticeBadge
                Text(state.noticeTitle)
                    .font(.callout.weight(.medium))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .minimumScaleFactor(0.80)
            }
            .padding(.horizontal, 13)
            .frame(height: 40)
        }
        .buttonStyle(.plain)
        .help(t("Dismiss notice"))
        .accessibilityLabel(state.noticeTitle)
    }

    private var securePill: some View {
        Button { state.dismissSecureWarning() } label: {
            HStack(spacing: 8) {
                Image(systemName: "lock.fill")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(RoseGlass.amber)
                Text(t("Secure Input"))
                    .font(.callout.weight(.medium))
                    .foregroundStyle(.white)
            }
            .padding(.horizontal, 14)
            .frame(height: 40)
        }
        .buttonStyle(.plain)
        .help(t("Dismiss notice"))
        .accessibilityLabel(t("Secure Input"))
    }

    private var voicePill: some View {
        HStack(spacing: 10) {
            Button {
                openVoiceStudio()
            } label: {
                VoiceOrb(phase: state.voiceOrbPhase, hud: state, diameter: 32, allowsMotion: state.motionEnabled)
            }
            .buttonStyle(.plain)
            .help(t("Open Voice Studio"))
            .accessibilityLabel(t("Open Voice Studio"))
            VStack(alignment: .leading, spacing: 1) {
                Text(state.voiceStatusLabel)
                    .font(.callout.weight(.semibold))
                    .foregroundStyle(.white)
                Text(t.mode(state.snapshot.voiceMode))
                    .font(.caption2)
                    .foregroundStyle(muted)
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
                    .contentTransition(motion.enabled ? .interpolate : .identity)
                    .animation(motion.snappy, value: state.snapshot.voiceMode)
            }
            Spacer(minLength: 0)
            if state.snapshot.hermesPendingCount > 0 {
                Button {
                    openVoiceStudio()
                } label: {
                    HStack(spacing: 3) {
                        Text("\(state.snapshot.hermesPendingCount)")
                        Image(systemName: "bolt.fill")
                    }
                        .font(.caption.weight(.bold))
                        .foregroundStyle(.black)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .frame(minWidth: 26, minHeight: 26)
                        .background(Capsule().fill(RoseGlass.amber))
                }
                .buttonStyle(.plain)
                .help(state.snapshot.hermesSummary ?? t("Hermes approval pending"))
                .accessibilityLabel(t("Hermes approval pending") + ", \(state.snapshot.hermesPendingCount)")
            }
            HStack(spacing: 8) {
                HudGlassIconButton(
                    systemName: state.snapshot.voicePaused ? "play.fill" : "pause.fill",
                    accessibilityLabel: state.snapshot.voicePaused ? t("Resume conversation") : t("Pause conversation"),
                    size: 28,
                    reduceTransparency: reduceTransparency
                ) {
                    Task {
                        if state.snapshot.voicePaused {
                            _ = try? await client.resumeConversation()
                        } else {
                            _ = try? await client.pauseConversation()
                        }
                    }
                }
                HudGlassIconButton(
                    systemName: "xmark",
                    accessibilityLabel: t("End conversation"),
                    size: 28,
                    reduceTransparency: reduceTransparency
                ) {
                    Task { _ = try? await client.stopConversation() }
                }
            }
            .handyGlassGroup(spacing: 12, opaque: reduceTransparency)
        }
        .padding(.horizontal, 10)
        .frame(height: 48)
    }

    private func openVoiceStudio() {
        if let onOpenWindow {
            onOpenWindow("voice-canvas")
        } else {
            Task { try? await client.openWindow(target: "voice-canvas") }
        }
    }

    private var waveform: some View {
        HudWaveform(state: state)
    }

    private var modeBadges: some View {
        let labels = state.modeBadgeLabels
        return Group {
            if !labels.isEmpty {
                HStack(spacing: 4) {
                    ForEach(Array(labels.enumerated()), id: \.offset) { index, label in
                        ZStack {
                            modeBadge(label, isProfile: index == 0 && label == state.snapshot.profile)
                                .id(label)
                                .transition(badgeTransition)
                        }
                        .transition(badgeTransition)
                    }
                }
                .transition(badgeTransition)
            }
        }
        .animation(motion.snappy, value: labels)
    }

    private var badgeTransition: AnyTransition {
        motion.enabled ? .opacity.combined(with: .scale(scale: 0.92)) : .identity
    }

    @ViewBuilder
    private func modeBadge(_ label: String, isProfile: Bool) -> some View {
        if isProfile {
            RosePillChip(text: label).frame(maxWidth: 96)
        } else {
            Text(label)
                .font(.caption.weight(.semibold))
                .lineLimit(1)
                .foregroundStyle(muted)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Capsule().fill(Color.white.opacity(0.08)))
        }
    }

    private var cancelButton: some View {
        HudGlassIconButton(
            systemName: "xmark",
            accessibilityLabel: t("Cancel dictation"),
            size: 26,
            reduceTransparency: reduceTransparency
        ) {
            Task { _ = try? await client.cancel() }
        }
    }

    private var noticeBadge: some View {
        Image(systemName: state.snapshot.noticeLevel == "warning" ? "exclamationmark.triangle.fill" : "xmark.octagon.fill")
            .font(.system(size: 12, weight: .semibold))
            .foregroundStyle(state.snapshot.noticeLevel == "warning" ? RoseGlass.amber : Color.red.opacity(0.9))
            .accessibilityLabel(t(state.snapshot.noticeLevel == "warning" ? "Warning" : "Error") + ": " + state.noticeTitle)
    }
}

private struct HudWaveform: View {
    let state: HudState
    @Environment(\.roseMotion) private var motion
    @Environment(\.rosePalette) private var palette

    var body: some View {
        let bars = state.waveformBars
        Canvas { context, size in
            var path = Path()
            for (index, bar) in bars.enumerated() {
                let height = 3 + CGFloat(bar) * 15
                let rect = CGRect(x: CGFloat(index) * 7, y: (size.height - height) / 2, width: 4, height: height)
                path.addRoundedRect(in: rect, cornerSize: CGSize(width: 2, height: 2))
            }
            let peak = CGFloat(bars.max() ?? 0)
            if peak > 0.55 && !palette.opaque {
                context.addFilter(.shadow(color: RoseGlass.rose.opacity((peak - 0.55) * 1.4), radius: 2))
            }
            let gradient = Gradient(colors: [RosePalette.color(0xB4F5FF), RoseGlass.rose, RosePalette.color(0x447CFF)])
            context.fill(path, with: .linearGradient(gradient, startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
        }
        .frame(width: 60, height: 18)
        .mask {
            if palette.opaque {
                Color.white
            } else {
                LinearGradient(colors: [.white.opacity(0.48), .white, .white, .white.opacity(0.48)],
                               startPoint: .leading, endPoint: .trailing)
            }
        }
        .background {
            if motion.enabled, state.waveformAnimating, let interval = state.waveformInterval {
                TimelineView(.animation(minimumInterval: interval)) { tick in
                    Color.clear.onChange(of: tick.date, initial: true) { _, _ in
                        state.tickWaveform()
                    }
                }
            }
        }
        .accessibilityHidden(true)
    }
}

private struct HudTranscript: View {
    let state: HudState
    @Environment(\.roseMotion) private var motion
    @ViewState private var position = ScrollPosition(edge: .bottom)
    @ViewState private var fade: CGFloat = 0

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                if !state.previewText.isEmpty {
                    LiveTranscriptText(text: state.previewText, animated: motion.enabled && state.motionEnabled)
                        .font(.body.italic())
                        .foregroundStyle(.white)
                }
                if !state.translatedText.isEmpty {
                    LiveTranscriptText(text: state.translatedText, animated: motion.enabled && state.motionEnabled)
                        .font(.callout)
                        .foregroundStyle(.white.opacity(0.62))
                }
                if state.noticeVisible, let detail = state.snapshot.noticeDetail, !detail.isEmpty {
                    Text(detail)
                        .font(.caption)
                        .foregroundStyle(.white.opacity(0.62))
                        .lineLimit(2)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .scrollPosition($position)
        .defaultScrollAnchor(.top, for: .alignment)
        .scrollIndicators(.hidden)
        .onScrollGeometryChange(for: CGFloat.self) { geometry in
            geometry.contentSize.height
        } action: { old, new in
            guard new != old else { return }
            withAnimation(old > 0 && state.motionEnabled ? motion.progress : nil) {
                position.scrollTo(edge: .bottom)
            }
        }
        .onScrollGeometryChange(for: CGFloat.self) { geometry in
            min(1, max(0, (geometry.contentOffset.y + geometry.contentInsets.top) / 18))
        } action: { _, amount in
            fade = amount
        }
        .mask {
            LinearGradient(stops: [
                .init(color: .black.opacity(1 - fade), location: 0),
                .init(color: .black, location: 0.22),
                .init(color: .black, location: 1),
            ], startPoint: .top, endPoint: .bottom)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
}
