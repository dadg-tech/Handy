#if HANDY_PREVIEW
import AppKit
import ImageIO
import UniformTypeIdentifiers
import SwiftUI

// Only expose explicit navigation targets to the browser. Never replay arbitrary
// mouse or keyboard events into the app or the user's desktop.
extension View {
    func previewTarget(_ name: String) -> some View {
        onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { rect in
            LivePreview.targets[name] = [rect.minX, rect.minY, rect.width, rect.height]
        }
    }
}

@main @MainActor
private enum LivePreview {
    static var targets: [String: [CGFloat]] = [:]

    static let voiceSamples: [VoiceOrbPhase] = [.listening, .thinking, .speaking, .paused]

    struct Request: Decodable {
        let section: String
        let language: String
        let theme: String
        let collapsed: Bool
        let hud: String
        let tall: Bool
        let sidebarWidth: CGFloat?
        let rowHeight: CGFloat?
    }

    static func main() {
        guard let path = CommandLine.arguments.dropFirst().first else { exit(1) }
        let directory = URL(fileURLWithPath: path, isDirectory: true)
        setenv("HANDY_UI_IPC_DISCOVERY", "/dev/null", 1)
        let app = NSApplication.shared
        app.setActivationPolicy(.prohibited)
        Task { @MainActor in
            do {
                let data = try Data(contentsOf: directory.appendingPathComponent("request.json"))
                let request = try JSONDecoder().decode(Request.self, from: data)
                try await render(request, in: directory)
                exit(0)
            } catch {
                try? String(describing: error).write(to: directory.appendingPathComponent("error"),
                                                     atomically: true, encoding: .utf8)
                exit(1)
            }
        }
        app.run()
    }

    private static func render(_ request: Request, in directory: URL) async throws {
        let model = sampleModel(request)
        let client = ControlApiClient(enginePID: -1)
        let menu = MenuBarModel(window: model)
        menu.fetchesEnabled = false
        menu.history = model.history
        var size = MainWindowController.initialSize
        if request.tall { size.height = 1800 }
        let demo = request.section == "hud-motion"
        if demo { size = CGSize(width: 520, height: 208) }
        let bounds = CGRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: bounds, styleMask: .borderless, backing: .buffered, defer: false)
        let dark = request.theme == "dark"
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        var view = MainWindowView(model: model, client: client)
        if let width = request.sidebarWidth { view.sidebarWidth = min(264, max(156, width)) }
        if let height = request.rowHeight { view.rowHeight = min(42, max(24, height)) }
        let diagram = request.language == "ru"
            ? "flowchart TD\nA[Запись] --> B[Распознавание]\nB --> C[Вставка]\nB --> D[История]"
            : "flowchart TD\nA[Recording] --> B[Transcription]\nB --> C[Insert text]\nB --> D[History]"
        let root = view
            .environment(\.colorScheme, dark ? .dark : .light)
            .overlay {
                if request.section == "permissions" {
                    Color.black.opacity(0.4)
                    PermissionsOnboardingView(client: client, window: model, model: model.onboarding) {}
                        .handyAppearance(model.appearance)
                } else if request.section == "diagram" {
                    Color.black.opacity(0.4)
                    MermaidViewer(title: model.appearance.strings("Diagram"), document: MermaidDocument.cached(diagram))
                        .frame(width: 740, height: 500)
                        .background(.background, in: RoundedRectangle(cornerRadius: 14))
                        .handyAppearance(model.appearance)
                } else if request.section == "menu-bar" {
                    Color.black.opacity(0.4)
                    MenuBarView(hud: model.hud, menu: menu, client: client)
                        .fixedSize()
                        .clipShape(RoundedRectangle(cornerRadius: 14))
                        .shadow(color: .black.opacity(0.25), radius: 16, y: 6)
                }
            }
            .overlay(alignment: .top) {
                if model.hud.shouldShowHud {
                    let hudSize = NotchLayout.hudSize(for: model.hud)
                    NotchHudView(state: model.hud, client: client, chrome: NotchChrome())
                        .frame(width: hudSize.width, height: hudSize.height)
                        .padding(.top, model.hud.voiceActive ? 156 : NotchLayout.externalTopGap)
                        .padding(.leading, model.hud.voiceActive && !request.collapsed ? view.sidebarWidth : 0)
                }
            }
        let chrome = NotchChrome()
        chrome.hasNotch = true
        chrome.notchInset = 30
        if demo { sampleMotion(model.hud, frame: 0) }
        let host = NSHostingView(rootView: Group {
            if demo {
                MotionSample(hud: model.hud, client: client, chrome: chrome)
            } else {
                root
            }
        }.environment(\.colorScheme, dark ? .dark : .light))
        host.sizingOptions = []
        host.frame = bounds
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        // Allow the nested AppKit hosting views to finish layout.
        try await Task.sleep(for: .milliseconds(240))
        host.layoutSubtreeIfNeeded()
        let output = directory.appendingPathComponent("frame.png")
        if demo && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            try await captureMotion(host: host, hud: model.hud, output: output)
        } else {
            guard let bitmap = host.bitmapImageRepForCachingDisplay(in: bounds) else { throw CocoaError(.fileWriteUnknown) }
            host.cacheDisplay(in: bounds, to: bitmap)
            guard let png = bitmap.representation(using: .png, properties: [:]) else { throw CocoaError(.fileWriteUnknown) }
            try png.write(to: output)
        }
        let t = model.appearance.strings
        var sections = SidebarGroup.allCases.flatMap { $0.sections(debugMode: model.debugMode) }
            .map { ["id": $0.rawValue, "title": t($0.title)] }
        sections.append(["id": "offline", "title": t("Handy Offline")])
        sections.append(["id": "permissions", "title": t("Permissions")])
        sections.append(["id": "hud-motion", "title": "HUD · " + t("Motion preview")])
        sections.append(["id": "diagram", "title": t("Diagram")])
        sections.append(["id": "menu-bar", "title": t("Menu Bar")])
        for phase in voiceSamples {
            sections.append(["id": "voice-" + phase.rawValue, "title": t("Voice Studio") + " · " + t(phase.rawValue.capitalized)])
        }
        sections.append(["id": "hud-live", "title": "HUD · " + t("Recording")])
        sections.append(["id": "completed", "title": "HUD · " + t("Done")])
        let metadata: [String: Any] = [
            "sidebarWidth": view.sidebarWidth, "rowHeight": view.rowHeight,
            "width": size.width, "height": size.height, "targets": targets,
            "sections": sections,
        ]
        try JSONSerialization.data(withJSONObject: metadata).write(to: directory.appendingPathComponent("frame.json"))
    }

    private struct MotionSample: View {
        let hud: HudState
        let client: ControlApiClient
        let chrome: NotchChrome
        @Environment(\.rosePalette) private var palette
        @Environment(\.roseMotion) private var motion

        var body: some View {
            let size = NotchLayout.hudSize(for: hud)
            NotchHudView(state: hud, client: client, chrome: chrome)
                .frame(width: max(196, size.width) + 2 * NotchSilhouette.ear, height: size.height + chrome.notchInset)
                .animation(motion.enabled ? NotchLayout.morph : nil, value: size)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                .background(palette.sidebarFill)
        }
    }

    // Render real SwiftUI frames in the existing offscreen host. No microphone or engine.
    private static func captureMotion(host: NSView, hud: HudState, output: URL) async throws {
        let frames = 108
        guard let destination = CGImageDestinationCreateWithURL(output as CFURL, UTType.png.identifier as CFString,
                                                               frames, nil) else { throw CocoaError(.fileWriteUnknown) }
        CGImageDestinationSetProperties(destination, [
            kCGImagePropertyPNGDictionary: [kCGImagePropertyAPNGLoopCount: 0]
        ] as CFDictionary)
        let start = ContinuousClock.now
        for frame in 0..<frames {
            sampleMotion(hud, frame: frame)
            try await Task.sleep(until: start.advanced(by: .milliseconds(50 * frame + 12)), clock: .continuous)
            try autoreleasepool {
                host.layoutSubtreeIfNeeded()
                guard let bitmap = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { throw CocoaError(.fileWriteUnknown) }
                host.cacheDisplay(in: host.bounds, to: bitmap)
                guard let image = bitmap.cgImage else { throw CocoaError(.fileWriteUnknown) }
                CGImageDestinationAddImage(destination, image, [
                    kCGImagePropertyPNGDictionary: [kCGImagePropertyAPNGDelayTime: 0.05]
                ] as CFDictionary)
            }
        }
        guard CGImageDestinationFinalize(destination) else { throw CocoaError(.fileWriteUnknown) }
    }

    private static func sampleMotion(_ hud: HudState, frame: Int) {
        func send(_ event: UiEvent) {
            hud.apply(envelope: UiEventEnvelope(instanceId: "motion", revision: hud.lastRevision + 1,
                                               generation: 1, event: event))
        }
        switch frame {
        case 0:
            send(.phase(phase: "idle", profile: nil, lang: nil, overlayState: nil))
            hud.snapshot.voiceActive = true
            hud.snapshot.voiceMode = "brainstorm"
            hud.snapshot.voiceStatus = "listening"
        case 21: hud.snapshot.voiceSpeaking = true
        case 40:
            hud.snapshot.voiceActive = false
            hud.snapshot.voiceSpeaking = false
            send(.phase(phase: "recording", profile: nil, lang: nil, overlayState: nil))
        case 55, 62, 69, 76:
            let words = hud.appearance.appLanguage == .ru
                ? ["Обсудим", "новую", "навигацию", "завтра."]
                : ["Let's", "review", "navigation", "tomorrow."]
            send(.partialText(text: words.prefix(1 + (frame - 55) / 7).joined(separator: " "), translated: nil))
        case 83: send(.phase(phase: "transcribing", profile: nil, lang: nil, overlayState: nil))
        case 91: send(.phase(phase: "completed", profile: nil, lang: nil, overlayState: "hidden"))
        default: break
        }
        if frame < 21 || (40..<83).contains(frame) {
            let level = 0.16 + 0.13 * sin(Float(frame) * 0.66)
            hud.apply(micLevel: MicLevel(rms: level, peak: level * 2.5))
        }
    }

    private static func sampleModel(_ request: Request) -> MainWindowModel {
        let model = MainWindowModel()
        let russian = request.language == "ru"
        model.connected = request.section != "offline"
        if !model.connected { model.lastError = MainWindowModel.errorMessage(ControlApiError.discoveryMissing) }
        model.onboarding.status = PermissionsStatus(accessibility: false, microphone: "denied", onboardingCompleted: false)
        let shortcuts = [
            ShortcutBindingInfo(id: "transcribe", name: "Transcribe", description: "Converts your speech into text.",
                                defaultBinding: "option+space", currentBinding: "option+space"),
            ShortcutBindingInfo(id: "transcribe_with_post_process", name: "Transcribe with Post-Processing",
                                description: "Converts your speech into text and applies AI post-processing.",
                                defaultBinding: "option+shift+space", currentBinding: "option+shift+space"),
            ShortcutBindingInfo(id: "edit_selection", name: "Edit Selection",
                                description: "Edit the selected text using a spoken instruction.",
                                defaultBinding: "", currentBinding: "option+e"),
            ShortcutBindingInfo(id: "reedit_last", name: "Re-Edit Last Dictation",
                                description: "Run post-processing again on the last pasted dictation.",
                                defaultBinding: "", currentBinding: ""),
            ShortcutBindingInfo(id: "voice_mode", name: "Voice Mode",
                                description: "Toggle full-duplex Voice Conversation Mode on or off.",
                                defaultBinding: "option+shift+v", currentBinding: "option+shift+v"),
            ShortcutBindingInfo(id: "cancel", name: "Cancel", description: "Cancels the current recording.",
                                defaultBinding: "escape", currentBinding: "escape"),
        ]
        model.settings = SettingsPayload(appLanguage: request.language, debugMode: true, theme: request.theme,
                                         selectedModel: "small", selectedLanguage: "auto", audioFeedback: true,
                                         showTrayIcon: true, bindings: Dictionary(uniqueKeysWithValues: shortcuts.map { ($0.id, $0) }))
        model.selectedSection = MainWindowSection(rawValue: request.section) ?? .general
        model.sidebarCollapsed = request.collapsed
        model.about.version = "Preview"
        model.models = [ModelInfo(
            id: "small", name: "Whisper Small",
            description: russian ? "Диктовка на разных языках" : "Multilingual dictation",
            filename: "small.bin",
            sizeMb: 466, isDownloaded: true, isDownloading: false, partialSize: 0,
            accuracyScore: 0.8, speedScore: 0.9, supportsTranslation: true, isRecommended: true,
            supportedLanguages: ["en", "ru"], supportsLanguageSelection: true, isCustom: false,
            supportsStreaming: true, supportsLanguageDetection: true
        )]
        var available = model.models[0]
        available.id = "medium"
        available.name = "Whisper Medium"
        available.filename = "medium.bin"
        available.isDownloaded = false
        available.isRecommended = false
        available.sizeMb = 1533
        available.accuracyScore = 0.85
        available.speedScore = 0.6
        model.models.append(available)
        let titles = russian ? ["Напоминание", "Встреча команды", "Заметка"] : ["Reminder", "Team meeting", "Quick note"]
        let samples = russian
            ? ["Отправить макеты до пятницы.", "Обсудим новую навигацию на встрече.", "Добавить сочетание клавиш."]
            : ["Send the mockups by Friday.", "Let's review the new navigation at our next meeting.", "Add a keyboard shortcut."]
        let now = Int64(Date.now.timeIntervalSince1970)
        let entries = samples.enumerated().map { index, text in
            HistoryEntry(id: Int64(3 - index), fileName: "", timestamp: now - Int64(index * 600),
                         saved: index == 0, title: titles[index], transcriptionText: text, postProcessRequested: false)
        }
        model.applyHistoryPage(HistoryPage(entries: entries, hasMore: false, nextCursor: nil), query: "", append: false)
        model.hud.connected = model.connected
        model.hud.snapshot.phase = request.hud
        model.hud.waveformBars = [0.2, 0.5, 0.8, 0.4, 1, 0.7, 0.3, 0.6, 0.2]
        if request.section == "hud-live", request.hud == "idle" {
            model.hud.snapshot.phase = "recording"
            model.hud.snapshot.partialText = samples[1]
        }
        if let phase = voiceSamples.first(where: { request.section == "voice-" + $0.rawValue }) {
            model.selectedSection = .voiceMode
            model.voice.uiState.active = true
            model.voice.uiState.conversationState = phase.rawValue
            if request.hud == "idle" {
                model.hud.snapshot.voiceActive = true
                model.hud.snapshot.voiceMode = model.voice.uiState.mode
                model.hud.snapshot.voiceStatus = phase.rawValue
                model.hud.snapshot.voiceSpeaking = phase == .speaking
                model.hud.snapshot.voicePaused = phase == .paused
            }
        } else if request.section == "completed", request.hud == "idle" {
            model.hud.apply(envelope: UiEventEnvelope(
                instanceId: "preview", revision: 1, generation: 1,
                event: .phase(phase: "completed", profile: nil, lang: nil, overlayState: "hidden")
            ))
        }
        if request.hud == "notice" {
            model.hud.snapshot.noticeCode = "TranscriptionFailed"
            model.hud.snapshot.noticeCleared = false
        }
        return model
    }
}
#endif
