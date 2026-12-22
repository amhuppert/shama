//! Run the dictation API without the desktop app.
//!
//! ```text
//! cargo run --example serve -- [port] [history-directory]
//! ```
//!
//! Uses the real OpenAI and Claude backends, the saved API key, and the global
//! `voice.json`. It registers no hotkeys, opens no windows, and keeps history in
//! a temporary directory unless one is given, so it can run beside an installed
//! Shama while a client is being developed.

use std::path::PathBuf;
use std::sync::Arc;

use shama::backends::claude_cli::{ClaudeCliCleanup, CleanupPolicy};
use shama::backends::openai::{OpenAiTranscription, TranscriptionPolicy};
use shama::bootstrap::{self, OsExecProbe, OsKeychainReader, RegistrySnapshotResolver};
use shama::config::{AppConfig, ServeSettings};
use shama::dictation::FieldDictation;
use shama::domain::state::AppState;
use shama::history::store::{HistoryStore, NoopWipeNotifier};
use shama::projects::ProjectCatalog;
use shama::server::{self, BindOutcome, ServerState};
use shama::AppError;

#[tokio::main]
async fn main() -> shama::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter("info,shama=debug")
        .init();
    let mut args = std::env::args().skip(1);
    let port = match args.next() {
        Some(port) => port
            .parse()
            .map_err(|_| AppError::Config(format!("not a port: {port}")))?,
        None => 7881,
    };
    let temporary = tempfile::tempdir()?;
    let history = args
        .next()
        .map_or_else(|| temporary.path().to_path_buf(), PathBuf::from);
    let (store, _) = HistoryStore::open_at(
        history.join("history.sqlite"),
        history.join("history.sqlite-wal"),
        history.join("history.sqlite-shm"),
        Arc::new(NoopWipeNotifier),
    )
    .await?;

    let config = AppConfig::default();
    let claude = bootstrap::resolve_claude_path(&OsExecProbe, None);
    let env_key = std::env::var("OPENAI_API_KEY").ok();
    let key = bootstrap::resolve_api_key(&OsKeychainReader, env_key.clone(), true);
    let deps = bootstrap::evaluate_dependencies(&key, &claude, &config);
    println!("API key: {:?}, Claude: {:?}", key.source, claude.path);

    let dictation = FieldDictation {
        transcription: Arc::new(
            OpenAiTranscription::new(String::new(), TranscriptionPolicy::default())?
                .with_keychain(Arc::new(OsKeychainReader), env_key),
        ),
        cleanup: Arc::new(ClaudeCliCleanup::new(
            claude
                .path
                .map_or_else(|| "claude".into(), |p| p.to_string_lossy().into_owned()),
            CleanupPolicy::default(),
        )),
        snapshot_resolver: Arc::new(RegistrySnapshotResolver::new(
            RegistrySnapshotResolver::default_global_voice_json(),
            config.clone(),
            ProjectCatalog::default(),
        )),
        store,
        events: tokio::sync::broadcast::channel(16).0,
        transcription_cap_bytes: config.settings.prompt.transcription_cap_bytes,
    };
    let serve = ServeSettings {
        bind_port: port,
        verbose_logging: true,
        ..config.settings.serve
    };
    let (_state, state_rx) = tokio::sync::watch::channel(AppState {
        health: deps.health(),
        ..AppState::default()
    });
    match server::bind(&serve).await {
        BindOutcome::Bound(listener) => {
            println!("Listening on http://127.0.0.1:{port}");
            server::serve(listener, ServerState::new(dictation, state_rx, &serve))
                .await
                .map_err(AppError::Io)
        }
        BindOutcome::Failed(problem) => Err(AppError::Other(problem.message())),
    }
}
