//! Opt-in check of the field prompts against the real Claude CLI.
//!
//! ```text
//! cargo test --test live_field_prompts -- --ignored --nocapture
//! ```
//!
//! The unit tests pin what is sent; only Claude can show whether the wording
//! works. Each case is a transcript that once went wrong or easily could: a
//! mishearing the screen resolves, a question that must not be answered, a fact
//! on screen that must not be copied, a sentence that continues existing text.

use std::sync::Arc;

use shama::actor::pipeline::assemble_field_prompts;
use shama::backends::claude_cli::{ClaudeCliCleanup, CleanupPolicy};
use shama::backends::CleanupBackend;
use shama::bootstrap::{resolve_claude_path, OsExecProbe};
use shama::domain::field::FieldContext;
use shama::domain::snapshot::RecordingConfigSnapshot;
use shama::prompts::keywords::Keywords;
use tokio_util::sync::CancellationToken;

struct Case {
    name: &'static str,
    request: serde_json::Value,
    raw: &'static str,
    accept: fn(&str) -> bool,
}

fn cases() -> Vec<Case> {
    let question = serde_json::json!([{
        "label": "Question from the agent",
        "text": "Which store should hold the retry queue?\n1. SQLite (survives restarts)\n2. In memory (fastest)\n3. Redis (shared between machines)"
    }]);
    vec![
        Case {
            name: "a mishearing the screen resolves",
            request: serde_json::json!({
                "field": {"label": "Session name", "format": "title"},
                "surroundings": [{"label": "Last message", "text": "I fixed the retry loop in auth token refresh and added a test."}],
                "terms": ["auth token refresh"]
            }),
            raw: "Call it off token refresh.",
            accept: |out| out.eq_ignore_ascii_case("auth token refresh"),
        },
        Case {
            name: "a short name stays short",
            request: serde_json::json!({"field": {"label": "Group name", "format": "title"}}),
            raw: "Uh, billing cleanup, no, billing migration.",
            accept: |out| out.eq_ignore_ascii_case("billing migration"),
        },
        Case {
            name: "a question is typed, not answered",
            request: serde_json::json!({
                "field": {"label": "Reply", "format": "line"},
                "surroundings": question
            }),
            raw: "what happens to in memory if the server restarts",
            accept: |out| {
                out.to_lowercase().starts_with("what happens to in") && out.ends_with('?')
            },
        },
        Case {
            name: "an answer does not pick up the option's details",
            request: serde_json::json!({
                "field": {"label": "Other answer", "format": "markdown"},
                "surroundings": question
            }),
            raw: "go with sequel light",
            accept: |out| {
                let out = out.to_lowercase();
                out.contains("sqlite") && !out.contains("restart") && out.len() < 40
            },
        },
        Case {
            name: "text continues an unfinished sentence",
            request: serde_json::json!({
                "field": {"label": "Comment", "format": "markdown"},
                "before": "This should use the same helper as",
                "terms": ["resolveCaptureDestination"]
            }),
            raw: "Resolve capture destination, and it needs a test.",
            accept: |out| out.contains("resolveCaptureDestination") && !out.contains("same helper"),
        },
        Case {
            name: "an instruction for an agent is left as an instruction",
            request: serde_json::json!({
                "field": {"label": "Message", "format": "markdown"},
                "surroundings": [{"label": "Last message", "text": "All 14 tests pass. Should I commit?"}]
            }),
            raw: "yes commit it, um, and then write a summary of what changed",
            accept: |out| {
                let out = out.to_lowercase();
                out.starts_with("yes") && out.contains("summary") && !out.contains("14")
            },
        },
    ]
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls Claude"]
async fn field_prompts_hold_up_against_claude() {
    let claude = resolve_claude_path(&OsExecProbe, None)
        .path
        .expect("claude is installed");
    let backend = Arc::new(ClaudeCliCleanup::new(
        claude.to_string_lossy().into_owned(),
        CleanupPolicy::default(),
    ));
    let snapshot = RecordingConfigSnapshot {
        claude_model: Some(std::env::var("SHAMA_LIVE_MODEL").unwrap_or_else(|_| "sonnet".into())),
        ..Default::default()
    };

    let running: Vec<_> = cases()
        .into_iter()
        .map(|case| {
            let backend = backend.clone();
            let context = FieldContext::from_json(&case.request.to_string()).unwrap();
            let prompts =
                assemble_field_prompts(&snapshot, &context, case.raw, Keywords::default());
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                let cleaned = backend
                    .clean(&prompts.cleanup, CancellationToken::new())
                    .await
                    .map(|text| context.field.format.fit_cleaned(&text));
                (case, cleaned, started.elapsed())
            })
        })
        .collect();

    let mut failed = 0;
    for task in running {
        let (case, cleaned, took) = task.await.unwrap();
        let cleaned = cleaned.expect("claude answered");
        let ok = (case.accept)(&cleaned);
        failed += usize::from(!ok);
        println!(
            "{} {} ({:.1}s)\n     heard: {}\n     typed: {cleaned}",
            if ok { "ok  " } else { "FAIL" },
            case.name,
            took.as_secs_f32(),
            case.raw,
        );
    }
    assert_eq!(failed, 0, "{failed} cases read badly");
}
