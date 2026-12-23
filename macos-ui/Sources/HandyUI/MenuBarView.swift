import AppKit
import SwiftUI

struct MenuBarView: View {
    @Bindable var hud: HudState
    @Bindable var menu: MenuBarModel
    let client: ControlApiClient
    var onOpenWindow: (@MainActor (String) -> Void)? = nil
    @Environment(\.rosePalette) private var palette
    @Environment(\.roseMotion) private var motion

    private var t: L10n { menu.appearance.strings }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 7) {
                RoseStatusDot(color: hud.connected ? RoseGlass.moss : RoseGlass.amber,
                              active: false, size: 7, glow: hud.connected)
                Text("Handy").font(.headline)
                    .accessibilityValue(hud.connected ? t("Connected") : t("Offline"))
                if let phase = hud.menuPhaseLabel, phase != t("Recording") {
                    Text(phase).font(.caption).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                if let profile = hud.snapshot.profile ?? menu.activeProfileName, !profile.isEmpty {
                    RosePillChip(text: t("Profile") + ": " + profile)
                }
            }
            if let error = menu.lastError ?? menu.refreshError ?? menu.historyError {
                HStack {
                    Text(t(error)).font(.caption).lineLimit(3).help(t(error))
                    Spacer(minLength: 0)
                    if menu.lastError != nil {
                        Button(t("Dismiss")) { menu.lastError = nil }
                    } else {
                        Button(t("Retry")) { Task { await menu.refresh(client: client) } }
                            .disabled(menu.refreshing)
                    }
                }
                .buttonStyle(MenuBarHoverButtonStyle())
                .foregroundStyle(RoseGlass.amber)
            }
            HStack(spacing: 8) {
                tile(voice: false)
                tile(voice: true)
            }
            .disabled(!hud.connected || menu.pending != nil)
            MenuBarControls(menu: menu, client: client)
            MenuBarRecents(menu: menu, client: client)
            Rectangle().fill(palette.hairline).frame(height: 1)
            HStack(spacing: 4) {
                let studio = MainWindowSection.voiceMode
                Button(t(studio.title) + " " + MenuShortcuts.voiceStudio.menuHint) {
                    openWindow(target: "voice-canvas")
                }
                .keyboardShortcut(MenuShortcuts.voiceStudio)
                .accessibilityLabel(t("Open Voice Studio"))
                Spacer(minLength: 0)
                Button { openWindow(target: "settings") } label: {
                    Text(t("Settings") + " " + MenuShortcuts.settings.menuHint)
                }
                .accessibilityLabel(t("Settings"))
                .keyboardShortcut(MenuShortcuts.settings)
                .help(t("Settings") + "  " + MenuShortcuts.settings.menuHint)
                Spacer(minLength: 0)
                Button { NSApp.terminate(nil) } label: {
                    Text(t("Quit") + " " + MenuShortcuts.quit.menuHint).foregroundStyle(.secondary)
                }
                .keyboardShortcut(MenuShortcuts.quit)
                .accessibilityLabel(t("Quit Handy"))
                .help(t("Quit Handy") + "  " + MenuShortcuts.quit.menuHint)
            }
            .buttonStyle(MenuBarHoverButtonStyle())
            .lineLimit(1)
            .minimumScaleFactor(0.82)
        }
        .padding(11)
        .frame(width: 300)
        .background(palette.cardFill)
        .handyAppearance(menu.appearance)
        .environment(\.roseSuspended, !menu.visible)
        .onAppear { menu.visible = true }
        .onDisappear { menu.visible = false }
        .task {
            await menu.refreshIfStale(client: client)
        }
    }

    private func tile(voice: Bool) -> some View {
        let active = voice ? hud.snapshot.voiceActive : hud.statusIsRecording
        let color = palette.action
        let shape = RoundedRectangle(cornerRadius: RoseGlass.inner)
        let key = voice ? "voice_mode" : menu.dictationBinding
        let title = voice ? t(active ? "End conversation" : "Start conversation") : t(active ? "Dictating" : "Dictate")
        return Button {
            Task {
                await menu.perform(voice ? .voice : .dictate) {
                    if voice {
                        if active { _ = try await client.stopConversation() }
                        else { _ = try await client.startConversation() }
                    } else {
                        _ = try await client.toggleDictation(binding: key)
                    }
                }
            }
        } label: {
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    if menu.pending == (voice ? .voice : .dictate) {
                        ProgressView().controlSize(.small)
                    } else {
                        tileSymbol(voice: voice, active: active)
                            .font(.system(size: 17, weight: .semibold)).foregroundStyle(color)
                            .accessibilityHidden(true)
                    }
                    Spacer(minLength: 2)
                    KeycapBadge(binding: menu.settings?.bindings?[key]?.currentBinding ?? "")
                }
                Text(title).font(.subheadline.weight(.semibold)).lineLimit(1).minimumScaleFactor(0.8)
                Group {
                    if !voice, let start = hud.recordingStart {
                        HStack(spacing: 3) {
                            RecordingElapsed(start: start)
                            Text("· " + t("Stop"))
                        }
                    } else {
                        Text(voice ? "Hermes · " + t.mode(menu.settings?.voiceHermesMode ?? "hybrid") :
                             LanguageCatalog.displayName(for: menu.selectedLanguage, language: t.language))
                    }
                }
                .font(.caption.monospacedDigit()).foregroundStyle(.secondary).lineLimit(1).minimumScaleFactor(0.8)
            }
            .padding(9)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background {
                shape.fill(palette.canvas)
                shape.fill(color.opacity(active ? 0.15 : 0.06))
                shape.strokeBorder(color.opacity(active || palette.increasedContrast ? 0.72 : 0.32))
            }
            .modifier(RoseHoverCard(sheen: true, tint: color, cornerRadius: RoseGlass.inner))
            .contentShape(shape)
        }
        .buttonStyle(RoseCardButtonStyle())
        .accessibilityHint(voice ? t(MainWindowSection.voiceMode.title) : t(active ? "Stop" : "Dictate"))
        .help(voice ? title : (active ? t("Stop") + " · " + title : title))
    }

    @ViewBuilder
    private func tileSymbol(voice: Bool, active: Bool) -> some View {
        if voice {
            MenuVoiceSymbol(hud: hud)
        } else {
            Image(systemName: active ? "stop.circle.fill" : "mic")
                .contentTransition(motion.enabled ? .symbolEffect(.replace.downUp) : .identity)
                .symbolEffect(.breathe.pulse, isActive: active && motion.enabled)
                .animation(motion.snappy, value: active)
        }
    }

    private func openWindow(target: String) {
        if let onOpenWindow {
            onOpenWindow(target)
        } else {
            Task {
                do { _ = try await client.openWindow(target: target) }
                catch { menu.lastError = MainWindowModel.errorMessage(error) }
            }
        }
    }
}

private struct MenuVoiceSymbol: View {
    let hud: HudState
    @Environment(\.roseMotion) private var motion

    var body: some View {
        Image(systemName: "waveform.circle")
            .symbolEffect(.variableColor.iterative, isActive: motion.enabled && hud.voiceSymbolAnimating)
    }
}

extension HudState {
    var statusIsRecording: Bool {
        isRecordingLike || snapshot.phase == "recording"
    }
}
