//! Real-subprocess smoke tests for the production Unix spawn in
//! `backends/claude_cli.rs` (spec § 6). These can't use the real `claude`
//! binary in CI, so they point `claude_path` at always-present system binaries
//! to exercise the genuine `tokio::process` spawn + setsid + output-capture +
//! exit-code-mapping path (which the colocated unit tests stub out via a fake
//! spawn). Cross-module, hence in `tests/`.
#![cfg(unix)]

use shama::backends::claude_cli::{ClaudeCliCleanup, CleanupPolicy};
use shama::backends::{CleanupBackend, CleanupInput, CleanupOutcome};
use shama::domain::snapshot::RecordingConfigSnapshot;
use tokio_util::sync::CancellationToken;

fn snap() -> RecordingConfigSnapshot {
    RecordingConfigSnapshot {
        max_duration_ms: 300_000,
        beep_enabled: true,
        notification_enabled: true,
        ..Default::default()
    }
}

fn normal<'a>(raw: &'a str, s: &'a RecordingConfigSnapshot) -> CleanupInput<'a> {
    CleanupInput {
        raw_transcript: raw,
        config_snapshot: s,
        prompt_inputs: None,
        prior_clean: None,
        refinement_instructions: None,
        prior_output: None,
    }
}

#[tokio::test]
async fn real_spawn_of_echo_yields_ok_with_nonempty_stdout() {
    // /bin/echo prints its argv (which is non-empty) and exits 0 → Ok.
    let backend = ClaudeCliCleanup::new("/bin/echo".into(), CleanupPolicy::default());
    let s = snap();
    let outcome = backend
        .clean(normal("the raw transcript", &s), CancellationToken::new())
        .await
        .unwrap();
    match outcome {
        CleanupOutcome::Ok { text } => assert!(!text.is_empty()),
        other => panic!("expected Ok from echo, got {other:?}"),
    }
}

#[tokio::test]
async fn real_spawn_of_missing_binary_falls_back_to_raw() {
    let backend = ClaudeCliCleanup::new(
        "/nonexistent/path/to/claude-binary".into(),
        CleanupPolicy::default(),
    );
    let s = snap();
    let outcome = backend
        .clean(normal("raw fallback text", &s), CancellationToken::new())
        .await
        .unwrap();
    match outcome {
        CleanupOutcome::Fallback { text, .. } => assert_eq!(text, "raw fallback text"),
        other => panic!("expected Fallback for missing binary, got {other:?}"),
    }
}

#[tokio::test]
async fn real_spawn_nonzero_exit_falls_back() {
    // `false` always exits 1; the claude-shaped argv is ignored by it.
    let backend = ClaudeCliCleanup::new("/usr/bin/false".into(), CleanupPolicy::default());
    let s = snap();
    let outcome = backend
        .clean(normal("raw on nonzero", &s), CancellationToken::new())
        .await
        .unwrap();
    match outcome {
        CleanupOutcome::Fallback { text, .. } => assert_eq!(text, "raw on nonzero"),
        other => panic!("expected Fallback on nonzero exit, got {other:?}"),
    }
}

// NOTE: the real SIGTERM→SIGKILL *process-group* escalation on timeout/cancel
// (spec § 6) requires a child that blocks regardless of argv; the fixed
// claude-contract argv makes that impractical to drive through the public
// `clean()` API with a stand-in binary (e.g. `sleep` mis-parses `-p`). The
// timeout/cancel → outcome MAPPING is covered by the colocated unit tests with
// a fake spawn, and the live group-kill is on the manual release checklist
// (spec § 16.5).
