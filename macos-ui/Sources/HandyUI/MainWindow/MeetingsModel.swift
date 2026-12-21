import AVFoundation
import Observation

struct MeetingListItem: Decodable, Identifiable, Sendable {
    let historyID: Int64
    let title: String
    let timestamp: Int64

    var id: Int64 { historyID }

    enum CodingKeys: String, CodingKey {
        case historyID = "history_id"
        case title, timestamp
    }
}

struct MeetingSpeakerTurn: Decodable, Hashable, Sendable {
    let speakerID: Int
    let startMs: Int64
    let endMs: Int64

    enum CodingKeys: String, CodingKey {
        case speakerID = "speaker_id"
        case startMs = "start_ms"
        case endMs = "end_ms"
    }
}

struct MeetingNotes: Decodable, Sendable {
    let summary: String
    let decisions: [String]
    let actionItems: [String]

    enum CodingKeys: String, CodingKey {
        case summary, decisions
        case actionItems = "action_items"
    }
}

struct MeetingRecord: Decodable, Sendable {
    let historyID: Int64
    let title: String
    let sourceName: String
    let transcript: String
    let speakerTurns: [MeetingSpeakerTurn]?
    let speakerNames: [String: String]
    let notes: MeetingNotes?
    let speakerError: Bool
    let notesError: Bool
    let speakerRunning: Bool
    let notesRunning: Bool

    enum CodingKeys: String, CodingKey {
        case historyID = "history_id"
        case sourceName = "source_name"
        case title, transcript, notes
        case speakerTurns = "speaker_turns"
        case speakerNames = "speaker_names"
        case speakerError = "speaker_error"
        case notesError = "notes_error"
        case speakerRunning = "speaker_running"
        case notesRunning = "notes_running"
    }
}

struct MeetingConfiguration: Decodable, Sendable {
    struct Provider: Codable, Sendable {
        let id: String
        let label: String
        let model: String
        let baseURL: String

        enum CodingKeys: String, CodingKey {
            case id, label, model
            case baseURL = "base_url"
        }
    }

    let ramOnly: Bool
    let modelReady: Bool
    let modelDownloading: Bool
    let modelDownloadFailed: Bool
    let provider: Provider?

    enum CodingKeys: String, CodingKey {
        case ramOnly = "ram_only"
        case modelReady = "model_ready"
        case modelDownloading = "model_downloading"
        case modelDownloadFailed = "model_download_failed"
        case provider
    }
}

let meetingsPath = "/v1/ui/meetings"

@MainActor
@Observable
final class MeetingsModel {
    enum CaptureState {
        case idle, starting, recording(Date), stopping, ready(MeetingRecording), saving
    }

    var captureState: CaptureState = .idle
    var isBusy: Bool {
        switch captureState {
        case .idle: false
        default: true
        }
    }

    var items: [MeetingListItem] = []
    var selectedID: Int64?
    var selected: MeetingRecord?
    var query = ""
    var title = ""
    var error: String?
    var configuration: MeetingConfiguration?
    var nameDrafts: [Int: String] = [:]
    var confirmNotes = false
    var confirmDelete = false
    var confirmDiscard = false
    var pendingNotesProvider: MeetingConfiguration.Provider?
    private var capture: MeetingCapture?
    private var captureID = UUID()
    private var discardRequested = false
    private var player: AVAudioPlayer?
    private var operation: Task<URL, Error>?

    func refreshList(client: ControlApiClient) async {
        let query = self.query
        var components = URLComponents()
        components.path = meetingsPath
        components.queryItems = [URLQueryItem(name: "query", value: query)]
        do {
            let newItems: [MeetingListItem] = try await client.get(components.string ?? meetingsPath)
            guard !Task.isCancelled, self.query == query else { return }
            items = newItems
        } catch {
            if !Task.isCancelled { self.error = MainWindowModel.errorMessage(error) }
        }
    }

    func refreshDetail(client: ControlApiClient) async {
        guard let id = selectedID else { selected = nil; return }
        do {
            let record: MeetingRecord = try await client.get("\(meetingsPath)/\(id)")
            guard !Task.isCancelled, id == selectedID else { return }
            selected = record
        } catch ControlApiError.httpStatus(404, _) {
            guard id == selectedID, !Task.isCancelled else { return }
            select(nil)
            await refreshList(client: client)
        } catch {
            if !Task.isCancelled { self.error = MainWindowModel.errorMessage(error) }
        }
    }

    func select(_ id: Int64?) {
        guard selectedID != id else { return }
        player?.stop()
        player = nil
        selected = nil
        selectedID = id
        nameDrafts = [:]
    }

    func observe(client: ControlApiClient, defaultTitle: @escaping @MainActor () -> String) async {
        while !Task.isCancelled {
            do {
                let latest: MeetingConfiguration = try await client.get("\(meetingsPath)/configuration")
                guard !Task.isCancelled else { return }
                configuration = latest
                if latest.ramOnly && isBusy {
                    await discard()
                    error = "Meeting recording is unavailable in RAM-only mode."
                }
                if case .recording(let date) = captureState,
                   Date().timeIntervalSince(date) >= Double(MeetingAudioTrack.maximumSeconds) {
                    await stop(client: client, defaultTitle: defaultTitle())
                }
                await refreshDetail(client: client)
            } catch {
                if !Task.isCancelled, isBusy {
                    await discard()
                    self.error = MainWindowModel.errorMessage(error)
                }
            }
            try? await Task.sleep(for: .seconds(2))
        }
    }

    func start(client: ControlApiClient) async {
        guard !isBusy else { return }
        error = nil
        discardRequested = false
        captureState = .starting
        do {
            let config: MeetingConfiguration = try await client.get("\(meetingsPath)/configuration")
            guard !config.ramOnly else {
                captureState = .idle
                error = "Meeting recording is unavailable in RAM-only mode."
                return
            }
            if discardRequested { captureState = .idle; return }
            let capture = MeetingCapture { [weak self] in
                Task { @MainActor in
                    guard let self else { return }
                    switch self.captureState {
                    case .starting, .recording:
                        await self.discard()
                        self.error = "Meeting recording was interrupted."
                    default: break
                    }
                }
            }
            self.capture = capture
            try await capture.start()
            if discardRequested {
                _ = try? await capture.stop(discard: true)
                self.capture = nil
                captureState = .idle
                return
            }
            captureID = UUID()
            captureState = .recording(Date())
        } catch {
            capture = nil
            captureState = .idle
            if !discardRequested { self.error = MainWindowModel.errorMessage(error) }
        }
    }

    func stop(client: ControlApiClient, defaultTitle: String) async {
        guard case .recording = captureState else { return }
        captureState = .stopping
        let capture = self.capture
        self.capture = nil
        do {
            guard let recording = try await capture?.stop(discard: false) else {
                captureState = .idle
                return
            }
            if discardRequested { captureState = .idle; return }
            captureState = .ready(recording)
            await save(client: client, defaultTitle: defaultTitle)
        } catch {
            captureState = .idle
            if !discardRequested { self.error = MainWindowModel.errorMessage(error) }
        }
    }

    func discard() async {
        discardRequested = true
        operation?.cancel()
        switch captureState {
        case .recording:
            captureState = .stopping
            let capture = self.capture
            self.capture = nil
            _ = try? await capture?.stop(discard: true)
            captureState = .idle
        case .ready:
            captureState = .idle
        default:
            break
        }
    }

    func save(client: ControlApiClient, defaultTitle: String) async {
        guard case .ready(let recording) = captureState else { return }
        captureState = .saving
        error = nil
        let captureID = self.captureID
        do {
            let config: MeetingConfiguration = try await client.get("\(meetingsPath)/configuration")
            guard !config.ramOnly, !discardRequested else {
                captureState = .idle
                if config.ramOnly { error = "Meeting recording is unavailable in RAM-only mode." }
                return
            }
            let export = Task.detached(priority: .userInitiated) { try recording.writeWAV(id: captureID) }
            operation = export
            defer { operation = nil }
            let path = try await export.value
            defer { try? FileManager.default.removeItem(at: path.deletingLastPathComponent()) }
            guard !discardRequested else { captureState = .idle; return }
            struct ImportRequest: Encodable {
                let path: String
                let title: String
                let capture_id: String
            }
            struct ImportResponse: Decodable { let history_id: Int64 }
            let title = self.title.trimmingCharacters(in: .whitespacesAndNewlines)
            let response: ImportResponse = try await client.post("\(meetingsPath)/import", body: ImportRequest(
                path: path.path, title: title.isEmpty ? defaultTitle : String(title.prefix(200)),
                capture_id: captureID.uuidString
            ))
            if discardRequested {
                let _: OkResponse = try await client.delete("\(meetingsPath)/\(response.history_id)")
                captureState = .idle
                return
            }
            self.title = ""
            captureState = .idle
            query = ""
            select(response.history_id)
            await refreshList(client: client)
            await refreshDetail(client: client)
        } catch {
            captureState = discardRequested ? .idle : .ready(recording)
            if !discardRequested { self.error = MainWindowModel.errorMessage(error) }
        }
    }

    func command(_ path: String, client: ControlApiClient) async {
        do {
            let _: OkResponse = try await client.postEmpty(path)
            error = nil
            await refreshDetail(client: client)
        } catch {
            self.error = MainWindowModel.errorMessage(error)
        }
    }

    func setName(speakerID: Int, name: String, in meeting: MeetingRecord, client: ControlApiClient) async {
        struct Name: Encodable { let speaker_id: Int; let name: String }
        do {
            let _: OkResponse = try await client.post("\(meetingsPath)/\(meeting.historyID)/speaker-name",
                                                      body: Name(speaker_id: speakerID, name: name))
            if selectedID == meeting.historyID, nameDrafts[speakerID] == name {
                nameDrafts.removeValue(forKey: speakerID)
            }
            error = nil
            await refreshDetail(client: client)
        } catch {
            self.error = MainWindowModel.errorMessage(error)
        }
    }

    func generateNotes(for meeting: MeetingRecord, client: ControlApiClient) async {
        guard let provider = pendingNotesProvider else { return }
        pendingNotesProvider = nil
        struct Consent: Encodable { let consent = true; let provider: MeetingConfiguration.Provider }
        do {
            let _: OkResponse = try await client.post("\(meetingsPath)/\(meeting.historyID)/notes",
                                                      body: Consent(provider: provider))
            error = nil
            await refreshDetail(client: client)
        } catch {
            self.error = MainWindowModel.errorMessage(error)
        }
    }

    func delete(_ id: Int64, client: ControlApiClient) async {
        do {
            let _: OkResponse = try await client.delete("\(meetingsPath)/\(id)")
            if selectedID == id { select(nil) }
            error = nil
            await refreshList(client: client)
        } catch {
            self.error = MainWindowModel.errorMessage(error)
        }
    }

    func play(id: Int64, at milliseconds: Int64, client: ControlApiClient) async {
        do {
            let audio = try await client.historyAudioPath(id: id)
            guard selectedID == id else { return }
            player?.stop()
            let player = try AVAudioPlayer(contentsOf: URL(fileURLWithPath: audio.path))
            player.currentTime = min(player.duration, Double(milliseconds) / 1000)
            player.play()
            self.player = player
        } catch {
            self.error = MainWindowModel.errorMessage(error)
        }
    }

    func stopPlayback() { player?.stop(); player = nil }
}
