//! Core Rust port of the local editor service (`LocalEditor`) and the active
//! `hooks/transcription` pipeline.

pub mod cache;
pub mod context;
pub mod glasshouse_compat;
pub mod glossary;
pub mod hook_pipeline;
pub mod opencode;
pub mod prompts;
pub mod route;

use cache::{
    CancellationToken, EditCache, MemoryExchange, PrerouteTracker, PreviewCoordinator, PromptCache,
    TranslateCache,
};
use context::{
    elapsed_ms, expand_tilde, has_cyrillic, split_handy_context, AsrHints, ContextConfig,
    ContextService, OriginalsStore, StageStore, WorkspaceTerms,
};
use handy_secrets::{SecretStore, EDITOR_BEARER_TOKEN, OPENCODE_API_KEY};
use hook_pipeline::{frontmost_bundle_id, profile_text, HookPipeline};
use opencode::{DegradedFallbackBackend, LlmBackend, OpenCodeBackend, OpenCodeConfig};
use route::{Registration, RouteHandoff, RouteResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use once_cell::sync::Lazy;
use regex::Regex;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct EditorConfig {
    pub port: u16,
    pub model: String,
    pub token: Option<String>,
    pub prompt_backend: Option<String>,
    pub post_process_backend: Option<String>,
    pub post_process_mode: Option<String>,
    pub post_process_app_modes: HashMap<String, String>,
    pub notify_original_on_translate: Option<bool>,
    pub translate_model: Option<String>,
    pub opencode_model: Option<String>,
    pub opencode_modes: Option<Vec<String>>,
    pub opencode_timeout: Option<f64>,
    pub opencode_api_key: Option<String>,
    pub opencode_base_url: Option<String>,
    pub opencode_reasoning: Option<String>,
    pub opencode_fewshots: Option<bool>,
    pub opencode_bin: Option<String>,
    pub translate_backend: Option<String>,
    pub lazy_local_model: Option<bool>,
    pub idle_unload_seconds: Option<u64>,
    pub route_backend: Option<String>,
    pub route_min_confidence: Option<f64>,
    pub bg_prompt_enabled: Option<bool>,
    pub persist_cache: Option<bool>,
    pub ticket_dir: Option<String>,
    pub origin: Option<String>,
    pub context_roots: Vec<String>,
    pub projects_dir: Option<String>,
    pub kb_projects_dir: Option<String>,
    pub direct_slash_commands: Option<bool>,
    pub preroute_without_ticket: Option<bool>,
    pub preroute_only_t3: Option<bool>,
    pub t3_bundle_id: Option<String>,
    pub live_preview_translate_enabled: Option<bool>,
    pub live_preview_timeout: Option<f64>,
    pub live_preview_mlx_timeout: Option<f64>,
    pub live_preview_allow_cold_load: Option<bool>,
    pub editor_bearer_token: Option<String>,
    pub asr_hints_path: Option<String>,
    pub server_log_enabled: Option<bool>,
    pub evolve_enabled: Option<bool>,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            port: 61966,
            model: "Qwen3-4B-Instruct-2507-4bit".into(),
            token: None,
            prompt_backend: None,
            post_process_backend: None,
            post_process_mode: None,
            post_process_app_modes: HashMap::new(),
            notify_original_on_translate: None,
            translate_model: None,
            opencode_model: None,
            opencode_modes: None,
            opencode_timeout: None,
            opencode_api_key: None,
            opencode_base_url: None,
            opencode_reasoning: None,
            opencode_fewshots: None,
            opencode_bin: None,
            translate_backend: None,
            lazy_local_model: None,
            idle_unload_seconds: None,
            route_backend: None,
            route_min_confidence: None,
            bg_prompt_enabled: None,
            persist_cache: None,
            ticket_dir: None,
            origin: None,
            context_roots: Vec::new(),
            projects_dir: None,
            kb_projects_dir: None,
            direct_slash_commands: None,
            preroute_without_ticket: None,
            preroute_only_t3: None,
            t3_bundle_id: None,
            live_preview_translate_enabled: None,
            live_preview_timeout: None,
            live_preview_mlx_timeout: None,
            live_preview_allow_cold_load: None,
            editor_bearer_token: None,
            asr_hints_path: None,
            server_log_enabled: None,
            evolve_enabled: None,
        }
    }
}

impl EditorConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|error| error.to_string())?;
        serde_json::from_str::<Self>(&raw).map_err(|error| error.to_string())
    }

    pub fn prompt_backend(&self) -> &str {
        self.prompt_backend.as_deref().unwrap_or("local")
    }

    pub fn post_process_backend(&self) -> &str {
        self.post_process_backend.as_deref().unwrap_or("local")
    }

    pub fn route_backend(&self) -> &str {
        self.route_backend.as_deref().unwrap_or("local")
    }

    pub fn origin(&self) -> String {
        self.origin
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1".to_string())
    }

    pub fn lazy_local_model(&self) -> bool {
        self.lazy_local_model.unwrap_or(true)
    }

    pub fn persist_cache(&self) -> bool {
        self.persist_cache.unwrap_or(false)
    }

    pub fn bg_prompt_enabled(&self) -> bool {
        self.bg_prompt_enabled.unwrap_or(false)
    }

    pub fn notify_original_on_translate(&self) -> bool {
        self.notify_original_on_translate.unwrap_or(false)
    }

    pub fn preroute_without_ticket(&self) -> bool {
        self.preroute_without_ticket.unwrap_or(false)
    }

    pub fn preroute_only_t3(&self) -> bool {
        self.preroute_only_t3.unwrap_or(true)
    }

    pub fn live_preview_allow_cold_load(&self) -> bool {
        self.live_preview_allow_cold_load.unwrap_or(false)
    }

    pub fn live_preview_translate_enabled(&self) -> bool {
        self.live_preview_translate_enabled.unwrap_or(false)
    }

    pub fn direct_slash_commands(&self) -> bool {
        self.direct_slash_commands.unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
pub struct EditorPaths {
    pub base_dir: PathBuf,
    pub hooks_dir: PathBuf,
}

impl EditorPaths {
    pub fn from_app_data(app_data_dir: &Path) -> Self {
        Self {
            base_dir: app_data_dir.join("LocalEditor"),
            hooks_dir: app_data_dir.join("hooks"),
        }
    }

    pub fn new(base_dir: impl Into<PathBuf>, hooks_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            hooks_dir: hooks_dir.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewOutcome {
    Empty204,
    Busy409,
    Json(Value),
}

struct BgState {
    key: Option<(String, String)>,
    cancel: Option<CancellationToken>,
    done: Option<Arc<AtomicBool>>,
    cancelled: bool,
}

const SPECULATIVE_TTL: Duration = Duration::from_secs(30);

/// Normalizes draft text for speculative-key matching by trimming leading and
/// trailing horizontal whitespace and stripping at most one trailing `,` or
/// sentence `.`. Case, internal whitespace, newlines, `?`, `!`, and ellipses
/// (`...`) stay verbatim because they can change the rewrite.
fn normalize_speculative_text(text: &str) -> String {
    let trimmed = text.trim_matches(|ch| ch == ' ' || ch == '\t');
    let stripped = if let Some(rest) = trimmed.strip_suffix(',') {
        rest
    } else if let Some(rest) = trimmed.strip_suffix('.') {
        if rest.ends_with('.') {
            trimmed
        } else {
            rest
        }
    } else {
        trimmed
    };
    stripped.to_string()
}

/// Returns the longest prefix ending at a clear sentence boundary (`.`/`!`/`?`)
/// followed by whitespace and at least two words of subsequent speech.
///
/// Guards against splitting inside ellipses, decimals/versions, or filenames:
/// the boundary must not be part of `..`, the sentence's last token must not
/// contain `/` or `://`, and a `.` boundary requires an alphabetic character
/// before it plus an uppercase start of the next word (`!`/`?` need no case
/// check). At least three words must precede the boundary so tiny interjections
/// are never dispatched alone.
pub fn extract_completed_sentence_prefix(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut best: Option<&str> = None;
    for (idx, ch) in trimmed.char_indices() {
        if !matches!(ch, '.' | '!' | '?') {
            continue;
        }
        let boundary_end = idx + ch.len_utf8();
        let Some(next) = trimmed[boundary_end..].chars().next() else {
            continue;
        };
        if !next.is_whitespace() {
            continue;
        }
        if ch == '.'
            && (trimmed[..idx].chars().next_back() == Some('.')
                || next == '.'
                || trimmed[..idx].chars().next_back() == Some('\u{2026}')
                || next == '\u{2026}')
        {
            continue;
        }
        let prefix = &trimmed[..boundary_end];
        if prefix.split_whitespace().count() < 3 {
            continue;
        }
        let last_token = prefix.split_whitespace().last().unwrap_or("");
        if last_token.contains('/') || last_token.contains("://") {
            continue;
        }
        if ch == '.' && is_abbreviation_token(last_token) {
            continue;
        }
        let rest = trimmed[boundary_end..].trim_start();
        if rest.split_whitespace().count() < 2 {
            continue;
        }
        if ch == '.' {
            let before_is_alpha = trimmed[..idx]
                .chars()
                .next_back()
                .is_some_and(char::is_alphabetic);
            let next_word_starts_upper = rest
                .split_whitespace()
                .next()
                .and_then(|word| word.chars().find(|c| c.is_alphabetic()))
                .is_some_and(char::is_uppercase);
            if !before_is_alpha || !next_word_starts_upper {
                continue;
            }
        }
        best = Some(prefix);
    }
    best
}

const SENTENCE_ABBREVIATIONS: &[&str] = &[
    "проф", "доц", "акад", "им", "ул", "г", "д", "кв", "стр", "рис", "табл", "т", "п", "см", "др",
    "пр", "mr", "mrs", "ms", "dr", "prof", "st", "vs", "etc", "eg", "ie", "fig", "no",
];

fn is_abbreviation_token(last_token: &str) -> bool {
    let token = last_token.strip_suffix('.').unwrap_or(last_token);
    let token = token
        .trim_matches(|ch: char| !ch.is_alphanumeric())
        .to_lowercase();
    let key = token.replace('.', "");
    !key.is_empty() && SENTENCE_ABBREVIATIONS.contains(&key.as_str())
}

fn combine_translations(prefix: &str, tail: &str, cmd_prefix: &str) -> String {
    let prefix = prefix.trim();
    let mut tail = tail.trim();
    if !cmd_prefix.is_empty() {
        if let Some(rest) = tail.strip_prefix(cmd_prefix) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                tail = rest.trim_start();
            }
        }
    }
    if prefix.is_empty() {
        return tail.to_string();
    }
    if tail.is_empty() {
        return prefix.to_string();
    }
    if tail.starts_with(prefix) {
        return tail.to_string();
    }
    let words: Vec<&str> = prefix.split_whitespace().collect();
    let start = words.len().saturating_sub(25);
    if start > 0 {
        let clipped = words[start..].join(" ");
        if let Some(rest) = tail.strip_prefix(&clipped) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                let rest = rest.trim();
                if rest.is_empty() {
                    return prefix.to_string();
                }
                return format!("{prefix} {rest}");
            }
        }
    }
    format!("{prefix} {tail}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpeculativeKey {
    pp_mode: String,
    cmd_prefix: String,
    text: String,
    ctx: Option<String>,
}

#[derive(Debug, Clone)]
struct SpeculativeResult {
    final_out: String,
    raw_out: String,
    cacheable: bool,
    source_text: String,
}

enum SpeculativeState {
    InFlight {
        id: u64,
        key: SpeculativeKey,
        cancel: CancellationToken,
        rx: tokio::sync::watch::Receiver<Option<Option<SpeculativeResult>>>,
    },
    Ready {
        key: SpeculativeKey,
        result: SpeculativeResult,
        created: Instant,
    },
}

enum SpeculativeLookup {
    Hit(SpeculativeResult),
    InFlight(tokio::sync::watch::Receiver<Option<Option<SpeculativeResult>>>),
    Miss,
}

const INCREMENTAL_PREFIX_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
struct IncrementalPrefixKey {
    cmd_prefix: String,
    prefix_text: String,
    ctx: Option<String>,
}

#[derive(Debug, Clone)]
struct IncrementalPrefixResult {
    english: String,
    cacheable: bool,
}

enum IncrementalPrefixState {
    InFlight {
        id: u64,
        key: IncrementalPrefixKey,
        cancel: CancellationToken,
        rx: tokio::sync::watch::Receiver<Option<Option<IncrementalPrefixResult>>>,
    },
    Ready {
        key: IncrementalPrefixKey,
        result: IncrementalPrefixResult,
        created: Instant,
    },
}

fn incremental_prefix_should_keep(
    state: Option<&IncrementalPrefixState>,
    cmd_prefix: &str,
    ctx: Option<&str>,
    prefix_text: &str,
) -> bool {
    match state {
        Some(IncrementalPrefixState::Ready { key, created, .. })
            if created.elapsed() < INCREMENTAL_PREFIX_TTL =>
        {
            key.cmd_prefix == cmd_prefix
                && key.ctx.as_deref() == ctx
                && key.prefix_text.len() > prefix_text.len()
        }
        Some(IncrementalPrefixState::InFlight { key, .. }) => {
            key.cmd_prefix == cmd_prefix
                && key.ctx.as_deref() == ctx
                && key.prefix_text.len() > prefix_text.len()
        }
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PromptResponse {
    Text(String),
    NotFound,
}

type PromptInputParts = (String, Vec<(String, String)>, Vec<(String, String)>);

pub struct EditorService {
    config: RwLock<EditorConfig>,
    pub paths: EditorPaths,
    pub session_token: String,
    pub bearer_token: String,
    pub origin: String,
    authority: RwLock<String>,
    secret_store: SecretStore,
    pub context: ContextService,
    pub stages: StageStore,
    pub workspace: WorkspaceTerms,
    pub originals: OriginalsStore,
    pub asr_hints: AsrHints,
    pub handoff: RouteHandoff,
    pub edit_cache: EditCache,
    pub prompt_cache: PromptCache,
    pub translate_cache: TranslateCache,
    pub preview: PreviewCoordinator,
    pub preroute: PrerouteTracker,
    pub memory: MemoryExchange,
    pub backend: Arc<dyn LlmBackend>,
    pub local_backend: Arc<dyn LlmBackend>,
    pub hook_pipeline: HookPipeline,
    pub model_gate: Arc<Semaphore>,
    local_model_loaded: AtomicBool,
    ram_only: AtomicBool,
    redact_secrets: AtomicBool,
    translation_disabled: AtomicBool,
    bg: Mutex<BgState>,
    speculative: Mutex<Option<SpeculativeState>>,
    speculative_seq: AtomicU64,
    incremental_prefix: Mutex<Option<IncrementalPrefixState>>,
    incremental_seq: AtomicU64,
    incremental_epoch: AtomicU64,
    preroute_timer: AtomicU64,
}

impl EditorService {
    pub fn new(config: EditorConfig, paths: EditorPaths, secret_store: SecretStore) -> Self {
        Self::new_with_local_backend(config, paths, secret_store, None)
    }

    pub fn new_with_local_backend(
        config: EditorConfig,
        paths: EditorPaths,
        secret_store: SecretStore,
        local_backend: Option<Arc<dyn LlmBackend>>,
    ) -> Self {
        Self::try_new_with_local_backend(config, paths, secret_store, local_backend, false)
            .expect("OS randomness is unavailable")
    }

    fn try_new_with_local_backend(
        mut config: EditorConfig,
        paths: EditorPaths,
        secret_store: SecretStore,
        local_backend: Option<Arc<dyn LlmBackend>>,
        ram_only: bool,
    ) -> Result<Self, String> {
        let asr_hints_path = config
            .asr_hints_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(expand_tilde)
            .unwrap_or_else(|| paths.base_dir.join("asr_hints.json"));
        if config.asr_hints_path.is_none() {
            config.asr_hints_path = Some(asr_hints_path.to_string_lossy().to_string());
        }
        let opencode_api_key = secret_store.resolve(
            OPENCODE_API_KEY,
            "OPENCODE_API_KEY",
            config.opencode_api_key.as_deref(),
        );
        let bearer_token = secret_store
            .resolve(
                EDITOR_BEARER_TOKEN,
                "HANDY_EDITOR_BEARER_TOKEN",
                config
                    .editor_bearer_token
                    .as_deref()
                    .or(config.token.as_deref()),
            )
            .unwrap_or_default();
        let origin = config.origin();
        let ticket_path = route::resolve_ticket_path(config.ticket_dir.as_deref());
        let handoff = RouteHandoff::new(ticket_path);

        let persist = config.persist_cache() && !ram_only;
        let base_dir = paths.base_dir.clone();
        let edit_cache = EditCache::new(Some(base_dir.join("edit_cache.json")), persist);
        let originals = OriginalsStore::new(Some(base_dir.join("originals.json")), persist);
        let snapshot = edit_cache.snapshot_entries();
        originals.seed_from_edit_cache(
            snapshot
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );

        let context_config = ContextConfig::from_settings(
            config.projects_dir.as_deref(),
            &config.context_roots,
            config.kb_projects_dir.as_deref(),
        );
        let opencode_config = OpenCodeConfig::from_editor_config(&config, opencode_api_key);
        let backend: Arc<dyn LlmBackend> = Arc::new(OpenCodeBackend::new(opencode_config));
        let local_backend: Arc<dyn LlmBackend> =
            local_backend.unwrap_or_else(|| Arc::new(DegradedFallbackBackend::new()));
        let local_loaded = !config.lazy_local_model();
        let session_token = random_hex_32()?;
        let service = Self {
            config: RwLock::new(config),
            paths: paths.clone(),
            session_token,
            bearer_token,
            origin,
            authority: RwLock::new(String::new()),
            secret_store,
            context: ContextService::new(context_config),
            stages: StageStore::default(),
            workspace: WorkspaceTerms::new(),
            originals,
            asr_hints: AsrHints::new(Some(asr_hints_path)),
            handoff,
            edit_cache,
            prompt_cache: PromptCache::new(),
            translate_cache: TranslateCache::new(),
            preview: PreviewCoordinator::new(),
            preroute: PrerouteTracker::new(),
            memory: MemoryExchange::new(),
            backend,
            local_backend,
            hook_pipeline: HookPipeline::new(paths.hooks_dir.clone()),
            model_gate: Arc::new(Semaphore::new(1)),
            local_model_loaded: AtomicBool::new(local_loaded),
            ram_only: AtomicBool::new(ram_only),
            redact_secrets: AtomicBool::new(false),
            translation_disabled: AtomicBool::new(false),
            bg: Mutex::new(BgState {
                key: None,
                cancel: None,
                done: None,
                cancelled: false,
            }),
            speculative: Mutex::new(None),
            speculative_seq: AtomicU64::new(0),
            incremental_prefix: Mutex::new(None),
            incremental_seq: AtomicU64::new(0),
            incremental_epoch: AtomicU64::new(0),
            preroute_timer: AtomicU64::new(0),
        };
        Ok(service)
    }

    pub fn load_from_app_data(
        app_data_dir: &Path,
        secret_store: Option<SecretStore>,
    ) -> Result<Self, String> {
        let paths = EditorPaths::from_app_data(app_data_dir);
        let config_path = paths.base_dir.join("local.json");
        let config = if config_path.is_file() {
            EditorConfig::load(&config_path)?
        } else {
            EditorConfig::default()
        };
        let store = secret_store.unwrap_or_else(SecretStore::system_default);
        Self::try_new_with_local_backend(config, paths, store, None, false)
    }

    pub fn load_from_app_data_with_policy(
        app_data_dir: &Path,
        secret_store: Option<SecretStore>,
        ram_only: bool,
        redact_secrets: bool,
    ) -> Result<Self, String> {
        let paths = EditorPaths::from_app_data(app_data_dir);
        let config_path = paths.base_dir.join("local.json");
        let config = if config_path.is_file() {
            EditorConfig::load(&config_path)?
        } else {
            EditorConfig::default()
        };
        let store = secret_store.unwrap_or_else(SecretStore::system_default);
        let service = Self::try_new_with_local_backend(config, paths, store, None, ram_only)?;
        service.apply_host_policy(ram_only, redact_secrets);
        Ok(service)
    }

    pub fn config(&self) -> EditorConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn update_config(&self, config: EditorConfig) {
        let opencode_api_key = self.secret_store.resolve(
            OPENCODE_API_KEY,
            "OPENCODE_API_KEY",
            config.opencode_api_key.as_deref(),
        );
        let opencode_config = OpenCodeConfig::from_editor_config(&config, opencode_api_key);
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
        self.backend.update_config(opencode_config);
    }

    pub fn secret_store(&self) -> &SecretStore {
        &self.secret_store
    }

    /// Apply Handy privacy settings that the editor must honor at runtime.
    pub fn apply_host_policy(&self, ram_only: bool, redact_secrets: bool) {
        self.ram_only.store(ram_only, Ordering::SeqCst);
        self.redact_secrets.store(redact_secrets, Ordering::SeqCst);
        self.backend.set_redact_secrets(redact_secrets);
        let persist = self.config().persist_cache() && !ram_only;
        self.edit_cache.set_persist(persist);
        self.originals.set_persist(persist);
    }

    /// Enable or disable `en_prompt` translation at runtime without altering
    /// `local.json`. When disabled, `en_prompt` falls back to a non-translating
    /// cleanup mode so dictation stays in its original language.
    pub fn set_translation_disabled(&self, disabled: bool) {
        self.translation_disabled.store(disabled, Ordering::SeqCst);
        if disabled {
            self.preview.cancel_live_preview();
        }
    }

    pub fn translation_disabled(&self) -> bool {
        self.translation_disabled.load(Ordering::SeqCst)
    }

    fn redact_remote_input(&self, text: &str) -> (String, Vec<(String, String)>) {
        let ([redacted], placeholders) = self.redact_remote_fields([text]);
        (redacted, placeholders)
    }

    pub(crate) fn redact_remote_fields<const N: usize>(
        &self,
        fields: [&str; N],
    ) -> ([String; N], Vec<(String, String)>) {
        if !self.redact_secrets.load(Ordering::SeqCst) {
            return (fields.map(str::to_string), Vec::new());
        }
        handy_secrets::redact_secret_fields(fields)
    }

    fn restore_remote_output(text: String, placeholders: &[(String, String)]) -> Option<String> {
        Self::restore_remote_output_for_draft(text, placeholders, placeholders)
    }

    fn redact_revision_input(&self, text: &str) -> (String, Vec<(String, String)>) {
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(text) else {
            return self.redact_remote_input(text);
        };
        let draft = object.get("draft").and_then(Value::as_str).unwrap_or("");
        let correction = object
            .get("correction")
            .and_then(Value::as_str)
            .unwrap_or("");
        let ([draft, correction], placeholders) = self.redact_remote_fields([draft, correction]);
        (
            json!({"draft": draft, "correction": correction}).to_string(),
            placeholders,
        )
    }

    fn restore_surviving_placeholders(
        text: String,
        placeholders: &[(String, String)],
    ) -> Option<String> {
        if placeholders.is_empty() {
            return Some(text);
        }
        let prefix = placeholders
            .first()
            .and_then(|(placeholder, _)| Self::placeholder_prefix(placeholder))?;
        let mut restored = String::new();
        let mut rest = text.as_str();
        let mut in_identifier = false;
        let mut after_placeholder = true;
        while !rest.is_empty() {
            if let Some((placeholder, secret)) = Self::issued_placeholder_at(rest, placeholders) {
                restored.push_str(secret);
                in_identifier = Self::identifier_state_after(secret, in_identifier);
                rest = &rest[placeholder.len()..];
                after_placeholder = true;
                continue;
            }
            if rest.starts_with(prefix) {
                if Self::issued_placeholder_overlaps(rest, prefix, placeholders) {
                    let ch = rest.chars().next()?;
                    restored.push(ch);
                    in_identifier = Self::continues_identifier(in_identifier, ch);
                    rest = Self::advance_char(rest);
                    after_placeholder = false;
                    continue;
                }
                return None;
            }
            if (after_placeholder || !in_identifier)
                && Self::damaged_placeholder_at(rest, prefix, placeholders)
            {
                return None;
            }
            let ch = rest.chars().next()?;
            restored.push(ch);
            in_identifier = Self::continues_identifier(in_identifier, ch);
            rest = Self::advance_char(rest);
            after_placeholder = false;
        }
        Some(restored)
    }

    fn issued_placeholder_at<'a>(
        text: &str,
        placeholders: &'a [(String, String)],
    ) -> Option<(&'a str, &'a str)> {
        placeholders.iter().find_map(|(placeholder, secret)| {
            text.starts_with(placeholder)
                .then_some((placeholder.as_str(), secret.as_str()))
        })
    }

    fn issued_placeholder_overlaps(
        text: &str,
        prefix: &str,
        placeholders: &[(String, String)],
    ) -> bool {
        (1..prefix.len()).any(|offset| {
            text.get(offset..).is_some_and(|candidate| {
                Self::issued_placeholder_at(candidate, placeholders).is_some()
            })
        })
    }

    fn damaged_placeholder_at(text: &str, prefix: &str, placeholders: &[(String, String)]) -> bool {
        let leading_underscores = prefix.bytes().take_while(|byte| *byte == b'_').count();
        (1..leading_underscores).any(|dropped| {
            let stem = &prefix[dropped..];
            let Some(after) = text.strip_prefix(stem) else {
                return false;
            };
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return false;
            }
            let tail = &after[digits..];
            if !Self::damaged_token_ended(tail, placeholders) {
                return false;
            }
            let issued = format!("{}{}{}__", &prefix[..dropped], stem, &after[..digits]);
            placeholders
                .iter()
                .any(|(placeholder, _)| placeholder == &issued)
        })
    }

    fn damaged_token_ended(tail: &str, placeholders: &[(String, String)]) -> bool {
        [2usize, 1, 0].into_iter().any(|underscores| {
            let Some(rest) = tail.get(underscores..) else {
                return false;
            };
            if underscores > 0
                && !tail.as_bytes()[..underscores]
                    .iter()
                    .all(|byte| *byte == b'_')
            {
                return false;
            }
            Self::token_ends_at(rest) || Self::issued_placeholder_at(rest, placeholders).is_some()
        })
    }

    fn continues_identifier(in_identifier: bool, ch: char) -> bool {
        ch == '_'
            || unicode_ident::is_xid_start(ch)
            || (in_identifier && unicode_ident::is_xid_continue(ch))
    }

    fn identifier_state_after(text: &str, mut in_identifier: bool) -> bool {
        for ch in text.chars() {
            in_identifier = Self::continues_identifier(in_identifier, ch);
        }
        in_identifier
    }

    fn token_ends_at(text: &str) -> bool {
        text.chars()
            .next()
            .map(|ch| !unicode_ident::is_xid_continue(ch))
            .unwrap_or(true)
    }

    fn advance_char(text: &str) -> &str {
        let mut chars = text.chars();
        chars.next();
        chars.as_str()
    }

    fn placeholder_prefix(placeholder: &str) -> Option<&str> {
        let without_suffix = placeholder.strip_suffix("__")?;
        let index_start = without_suffix
            .rfind(|ch: char| !ch.is_ascii_digit())
            .map(|index| index + 1)?;
        (index_start < without_suffix.len()).then_some(&without_suffix[..index_start])
    }

    fn restore_remote_output_for_draft(
        text: String,
        placeholders: &[(String, String)],
        required: &[(String, String)],
    ) -> Option<String> {
        if placeholders.is_empty() {
            return Some(text);
        }
        if required
            .iter()
            .any(|(placeholder, _)| !text.contains(placeholder))
        {
            return None;
        }
        if placeholders.iter().any(|(placeholder, _)| {
            text.contains(placeholder)
                && !required
                    .iter()
                    .any(|(required_placeholder, _)| required_placeholder == placeholder)
        }) {
            return None;
        }
        Some(required.iter().fold(text, |text, (placeholder, secret)| {
            text.replace(placeholder, secret)
        }))
    }

    pub fn set_bound_port(&self, port: u16) {
        if let Ok(mut authority) = self.authority.write() {
            *authority = format!("127.0.0.1:{port}");
        }
    }

    pub fn authority(&self) -> String {
        let current = self
            .authority
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        if !current.is_empty() {
            return current;
        }
        format!("127.0.0.1:{}", self.config().port)
    }

    pub fn expected_host(&self) -> String {
        self.authority()
    }

    pub fn ticket_enabled(&self) -> bool {
        self.handoff.ticket_path().is_some()
    }

    pub fn session_path(&self) -> Option<PathBuf> {
        self.handoff.session_path()
    }

    pub fn ensure_session_file(&self, force: bool) {
        let Some(path) = self.session_path() else {
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        if !parent.exists() {
            return;
        }
        if !force && path.exists() {
            return;
        }
        let Ok(mut file) = tempfile::NamedTempFile::new_in(parent) else {
            return;
        };
        let payload = json!({ "token": self.session_token });
        if serde_json::to_writer(&mut file, &payload).is_err() {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600));
        }
        let _ = file.persist(path);
    }

    pub fn clear_session_file(&self) {
        if let Some(path) = self.session_path() {
            let _ = fs::remove_file(path);
        }
    }

    pub fn local_model_loaded(&self) -> bool {
        self.local_model_loaded.load(Ordering::SeqCst)
    }

    pub fn set_local_model_loaded(&self, loaded: bool) {
        self.local_model_loaded.store(loaded, Ordering::SeqCst);
    }

    pub fn active_model(&self) -> Option<String> {
        if self.local_model_loaded() {
            Some(self.config().model)
        } else {
            None
        }
    }

    pub fn model_gate(&self) -> Arc<Semaphore> {
        self.model_gate.clone()
    }

    pub async fn acquire_model_permit(&self) -> OwnedSemaphorePermit {
        self.model_gate
            .clone()
            .acquire_owned()
            .await
            .expect("model semaphore is never closed")
    }

    pub fn try_acquire_model_permit(&self) -> Option<OwnedSemaphorePermit> {
        self.model_gate.clone().try_acquire_owned().ok()
    }

    pub fn context_terms(&self, cwd: &str) -> Option<Vec<String>> {
        let terms = self.context.context(cwd)?;
        self.workspace.set(&terms);
        Some(terms)
    }

    pub async fn context_terms_async(&self, cwd: &str) -> Option<Vec<String>> {
        let terms = self.context.context_async(cwd).await?;
        self.workspace.set(&terms);
        Some(terms)
    }

    pub fn original_for(&self, text: &str) -> String {
        let text = text.trim();
        if text.is_empty() {
            return String::new();
        }
        self.originals.get(text)
    }

    pub fn original_meta(&self, text: &str) -> Value {
        let text = text.trim();
        let original = if text.is_empty() {
            String::new()
        } else {
            self.originals.get(text)
        };
        let hints = if original.is_empty() {
            Vec::new()
        } else {
            self.asr_hints.matches(&original, text)
        };
        let mut meta = Map::new();
        meta.insert("original".into(), Value::String(original));
        meta.insert(
            "hints".into(),
            serde_json::to_value(hints).unwrap_or_else(|_| Value::Array(Vec::new())),
        );
        let timings = self.stages.timings_for(text);
        if !timings.is_empty() {
            meta.insert(
                "timings".into(),
                serde_json::to_value(timings).unwrap_or(Value::Null),
            );
        }
        Value::Object(meta)
    }

    pub fn record_stages(&self, text: &str, stages: &[(&str, f64)]) {
        self.stages.record(text, stages);
    }

    pub fn stage_timings_for(&self, text: &str) -> HashMap<String, f64> {
        self.stages.timings_for(text)
    }

    pub fn apply_personal(&self, text: &str) -> (String, Vec<(String, String)>) {
        let ctx = profile_text(&self.paths.hooks_dir, text);
        let (updated, hits, _enabled) =
            hook_pipeline::apply_personal_rules_cached(&self.paths.hooks_dir, text, Some(&ctx));
        (updated, hits)
    }

    pub fn resolve_post_process_mode(&self) -> String {
        let config = self.config();
        let mut default_mode = config
            .post_process_mode
            .clone()
            .unwrap_or_else(|| "clear".to_string());
        if prompts::is_draft_mode(&default_mode)
            || default_mode == "en_prompt_live"
            || !prompts::is_prompt_mode(&default_mode)
        {
            default_mode = "clear".to_string();
        }
        if !config.post_process_app_modes.is_empty() {
            if let Some(bundle) = frontmost_bundle_id() {
                let bundle = bundle.to_lowercase();
                if !bundle.is_empty() {
                    for (key, value) in &config.post_process_app_modes {
                        if key.to_lowercase() == bundle
                            && !prompts::is_draft_mode(value)
                            && value != "en_prompt_live"
                            && prompts::is_prompt_mode(value)
                        {
                            return self.apply_translation_toggle(value.clone(), &default_mode);
                        }
                    }
                }
            }
        }
        self.apply_translation_toggle(default_mode.clone(), &default_mode)
    }

    fn apply_translation_toggle(&self, resolved: String, default_mode: &str) -> String {
        if self.translation_disabled() && resolved == "en_prompt" {
            if default_mode != "en_prompt"
                && !prompts::is_draft_mode(default_mode)
                && default_mode != "en_prompt_live"
                && prompts::is_prompt_mode(default_mode)
            {
                return default_mode.to_string();
            }
            return "clear".to_string();
        }
        resolved
    }

    pub fn should_preroute(&self) -> bool {
        if self.handoff.ticket_path().is_none() && !self.config().preroute_without_ticket() {
            return false;
        }
        let config = self.config();
        if !config.preroute_only_t3() {
            return true;
        }
        let target = config
            .t3_bundle_id
            .clone()
            .unwrap_or_else(|| "com.t3tools.t3code".to_string())
            .to_lowercase();
        frontmost_bundle_id()
            .map(|bundle| bundle.to_lowercase() == target)
            .unwrap_or(false)
    }

    fn build_en_prompt_input_with_secrets(
        &self,
        text: &str,
        ctx: Option<&str>,
    ) -> PromptInputParts {
        self.build_en_prompt_input_with_prev(text, ctx, None)
    }

    fn build_en_prompt_input_with_prev(
        &self,
        text: &str,
        ctx: Option<&str>,
        previous_english: Option<&str>,
    ) -> PromptInputParts {
        let terms = filter_workspace_terms(&self.workspace.get(), text, ctx).join(", ");
        let previous = previous_english
            .map(str::trim)
            .filter(|previous| !previous.is_empty())
            .unwrap_or("");
        let ([text, ctx, terms, previous_redacted], placeholders) =
            self.redact_remote_fields([text, ctx.unwrap_or(""), &terms, previous]);
        let previous_tail = {
            let words: Vec<&str> = previous_redacted.split_whitespace().collect();
            let start = words.len().saturating_sub(25);
            words[start..].join(" ")
        };
        let draft_placeholders: Vec<_> = placeholders
            .iter()
            .filter(|(placeholder, _)| text.contains(placeholder))
            .cloned()
            .collect();
        let ctx: String = ctx.chars().take(300).collect();
        let mut lines = Vec::new();
        if !ctx.is_empty() {
            lines.push(format!("[Window context: {ctx}]"));
        }
        if !terms.is_empty() {
            lines.push(format!("[Workspace terms: {terms}]"));
        }
        if !previous_tail.is_empty() {
            lines.push(format!("[Previous English: {previous_tail}]"));
        }
        let prompt = if lines.is_empty() {
            text
        } else {
            format!("{}\n{text}", lines.join("\n"))
        };
        (prompt, placeholders, draft_placeholders)
    }

    fn notify_original_async(&self, text: &str) {
        if !self.config().notify_original_on_translate() {
            return;
        }
        let snippet: String = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(180)
            .collect();
        if snippet.is_empty() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            std::thread::spawn(move || {
                let _ = std::process::Command::new("osascript")
                    .args([
                        "-e",
                        "on run argv",
                        "-e",
                        "display notification (item 1 of argv) with title \"Handy (RU -> EN)\"",
                        "-e",
                        "end run",
                        &snippet,
                    ])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = snippet;
        }
    }

    fn already_clean(text: &str) -> bool {
        static NEEDS_EDIT_FILLER: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"(?i)\b(?:ну|типа|короче|как бы|э+м*|ммм+|хм+)\b")
                .expect("needs edit filler")
        });
        static REPEAT: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"(?i)\b([а-яёa-z]{2,})\s*,?\s+([а-яёa-z]{2,})\b")
                .expect("needs edit repeat")
        });
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        let needs_edit = NEEDS_EDIT_FILLER.is_match(trimmed)
            || REPEAT.captures_iter(trimmed).any(|captures| {
                captures
                    .get(1)
                    .zip(captures.get(2))
                    .is_some_and(|(left, right)| {
                        left.as_str().to_lowercase() == right.as_str().to_lowercase()
                    })
            });
        if needs_edit {
            return false;
        }
        let first = trimmed.chars().next().unwrap_or('\0');
        if first.is_lowercase() {
            return false;
        }
        let words = trimmed.split_whitespace().count();
        words <= 3
            && trimmed
                .chars()
                .last()
                .is_some_and(|ch| matches!(ch, '.' | '!' | '?'))
    }

    fn take_or_subscribe_speculative(&self, key: &SpeculativeKey) -> SpeculativeLookup {
        let mut guard = self
            .speculative
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.take() {
            Some(SpeculativeState::Ready {
                key: cached_key,
                result,
                created,
            }) if cached_key == *key && created.elapsed() < SPECULATIVE_TTL => {
                SpeculativeLookup::Hit(result)
            }
            Some(SpeculativeState::InFlight {
                key: inflight_key,
                rx,
                ..
            }) if inflight_key == *key => SpeculativeLookup::InFlight(rx),
            Some(SpeculativeState::InFlight { cancel, .. }) => {
                cancel.cancel();
                SpeculativeLookup::Miss
            }
            Some(SpeculativeState::Ready { .. }) | None => SpeculativeLookup::Miss,
        }
    }

    /// Cancel only the full-transcript speculative rewrite, leaving any
    /// incremental sentence-prefix translation alive.
    pub fn cancel_speculative_rewrite(&self) {
        let mut guard = self
            .speculative
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(SpeculativeState::InFlight { cancel, .. }) = guard.take() {
            cancel.cancel();
        }
    }

    fn clear_incremental_prefix(&self) {
        self.incremental_epoch.fetch_add(1, Ordering::SeqCst);
        let mut guard = self
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(IncrementalPrefixState::InFlight { cancel, .. }) = guard.take() {
            cancel.cancel();
        }
    }

    pub fn cancel_speculative(&self) {
        self.cancel_speculative_rewrite();
        self.clear_incremental_prefix();
    }

    #[allow(clippy::too_many_arguments)]
    async fn rewrite_uncached(
        &self,
        s: &str,
        pp_mode: &str,
        ctx: Option<&str>,
        cmd_prefix: &str,
        write_edit_cache: bool,
        allow_fallback: bool,
        cancel: Option<CancellationToken>,
    ) -> Option<SpeculativeResult> {
        self.rewrite_uncached_with_prev(
            s,
            pp_mode,
            ctx,
            cmd_prefix,
            write_edit_cache,
            allow_fallback,
            cancel,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn rewrite_uncached_with_prev(
        &self,
        s: &str,
        pp_mode: &str,
        ctx: Option<&str>,
        cmd_prefix: &str,
        write_edit_cache: bool,
        allow_fallback: bool,
        cancel: Option<CancellationToken>,
        previous_english: Option<&str>,
    ) -> Option<SpeculativeResult> {
        let config = self.config();
        if cancel.as_ref().is_some_and(CancellationToken::is_set) {
            return None;
        }
        let opencode_active =
            config.post_process_backend() == "opencode" && self.backend.is_enabled(pp_mode);
        if !opencode_active && !allow_fallback {
            return None;
        }
        if opencode_active {
            let (ocp_input, placeholders, draft_required) = if pp_mode == "en_prompt" {
                self.build_en_prompt_input_with_prev(s, ctx, previous_english)
            } else {
                let ([remote_s, remote_ctx_owned], placeholders) =
                    self.redact_remote_fields([s, ctx.unwrap_or("")]);
                let draft_required = placeholders
                    .iter()
                    .filter(|(placeholder, _)| remote_s.contains(placeholder))
                    .cloned()
                    .collect();
                let remote_ctx = ctx.map(|_| remote_ctx_owned);
                let clipped_ctx = remote_ctx
                    .as_deref()
                    .map(|ctx| ctx.chars().take(300).collect::<String>());
                let input = if let Some(ctx) = clipped_ctx.as_deref().filter(|ctx| !ctx.is_empty())
                {
                    format!("[Context: {ctx}]\n{remote_s}")
                } else {
                    remote_s
                };
                (input, placeholders, draft_required)
            };
            match self
                .backend
                .rewrite_with_meta(&ocp_input, pp_mode, cancel.clone())
                .await
            {
                Ok(output) if !output.text.is_empty() => {
                    let cacheable = !output.truncated();
                    let out = output.text;
                    if cancel.as_ref().is_some_and(CancellationToken::is_set) {
                        return None;
                    }
                    if let Some(out) =
                        Self::restore_remote_output_for_draft(out, &placeholders, &draft_required)
                    {
                        let final_out = if !cmd_prefix.is_empty() && !out.starts_with(cmd_prefix) {
                            format!("{cmd_prefix} {out}")
                        } else {
                            out.clone()
                        };
                        if write_edit_cache && cacheable {
                            self.edit_cache.put(pp_mode, s, &out);
                        }
                        return Some(SpeculativeResult {
                            final_out,
                            raw_out: out,
                            cacheable,
                            source_text: s.to_string(),
                        });
                    }
                }
                Ok(_) | Err(_) => {}
            }
            if !allow_fallback {
                return None;
            }
        }
        if cancel.as_ref().is_some_and(CancellationToken::is_set) {
            return None;
        }
        if pp_mode != "en_prompt" && Self::already_clean(s) {
            let final_out = if cmd_prefix.is_empty() {
                s.to_string()
            } else {
                format!("{cmd_prefix} {s}")
            };
            return Some(SpeculativeResult {
                final_out,
                raw_out: s.to_string(),
                cacheable: false,
                source_text: s.to_string(),
            });
        }
        let _permit = self.acquire_model_permit().await;
        if cancel.as_ref().is_some_and(CancellationToken::is_set) {
            return None;
        }
        let raw = match self.local_backend.rewrite(s, pp_mode, cancel).await {
            Ok(raw) if !raw.is_empty() => raw,
            _ => s.to_string(),
        };
        let res = if raw == s {
            s.to_string()
        } else {
            glossary::checked(s, &raw)
        };
        let final_out = if cmd_prefix.is_empty() {
            res.clone()
        } else {
            format!("{cmd_prefix} {res}")
        };
        Some(SpeculativeResult {
            final_out,
            raw_out: res,
            cacheable: false,
            source_text: s.to_string(),
        })
    }

    async fn take_or_subscribe_incremental_prefix(
        &self,
        cmd_prefix: &str,
        ctx: Option<&str>,
        s: &str,
    ) -> Option<(String, IncrementalPrefixResult)> {
        let mut subscription = None;
        {
            let mut guard = self
                .incremental_prefix
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matches = |key: &IncrementalPrefixKey| -> bool {
                key.cmd_prefix == cmd_prefix
                    && key.ctx.as_deref() == ctx
                    && key.prefix_text.len() < s.len()
                    && s.starts_with(&key.prefix_text)
                    && s[key.prefix_text.len()..].starts_with(char::is_whitespace)
                    && !s[key.prefix_text.len()..].trim().is_empty()
            };
            let ready = match guard.as_ref() {
                Some(IncrementalPrefixState::Ready {
                    key,
                    created,
                    result,
                }) if created.elapsed() < INCREMENTAL_PREFIX_TTL && matches(key) => {
                    Some((key.prefix_text.clone(), result.clone()))
                }
                _ => None,
            };
            if let Some((prefix_text, result)) = ready {
                guard.take();
                return Some((prefix_text, result));
            }
            match guard.as_ref() {
                Some(IncrementalPrefixState::InFlight { key, rx, .. }) if matches(key) => {
                    subscription = Some((key.prefix_text.clone(), rx.clone(), key.clone()));
                }
                _ => {
                    if let Some(IncrementalPrefixState::InFlight { cancel, .. }) = guard.take() {
                        cancel.cancel();
                    }
                }
            }
        }
        let (prefix_text, mut rx, subscribed_key) = subscription?;
        let outcome = loop {
            let outcome = rx.borrow_and_update().clone();
            if let Some(outcome) = outcome {
                break outcome;
            }
            if rx.changed().await.is_err() {
                break None;
            }
        };
        {
            let mut guard = self
                .incremental_prefix
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let still_subscribed = match guard.as_ref() {
                Some(IncrementalPrefixState::Ready { key, .. })
                | Some(IncrementalPrefixState::InFlight { key, .. }) => *key == subscribed_key,
                None => false,
            };
            if still_subscribed {
                if let Some(IncrementalPrefixState::InFlight { cancel, .. }) = guard.take() {
                    cancel.cancel();
                } else {
                    let _ = guard.take();
                }
            }
        }
        outcome.map(|result| (prefix_text, result))
    }

    /// Translate a completed sentence prefix mid-recording so the final tail
    /// only needs a continuation call on release.
    pub async fn speculative_sentence_prefix(&self, raw_prefix: &str) {
        if self.resolve_post_process_mode() != "en_prompt" {
            return;
        }
        let epoch = self.incremental_epoch.load(Ordering::SeqCst);
        let (ctx, s) = split_handy_context(raw_prefix);
        let (mut s, _hits) = self.apply_personal(&s);
        let config = self.config();
        let mut cmd_prefix = String::new();
        if config.direct_slash_commands() {
            let (route, rest) = route::detect_direct_pstack(&s);
            if !route.is_empty() {
                cmd_prefix = format!("/{route}");
                s = rest;
            }
        }
        if s.trim().is_empty()
            || s.chars().count() > 1800
            || s.contains("<|")
            || s.contains("```")
            || !has_cyrillic(&s)
        {
            return;
        }
        let key = IncrementalPrefixKey {
            cmd_prefix: cmd_prefix.clone(),
            prefix_text: s.clone(),
            ctx: ctx.clone(),
        };
        {
            let guard = self
                .incremental_prefix
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if incremental_prefix_should_keep(guard.as_ref(), &cmd_prefix, ctx.as_deref(), &s) {
                return;
            }
            match guard.as_ref() {
                Some(IncrementalPrefixState::Ready {
                    key: current,
                    created,
                    ..
                }) if *current == key && created.elapsed() < INCREMENTAL_PREFIX_TTL => return,
                Some(IncrementalPrefixState::InFlight { key: current, .. }) if *current == key => {
                    return;
                }
                _ => {}
            }
        }
        let previous = {
            let guard = self
                .incremental_prefix
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(IncrementalPrefixState::Ready {
                    key: current,
                    result,
                    created,
                }) if created.elapsed() < INCREMENTAL_PREFIX_TTL
                    && current.cmd_prefix == cmd_prefix
                    && current.ctx == ctx
                    && current.prefix_text.len() < s.len()
                    && s.starts_with(&current.prefix_text)
                    && s[current.prefix_text.len()..].starts_with(char::is_whitespace)
                    && !s[current.prefix_text.len()..].trim().is_empty() =>
                {
                    Some((current.prefix_text.clone(), result.clone()))
                }
                _ => None,
            }
        };
        let id = self.incremental_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = CancellationToken::new();
        let (tx, rx) = tokio::sync::watch::channel(None);
        {
            let mut guard = self
                .incremental_prefix
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if incremental_prefix_should_keep(guard.as_ref(), &cmd_prefix, ctx.as_deref(), &s) {
                return;
            }
            match guard.as_ref() {
                Some(IncrementalPrefixState::Ready {
                    key: current,
                    created,
                    ..
                }) if *current == key && created.elapsed() < INCREMENTAL_PREFIX_TTL => return,
                Some(IncrementalPrefixState::InFlight { key: current, .. }) if *current == key => {
                    return;
                }
                _ => {}
            }
            if let Some(IncrementalPrefixState::InFlight {
                cancel: previous_cancel,
                ..
            }) = guard.take()
            {
                previous_cancel.cancel();
            }
            *guard = Some(IncrementalPrefixState::InFlight {
                id,
                key: key.clone(),
                cancel: cancel.clone(),
                rx,
            });
        }
        let translated = if let Some((previous_text, previous_result)) = previous {
            let delta = s[previous_text.len()..].trim();
            self.rewrite_uncached_with_prev(
                delta,
                "en_prompt",
                ctx.as_deref(),
                "",
                false,
                false,
                Some(cancel.clone()),
                Some(&previous_result.english),
            )
            .await
            .map(|tail| IncrementalPrefixResult {
                english: combine_translations(&previous_result.english, &tail.raw_out, &cmd_prefix),
                cacheable: previous_result.cacheable && tail.cacheable,
            })
        } else {
            self.rewrite_uncached_with_prev(
                &s,
                "en_prompt",
                ctx.as_deref(),
                "",
                false,
                false,
                Some(cancel.clone()),
                None,
            )
            .await
            .map(|result| IncrementalPrefixResult {
                english: result.raw_out,
                cacheable: result.cacheable,
            })
        };
        let cancelled = cancel.is_set();
        let epoch_changed = self.incremental_epoch.load(Ordering::SeqCst) != epoch;
        let published = if cancelled || epoch_changed {
            None
        } else {
            translated.filter(|result| result.cacheable)
        };
        {
            let mut guard = self
                .incremental_prefix
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let still_current = self.incremental_epoch.load(Ordering::SeqCst) == epoch
                && matches!(
                    guard.as_ref(),
                    Some(IncrementalPrefixState::InFlight { id: current, .. }) if *current == id
                );
            if still_current {
                *guard = published
                    .clone()
                    .map(|result| IncrementalPrefixState::Ready {
                        key,
                        result,
                        created: Instant::now(),
                    });
            }
        }
        let _ = tx.send(Some(published));
    }

    /// Run a speculative final rewrite for a partial transcript paused mid-recording
    /// and cache the result so `edit` can return immediately if the final transcript matches.
    pub async fn speculative_rewrite(&self, raw: &str) {
        let (ctx, s) = split_handy_context(raw);
        if s.trim().is_empty() || s.chars().count() > 1800 || s.contains("<|") || s.contains("```")
        {
            return;
        }
        let pp_mode = self.resolve_post_process_mode();
        let (mut s, _hits) = self.apply_personal(&s);
        let config = self.config();
        let mut cmd_prefix = String::new();
        if pp_mode == "en_prompt" && config.direct_slash_commands() {
            let (route, rest) = route::detect_direct_pstack(&s);
            if !route.is_empty() {
                cmd_prefix = format!("/{route}");
                s = rest;
                if s.trim().is_empty() {
                    return;
                }
            }
        }
        static EN_FILLER: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"(?i)\b(?:uh+m*|um+|hmm+)\b").expect("en filler regex"));
        if pp_mode == "en_prompt"
            && !has_cyrillic(&s)
            && !EN_FILLER.is_match(&s)
            && s.split_whitespace().count() <= 12
        {
            return;
        }
        if pp_mode != "en_prompt" && Self::already_clean(&s) {
            return;
        }
        let use_cache =
            pp_mode != "en_prompt" || (ctx.is_none() && s.split_whitespace().count() > 2);
        if use_cache && self.edit_cache.get(&pp_mode, &s).is_some() {
            return;
        }

        let key = SpeculativeKey {
            pp_mode: pp_mode.clone(),
            cmd_prefix: cmd_prefix.clone(),
            text: normalize_speculative_text(&s),
            ctx: ctx.clone(),
        };
        let id = self.speculative_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = CancellationToken::new();
        let (tx, rx) = tokio::sync::watch::channel(None);
        {
            let mut guard = self
                .speculative
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(SpeculativeState::Ready {
                    key: cached_key,
                    created,
                    ..
                }) if *cached_key == key && created.elapsed() < SPECULATIVE_TTL => {
                    return;
                }
                Some(SpeculativeState::InFlight {
                    key: inflight_key, ..
                }) if *inflight_key == key => {
                    return;
                }
                _ => {}
            }
            if let Some(SpeculativeState::InFlight { cancel: prev, .. }) = guard.take() {
                prev.cancel();
            }
            *guard = Some(SpeculativeState::InFlight {
                id,
                key: key.clone(),
                cancel: cancel.clone(),
                rx,
            });
        }

        let result = self
            .rewrite_uncached(
                &s,
                &pp_mode,
                ctx.as_deref(),
                &cmd_prefix,
                false,
                false,
                Some(cancel.clone()),
            )
            .await;

        let cancelled = cancel.is_set();
        let published = if cancelled { None } else { result };
        {
            let mut guard = self
                .speculative
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let still_current = matches!(
                guard.as_ref(),
                Some(SpeculativeState::InFlight { id: cur, .. }) if *cur == id
            );
            if still_current {
                *guard = published.clone().map(|result| SpeculativeState::Ready {
                    key,
                    result,
                    created: Instant::now(),
                });
            }
        }
        let _ = tx.send(Some(published));
    }

    async fn rewrite(
        &self,
        mut s: String,
        pp_mode: &str,
        ctx: Option<String>,
        _hits: Vec<(String, String)>,
        timings: &mut HashMap<String, f64>,
    ) -> String {
        let config = self.config();
        let mut cmd_prefix = String::new();
        if pp_mode == "en_prompt" && config.direct_slash_commands() {
            let (route, rest) = route::detect_direct_pstack(&s);
            if !route.is_empty() {
                cmd_prefix = format!("/{route}");
                s = rest;
                if s.trim().is_empty() {
                    return cmd_prefix;
                }
            }
        }
        static EN_FILLER: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"(?i)\b(?:uh+m*|um+|hmm+)\b").expect("en filler regex"));
        if pp_mode == "en_prompt"
            && !has_cyrillic(&s)
            && !EN_FILLER.is_match(&s)
            && s.split_whitespace().count() <= 12
        {
            let res = s.trim().to_string();
            return if cmd_prefix.is_empty() {
                res
            } else {
                format!("{cmd_prefix} {res}")
            };
        }
        if pp_mode != "en_prompt" && Self::already_clean(&s) {
            return if cmd_prefix.is_empty() {
                s
            } else {
                format!("{cmd_prefix} {s}")
            };
        }
        let started = Instant::now();
        // The edit cache keys on the draft alone. A contextual translation can depend
        // on caller-supplied history that may be absent from the next request.
        let use_cache =
            pp_mode != "en_prompt" || (ctx.is_none() && s.split_whitespace().count() > 2);
        let spec_key = SpeculativeKey {
            pp_mode: pp_mode.to_string(),
            cmd_prefix: cmd_prefix.clone(),
            text: normalize_speculative_text(&s),
            ctx: ctx.clone(),
        };
        let speculative_hit = match self.take_or_subscribe_speculative(&spec_key) {
            SpeculativeLookup::Hit(result) => Some(result),
            SpeculativeLookup::InFlight(mut rx) => loop {
                if let Some(outcome) = rx.borrow_and_update().clone() {
                    break outcome;
                }
                if rx.changed().await.is_err() {
                    break None;
                }
            },
            SpeculativeLookup::Miss => None,
        };
        if let Some(spec) = speculative_hit {
            // Only persist when the speculative rewrite saw this exact draft:
            // normalized keys can still differ in case, spacing, or punctuation.
            if use_cache && spec.cacheable && spec.source_text == s {
                self.edit_cache.put(pp_mode, &s, &spec.raw_out);
            }
            if pp_mode == "en_prompt" {
                timings.insert("translationMs".into(), elapsed_ms(started));
                self.originals.put(&spec.final_out, &s);
                self.notify_original_async(&s);
            }
            return spec.final_out;
        }
        if use_cache {
            if let Some(cached) = self.edit_cache.get(pp_mode, &s) {
                let final_out = if !cmd_prefix.is_empty() && !cached.starts_with(&cmd_prefix) {
                    format!("{cmd_prefix} {cached}")
                } else {
                    cached
                };
                if pp_mode == "en_prompt" {
                    timings.insert("translationMs".into(), elapsed_ms(started));
                    self.originals.put(&final_out, &s);
                    self.notify_original_async(&s);
                }
                return final_out;
            }
        }
        if pp_mode == "en_prompt" {
            if let Some((prefix_text, prefix_result)) = self
                .take_or_subscribe_incremental_prefix(&cmd_prefix, ctx.as_deref(), &s)
                .await
            {
                if prefix_result.cacheable {
                    let tail = s[prefix_text.len()..].trim();
                    if !tail.is_empty() {
                        if let Some(tail_result) = self
                            .rewrite_uncached_with_prev(
                                tail,
                                pp_mode,
                                ctx.as_deref(),
                                "",
                                false,
                                false,
                                None,
                                Some(&prefix_result.english),
                            )
                            .await
                        {
                            if tail_result.cacheable {
                                let combined_raw = combine_translations(
                                    &prefix_result.english,
                                    &tail_result.raw_out,
                                    &cmd_prefix,
                                );
                                let final_out = if cmd_prefix.is_empty()
                                    || combined_raw.starts_with(&cmd_prefix)
                                {
                                    combined_raw.clone()
                                } else {
                                    format!("{cmd_prefix} {combined_raw}")
                                };
                                if use_cache {
                                    self.edit_cache.put(pp_mode, &s, &combined_raw);
                                }
                                timings.insert("translationMs".into(), elapsed_ms(started));
                                self.originals.put(&final_out, &s);
                                self.notify_original_async(&s);
                                return final_out;
                            }
                        }
                    }
                }
            }
        }
        let final_out = self
            .rewrite_uncached(
                &s,
                pp_mode,
                ctx.as_deref(),
                &cmd_prefix,
                use_cache,
                true,
                None,
            )
            .await
            .map(|res| res.final_out)
            .unwrap_or_else(|| {
                if cmd_prefix.is_empty() {
                    s.clone()
                } else {
                    format!("{cmd_prefix} {s}")
                }
            });
        if pp_mode == "en_prompt" && final_out != s {
            timings.insert("translationMs".into(), elapsed_ms(started));
            self.originals.put(&final_out, &s);
            self.notify_original_async(&s);
        }
        final_out
    }

    /// Process text submitted through macOS Services or the private UI
    /// `process-text` endpoint. Unlike dictation, this path is fail-closed:
    /// it skips the dictation short-circuits and returns an error when the
    /// configured backend is unavailable, fails, or returns no output.
    pub async fn process_service_text(&self, text: &str, mode: &str) -> Result<String, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("text is empty".into());
        }
        if !prompts::is_prompt_mode(mode) {
            return Err(format!("unsupported post-process mode: {mode}"));
        }
        let config = self.config();
        let opencode_active = config.post_process_backend() == "opencode";
        let out = if opencode_active {
            if !self.backend.is_enabled(mode) {
                return Err(format!(
                    "backend is not enabled for mode {mode}: {}",
                    self.backend
                        .last_http_error()
                        .unwrap_or_else(|| "unavailable".into())
                ));
            }
            let (input, placeholders, draft_required) = if mode == "en_prompt" {
                self.build_en_prompt_input_with_secrets(trimmed, None)
            } else {
                let ([remote_s], placeholders) = self.redact_remote_fields([trimmed]);
                let draft_required: Vec<_> = placeholders
                    .iter()
                    .filter(|(placeholder, _)| remote_s.contains(placeholder))
                    .cloned()
                    .collect();
                (remote_s, placeholders, draft_required)
            };
            let raw = self
                .backend
                .rewrite(&input, mode, None)
                .await
                .map_err(|error| format!("backend failed: {error}"))?;
            if raw.trim().is_empty() {
                return Err("backend returned empty output".into());
            }
            Self::restore_remote_output_for_draft(raw, &placeholders, &draft_required)
                .ok_or_else(|| "backend response lost a secret placeholder".to_string())?
        } else {
            let _permit = self.acquire_model_permit().await;
            let out = self
                .local_backend
                .rewrite(trimmed, mode, None)
                .await
                .map_err(|error| format!("backend failed: {error}"))?;
            if out.trim().is_empty() {
                return Err("backend returned empty output".into());
            }
            out
        };
        let trimmed_out = out.trim();
        if trimmed_out.is_empty() {
            return Err("backend returned empty output".into());
        }
        Ok(trimmed_out.to_string())
    }

    pub async fn edit(
        &self,
        raw: &str,
        pp_mode: &str,
        timings: &mut HashMap<String, f64>,
    ) -> String {
        let (ctx, s) = split_handy_context(raw);
        if s.trim().is_empty() || s.chars().count() > 1800 || s.contains("<|") || s.contains("```")
        {
            return s;
        }
        let started = Instant::now();
        let (s, hits) = self.apply_personal(&s);
        timings.insert("correctionMs".into(), elapsed_ms(started));
        self.cancel_bg_prompt(None);
        let started = Instant::now();
        let result = self.rewrite(s, pp_mode, ctx, hits, timings).await;
        if !timings.contains_key("translationMs") {
            let extra = elapsed_ms(started);
            *timings.entry("correctionMs".into()).or_insert(0.0) += extra;
        }
        result
    }

    pub async fn handle_live_preview(
        &self,
        raw_text: &str,
        raw_ctx: Option<&str>,
    ) -> PreviewOutcome {
        let config = self.config();
        if self.translation_disabled()
            || (self.resolve_post_process_mode() != "en_prompt"
                && !config.live_preview_translate_enabled())
        {
            return PreviewOutcome::Empty204;
        }
        let text = self.apply_personal(raw_text).0.trim().to_string();
        if text.is_empty() {
            return PreviewOutcome::Empty204;
        }
        if !has_cyrillic(&text) {
            self.preview.cancel_live_preview();
            return PreviewOutcome::Json(json!({
                "translation": text,
                "backend": "passthrough",
            }));
        }
        let ([remote_text, redacted_ctx], placeholders) =
            self.redact_remote_fields([&text, raw_ctx.unwrap_or("")]);
        let context_words: Vec<&str> = redacted_ctx.split_whitespace().collect();
        let start = context_words.len().saturating_sub(15);
        let context_en = context_words[start..].join(" ");
        let context_opt = if context_en.is_empty() {
            None
        } else {
            Some(context_en.as_str())
        };
        let (generation, token) = self.preview.start_live_preview();
        let outcome = async {
            if config.post_process_backend() == "opencode" && self.backend.is_enabled("en_prompt") {
                let draft_required: Vec<_> = placeholders
                    .iter()
                    .filter(|(placeholder, _)| remote_text.contains(placeholder))
                    .cloned()
                    .collect();
                let remote_context = context_opt;
                let out = self
                    .backend
                    .translate_preview(&remote_text, remote_context.as_deref(), Some(token.clone()))
                    .await;
                if token.is_set() || !self.preview.is_current(generation) {
                    return PreviewOutcome::Empty204;
                }
                if let Some(out) =
                    Self::restore_remote_output_for_draft(out, &placeholders, &draft_required)
                {
                    if !out.is_empty() {
                        return PreviewOutcome::Json(json!({
                            "translation": out,
                            "backend": "opencode",
                        }));
                    }
                }
            }
            if !self.local_model_loaded()
                && config.lazy_local_model()
                && !config.live_preview_allow_cold_load()
            {
                return PreviewOutcome::Empty204;
            }
            let permit = match self.try_acquire_model_permit() {
                Some(permit) => permit,
                None => return PreviewOutcome::Busy409,
            };
            if token.is_set() || !self.preview.is_current(generation) {
                drop(permit);
                return PreviewOutcome::Empty204;
            }
            if !self.local_model_loaded()
                && config.lazy_local_model()
                && !config.live_preview_allow_cold_load()
            {
                drop(permit);
                return PreviewOutcome::Empty204;
            }
            let out = self
                .local_backend
                .translate_preview(&text, context_opt, Some(token.clone()))
                .await;
            drop(permit);
            if token.is_set() || !self.preview.is_current(generation) || out.is_empty() {
                PreviewOutcome::Empty204
            } else {
                PreviewOutcome::Json(json!({
                    "translation": out,
                    "backend": "mlx",
                }))
            }
        }
        .await;
        self.preview.finish_live_preview(generation);
        outcome
    }

    pub fn cancel_preroute(&self) {
        let (_generation, previous) = self.preroute.cancel();
        self.preroute_timer.fetch_add(1, Ordering::SeqCst);
        if let Some((digest, event)) = previous {
            if let Some(digest) = digest {
                self.handoff.finish_preroute(&digest, event.as_ref(), None);
            } else if let Some(event) = event {
                event.set(None);
            }
        }
    }

    pub fn schedule_preroute(self: &Arc<Self>, reg: Option<Registration>, delay: Duration) {
        self.cancel_preroute();
        let Some(reg) = reg else {
            return;
        };
        let begin = self.preroute.begin(&reg.digest, reg.event.clone());
        let generation = begin.generation;
        let token = begin.token;
        let quick = route::quick_detailed(&reg.text, &reg.original);
        if let Some(quick) = quick {
            let started = Instant::now();
            self.stages
                .record(&reg.text, &[("routingMs", elapsed_ms(started))]);
            self.handoff
                .finish_preroute(&reg.digest, Some(&reg.event), Some(quick));
            if delay.is_zero() {
                self.schedule_bg_prompt(&reg.text, "clear");
            } else {
                let service = Arc::clone(self);
                let text = reg.text.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    if service.preroute.is_current(generation) && !token.is_set() {
                        service.schedule_bg_prompt(&text, "clear");
                    }
                });
            }
            return;
        }
        let service = Arc::clone(self);
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if token.is_set() || !service.preroute.is_current(generation) {
                service
                    .handoff
                    .finish_preroute(&reg.digest, Some(&reg.event), None);
                return;
            }
            let result = 'routing: {
                let started = Instant::now();
                let ([remote_text, remote_original], _) =
                    service.redact_remote_fields([&reg.text, &reg.original]);
                let remote = service
                    .backend
                    .classify_route(&remote_text, &remote_original, false, Some(token.clone()))
                    .await;
                let outcome = match remote {
                    Some(value) => value,
                    None => service
                        .local_backend
                        .classify_route(&reg.text, &reg.original, false, Some(token.clone()))
                        .await
                        .unwrap_or_else(RouteResult::none),
                };
                service
                    .stages
                    .record(&reg.text, &[("routingMs", elapsed_ms(started))]);
                break 'routing outcome;
            };
            if token.is_set() || !service.preroute.is_current(generation) {
                service
                    .handoff
                    .finish_preroute(&reg.digest, Some(&reg.event), None);
                return;
            }
            service
                .handoff
                .finish_preroute(&reg.digest, Some(&reg.event), Some(result));
            service.schedule_bg_prompt(&reg.text, "clear");
        });
    }

    pub fn cancel_bg_prompt(&self, except_key: Option<&(String, String)>) {
        if let Ok(mut bg) = self.bg.lock() {
            if except_key.is_none() || bg.key.as_ref() != except_key {
                if let Some(cancel) = bg.cancel.take() {
                    cancel.cancel();
                    bg.cancelled = true;
                }
            }
        }
    }

    pub fn schedule_bg_prompt(self: &Arc<Self>, text: &str, mode: &str) {
        if !self.config().bg_prompt_enabled() {
            return;
        }
        let text = text.trim().to_string();
        if text.is_empty()
            || text.chars().count() < 12
            || text.chars().count() > 1800
            || text.contains("<|")
            || text.starts_with(['/', '$', '@'])
        {
            return;
        }
        let key = (mode.to_string(), text.clone());
        if self.prompt_cache.get(mode, &text).is_some() {
            return;
        }
        {
            let Ok(mut bg) = self.bg.lock() else {
                return;
            };
            if bg.key.as_ref() == Some(&key)
                && !bg.cancelled
                && bg
                    .done
                    .as_ref()
                    .is_some_and(|done| !done.load(Ordering::SeqCst))
                && bg.cancel.as_ref().is_some_and(|cancel| !cancel.is_set())
            {
                return;
            }
            if let Some(cancel) = bg.cancel.take() {
                cancel.cancel();
            }
            let cancel = CancellationToken::new();
            let done = Arc::new(AtomicBool::new(false));
            bg.key = Some(key.clone());
            bg.cancel = Some(cancel.clone());
            bg.done = Some(done.clone());
            bg.cancelled = false;
            let service = Arc::clone(self);
            let text_worker = text.clone();
            let mode_worker = mode.to_string();
            tokio::spawn(async move {
                let mut res = String::new();
                if !cancel.is_set() {
                    if service.backend.is_enabled(&mode_worker) {
                        let (remote_text, placeholders) = service.redact_remote_input(&text_worker);
                        res = service
                            .backend
                            .rewrite(&remote_text, &mode_worker, Some(cancel.clone()))
                            .await
                            .ok()
                            .and_then(|out| Self::restore_remote_output(out, &placeholders))
                            .unwrap_or_default();
                    }
                    if res.is_empty() && !cancel.is_set() {
                        let _permit = service.acquire_model_permit().await;
                        if !cancel.is_set() {
                            res = service
                                .local_backend
                                .rewrite(&text_worker, &mode_worker, Some(cancel.clone()))
                                .await
                                .unwrap_or_default();
                        }
                    }
                }
                {
                    let bg = service
                        .bg
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    // Hold the background-state lock while checking the token
                    // and publishing the result so a concurrent cancellation
                    // cannot race a cancelled prompt into the cache.
                    if !res.is_empty() && !cancel.is_set() {
                        service.prompt_cache.put(&mode_worker, &text_worker, &res);
                    }
                    done.store(true, Ordering::SeqCst);
                    drop(bg);
                }
            });
        }
    }

    pub fn bg_prompt_state(&self, mode: &str, text: &str) -> (bool, Option<Arc<AtomicBool>>) {
        let key = (mode.to_string(), text.to_string());
        let bg = self
            .bg
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let waiting = bg.key.as_ref() == Some(&key)
            && !bg.cancelled
            && bg
                .done
                .as_ref()
                .is_some_and(|done| !done.load(Ordering::SeqCst))
            && bg.cancel.as_ref().is_some_and(|cancel| !cancel.is_set());
        (waiting, bg.done.clone())
    }

    pub async fn wait_bg_prompt(
        &self,
        mode: &str,
        text: &str,
        timeout: Duration,
    ) -> Option<String> {
        let (waiting, done) = self.bg_prompt_state(mode, text);
        if !waiting {
            return None;
        }
        let mut done = done?;
        let deadline = Instant::now() + timeout;
        loop {
            if done.load(Ordering::SeqCst) {
                return self.prompt_cache.get(mode, text);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            let (still_waiting, current) = self.bg_prompt_state(mode, text);
            if !still_waiting {
                if let Some(current) = current {
                    if current.load(Ordering::SeqCst) {
                        return self.prompt_cache.get(mode, text);
                    }
                }
                return None;
            }
            done = current?;
        }
    }

    pub async fn draft_prompt(
        &self,
        mode: &str,
        text: &str,
        cancel: CancellationToken,
    ) -> Result<String, PromptResponse> {
        self.preview.begin_final_work();
        self.cancel_bg_prompt(None);
        let mut amended = String::new();
        if self.backend.is_enabled(mode) {
            let (remote_text, placeholders) = if mode == "revise" {
                self.redact_revision_input(text)
            } else {
                self.redact_remote_input(text)
            };
            match self
                .backend
                .rewrite(&remote_text, mode, Some(cancel.clone()))
                .await
            {
                Ok(out) if !out.is_empty() => {
                    let restored = if mode == "revise" {
                        Self::restore_surviving_placeholders(out, &placeholders)
                    } else {
                        Self::restore_remote_output(out, &placeholders)
                    };
                    if let Some(restored) = restored {
                        amended = restored;
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    if cancel.is_set() {
                        return Err(PromptResponse::NotFound);
                    }
                }
            }
        }
        if amended.is_empty() {
            if cancel.is_set() {
                return Err(PromptResponse::NotFound);
            }
            let permit = self.acquire_model_permit().await;
            let result = self
                .local_backend
                .rewrite(text, mode, Some(cancel.clone()))
                .await;
            drop(permit);
            amended = result.map_err(|_| PromptResponse::NotFound)?;
        }
        if amended.is_empty()
            || amended.starts_with('/')
            || amended.starts_with('$')
            || amended.starts_with('@')
            || amended.starts_with("<|")
        {
            return Err(PromptResponse::NotFound);
        }
        if mode == "revise" {
            if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(amended.trim()) {
                if object.contains_key("draft") && object.contains_key("correction") {
                    return Err(PromptResponse::NotFound);
                }
            }
        }
        Ok(amended)
    }

    pub async fn prompt_stream(
        &self,
        mode: &str,
        text: &str,
        cancel: CancellationToken,
        on_delta: &mut (dyn FnMut(&str) -> bool + Send),
    ) -> opencode::StreamOutcome {
        self.preview.begin_final_work();
        self.cancel_preroute();
        self.cancel_bg_prompt(None);
        if self.backend.is_enabled(mode) {
            let (remote_text, placeholders) = self.redact_remote_input(text);
            if placeholders.is_empty() {
                let mut emitted = false;
                let outcome = {
                    let mut tracked = |delta: &str| {
                        if !delta.is_empty() {
                            emitted = true;
                        }
                        on_delta(delta)
                    };
                    self.backend
                        .rewrite_stream(&remote_text, mode, Some(cancel.clone()), &mut tracked)
                        .await
                };
                if outcome.completed || outcome.cancelled || emitted {
                    return outcome;
                }
            } else {
                let mut buffered = String::new();
                let outcome = {
                    let mut tracked = |delta: &str| {
                        if !delta.is_empty() {
                            buffered.push_str(delta);
                        }
                        true
                    };
                    self.backend
                        .rewrite_stream(&remote_text, mode, Some(cancel.clone()), &mut tracked)
                        .await
                };
                if outcome.cancelled {
                    return outcome;
                }
                if outcome.completed {
                    if let Some(restored) = Self::restore_remote_output(buffered, &placeholders) {
                        if !restored.is_empty() {
                            let _ = on_delta(&restored);
                        }
                        return outcome;
                    }
                }
            }
        }
        if cancel.is_set() {
            return opencode::StreamOutcome {
                completed: false,
                cancelled: true,
            };
        }
        if self.local_backend.is_enabled(mode) {
            let _permit = self.acquire_model_permit().await;
            return self
                .local_backend
                .rewrite_stream(text, mode, Some(cancel), on_delta)
                .await;
        }
        opencode::StreamOutcome::default()
    }

    pub async fn handle_chat_completion(
        self: &Arc<Self>,
        received: Instant,
        model: &str,
        content: &str,
    ) -> Result<Value, ()> {
        self.handle_chat_completion_with_mode(received, model, content, None)
            .await
    }

    /// Like [`Self::handle_chat_completion`], but optionally forces a specific
    /// post-process mode for this request without mutating shared runtime state.
    pub async fn handle_chat_completion_with_mode(
        self: &Arc<Self>,
        received: Instant,
        model: &str,
        content: &str,
        mode_override: Option<&str>,
    ) -> Result<Value, ()> {
        self.preview.begin_final_work();
        self.cancel_preroute();
        self.cancel_bg_prompt(None);
        let mut timings = HashMap::new();
        timings.insert("handoffMs".into(), elapsed_ms(received));
        let pp_mode = match mode_override {
            Some(mode) if prompts::is_prompt_mode(mode) && !prompts::is_draft_mode(mode) => {
                mode.to_string()
            }
            _ => self.resolve_post_process_mode(),
        };
        let (_ctx_unused, raw_for_route) = split_handy_context(content);
        let out = self.edit(content, &pp_mode, &mut timings).await;
        let started = Instant::now();
        let reg = if out.trim().is_empty() {
            None
        } else {
            self.handoff.register(&out, Some(&raw_for_route))
        };
        *timings.entry("handoffMs".into()).or_insert(0.0) += elapsed_ms(started);
        let pairs: Vec<(&str, f64)> = timings
            .iter()
            .map(|(key, value)| (key.as_str(), *value))
            .collect();
        self.stages.record(&out, &pairs);
        let response = json!({
            "id": "local",
            "object": "chat.completion",
            "created": unix_seconds(),
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": out},
                "finish_reason": "stop"
            }],
        });
        if self.config().post_process_backend() == "opencode" && !out.trim().is_empty() {
            self.prompt_cache.put(&pp_mode, out.trim(), out.trim());
        }
        if self.should_preroute() {
            self.schedule_preroute(reg, Duration::ZERO);
        }
        Ok(response)
    }

    pub async fn handle_voice_register(self: &Arc<Self>, raw_text: &str, received: Instant) {
        if raw_text.is_empty() {
            return;
        }
        let reg = self.handoff.register(raw_text, None);
        self.stages
            .record(raw_text, &[("handoffMs", elapsed_ms(received))]);
        if self.should_preroute() {
            self.schedule_preroute(reg, Duration::from_millis(150));
        }
    }

    pub(crate) async fn translate_stream_redacted(
        &self,
        text: &str,
        cancel: CancellationToken,
        on_delta: &mut (dyn FnMut(&str) -> bool + Send),
    ) -> opencode::TranslateOutcome {
        let (remote_text, placeholders) = self.redact_remote_input(text);
        if placeholders.is_empty() {
            return self
                .backend
                .translate_stream(&remote_text, Some(cancel), on_delta)
                .await;
        }
        let mut buffered = String::new();
        let outcome = {
            let mut tracked = |delta: &str| {
                if !delta.is_empty() {
                    buffered.push_str(delta);
                }
                true
            };
            self.backend
                .translate_stream(&remote_text, Some(cancel), &mut tracked)
                .await
        };
        if outcome.completed {
            if let Some(restored) = Self::restore_remote_output(buffered, &placeholders) {
                if !restored.is_empty() {
                    let _ = on_delta(&restored);
                }
            }
        }
        outcome
    }

    pub fn translate_cache_get(&self, text: &str) -> Option<String> {
        self.translate_cache.get(text)
    }

    pub fn translate_cache_put(&self, text: &str, value: &str) {
        self.translate_cache.put(text, value);
    }

    pub fn prompt_cache_get(&self, mode: &str, text: &str) -> Option<String> {
        self.prompt_cache.get(mode, text)
    }

    pub fn prompt_cache_put(&self, mode: &str, text: &str, value: &str) {
        self.prompt_cache.put(mode, text, value);
    }

    pub fn status(&self) -> Value {
        let config = self.config();
        json!({
            "active": self.active_model(),
            "prompt_backend": config.prompt_backend(),
            "post_process_backend": config.post_process_backend(),
            "opencode_model": config.opencode_model.clone().unwrap_or_else(|| opencode::DEFAULT_MODEL.to_string()),
            "mlx_bytes": 0,
            "cache_bytes": 0,
            "ticket_enabled": self.ticket_enabled(),
            "translation_disabled": self.translation_disabled(),
        })
    }

    pub fn models(&self) -> Vec<String> {
        let configured = self.config().model;
        let mut models = Vec::new();
        for model in [
            configured,
            "Qwen3-4B-Instruct-2507-4bit".to_string(),
            "Qwen2.5-1.5B-Instruct-4bit".to_string(),
        ] {
            if !model.is_empty() && !models.contains(&model) {
                models.push(model);
            }
        }
        models
    }

    pub fn backend_error_reason(&self) -> String {
        self.backend
            .last_http_error()
            .unwrap_or_else(|| "upstream_unavailable".to_string())
    }

    pub async fn warm_connection(&self) {
        if self.config().post_process_backend() == "opencode" {
            self.backend.warm_connection().await;
        }
    }
}

fn random_hex_32() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| format!("OS randomness unavailable: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

const MAX_WORKSPACE_TERMS: usize = 12;

fn transliterate_cyrillic(token: &str) -> String {
    let mut out = String::with_capacity(token.len() * 2);
    for ch in token.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        match lower {
            'а' => out.push('a'),
            'б' => out.push('b'),
            'в' => out.push('v'),
            'г' => out.push('g'),
            'д' => out.push('d'),
            'е' | 'ё' | 'э' => out.push('e'),
            'ж' => out.push_str("zh"),
            'з' => out.push('z'),
            'и' => out.push('i'),
            'й' => out.push('y'),
            'к' => out.push('k'),
            'л' => out.push('l'),
            'м' => out.push('m'),
            'н' => out.push('n'),
            'о' => out.push('o'),
            'п' => out.push('p'),
            'р' => out.push('r'),
            'с' => out.push('s'),
            'т' => out.push('t'),
            'у' => out.push('u'),
            'ф' => out.push('f'),
            'х' => out.push('h'),
            'ц' => out.push_str("ts"),
            'ч' => out.push_str("ch"),
            'ш' => out.push_str("sh"),
            'щ' => out.push_str("shch"),
            'ъ' | 'ь' => {}
            'ы' => out.push('y'),
            'ю' => out.push_str("yu"),
            'я' => out.push_str("ya"),
            other => out.push(other),
        }
    }
    out
}

fn contains_word_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack.match_indices(needle).any(|(start, _)| {
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .map(|ch| !ch.is_alphanumeric())
            .unwrap_or(true);
        let after_ok = haystack[start + needle.len()..]
            .chars()
            .next()
            .map(|ch| !ch.is_alphanumeric())
            .unwrap_or(true);
        before_ok && after_ok
    })
}

fn workspace_token_matches(term_token: &[char], draft_token: &[char]) -> bool {
    if term_token.len() < 4 {
        return term_token == draft_token;
    }
    if term_token == draft_token {
        return true;
    }
    let shares_prefix = draft_token.len() >= 4 && term_token[..4] == draft_token[..4];
    if shares_prefix {
        return true;
    }
    let max_dist = if term_token.len() <= 6 { 1 } else { 2 };
    prompts::bounded_levenshtein(term_token, draft_token, max_dist)
}

fn window_title_from_context(ctx: &str) -> String {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(ctx) {
        let mut parts: Vec<&str> = Vec::new();
        for key in ["window", "window_title", "app"] {
            if let Some(value) = map.get(key).and_then(Value::as_str) {
                let trimmed = value.trim();
                if !trimmed.is_empty() && !parts.contains(&trimmed) {
                    parts.push(trimmed);
                }
            }
        }
        return parts.join(" ");
    }
    ctx.to_string()
}

fn is_file_extension_segment(token: &str) -> bool {
    matches!(
        token,
        "ts" | "tsx"
            | "js"
            | "jsx"
            | "rs"
            | "py"
            | "go"
            | "md"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "swift"
            | "css"
            | "html"
            | "sql"
            | "sh"
            | "c"
            | "h"
            | "m"
            | "mm"
            | "rb"
            | "java"
            | "kt"
            | "cs"
            | "php"
            | "txt"
            | "xml"
            | "vue"
            | "svelte"
            | "lock"
    )
}

fn filter_workspace_terms(terms: &[String], text: &str, ctx: Option<&str>) -> Vec<String> {
    if terms.is_empty() {
        return Vec::new();
    }
    let mut haystack = prompts::strip_context_headers(text).to_lowercase();
    if let Some(ctx) = ctx {
        let title = window_title_from_context(ctx);
        if !title.trim().is_empty() {
            haystack.push('\n');
            haystack.push_str(&title.to_lowercase());
        }
    }
    if haystack.trim().is_empty() {
        return Vec::new();
    }
    let draft_tokens = prompts::tokenize_words(&haystack);
    let draft_chars: Vec<Vec<char>> = draft_tokens
        .iter()
        .map(|token| token.chars().collect())
        .collect();
    let draft_translit: Vec<String> = draft_tokens
        .iter()
        .map(|token| transliterate_cyrillic(token))
        .collect();
    let translit_variants: Vec<Vec<Vec<char>>> = draft_tokens
        .iter()
        .map(|token| {
            let translit = transliterate_cyrillic(token);
            let mut variants = Vec::new();
            if translit != *token {
                if token.ends_with('и') && translit.ends_with('i') {
                    let stem = &translit[..translit.len() - 1];
                    variants.push(format!("{stem}y").chars().collect());
                }
                variants.push(translit.chars().collect());
            }
            variants
        })
        .collect();
    let mut pair_chars: Vec<Vec<char>> = Vec::new();
    for index in 0..draft_chars.len().saturating_sub(1) {
        let raw = format!("{}{}", draft_tokens[index], draft_tokens[index + 1]);
        pair_chars.push(raw.chars().collect());
        let translit = format!("{}{}", draft_translit[index], draft_translit[index + 1]);
        if translit != raw {
            pair_chars.push(translit.chars().collect());
        }
    }
    let mut exact = Vec::new();
    let mut fuzzy = Vec::new();
    for term in terms {
        let trimmed = term.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        let term_tokens = prompts::tokenize_words(&lower);
        let skip_trailing_extension = term_tokens.len() >= 2
            && term_tokens
                .last()
                .map(|token| is_file_extension_segment(token))
                .unwrap_or(false);
        let match_tokens = if skip_trailing_extension {
            &term_tokens[..term_tokens.len() - 1]
        } else {
            &term_tokens[..]
        };
        let mut is_exact = contains_word_phrase(&haystack, &lower);
        let mut is_fuzzy = false;
        if !is_exact {
            'terms: for term_token in match_tokens {
                let term_chars: Vec<char> = term_token.chars().collect();
                for (index, draft_token_chars) in draft_chars.iter().enumerate() {
                    if draft_tokens[index] == *term_token
                        || translit_variants[index]
                            .iter()
                            .any(|translit| translit == &term_chars)
                    {
                        is_exact = true;
                        break 'terms;
                    }
                    if workspace_token_matches(&term_chars, draft_token_chars)
                        || translit_variants[index]
                            .iter()
                            .any(|translit| workspace_token_matches(&term_chars, translit))
                    {
                        is_fuzzy = true;
                    }
                }
                if term_tokens.len() == 1 {
                    for pair in &pair_chars {
                        if pair == &term_chars {
                            is_exact = true;
                            break 'terms;
                        }
                        if workspace_token_matches(&term_chars, pair) {
                            is_fuzzy = true;
                        }
                    }
                }
            }
        }
        if is_exact {
            exact.push(trimmed.to_string());
        } else if is_fuzzy {
            fuzzy.push(trimmed.to_string());
        }
    }
    exact
        .into_iter()
        .chain(fuzzy)
        .take(MAX_WORKSPACE_TERMS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn english_prompt_uses_only_caller_supplied_history() {
        let dir = tempfile::tempdir().unwrap();
        let service = EditorService::new(
            EditorConfig::default(),
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );
        let previous = "Проверь логи сервера";
        service
            .edit_cache
            .put("en_prompt", previous, "Check the server logs");
        assert_eq!(
            service
                .edit(previous, "en_prompt", &mut HashMap::new())
                .await,
            "Check the server logs"
        );

        let draft = "Открой настройки проекта в Хэнди";
        service.workspace.set(&["Handy".into()]);
        let window = r#"{"window_title":"Editor"}"#;
        let (prompt, _, _) = service.build_en_prompt_input_with_secrets(draft, Some(window));
        assert_eq!(
            prompt,
            format!("[Window context: {window}]\n[Workspace terms: Handy]\n{draft}")
        );

        let history = r#"{"window_title":"Editor","recent_transcripts":["Проверь логи сервера"]}"#;
        let (prompt, _, _) = service.build_en_prompt_input_with_secrets(draft, Some(history));
        assert_eq!(
            prompt,
            format!("[Window context: {history}]\n[Workspace terms: Handy]\n{draft}")
        );
    }

    #[test]
    fn workspace_terms_rank_exact_matches_and_ignore_standalone_extensions() {
        let mut terms = vec!["api.ts".to_string()];
        terms.extend((0..15).map(|index| format!("file{index}.ts")));
        let selected = filter_workspace_terms(&terms, "Проверь api.ts", None);
        assert_eq!(selected, vec!["api.ts".to_string()]);
    }

    #[test]
    fn workspace_terms_use_only_window_fields_from_json_context() {
        let ctx = serde_json::json!({
            "window": "T3 Code",
            "clipboard": "SecretWorkspaceTerm",
            "visible_text": "SecretWorkspaceTerm"
        })
        .to_string();
        let terms = vec![
            "Handy".to_string(),
            "SecretWorkspaceTerm".to_string(),
            "T3 Code".to_string(),
        ];
        let selected = filter_workspace_terms(&terms, "Открой Handy", Some(&ctx));
        assert!(selected.contains(&"Handy".to_string()));
        assert!(selected.contains(&"T3 Code".to_string()));
        assert!(!selected.contains(&"SecretWorkspaceTerm".to_string()));
    }

    #[test]
    fn workspace_terms_match_adjacent_transliterated_token_pairs() {
        let selected = filter_workspace_terms(&["GitHub".to_string()], "Гит Хаб", None);
        assert_eq!(selected, vec!["GitHub".to_string()]);
    }

    #[tokio::test]
    async fn english_prompt_filters_workspace_terms_by_relevance() {
        let dir = tempfile::tempdir().unwrap();
        let service = EditorService::new(
            EditorConfig::default(),
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );
        service
            .workspace
            .set(&["Handy".into(), "Swift".into(), "Rust".into()]);

        let draft = "Проверь свифт и раст в хэнди";
        let (prompt, _, _) = service.build_en_prompt_input_with_secrets(draft, None);
        assert!(
            prompt.contains("[Workspace terms: Handy, Swift, Rust]"),
            "expected transliterated workspace terms in {prompt}"
        );

        let conversational = "Привет, как дела сегодня?";
        let (prompt, _, _) = service.build_en_prompt_input_with_secrets(conversational, None);
        assert!(
            !prompt.contains("[Workspace terms:"),
            "irrelevant conversational draft must omit workspace terms: {prompt}"
        );
    }

    #[tokio::test]
    async fn english_edit_cache_skips_legacy_entries_and_contextual_requests() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let draft = "Открой настройки проекта.";
        fs::write(
            paths.base_dir.join("edit_cache.json"),
            json!({(format!("en_prompt\0{}", draft.to_lowercase())): "Stale translation"})
                .to_string(),
        )
        .unwrap();
        let mut service = EditorService::new(
            EditorConfig {
                persist_cache: Some(true),
                post_process_backend: Some("opencode".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = Arc::new(DegradedFallbackBackend::new());
        service.edit_cache.set_persist(false);
        service.originals.set_persist(false);

        assert_eq!(
            service.edit(draft, "en_prompt", &mut HashMap::new()).await,
            draft
        );
        service
            .edit_cache
            .put("en_prompt", draft, "Open the project settings.");
        let context = r#"{"recent_transcripts":["Проверь логи"]}"#;
        let contextual = format!(
            "<context>\n{context}\n</context>\n\n<transcription>\n{draft}\n</transcription>"
        );
        assert_eq!(
            service
                .edit(&contextual, "en_prompt", &mut HashMap::new())
                .await,
            format!("[Window context: {context}]\n{draft}")
        );
        assert_eq!(
            service.edit(draft, "en_prompt", &mut HashMap::new()).await,
            "Open the project settings."
        );
    }

    #[tokio::test]
    async fn translation_toggle_switches_en_prompt_to_non_translating_mode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let service = EditorService::new(
            EditorConfig {
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        assert!(!service.translation_disabled());
        assert_eq!(service.resolve_post_process_mode(), "en_prompt");

        service.set_translation_disabled(true);
        assert!(service.translation_disabled());
        assert_eq!(service.resolve_post_process_mode(), "clear");
        assert!(matches!(
            service.handle_live_preview("Привет", None).await,
            PreviewOutcome::Empty204
        ));

        service.set_translation_disabled(false);
        assert_eq!(service.resolve_post_process_mode(), "en_prompt");

        service.set_translation_disabled(true);
        assert_eq!(
            service.apply_translation_toggle("en_prompt".into(), "expert"),
            "expert"
        );
    }

    struct CountingBackend {
        calls: std::sync::atomic::AtomicUsize,
        reply: String,
        fail: bool,
    }

    impl CountingBackend {
        fn new(reply: &str) -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                reply: reply.to_string(),
                fail: false,
            }
        }

        fn failing() -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                reply: String::new(),
                fail: true,
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl LlmBackend for CountingBackend {
        fn is_enabled(&self, _mode: &str) -> bool {
            true
        }

        fn is_translate_enabled(&self) -> bool {
            true
        }

        fn last_http_error(&self) -> Option<String> {
            None
        }

        fn last_finish_reason(&self) -> Option<String> {
            Some("stop".into())
        }

        fn rewrite<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Result<String, opencode::BackendError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.fail {
                    return Err(opencode::BackendError::Http("upstream failed".into()));
                }
                Ok(self.reply.clone())
            })
        }

        fn rewrite_stream<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::StreamOutcome> {
            Box::pin(async { opencode::StreamOutcome::default() })
        }

        fn translate_stream<'a>(
            &'a self,
            _text: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::TranslateOutcome> {
            Box::pin(async { opencode::TranslateOutcome::default() })
        }

        fn translate_preview<'a>(
            &'a self,
            _text: &'a str,
            _context_en: Option<&'a str>,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, String> {
            Box::pin(async { String::new() })
        }

        fn classify_route<'a>(
            &'a self,
            _text: &'a str,
            _original: &'a str,
            _is_follow_up: bool,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Option<RouteResult>> {
            Box::pin(async { None })
        }
    }

    #[tokio::test]
    async fn already_clean_skips_cloud_in_cleanup_mode_but_not_translation() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(CountingBackend::new("Rewritten."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        // Short clean phrase in cleanup mode skips the cloud backend.
        let out = service.edit("Привет.", "clear", &mut HashMap::new()).await;
        assert_eq!(out, "Привет.");
        assert_eq!(backend.calls(), 0);

        // Filler in cleanup mode still calls the cloud backend.
        let out = service
            .edit("Ну привет.", "clear", &mut HashMap::new())
            .await;
        assert_eq!(out, "Rewritten.");
        assert_eq!(backend.calls(), 1);

        // Translation mode (en_prompt) never skips Russian text via already_clean.
        let out = service
            .edit("Привет.", "en_prompt", &mut HashMap::new())
            .await;
        assert_eq!(out, "Rewritten.");
        assert_eq!(backend.calls(), 2);
    }

    struct ScriptedBackend {
        inputs: Mutex<Vec<String>>,
        replies: Mutex<std::collections::VecDeque<String>>,
        calls: std::sync::atomic::AtomicUsize,
        fail_at: Option<usize>,
        finish_reason: Option<String>,
    }

    impl ScriptedBackend {
        fn new(replies: &[&str]) -> Self {
            Self {
                inputs: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.iter().map(|reply| reply.to_string()).collect()),
                calls: std::sync::atomic::AtomicUsize::new(0),
                fail_at: None,
                finish_reason: None,
            }
        }

        fn failing_at(replies: &[&str], fail_at: usize) -> Self {
            Self {
                fail_at: Some(fail_at),
                ..Self::new(replies)
            }
        }

        fn truncated(replies: &[&str]) -> Self {
            Self {
                finish_reason: Some("length".into()),
                ..Self::new(replies)
            }
        }

        fn inputs(&self) -> Vec<String> {
            self.inputs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl LlmBackend for ScriptedBackend {
        fn is_enabled(&self, _mode: &str) -> bool {
            true
        }

        fn is_translate_enabled(&self) -> bool {
            true
        }

        fn last_http_error(&self) -> Option<String> {
            None
        }

        fn last_finish_reason(&self) -> Option<String> {
            Some("stop".into())
        }

        fn rewrite<'a>(
            &'a self,
            text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Result<String, opencode::BackendError>> {
            Box::pin(async move {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                self.inputs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(text.to_string());
                if self.fail_at == Some(call) {
                    return Err(opencode::BackendError::Http("scripted failure".into()));
                }
                Ok(self
                    .replies
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .pop_front()
                    .unwrap_or_else(|| text.to_string()))
            })
        }

        fn rewrite_with_meta<'a>(
            &'a self,
            text: &'a str,
            mode: &'a str,
            cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Result<opencode::RewriteOutput, opencode::BackendError>>
        {
            Box::pin(async move {
                let text = self.rewrite(text, mode, cancel).await?;
                Ok(opencode::RewriteOutput {
                    text,
                    finish_reason: self.finish_reason.clone(),
                })
            })
        }

        fn rewrite_stream<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::StreamOutcome> {
            Box::pin(async { opencode::StreamOutcome::default() })
        }

        fn translate_stream<'a>(
            &'a self,
            _text: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::TranslateOutcome> {
            Box::pin(async { opencode::TranslateOutcome::default() })
        }

        fn translate_preview<'a>(
            &'a self,
            _text: &'a str,
            _context_en: Option<&'a str>,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, String> {
            Box::pin(async { String::new() })
        }

        fn classify_route<'a>(
            &'a self,
            _text: &'a str,
            _original: &'a str,
            _is_follow_up: bool,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Option<RouteResult>> {
            Box::pin(async { None })
        }
    }

    struct DelayedBackend {
        calls: std::sync::atomic::AtomicUsize,
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
        reply: String,
    }

    impl DelayedBackend {
        fn new(reply: &str) -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                started: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                reply: reply.to_string(),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl LlmBackend for DelayedBackend {
        fn is_enabled(&self, _mode: &str) -> bool {
            true
        }

        fn is_translate_enabled(&self) -> bool {
            true
        }

        fn last_http_error(&self) -> Option<String> {
            None
        }

        fn last_finish_reason(&self) -> Option<String> {
            Some("stop".into())
        }

        fn rewrite<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Result<String, opencode::BackendError>> {
            Box::pin(async move {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    self.started.notify_one();
                    self.release.notified().await;
                }
                if cancel.as_ref().is_some_and(CancellationToken::is_set) {
                    return Err(opencode::BackendError::Cancelled);
                }
                Ok(self.reply.clone())
            })
        }

        fn rewrite_stream<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::StreamOutcome> {
            Box::pin(async { opencode::StreamOutcome::default() })
        }

        fn translate_stream<'a>(
            &'a self,
            _text: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::TranslateOutcome> {
            Box::pin(async { opencode::TranslateOutcome::default() })
        }

        fn translate_preview<'a>(
            &'a self,
            _text: &'a str,
            _context_en: Option<&'a str>,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, String> {
            Box::pin(async { String::new() })
        }

        fn classify_route<'a>(
            &'a self,
            _text: &'a str,
            _original: &'a str,
            _is_follow_up: bool,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Option<RouteResult>> {
            Box::pin(async { None })
        }
    }

    #[test]
    fn extracts_longest_completed_sentence_prefix() {
        assert_eq!(
            extract_completed_sentence_prefix(
                "О, давай попробуем кстати. Диктовка работает довольно хорошо."
            ),
            Some("О, давай попробуем кстати.")
        );
        assert_eq!(
            extract_completed_sentence_prefix(
                "О, давай попробуем кстати. Диктовка работает. Продолжай делать это."
            ),
            Some("О, давай попробуем кстати. Диктовка работает.")
        );
        assert_eq!(
            extract_completed_sentence_prefix("О, давай попробуем кстати."),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("О, давай попробуем кстати. Диктовка"),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Подожди... давай посмотрим ещё"),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Открой файл main.rs и проверь код"),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Да. Продолжай делать это."),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Открой https://example.com/a.b и проверь код"),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Свяжитесь с проф. Ивановым завтра"),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Please ask Dr. Smith tomorrow"),
            None
        );
        assert_eq!(
            extract_completed_sentence_prefix("Подожди… давай посмотрим ещё"),
            None
        );
    }

    #[test]
    fn combine_translations_strips_echoed_clipped_previous_english() {
        let prefix = (1..=30)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let clipped = (6..=30)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let tail = format!("{clipped} continues here");
        assert_eq!(
            combine_translations(&prefix, &tail, ""),
            format!("{prefix} continues here")
        );
    }

    #[test]
    fn combine_translations_strips_echoed_slash_command() {
        assert_eq!(
            combine_translations("Open the file.", "/review Next step.", "/review"),
            "Open the file. Next step."
        );
        assert_eq!(
            combine_translations("Open the file.", "/review", "/review"),
            "Open the file."
        );
    }

    #[test]
    fn en_prompt_input_keeps_only_last_25_words_of_previous_english() {
        let dir = tempfile::tempdir().unwrap();
        let service = EditorService::new(
            EditorConfig::default(),
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );
        let previous = (1..=30)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let (prompt, _, _) =
            service.build_en_prompt_input_with_prev("Черновик", None, Some(&previous));
        assert!(prompt.contains("[Previous English: w6 w7"));
        assert!(!prompt.contains(" w5 "));
        assert!(prompt.ends_with("\nЧерновик"));
    }

    #[test]
    fn en_prompt_input_redacts_previous_english_before_clipping() {
        let dir = tempfile::tempdir().unwrap();
        let service = EditorService::new(
            EditorConfig::default(),
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );
        service.redact_secrets.store(true, Ordering::SeqCst);
        let token = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut words = vec!["Bearer".to_string(), token.to_string()];
        words.extend((1..=24).map(|i| format!("w{i}")));
        let previous = words.join(" ");
        let (prompt, _, _) =
            service.build_en_prompt_input_with_prev("Черновик", None, Some(&previous));
        assert!(
            !prompt.contains(token),
            "secret token leaked into prompt: {prompt}"
        );
        assert!(prompt.contains("[Previous English: __SECRET_0__ w1"));
    }

    #[test]
    fn speculative_key_trims_horizontal_space_and_one_trailing_punctuation() {
        assert_eq!(
            normalize_speculative_text("  \tХочу ускорить. \t"),
            "Хочу ускорить"
        );
        assert_eq!(
            normalize_speculative_text("Хочу ускорить,"),
            "Хочу ускорить"
        );
        assert_eq!(
            normalize_speculative_text("Хочу   ускорить"),
            "Хочу   ускорить",
            "internal whitespace stays verbatim"
        );
        assert_eq!(
            normalize_speculative_text("строка1\nстрока2."),
            "строка1\nстрока2",
            "newlines stay verbatim"
        );
        assert_ne!(
            normalize_speculative_text("open /tmp/Build"),
            normalize_speculative_text("open /tmp/build"),
            "case is significant"
        );
        assert_eq!(normalize_speculative_text("Wait..."), "Wait...");
        assert_ne!(
            normalize_speculative_text("Wait..."),
            normalize_speculative_text("Wait"),
            "ellipsis must not collapse to the bare word"
        );
        assert_ne!(
            normalize_speculative_text("Хочу ускорить?"),
            "Хочу ускорить"
        );
        assert_ne!(
            normalize_speculative_text("Хочу ускорить!"),
            "Хочу ускорить"
        );
    }

    #[tokio::test]
    async fn speculative_result_only_populates_edit_cache_for_exact_source() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(CountingBackend::new("Cleaned logs."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("clear".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        service.speculative_rewrite("Ну проверь логи").await;
        assert_eq!(backend.calls(), 1);

        let out = service
            .edit("Ну проверь логи.", "clear", &mut HashMap::new())
            .await;
        assert_eq!(out, "Cleaned logs.");
        assert_eq!(backend.calls(), 1, "normalized key still hits speculative");
        assert!(
            service
                .edit_cache
                .get("clear", "Ну проверь логи.")
                .is_none(),
            "result produced for a different source text must not enter edit_cache"
        );

        let out = service
            .edit("Ну проверь логи.", "clear", &mut HashMap::new())
            .await;
        assert_eq!(out, "Cleaned logs.");
        assert_eq!(
            backend.calls(),
            2,
            "draft with different source text was not cached"
        );
    }

    #[tokio::test]
    async fn speculative_rewrite_matches_trailing_period_but_not_question() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(CountingBackend::new("I want to speed things up."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        service.speculative_rewrite("Хочу ускорить").await;
        assert_eq!(backend.calls(), 1);

        let out = service
            .edit("Хочу ускорить.", "en_prompt", &mut HashMap::new())
            .await;
        assert_eq!(out, "I want to speed things up.");
        assert_eq!(backend.calls(), 1);

        let out = service
            .edit("Хочу ускорить?", "en_prompt", &mut HashMap::new())
            .await;
        assert_eq!(out, "I want to speed things up.");
        assert_eq!(
            backend.calls(),
            2,
            "a question mark changes the sentence type and must miss the speculative cache"
        );
    }

    #[tokio::test]
    async fn speculative_rewrite_ready_hit_serves_contextual_edit_without_second_call() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(CountingBackend::new("Open the project settings."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        let contextual = "<context>\n{\"app_name\":\"T3 Code\"}\n</context>\n\n<transcription>\nОткрой настройки проекта\n</transcription>";
        service.speculative_rewrite(contextual).await;
        assert_eq!(backend.calls(), 1);

        // Final edit with identical contextual input hits the speculative cache directly.
        let out = service
            .edit(contextual, "en_prompt", &mut HashMap::new())
            .await;
        assert_eq!(out, "Open the project settings.");
        assert_eq!(backend.calls(), 1);
    }

    #[tokio::test]
    async fn speculative_rewrite_coalesces_matching_inflight_and_cancels_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(DelayedBackend::new("Cleaned draft."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("clear".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();
        let service = Arc::new(service);

        let draft = "ну проверь пожалуйста логи сервера";
        let svc_bg = Arc::clone(&service);
        let spec_task = tokio::spawn(async move {
            svc_bg.speculative_rewrite(draft).await;
        });
        backend.started.notified().await;

        let svc_edit = Arc::clone(&service);
        let edit_task =
            tokio::spawn(async move { svc_edit.edit(draft, "clear", &mut HashMap::new()).await });
        tokio::task::yield_now().await;
        backend.release.notify_one();

        let out = edit_task.await.unwrap();
        spec_task.await.unwrap();
        assert_eq!(out, "Cleaned draft.");
        assert_eq!(
            backend.calls(),
            1,
            "final edit should coalesce with the in-flight speculative request"
        );

        // Now verify mismatch cancels the old speculative request and issues a fresh one.
        let out2 = service
            .edit("ну проверь ещё и базу данных", "clear", &mut HashMap::new())
            .await;
        assert_eq!(out2, "Cleaned draft.");
        assert_eq!(backend.calls(), 2);
    }

    #[tokio::test]
    async fn speculative_rewrite_does_not_pollute_edit_cache_and_keys_on_cmd_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(CountingBackend::new("Check the server logs."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                direct_slash_commands: Some(true),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        // Speculative rewrite for a slash-prefixed draft must not populate edit_cache before release.
        service
            .speculative_rewrite("слеш ревью проверь логи сервера")
            .await;
        assert_eq!(backend.calls(), 1);
        assert!(
            service
                .edit_cache
                .get("en_prompt", "проверь логи сервера")
                .is_none(),
            "unreleased speculative draft must not enter edit_cache"
        );

        // Final edit without the slash prefix must NOT reuse the slash-prefixed speculative output.
        let out = service
            .edit("проверь логи сервера", "en_prompt", &mut HashMap::new())
            .await;
        assert_eq!(out, "Check the server logs.");
        assert_eq!(backend.calls(), 2);
    }

    struct FailOnceBackend {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl LlmBackend for FailOnceBackend {
        fn is_enabled(&self, _mode: &str) -> bool {
            true
        }
        fn is_translate_enabled(&self) -> bool {
            true
        }
        fn last_http_error(&self) -> Option<String> {
            None
        }
        fn last_finish_reason(&self) -> Option<String> {
            Some("stop".into())
        }
        fn rewrite<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Result<String, opencode::BackendError>> {
            Box::pin(async move {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Err(opencode::BackendError::Http("transient_503".into()))
                } else {
                    Ok("Translated after recovery.".into())
                }
            })
        }
        fn rewrite_stream<'a>(
            &'a self,
            _text: &'a str,
            _mode: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::StreamOutcome> {
            Box::pin(async { opencode::StreamOutcome::default() })
        }
        fn translate_stream<'a>(
            &'a self,
            _text: &'a str,
            _cancel: Option<CancellationToken>,
            _on_delta: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> opencode::BoxFuture<'a, opencode::TranslateOutcome> {
            Box::pin(async { opencode::TranslateOutcome::default() })
        }
        fn translate_preview<'a>(
            &'a self,
            _text: &'a str,
            _context_en: Option<&'a str>,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, String> {
            Box::pin(async { String::new() })
        }
        fn classify_route<'a>(
            &'a self,
            _text: &'a str,
            _original: &'a str,
            _is_follow_up: bool,
            _cancel: Option<CancellationToken>,
        ) -> opencode::BoxFuture<'a, Option<RouteResult>> {
            Box::pin(async { None })
        }
    }

    #[tokio::test]
    async fn speculative_transient_opencode_failure_is_not_cached_as_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(FailOnceBackend {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        service.speculative_rewrite("Проверь логи сервера").await;
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);

        let out = service
            .edit("Проверь логи сервера", "en_prompt", &mut HashMap::new())
            .await;
        assert_eq!(out, "Translated after recovery.");
        assert_eq!(backend.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn process_service_text_sends_short_non_cyrillic_text_in_translation_mode() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(CountingBackend::new("Hello world"));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                ..EditorConfig::default()
            },
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        let out = service
            .process_service_text("Hola mundo", "en_prompt")
            .await
            .expect("translation must call the backend");
        assert_eq!(out, "Hello world");
        assert_eq!(backend.calls(), 1);
    }

    #[tokio::test]
    async fn process_service_text_fails_closed_when_backend_fails() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(CountingBackend::failing());
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                ..EditorConfig::default()
            },
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        let err = service
            .process_service_text("Hola mundo", "en_prompt")
            .await
            .expect_err("backend failure must not fall back to the original text");
        assert!(err.contains("backend failed"), "unexpected error: {err}");
        assert_eq!(backend.calls(), 1);
    }

    #[tokio::test]
    async fn process_service_text_fails_when_backend_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                ..EditorConfig::default()
            },
            EditorPaths::from_app_data(dir.path()),
            SecretStore::memory(),
        );

        let err = service
            .process_service_text("Hola mundo", "en_prompt")
            .await
            .expect_err("unavailable backend must fail closed");
        assert!(err.contains("not enabled"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn incremental_sentence_prefix_stitches_only_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(ScriptedBackend::new(&[
            "Okay, let's try it, by the way.",
            "Dictation works fast.",
        ]));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        service
            .speculative_sentence_prefix("О, давай попробуем кстати.")
            .await;
        let out = service
            .edit(
                "О, давай попробуем кстати. Диктовка работает быстро.",
                "en_prompt",
                &mut HashMap::new(),
            )
            .await;
        assert_eq!(out, "Okay, let's try it, by the way. Dictation works fast.");
        let inputs = backend.inputs();
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0], "О, давай попробуем кстати.");
        assert!(inputs[1].contains("[Previous English: Okay, let's try it, by the way.]"));
        assert!(inputs[1].contains("Диктовка работает быстро."));
        assert!(!inputs[1].contains("попробуем"));
        assert!(service
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none());
    }

    #[tokio::test]
    async fn incremental_sentence_prefix_misses_when_earlier_words_change() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(ScriptedBackend::new(&[
            "Okay, let's try it, by the way.",
            "Okay, let's try something else. Dictation works fast.",
        ]));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();

        service
            .speculative_sentence_prefix("О, давай попробуем кстати.")
            .await;
        let out = service
            .edit(
                "О, давай попробуем другое. Диктовка работает быстро.",
                "en_prompt",
                &mut HashMap::new(),
            )
            .await;
        assert_eq!(out, "Okay, let's try something else. Dictation works fast.");
        let inputs = backend.inputs();
        assert_eq!(inputs.len(), 2);
        assert!(inputs[1].contains("О, давай попробуем другое. Диктовка работает быстро."));
        assert!(!inputs[1].contains("[Previous English:"));
    }

    #[tokio::test]
    async fn incremental_sentence_prefix_does_not_evict_longer_ready_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(ScriptedBackend::new(&["Longer prefix translation."]));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();
        service
            .speculative_sentence_prefix("О, давай попробуем кстати.")
            .await;
        service.speculative_sentence_prefix("О, давай").await;
        assert_eq!(backend.inputs().len(), 1);
        let guard = service
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(IncrementalPrefixState::Ready { key, .. }) => {
                assert_eq!(key.prefix_text, "О, давай попробуем кстати.");
            }
            _ => panic!("expected ready incremental prefix"),
        }
    }

    #[tokio::test]
    async fn truncated_incremental_prefix_is_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(ScriptedBackend::truncated(&[
            "Okay, let's try it, by the way.",
            "Full draft translation.",
        ]));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();
        service
            .speculative_sentence_prefix("О, давай попробуем кстати.")
            .await;
        assert!(service
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none());
        let out = service
            .edit(
                "О, давай попробуем кстати. Диктовка работает быстро.",
                "en_prompt",
                &mut HashMap::new(),
            )
            .await;
        assert_eq!(out, "Full draft translation.");
        let inputs = backend.inputs();
        assert_eq!(inputs.len(), 2);
        assert!(inputs[1].contains("О, давай попробуем кстати. Диктовка работает быстро."));
    }

    #[tokio::test]
    async fn incremental_tail_failure_falls_back_to_full_draft_translation() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(ScriptedBackend::failing_at(
            &["Okay, let's try it, by the way.", "Full draft translation."],
            1,
        ));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();
        service
            .speculative_sentence_prefix("О, давай попробуем кстати.")
            .await;
        let out = service
            .edit(
                "О, давай попробуем кстати. Диктовка работает быстро.",
                "en_prompt",
                &mut HashMap::new(),
            )
            .await;
        assert_eq!(out, "Full draft translation.");
        let inputs = backend.inputs();
        assert_eq!(inputs.len(), 3);
        assert!(inputs[2].contains("О, давай попробуем кстати. Диктовка работает быстро."));
    }

    #[tokio::test]
    async fn cancel_speculative_clears_incremental_prefix_state() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EditorPaths::from_app_data(dir.path());
        fs::create_dir_all(&paths.base_dir).unwrap();
        let backend = Arc::new(DelayedBackend::new("Okay, let's try it, by the way."));
        let mut service = EditorService::new(
            EditorConfig {
                post_process_backend: Some("opencode".into()),
                post_process_mode: Some("en_prompt".into()),
                ..EditorConfig::default()
            },
            paths,
            SecretStore::memory(),
        );
        service.backend = backend.clone();
        let service = Arc::new(service);

        let svc_bg = Arc::clone(&service);
        let task = tokio::spawn(async move {
            svc_bg
                .speculative_sentence_prefix("О, давай попробуем кстати.")
                .await;
        });
        backend.started.notified().await;
        assert!(service
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some());
        service.cancel_speculative();
        assert!(service
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none());
        backend.release.notify_one();
        task.await.unwrap();
        assert!(service
            .incremental_prefix
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none());
    }
}
