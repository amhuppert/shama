//! Smoke tests of the real Unix process runner, with local stand-ins for Claude.
#![cfg(unix)]
use shama::actor::pipeline::{assemble_normal_prompts, PromptSet};
use shama::backends::claude_cli::{ClaudeCliCleanup, CleanupPolicy};
use shama::backends::{CleanupBackend, PreparedCleanup};
use tokio_util::sync::CancellationToken;
fn request() -> PreparedCleanup {
    assemble_normal_prompts(
        &Default::default(),
        PromptSet::Clipboard,
        "raw words",
        1024,
        None,
    )
    .cleanup
}
#[tokio::test]
async fn real_spawn_captures_successful_stdout() {
    // A script that consumes stdin supports both macOS argv and Linux stdin.
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("cleanup");
    std::fs::write(
        &script,
        "#!/bin/sh\ncat >/dev/null\nprintf 'clean result\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let backend = ClaudeCliCleanup::new(script.to_string_lossy().into(), CleanupPolicy::default());
    assert_eq!(
        backend
            .clean(&request(), CancellationToken::new())
            .await
            .unwrap(),
        "clean result"
    );
}
#[tokio::test]
async fn real_spawn_errors_leave_fallback_policy_to_pipeline() {
    for program in ["/nonexistent/claude", "/usr/bin/false"] {
        let backend = ClaudeCliCleanup::new(program.into(), CleanupPolicy::default());
        assert!(backend
            .clean(&request(), CancellationToken::new())
            .await
            .is_err());
    }
}
