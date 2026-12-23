import SwiftUI

enum SetupPermission: String {
    case microphone, accessibility

    enum Action { case request, settings }

    func action(for status: PermissionsStatus?, requested: Bool) -> Action? {
        guard let status else { return nil }
        switch self {
        case .microphone:
            if status.microphoneAuthorized { return nil }
            return status.microphone == "not_determined" && !requested ? .request : .settings
        case .accessibility:
            if status.accessibility { return nil }
            // The AX prompt registers Handy in the system list on first use.
            return requested || status.onboardingCompleted ? .settings : .request
        }
    }
}

@MainActor
@Observable
final class PermissionsOnboardingModel {
    var status: PermissionsStatus?
    var lastError: String?
    var busy = false
    var choosingModel = false

    private func refresh(client: ControlApiClient) async {
        do {
            status = try await client.getPermissions()
            lastError = nil
        } catch {
            status = nil
            lastError = "Could not read permission status."
        }
    }

    private var requested: Set<SetupPermission> = []

    func action(for permission: SetupPermission) -> SetupPermission.Action? {
        permission.action(for: status, requested: requested.contains(permission))
    }

    func perform(_ permission: SetupPermission, client: ControlApiClient) async {
        guard !busy, let action = action(for: permission) else { return }
        busy = true
        defer { busy = false }
        do {
            switch action {
            case .request:
                requested.insert(permission)
                status = try await client.requestPermission(kind: permission.rawValue)
            case .settings:
                _ = try await client.openPermissionSettings(kind: permission.rawValue)
            }
            lastError = nil
        } catch {
            lastError = action == .request
                ? "Could not request permission. Try opening System Settings."
                : "Could not open System Settings."
        }
    }

    func refreshOnReturn(client: ControlApiClient) async {
        guard !busy, !choosingModel else { return }
        busy = true
        defer { busy = false }
        await refresh(client: client)
    }

    private func loadModels(window: MainWindowModel, client: ControlApiClient) async throws {
        try await window.loadCatalog(client: client)
        try await window.coordinator.read { try await client.getSettings() }
        // A concurrent refresh may already have supplied a newer snapshot.
        guard window.settings != nil else { throw ControlApiError.invalidResponse }
    }

    func recheck(window: MainWindowModel, client: ControlApiClient) async {
        busy = true
        defer { busy = false }
        await refresh(client: client)
        guard status != nil else { return }
        do {
            try await loadModels(window: window, client: client)
        } catch {
            lastError = "Could not load the speech models. Please try again."
        }
    }

    func advance(window: MainWindowModel, client: ControlApiClient) async -> Bool {
        guard !busy else { return false }
        busy = true
        defer { busy = false }
        await refresh(client: client)
        guard let status else { return false }
        guard status.isReady else {
            choosingModel = false
            lastError = status.microphoneAuthorized
                ? "Accessibility access is still required for shortcuts and paste."
                : "Microphone access is required."
            return false
        }
        do {
            try await loadModels(window: window, client: client)
        } catch {
            lastError = "Could not load the speech models. Please try again."
            return false
        }
        return await finishIfReady(window: window) { try await client.completeOnboarding() }
    }

    func finishIfReady(
        window: MainWindowModel,
        complete: () async throws -> CompleteOnboardingResponse
    ) async -> Bool {
        guard status?.isReady == true else { return false }
        guard window.hasSelectedDownload else {
            choosingModel = true
            return false
        }
        guard let result = try? await complete(), result.ok, result.onboardingCompleted != false else {
            lastError = "Could not finish setup. Please try again."
            return false
        }
        return true
    }

    func choose(_ entry: ModelInfo, window: MainWindowModel, client: ControlApiClient) async {
        busy = true
        defer { busy = false }
        lastError = nil
        if entry.isDownloaded {
            if !(await window.selectModel(entry, client: client)) {
                lastError = "Could not select this speech model."
            }
        } else if !(await window.downloadModel(entry, client: client)) {
            lastError = "The model download failed. Please try again."
        }
    }
}

struct PermissionsOnboardingView: View {
    @Environment(\.strings) private var t
    let client: ControlApiClient
    @Bindable var window: MainWindowModel
    @Bindable var model: PermissionsOnboardingModel
    var onComplete: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if model.choosingModel {
                modelPicker
            } else {
                permissions
            }
            if let error = model.lastError {
                Text(t(error))
                    .font(.callout)
                    .foregroundStyle(RoseGlass.amber)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Button(t("Recheck")) {
                    Task { await model.recheck(window: window, client: client) }
                }
                Spacer()
                if model.busy { ProgressView().controlSize(.small) }
                Button(window.hasSelectedDownload || model.choosingModel ? t("Finish Setup") : t("Continue")) {
                    Task {
                        if await model.advance(window: window, client: client) { onComplete() }
                    }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(model.choosingModel ? !window.hasSelectedDownload : model.status?.isReady != true)
            }
        }
        .buttonStyle(RosePillButtonStyle())
        .disabled(model.busy)
        .padding(24)
        .frame(width: 540)
        .modifier(RoseGlassCard())
        #if !HANDY_PREVIEW
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { await model.refreshOnReturn(client: client) }
        }
        .task {
            model.choosingModel = false
            await model.recheck(window: window, client: client)
        }
        #endif
    }

    private var permissions: some View {
        Group {
            Text(t("Permissions")).font(.title2.weight(.semibold))
            Text(t("Handy needs Microphone access to hear you and Accessibility access to paste dictation and run global shortcuts."))
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            permissionCard(
                title: t("Microphone"), systemImage: "mic.fill", statusText: microphoneStatusText,
                granted: model.status?.microphoneAuthorized == true, kind: .microphone
            )
            permissionCard(
                title: t("Accessibility"), systemImage: "accessibility", statusText: accessibilityStatusText,
                granted: model.status?.accessibility == true, kind: .accessibility
            )
            if let status = model.status, !status.accessibility || model.action(for: .microphone) == .settings {
                Text(t("Turn on Handy in System Settings, then return here and recheck."))
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private var modelPicker: some View {
        Group {
            Text(t("Choose a Speech Model")).font(.title2.weight(.semibold))
            Text(t("Download a model and select it to start dictating."))
                .font(.callout).foregroundStyle(.secondary)
            if window.models.isEmpty {
                Text(t("No Models Available")).foregroundStyle(.secondary)
            }
            ScrollView {
                LazyVStack(spacing: 8) {
                    ForEach(window.models.sorted { $0.isRecommended && !$1.isRecommended }) { entry in
                        modelRow(entry)
                    }
                }
            }
            .frame(height: 286)
        }
    }

    private func modelRow(_ entry: ModelInfo) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                VStack(alignment: .leading, spacing: 4) {
                    Text(entry.name).font(.headline)
                    HStack {
                        if entry.isRecommended { RosePillChip(text: t("Recommended")) }
                        Text(t.size(entry.sizeMb)).font(.caption).foregroundStyle(.secondary)
                    }
                }
                Spacer()
                if entry.isDownloaded && window.selectedModelId == entry.id {
                    Label(t("Selected"), systemImage: "checkmark.circle.fill").foregroundStyle(RoseGlass.moss)
                } else if let progress = window.downloadState(for: entry) {
                    Text(Double(progress.progress), format: .percent.precision(.fractionLength(0))).monospacedDigit()
                } else {
                    Button(entry.isDownloaded ? t("Select") : t("Download")) {
                        Task { await model.choose(entry, window: window, client: client) }
                    }
                }
            }
            if let progress = window.downloadState(for: entry) {
                ProgressView(value: Double(progress.progress)).accessibilityLabel(t("Downloading…"))
            }
        }
        .padding(12)
        .modifier(RoseGlassCard())
    }

    private var microphoneStatusText: String {
        switch model.status?.microphone {
        case "authorized": return t("Authorized")
        case "denied": return t("Denied")
        case "restricted": return t("Restricted")
        case "not_determined": return t("Not Determined")
        default:
            return t("Checking…")
        }
    }

    private var accessibilityStatusText: String {
        guard let status = model.status else { return t("Checking…") }
        return status.accessibility ? t("Granted") : t("Required")
    }

    private func permissionCard(
        title: String,
        systemImage: String,
        statusText: String,
        granted: Bool,
        kind: SetupPermission
    ) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                Image(systemName: systemImage)
                    .font(.title3)
                    .foregroundStyle(granted ? RoseGlass.moss : RoseGlass.amber)
                    .frame(width: 28)
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.headline)
                    Text(statusText)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if granted {
                    Image(systemName: "checkmark.circle.fill")
                        .foregroundStyle(RoseGlass.moss)
                        .accessibilityHidden(true)
                } else if let action = model.action(for: kind) {
                    Button(t(action == .request ? "Grant" : "Open System Settings")) {
                        Task { await model.perform(kind, client: client) }
                    }
                    .accessibilityHint(title)
                }
            }
            if kind == .microphone, model.status?.microphone == "restricted" {
                Text(t("Microphone access is restricted. Check your Mac’s restrictions."))
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(14)
        .modifier(RoseGlassCard())
    }
}
