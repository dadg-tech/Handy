use super::{parse_body, ApiError, Backend, Request};
use crate::{
    audio_toolkit::read_wav_samples,
    managers::{
        history::HistoryManager, model::ModelManager, transcription_jobs::TranscriptionJobManager,
    },
    settings::{get_settings, with_disk_job_settings, AppSettings},
};
use anyhow::{ensure, Context, Result};
use hf_hub::api::tokio::CancellationToken;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::Semaphore;
use transcribe_cpp::{CancelToken, DiarizeOptions, Model, SpeakerSegment};

static IMPORT_SLOT: Semaphore = Semaphore::const_new(1);
static MODEL_DOWNLOAD: Mutex<Option<CancellationToken>> = Mutex::new(None);
static MODEL_DOWNLOAD_FAILED: AtomicBool = AtomicBool::new(false);
static SPEAKERS: Mutex<Option<Work>> = Mutex::new(None);
static NOTES: Mutex<Option<Work>> = Mutex::new(None);

struct Work {
    id: i64,
    cancel: CancellationToken,
}

#[derive(Clone, Copy)]
enum Analysis {
    Speakers,
    Notes,
}

impl Analysis {
    fn slot(self) -> &'static Mutex<Option<Work>> {
        match self {
            Self::Speakers => &SPEAKERS,
            Self::Notes => &NOTES,
        }
    }

    fn statements(self) -> (&'static str, &'static str) {
        match self {
            Self::Speakers => (
                "UPDATE meetings SET speaker_turns = ?1, speaker_error = 0 WHERE history_id = ?2",
                "UPDATE meetings SET speaker_error = 1 WHERE history_id = ?1",
            ),
            Self::Notes => (
                "UPDATE meetings SET notes = ?1, notes_error = 0 WHERE history_id = ?2",
                "UPDATE meetings SET notes_error = 1 WHERE history_id = ?1",
            ),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MeetingSpeakerTurn {
    speaker_id: i32,
    start_ms: i64,
    end_ms: i64,
}

#[derive(Serialize, Deserialize)]
struct MeetingNotes {
    summary: String,
    decisions: Vec<String>,
    action_items: Vec<String>,
}

#[derive(Serialize)]
struct MeetingListItem {
    history_id: i64,
    title: String,
    timestamp: i64,
}

#[derive(Serialize)]
struct MeetingRecord {
    #[serde(flatten)]
    item: MeetingListItem,
    transcript: String,
    source_name: String,
    speaker_turns: Option<Vec<MeetingSpeakerTurn>>,
    speaker_names: BTreeMap<i32, String>,
    notes: Option<MeetingNotes>,
    speaker_error: bool,
    notes_error: bool,
    speaker_running: bool,
    notes_running: bool,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct NotesProvider {
    id: String,
    label: String,
    model: String,
    base_url: String,
}

fn notes_provider(settings: &AppSettings) -> Option<NotesProvider> {
    let provider = settings.active_post_process_provider()?;
    if provider.is_editor_target() {
        return None;
    }
    let model = settings.post_process_models.get(&provider.id)?;
    (!model.trim().is_empty()).then(|| NotesProvider {
        id: provider.id.clone(),
        label: provider.label.clone(),
        model: model.clone(),
        base_url: provider.base_url.clone(),
    })
}

fn connection(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meetings (
            history_id INTEGER PRIMARY KEY,
            title TEXT NOT NULL,
            capture_id TEXT NOT NULL UNIQUE,
            speaker_turns TEXT,
            speaker_names TEXT NOT NULL DEFAULT '{}',
            notes TEXT,
            speaker_error BOOLEAN NOT NULL DEFAULT 0,
            notes_error BOOLEAN NOT NULL DEFAULT 0
        );
        CREATE TRIGGER IF NOT EXISTS delete_meeting_after_history_delete
        AFTER DELETE ON transcription_history
        BEGIN
            DELETE FROM meetings WHERE history_id = OLD.id;
        END;",
    )?;
    Ok(conn)
}

fn add_meeting(conn: &mut Connection, id: i64, title: &str, capture_id: &str) -> Result<()> {
    let tx = conn.transaction()?;
    ensure!(
        tx.execute(
            "UPDATE transcription_history SET saved = 1 WHERE id = ?1",
            [id]
        )? == 1,
        "History entry no longer exists"
    );
    tx.execute(
        "INSERT INTO meetings (history_id, title, capture_id) VALUES (?1, ?2, ?3)",
        params![id, title, capture_id],
    )?;
    tx.commit()?;
    Ok(())
}

fn meeting_list(conn: &Connection, query: &str) -> Result<Vec<MeetingListItem>> {
    let mut stmt = conn.prepare(
        "SELECT h.id, m.title, h.timestamp, h.transcription_text, m.speaker_names, m.notes
         FROM meetings m JOIN transcription_history h ON h.id = m.history_id
         ORDER BY h.timestamp DESC, h.id DESC",
    )?;
    let query = query.trim().to_lowercase();
    let mut rows = stmt.query([])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let title: String = row.get(1)?;
        if query.is_empty()
            || title.to_lowercase().contains(&query)
            || (3..=5).any(|index| {
                row.get_ref(index)
                    .ok()
                    .and_then(|value| value.as_str().ok())
                    .is_some_and(|value| value.to_lowercase().contains(&query))
            })
        {
            items.push(MeetingListItem {
                history_id: row.get(0)?,
                title,
                timestamp: row.get(2)?,
            });
        }
    }
    Ok(items)
}

fn record(conn: &Connection, id: i64) -> Result<Option<MeetingRecord>> {
    let row = conn
        .query_row(
            "SELECT m.title, h.timestamp, h.transcription_text, m.speaker_turns,
                m.speaker_names, m.notes, m.speaker_error, m.notes_error, h.source_name
         FROM meetings m JOIN transcription_history h ON h.id = m.history_id
         WHERE h.id = ?1",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        title,
        timestamp,
        transcript,
        turns,
        names,
        notes,
        speaker_error,
        notes_error,
        source_name,
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(MeetingRecord {
        item: MeetingListItem {
            history_id: id,
            title,
            timestamp,
        },
        transcript,
        source_name,
        speaker_turns: turns.as_deref().map(serde_json::from_str).transpose()?,
        speaker_names: serde_json::from_str(&names)?,
        notes: notes.as_deref().map(serde_json::from_str).transpose()?,
        speaker_error,
        notes_error,
        speaker_running: is_running(&SPEAKERS, id),
        notes_running: is_running(&NOTES, id),
    }))
}

fn db_path(app: &Backend) -> Result<PathBuf, ApiError> {
    Ok(crate::portable::app_data_dir(app)
        .map_err(ApiError::internal)?
        .join("history.db"))
}

fn history(app: &Backend) -> Arc<HistoryManager> {
    app.state::<Arc<HistoryManager>>().clone()
}

fn ensure_writable(app: &Backend) -> Result<(), ApiError> {
    history(app).ensure_disk_jobs_allowed().map_err(|_| {
        ApiError(
            409,
            "Meeting recording is unavailable in RAM-only mode.".into(),
        )
    })
}

fn not_found() -> ApiError {
    ApiError(404, "Meeting not found".into())
}

fn is_running(slot: &Mutex<Option<Work>>, id: i64) -> bool {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|work| work.id == id)
}

fn start(slot: &Mutex<Option<Work>>, id: i64) -> Result<CancellationToken, ApiError> {
    let mut work = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if work.is_some() {
        return Err(ApiError(409, "Another meeting analysis is running.".into()));
    }
    let cancel = CancellationToken::new();
    *work = Some(Work {
        id,
        cancel: cancel.clone(),
    });
    Ok(cancel)
}

fn cancel(slot: &Mutex<Option<Work>>, id: i64) {
    let work = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(work) = work.as_ref().filter(|work| work.id == id) {
        work.cancel.cancel();
    }
}

async fn db<T: Send + 'static>(
    path: PathBuf,
    operation: impl FnOnce(Connection) -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(move || operation(connection(&path)?))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}

pub(super) async fn dispatch(
    app: &Backend,
    request: &Request,
    tail: &str,
    query: &str,
) -> Result<Value, ApiError> {
    let path = db_path(app)?;
    let ok = json!({"ok": true});
    match (request.method.as_str(), tail) {
        ("GET", "") => {
            let query = form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "query")
                .map(|(_, query)| query.into_owned())
                .unwrap_or_default();
            return Ok(json!(
                db(path, move |conn| meeting_list(&conn, &query)).await?
            ));
        }
        ("GET", "/configuration") => {
            let settings = get_settings(app);
            let models = app.state::<Arc<ModelManager>>();
            let download = MODEL_DOWNLOAD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return Ok(json!({
                "ram_only": settings.privacy_mode_ram_only,
                "model_ready": models.meeting_diarizer_path().is_some(),
                "model_downloading": download.is_some(),
                "model_download_failed": MODEL_DOWNLOAD_FAILED.load(Ordering::Relaxed),
                "provider": notes_provider(&settings),
            }));
        }
        ("POST", "/model/download") => {
            let mut download = MODEL_DOWNLOAD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if download.is_none() {
                let cancel = CancellationToken::new();
                MODEL_DOWNLOAD_FAILED.store(false, Ordering::Relaxed);
                *download = Some(cancel.clone());
                let models = app.state::<Arc<ModelManager>>().clone();
                crate::runtime::spawn(async move {
                    if let Err(error) = models.download_meeting_diarizer(&cancel).await {
                        MODEL_DOWNLOAD_FAILED.store(!cancel.is_cancelled(), Ordering::Relaxed);
                        log::warn!("Meeting speaker model download failed: {error}");
                    }
                    *MODEL_DOWNLOAD
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                });
            }
            return Ok(ok);
        }
        ("POST", "/model/cancel") => {
            let download = MODEL_DOWNLOAD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cancel) = download.as_ref() {
                cancel.cancel();
            }
            return Ok(ok);
        }
        ("POST", "/import") => return import(app, path, parse_body(&request.body)?).await,
        _ => {}
    }
    let (id, action) = tail
        .strip_prefix('/')
        .unwrap_or("")
        .split_once('/')
        .unwrap_or((tail.trim_start_matches('/'), ""));
    let id = id.parse::<i64>().map_err(|_| not_found())?;
    let record = db(path.clone(), move |conn| record(&conn, id))
        .await?
        .ok_or_else(not_found)?;
    match (request.method.as_str(), action) {
        ("GET", "") => Ok(json!(record)),
        ("DELETE", "") => {
            cancel(&SPEAKERS, id);
            cancel(&NOTES, id);
            app.state::<Arc<TranscriptionJobManager>>().cancel(id);
            history(app)
                .delete_entry(id)
                .await
                .map_err(ApiError::internal)?;
            crate::events::publish_history_changed(app);
            Ok(ok)
        }
        ("POST", "speaker-name") => {
            ensure_writable(app)?;
            #[derive(Deserialize)]
            struct Name {
                speaker_id: i32,
                name: String,
            }
            let args: Name = parse_body(&request.body)?;
            let name = args.name.trim();
            if name.chars().count() > 120
                || !record.speaker_turns.as_ref().is_some_and(|turns| {
                    turns.iter().any(|turn| turn.speaker_id == args.speaker_id)
                })
            {
                return Err(ApiError::bad("Invalid speaker name."));
            }
            let name = name.to_owned();
            let history = history(app);
            db(path, move |mut conn| {
                with_disk_job_settings(|| {
                    history.ensure_disk_jobs_allowed()?;
                    let tx = conn.transaction()?;
                    let names: String = tx.query_row(
                        "SELECT speaker_names FROM meetings WHERE history_id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    let mut names: BTreeMap<i32, String> = serde_json::from_str(&names)?;
                    if name.is_empty() {
                        names.remove(&args.speaker_id);
                    } else {
                        names.insert(args.speaker_id, name);
                    }
                    tx.execute(
                        "UPDATE meetings SET speaker_names = ?1 WHERE history_id = ?2",
                        params![serde_json::to_string(&names)?, id],
                    )?;
                    tx.commit()?;
                    Ok(())
                })
            })
            .await?;
            Ok(ok)
        }
        ("POST", "speakers") => {
            ensure_writable(app)?;
            if record.speaker_turns.is_some() {
                return Ok(ok);
            }
            let model = app
                .state::<Arc<ModelManager>>()
                .meeting_diarizer_path()
                .ok_or_else(|| ApiError(409, "Download the speaker model first.".into()))?;
            let history = history(app);
            let entry = history
                .get_entry_by_id(id)
                .await
                .map_err(ApiError::internal)?
                .ok_or_else(not_found)?;
            let audio = history.get_audio_file_path(&entry.file_name);
            let cancel = start(&SPEAKERS, id)?;
            let app = app.clone();
            crate::runtime::spawn(async move {
                run_speakers(app, path, id, model, audio, cancel).await;
            });
            Ok(ok)
        }
        ("POST", "notes") => {
            ensure_writable(app)?;
            #[derive(Deserialize)]
            struct Consent {
                consent: bool,
                provider: NotesProvider,
            }
            let args: Consent = parse_body(&request.body)?;
            let settings = get_settings(app);
            if !args.consent || notes_provider(&settings).as_ref() != Some(&args.provider) {
                return Err(ApiError(
                    409,
                    "Confirm the current post-processing provider before generating notes.".into(),
                ));
            }
            if record.transcript.trim().is_empty() {
                return Err(ApiError(
                    409,
                    "Wait for the meeting transcript before generating notes.".into(),
                ));
            }
            let cancel = start(&NOTES, id)?;
            let app = app.clone();
            crate::runtime::spawn(async move {
                run_notes(app, path, id, settings, record.transcript, cancel).await;
            });
            Ok(ok)
        }
        ("POST", "cancel-speakers") => {
            cancel(&SPEAKERS, id);
            Ok(ok)
        }
        ("POST", "cancel-notes") => {
            cancel(&NOTES, id);
            Ok(ok)
        }
        _ => Err(not_found()),
    }
}

#[derive(Deserialize)]
struct Import {
    path: PathBuf,
    title: String,
    capture_id: String,
    #[serde(default)]
    allow_http_upload: bool,
}

async fn import(app: &Backend, path: PathBuf, args: Import) -> Result<Value, ApiError> {
    if !args.allow_http_upload {
        return Err(ApiError(
            409,
            "Confirm possible HTTP audio upload before saving the meeting.".into(),
        ));
    }
    ensure_writable(app)?;
    let title = args.title.trim().to_owned();
    if !args.path.is_absolute()
        || title.is_empty()
        || title.chars().count() > 200
        || args.capture_id.len() != 36
        || !args
            .capture_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        || args.path.file_name().and_then(|file| file.to_str())
            != Some(&format!("Meeting-{}.wav", args.capture_id))
    {
        return Err(ApiError::bad("Invalid meeting recording."));
    }
    let permit = IMPORT_SLOT
        .try_acquire()
        .map_err(|_| ApiError(503, "Another meeting import is running.".into()))?;
    let app = app.clone();
    let id = db(path, move |mut conn| {
        let _permit = permit;
        if let Some(id) = conn
            .query_row(
                "SELECT history_id FROM meetings WHERE capture_id = ?1",
                [&args.capture_id],
                |r| r.get(0),
            )
            .optional()?
        {
            return Ok(id);
        }
        let samples = read_wav_samples(&args.path)?;
        ensure!(!samples.is_empty(), "Meeting recording has no audio");
        let history = history(&app);
        let entry = history.save_file_entry(
            format!("handy-meeting-{}.wav", super::super::random_hex::<16>()?),
            format!("Meeting-{}.wav", args.capture_id),
            &samples,
        )?;
        let saved = with_disk_job_settings(|| {
            history.ensure_disk_jobs_allowed()?;
            add_meeting(&mut conn, entry.id, &title, &args.capture_id)
        });
        if let Err(error) = saved {
            crate::runtime::block_on(history.delete_entry(entry.id))?;
            return Err(error);
        }
        app.state::<Arc<TranscriptionJobManager>>()
            .queue_saved_file(entry.id);
        crate::events::publish_history_changed(&app);
        Ok(entry.id)
    })
    .await?;
    Ok(json!({"history_id": id}))
}

fn diarize(model: &Path, audio: &Path, cancel: &CancelToken) -> Result<Vec<MeetingSpeakerTurn>> {
    let samples = read_wav_samples(audio)?;
    ensure!(
        !samples.is_empty() && !cancel.is_cancelled(),
        "No audio or cancelled"
    );
    let model = Model::load(model)?;
    let mut session = model.diarize_session()?;
    session.set_cancel_token(cancel);
    let segments = session.run(&samples, &DiarizeOptions::default())?;
    Ok(speaker_turns(segments, samples.len() as i64 / 16))
}

fn speaker_turns(segments: Vec<SpeakerSegment>, duration_ms: i64) -> Vec<MeetingSpeakerTurn> {
    let mut turns = Vec::new();
    for segment in segments {
        let start_ms = segment.t0_ms.clamp(0, duration_ms);
        let end_ms = segment.t1_ms.clamp(0, duration_ms);
        if segment.speaker_id >= 0 && end_ms > start_ms {
            turns.push(MeetingSpeakerTurn {
                speaker_id: segment.speaker_id,
                start_ms,
                end_ms,
            });
        }
    }
    turns.sort_by_key(|turn| (turn.start_ms, turn.end_ms, turn.speaker_id));
    turns
}

async fn run_speakers(
    app: Backend,
    path: PathBuf,
    id: i64,
    model: PathBuf,
    audio: PathBuf,
    cancel: CancellationToken,
) {
    let token = CancelToken::new();
    let mut inference = tokio::task::spawn_blocking({
        let token = token.clone();
        move || diarize(&model, &audio, &token)
    });
    let result = tokio::select! {
        result = &mut inference => result,
        _ = cancel.cancelled() => { token.cancel(); inference.await }
    };
    save_result(
        Analysis::Speakers,
        &app,
        path,
        id,
        cancel,
        result
            .map_err(anyhow::Error::from)
            .and_then(|turns| turns)
            .and_then(|turns| serde_json::to_string(&turns).map_err(Into::into)),
    )
    .await;
}

fn parse_notes(content: &str) -> Result<String> {
    let content = content.trim();
    let content = content
        .strip_prefix("```json")
        .or_else(|| content.strip_prefix("```"))
        .and_then(|text| text.strip_suffix("```"))
        .unwrap_or(content);
    let notes: MeetingNotes =
        serde_json::from_str(content).context("Meeting notes response is not valid JSON")?;
    ensure!(!notes.summary.trim().is_empty(), "Meeting summary is empty");
    Ok(serde_json::to_string(&notes)?)
}

async fn run_notes(
    app: Backend,
    path: PathBuf,
    id: i64,
    settings: AppSettings,
    transcript: String,
    cancel: CancellationToken,
) {
    let result = tokio::select! {
        result = tokio::time::timeout(std::time::Duration::from_secs(180), crate::actions::request_meeting_notes(&settings, &transcript)) => {
            result.map_err(anyhow::Error::from).and_then(|content| content.context("The post-processing provider returned no notes"))
                .and_then(|content| parse_notes(&content))
        }
        _ = cancel.cancelled() => Err(anyhow::anyhow!("Meeting notes cancelled")),
    };
    save_result(Analysis::Notes, &app, path, id, cancel, result).await;
}

async fn save_result(
    analysis: Analysis,
    app: &Backend,
    path: PathBuf,
    id: i64,
    cancel: CancellationToken,
    result: Result<String>,
) {
    let history = history(app);
    let update = db(path, move |conn| {
        with_disk_job_settings(|| {
            if cancel.is_cancelled() || history.ensure_disk_jobs_allowed().is_err() {
                return Ok(());
            }
            let (success, failure) = analysis.statements();
            match result {
                Ok(value) => {
                    conn.execute(success, params![value, id])?;
                }
                Err(error) => {
                    log::warn!("Analysis failed for meeting {id}: {error}");
                    conn.execute(failure, [id])?;
                }
            }
            Ok(())
        })
    })
    .await;
    if let Err(error) = update {
        log::warn!("Meeting analysis could not be saved: {}", error.1);
    }
    *analysis
        .slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn import_requires_explicit_upload_consent_before_accessing_recording() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let app = Backend::new();
        let capture_id = "00000000-0000-0000-0000-000000000000";
        let mut body = json!({
            "path": dir.path().join(format!("Meeting-{capture_id}.wav")),
            "title": "Private meeting",
            "capture_id": capture_id,
        });
        for consent in [None, Some(false)] {
            if let Some(consent) = consent {
                body["allow_http_upload"] = json!(consent);
            }
            let error = import(
                &app,
                path.clone(),
                serde_json::from_value(body.clone()).unwrap(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.0, 409);
            assert!(!path.exists());
        }
    }

    #[test]
    fn speaker_offsets_are_sorted_clamped_and_support_overlap() {
        let segment = |speaker_id, t0_ms, t1_ms| SpeakerSegment {
            speaker_id,
            t0_ms,
            t1_ms,
            p: 0.8,
        };
        let turns = speaker_turns(
            vec![
                segment(1, 400, 1200),
                segment(0, -20, 700),
                segment(3, 1200, 1300),
                segment(-1, 5, 50),
            ],
            1000,
        );
        assert_eq!(
            turns,
            vec![
                MeetingSpeakerTurn {
                    speaker_id: 0,
                    start_ms: 0,
                    end_ms: 700
                },
                MeetingSpeakerTurn {
                    speaker_id: 1,
                    start_ms: 400,
                    end_ms: 1000
                },
            ]
        );
    }

    #[test]
    fn meeting_metadata_follows_history_and_is_searchable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE transcription_history (id INTEGER PRIMARY KEY, timestamp INTEGER, transcription_text TEXT, saved BOOLEAN);
          INSERT INTO transcription_history VALUES (42, 50, 'План запуска', 0);").unwrap();
        let mut conn = connection(&path).unwrap();
        add_meeting(&mut conn, 42, "Planning", "fixture").unwrap();
        assert_eq!(meeting_list(&conn, "ЗАПУСКА").unwrap()[0].history_id, 42);
        assert!(conn
            .query_row(
                "SELECT saved FROM transcription_history WHERE id = 42",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        conn.execute("DELETE FROM transcription_history WHERE id = 42", [])
            .unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM meetings", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn notes_require_structured_nonempty_summary() {
        assert!(parse_notes("unstructured").is_err());
        assert!(parse_notes(r#"{"summary":" ","decisions":[],"action_items":[]}"#).is_err());
        assert!(parse_notes(
            "```json\n{\"summary\":\"Plan\",\"decisions\":[],\"action_items\":[]}\n```"
        )
        .is_ok());
    }

    #[test]
    fn real_diarization_fixture_when_available() {
        let (Ok(model), Ok(audio)) = (
            std::env::var("HANDY_TEST_DIARIZER"),
            std::env::var("HANDY_TEST_MEETING_AUDIO"),
        ) else {
            return;
        };
        let turns = diarize(Path::new(&model), Path::new(&audio), &CancelToken::new()).unwrap();
        assert!(
            turns
                .iter()
                .map(|turn| turn.speaker_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                >= 2,
            "{turns:?}"
        );
        assert!(turns.iter().any(|turn| turn.start_ms > 0));
    }
}
