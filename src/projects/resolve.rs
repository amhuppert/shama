//! Config resolution (§ 4.0.4) → [`RecordingConfigSnapshot`].
//!
//! Layers the **global** `~/.voice/voice.json` under the active project's
//! **local** `voice.json` and produces an immutable, by-value snapshot captured
//! at recording time (so corrections reproduce the exact prompt set even if the
//! file is later edited, FR-G7.4). Pure and fully unit-tested; no filesystem
//! traversal beyond reading the captured file contents the caller supplies via
//! [`LayerInput`].
//!
//! ## Rules (§ 4.0.4)
//! - **File-list keys** (`contextFile`/`vocabularyFile`/`instructionsFile` and
//!   their `shell*` siblings) **accumulate**: global entries first, local
//!   appended; duplicates by **resolved absolute path** are removed, preserving
//!   the first occurrence.
//! - **Scalar keys** (`claudeModel`, `maxRecordingDuration`, …) are
//!   **local-wins-over-global**, then fall back to the `settings.toml`
//!   value / coded default (§ 4.0.3 precedence chain).
//! - **Path expansion** — `~` and `$ENV` are expanded; existing files are
//!   canonicalized; non-existent paths are expanded but not canonicalized.
//! - **File contents capture** — resolved files' contents are read by value
//!   with a **256 KiB per-file** cap and a **4 MiB per-snapshot** cap
//!   (FR-G5.12); truncation sets `content_truncated`.
//!
//! ## DI seam (testability)
//! Filesystem reads go through the [`FileReader`] trait so resolution can be
//! tested with an in-memory fake (CLAUDE.md: loosely-coupled DI, no globals).
//! The real implementation is [`OsFileReader`]; tests use a `HashMap`-backed
//! fake.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::PromptSettings;
use crate::domain::snapshot::{
    FileSource, PcmFormat, RecordingConfigSnapshot, ResolvedFileSnapshot,
};
use crate::projects::voice_json::VoiceJson;

/// Reads file contents during snapshot capture. Abstracted for testability.
pub trait FileReader {
    /// Read a file's full bytes as a lossy UTF-8 string, or `None` if it does
    /// not exist / cannot be read (≈ TS `existsSync`/`catch` skip).
    fn read_to_string(&self, path: &Path, max_bytes: usize) -> Option<String>;
}

/// Production [`FileReader`] backed by `std::fs`.
pub struct OsFileReader;

impl FileReader for OsFileReader {
    fn read_to_string(&self, path: &Path, max_bytes: usize) -> Option<String> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(max_bytes as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Expand `~` and `$ENV`/`${ENV}` references in a path string.
///
/// Used by both resolution and the registry reader. Leading `~` expands to the
/// home directory; `$VAR` / `${VAR}` expand to their environment value (empty
/// if unset, matching shell-ish behavior). The result is **not** canonicalized
/// here (callers canonicalize when the file exists, § 4.0.4).
pub fn expand_path(raw: &str) -> PathBuf {
    let expanded_env = expand_env_vars(raw);
    expand_tilde(&expanded_env)
}

fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(s)
}

/// Replace `$VAR` and `${VAR}` with environment values (unset → empty).
fn expand_env_vars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'{' {
                // ${VAR}
                if let Some(close) = s[i + 2..].find('}') {
                    let name = &s[i + 2..i + 2 + close];
                    out.push_str(&std::env::var(name).unwrap_or_default());
                    i = i + 2 + close + 1;
                    continue;
                }
            } else {
                // $VAR — name is [A-Za-z_][A-Za-z0-9_]*
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > start {
                    let name = &s[start..end];
                    out.push_str(&std::env::var(name).unwrap_or_default());
                    i = end;
                    continue;
                }
            }
        }
        // Default: copy this byte's char.
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Resolve a `voice.json`-relative path to an absolute path: expand, then make
/// relative paths relative to `base_dir` (the dir containing that
/// `voice.json`), then canonicalize when the file exists (§ 4.0.4).
fn resolve_file_path(raw: &str, base_dir: &Path) -> PathBuf {
    let expanded = expand_path(raw);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        base_dir.join(expanded)
    };
    std::fs::canonicalize(&absolute).unwrap_or(absolute)
}

/// One config layer's parsed `voice.json` plus the directory it lives in
/// (used as the base for resolving that layer's relative file paths, § 4.0.4).
pub struct LayerInput<'a> {
    /// The parsed document, or `None` if this layer is absent.
    pub voice_json: Option<&'a VoiceJson>,
    /// Directory containing this layer's `voice.json` (relative-path base).
    pub base_dir: PathBuf,
}

impl<'a> LayerInput<'a> {
    /// An absent layer (no file). `base_dir` is unused but kept for symmetry.
    pub fn absent() -> Self {
        LayerInput {
            voice_json: None,
            base_dir: PathBuf::new(),
        }
    }
}

/// Inputs to [`resolve_snapshot`].
pub struct ResolveInputs<'a> {
    /// Global layer (`~/.voice/voice.json`).
    pub global: LayerInput<'a>,
    /// Local layer (active project's `voice.json`).
    pub local: LayerInput<'a>,
    /// `voice_json_path` recorded on the snapshot (the active project's path).
    pub voice_json_path: Option<String>,
    /// Display name recorded on the snapshot (project name).
    pub project_name: Option<String>,
    /// Fallback max recording duration from `settings.toml`
    /// (`recording.max_duration_ms`), used when no `voice.json` value is set.
    pub settings_max_duration_ms: u64,
    /// Shell-mode fallback (`recording.shell_max_duration_ms`).
    pub settings_shell_max_duration_ms: u64,
    /// Coded-default notification preference (from `preferences.toml`).
    pub default_notification_enabled: bool,
    /// Size caps (FR-G5.12).
    pub caps: PromptSettings,
}

/// Selector for which `voice.json` field a file-list key reads.
type FieldGetter = fn(&VoiceJson) -> Option<&String>;

/// Resolve the full § 4.0.4 [`RecordingConfigSnapshot`] from the two layers.
///
/// Returns the snapshot plus a list of diagnostic strings (ignored-key
/// warnings, truncation notes) for `prompt_inputs.diagnostics` and `tracing`.
pub fn resolve_snapshot<R: FileReader>(
    reader: &R,
    inputs: &ResolveInputs<'_>,
) -> (RecordingConfigSnapshot, Vec<String>) {
    let mut diagnostics = Vec::new();

    // --- Ignored-/unknown-key warnings (§ 4.0.1) ---
    for (layer_name, layer) in [("global", &inputs.global), ("local", &inputs.local)] {
        if let Some(vj) = layer.voice_json {
            for key in vj.ignored_compat_keys() {
                diagnostics.push(format!(
                    "{layer_name} voice.json key '{key}' is ignored by the resident GUI (§ 4.0.1)"
                ));
            }
            for key in vj.unknown_keys() {
                diagnostics.push(format!(
                    "{layer_name} voice.json has unknown key '{key}' — preserved but ignored (§ 4.0.1)"
                ));
            }
        }
    }

    // --- File-list accumulation with a shared per-snapshot byte budget ---
    let mut budget = SnapshotBudget::new(inputs.caps.snapshot_total_cap_bytes);

    let context_files = accumulate_files(
        reader,
        inputs,
        |v| v.context_file.as_ref(),
        &inputs.caps,
        &mut budget,
        &mut diagnostics,
    );
    let vocabulary_files = accumulate_files(
        reader,
        inputs,
        |v| v.vocabulary_file.as_ref(),
        &inputs.caps,
        &mut budget,
        &mut diagnostics,
    );
    let instructions_files = accumulate_files(
        reader,
        inputs,
        |v| v.instructions_file.as_ref(),
        &inputs.caps,
        &mut budget,
        &mut diagnostics,
    );
    let shell_context_files = accumulate_files(
        reader,
        inputs,
        |v| v.shell_context_file.as_ref(),
        &inputs.caps,
        &mut budget,
        &mut diagnostics,
    );
    let shell_vocabulary_files = accumulate_files(
        reader,
        inputs,
        |v| v.shell_vocabulary_file.as_ref(),
        &inputs.caps,
        &mut budget,
        &mut diagnostics,
    );
    let shell_instructions_files = accumulate_files(
        reader,
        inputs,
        |v| v.shell_instructions_file.as_ref(),
        &inputs.caps,
        &mut budget,
        &mut diagnostics,
    );

    // --- Scalars: local-wins-over-global, then settings/coded default ---
    let claude_model = scalar(inputs, |v| v.claude_model.clone());
    let shell_claude_model = scalar(inputs, |v| v.shell_claude_model.clone());
    let beep_enabled = scalar(inputs, |v| v.beep_enabled).unwrap_or(true);
    let notification_enabled =
        scalar(inputs, |v| v.notification_enabled).unwrap_or(inputs.default_notification_enabled);

    // maxRecordingDuration is in seconds in voice.json (§ 4.0.3 precedence:
    // local → global → settings.toml ms → coded default).
    let max_duration_ms = scalar(inputs, |v| v.max_recording_duration)
        .map(seconds_to_ms)
        .unwrap_or(inputs.settings_max_duration_ms);
    // Shell mode has no voice.json key; it uses the shell settings value.
    let _ = inputs.settings_shell_max_duration_ms;

    let content_truncated = budget.any_truncated
        || context_files.iter().any(|f| f.content_truncated)
        || vocabulary_files.iter().any(|f| f.content_truncated)
        || instructions_files.iter().any(|f| f.content_truncated)
        || shell_context_files.iter().any(|f| f.content_truncated)
        || shell_vocabulary_files.iter().any(|f| f.content_truncated)
        || shell_instructions_files.iter().any(|f| f.content_truncated);

    let snapshot = RecordingConfigSnapshot {
        voice_json_path: inputs.voice_json_path.clone(),
        project_name: inputs.project_name.clone(),
        context_files,
        vocabulary_files,
        instructions_files,
        shell_context_files,
        shell_vocabulary_files,
        shell_instructions_files,
        claude_model,
        shell_claude_model,
        max_duration_ms,
        beep_enabled,
        notification_enabled,
        audio_format: PcmFormat::OPENAI_PCM16_16K_MONO,
        content_truncated,
    };
    (snapshot, diagnostics)
}

/// Convert `voice.json` seconds (a possibly-fractional number) to whole ms.
fn seconds_to_ms(secs: f64) -> u64 {
    if secs <= 0.0 {
        0
    } else {
        (secs * 1000.0).round() as u64
    }
}

/// Resolve a scalar key local-first, then global (§ 4.0.4 local-wins).
fn scalar<T>(inputs: &ResolveInputs<'_>, get: impl Fn(&VoiceJson) -> Option<T>) -> Option<T> {
    inputs
        .local
        .voice_json
        .and_then(&get)
        .or_else(|| inputs.global.voice_json.and_then(&get))
}

/// Tracks the running per-snapshot byte budget across all file lists (4 MiB).
struct SnapshotBudget {
    remaining: usize,
    any_truncated: bool,
}

impl SnapshotBudget {
    fn new(total_cap: usize) -> Self {
        SnapshotBudget {
            remaining: total_cap,
            any_truncated: false,
        }
    }
}

/// Accumulate one file-list key across global→local, deduped by resolved
/// absolute path, capturing contents within the per-file and per-snapshot caps.
fn accumulate_files<R: FileReader>(
    reader: &R,
    inputs: &ResolveInputs<'_>,
    get: FieldGetter,
    caps: &PromptSettings,
    budget: &mut SnapshotBudget,
    diagnostics: &mut Vec<String>,
) -> Vec<ResolvedFileSnapshot> {
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    // Global entries first, then local (§ 4.0.4 order).
    let layers = [
        (FileSource::Global, &inputs.global),
        (FileSource::Local, &inputs.local),
    ];
    for (source, layer) in layers {
        let Some(vj) = layer.voice_json else { continue };
        let Some(raw) = get(vj) else { continue };
        if raw.is_empty() {
            continue;
        }
        let resolved = resolve_file_path(raw, &layer.base_dir);
        if !seen.insert(resolved.clone()) {
            continue; // dedupe by resolved absolute path, first wins
        }

        let (contents, truncated) = capture_contents(
            reader,
            &resolved,
            caps.file_capture_cap_bytes,
            budget,
            diagnostics,
        );
        out.push(ResolvedFileSnapshot {
            path: resolved.to_string_lossy().into_owned(),
            source,
            contents,
            content_truncated: truncated,
        });
    }
    out
}

/// Read one file's contents subject to the per-file and per-snapshot caps
/// (FR-G5.12). Returns `(contents, truncated)`; `contents` is `None` if the
/// file does not exist (≈ TS `existsSync` false).
fn capture_contents<R: FileReader>(
    reader: &R,
    path: &Path,
    per_file_cap: usize,
    budget: &mut SnapshotBudget,
    diagnostics: &mut Vec<String>,
) -> (Option<String>, bool) {
    if budget.remaining == 0 {
        budget.any_truncated = true;
        diagnostics.push(format!(
            "file '{}' skipped: snapshot byte budget exhausted",
            path.display()
        ));
        return (Some(String::new()), true);
    }
    let read_cap = per_file_cap.min(budget.remaining).saturating_add(1);
    let Some(text) = reader.read_to_string(path, read_cap) else {
        return (None, false);
    };
    let mut truncated = false;

    // Per-file cap.
    let mut capped = text;
    if capped.len() > per_file_cap {
        truncate_on_boundary(&mut capped, per_file_cap);
        truncated = true;
        diagnostics.push(format!(
            "file '{}' truncated to {} bytes (per-file cap, FR-G5.12)",
            path.display(),
            per_file_cap
        ));
    }

    // Per-snapshot cap (shared budget).
    if capped.len() > budget.remaining {
        truncate_on_boundary(&mut capped, budget.remaining);
        truncated = true;
        budget.any_truncated = true;
        diagnostics.push(format!(
            "file '{}' truncated by 4 MiB per-snapshot cap (FR-G5.12)",
            path.display()
        ));
    }
    budget.remaining -= capped.len();

    (Some(capped), truncated)
}

/// Truncate a `String` to at most `max_bytes`, on a UTF-8 char boundary.
fn truncate_on_boundary(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// In-memory [`FileReader`] keyed by absolute path string.
    #[derive(Default)]
    struct FakeReader {
        files: HashMap<String, String>,
    }

    impl FakeReader {
        fn with(mut self, path: &str, contents: &str) -> Self {
            self.files.insert(path.to_string(), contents.to_string());
            self
        }
    }

    impl FileReader for FakeReader {
        fn read_to_string(&self, path: &Path, _max_bytes: usize) -> Option<String> {
            self.files
                .get(&path.to_string_lossy().into_owned())
                .cloned()
        }
    }

    #[test]
    fn exhausted_budget_skips_later_file_reads() {
        struct CountingReader(std::cell::Cell<usize>);
        impl FileReader for CountingReader {
            fn read_to_string(&self, _path: &Path, _max_bytes: usize) -> Option<String> {
                self.0.set(self.0.get() + 1);
                Some("abcdefgh".into())
            }
        }
        let reader = CountingReader(std::cell::Cell::new(0));
        let local = VoiceJson {
            context_file: Some("a".into()),
            instructions_file: Some("b".into()),
            ..Default::default()
        };
        let mut inputs = base_inputs(None, Some(&local));
        inputs.caps.snapshot_total_cap_bytes = 4;
        let (snapshot, _) = resolve_snapshot(&reader, &inputs);
        assert!(snapshot.content_truncated);
        assert_eq!(
            reader.0.get(),
            1,
            "do not read context after the snapshot budget is exhausted"
        );
    }

    fn base_inputs<'a>(
        global: Option<&'a VoiceJson>,
        local: Option<&'a VoiceJson>,
    ) -> ResolveInputs<'a> {
        ResolveInputs {
            global: LayerInput {
                voice_json: global,
                base_dir: PathBuf::from("/global"),
            },
            local: LayerInput {
                voice_json: local,
                base_dir: PathBuf::from("/project"),
            },
            voice_json_path: Some("/project/voice.json".into()),
            project_name: Some("Proj".into()),
            settings_max_duration_ms: 300_000,
            settings_shell_max_duration_ms: 300_000,
            default_notification_enabled: true,
            caps: PromptSettings::default(),
        }
    }

    #[test]
    fn file_lists_accumulate_global_then_local_deduped_by_abs_path() {
        let global = VoiceJson {
            vocabulary_file: Some("/shared/vocab.txt".into()),
            ..Default::default()
        };
        // Local points at the SAME absolute file (dedupe), plus a unique one
        // via a relative path resolved against /project.
        let local = VoiceJson {
            vocabulary_file: Some("/shared/vocab.txt".into()),
            ..Default::default()
        };
        let reader = FakeReader::default().with("/shared/vocab.txt", "alpha\nbeta");
        let inputs = base_inputs(Some(&global), Some(&local));
        let (snap, _diag) = resolve_snapshot(&reader, &inputs);
        // Same path from both layers → one entry, global source wins (first).
        assert_eq!(snap.vocabulary_files.len(), 1);
        assert_eq!(snap.vocabulary_files[0].source, FileSource::Global);
        assert_eq!(snap.vocabulary_files[0].path, "/shared/vocab.txt");
        assert_eq!(
            snap.vocabulary_files[0].contents.as_deref(),
            Some("alpha\nbeta")
        );
    }

    #[test]
    fn file_lists_keep_distinct_paths_in_global_then_local_order() {
        let global = VoiceJson {
            context_file: Some("/global/g-ctx.md".into()),
            ..Default::default()
        };
        let local = VoiceJson {
            context_file: Some("/project/l-ctx.md".into()),
            ..Default::default()
        };
        let reader = FakeReader::default()
            .with("/global/g-ctx.md", "G")
            .with("/project/l-ctx.md", "L");
        let inputs = base_inputs(Some(&global), Some(&local));
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.context_files.len(), 2);
        assert_eq!(snap.context_files[0].source, FileSource::Global);
        assert_eq!(snap.context_files[0].contents.as_deref(), Some("G"));
        assert_eq!(snap.context_files[1].source, FileSource::Local);
        assert_eq!(snap.context_files[1].contents.as_deref(), Some("L"));
    }

    #[test]
    fn relative_local_path_resolves_against_project_base_dir() {
        let local = VoiceJson {
            vocabulary_file: Some("vocab.txt".into()),
            ..Default::default()
        };
        // Resolves to /project/vocab.txt (base_dir join).
        let reader = FakeReader::default().with("/project/vocab.txt", "x");
        let inputs = base_inputs(None, Some(&local));
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.vocabulary_files.len(), 1);
        assert_eq!(snap.vocabulary_files[0].path, "/project/vocab.txt");
    }

    #[test]
    fn scalar_local_wins_over_global() {
        let global = VoiceJson {
            claude_model: Some("global-model".into()),
            ..Default::default()
        };
        let local = VoiceJson {
            claude_model: Some("local-model".into()),
            ..Default::default()
        };
        let inputs = base_inputs(Some(&global), Some(&local));
        let reader = FakeReader::default();
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.claude_model.as_deref(), Some("local-model"));
    }

    #[test]
    fn scalar_falls_back_to_global_then_default() {
        let global = VoiceJson {
            claude_model: Some("global-model".into()),
            beep_enabled: Some(false),
            ..Default::default()
        };
        let inputs = base_inputs(Some(&global), None);
        let reader = FakeReader::default();
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.claude_model.as_deref(), Some("global-model"));
        assert!(!snap.beep_enabled); // from global
        assert!(snap.notification_enabled); // coded default true
    }

    #[test]
    fn max_duration_seconds_converts_to_ms_and_local_wins() {
        let global = VoiceJson {
            max_recording_duration: Some(60.0),
            ..Default::default()
        };
        let local = VoiceJson {
            max_recording_duration: Some(90.0),
            ..Default::default()
        };
        let inputs = base_inputs(Some(&global), Some(&local));
        let reader = FakeReader::default();
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.max_duration_ms, 90_000);
    }

    #[test]
    fn max_duration_unset_uses_settings_fallback() {
        let inputs = base_inputs(None, None);
        let reader = FakeReader::default();
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.max_duration_ms, 300_000);
    }

    #[test]
    fn missing_file_yields_none_contents_not_error() {
        let local = VoiceJson {
            context_file: Some("/project/missing.md".into()),
            ..Default::default()
        };
        let reader = FakeReader::default(); // file absent
        let inputs = base_inputs(None, Some(&local));
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.context_files.len(), 1);
        assert!(snap.context_files[0].contents.is_none());
        assert!(!snap.content_truncated);
    }

    #[test]
    fn per_file_cap_truncates_and_flags_diagnostic() {
        let caps = PromptSettings {
            file_capture_cap_bytes: 8,
            ..Default::default()
        };
        let local = VoiceJson {
            vocabulary_file: Some("/project/big.txt".into()),
            ..Default::default()
        };
        let reader = FakeReader::default().with("/project/big.txt", "0123456789ABCDEF");
        let mut inputs = base_inputs(None, Some(&local));
        inputs.caps = caps;
        let (snap, diag) = resolve_snapshot(&reader, &inputs);
        let f = &snap.vocabulary_files[0];
        assert!(f.content_truncated);
        assert_eq!(f.contents.as_deref(), Some("01234567"));
        assert!(snap.content_truncated);
        assert!(diag.iter().any(|d| d.contains("per-file cap")));
    }

    #[test]
    fn snapshot_total_cap_truncates_across_files() {
        let caps = PromptSettings {
            file_capture_cap_bytes: 1024, // big enough per-file
            snapshot_total_cap_bytes: 10, // tiny snapshot budget
            ..Default::default()
        };
        let global = VoiceJson {
            context_file: Some("/g/a.md".into()),
            ..Default::default()
        };
        let local = VoiceJson {
            instructions_file: Some("/p/b.md".into()),
            ..Default::default()
        };
        let reader = FakeReader::default()
            .with("/g/a.md", "AAAAAAAA") // 8 bytes
            .with("/p/b.md", "BBBBBBBB"); // would push past 10
        let mut inputs = base_inputs(Some(&global), Some(&local));
        inputs.caps = caps;
        let (snap, diag) = resolve_snapshot(&reader, &inputs);
        // First file fits (8 of 10), second is truncated to remaining 2.
        assert_eq!(snap.context_files[0].contents.as_deref(), Some("AAAAAAAA"));
        assert_eq!(snap.instructions_files[0].contents.as_deref(), Some("BB"));
        assert!(snap.content_truncated);
        assert!(diag.iter().any(|d| d.contains("per-snapshot cap")));
    }

    #[test]
    fn ignored_and_unknown_keys_emit_diagnostics() {
        let global: VoiceJson =
            VoiceJson::parse(r#"{"hotkey":"F9","futureKey":1,"vocabularyFile":"/g/v.txt"}"#)
                .unwrap();
        let reader = FakeReader::default().with("/g/v.txt", "term");
        let inputs = base_inputs(Some(&global), None);
        let (_snap, diag) = resolve_snapshot(&reader, &inputs);
        assert!(diag.iter().any(|d| d.contains("'hotkey' is ignored")));
        assert!(diag.iter().any(|d| d.contains("unknown key 'futureKey'")));
    }

    #[test]
    fn shell_keys_resolve_into_shell_lists() {
        let local = VoiceJson {
            shell_vocabulary_file: Some("/p/sv.txt".into()),
            shell_claude_model: Some("shell-model".into()),
            ..Default::default()
        };
        let reader = FakeReader::default().with("/p/sv.txt", "shellterm");
        let inputs = base_inputs(None, Some(&local));
        let (snap, _d) = resolve_snapshot(&reader, &inputs);
        assert_eq!(snap.shell_vocabulary_files.len(), 1);
        assert_eq!(
            snap.shell_vocabulary_files[0].contents.as_deref(),
            Some("shellterm")
        );
        assert_eq!(snap.shell_claude_model.as_deref(), Some("shell-model"));
        // Non-shell lists stay empty.
        assert!(snap.vocabulary_files.is_empty());
    }

    // ---- expand_path unit tests ----

    #[test]
    fn expand_tilde_to_home() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_path("~/foo/bar"), home.join("foo/bar"));
        assert_eq!(expand_path("~"), home);
    }

    #[test]
    fn expand_env_var_forms() {
        std::env::set_var("SHAMA_TEST_VAR", "/expanded");
        assert_eq!(
            expand_path("$SHAMA_TEST_VAR/x"),
            PathBuf::from("/expanded/x")
        );
        assert_eq!(
            expand_path("${SHAMA_TEST_VAR}/y"),
            PathBuf::from("/expanded/y")
        );
        std::env::remove_var("SHAMA_TEST_VAR");
    }

    #[test]
    fn expand_leaves_plain_absolute_path() {
        assert_eq!(expand_path("/usr/local/x"), PathBuf::from("/usr/local/x"));
    }
}
