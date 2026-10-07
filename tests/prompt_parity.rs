//! Prompt-assembly parity tests against TS CLI vectors (spec § 16.3).
//!
//! Each fixture in `tests/fixtures/prompt-vectors/*.json` pairs **inputs**
//! (resolved file sections + raw transcript + optional model) with the
//! **expected** assembled prompt strings the TS CLI produces. The Rust prompt
//! assembly is run over the inputs and asserted byte-for-byte against the
//! expected output. Any drift requires both a fixture update and a § 14
//! PRD-mapping note (§ 16.3).
//!
//! Provenance is recorded in each fixture's `meta` block (TS commit SHA, the
//! reproducible dump command, and the GUI fixture version) and cross-checked by
//! [`all_vectors_share_the_pinned_ts_commit`].
//!
//! At least one vector (`large_over_256kib.json`) assembles a cleanup prompt
//! exceeding the 256 KiB argv threshold to lock the large-prompt transport path
//! (§ 16.3 final paragraph, § 6 "Cleanup invocation transport").

use std::path::{Path, PathBuf};

use serde::Deserialize;
use shama::domain::snapshot::{FileSource, ResolvedFileSnapshot};
use shama::prompts::{
    build_claude_argv, build_cleanup_prompt, build_transcription_prompt, CleanupPromptInputs,
    CLEANUP_SYSTEM_PROMPT,
};

/// The TS commit every fixture must have been dumped from (§ 16.3 provenance).
const PINNED_TS_COMMIT: &str = "721356279314bcf43b7909c9cc0a10c0b60dc8c8";

/// The 256 KiB argv soft cap (spec § 6 / FR-G5.12).
const ARGV_CAP_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
struct Meta {
    ts_commit: String,
    #[allow(dead_code)]
    dump_command: String,
    #[allow(dead_code)]
    fixture_version: u32,
    #[allow(dead_code)]
    description: String,
}

#[derive(Debug, Deserialize)]
struct FileEntry {
    /// "global" | "local" (the GUI's reduced FileSource set, § 4.0.4).
    source: String,
    path: String,
    /// `null` ≈ a file that did not exist at capture (TS `existsSync` false).
    contents: Option<String>,
}

impl FileEntry {
    fn to_snapshot(&self) -> ResolvedFileSnapshot {
        let source = match self.source.as_str() {
            "global" => FileSource::Global,
            "local" => FileSource::Local,
            other => panic!("unknown fixture FileSource '{other}'"),
        };
        ResolvedFileSnapshot {
            path: self.path.clone(),
            source,
            contents: self.contents.clone(),
            content_truncated: false,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Inputs {
    #[serde(default)]
    context_files: Vec<FileEntry>,
    #[serde(default)]
    vocabulary_files: Vec<FileEntry>,
    #[serde(default)]
    instructions_files: Vec<FileEntry>,
    transcription: String,
    #[serde(default)]
    claude_model: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Expected {
    transcription_prompt: String,
    cleanup_system_prompt: String,
    cleanup_prompt: String,
}

#[derive(Debug, Deserialize)]
struct Vector {
    meta: Meta,
    inputs: Inputs,
    expected: Expected,
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/prompt-vectors")
}

fn load_vector(name: &str) -> Vector {
    let path = fixtures_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse fixture {}: {e}", path.display()))
}

/// Golden fixtures with a bespoke schema / non-`PINNED_TS_COMMIT` provenance,
/// excluded from the shared TS-vector scan and asserted by their own tests:
/// - `correction_golden.json` — GUI-native correction flow (no TS commit);
/// - `file_mode_golden.json` — serve `context` file mode, pinned to the later
///   TS commit that introduced file mode (see [`file_mode_golden_prompt_is_frozen`]).
const NON_TS_VECTOR_FILES: &[&str] = &["correction_golden.json", "file_mode_golden.json"];

/// All TS-parity vector files (`*.json`) sharing [`PINNED_TS_COMMIT`], excluding
/// the bespoke goldens in [`NON_TS_VECTOR_FILES`].
fn vector_files() -> Vec<PathBuf> {
    std::fs::read_dir(fixtures_dir())
        .expect("read fixtures dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
        .filter(|p| {
            !p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| NON_TS_VECTOR_FILES.contains(&n))
        })
        .collect()
}

/// Run the Rust assembly over a vector and assert byte-for-byte parity.
fn assert_vector_parity(name: &str) {
    let v = load_vector(name);

    let context: Vec<ResolvedFileSnapshot> = v
        .inputs
        .context_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();
    let vocabulary: Vec<ResolvedFileSnapshot> = v
        .inputs
        .vocabulary_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();
    let instructions: Vec<ResolvedFileSnapshot> = v
        .inputs
        .instructions_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();

    // 1) transcription prompt (context.ts).
    let transcription_prompt = build_transcription_prompt(&vocabulary);
    assert_eq!(
        transcription_prompt, v.expected.transcription_prompt,
        "[{name}] transcription_prompt mismatch"
    );

    // 2) cleanup system prompt (verbatim constant).
    assert_eq!(
        CLEANUP_SYSTEM_PROMPT, v.expected.cleanup_system_prompt,
        "[{name}] cleanup_system_prompt mismatch"
    );

    // 3) cleanup user prompt (cleanup.ts + prompt-sections.ts).
    let cleanup_prompt = build_cleanup_prompt(&CleanupPromptInputs {
        context_files: &context,
        vocabulary_files: &vocabulary,
        instructions_files: &instructions,
        transcription: &v.inputs.transcription,
    });
    assert_eq!(
        cleanup_prompt, v.expected.cleanup_prompt,
        "[{name}] cleanup_prompt mismatch"
    );

    // The argv must carry the assembled prompt + system prompt verbatim, and
    // append --model only when configured (claude-cli.ts).
    let argv = build_claude_argv(
        &cleanup_prompt,
        CLEANUP_SYSTEM_PROMPT,
        v.inputs.claude_model.as_deref(),
    );
    assert_eq!(argv[1], cleanup_prompt, "[{name}] argv prompt slot");
    let sp_idx = argv.iter().position(|a| a == "--system-prompt").unwrap();
    assert_eq!(
        argv[sp_idx + 1],
        CLEANUP_SYSTEM_PROMPT,
        "[{name}] argv sys slot"
    );
    match &v.inputs.claude_model {
        Some(m) => assert_eq!(&argv[argv.len() - 2..], &["--model".to_string(), m.clone()]),
        None => assert!(!argv.iter().any(|a| a == "--model")),
    }
}

#[test]
fn vector_minimal_no_files() {
    assert_vector_parity("minimal_no_files.json");
}

#[test]
fn vector_global_and_local_sections() {
    assert_vector_parity("global_and_local_sections.json");
}

#[test]
fn vector_large_over_256kib() {
    assert_vector_parity("large_over_256kib.json");
    // Lock the large-prompt transport trigger: the assembled cleanup prompt
    // plus system prompt must exceed the 256 KiB argv cap (§ 16.3, § 6).
    let v = load_vector("large_over_256kib.json");
    let combined = v.expected.cleanup_prompt.len() + v.expected.cleanup_system_prompt.len();
    assert!(
        combined > ARGV_CAP_BYTES,
        "large vector combined prompt is {combined} bytes, must exceed {ARGV_CAP_BYTES} to exercise the large-prompt transport"
    );
}

#[test]
fn all_vectors_share_the_pinned_ts_commit() {
    let files = vector_files();
    assert!(
        files.len() >= 3,
        "expected >= 3 prompt vectors, found {}",
        files.len()
    );
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let v: Vector =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", f.display()));
        assert_eq!(
            v.meta.ts_commit,
            PINNED_TS_COMMIT,
            "{} dumped from an unpinned TS commit",
            f.display()
        );
    }
}

// ===========================================================================
// GUI-native correction (refinement) prompt golden (§ 16.3 / FR-G7.4).
//
// The correction flow has NO TS counterpart, so it is not a parity vector; it
// is a frozen golden so edits to the correction prompt are deliberate. Its
// fixture (`correction_golden.json`) carries the GUI-only shape (raw +
// prior_clean + refinement_instructions; correction_system_prompt +
// correction_prompt) and is excluded from the TS-commit scan above.
// ===========================================================================

#[derive(Debug, Deserialize)]
struct CorrectionInputs {
    #[serde(default)]
    context_files: Vec<FileEntry>,
    #[serde(default)]
    vocabulary_files: Vec<FileEntry>,
    #[serde(default)]
    instructions_files: Vec<FileEntry>,
    raw_transcript: String,
    prior_clean: String,
    refinement_instructions: String,
}

#[derive(Debug, Deserialize)]
struct CorrectionExpected {
    correction_system_prompt: String,
    correction_prompt: String,
}

#[derive(Debug, Deserialize)]
struct CorrectionVector {
    inputs: CorrectionInputs,
    expected: CorrectionExpected,
}

#[test]
fn correction_golden_prompt_is_frozen() {
    use shama::prompts::correction::{
        build_correction_prompt, CorrectionPromptInputs, CORRECTION_SYSTEM_PROMPT,
    };

    let path = fixtures_dir().join("correction_golden.json");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let v: CorrectionVector =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));

    let context: Vec<ResolvedFileSnapshot> = v
        .inputs
        .context_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();
    let vocabulary: Vec<ResolvedFileSnapshot> = v
        .inputs
        .vocabulary_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();
    let instructions: Vec<ResolvedFileSnapshot> = v
        .inputs
        .instructions_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();

    // The system prompt is a frozen constant.
    assert_eq!(
        CORRECTION_SYSTEM_PROMPT, v.expected.correction_system_prompt,
        "correction_system_prompt drifted from the golden fixture"
    );

    // The assembled user prompt must match byte-for-byte.
    let prompt = build_correction_prompt(&CorrectionPromptInputs {
        context_files: &context,
        vocabulary_files: &vocabulary,
        instructions_files: &instructions,
        raw_transcript: &v.inputs.raw_transcript,
        prior_clean: &v.inputs.prior_clean,
        refinement_instructions: &v.inputs.refinement_instructions,
    });
    assert_eq!(
        prompt, v.expected.correction_prompt,
        "correction_prompt drifted from the golden fixture"
    );
}

// ===========================================================================
// File-mode (serve `context`) prompt golden (§ 16.3 / FR-G10.3).
//
// File mode IS a TS feature, but it postdates `PINNED_TS_COMMIT`, so this golden
// is pinned to the later TS commit that introduced it (recorded in the fixture's
// `meta.ts_commit`) and excluded from the shared TS-vector scan. The fixture was
// dumped from the real TS `createCleanupService` with a fake spawn capturing the
// assembled `-p` body and `--system-prompt` arg.
// ===========================================================================

#[derive(Debug, Deserialize)]
struct FileModeInputs {
    #[serde(default)]
    context_files: Vec<FileEntry>,
    #[serde(default)]
    vocabulary_files: Vec<FileEntry>,
    #[serde(default)]
    instructions_files: Vec<FileEntry>,
    transcription: String,
    prior_output: String,
}

#[derive(Debug, Deserialize)]
struct FileModeExpected {
    file_mode_cleanup_system_prompt: String,
    file_mode_cleanup_prompt: String,
}

#[derive(Debug, Deserialize)]
struct FileModeVector {
    inputs: FileModeInputs,
    expected: FileModeExpected,
}

#[test]
fn file_mode_golden_prompt_is_frozen() {
    use shama::prompts::file_mode::{
        build_file_mode_cleanup_prompt, FileModeCleanupPromptInputs,
        FILE_MODE_CLEANUP_SYSTEM_PROMPT,
    };

    let path = fixtures_dir().join("file_mode_golden.json");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let v: FileModeVector =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));

    let context: Vec<ResolvedFileSnapshot> = v
        .inputs
        .context_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();
    let vocabulary: Vec<ResolvedFileSnapshot> = v
        .inputs
        .vocabulary_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();
    let instructions: Vec<ResolvedFileSnapshot> = v
        .inputs
        .instructions_files
        .iter()
        .map(FileEntry::to_snapshot)
        .collect();

    // The file-mode system prompt is a frozen verbatim constant.
    assert_eq!(
        FILE_MODE_CLEANUP_SYSTEM_PROMPT, v.expected.file_mode_cleanup_system_prompt,
        "file_mode_cleanup_system_prompt drifted from the TS source"
    );

    // The assembled user prompt must match the TS output byte-for-byte.
    let prompt = build_file_mode_cleanup_prompt(&FileModeCleanupPromptInputs {
        context_files: &context,
        vocabulary_files: &vocabulary,
        instructions_files: &instructions,
        transcription: &v.inputs.transcription,
        prior_output: &v.inputs.prior_output,
    });
    assert_eq!(
        prompt, v.expected.file_mode_cleanup_prompt,
        "file_mode_cleanup_prompt drifted from the TS source"
    );
}
