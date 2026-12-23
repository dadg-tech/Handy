import SwiftUI

struct AppearanceSettingsView: View {
    @Environment(\.strings) private var t
    let model: MainWindowModel
    let client: ControlApiClient

    var body: some View {
        RoseSettingsPage {
            RoseSectionCard(t("Interface")) {
                RoseSettingRow(title: t("App Language")) {
                    RoseSegmentedPill(title: t("App Language"), selection: appLanguageBinding,
                                      options: ["auto", "en", "ru"]) {
                        ["auto": t("Auto"), "en": "English", "ru": "Русский"][$0] ?? $0
                    }
                }
                RoseSettingRow(title: t("Theme")) {
                    RoseSegmentedPill(title: t("Theme"), selection: themeBinding,
                                      options: ["system", "light", "dark"]) {
                        ["system": t("System"), "light": t("Light"), "dark": t("Dark")][$0] ?? $0
                    }
                }
            }
            RoseSectionCard(t("Startup & Menu Bar")) {
                toggleRow(
                    t("Show in Menu Bar"),
                    key: "show_tray_icon",
                    value: model.settings?.showTrayIcon ?? true
                )
                toggleRow(
                    t("Start Hidden"),
                    key: "start_hidden",
                    value: model.settings?.startHidden ?? false
                )
                toggleRow(
                    t("Launch at Login"),
                    key: "autostart_enabled",
                    value: model.settings?.autostartEnabled ?? false
                )
            }
            hudAndOverlaySection
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var appLanguageBinding: Binding<String> {
        Binding(get: {
            let raw = model.settings?.appLanguage?.lowercased() ?? ""
            return raw.isEmpty || raw == "auto" ? "auto" : AppLanguage.resolve(raw).rawValue
        }, set: { value in
            Task { await model.updateSettings(SettingsPatch(["app_language": .string(value)]), client: client) }
        })
    }

    private var themeBinding: Binding<String> {
        Binding(get: { model.appearance.theme }, set: { value in
            Task { await model.updateSettings(SettingsPatch(["theme": .string(value)]), client: client) }
        })
    }

    private func toggleRow(_ title: String, key: String, value: Bool) -> some View {
        RoseToggleRow(title: title, isOn: Binding(
            get: { value },
            set: { enabled in
                Task { await model.updateSettings(SettingsPatch([key: .bool(enabled)]), client: client) }
            }
        ))
    }

    // MARK: - HUD & Overlay

    private var hudAndOverlaySection: some View {
        RoseSectionCard {
            RoseMenuPickerRow(t("Overlay Style"), selection: overlayStyleBinding) {
                Text(t("Live")).tag("live")
                Text(t("Compact")).tag("minimal")
                Text(t("None")).tag("none")
            }

            RoseMenuPickerRow(t("Overlay Position"), selection: overlayPositionBinding) {
                Text(t("Top")).tag("top")
                Text(t("Bottom")).tag("bottom")
            }
        } header: {
            Text(t("HUD & Overlay"))
        } footer: {
            Text(t("The overlay sits under the menu bar or at the bottom of the screen on external displays."))
        }
    }

    private var overlayStyleBinding: Binding<String> {
        Binding(
            get: {
                let style = model.settings?.overlayStyle
                return ["live", "minimal", "none"].contains(style ?? "") ? (style ?? "live") : "live"
            },
            set: { value in
                Task {
                    await model.updateSettings(
                        SettingsPatch(["overlay_style": .string(value)]),
                        client: client
                    )
                }
            }
        )
    }

    private var overlayPositionBinding: Binding<String> {
        Binding(
            get: { model.settings?.overlayPosition == "bottom" ? "bottom" : "top" },
            set: { value in
                Task {
                    await model.updateSettings(
                        SettingsPatch(["overlay_position": .string(value)]),
                        client: client
                    )
                }
            }
        )
    }
}
