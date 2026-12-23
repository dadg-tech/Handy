//! Passive post-paste correction learning.
//!
//! After a dictation paste, briefly watches the pasted span in the focused
//! Accessibility text element. When the user edits a single misspelled proper
//! noun or jargon term, it publishes a [`CorrectionSuggestion`] for the HUD.

use crate::events::CorrectionSuggestion;
use crate::macos_ax::{FocusedElementHandle, PastedSpanHandle};
use crate::runtime::Backend;
use crate::settings::{get_settings, AppSettings};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SETTLE_DELAY: Duration = Duration::from_millis(150);
const CAPTURE_RETRY_WINDOW: Duration = Duration::from_millis(1500);
const POLL_INTERVAL: Duration = Duration::from_millis(400);
const STABLE_DURATION: Duration = Duration::from_millis(1200);
const WATCH_DURATION: Duration = Duration::from_secs(8);
const MAX_NORMALIZED_EDIT_DISTANCE: f32 = 0.6;
const MAX_CORRECTION_TOKENS: usize = 2;

/// Tracks one cancellable post-paste watch with a generation counter.
#[derive(Default)]
pub(crate) struct PostPasteWatcher {
    generation: AtomicU64,
}

impl PostPasteWatcher {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn begin(&self) -> u64 {
        self.generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }
}

pub(crate) fn cancel(app: &Backend) {
    if let Some(watcher) = app.try_state::<Arc<PostPasteWatcher>>() {
        watcher.cancel();
    }
}

/// Start watching `pasted_text` for a single localized user correction.
pub(crate) fn start(
    app: Backend,
    pasted_text: String,
    project: Option<String>,
    target: FocusedElementHandle,
) {
    if pasted_text.is_empty() {
        return;
    }
    let Some(watcher) = app.try_state::<Arc<PostPasteWatcher>>().cloned() else {
        return;
    };
    let generation = watcher.begin();
    crate::runtime::spawn(async move {
        run_watch(app, watcher, generation, pasted_text, project, target).await;
    });
}

pub(crate) fn project_root(document: &Path) -> Option<PathBuf> {
    document
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_path_buf)
}

fn watch_allowed(app: &Backend) -> bool {
    let settings = get_settings(app);
    settings.passive_correction_learning_enabled && !settings.privacy_mode_ram_only
}

async fn run_watch(
    app: Backend,
    watcher: Arc<PostPasteWatcher>,
    generation: u64,
    pasted_text: String,
    project: Option<String>,
    target: FocusedElementHandle,
) {
    if !watcher.is_current(generation) {
        return;
    }
    tokio::time::sleep(SETTLE_DELAY).await;
    let capture_deadline = Instant::now() + CAPTURE_RETRY_WINDOW;

    let handle = loop {
        if Instant::now() >= capture_deadline || !publish_allowed(&app, &watcher, generation) {
            return;
        }
        let text = pasted_text.clone();
        let expected = target.clone();
        match tokio::task::spawn_blocking(move || {
            PastedSpanHandle::capture_after_paste(&text, &expected)
        })
        .await
        {
            Ok(Some(handle)) => break Arc::new(handle),
            _ => {
                let now = Instant::now();
                if now >= capture_deadline {
                    return;
                }
                tokio::time::sleep(
                    POLL_INTERVAL.min(capture_deadline.saturating_duration_since(now)),
                )
                .await;
            }
        }
    };

    let baseline = handle.value().to_owned();
    let deadline = Instant::now() + WATCH_DURATION;
    let mut last_changed: Option<String> = None;
    let mut changed_at: Option<Instant> = None;
    let mut evaluated: Option<String> = None;

    loop {
        if !publish_allowed(&app, &watcher, generation) {
            return;
        }
        let reader = Arc::clone(&handle);
        let current = match tokio::task::spawn_blocking(move || reader.read_current_value()).await {
            Ok(Some(value)) => value,
            _ => return,
        };
        let now = Instant::now();
        if current == baseline {
            last_changed = None;
            changed_at = None;
        } else if last_changed.as_deref() != Some(current.as_str()) {
            last_changed = Some(current);
            changed_at = Some(now);
        }

        if is_stable_change(
            last_changed.as_deref(),
            changed_at,
            evaluated.as_deref(),
            now,
        ) {
            if let Some(value) = last_changed.clone() {
                evaluated = Some(value.clone());
                if evaluate_and_publish(
                    &app,
                    &watcher,
                    generation,
                    &handle,
                    &baseline,
                    &value,
                    project.as_deref(),
                ) {
                    return;
                }
            }
        }

        if now >= deadline {
            // An edit that never satisfied the stability window is not a
            // deliberate correction; never publish it at the deadline.
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(POLL_INTERVAL.min(remaining)).await;
    }
}

fn is_stable_change(
    last_changed: Option<&str>,
    changed_at: Option<Instant>,
    evaluated: Option<&str>,
    now: Instant,
) -> bool {
    last_changed.is_some_and(|value| {
        changed_at.is_some_and(|at| now.saturating_duration_since(at) >= STABLE_DURATION)
            && evaluated != Some(value)
    })
}

fn publish_allowed(app: &Backend, watcher: &PostPasteWatcher, generation: u64) -> bool {
    watcher.is_current(generation) && !crate::secure_input::is_enabled_now() && watch_allowed(app)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_and_publish(
    app: &Backend,
    watcher: &PostPasteWatcher,
    generation: u64,
    handle: &PastedSpanHandle,
    baseline: &str,
    current: &str,
    project: Option<&str>,
) -> bool {
    if !publish_allowed(app, watcher, generation) {
        return false;
    }
    let Some((original_span, edited_span)) =
        edited_pasted_span(baseline, handle.start_utf16(), handle.end_utf16(), current)
    else {
        return false;
    };
    let Some(correction) = detect_correction(&original_span, &edited_span) else {
        return false;
    };
    let settings = get_settings(app);
    if is_already_known(&settings, &correction.mistaken, &correction.corrected) {
        return false;
    }
    if !publish_allowed(app, watcher, generation) {
        return false;
    }
    crate::events::publish_correction_suggestion(
        app,
        CorrectionSuggestion {
            id: new_suggestion_id(),
            mistaken: correction.mistaken,
            corrected: correction.corrected,
            history_id: None,
            project: project.map(str::to_owned),
        },
    );
    true
}

fn new_suggestion_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("suggestion_{nanos:x}_{counter:x}")
}

#[derive(Debug, PartialEq, Eq)]
struct DetectedCorrection {
    mistaken: String,
    corrected: String,
}

/// Extract the edited version of the pasted span by requiring the unchanged
/// surrounding prefix and suffix of the original full AX value.
fn edited_pasted_span(
    baseline: &str,
    start_utf16: usize,
    end_utf16: usize,
    current: &str,
) -> Option<(String, String)> {
    if baseline == current || start_utf16 > end_utf16 {
        return None;
    }
    let start = utf16_byte_offset(baseline, start_utf16)?;
    let end = utf16_byte_offset(baseline, end_utf16)?;
    if start > end {
        return None;
    }
    let prefix = &baseline[..start];
    let original_span = &baseline[start..end];
    let suffix = &baseline[end..];
    if !current.starts_with(prefix) || !current.ends_with(suffix) {
        return None;
    }
    if current.len() < prefix.len() + suffix.len() {
        return None;
    }
    let edited = &current[prefix.len()..current.len() - suffix.len()];
    Some((original_span.to_owned(), edited.to_owned()))
}

fn utf16_byte_offset(value: &str, offset: usize) -> Option<usize> {
    let mut units = 0;
    for (index, ch) in value.char_indices() {
        if units >= offset {
            return (units == offset).then_some(index);
        }
        units += ch.len_utf16();
    }
    (units == offset).then_some(value.len())
}

/// Conservatively accept only a localized 1–2 token → 1–2 token correction.
fn detect_correction(original_span: &str, edited_span: &str) -> Option<DetectedCorrection> {
    if original_span == edited_span {
        return None;
    }
    let original_tokens: Vec<&str> = original_span.split_whitespace().collect();
    let edited_tokens: Vec<&str> = edited_span.split_whitespace().collect();
    if original_tokens.is_empty() || edited_tokens.is_empty() {
        return None;
    }
    let prefix = original_tokens
        .iter()
        .zip(&edited_tokens)
        .take_while(|(left, right)| left == right)
        .count();
    let max_suffix = original_tokens
        .len()
        .min(edited_tokens.len())
        .saturating_sub(prefix);
    let suffix = original_tokens[original_tokens.len() - max_suffix..]
        .iter()
        .rev()
        .zip(
            edited_tokens[edited_tokens.len() - max_suffix..]
                .iter()
                .rev(),
        )
        .take_while(|(left, right)| left == right)
        .count();
    let original_changed = &original_tokens[prefix..original_tokens.len() - suffix];
    let edited_changed = &edited_tokens[prefix..edited_tokens.len() - suffix];
    if original_changed.is_empty()
        || edited_changed.is_empty()
        || original_changed.len() > MAX_CORRECTION_TOKENS
        || edited_changed.len() > MAX_CORRECTION_TOKENS
    {
        return None;
    }
    let mistaken = trim_outer_punctuation(&original_changed.join(" "));
    let corrected = trim_outer_punctuation(&edited_changed.join(" "));
    if mistaken == corrected || !valid_term(&mistaken) || !valid_term(&corrected) {
        return None;
    }
    let normalized = normalized_edit_distance(&mistaken, &corrected);
    if normalized > MAX_NORMALIZED_EDIT_DISTANCE {
        return None;
    }
    if !is_strong_correction(
        &mistaken,
        &corrected,
        original_changed.len(),
        edited_changed.len(),
    ) {
        return None;
    }
    Some(DetectedCorrection {
        mistaken,
        corrected,
    })
}

const STOPWORDS: &[&str] = &[
    "a",
    "about",
    "after",
    "all",
    "also",
    "am",
    "an",
    "and",
    "another",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "between",
    "both",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "done",
    "down",
    "each",
    "every",
    "for",
    "from",
    "had",
    "has",
    "have",
    "having",
    "he",
    "her",
    "hers",
    "him",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "just",
    "like",
    "many",
    "may",
    "me",
    "might",
    "mine",
    "more",
    "most",
    "much",
    "must",
    "my",
    "no",
    "nor",
    "not",
    "now",
    "of",
    "off",
    "on",
    "once",
    "one",
    "only",
    "onto",
    "or",
    "other",
    "our",
    "ours",
    "out",
    "over",
    "own",
    "please",
    "same",
    "shall",
    "she",
    "should",
    "so",
    "some",
    "such",
    "than",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "to",
    "today",
    "tomorrow",
    "too",
    "two",
    "under",
    "until",
    "up",
    "us",
    "very",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "whom",
    "whose",
    "why",
    "will",
    "with",
    "would",
    "yes",
    "yet",
    "yesterday",
    "you",
    "your",
    "yours",
    "want",
    "need",
    "make",
    "get",
    "take",
    "give",
    "go",
    "come",
    "see",
    "look",
    "think",
    "know",
    "say",
    "tell",
    "use",
    "affect",
    "effect",
    "accept",
    "except",
    "advice",
    "advise",
    "lose",
    "loose",
    "weather",
    "whether",
    "quiet",
    "quite",
];

fn is_contraction_change(mistaken: &str, corrected: &str) -> bool {
    [mistaken, corrected]
        .iter()
        .any(|term| term.contains('\'') || term.contains('’'))
}

fn is_code_like(term: &str) -> bool {
    let chars: Vec<char> = term.chars().collect();
    let letters: Vec<char> = chars
        .iter()
        .copied()
        .filter(|ch| ch.is_alphabetic())
        .collect();
    if letters.is_empty() {
        return false;
    }
    let has_underscore =
        chars.len() >= 3 && chars.contains(&'_') && chars.iter().any(|ch| ch.is_alphanumeric());
    let all_caps = letters.len() >= 2
        && letters.iter().all(|ch| ch.is_uppercase())
        && chars
            .iter()
            .all(|ch| ch.is_uppercase() || ch.is_numeric() || *ch == '_');
    let has_internal_upper = chars
        .windows(2)
        .any(|pair| pair[0].is_lowercase() && pair[1].is_uppercase());
    has_underscore || all_caps || has_internal_upper
}

fn is_proper_or_technical_term(term: &str) -> bool {
    if is_code_like(term) {
        return true;
    }
    let has_upper = term.chars().any(char::is_uppercase);
    let has_digit_or_symbol = term
        .chars()
        .any(|ch| ch.is_numeric() || matches!(ch, '-' | '_' | '.' | '/'));
    has_upper || has_digit_or_symbol
}

fn is_strong_correction(
    mistaken: &str,
    corrected: &str,
    original_tokens: usize,
    edited_tokens: usize,
) -> bool {
    if is_contraction_change(mistaken, corrected) {
        return false;
    }
    let mistaken_lower = mistaken.to_lowercase();
    let corrected_lower = corrected.to_lowercase();
    let casing_only = mistaken_lower == corrected_lower;
    if !casing_only
        && STOPWORDS.contains(&mistaken_lower.as_str())
        && STOPWORDS.contains(&corrected_lower.as_str())
    {
        return false;
    }
    if casing_only {
        return true;
    }
    if original_tokens != edited_tokens {
        return true;
    }
    if is_proper_or_technical_term(corrected) || is_proper_or_technical_term(mistaken) {
        return true;
    }
    // For plain lowercase 1->1 word edits, reject semantic rewrites (like
    // `enable -> disable`) and allow only very tight single-character typos on
    // longer terms (or 2-char typos on >= 8-char words).
    let left_chars: Vec<char> = mistaken_lower.chars().collect();
    let right_chars: Vec<char> = corrected_lower.chars().collect();
    let dist = levenshtein(&left_chars, &right_chars);
    let min_len = left_chars.len().min(right_chars.len());
    (min_len >= 5 && dist <= 1) || (min_len >= 8 && dist <= 2)
}

fn trim_outer_punctuation(value: &str) -> String {
    let trimmed = value
        .trim()
        .trim_end_matches(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '.' | ','
                        | ';'
                        | ':'
                        | '!'
                        | '?'
                        | ')'
                        | ']'
                        | '}'
                        | '"'
                        | '\''
                        | '`'
                        | '»'
                        | '…'
                )
        })
        .trim_start_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | '(' | '[' | '{' | '«' | '“' | '‘')
        });
    trimmed.to_owned()
}

fn valid_term(term: &str) -> bool {
    let length = term.chars().count();
    (2..=48).contains(&length)
        && term.chars().any(char::is_alphabetic)
        && !term.chars().any(char::is_control)
}

fn is_already_known(settings: &AppSettings, mistaken: &str, corrected: &str) -> bool {
    let mistaken_key = mistaken.to_lowercase();
    let corrected_key = corrected.to_lowercase();
    settings
        .replacement_rules
        .iter()
        .any(|rule| !rule.is_regex && rule.pattern.to_lowercase() == mistaken_key)
        || settings.custom_words.iter().any(|word| {
            let key = word.to_lowercase();
            key == corrected_key || key == mistaken_key
        })
}

fn normalized_edit_distance(left: &str, right: &str) -> f32 {
    let left: Vec<char> = left.to_lowercase().chars().collect();
    let right: Vec<char> = right.to_lowercase().chars().collect();
    let max_len = left.len().max(right.len());
    if max_len == 0 {
        return 0.0;
    }
    levenshtein(&left, &right) as f32 / max_len as f32
}

fn levenshtein(left: &[char], right: &[char]) -> usize {
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for (left_index, left_char) in left.iter().enumerate() {
        current[0] = left_index + 1;
        for (right_index, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            current[right_index + 1] = (previous[right_index + 1] + 1)
                .min(current[right_index] + 1)
                .min(previous[right_index] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ReplacementRule;

    fn utf16_range(haystack: &str, needle: &str) -> (usize, usize) {
        let start_byte = haystack.find(needle).expect("needle in haystack");
        let start = haystack[..start_byte].encode_utf16().count();
        let length = needle.encode_utf16().count();
        (start, start + length)
    }

    #[test]
    fn extracts_span_between_unchanged_unicode_surroundings() {
        let baseline = "привет 😀 hand tea 🚀 мир";
        let (start, end) = utf16_range(baseline, "hand tea");
        let current = "привет 😀 Handy 🚀 мир";
        let (original, edited) =
            edited_pasted_span(baseline, start, end, current).expect("span extraction");
        assert_eq!(original, "hand tea");
        assert_eq!(edited, "Handy");
    }

    #[test]
    fn utf16_boundaries_inside_surrogate_pairs_are_rejected() {
        let baseline = "a😀handy🚀b";
        let (start, end) = utf16_range(baseline, "handy");
        assert!(edited_pasted_span(baseline, start, end, "a😀Handy🚀b").is_some());
        assert_eq!(edited_pasted_span(baseline, 2, end, "a😀Handy🚀b"), None);
        assert_eq!(
            edited_pasted_span(baseline, start, end, "x😀Handy🚀b"),
            None
        );
    }

    #[test]
    fn edits_outside_the_pasted_span_do_not_extract() {
        let baseline = "prefix draft suffix";
        let (start, end) = utf16_range(baseline, "draft");
        assert_eq!(
            edited_pasted_span(baseline, start, end, "prefiks Draft suffix"),
            None
        );
        assert_eq!(
            edited_pasted_span(baseline, start, end, "prefix draft sufiks"),
            None
        );
    }

    #[test]
    fn accepts_localized_proper_noun_and_jargon_corrections() {
        for (before, after, mistaken, corrected) in [
            (
                "I use hand tea daily",
                "I use Handy daily",
                "hand tea",
                "Handy",
            ),
            ("run kube ctl now", "run kubectl now", "kube ctl", "kubectl"),
            (
                "open whisper please",
                "open Whisper please",
                "whisper",
                "Whisper",
            ),
            ("handy works", "Handy works", "handy", "Handy"),
            (
                "try hand tea, then rest",
                "try Handy, then rest",
                "hand tea",
                "Handy",
            ),
        ] {
            let detected = detect_correction(before, after).expect("expected correction");
            assert_eq!(detected.mistaken, mistaken);
            assert_eq!(detected.corrected, corrected);
        }
    }

    #[test]
    fn rejects_multi_word_continuations_and_deletions() {
        for (before, after) in [
            ("hello", "hello world"),
            ("hello world", "hello"),
            ("I use handy", "I use handy to type"),
            ("I use handy to type", "I use handy"),
            ("kube ctl", "kube"),
            ("hand tea", "hand tea daily"),
        ] {
            assert_eq!(
                detect_correction(before, after),
                None,
                "{before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn rejects_numeric_punctuation_identical_and_unrelated_rewrites() {
        for (before, after) in [
            ("version 2", "version 3"),
            ("value 12", "value 13"),
            ("hand tea", "hand tea"),
            ("hello world", "goodbye moon"),
            ("hand tea", "1234"),
            ("foo", "bar"),
        ] {
            assert_eq!(
                detect_correction(before, after),
                None,
                "{before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn deduplicates_existing_replacement_rules_and_custom_words() {
        let settings = AppSettings::default();
        assert!(!is_already_known(&settings, "hand tea", "Handy"));

        let mut rules = settings.clone();
        rules.replacement_rules.push(ReplacementRule {
            id: "rule".into(),
            pattern: "hand tea".into(),
            replacement: "Handy".into(),
            is_regex: false,
            case_sensitive: false,
            enabled: true,
        });
        assert!(is_already_known(&rules, "Hand Tea", "Handy"));

        let mut words = settings;
        words.custom_words.push("Handy".into());
        assert!(is_already_known(&words, "hand tea", "handy"));
    }

    #[test]
    fn edit_distance_is_normalized_by_longest_char_length() {
        assert!((normalized_edit_distance("handy", "Handy") - 0.0).abs() < f32::EPSILON);
        assert!(normalized_edit_distance("hand tea", "Handy") <= MAX_NORMALIZED_EDIT_DISTANCE);
        assert!(normalized_edit_distance("hello", "world") > MAX_NORMALIZED_EDIT_DISTANCE);
    }
    #[test]
    fn rejects_contractions_and_stopword_to_stopword_swaps() {
        for (before, after) in [
            ("I can help", "I can't help"),
            ("do it", "don't it"),
            ("it works", "it's works"),
            ("I think", "I'm think"),
            ("then go", "than go"),
            ("there car", "their car"),
            ("your welcome", "you're welcome"),
            ("its here", "it's here"),
            ("to much", "too much"),
            ("I want this", "I need this"),
            ("can affect it", "can effect it"),
            ("a quite room", "a quiet room"),
        ] {
            assert_eq!(
                detect_correction(before, after),
                None,
                "{before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn accepts_strong_corrections_casing_code_merges_and_nontrivial_typos() {
        for (before, after, mistaken, corrected) in [
            ("use handy", "use Handy", "handy", "Handy"),
            (
                "use getuserprofile",
                "use getUserProfile",
                "getuserprofile",
                "getUserProfile",
            ),
            (
                "try httpserver",
                "try HTTPServer",
                "httpserver",
                "HTTPServer",
            ),
            ("open foobar", "open foo_bar", "foobar", "foo_bar"),
            ("run kube ctl", "run kubectl", "kube ctl", "kubectl"),
            ("run kubectl", "run kube ctl", "kubectl", "kube ctl"),
            ("use kubernets", "use kubernetes", "kubernets", "kubernetes"),
            ("use httpx", "use HTTP2", "httpx", "HTTP2"),
        ] {
            if before == after {
                assert_eq!(detect_correction(before, after), None);
                continue;
            }
            let detected = detect_correction(before, after).expect("expected strong correction");
            assert_eq!(detected.mistaken, mistaken);
            assert_eq!(detected.corrected, corrected);
        }
        assert_eq!(
            detect_correction("use foo", "use bar"),
            None,
            "short non-trivial semantic swap rejected"
        );
        assert_eq!(
            detect_correction("enable logging", "disable logging"),
            None,
            "ordinary lowercase semantic rewrite rejected"
        );
    }

    #[test]
    fn deadline_never_publishes_an_unstable_edit() {
        let changed_at = Instant::now();
        let now = changed_at + Duration::from_millis(500);
        assert!(!is_stable_change(
            Some("current"),
            Some(changed_at),
            None,
            now
        ));
        let later = changed_at + STABLE_DURATION;
        assert!(is_stable_change(
            Some("current"),
            Some(changed_at),
            None,
            later
        ));
        assert!(!is_stable_change(
            Some("current"),
            Some(changed_at),
            Some("current"),
            later
        ));
        assert!(!is_stable_change(None, None, None, later));
    }

    #[test]
    fn publish_requires_current_generation_privacy_and_passive_enabled() {
        let app = crate::settings::backend_with_settings(AppSettings::default());
        let watcher = PostPasteWatcher::new();
        let generation = watcher.begin();
        assert!(publish_allowed(&app, &watcher, generation));
        assert!(!publish_allowed(&app, &watcher, generation + 1));

        watcher.cancel();
        assert!(!publish_allowed(&app, &watcher, generation));

        let watcher = PostPasteWatcher::new();
        let generation = watcher.begin();
        crate::settings::mutate_settings(&app, |settings| {
            settings.privacy_mode_ram_only = true;
        });
        assert!(!publish_allowed(&app, &watcher, generation));
        crate::settings::mutate_settings(&app, |settings| {
            settings.privacy_mode_ram_only = false;
            settings.passive_correction_learning_enabled = false;
        });
        assert!(!publish_allowed(&app, &watcher, generation));
    }
}
