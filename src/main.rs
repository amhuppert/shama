//! Shama bootstrap entry point (build-layer **L5**: wiring & integration).
//!
//! This binary is the single process the spec mandates (FR-G1.1): a Tokio
//! runtime hosting the [`StateActor`], the platform backends, the in-process
//! HTTP `serve` server, the registry-poll + repaint pumps, and the eframe/egui
//! UI on the main thread. There is no daemon/UI split and no internal IPC; the
//! only external surfaces are the single-instance Unix-domain socket (FR-G1.5)
//! and the optional localhost HTTP API (FR-G10).
//!
//! # Startup order (spec § 4.0.3 first-launch sequence)
//! 1. Init tracing + the platform credential store.
//! 2. **Single-instance gate (FR-G1.5)** — acquire the UDS *before* registering
//!    hotkeys, opening UI, or touching SQLite. A second launch sends a
//!    `FocusRequest` and exits 0 (printing the dev-loop `launchctl unload …`
//!    hint when the resident owner is the LaunchAgent).
//! 3. Resolve dependencies (§ 4.0.2): OpenAI key (Keychain / dev-env fallback),
//!    `claude` path (cached → `$PATH` → common locations), config parse status.
//! 4. DI-wire the store, backends (`Arc<dyn …>`), platform backends, and the
//!    [`StateActor`]; spawn the actor + supervisor + server + pumps.
//! 5. Hydrate `last_active_project_id` + `last_session_id` from `app_meta`.
//! 6. Run eframe on the main thread (tray, prewarmed indicator viewport, Setup
//!    gate when a hard blocker exists, § 4.0.3).
//!
//! # Shutdown (FR-G1.4)
//! SIGINT/SIGTERM and the tray "Quit" funnel a `Command::Quit`/`QuitConfirmed`
//! into the actor (cancel in-flight jobs, flush SQLite), the viewports are
//! dismissed, and the single-instance socket is unlinked by the
//! `SingleInstanceGuard` drop. The actor's panic is fatal (launchd restarts via
//! the `KeepAlive` plist policy, § 5.8); pipeline-task panics degrade to `Idle`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};

use shama::actor::supervisor::{SupervisedTask, SupervisionAction, SupervisionPolicy};
use shama::actor::{ActorBackends, ActorHandles, SnapshotResolver, StateActor};
use shama::backends::claude_cli::{ClaudeCliCleanup, CleanupPolicy};
use shama::backends::openai::{OpenAiTranscription, TranscriptionPolicy};
use shama::backends::{CleanupBackend, TranscriptionBackend};
use shama::bootstrap::{
    self, DependencyReport, OsExecProbe, OsKeychainReader, RegistrySnapshotResolver,
    APP_META_CLAUDE_PATH,
};
use shama::config::{AppConfig, AppPaths};
use shama::domain::commands::Command;
use shama::domain::events::UiEvent;
use shama::domain::ids::HotkeyId;
use shama::domain::state::{AppState, Health, Phase};
use shama::history::models::SessionStatus;
use shama::history::store::{HistoryStore, OpenOutcome, WipeNotifier};
use shama::platform::{
    Accelerator, HotkeyBackend, MainThreadCommand, MainThreadProxy, NoticeLevel,
    NotificationBackend,
};
use shama::server::{self, BindOutcome, ServerState};
use shama::ui;
use shama::Result;

/// Shared flag flipped when shutdown begins, so the eframe loop closes and the
/// background tasks stop. `Arc<AtomicBool>` rather than a channel because the
/// eframe `update` loop polls it each frame.
type ShutdownFlag = Arc<AtomicBool>;

fn main() -> Result<()> {
    // --- 1. Tracing ---
    init_tracing();

    let paths = AppPaths::resolve();
    // Create App Support / data / logs dirs before anything opens a file inside
    // them — SQLite & the TOML stores create files, not parent dirs (fresh-machine
    // startup blocker otherwise).
    if let Err(e) = paths.ensure_dirs() {
        tracing::error!(error = %e, data_dir = %paths.data_dir.display(), "failed to create application directories");
        return Err(shama::AppError::Io(e));
    }
    let config = AppConfig::load(&paths);

    // --- 2. Single-instance gate (FR-G1.5) — BEFORE hotkeys/UI/SQLite ---
    let socket = paths.instance_socket();
    let guard = match acquire_single_instance(&socket, &paths) {
        SingleInstanceResult::Owner(guard) => guard,
        SingleInstanceResult::AlreadyRunning => {
            // A second launch sent a FocusRequest and must exit 0 cleanly. The
            // dev-loop hint is printed by `acquire_single_instance`.
            return Ok(());
        }
        SingleInstanceResult::Error(e) => {
            // Could not bind and no live owner: surface and exit non-zero so the
            // launchd policy / developer notices, rather than running a second
            // resident process (FR-G1.5).
            tracing::error!(error = %e, "single-instance acquisition failed");
            return Err(e);
        }
    };

    // --- 3-6. Build the Tokio runtime, wire DI, spawn tasks, run eframe ---
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(shama::AppError::Io)?;

    // Construct everything that needs the runtime (store open, server bind,
    // task spawns) inside `block_on`, then hand the handles to eframe.
    let services = runtime.block_on(build_services(&paths, config.clone()))?;
    tracing::debug!("runtime services built; starting desktop UI");

    // Run the eframe UI on the **main thread** (required by AppKit). The Tokio
    // runtime keeps running on its worker threads; the UI drains the main-thread
    // proxy each frame so the platform backends (overlay/notify/sound/tray) work.
    run_eframe(runtime, services, guard)
}

// ===========================================================================
// Single-instance gate (FR-G1.5)
// ===========================================================================

/// Outcome of the single-instance acquisition, abstracted over the macOS/Unix
/// UDS impl so non-Unix builds still compile (they always "own").
enum SingleInstanceResult {
    Owner(InstanceGuard),
    AlreadyRunning,
    Error(shama::AppError),
}

/// Holds the live single-instance guard (Unix) so it is dropped — and the
/// socket unlinked (FR-G1.5) — at the end of `main`. The inner guard is held
/// purely for its `Drop` (RAII socket unlink), hence `dead_code`-allowed. On
/// non-Unix it is inert.
#[cfg(unix)]
#[allow(dead_code)]
struct InstanceGuard(shama::platform::single_instance::SingleInstanceGuard);
#[cfg(not(unix))]
struct InstanceGuard;

impl InstanceGuard {
    /// Drain the single-instance socket without blocking. A true result means a
    /// second launch asked this resident process to bring its controls forward.
    #[cfg(unix)]
    fn take_focus_request(&self) -> bool {
        let mut requested = false;
        while self.0.try_recv().is_some() {
            requested = true;
        }
        requested
    }

    #[cfg(unix)]
    fn set_focus_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        self.0.set_focus_waker(waker);
    }

    #[cfg(not(unix))]
    fn set_focus_waker(&self, _waker: impl Fn() + Send + Sync + 'static) {}

    #[cfg(not(unix))]
    fn take_focus_request(&self) -> bool {
        false
    }
}

#[cfg(unix)]
fn acquire_single_instance(socket: &std::path::Path, paths: &AppPaths) -> SingleInstanceResult {
    use shama::platform::single_instance::{SingleInstance, SingleInstanceOutcome};
    match SingleInstance::acquire(socket) {
        Ok(SingleInstanceOutcome::Owner(guard)) => {
            tracing::info!(socket = %socket.display(), "acquired single-instance socket");
            SingleInstanceResult::Owner(InstanceGuard(guard))
        }
        Ok(SingleInstanceOutcome::AlreadyRunning) => {
            #[cfg(target_os = "macos")]
            eprintln!(
                "{}",
                bootstrap::already_running_dev_message(&paths.launch_agent_plist())
            );
            #[cfg(not(target_os = "macos"))]
            {
                let _ = paths;
                eprintln!("Shama is already running; asked the existing window to open.");
            }
            SingleInstanceResult::AlreadyRunning
        }
        Err(e) => SingleInstanceResult::Error(e),
    }
}

#[cfg(not(unix))]
fn acquire_single_instance(_socket: &std::path::Path, _paths: &AppPaths) -> SingleInstanceResult {
    // No UDS single-instance on non-Unix in v1; always run.
    SingleInstanceResult::Owner(InstanceGuard)
}

// ===========================================================================
// DI wiring + task spawn (runs on the Tokio runtime)
// ===========================================================================

/// Everything the eframe UI needs to drive + observe the running app, built once
/// on the Tokio runtime and threaded into the UI (no global singletons —
/// CLAUDE.md DI).
struct Services {
    /// Command funnel — UI/tray/hotkeys send through this (the single seam).
    command_tx: mpsc::Sender<Command>,
    /// Latest published actor state (drives the indicator + tray + windows).
    state_rx: watch::Receiver<AppState>,
    /// Discrete UI events (toast triggers, refresh hints).
    event_tx: broadcast::Sender<UiEvent>,
    /// The main-thread command channel the eframe loop drains each frame (§ 5.5).
    main_thread_rx: mpsc::UnboundedReceiver<MainThreadCommand>,
    /// Resolved launch dependencies → Setup gate + initial tray health.
    deps: DependencyReport,
    /// Server bind diagnostic (FR-G10.8) for the Fix-deps surface, if any.
    bind_diagnostic: Option<server::BindDiagnostic>,
    /// Set when shutdown begins so background tasks + eframe stop.
    shutdown: ShutdownFlag,
    /// The store handle, used by the UI to load History/Correction rows and kept
    /// alive for the process lifetime (its bg thread flushes SQLite writes;
    /// dropped last on shutdown — FR-G1.4).
    store: HistoryStore,
    /// Notification backend (for shutdown-time / UI-side notices).
    notification: Arc<dyn NotificationBackend>,
    /// Parsed app config (retention label for History, etc.).
    config: AppConfig,
    /// Live registry projects (shared with the FR-G4.3 poll) so the tray radio
    /// list + History/Correction project chips resolve names without a round-trip.
    projects: Arc<RwLock<Vec<shama::projects::ValidProject>>>,
    /// A UI-side subscription to the hotkey broadcast so the eframe loop can open
    /// the History window on the ⌃⌥V chord (the chord also reaches the actor via
    /// the forwarder; this is a read-only observation, never a backend call).
    hotkey_ui_rx: broadcast::Receiver<shama::platform::HotkeyEvent>,
    /// Hotkey ids that failed initial registration (FR-G2.8) → Rebind red state.
    hotkey_conflicts: Vec<HotkeyId>,
    /// Actionable registration errors retained for the Setup dependency row.
    /// Keeping the backend's original message is important on Linux, where a
    /// Wayland/no-DISPLAY failure cannot be solved by choosing another chord.
    hotkey_failures: Vec<(HotkeyId, String)>,
    /// The resolved hotkey bindings applied at startup (from `hotkeys_json`), so
    /// the Setup → Rebind view shows real chords and a `ChordCaptured` rebind can
    /// re-serialize the full versioned envelope (FR-G2.1).
    hotkey_bindings: Vec<(HotkeyId, Option<Accelerator>)>,
    /// Directory holding the user-supplied feedback-cue `.mp3`s (§ 6 sound map).
    /// Threaded to the eframe shell so it can build the main-thread `NSSound`
    /// pool (`NSSound` is `!Send`, so the pool cannot live in a platform backend).
    #[cfg(target_os = "macos")]
    sounds_dir: std::path::PathBuf,
    /// The actor supervisor's `JoinHandle`, taken by `run_eframe` *before* the
    /// services move into the eframe closure, so the exit path can wait for the
    /// actor's §5.3 durable persistence to finish before dropping the runtime
    /// (dropping the runtime cancels in-flight async tasks — FR-G1.4/FR-G9.4).
    actor_done: Option<tokio::task::JoinHandle<()>>,
}

/// A [`WipeNotifier`] that routes the schema-wipe notice to the OS notification
/// backend (spec § 7 step 4.4 / § 16.2 case 3).
struct NotifyOnWipe {
    notification: Arc<dyn NotificationBackend>,
}

impl WipeNotifier for NotifyOnWipe {
    fn notify_history_reset(&self, from: Option<i64>, to: i64) {
        let body = match from {
            Some(f) => format!("History was reset (schema {f} → {to})."),
            None => format!("History was initialized (schema {to})."),
        };
        self.notification.notify(NoticeLevel::Info, "Shama", &body);
    }
}

async fn build_services(paths: &AppPaths, config: AppConfig) -> Result<Services> {
    let shutdown: ShutdownFlag = Arc::new(AtomicBool::new(false));

    // --- Main-thread proxy (§ 5.5): used by main-thread-pinned platform impls.
    let (proxy, main_thread_rx) = MainThreadProxy::new(
        Duration::from_millis(config.settings.main_thread_proxy.warn_after_ms),
        Duration::from_millis(config.settings.main_thread_proxy.hard_timeout_ms),
    );

    // --- Platform backends (macOS real impls; Noop fallbacks elsewhere). ---
    let mut platform = build_platform_backends(proxy.clone(), paths, &config);

    // --- HistoryStore (wipe notice → notification backend). ---
    let wipe_notifier: Arc<dyn WipeNotifier> = Arc::new(NotifyOnWipe {
        notification: platform.notification.clone(),
    });
    let (store, open_outcome) = HistoryStore::open_at(
        paths.history_sqlite(),
        paths.history_sqlite_wal(),
        paths.history_sqlite_shm(),
        wipe_notifier,
    )
    .await?;
    if let OpenOutcome::Wiped { from } = open_outcome {
        tracing::warn!(?from, "history.sqlite wiped on schema-version mismatch");
    }

    // --- Dependency resolution (§ 4.0.2). ---
    let cached_claude = store.get_meta(APP_META_CLAUDE_PATH).await.ok().flatten();
    let claude = bootstrap::resolve_claude_path(&OsExecProbe, cached_claude.as_deref());
    if let Some(p) = &claude.path {
        if !claude.from_cache {
            // Cache the freshly-probed path to short-circuit next launch (§4.0.2).
            let _ = store
                .set_meta(APP_META_CLAUDE_PATH, p.to_string_lossy().into_owned())
                .await;
        }
    }
    let allow_env = bootstrap::env_fallback_allowed(
        cfg!(debug_assertions),
        std::env::var(bootstrap::DEV_ENV_FALLBACK_VAR)
            .ok()
            .as_deref(),
    );
    let api_key = bootstrap::resolve_api_key(
        &OsKeychainReader,
        std::env::var("OPENAI_API_KEY").ok(),
        allow_env,
    );
    let deps = bootstrap::evaluate_dependencies(&api_key, &claude, &config);
    tracing::info!(
        api_key_source = ?deps.api_key_source,
        claude_available = deps.claude_available,
        severity = ?deps.severity(),
        "resolved launch dependencies"
    );

    // --- Transcription + cleanup backends (DI seam: Arc<dyn …>). ---
    let transcription: Arc<dyn TranscriptionBackend> =
        build_transcription_backend(&api_key, &config);
    let cleanup: Arc<dyn CleanupBackend> = build_cleanup_backend(&claude, &config);

    // --- Snapshot resolver wired to the live registry (§ 4.0.4, FR-G4). ---
    let (initial_projects, reg_warnings) = bootstrap::load_registry(&paths.registry_toml());
    for w in &reg_warnings {
        tracing::warn!(warning = %w, "registry.toml validation");
    }
    let projects = Arc::new(RwLock::new(initial_projects));
    let resolver: Arc<dyn SnapshotResolver> = Arc::new(RegistrySnapshotResolver::new(
        RegistrySnapshotResolver::default_global_voice_json(),
        config.clone(),
        projects.clone(),
    ));

    let backends = ActorBackends {
        transcription,
        cleanup,
        clipboard: platform.clipboard.clone(),
        notification: platform.notification.clone(),
        feedback: platform.feedback_sound.clone(),
        snapshot_resolver: resolver,
        // Live cpal capture (spec § 5.7). A denied/absent mic surfaces as an
        // `open()` Err at record time → the actor notifies + returns to Idle.
        audio_capture: Some(Arc::new(shama::audio::capture::CpalCapture)),
    };

    // --- Hydrate AppState from app_meta (§ 7). ---
    let last_active = store.last_active_project_id().await.ok().flatten();
    let last_session = store.last_session_id().await.ok().flatten();
    let active_project_name = last_active.as_ref().and_then(|id| {
        projects
            .read()
            .ok()
            .and_then(|ps| ps.iter().find(|p| &p.id == id).map(|p| p.name.clone()))
    });
    let initial_state = AppState {
        phase: Phase::Idle,
        active_project_id: last_active,
        active_project_name,
        last_session_id: last_session,
        mode: shama::domain::ids::Mode::Clipboard,
        elapsed_ms: 0,
        cancel_available: false,
        health: deps.health(),
    };

    // --- Construct + spawn the StateActor (L3). ---
    let (actor, handles) = StateActor::new(backends, store.clone(), config.clone(), initial_state);
    let ActorHandles {
        command_tx,
        state_rx,
        event_tx,
    } = handles;

    // Supervisor: the actor task is fatal-on-panic (§ 5.8). We watch its
    // JoinHandle and, on a panic, flush + exit non-zero so launchd restarts.
    let actor_handle = tokio::spawn(actor.run());
    let actor_done = spawn_actor_supervisor(actor_handle, shutdown.clone());

    // OS termination requests use the same durable actor shutdown path as the
    // tray Quit action. This keeps SIGINT/SIGTERM from racing SQLite persistence.
    spawn_signal_shutdown(command_tx.clone(), shutdown.clone());

    // --- Load + apply persisted hotkey bindings (FR-G2.1) and forward → Command.
    // The versioned `app_meta.hotkeys_json` envelope is the source of truth; a
    // missing/unknown version → restore defaults + notify (the parse layer flags
    // `reset`), and we persist the restored defaults so the next launch is clean.
    let parsed_hotkeys = store.hotkeys().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to read hotkeys_json; using defaults");
        shama::history::hotkeys::ParsedHotkeys::defaults()
    });
    if parsed_hotkeys.reset {
        platform.notification.notify(
            NoticeLevel::Info,
            "Shama",
            "Your hotkey configuration was reset because it was saved by an incompatible version.",
        );
        let _ = store.set_hotkeys(&parsed_hotkeys.bindings).await;
    }
    let hotkey_bindings = parsed_hotkeys.bindings.clone();
    let mut hotkey_failures = apply_hotkeys(&mut platform.hotkey, &hotkey_bindings);
    // Bindings that failed to parse from the envelope also show as Rebind entries.
    for id in &parsed_hotkeys.parse_failures {
        if !hotkey_failures.iter().any(|(failed_id, _)| failed_id == id) {
            hotkey_failures.push((
                *id,
                "saved shortcut could not be parsed; record a new chord".into(),
            ));
        }
    }
    let hotkey_conflicts = hotkey_failures
        .iter()
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    spawn_hotkey_forwarder(
        platform.hotkey.events(),
        command_tx.clone(),
        state_rx.clone(),
        shutdown.clone(),
    );
    // A second subscription the eframe loop drains to open the History window on
    // the ⌃⌥V chord (FR-G6.2). Read-only: the chord still reaches the actor via
    // the forwarder above; here the UI only learns it should open a window.
    let hotkey_ui_rx = platform.hotkey.events();

    // --- HTTP serve server (FR-G10), if enabled. ---
    let bind_diagnostic = spawn_server(
        &config,
        command_tx.clone(),
        state_rx.clone(),
        platform.notification.clone(),
    )
    .await;

    // --- Registry mtime poll every `registry.poll_interval_ms` (FR-G4.3). ---
    spawn_registry_poll(
        paths.registry_toml(),
        projects.clone(),
        command_tx.clone(),
        state_rx.clone(),
        Duration::from_millis(config.settings.registry.poll_interval_ms),
        shutdown.clone(),
    );

    // Keep the hotkey backend alive for the process lifetime (its listener
    // thread feeds the broadcast channels) behind a `Mutex` so the Setup → Rebind
    // view can re-`register` a chord (FR-G2.6) without a global singleton. There
    // is exactly one app instance, so the `OnceLock` handoff below is a one-shot
    // wiring, not a shared-mutable-state antipattern.
    let hotkey: Arc<std::sync::Mutex<Box<dyn HotkeyBackend>>> =
        Arc::new(std::sync::Mutex::new(platform.hotkey));
    // Keep the other Arc backends alive via the actor; `overlay`/`auto_insert`/
    // `launch_agent` are reachable from the UI through a separate handle below.
    let notification = platform.notification.clone();
    PLATFORM_FOR_UI
        .set(PlatformForUi {
            launch_agent: platform.launch_agent.clone(),
            clipboard: platform.clipboard.clone(),
            hotkey,
            keychain_writer: Arc::new(bootstrap::OsKeychainWriter),
        })
        .ok();

    Ok(Services {
        command_tx,
        state_rx,
        event_tx,
        main_thread_rx,
        deps,
        bind_diagnostic,
        shutdown,
        store,
        notification,
        config,
        projects,
        hotkey_ui_rx,
        hotkey_conflicts,
        hotkey_failures,
        hotkey_bindings,
        #[cfg(target_os = "macos")]
        sounds_dir: paths.sounds_dir(),
        actor_done: Some(actor_done),
    })
}

/// UI-reachable platform handles that the eframe shell needs but the actor does
/// not. Stored in a `OnceLock` because the eframe `App` is constructed on the
/// main thread after `build_services`; this avoids threading them through the
/// runtime boundary. There is exactly one app instance, so this is not a shared
/// mutable singleton in the DI-antipattern sense — it is a one-shot handoff.
struct PlatformForUi {
    launch_agent: Arc<dyn shama::platform::LaunchAgentBackend>,
    /// Clipboard backend so the History window's Copy action works (handoff §10).
    clipboard: Arc<dyn shama::platform::ClipboardBackend>,
    /// The live hotkey backend behind a `Mutex` so the Rebind view can
    /// re-register a chord (FR-G2.6). Also keeps the backend (and its listener
    /// thread) alive for the process lifetime.
    hotkey: Arc<std::sync::Mutex<Box<dyn HotkeyBackend>>>,
    /// Keychain writer for the Setup "OpenAI API key" entry (§4.0.2). A DI seam
    /// (a fake is used in tests) so the row write stays behind a trait.
    keychain_writer: Arc<dyn shama::bootstrap::KeychainWriter>,
}
static PLATFORM_FOR_UI: std::sync::OnceLock<PlatformForUi> = std::sync::OnceLock::new();

/// Build the platform backend set (`cfg`-selected per supported desktop).
fn build_platform_backends(
    proxy: MainThreadProxy,
    paths: &AppPaths,
    config: &AppConfig,
) -> shama::platform::fallback::PlatformBackends {
    #[cfg(target_os = "macos")]
    {
        shama::platform::macos::build_backends(proxy, paths, config)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (proxy, paths, config);
        shama::platform::linux::build_backends()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (proxy, paths, config);
        shama::platform::fallback::build_backends()
    }
}

/// Build the transcription backend. With a key → real OpenAI client; without
/// one (hard blocker) → a stub backend that always errors (recording is gated
/// behind the Setup blocker, so this only runs if the user bypasses it).
fn build_transcription_backend(
    api_key: &bootstrap::ResolvedApiKey,
    config: &AppConfig,
) -> Arc<dyn TranscriptionBackend> {
    let policy = TranscriptionPolicy {
        connect_timeout: Duration::from_millis(config.settings.transcription.connect_timeout_ms),
        total_timeout: Duration::from_millis(config.settings.transcription.total_timeout_ms),
        retry_attempts: config.settings.transcription.retry_attempts,
        retry_backoff: Duration::from_millis(config.settings.transcription.retry_backoff_ms),
    };
    match &api_key.key {
        Some(key) => match OpenAiTranscription::new(key.clone(), policy) {
            Ok(b) => Arc::new(b),
            Err(e) => {
                tracing::error!(error = %e, "OpenAI client build failed; transcription disabled");
                Arc::new(MissingKeyTranscriber)
            }
        },
        None => Arc::new(MissingKeyTranscriber),
    }
}

/// Build the cleanup backend. With a resolved `claude` → the real CLI backend;
/// without one (degraded) → a stub that returns `Fallback` so normal recording
/// still produces raw transcript output (`status = cleanup_fallback`, § 4.0.2).
fn build_cleanup_backend(
    claude: &bootstrap::ResolvedClaude,
    config: &AppConfig,
) -> Arc<dyn CleanupBackend> {
    let policy = CleanupPolicy {
        timeout: Duration::from_millis(config.settings.cleanup.timeout_ms),
        sigkill_after: Duration::from_millis(config.settings.cleanup.sigkill_after_ms),
        argv_max_bytes: config.settings.prompt.cleanup_argv_cap_bytes,
    };
    match &claude.path {
        Some(p) => Arc::new(ClaudeCliCleanup::new(
            p.to_string_lossy().into_owned(),
            policy,
        )),
        None => Arc::new(MissingClaudeCleanup),
    }
}

// ---------------------------------------------------------------------------
// Degraded/blocked backend stubs (compile + behave, no panics).
// ---------------------------------------------------------------------------

/// Transcription backend used when no API key is configured (hard blocker).
/// Always errors; recording is gated behind the Setup blocker so this is only
/// reachable if the user bypasses Setup.
struct MissingKeyTranscriber;
#[async_trait::async_trait]
impl TranscriptionBackend for MissingKeyTranscriber {
    async fn transcribe(
        &self,
        _audio: shama::backends::AudioBytes,
        _ctx: &shama::backends::TranscriptionContext<'_>,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<shama::backends::RawTranscript> {
        Err(shama::AppError::Transcription(
            "OpenAI API key not configured (open Setup to add it)".into(),
        ))
    }
}

/// Cleanup backend used when `claude` is unavailable (degraded). Returns a
/// `Fallback` carrying the raw transcript so normal recording still works and
/// the session is written `status = cleanup_fallback` (§ 4.0.2).
struct MissingClaudeCleanup;
#[async_trait::async_trait]
impl CleanupBackend for MissingClaudeCleanup {
    async fn clean(
        &self,
        input: shama::backends::CleanupInput<'_>,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<shama::backends::CleanupOutcome> {
        // Correction flows (refinement_instructions set) cannot run without
        // claude → Failed; normal cleanup → Fallback preserving the raw text.
        if input.refinement_instructions.is_some() {
            Ok(shama::backends::CleanupOutcome::Failed {
                error: "claude binary not found (cleanup unavailable)".into(),
            })
        } else {
            Ok(shama::backends::CleanupOutcome::Fallback {
                text: input.raw_transcript.to_string(),
                error: "claude binary not found (cleanup unavailable)".into(),
            })
        }
    }
}

// ===========================================================================
// Supervisor (§ 5.8): the actor task is fatal-on-panic.
// ===========================================================================

/// Watch the state-actor `JoinHandle`. A panic (JoinError) is fatal: flush
/// SQLite (handled by the store's bg thread on process exit) and exit non-zero
/// so launchd restarts (`KeepAlive { Crashed, SuccessfulExit=false }`, § 5.8).
/// A clean exit is the normal shutdown path (the run loop returned), so we just
/// flip the shutdown flag for the eframe loop. Returns the supervisor task's
/// handle: it completes when the actor has fully wound down, so the exit path
/// can await it before tearing the runtime down.
fn spawn_actor_supervisor(
    actor_handle: tokio::task::JoinHandle<()>,
    shutdown: ShutdownFlag,
) -> tokio::task::JoinHandle<()> {
    let policy = SupervisionPolicy;
    tokio::spawn(async move {
        let join = actor_handle.await;
        let panicked = join.is_err();
        match policy.on_task_exit(SupervisedTask::StateActor, panicked) {
            SupervisionAction::FatalExit { component } => {
                tracing::error!(
                    component,
                    "state actor panicked; exiting for launchd restart"
                );
                // Give tracing a beat to flush, then hard-exit non-zero.
                std::process::exit(70); // EX_SOFTWARE
            }
            _ => {
                // Clean actor exit → normal shutdown; tell the UI to close.
                tracing::info!("state actor loop ended; shutting down");
                shutdown.store(true, Ordering::SeqCst);
            }
        }
    })
}

/// Forward process termination signals through the actor's normal quit path.
#[cfg(unix)]
fn spawn_signal_shutdown(command_tx: mpsc::Sender<Command>, shutdown: ShutdownFlag) {
    tokio::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};

        let mut interrupt = match signal(SignalKind::interrupt()) {
            Ok(signal) => signal,
            Err(error) => {
                tracing::warn!(%error, "failed to install SIGINT handler");
                return;
            }
        };
        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(error) => {
                tracing::warn!(%error, "failed to install SIGTERM handler");
                return;
            }
        };

        tokio::select! {
            _ = interrupt.recv() => tracing::info!("received SIGINT; shutting down"),
            _ = terminate.recv() => tracing::info!("received SIGTERM; shutting down"),
        }

        if command_tx.send(Command::QuitConfirmed).await.is_err() {
            // The actor has already gone away; make sure the UI still exits.
            shutdown.store(true, Ordering::SeqCst);
        }
    });
}

#[cfg(not(unix))]
fn spawn_signal_shutdown(command_tx: mpsc::Sender<Command>, shutdown: ShutdownFlag) {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok()
            && command_tx.send(Command::QuitConfirmed).await.is_err()
        {
            shutdown.store(true, Ordering::SeqCst);
        }
    });
}

// ===========================================================================
// Hotkeys (FR-G2.1) → Command forwarding.
// ===========================================================================

/// Register the resolved accelerators from the persisted `hotkeys_json` envelope
/// (FR-G2.1). A `None` binding is a cleared/unbound hotkey (tray-only); a
/// registration failure is non-fatal (FR-G2.8): it is logged and the chord is
/// inactive until the user rebinds in Setup. Returns each failed id together
/// with the backend's actionable message; the caller derives the red Rebind
/// state from the ids and retains the messages for the dependency view.
fn apply_hotkeys(
    hotkey: &mut Box<dyn HotkeyBackend>,
    bindings: &[(HotkeyId, Option<Accelerator>)],
) -> Vec<(HotkeyId, String)> {
    let mut failures = Vec::new();
    for (id, accel) in bindings {
        let Some(accel) = accel else {
            continue; // cleared/unbound (FR-G2.1) — reachable via tray only.
        };
        match hotkey.register(*id, accel.clone()) {
            Ok(()) => tracing::info!(?id, chord = %accel.code, "hotkey registered"),
            Err(e) => {
                tracing::warn!(?id, error = %e, "hotkey registration failed (rebind in Setup)");
                failures.push((*id, e.to_string()));
            }
        }
    }
    failures
}

/// Forward [`HotkeyEvent`]s to the actor as [`Command`]s. FR-G2.1 chords are
/// press-to-toggle, so the record/shell chords must resolve to start-vs-stop
/// from the **current phase** (read from the `watch` channel): pressing the
/// record chord while `Recording` sends `StopRecording`; pressing it while in
/// `CorrectingRecordingInstr`/`CorrectingAwaitingInstructions` drives the
/// dictation sub-recording (FR-G7.5). Other phases let the actor apply its own
/// ignore semantics (§ 5.3). Runs until the channel closes or shutdown.
fn spawn_hotkey_forwarder(
    mut events: broadcast::Receiver<shama::platform::HotkeyEvent>,
    command_tx: mpsc::Sender<Command>,
    state_rx: watch::Receiver<AppState>,
    shutdown: ShutdownFlag,
) {
    tokio::spawn(async move {
        loop {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            match events.recv().await {
                Ok(ev) => {
                    let phase = state_rx.borrow().phase.clone();
                    if let Some(cmd) = hotkey_to_command(ev.id, &phase) {
                        if command_tx.send(cmd).await.is_err() {
                            break; // actor gone
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// Resolve a hotkey id + current phase to a [`Command`] (FR-G2.1 press-to-
/// toggle). Pure → unit-tested for every (id, phase) toggle edge.
fn hotkey_to_command(id: HotkeyId, phase: &Phase) -> Option<Command> {
    use shama::domain::ids::Mode;
    match id {
        // Record chords toggle. The same record chord also drives the dictated-
        // instruction sub-recording while a correction window is open (FR-G7.5).
        HotkeyId::RecordClipboard | HotkeyId::RecordShell => {
            let mode = if matches!(id, HotkeyId::RecordShell) {
                Mode::Shell
            } else {
                Mode::Clipboard
            };
            match phase {
                Phase::Idle => Some(Command::StartRecording(mode)),
                Phase::Recording => Some(Command::StopRecording),
                Phase::CorrectingAwaitingInstructions => Some(Command::StartDictateInstructions),
                Phase::CorrectingRecordingInstr => Some(Command::StopDictateInstructions),
                // Any other busy phase: let the actor post the ignore notice.
                _ => Some(Command::StartRecording(mode)),
            }
        }
        HotkeyId::CorrectLast => Some(Command::CorrectLast),
        HotkeyId::OpenHistory => Some(Command::OpenHistory),
    }
}

// ===========================================================================
// HTTP serve server (FR-G10).
// ===========================================================================

/// Bind + spawn the in-process server when `serve.enabled`. Returns the bind
/// diagnostic (FR-G10.8 / FR-G10.4.a) for the Fix-deps surface; a bind failure
/// never crashes the app and never stops the hotkeys.
///
/// FR-G10.4.a: when the bind **succeeds** on a non-loopback address the bind is
/// kept (never rejected), but we (1) `tracing::warn!` naming the configured
/// address, (2) post a startup notification explaining the implication, and (3)
/// return the persistent [`server::BindDiagnostic::ExposedBeyondLoopback`] so the
/// Fix-dependencies panel + tray badge render the warning.
async fn spawn_server(
    config: &AppConfig,
    command_tx: mpsc::Sender<Command>,
    state_rx: watch::Receiver<AppState>,
    notification: Arc<dyn NotificationBackend>,
) -> Option<server::BindDiagnostic> {
    match server::bind(&config.settings.serve).await {
        BindOutcome::Bound(listener) => {
            let st = ServerState::new(command_tx, state_rx, &config.settings.serve);
            let addr = listener.local_addr().ok();
            tokio::spawn(async move {
                if let Err(e) = server::serve(listener, st).await {
                    tracing::error!(error = %e, "serve server exited with error");
                }
            });
            tracing::info!(?addr, "serve server listening");
            // FR-G10.4.a non-loopback warning (bind kept; warn + notify + surface).
            if let Some(diag) = server::loopback_warning(&config.settings.serve) {
                tracing::warn!(
                    bind_address = %config.settings.serve.bind_address,
                    "serve.bind_address is not loopback — HTTP server exposed beyond loopback"
                );
                notification.notify(
                    NoticeLevel::Warn,
                    "Shama",
                    server::EXPOSED_BEYOND_LOOPBACK_NOTICE,
                );
                Some(diag)
            } else {
                None
            }
        }
        BindOutcome::Failed(diag) => {
            tracing::warn!(diagnostic = %diag.message(), "serve server not started");
            Some(diag)
        }
    }
}

// ===========================================================================
// Registry poll (FR-G4.3): mtime-driven reload every 5 s while idle.
// ===========================================================================

/// Poll `registry.toml` mtime every `interval`; on change, reload + validate
/// and swap the shared `projects` list (visible to the resolver + tray). The
/// resolver reads the new list lazily, so a mid-flight job is unaffected
/// (§ 5.4). FR-G4.7: if the active project was **removed** from the registry,
/// clear it via the actor (which emits `ActiveProjectChanged`); otherwise
/// re-send the same active id so the tray/indicator re-resolve the (possibly
/// renamed) display name without clobbering the selection.
fn spawn_registry_poll(
    registry_path: std::path::PathBuf,
    projects: Arc<RwLock<Vec<shama::projects::ValidProject>>>,
    command_tx: mpsc::Sender<Command>,
    state_rx: watch::Receiver<AppState>,
    interval: Duration,
    shutdown: ShutdownFlag,
) {
    tokio::spawn(async move {
        let mut last_mtime = bootstrap::file_mtime_ms(&registry_path);
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            let current = bootstrap::file_mtime_ms(&registry_path);
            if current == last_mtime {
                continue;
            }
            last_mtime = current;
            let (new_projects, warnings) = bootstrap::load_registry(&registry_path);
            for w in &warnings {
                tracing::warn!(warning = %w, "registry.toml reload validation");
            }
            let active = state_rx.borrow().active_project_id.clone();
            let active_still_present = match &active {
                Some(id) => new_projects.iter().any(|p| &p.id == id),
                None => true,
            };
            if let Ok(mut guard) = projects.write() {
                *guard = new_projects;
            }
            // Refresh project-dependent surfaces. Only `SetActiveProject` when
            // there is something meaningful to do: clear a removed active
            // project (FR-G4.7), or re-resolve the name of a still-present one.
            match (&active, active_still_present) {
                (Some(_), false) => {
                    let _ = command_tx.try_send(Command::SetActiveProject(None));
                }
                (Some(id), true) => {
                    let _ = command_tx.try_send(Command::SetActiveProject(Some(id.clone())));
                }
                (None, _) => { /* no active project; the swap is enough */ }
            }
        }
    });
}

// ===========================================================================
// eframe UI shell (main thread).
// ===========================================================================

/// Run the eframe event loop. The Tokio runtime is moved in so it lives as long
/// as the UI; the single-instance `guard` is held to keep the socket bound and
/// unlink it on drop (FR-G1.4/FR-G1.5).
/// Title set on the indicator's deferred viewport. macOS specialization
/// (FR-G3.3) locates the live `NSWindow` by matching this exact title in
/// `NSApp.windows` — a deterministic, app-controlled key (not size/order
/// guessing), since eframe 0.34 doesn't surface a deferred viewport's handle.
const INDICATOR_WINDOW_TITLE: &str = "Shama Indicator";

/// Title set on the result-toast deferred viewport. Like the indicator, the
/// macOS overlay specialization locates this `NSWindow` by exact title to raise
/// it to status-bar level and anchor it top-center (FR-G3.5). Must be unique
/// (NOT the root "Shama") so the enumeration can't grab the wrong window.
const TOAST_WINDOW_TITLE: &str = "Shama Toast";

/// Gap (points) between the menu-bar / notch safe-area baseline and the top edge
/// of the indicator/toast overlay (handoff §07/§08: the pill + toast sit just
/// below the notch — the prototype anchors both at `top: 34px`, i.e. ~8px under
/// the 26px simulated notch).
#[cfg(target_os = "macos")]
const OVERLAY_TOP_GAP: f64 = 8.0;

/// Top-left position (egui/winit points) at which to **create** an overlay of
/// `win_width` so it is born top-center on the **focused** display — the one with
/// keyboard focus (`NSScreen.mainScreen`), i.e. wherever the user is working in a
/// multi-monitor setup — just below that display's menu bar / notch. Set on the
/// deferred `ViewportBuilder` so the window is born at its anchor and is never
/// visible at eframe's default (centered) placement.
///
/// This is the **single** positioning authority (we never move the window after
/// creation). Coordinate spaces: winit's `with_position` is an absolute top-left
/// point whose origin is the **primary** display's top-left (verified 1:1
/// on-device, y-down). `NSScreen` reports geometry in AppKit's global *bottom-left*
/// space pivoted on the primary's height, so a point converts as
/// `winit_y = primary_height − appkit_y`; `x` is shared (rightward from the
/// primary's left edge), so monitors left of / above the built-in have negative
/// coordinates and must **not** be clamped. We center on the focused screen's
/// width and drop the top edge `OVERLAY_TOP_GAP` below its `visibleFrame` top —
/// `visibleFrame` already excludes that screen's menu bar and (on notched
/// displays) the notch safe area, so this is notch-correct (FR-G3.5) without
/// extra inset math. Falls back to the primary screen, then to `None` (eframe's
/// placement) off macOS / when no screen is available.
#[cfg(target_os = "macos")]
fn focused_overlay_position(win_width: f64) -> Option<egui::Pos2> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    let mtm = MainThreadMarker::new()?;
    // The primary (menu-bar) display defines winit's origin; its height is the
    // pivot for the AppKit(bottom-left) ↔ winit(top-left) vertical flip.
    let primary_h = NSScreen::screens(mtm).firstObject()?.frame().size.height;
    // The display the user is working on (keyboard focus), else the primary.
    let screen = NSScreen::mainScreen(mtm).or_else(|| NSScreen::screens(mtm).firstObject())?;
    let frame = screen.frame();
    let visible = screen.visibleFrame();
    // Horizontal centre on the focused screen (x needs no flip).
    let x = frame.origin.x + (frame.size.width - win_width) / 2.0;
    // `visibleFrame`'s top edge in AppKit, flipped into winit's top-left space,
    // plus the gap. NOT clamped — secondary displays can be at negative coords.
    let visible_top_appkit = visible.origin.y + visible.size.height;
    let y = primary_h - visible_top_appkit + OVERLAY_TOP_GAP;
    Some(egui::Pos2::new(x as f32, y as f32))
}

#[cfg(not(target_os = "macos"))]
fn focused_overlay_position(_win_width: f64) -> Option<egui::Pos2> {
    None
}

fn run_eframe(
    runtime: tokio::runtime::Runtime,
    mut services: Services,
    guard: InstanceGuard,
) -> Result<()> {
    tracing::debug!("entering eframe native event loop");
    // Taken out before `services` moves into the eframe closure: the exit path
    // below awaits it so the actor finishes its durable persistence first.
    let actor_done = services.actor_done.take();
    let instance_guard = Arc::new(std::sync::Mutex::new(guard));
    let instance_guard_for_creator = instance_guard.clone();
    let viewport = egui::ViewportBuilder::default()
        // The root window is the Setup/Fix-deps surface; it is small and only
        // shown when needed (the app is tray-first). NB: eframe 0.34 ignores
        // `with_visible` on the root window — it force-creates it hidden and
        // re-shows it after the first painted frame — so we don't set it here.
        // Actual show/hide is driven each frame by `RootWindowVisibility` in
        // `logic`, which is seeded to cancel that force-show on a no-Setup launch.
        .with_title("Shama")
        // Request a transparent ROOT window. The Setup panel fills it with an
        // opaque surface so this never shows the desktop through it — but with
        // the glow backend the shared GL framebuffer's alpha channel is derived
        // from the ROOT viewport's `transparent` flag
        // (glow_integration.rs: `ConfigTemplateBuilder::with_transparency(
        // native_options.viewport.transparent)`). Without it the GL config has
        // no alpha, so the deferred indicator/toast child viewports — which DO
        // request transparency — hit "Cannot create transparent window" and
        // composite their rounded chips against black (the reported black box
        // behind the "copied to clipboard" toast). `clear_color` already returns
        // a fully-transparent value in anticipation of this.
        .with_transparent(true)
        .with_inner_size([ui::setup::WIDTH, 600.0]);

    let mut native_options = eframe::NativeOptions {
        viewport,
        // The app is a resident tray app; it must not quit when the last window
        // closes (FR-G1.3). egui keeps running for the indicator viewport + tray.
        ..Default::default()
    };

    // This X11 session's GLX implementation can block indefinitely while
    // enumerating framebuffer configurations. Linux uses wgpu's EGL/OpenGL ES
    // backend instead, which also preserves the transparent surfaces used by
    // the indicator and toast. macOS keeps the established Glow renderer.
    #[cfg(target_os = "linux")]
    {
        native_options.renderer = eframe::Renderer::Wgpu;
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) =
            &mut native_options.wgpu_options.wgpu_setup
        {
            setup.instance_descriptor.backends = eframe::wgpu::Backends::GL;
        }
    }
    #[cfg(target_os = "macos")]
    {
        native_options.renderer = eframe::Renderer::Glow;
    }

    let shutdown_for_creator = services.shutdown.clone();
    // Enter the Tokio runtime for the lifetime of the (blocking) eframe loop so
    // the UI thread can `tokio::spawn` (the repaint pump) and `try_send` on the
    // actor's tokio channels without a "no reactor running" panic (§ 5.5/5.6).
    let _enter = runtime.enter();
    let result = eframe::run_native(
        "Shama",
        native_options,
        Box::new(move |cc| {
            tracing::debug!("eframe app creator invoked");
            ui::theme::install_theme(&cc.egui_ctx);
            // FR-G1.3: pure menu-bar app — no Dock icon (macOS, main thread).
            #[cfg(target_os = "macos")]
            set_accessory_activation_policy();
            Ok(
                Box::new(ShamaApp::new(cc, services, instance_guard_for_creator))
                    as Box<dyn eframe::App>,
            )
        }),
    );
    drop(_enter);

    // eframe returned: shutdown. Signal background tasks, drive a clean actor
    // shutdown, then drop the runtime (joins workers) and the guard (unlinks the
    // socket, FR-G1.5).
    shutdown_for_creator.store(true, Ordering::SeqCst);
    // Wait (bounded) for the actor to finish its §5.3 durable persistence —
    // `on_exit` sent `QuitConfirmed`, but dropping the runtime would *cancel*
    // the actor task at its next await, racing the cancelled/cleanup_fallback
    // row write (FR-G1.4/FR-G9.4). The bound covers a worst-case main-thread
    // proxy hard-timeout (2 s) with margin; on timeout we proceed regardless.
    if let Some(done) = actor_done {
        let waited = runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), done).await
        });
        if waited.is_err() {
            tracing::warn!("actor did not wind down within 5s of exit; proceeding");
        }
    }
    drop(instance_guard);
    // Drop the runtime last so in-flight flushes complete (FR-G1.4).
    drop(runtime);

    result.map_err(|e| shama::AppError::Other(format!("eframe exited: {e}")))
}

/// AppIndicator only becomes a usable control surface when the desktop session
/// owns the StatusNotifier watcher name. GNOME without an AppIndicator extension
/// commonly initializes GTK and constructs an indicator successfully while
/// displaying nothing, so a build-only check is not sufficient.
#[cfg(target_os = "linux")]
fn linux_status_notifier_host_available() -> bool {
    let connection = match dbus::blocking::Connection::new_session() {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(%error, "cannot connect to the session bus; Linux tray unavailable");
            return false;
        }
    };
    let proxy = connection.with_proxy(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        Duration::from_millis(500),
    );
    let result: std::result::Result<(bool,), dbus::Error> = proxy.method_call(
        "org.freedesktop.DBus",
        "NameHasOwner",
        ("org.kde.StatusNotifierWatcher",),
    );
    match result {
        Ok((available,)) => available,
        Err(error) => {
            tracing::warn!(%error, "cannot query the StatusNotifier watcher; Linux tray unavailable");
            false
        }
    }
}

/// Human-readable retention label for the History footer (handoff §10), derived
/// from `preferences.toml` `[retention]`.
fn retention_label(config: &AppConfig) -> String {
    use shama::config::RetentionMode;
    let r = &config.preferences.retention;
    match r.mode {
        RetentionMode::Forever => "forever".to_string(),
        RetentionMode::Age => match r.max_age_days {
            Some(d) => format!("{d} days"),
            None => "by age".to_string(),
        },
        RetentionMode::Count => match r.max_sessions {
            Some(n) => format!("last {n}"),
            None => "by count".to_string(),
        },
    }
}

/// Intents the deferred History/Correction viewport closures send back to the
/// app loop (they cannot mutate `&mut self`). Drained each tick in `logic`.
enum UiIntent {
    /// Close the History window (× / Esc / Close button).
    CloseHistory,
    /// A History row newly expanded → load its revision chain.
    LoadSessionDetail(i64),
    /// Re-load the History list (after delete/clear).
    ReloadHistory,
    /// Close the Correction window (× / Esc) → cancel the flow.
    CloseCorrection,
    /// Quit-confirmation dialog: accepted (cancel in-flight work durably, quit).
    QuitConfirm,
    /// Quit-confirmation dialog: declined (keep working, nothing cancelled).
    QuitDismiss,
}

/// Shared, async-loaded data the eframe loop reads each frame but which is
/// populated off-thread (store queries can't run on the main thread). Each field
/// is behind its own lock so a background load never blocks painting.
#[derive(Default)]
struct SharedUiData {
    /// Loaded History rows (newest-first), projected to the pure view-model.
    history_rows: std::sync::Mutex<Vec<ui::history::HistoryRowVm>>,
    /// The Correction window's target (base session + latest revision text).
    correction_target: std::sync::Mutex<Option<ui::correction::CorrectionTarget>>,
}

/// Whether the root (Setup/Fix-deps) window should be OS-visible this frame.
///
/// Shama is tray-first (spec §1 / FR-G1.3): it runs in the menu bar with no
/// window and surfaces visible UI only in response to global hotkeys. The root
/// window exists solely for the Setup surface — shown when the user opened it
/// (`setup_open`, via the tray "Setup" / `Command::OpenSetup`) or a hard blocker
/// forces `Health::Setup` (first-run gate). In every other state (Ok / Degraded /
/// Conflict idle) the root window stays hidden.
fn want_root_window_visible(setup_open: bool, health: Health) -> bool {
    setup_open || health == Health::Setup
}

/// Tracks the root window's OS visibility so `logic` only sends a
/// [`egui::ViewportCommand::Visible`] on an actual show/hide edge.
///
/// The tracker starts at `visible: true` — **not** `false` — on purpose. eframe
/// 0.34 ignores the `with_visible(false)` builder flag for the root window
/// (`glow_integration` forces it hidden to avoid a startup white-flash) and then
/// unconditionally re-shows it after the first painted frame (`epi_integration`
/// `post_rendering` → `window.set_visible(true)`). So from the app's perspective
/// the root window *will* be on screen by the time the first reconcile runs;
/// seeding the tracker at `true` makes that first reconcile emit an explicit
/// `Visible(false)` whenever the Setup surface isn't wanted. Without this, a
/// no-Setup launch leaves eframe's force-shown window stranded on screen (the
/// empty "Running in the menu bar…" idle window the user reported).
struct RootWindowVisibility {
    /// Last visibility we drove the OS window to (seeded `true`; see above).
    visible: bool,
}

impl RootWindowVisibility {
    fn new() -> Self {
        Self { visible: true }
    }

    /// Reconcile desired visibility against the last-known OS state. Returns
    /// `Some(target)` when the caller must send `ViewportCommand::Visible(target)`,
    /// or `None` when the window is already in the desired state.
    fn reconcile(&mut self, want_visible: bool) -> Option<bool> {
        if want_visible == self.visible {
            None
        } else {
            self.visible = want_visible;
            Some(want_visible)
        }
    }
}

/// The eframe application (build-layer **L5**): drains the main-thread proxy each
/// frame (§ 5.5), drives the macOS tray (FR-G8), mounts every surface as a
/// deferred egui viewport keyed off `AppState.phase` + UI-open flags (§ 5.6 /
/// FR-G3), shows the result toast on terminal events, and forwards all UI/tray
/// intents to the actor as [`Command`]s (never a backend directly).
struct ShamaApp {
    services: Services,
    /// Keeps the Unix-domain single-instance owner alive and lets each UI tick
    /// consume focus requests delivered by later launches.
    instance_guard: Arc<std::sync::Mutex<InstanceGuard>>,
    /// The overlay handle for the indicator viewport (FR-G3.1); set when the
    /// actor's `ShowIndicator` lands and cleared on `DismissIndicator`.
    indicator_handle: Option<shama::platform::OverlayHandle>,
    /// Whether the root Setup window is currently shown (first-run gate, tray
    /// "Setup", or `Command::OpenSetup`).
    setup_open: bool,
    /// Whether the History viewport is open (FR-G6.2).
    history_open: bool,
    /// One-shot "bring the History window to the front on open" latch. Set when
    /// the window opens and consumed (→ `ViewportCommand::Focus`) by the deferred
    /// closure once the child window actually exists; an `Arc<AtomicBool>` because
    /// the closure is `Send + 'static` and can't borrow `&mut self`. Needed under
    /// the no-Dock `Accessory` policy, where a newly shown window otherwise opens
    /// *behind* the active app (egui's `Focus` → winit `activateIgnoringOtherApps`
    /// + `makeKeyAndOrderFront`).
    history_focus_pending: Arc<AtomicBool>,
    /// One-shot front-on-open latch for the Correction window (same rationale as
    /// `history_focus_pending`).
    correction_focus_pending: Arc<AtomicBool>,
    /// Cached last phase to detect Idle→busy edges (indicator + tray refresh).
    last_phase: Phase,
    /// Tray "Quit" was clicked while work was in flight → the FR-G9.3/9.4
    /// confirmation dialog is up (its viewport renders while this is true).
    quit_confirm_open: bool,
    /// One-shot front-on-open for the quit-confirmation viewport (same
    /// Accessory-policy dance as `correction_focus_pending`).
    quit_confirm_focus_pending: Arc<AtomicBool>,
    /// The currently-showing result toast + its auto-dismiss deadline (§ 5.6).
    toast: Option<ui::toast::ActiveToast>,
    /// UI-side event subscription drained each tick → toast + window opens.
    event_rx: broadcast::Receiver<UiEvent>,
    /// History window UI state (search/filter/expanded). `Arc<Mutex>` because the
    /// History viewport is rendered by a **deferred** closure (it must run while
    /// the root window is hidden — `App::ui` is skipped then — and deferred
    /// closures are `Send + 'static`, so they cannot borrow `&mut self`).
    history_ui: Arc<std::sync::Mutex<ui::history::HistoryUiState>>,
    /// Correction window UI state (instruction text + dictation marker), shared
    /// for the same reason as `history_ui`.
    correction_ui: Arc<std::sync::Mutex<ui::correction::CorrectionState>>,
    /// Setup window UI state (view toggle + capturing chord). Stays plain because
    /// Setup is the **root** viewport, painted in `App::ui` (it can borrow self).
    setup_ui: ui::setup::SetupUiState,
    /// Window/load intents the deferred History/Correction closures send back to
    /// the app loop (close, expand-to-load, copy/delete/clear), since a deferred
    /// closure cannot touch `&mut self` directly.
    ui_intent_tx: mpsc::UnboundedSender<UiIntent>,
    ui_intent_rx: mpsc::UnboundedReceiver<UiIntent>,
    /// Receives muda tray-menu activations forwarded by the `set_event_handler`
    /// hook (which also wakes the loop). Drained in `pump_tray_menu`; replaces the
    /// global `muda::MenuEvent::receiver()` (disabled once a handler is set).
    tray_menu_rx: mpsc::UnboundedReceiver<muda::MenuEvent>,
    /// Async-loaded data shared with the background store-query tasks.
    shared: Arc<SharedUiData>,
    /// Root egui context handle, so background store-query tasks (history reload /
    /// session-detail load) can `request_repaint()` when they finish and the
    /// freshly-loaded rows appear without waiting for the next user interaction.
    egui_ctx: egui::Context,
    /// Cached last session id the correction window loaded, so a re-open or a
    /// committed revision reloads the target.
    correction_loaded_for: Option<i64>,
    /// Hotkey ids that failed to register (conflicts → Rebind red, FR-G2.8).
    hotkey_conflicts: Vec<HotkeyId>,
    /// Original registration errors, keyed by hotkey, for actionable Setup UI.
    hotkey_failures: Vec<(HotkeyId, String)>,
    /// Live hotkey bindings (mutated by a Rebind `ChordCaptured`), used to render
    /// the Rebind rows and re-serialize the full `hotkeys_json` envelope (FR-G2.1).
    hotkey_bindings: Vec<(HotkeyId, Option<Accelerator>)>,
    /// Set when an `Error` event arrives during a correction (a failed attempt),
    /// so the Correction window shows the red fail strip + "Retry" (handoff §11);
    /// cleared on the next submit/dictate or when the flow ends.
    correction_failed: bool,
    /// The live desktop tray (NSStatusItem on macOS, AppIndicator on Linux).
    /// `None` until the first UI tick builds it.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tray: Option<TrayState>,
    /// The tray model last rendered, so the menu/icon are only rebuilt on change.
    /// Only read by the desktop `sync_tray`; on other targets it is write-only.
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    last_tray_model: Option<ui::tray::TrayModel>,
    /// GTK must be initialized and pumped alongside winit for Linux AppIndicator
    /// menu events. If initialization/build fails, keep Setup visible so the
    /// resident process can never become unreachable.
    #[cfg(target_os = "linux")]
    linux_gtk_ready: bool,
    #[cfg(target_os = "linux")]
    linux_tray_host_ready: bool,
    #[cfg(target_os = "linux")]
    linux_tray_failed: bool,
    /// Tracks the root (Setup) window's OS visibility so we only send a `Visible`
    /// viewport command on an actual show/hide edge. Seeded "visible" to counter
    /// eframe's first-frame force-show (see [`RootWindowVisibility`]).
    root_visibility: RootWindowVisibility,
    /// Latches once the indicator `NSWindow` has been specialized into a status
    /// panel for the current show (FR-G3.3). Reset when the pill hides so the
    /// freshly-recreated window is re-specialized on the next show.
    indicator_specialized: bool,
    /// Same latch for the result-toast `NSWindow` (status level + top-center
    /// anchor). Reset once the toast dismisses so the next toast re-specializes.
    toast_specialized: bool,
    /// The pill's creation position, latched on the show edge so it is born on —
    /// and stays on — the display that had focus when recording began, rather
    /// than chasing focus between monitors mid-session. Reset when the pill hides
    /// so the next show re-samples [`focused_overlay_position`].
    indicator_anchor: Option<egui::Pos2>,
    /// Same latch for the toast's creation position (sampled when it appears).
    toast_anchor: Option<egui::Pos2>,
    /// Main-thread `NSSound` pool for the recording start/stop cues (§ 6 sound
    /// map). Built once here (the only place we are guaranteed to be on the main
    /// thread with a resolved `sounds_dir`); driven by the `PlaySound` handler.
    /// `NSSound` is `!Send`, so it must live on the app, not a platform backend.
    #[cfg(target_os = "macos")]
    sound_player: shama::platform::macos::MacosSoundPlayer,
}

/// Live desktop tray handles (non-`Send`; only touched on the UI thread).
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct TrayState {
    tray: tray_icon::TrayIcon,
    /// Kept alive so the menu the `NSStatusItem` points at is not dropped.
    _menu: muda::Menu,
}

impl ShamaApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        services: Services,
        instance_guard: Arc<std::sync::Mutex<InstanceGuard>>,
    ) -> Self {
        // Install OS-level hotkey delivery now that we are on the main thread
        // with NSApplication up and the run loop about to pump (the macOS
        // NSEvent global monitor requires this; FR-G2). Idempotent; a no-op on
        // backends whose `register` is self-sufficient. The live backend lives in
        // the `PLATFORM_FOR_UI` one-shot handoff.
        if let Some(p) = PLATFORM_FOR_UI.get() {
            if let Ok(hk) = p.hotkey.lock() {
                hk.arm();
            }
        }

        // tray-icon's Linux backend is GTK/AppIndicator based. Eframe owns the
        // outer winit loop, so initialize GTK here and pump its non-blocking
        // iterations from `logic` below on this same UI thread.
        #[cfg(target_os = "linux")]
        let linux_gtk_ready = match gtk::init() {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(%error, "GTK initialization failed; Linux tray unavailable");
                false
            }
        };
        #[cfg(target_os = "linux")]
        let linux_tray_host_ready = linux_gtk_ready && linux_status_notifier_host_available();
        // Eframe creates the root X11 window hidden to avoid a white startup
        // flash. Some X11 servers do not deliver a first redraw for an unmapped
        // window, so reveal it once here to bootstrap painting; `logic` hides it
        // again on the first frame when a usable tray host is present.
        #[cfg(target_os = "linux")]
        if let Some(window) = cc.winit_window() {
            window.set_visible(true);
            window.request_redraw();
        }
        #[cfg(target_os = "linux")]
        if linux_gtk_ready && !linux_tray_host_ready {
            tracing::warn!(
                "no StatusNotifier tray host detected; keeping the Shama window visible"
            );
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(true));
            cc.egui_ctx.request_repaint();
        }

        #[cfg(target_os = "linux")]
        tracing::debug!(
            linux_gtk_ready,
            linux_tray_host_ready,
            "Linux UI shell initialized"
        );

        // A second process can enqueue a FocusRequest while this root viewport
        // is hidden. Wake eframe immediately so `logic` can reveal and focus it.
        let ctx_for_instance = cc.egui_ctx.clone();
        if let Ok(guard) = instance_guard.lock() {
            guard.set_focus_waker(move || ctx_for_instance.request_repaint());
        }

        // Wire the repaint pump: whenever the actor publishes state or an event,
        // wake the egui event loop so the UI reflects it (§ 5.6). The root
        // context repaint re-renders every deferred viewport the app draws, so a
        // single root handle drives the pill/toast/windows (see `Repaintable for
        // egui::Context`).
        let ctx = cc.egui_ctx.clone();
        let state_rx = services.state_rx.clone();
        let event_rx = services.event_tx.subscribe();
        tokio::spawn(ui::repaint::run_pump(state_rx, event_rx, move || {
            vec![Arc::new(ctx.clone()) as Arc<dyn ui::repaint::Repaintable>]
        }));

        // The shutdown flag is intentionally an atomic shared with non-UI
        // tasks. Wake an otherwise-hidden/idle viewport when it flips so signal
        // shutdown and actor termination can actually run the close command.
        let shutdown = services.shutdown.clone();
        let ctx_for_shutdown = cc.egui_ctx.clone();
        tokio::spawn(async move {
            while !shutdown.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            ctx_for_shutdown.request_repaint();
        });

        // Wake the event loop on every hotkey press. The repaint pump above only
        // fires on actor state/event changes, but a UI-only chord (⌃⌥V → History,
        // FR-G6.2) leaves the actor in Idle (`on_open_history` is a no-op there),
        // so it publishes nothing to repaint on. With the root window hidden
        // (tray-first), `logic` — which runs `pump_hotkey_ui` and mounts the
        // deferred viewports — would then never run, and the window would never
        // open. This wake is render-timing only; the chord still reaches the actor
        // via the forwarder.
        let ctx_for_hotkeys = cc.egui_ctx.clone();
        let mut hotkey_wake_rx = services.hotkey_ui_rx.resubscribe();
        tokio::spawn(async move {
            // `recv` yields Err(Closed) when the hotkey backend is dropped at
            // shutdown, which falls through the pattern and ends the loop; a
            // Lagged miss still warrants a repaint (the latest state is current).
            while let Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) =
                hotkey_wake_rx.recv().await
            {
                ctx_for_hotkeys.request_repaint();
            }
        });

        // Route muda menu activations through our own channel and wake the event
        // loop on each. muda's `set_event_handler(Some(_))` disables the global
        // `MenuEvent::receiver()` channel, so the documented pattern is to forward
        // events ourselves and nudge the loop (so it processes them) — here a
        // repaint, which is what lets a tray click open Setup/History while the
        // root window is hidden (a menu click generates no winit event otherwise).
        let (tray_menu_tx, tray_menu_rx) = mpsc::unbounded_channel();
        let ctx_for_tray = cc.egui_ctx.clone();
        muda::MenuEvent::set_event_handler(Some(move |event: muda::MenuEvent| {
            let _ = tray_menu_tx.send(event);
            ctx_for_tray.request_repaint();
        }));

        // Registration failures (including an unsupported Wayland/no-DISPLAY
        // session) must be visible immediately instead of leaving an apparently
        // healthy but uncontrollable resident process.
        let setup_open =
            services.deps.requires_setup_gate() || !services.hotkey_conflicts.is_empty();
        #[cfg(target_os = "linux")]
        // Without AppIndicator, the root window is the only control surface;
        // open Setup on launch so configuration and the Done action are not
        // hidden behind a tray menu that does not exist.
        let setup_open = setup_open || !linux_gtk_ready || !linux_tray_host_ready;
        let last_phase = services.state_rx.borrow().phase.clone();
        let event_rx = services.event_tx.subscribe();
        let hotkey_conflicts = services.hotkey_conflicts.clone();
        let hotkey_failures = services.hotkey_failures.clone();
        let hotkey_bindings = services.hotkey_bindings.clone();
        let mut setup_ui = ui::setup::SetupUiState::default();
        if !hotkey_conflicts.is_empty() && !services.deps.requires_setup_gate() {
            setup_ui.view = ui::setup::SetupView::Hotkeys;
        }
        let (ui_intent_tx, ui_intent_rx) = mpsc::unbounded_channel();

        // Preload the recording start/stop cues now — we are on the main thread
        // (eframe creation) and `NSSound` is main-thread-affine + `!Send` (§ 5.5).
        // Missing files leave the pool empty → the cues fall back to the system
        // alert, so this is a no-op when the user hasn't added sounds yet.
        #[cfg(target_os = "macos")]
        let sound_player = shama::platform::macos::MacosSoundPlayer::new(&services.sounds_dir);

        ShamaApp {
            services,
            instance_guard,
            indicator_handle: None,
            setup_open,
            history_open: false,
            history_focus_pending: Arc::new(AtomicBool::new(false)),
            correction_focus_pending: Arc::new(AtomicBool::new(false)),
            last_phase,
            quit_confirm_open: false,
            quit_confirm_focus_pending: Arc::new(AtomicBool::new(false)),
            toast: None,
            event_rx,
            history_ui: Arc::new(std::sync::Mutex::new(ui::history::HistoryUiState::default())),
            correction_ui: Arc::new(std::sync::Mutex::new(
                ui::correction::CorrectionState::default(),
            )),
            setup_ui,
            ui_intent_tx,
            ui_intent_rx,
            tray_menu_rx,
            shared: Arc::new(SharedUiData::default()),
            egui_ctx: cc.egui_ctx.clone(),
            correction_loaded_for: None,
            hotkey_conflicts,
            hotkey_bindings,
            correction_failed: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            tray: None,
            last_tray_model: None,
            #[cfg(target_os = "linux")]
            linux_gtk_ready,
            #[cfg(target_os = "linux")]
            linux_tray_host_ready,
            #[cfg(target_os = "linux")]
            linux_tray_failed: false,
            // Seeded "visible" because eframe force-shows the root window after the
            // first frame regardless of `with_visible`; the first `logic` reconcile
            // then hides it unless the Setup surface is wanted (tray-first launch).
            root_visibility: RootWindowVisibility::new(),
            hotkey_failures,
            indicator_specialized: false,
            toast_specialized: false,
            indicator_anchor: None,
            toast_anchor: None,
            #[cfg(target_os = "macos")]
            sound_player,
        }
    }

    /// Drain the main-thread proxy channel (§ 5.5): run each command on the main
    /// thread and reply. Bounded per-frame so a flood never stalls the loop.
    fn drain_main_thread(&mut self, ctx: &egui::Context) {
        for _ in 0..64 {
            match self.services.main_thread_rx.try_recv() {
                Ok(cmd) => self.handle_main_thread_command(cmd, ctx),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
    }

    fn handle_main_thread_command(&mut self, cmd: MainThreadCommand, _ctx: &egui::Context) {
        match cmd {
            MainThreadCommand::PrepareIndicator { cfg, reply } => {
                tracing::debug!(title = %cfg.title, "prepare indicator viewport");
                // The indicator is drawn as a deferred child viewport in `logic`,
                // keyed off `AppState.phase`; here we acknowledge prewarm with the
                // tracked handle (or a placeholder).
                let _ = reply.send(Ok(self
                    .indicator_handle
                    .clone()
                    .unwrap_or(shama::platform::OverlayHandle(1))));
            }
            MainThreadCommand::ShowIndicator { handle, reply } => {
                self.indicator_handle = Some(handle);
                // NSWindow specialization (FR-G3.3) is driven from `logic` once the
                // deferred indicator window actually exists (it isn't created until
                // a frame after `render_indicator` shows it), not here on show.
                let _ = reply.send(Ok(()));
            }
            MainThreadCommand::UpdateIndicator { reply, .. } => {
                // The pill reads the latest `AppState` directly each frame, so the
                // pushed `IndicatorState` is advisory; acknowledge receipt.
                let _ = reply.send(Ok(()));
            }
            MainThreadCommand::DismissIndicator { reply, .. } => {
                self.indicator_handle = None;
                let _ = reply.send(Ok(()));
            }
            MainThreadCommand::Notify {
                level,
                title,
                body,
                reply,
            } => {
                // The macOS backend marshals *to* this command, so calling it
                // again here would recursively enqueue forever. Perform the
                // actual notify-rust call at the main-thread boundary. Linux's
                // backend posts directly and normally never enters this branch.
                #[cfg(target_os = "macos")]
                if let Err(error) =
                    shama::platform::macos::notification::build_notification(level, &title, &body)
                        .show()
                {
                    tracing::warn!(%error, "macOS desktop notification failed");
                }
                #[cfg(not(target_os = "macos"))]
                self.services.notification.notify(level, &title, &body);
                let _ = reply.send(Ok(()));
            }
            MainThreadCommand::PlaySound { event, reply, .. } => {
                // Play the cue on the main thread via the retained `NSSound` pool
                // (`NSSound` is `!Send`, so playback cannot run in the backend).
                // Best-effort + non-blocking: `play` returns immediately.
                #[cfg(target_os = "macos")]
                self.sound_player.play(event);
                #[cfg(not(target_os = "macos"))]
                let _ = event;
                let _ = reply.send(Ok(()));
            }
            MainThreadCommand::RefreshTray { reply } => {
                // Force a tray rebuild on the next pass by clearing the cache.
                self.last_tray_model = None;
                let _ = reply.send(Ok(()));
            }
        }
    }

    /// Drain UI events (§ 5.6): terminal events raise the result toast and reload
    /// the correction target; `ActiveProjectChanged` invalidates the tray cache.
    fn drain_events(&mut self) {
        loop {
            match self.event_rx.try_recv() {
                Ok(ev) => self.handle_ui_event(ev),
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Closed) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            }
        }
    }

    fn handle_ui_event(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::SessionCommitted { status, .. } => {
                // Success vs cleanup-fallback styling comes from the committed
                // session's REAL status (not the Health::Degraded heuristic, which
                // misfired for a healthy-app run that happened to fall back, and
                // for a degraded-app run that nonetheless cleaned successfully).
                let model = if status == SessionStatus::CleanupFallback {
                    ui::toast::ToastModel::cleanup_fallback()
                } else {
                    ui::toast::ToastModel::cleaned()
                };
                self.toast = Some(ui::toast::ActiveToast::show(
                    model,
                    std::time::Instant::now(),
                ));
                // The history list (if open) is stale; reload it.
                if self.history_open {
                    self.spawn_history_load();
                }
            }
            UiEvent::CorrectionCommitted { .. } => {
                self.toast = Some(ui::toast::ActiveToast::show(
                    ui::toast::ToastModel::revised(),
                    std::time::Instant::now(),
                ));
                // A committed revision changes the latest text; force a reload of
                // the correction target and the history list.
                self.correction_loaded_for = None;
                if self.history_open {
                    self.spawn_history_load();
                }
            }
            UiEvent::DictationTranscribed { text } => {
                // FR-G7.5: prefill the correction field with the transcribed
                // refinement instruction (editable before Apply). Inject-once
                // dedupes re-renders so the text isn't appended twice.
                if let Ok(mut g) = self.correction_ui.lock() {
                    g.inject_dictation(&text);
                }
            }
            UiEvent::ActiveProjectChanged => {
                // Invalidate the tray cache so the active-project radio re-checks.
                // (The indicator pill + idle surface re-resolve the project name
                // from the registry on every render, so they need nothing here.)
                self.last_tray_model = None;
            }
            UiEvent::Error { .. } => {
                // A failed correction attempt returns to AwaitingInstructions and
                // emits an Error; surface the fail strip in the open window
                // (handoff §11). Other errors are shown via the notification
                // backend; this flag is only read while a correction is open.
                let phase = self.services.state_rx.borrow().phase.clone();
                if matches!(phase, Phase::CorrectingAwaitingInstructions) {
                    self.correction_failed = true;
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Async store loads (off the main thread).
    // -----------------------------------------------------------------------

    /// Spawn a background task that loads the History rows (newest-first), maps
    /// them to view-models, and stores them in `shared.history_rows`. Repaints
    /// the UI when done so the freshly-loaded rows appear without interaction.
    fn spawn_history_load(&self) {
        let store = self.services.store.clone();
        let projects = self.services.projects.clone();
        let shared = self.shared.clone();
        let ctx = self.egui_ctx.clone();
        // History list cap: a generous page; the list is virtualized (handoff §10).
        const LIMIT: i64 = 500;
        tokio::spawn(async move {
            match store.list_history(None, LIMIT, 0).await {
                Ok(rows) => {
                    let ps = projects.read().ok().map(|g| g.clone()).unwrap_or_default();
                    let vms: Vec<_> = rows
                        .iter()
                        .map(|r| ui::viewmodel::history_row_vm(r, &ps))
                        .collect();
                    if let Ok(mut guard) = shared.history_rows.lock() {
                        *guard = vms;
                    }
                    // Wake the UI so the reloaded rows render without waiting for
                    // the next interaction (delete/clear/refresh).
                    ctx.request_repaint();
                }
                Err(e) => tracing::warn!(error = %e, "history load failed"),
            }
        });
    }

    /// Load the detail (revision chain) for one expanded session into the cached
    /// rows. Best-effort; failures leave the collapsed row as-is.
    fn spawn_session_detail_load(&self, session_id: i64) {
        let store = self.services.store.clone();
        let shared = self.shared.clone();
        let ctx = self.egui_ctx.clone();
        tokio::spawn(async move {
            if let Ok(Some(detail)) = store.session_detail(session_id).await {
                let chain = ui::viewmodel::revision_chain(&detail);
                if let Ok(mut guard) = shared.history_rows.lock() {
                    if let Some(row) = guard.iter_mut().find(|r| r.session_id == session_id) {
                        row.revisions = chain;
                    }
                }
                // Wake the UI so the loaded revision chain renders immediately.
                ctx.request_repaint();
            }
        });
    }

    /// Load the correction target for `session_id` (base session + latest
    /// revision text + revision count) into `shared.correction_target`.
    fn spawn_correction_load(&self, session_id: i64) {
        let store = self.services.store.clone();
        let projects = self.services.projects.clone();
        let shared = self.shared.clone();
        let ctx = self.egui_ctx.clone();
        tokio::spawn(async move {
            let session = store.get_session(session_id).await.ok().flatten();
            let detail = store.session_detail(session_id).await.ok().flatten();
            if let Some(session) = session {
                let revisions = detail.as_ref().map(|d| d.corrections.len()).unwrap_or(0);
                let latest = detail
                    .as_ref()
                    .and_then(|d| d.corrections.last().map(|c| c.revised_clean_text.clone()))
                    .or_else(|| session.clean_text.clone())
                    .unwrap_or_default();
                let ps = projects.read().ok().map(|g| g.clone()).unwrap_or_default();
                let target = ui::viewmodel::correction_target(&session, &latest, revisions, &ps);
                if let Ok(mut guard) = shared.correction_target.lock() {
                    *guard = Some(target);
                }
                // Wake the UI so the correction window renders its target
                // instead of staying blank until the next unrelated event.
                ctx.request_repaint();
            }
        });
    }

    // -----------------------------------------------------------------------
    // Indicator viewport (FR-G3.x).
    // -----------------------------------------------------------------------

    /// Render the indicator pill as a frameless, transparent, always-on-top,
    /// mouse-passthrough deferred child viewport while a busy phase is active
    /// (FR-G3.2). Hidden in Idle / Error / CorrectingAwaitingInstructions (the
    /// pill's `from_state` returns `None` there, dismissing the viewport).
    #[allow(deprecated)]
    fn render_indicator(&mut self, ctx: &egui::Context) {
        let state = self.services.state_rx.borrow().clone();
        let Some(mut model) = ui::indicator::PillModel::from_state(&state) else {
            return; // pill hidden in this phase → viewport not shown this frame
        };
        // The actor clears `active_project_name` on every project switch (name
        // resolution is deferred to this L4 layer); re-resolve it from the live
        // registry so the pill footer shows the active project's name instead of
        // falling back to "(no project)" after a switch.
        if let Ok(ps) = self.services.projects.read() {
            if let Some(name) =
                ui::viewmodel::indicator_project_name(state.active_project_id.as_deref(), &ps)
            {
                model.project_name = Some(name);
            }
        }
        let viewport_id = egui::ViewportId::from_hash_of("shama-indicator");
        let width = ui::indicator::MIN_WIDTH + 28.0;
        let mut builder = egui::ViewportBuilder::default()
            .with_title(INDICATOR_WINDOW_TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            // The pill is interactive so its Cancel control is clickable (the
            // user reported it dead under full passthrough). It is small and
            // top-center, so capturing clicks over its footprint is an acceptable
            // v1 trade-off; true click-through-EXCEPT-the-Cancel-rect needs
            // per-region NSPanel hit-testing (deferred, FR-G3.6).
            .with_inner_size([width, 96.0]);
        // Born at its top-center anchor on the focused display (FR-G3.5) so it is
        // never visible at eframe's default centred placement. Latched on the
        // show edge (`indicator_anchor`) so a mid-session focus change can't make
        // the pill hop between monitors — see `focused_overlay_position`.
        if self.indicator_anchor.is_none() {
            self.indicator_anchor = focused_overlay_position(width as f64);
        }
        if let Some(pos) = self.indicator_anchor {
            builder = builder.with_position(pos);
        }

        let command_tx = self.services.command_tx.clone();
        ctx.show_viewport_deferred(viewport_id, builder, move |ctx, _class| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let time = ui.input(|i| i.time);
                    if let Some(action) = ui::indicator::show_pill(ui, &model, time, false) {
                        if matches!(action, ui::indicator::PillAction::Cancel) {
                            let _ = command_tx.try_send(Command::Cancel);
                        }
                    }
                });
            // Busy phases all animate (live dot / spinner / meter): keep painting.
            ctx.request_repaint();
        });
    }

    /// FR-G3.3 (macOS) overlay-window specialization, best-effort and idempotent.
    /// Used for both the indicator pill and the result toast.
    ///
    /// eframe 0.34 doesn't surface a *deferred* viewport's `NSWindow` to app code,
    /// so instead of a handle we locate the window by its unique `title` (an
    /// [`INDICATOR_WINDOW_TITLE`]/[`TOAST_WINDOW_TITLE`] key we set ourselves) in
    /// `NSApp.windows` and apply the AppKit traits the `ViewportBuilder` flags
    /// can't: **status-bar window level** (floats over fullscreen apps) and
    /// **`CanJoinAllSpaces` collection behavior** (visible on every Space).
    ///
    /// Position is **not** touched here — the window is born at its top-center
    /// anchor via the builder's [`focused_overlay_position`] (so it never flashes
    /// mid-screen then jumps). Moving it here would race that: eframe re-applies
    /// the deferred viewport's position on reveal, and `setFrameTopLeftPoint:`
    /// uses a different (un-clamped) convention, which produced exactly the
    /// "appears centred, then jumps" glitch the user reported.
    ///
    /// The pill stays interactive (not click-through) so its Cancel control works
    /// (FR-G3.6); the toast keeps its builder's `mouse_passthrough`. Returns
    /// `true` once the window was found and specialized; the caller (`logic`)
    /// latches that so it stops re-scanning until the overlay next hides. Must
    /// run on the main thread.
    #[cfg(target_os = "macos")]
    fn specialize_overlay_window(&self, title: &str) -> bool {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSStatusWindowLevel, NSWindowCollectionBehavior};

        let Some(mtm) = MainThreadMarker::new() else {
            return false; // not on the main thread (shouldn't happen from `logic`)
        };
        let app = NSApplication::sharedApplication(mtm);
        for w in app.windows().iter() {
            if w.title().to_string() == title {
                w.setLevel(NSStatusWindowLevel);
                w.setCollectionBehavior(
                    NSWindowCollectionBehavior::CanJoinAllSpaces
                        | NSWindowCollectionBehavior::Stationary
                        | NSWindowCollectionBehavior::FullScreenAuxiliary,
                );
                // NB: we intentionally do NOT setIgnoresMouseEvents(true) on the
                // pill — it must receive clicks so its Cancel control works
                // (FR-G3.6). The toast was already created mouse-passthrough.
                tracing::debug!(
                    title,
                    "specialized overlay NSWindow: status level + all-Spaces"
                );
                return true;
            }
        }
        false
    }

    #[cfg(not(target_os = "macos"))]
    fn specialize_overlay_window(&self, _title: &str) -> bool {
        false
    }

    // -----------------------------------------------------------------------
    // History / Correction / Setup viewports (§ 5.6).
    // -----------------------------------------------------------------------

    /// Mount the History viewport (handoff §10) while `history_open`. Rendered as
    /// a **deferred** viewport (it must work while the root window is hidden) with
    /// `Arc<Mutex>` UI state + an intent channel back to the app loop. Wires
    /// search/filter/copy/delete/clear/expand to the store / clipboard / intents.
    ///
    /// `CentralPanel::show` is the idiomatic call for a deferred child viewport's
    /// own context (the `App::ui` pattern only applies to the ROOT viewport).
    #[allow(deprecated)]
    fn render_history(&mut self, ctx: &egui::Context) {
        if !self.history_open {
            return;
        }
        let viewport_id = egui::ViewportId::from_hash_of("shama-history");
        let builder = egui::ViewportBuilder::default()
            .with_title("Shama — History")
            .with_inner_size([ui::history::WIDTH, ui::history::HEIGHT]);

        // Captured by the deferred closure (all `Send + 'static`).
        let shared = self.shared.clone();
        let ui_state = self.history_ui.clone();
        let projects = self.services.projects.clone();
        let retention = retention_label(&self.services.config);
        let store = self.services.store.clone();
        let clipboard = PLATFORM_FOR_UI.get().map(|p| p.clipboard.clone());
        let intents = self.ui_intent_tx.clone();
        // Root context, so a delete/clear background task can wake `logic()` to
        // drain the `ReloadHistory` intent after the write commits (the egui loop
        // may be idle by the time the async write finishes).
        let repaint_ctx = self.egui_ctx.clone();
        let focus_pending = self.history_focus_pending.clone();

        ctx.show_viewport_deferred(viewport_id, builder, move |ctx, _class| {
            // Front-on-open: this closure only runs once the child window exists
            // and is visible, so a one-shot `Focus` here raises it above the
            // active app (Accessory policy, see `history_focus_pending`).
            if focus_pending.swap(false, Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let rows = shared
                .history_rows
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            // Registered projects plus removed-but-referenced ones, so rows
            // showing the "· removed" chip stay filterable.
            let filter_projects: Vec<ui::history::FilterProject> = projects
                .read()
                .map(|g| ui::viewmodel::filter_projects(&rows, &g))
                .unwrap_or_default();

            let mut state = ui_state.lock().map(|g| g.clone()).unwrap_or_default();
            let prev_expanded = state.expanded;
            let mut action = None;
            egui::CentralPanel::default().show(ctx, |ui| {
                action =
                    ui::history::show_history(ui, &rows, &mut state, &filter_projects, &retention);
            });
            let newly_expanded = state.expanded;
            if let Ok(mut g) = ui_state.lock() {
                *g = state;
            }

            // A row that just expanded (and isn't loaded yet) → request its chain.
            if let Some(id) = newly_expanded {
                if prev_expanded != Some(id) {
                    let loaded = rows
                        .iter()
                        .find(|r| r.session_id == id)
                        .map(|r| !r.revisions.is_empty())
                        .unwrap_or(false);
                    if !loaded {
                        let _ = intents.send(UiIntent::LoadSessionDetail(id));
                    }
                }
            }

            match action {
                Some(ui::history::HistoryAction::Copy(text)) => {
                    if let Some(cb) = &clipboard {
                        let _ = cb.set_text(&text);
                    }
                }
                Some(ui::history::HistoryAction::Delete(id)) => {
                    // Reload only AFTER the delete commits — sending the intent
                    // synchronously would race the spawned delete and re-query the
                    // pre-delete rows (stale UI until reopen).
                    let store = store.clone();
                    let intents = intents.clone();
                    let rc = repaint_ctx.clone();
                    tokio::spawn(async move {
                        let _ = store.delete_session(id).await;
                        let _ = intents.send(UiIntent::ReloadHistory);
                        rc.request_repaint(); // wake logic() to drain the reload
                    });
                }
                Some(ui::history::HistoryAction::Clear) => {
                    let store = store.clone();
                    let intents = intents.clone();
                    let rc = repaint_ctx.clone();
                    tokio::spawn(async move {
                        let _ = store.clear_history().await;
                        let _ = intents.send(UiIntent::ReloadHistory);
                        rc.request_repaint(); // wake logic() to drain the reload
                    });
                }
                Some(ui::history::HistoryAction::Close) => {
                    let _ = intents.send(UiIntent::CloseHistory);
                }
                // `show_history` swallows ToggleExpand into `state.expanded`.
                Some(ui::history::HistoryAction::ToggleExpand(_)) | None => {}
            }

            if ctx.input(|i| i.viewport().close_requested()) {
                let _ = intents.send(UiIntent::CloseHistory);
            }
        });
    }

    /// Mount the Correction viewport (handoff §11) while the actor is in any
    /// `Correcting*` phase. Rendered as a **deferred** viewport (works while the
    /// root window is hidden) with `Arc<Mutex>` instruction state. Wires
    /// Dictate→Start/StopDictate, Apply→SubmitCorrection, close→Cancel.
    ///
    /// `CentralPanel::show` is the idiomatic call for a deferred child viewport's
    /// own context (the `App::ui` pattern only applies to the ROOT viewport).
    #[allow(deprecated)]
    fn render_correction(&mut self, ctx: &egui::Context) {
        let (phase, last_session_id) = {
            let s = self.services.state_rx.borrow();
            (s.phase.clone(), s.last_session_id)
        };
        let in_correction = matches!(
            phase,
            Phase::CorrectingAwaitingInstructions
                | Phase::CorrectingRecordingInstr
                | Phase::CorrectingTranscribingInstr
                | Phase::CorrectingCleaning
        );
        if !in_correction {
            // Left the correction flow → reset the per-session UI state so the next
            // correction starts clean.
            if self.correction_loaded_for.is_some() {
                self.correction_loaded_for = None;
                if let Ok(mut g) = self.correction_ui.lock() {
                    *g = ui::correction::CorrectionState::default();
                }
                self.correction_failed = false;
            }
            return;
        }
        // A fresh attempt (transcribing/cleaning) clears any prior fail strip.
        if matches!(
            phase,
            Phase::CorrectingCleaning | Phase::CorrectingTranscribingInstr
        ) {
            self.correction_failed = false;
        }

        // Load (or reload) the target for the current last_session_id (the latest
        // revision, FR-G7.3) whenever the base session changed.
        if let Some(sid) = last_session_id {
            if self.correction_loaded_for != Some(sid) {
                self.spawn_correction_load(sid);
                self.correction_loaded_for = Some(sid);
                // Newly entering the correction flow (or a new base session) →
                // arm front-on-open so the window raises above the active app.
                self.correction_focus_pending.store(true, Ordering::SeqCst);
                if let Ok(mut g) = self.shared.correction_target.lock() {
                    *g = None; // drop stale target so we never draw the prior one
                }
            }
        }

        let Some(target) = self
            .shared
            .correction_target
            .lock()
            .ok()
            .and_then(|g| g.clone())
        else {
            // Target still loading; skip a frame (the load repaints on completion).
            return;
        };

        // FR-G7.5 dictation prefill is delivered via `UiEvent::DictationTranscribed`
        // (handled in `handle_ui_event`), which injects the transcribed instruction
        // into `correction_ui` for review/edit before Apply (handoff §11).
        let flags = ui::correction::CorrectionFlags::from_phase(&phase);
        let failed = self.correction_failed;
        let animating = flags.applying || flags.dictating || flags.transcribing;
        let viewport_id = egui::ViewportId::from_hash_of("shama-correction");
        let builder = egui::ViewportBuilder::default()
            .with_title("Shama — Correct")
            .with_inner_size([ui::correction::WIDTH, 520.0]);

        // Captured by the deferred closure (`Send + 'static`).
        let corr_ui = self.correction_ui.clone();
        let command_tx = self.services.command_tx.clone();
        let intents = self.ui_intent_tx.clone();
        let focus_pending = self.correction_focus_pending.clone();

        ctx.show_viewport_deferred(viewport_id, builder, move |ctx, _class| {
            // Front-on-open: raise the window above the active app on the first
            // frame it exists (Accessory policy, see `correction_focus_pending`).
            if focus_pending.swap(false, Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let mut state = corr_ui.lock().map(|g| g.clone()).unwrap_or_default();
            let show_hint = state.show_transcribed_hint(flags);
            let mut action = None;
            egui::CentralPanel::default().show(ctx, |ui| {
                let time = ui.ctx().input(|i| i.time);
                action = ui::correction::show_correction(
                    ui, &target, &mut state, flags, failed, show_hint, time, false,
                );
            });
            if let Ok(mut g) = corr_ui.lock() {
                *g = state;
            }
            if animating {
                ctx.request_repaint();
            }
            match action {
                Some(ui::correction::CorrectionAction::Submit { instructions }) => {
                    let _ = command_tx.try_send(Command::SubmitCorrection { instructions });
                }
                Some(ui::correction::CorrectionAction::StartDictate) => {
                    let _ = command_tx.try_send(Command::StartDictateInstructions);
                }
                Some(ui::correction::CorrectionAction::StopDictate) => {
                    let _ = command_tx.try_send(Command::StopDictateInstructions);
                }
                Some(ui::correction::CorrectionAction::Cancel) => {
                    let _ = command_tx.try_send(Command::Cancel);
                }
                None => {}
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                // Closing cancels the correction flow (FR-G7.x).
                let _ = command_tx.try_send(Command::Cancel);
                let _ = intents.send(UiIntent::CloseCorrection);
            }
        });
    }

    /// Drain UI intents the deferred History/Correction closures sent this tick.
    fn drain_ui_intents(&mut self) {
        while let Ok(intent) = self.ui_intent_rx.try_recv() {
            match intent {
                UiIntent::CloseHistory => self.history_open = false,
                UiIntent::ReloadHistory => self.spawn_history_load(),
                UiIntent::LoadSessionDetail(id) => self.spawn_session_detail_load(id),
                UiIntent::CloseCorrection => { /* Cancel command already sent */ }
                UiIntent::QuitConfirm => {
                    // FR-G9.4: cancel-in-flight durable behavior is the actor's
                    // (`QuitConfirmed` trips the stage token mid-stage); the UI
                    // side closes eframe via the shutdown flag.
                    self.quit_confirm_open = false;
                    let _ = self.services.command_tx.try_send(Command::QuitConfirmed);
                    self.services.shutdown.store(true, Ordering::SeqCst);
                }
                UiIntent::QuitDismiss => self.quit_confirm_open = false,
            }
        }
    }

    /// Render the FR-G9.3/9.4 quit-confirmation dialog as a small always-on-top
    /// viewport while `quit_confirm_open`. The message is phase-specific (§ 5.3
    /// Quit column). If the in-flight work finishes while the dialog is up,
    /// there is nothing left to protect — the requested quit completes at once.
    #[allow(deprecated)] // ctx-based CentralPanel::show, same as the other viewports
    fn render_quit_confirm(&mut self, ctx: &egui::Context) {
        if !self.quit_confirm_open {
            return;
        }
        let phase = self.services.state_rx.borrow().phase.clone();
        let Some(message) = ui::confirm::quit_confirm_message(&phase) else {
            self.quit_confirm_open = false;
            let _ = self.services.command_tx.try_send(Command::QuitConfirmed);
            self.services.shutdown.store(true, Ordering::SeqCst);
            return;
        };
        let viewport_id = egui::ViewportId::from_hash_of("shama-quit-confirm");
        let builder = egui::ViewportBuilder::default()
            .with_title("Quit Shama?")
            .with_inner_size([ui::confirm::WIDTH, ui::confirm::HEIGHT])
            .with_resizable(false)
            .with_always_on_top();
        let intents = self.ui_intent_tx.clone();
        let focus_pending = self.quit_confirm_focus_pending.clone();
        ctx.show_viewport_deferred(viewport_id, builder, move |ctx, _class| {
            // Front-on-open (Accessory policy, see `quit_confirm_focus_pending`).
            if focus_pending.swap(false, Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let mut action = None;
            egui::CentralPanel::default().show(ctx, |ui| {
                action = ui::confirm::show_quit_confirm(ui, message);
            });
            match action {
                Some(ui::confirm::QuitConfirmAction::ConfirmQuit) => {
                    let _ = intents.send(UiIntent::QuitConfirm);
                }
                Some(ui::confirm::QuitConfirmAction::KeepWorking) => {
                    let _ = intents.send(UiIntent::QuitDismiss);
                }
                None => {}
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                // The dialog's × is a decline: nothing gets cancelled.
                let _ = intents.send(UiIntent::QuitDismiss);
            }
        });
    }

    // -----------------------------------------------------------------------
    // Tray (FR-G8): NSStatusItem + muda menu, built + pumped on the main thread.
    // -----------------------------------------------------------------------

    /// Build the tray once and rebuild its menu/icon whenever the projected
    /// [`ui::tray::TrayModel`] changes (health / active project / busy / can-correct
    /// / project list). A build failure logs and disables the tray.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn sync_tray(&mut self) {
        #[cfg(target_os = "linux")]
        if !self.linux_gtk_ready || !self.linux_tray_host_ready || self.linux_tray_failed {
            return;
        }

        let mut state = self.services.state_rx.borrow().clone();
        // Hotkey registration happens after the actor's initial state is built;
        // project the live conflict list into the tray health without lying to
        // the actor about dependency health.
        if !self.hotkey_conflicts.is_empty() && state.health != Health::Setup {
            state.health = Health::Conflict;
        }
        let projects: Vec<(shama::domain::ids::ProjectId, String, bool)> = self
            .services
            .projects
            .read()
            .map(|g| {
                g.iter()
                    .map(|p| (p.id.clone(), p.name.clone(), false))
                    .collect()
            })
            .unwrap_or_default();
        let model = ui::tray::TrayModel::from_state(&state, &projects);

        // Only rebuild when something changed (cheap PartialEq on the model).
        if self.last_tray_model.as_ref() == Some(&model) && self.tray.is_some() {
            return;
        }

        let spec = ui::tray::build_menu(&model);
        let menu = ui::tray::build_native_menu(&spec);
        let icon_state = ui::tray::IconState::resolve(model.health, model.busy);
        let icon_rgba = ui::tray::render_menubar_icon(18, icon_state);
        let icon = tray_icon::Icon::from_rgba(icon_rgba, 18, 18).ok();

        match &mut self.tray {
            Some(existing) => {
                // Update the live NSStatusItem in place (FR-G8 rebuild on change).
                existing.tray.set_menu(Some(Box::new(menu.clone())));
                if let Some(icon) = icon {
                    #[cfg(target_os = "macos")]
                    let _ = existing.tray.set_icon_with_as_template(Some(icon), true);
                    #[cfg(target_os = "linux")]
                    let _ = existing.tray.set_icon(Some(icon));
                }
                // Keep the new menu alive (the NSStatusItem points at it).
                existing._menu = menu;
            }
            None => {
                let mut builder = tray_icon::TrayIconBuilder::new()
                    .with_menu(Box::new(menu.clone()))
                    .with_menu_on_left_click(true)
                    .with_tooltip("Shama");
                #[cfg(target_os = "macos")]
                {
                    builder = builder.with_icon_as_template(true);
                }
                if let Some(icon) = icon {
                    builder = builder.with_icon(icon);
                }
                match builder.build() {
                    Ok(tray) => self.tray = Some(TrayState { tray, _menu: menu }),
                    Err(e) => {
                        tracing::error!(error = %e, "tray-icon build failed; menu-bar disabled");
                        #[cfg(target_os = "linux")]
                        {
                            self.linux_tray_failed = true;
                        }
                    }
                }
            }
        }
        self.last_tray_model = Some(model);
    }

    /// Pump `muda` menu activations each tick and map ids → [`Command`]s
    /// (FR-G8). The tray "Setup"/"History" also open their windows locally (the
    /// window-open is a UI concern; the Command still reaches the actor for the
    /// busy-ignore notice). Events arrive via the `set_event_handler` forwarder
    /// (which also woke the loop so this runs while the root window is hidden),
    /// not muda's global receiver.
    fn pump_tray_menu(&mut self) {
        while let Ok(event) = self.tray_menu_rx.try_recv() {
            let Some(action) = ui::tray::MenuAction::from_id(event.id.0.as_str()) else {
                continue;
            };
            // Window-opening side effects (UI concern) before dispatching.
            match &action {
                ui::tray::MenuAction::OpenHistory => self.open_history(),
                ui::tray::MenuAction::OpenSetup => self.setup_open = true,
                ui::tray::MenuAction::Quit => {
                    // FR-G9.3/9.4: quitting while work is in flight asks first
                    // (the dialog sends `QuitConfirmed` on accept; declining
                    // cancels nothing). With nothing in flight, drive a clean
                    // shutdown immediately: ask the actor to quit and flip the
                    // shutdown flag, which the shutdown check in this same
                    // `logic` pass turns into a root `Close` → eframe exits →
                    // `on_exit` flushes SQLite (FR-G1.4). This is the
                    // tray-first quit path; the root window's × only *hides*.
                    let phase = self.services.state_rx.borrow().phase.clone();
                    if ui::confirm::quit_confirm_message(&phase).is_some() {
                        self.quit_confirm_open = true;
                        self.quit_confirm_focus_pending
                            .store(true, Ordering::SeqCst);
                    } else {
                        let _ = self.services.command_tx.try_send(Command::QuitConfirmed);
                        self.services.shutdown.store(true, Ordering::SeqCst);
                    }
                    return;
                }
                _ => {}
            }
            let cmd = action.to_command();
            if self.services.command_tx.try_send(cmd).is_err() {
                tracing::debug!("tray command dropped: actor channel full/closed");
            }
        }
    }

    /// Drain the UI-side hotkey subscription so the ⌃⌥V chord opens the History
    /// window (the chord also reaches the actor via the forwarder). Other chords
    /// are handled entirely by the forwarder/actor + phase observation.
    fn pump_hotkey_ui(&mut self) {
        loop {
            match self.services.hotkey_ui_rx.try_recv() {
                Ok(ev) => {
                    if ev.id == HotkeyId::OpenHistory {
                        self.open_history();
                    }
                }
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Closed) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            }
        }
    }

    /// Open (or refocus) the History window and kick off a row load. Arms the
    /// front-on-open latch so the deferred closure raises the window above the
    /// active app once it exists (Accessory policy — see `history_focus_pending`).
    fn open_history(&mut self) {
        if !self.history_open {
            self.history_open = true;
            self.spawn_history_load();
        }
        // Re-arm even on a repeat trigger (tray/⌃⌥V) so it re-raises if buried.
        self.history_focus_pending.store(true, Ordering::SeqCst);
    }

    // -----------------------------------------------------------------------
    // Result toast (handoff §08): top-center, auto-dismiss ~2.6s.
    // -----------------------------------------------------------------------

    /// Render the result toast viewport while one is active, dismissing it once
    /// its deadline passes and scheduling a repaint for the remaining time.
    #[allow(deprecated)]
    fn render_toast(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        let Some(active) = self.toast.clone() else {
            return;
        };
        if !active.is_visible(now) {
            self.toast = None;
            self.toast_anchor = None; // re-sample the focused display next toast
            return;
        }
        // Schedule a wake at the dismiss deadline so it disappears on its own.
        ctx.request_repaint_after(active.remaining(now));

        let viewport_id = egui::ViewportId::from_hash_of("shama-toast");
        // Wide enough for the longest message ("Raw transcript · copied (cleanup
        // unavailable)" ≈ 370px) plus the pill's drop shadow, so the chip — which
        // `show_toast` centers within this width — never overflows or clips. The
        // window is transparent + centered, so the extra width is invisible.
        let width = 440.0;
        let mut builder = egui::ViewportBuilder::default()
            .with_title(TOAST_WINDOW_TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_mouse_passthrough(true)
            .with_inner_size([width, 56.0]);
        // Born at its top-center anchor on the focused display (no flash at
        // eframe's default centre); latched for the toast's lifetime.
        if self.toast_anchor.is_none() {
            self.toast_anchor = focused_overlay_position(width as f64);
        }
        if let Some(pos) = self.toast_anchor {
            builder = builder.with_position(pos);
        }
        let model = active.model.clone();
        ctx.show_viewport_deferred(viewport_id, builder, move |ctx, _class| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    ui::toast::show_toast(ui, &model);
                });
        });
    }
}

impl eframe::App for ShamaApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparent so the indicator/toast viewports' rounded surfaces show
        // correctly against the desktop.
        [0.0, 0.0, 0.0, 0.0]
    }

    /// Side-effect / orchestration pass (no painting): drain the main-thread
    /// proxy (§ 5.5) + UI events (§ 5.6), drive the tray (FR-G8), and spawn every
    /// deferred viewport (indicator/toast/history/correction). Has the root ctx.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // §5.5: run queued main-thread commands first (overlay/notify/tray).
        self.drain_main_thread(ctx);
        // §5.6: terminal events → toast + reloads.
        self.drain_events();
        // Window/load intents from the deferred History/Correction closures.
        self.drain_ui_intents();

        // GTK/AppIndicator has its own event queue; service it without blocking
        // before reading menu activations forwarded through muda.
        #[cfg(target_os = "linux")]
        if self.linux_gtk_ready {
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
            if self.linux_tray_host_ready && !self.linux_tray_failed {
                // GTK's AppIndicator queue is external to winit. Keep a light
                // polling cadence so a tray click is consumed even while every
                // egui viewport is otherwise idle or hidden.
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        // Tray: build/refresh + pump menu activations + UI-side hotkey opens.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.sync_tray();
        self.pump_tray_menu();
        self.pump_hotkey_ui();

        let focus_requested = self
            .instance_guard
            .lock()
            .map(|guard| guard.take_focus_request())
            .unwrap_or(false);
        if focus_requested {
            tracing::info!("second launch requested focus");
            self.setup_open = true;
            // Do not rely solely on the visibility edge below: the window may
            // already be visible but minimized or obscured.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }

        // Shutdown requested (SIGINT/SIGTERM/Quit/actor-exit) → close cleanly.
        if self.services.shutdown.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        // With a usable tray, closing the root only hides it. Without one, the
        // root is the sole control surface, so its close button performs the same
        // graceful (and busy-aware) quit flow as the tray menu.
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            #[cfg(target_os = "macos")]
            let can_hide_to_tray = true;
            #[cfg(target_os = "linux")]
            let can_hide_to_tray =
                self.linux_gtk_ready && self.linux_tray_host_ready && !self.linux_tray_failed;
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            let can_hide_to_tray = false;

            if can_hide_to_tray {
                self.setup_open = false;
            } else {
                let phase = self.services.state_rx.borrow().phase.clone();
                if ui::confirm::quit_confirm_message(&phase).is_some() {
                    self.quit_confirm_open = true;
                    self.quit_confirm_focus_pending
                        .store(true, Ordering::SeqCst);
                } else {
                    let _ = self.services.command_tx.try_send(Command::QuitConfirmed);
                    self.services.shutdown.store(true, Ordering::SeqCst);
                }
                ctx.request_repaint();
            }
        }

        let phase = self.services.state_rx.borrow().phase.clone();
        if phase != self.last_phase {
            tracing::debug!(?phase, "phase changed");
            self.last_phase = phase;
        }

        // Root (Setup) window visibility (FR-G1.3 tray-first): show only when the
        // Setup surface is up (first-run gate, `OpenSetup`, or hard blocker); hide
        // it otherwise so launch + closing Setup both leave the app in the menu
        // bar. The tracker is seeded "visible" so the first reconcile cancels
        // eframe's first-frame force-show on a no-Setup launch.
        let health = self.services.state_rx.borrow().health;
        let want_root_visible = want_root_window_visible(self.setup_open, health);
        #[cfg(target_os = "linux")]
        // If AppIndicator is unavailable, the ordinary window is the only
        // route to Setup and Quit; never strand an invisible process.
        let want_root_visible = want_root_visible
            || !self.linux_gtk_ready
            || !self.linux_tray_host_ready
            || self.linux_tray_failed;
        if let Some(target) = self.root_visibility.reconcile(want_root_visible) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(target));
            if target {
                // Bring the just-shown root to the foreground and guarantee a
                // follow-up frame so it paints its Setup content (the loop may be
                // idle when reopened from a hidden, tray-first state).
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            }
        }

        // Deferred viewports (the root `ui` paints the Setup/idle surface).
        self.render_indicator(ctx);
        // FR-G3.3 (macOS): raise the indicator window to status-bar level +
        // all-Spaces once it exists. The deferred window is created a frame after
        // `render_indicator` first shows it, so retry each frame until found, then
        // latch; reset when the pill hides (the window is torn down + recreated).
        let pill_active = {
            let st = self.services.state_rx.borrow();
            ui::indicator::PillModel::from_state(&st).is_some()
        };
        if pill_active {
            if !self.indicator_specialized && self.specialize_overlay_window(INDICATOR_WINDOW_TITLE)
            {
                self.indicator_specialized = true;
            }
        } else {
            self.indicator_specialized = false;
            self.indicator_anchor = None; // re-sample the focused display next show
        }
        self.render_toast(ctx);
        // Anchor + raise the toast window the same way as the pill, once it
        // exists (created a frame after `render_toast` first shows it). The latch
        // resets when the toast dismisses (`self.toast` cleared in render_toast)
        // so the next toast's freshly-recreated window re-anchors.
        if self.toast.is_some() {
            if !self.toast_specialized && self.specialize_overlay_window(TOAST_WINDOW_TITLE) {
                self.toast_specialized = true;
            }
        } else {
            self.toast_specialized = false;
            self.toast_anchor = None;
        }
        self.render_history(ctx);
        self.render_correction(ctx);
        self.render_quit_confirm(ctx);
    }

    /// Root-viewport painting (§ 4.0.3 Setup / Fix-deps surface). Tray-first apps
    /// keep this window hidden unless gated or explicitly opened via `OpenSetup`.
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // The root window is now transparent-capable (so the glow GL config gets
        // an alpha channel for the indicator/toast child viewports — see
        // `run_eframe`). eframe hands `ui()` a bare background-layer `Ui` with no
        // panel fill, so without this the Setup/idle surface would show the
        // desktop through every unpainted gap. Paint the whole window opaque with
        // `--bg-surface` first (matches the design's modal surface and the
        // theme's `panel_fill`); child viewports stay genuinely transparent
        // because they only paint their chip.
        ui.painter().rect_filled(
            ui.max_rect(),
            egui::CornerRadius::ZERO,
            shama::ui::theme::bg::SURFACE,
        );

        let state = self.services.state_rx.borrow().clone();
        let show_setup = self.setup_open || state.health == Health::Setup;
        if show_setup {
            self.show_setup_window(ui, &state);
        } else {
            // Minimal idle surface. Linux keeps this window as the control
            // surface when the desktop has no compatible tray host.
            ui.heading("Shama");
            #[cfg(target_os = "linux")]
            let linux_tray_usable =
                self.linux_gtk_ready && self.linux_tray_host_ready && !self.linux_tray_failed;
            #[cfg(target_os = "linux")]
            if linux_tray_usable {
                ui.label("Running in the system tray. Use the global hotkeys to record.");
            } else {
                ui.label(
                    "No compatible system tray host was detected. Shama will stay visible in this window.",
                );
                ui.label("Use global hotkeys to record; close this window to quit.");
                ui.horizontal(|ui| {
                    if ui.button("Setup and hotkeys").clicked() {
                        self.setup_open = true;
                    }
                    if ui.button("Open history").clicked() {
                        self.open_history();
                    }
                });
            }
            #[cfg(not(target_os = "linux"))]
            ui.label("Running in the menu bar. Use the global hotkeys to record.");
            ui.add_space(8.0);
            ui.label(format!("Phase: {:?}", state.phase));
            // Re-resolve from the registry (same reason as the pill footer): the
            // actor clears `active_project_name` on switch, so reading it directly
            // would drop the label after the user changes projects.
            let active_name = self
                .services
                .projects
                .read()
                .ok()
                .and_then(|ps| {
                    ui::viewmodel::indicator_project_name(state.active_project_id.as_deref(), &ps)
                })
                .or_else(|| state.active_project_name.clone());
            if let Some(name) = active_name {
                ui.label(format!("Active project: {name}"));
            }
            if let Some(diag) = &self.services.bind_diagnostic {
                ui.add_space(8.0);
                ui.colored_label(egui::Color32::from_rgb(0xff, 0xb0, 0x40), diag.message());
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // FR-G1.4 clean shutdown: tell the actor to quit (cancel in-flight,
        // flush SQLite), then flip the flag so background tasks stop.
        let _ = self.services.command_tx.try_send(Command::QuitConfirmed);
        self.services.shutdown.store(true, Ordering::SeqCst);
    }

    #[cfg(target_os = "linux")]
    fn on_exit(&mut self) {
        // The wgpu-only App trait omits Glow's context parameter.
        let _ = self.services.command_tx.try_send(Command::QuitConfirmed);
        self.services.shutdown.store(true, Ordering::SeqCst);
    }
}

impl ShamaApp {
    /// Render the full Setup / Fix-dependencies + Rebind window (handoff §12) in
    /// the root viewport. Dependency rows come from the live launch report; the
    /// Rebind view re-registers chords via the live `HotkeyBackend` (FR-G2.6).
    fn show_setup_window(&mut self, ui: &mut egui::Ui, _state: &AppState) {
        let launch_installed = PLATFORM_FOR_UI
            .get()
            .map(|p| {
                matches!(
                    p.launch_agent.status(),
                    shama::platform::LaunchStatus::Installed
                )
            })
            .unwrap_or(false);
        let deps = ui::viewmodel::dependency_rows(&self.services.deps, launch_installed);
        // Render the live bindings (a cleared/unbound hotkey shows its default
        // glyphs as a placeholder; the conflict list drives the red state).
        let bindings: Vec<(HotkeyId, Accelerator)> = self
            .hotkey_bindings
            .iter()
            .map(|(id, accel)| {
                (
                    *id,
                    accel
                        .clone()
                        .unwrap_or_else(|| Accelerator::default_for(*id)),
                )
            })
            .collect();
        let hotkeys = ui::viewmodel::hotkey_rows(&bindings, &self.hotkey_failures);
        let first_run = self.services.deps.requires_setup_gate();
        let done_label = if first_run {
            "Start using Shama"
        } else {
            "Done"
        };
        let time = ui.input(|i| i.time);

        let mut state_ui = self.setup_ui.clone();
        let action = ui::setup::show_setup(
            ui,
            &mut state_ui,
            &deps,
            &hotkeys,
            first_run,
            done_label,
            time,
            false,
        );
        self.setup_ui = state_ui;

        if let Some(action) = action {
            self.handle_setup_action(action);
        }
    }

    fn handle_setup_action(&mut self, action: ui::setup::SetupAction) {
        use ui::setup::{DepId, SetupAction};
        match action {
            SetupAction::Close => {
                self.setup_open = false;
            }
            SetupAction::SwitchView(_)
            | SetupAction::CancelRebind
            | SetupAction::StartRebind(_) => {
                // View/capture toggles are reflected in `setup_ui` by the widget;
                // StartRebind just flips `capturing` on (the widget already did),
                // and the actual chord arrives as `ChordCaptured`.
            }
            SetupAction::ChordCaptured { id, accel } => self.rebind_chord(id, accel),
            SetupAction::SubmitApiKey(key) => self.submit_api_key(&key),
            SetupAction::RunDepAction(dep) => match dep {
                DepId::LaunchAtLogin => {
                    if let Some(p) = PLATFORM_FOR_UI.get() {
                        match p.launch_agent.status() {
                            shama::platform::LaunchStatus::Installed => {
                                let _ = p.launch_agent.uninstall();
                            }
                            _ => {
                                let _ = p.launch_agent.install();
                            }
                        }
                    }
                }
                // Microphone / Input Monitoring open the System Settings privacy
                // deep-links (macOS); the OpenAiKey row opens the inline secret
                // field (handled in `ui::setup`, surfaced as `SubmitApiKey`).
                DepId::Microphone => open_privacy_settings(PRIVACY_MICROPHONE),
                DepId::InputMonitoring => open_privacy_settings(PRIVACY_INPUT_MONITORING),
                // claude needs a file picker not wired in v1.
                other => {
                    tracing::info!(?other, "setup dep action not yet wired (on-device TODO)");
                }
            },
        }
    }

    /// Bind a freshly-captured chord to `id` (FR-G2.1). Backends replace a
    /// binding transactionally: if the new OS registration fails, the existing
    /// working shortcut remains registered and persisted.
    fn rebind_chord(&mut self, id: HotkeyId, accel: Accelerator) {
        let Some(p) = PLATFORM_FOR_UI.get() else {
            return;
        };
        let had_working_binding = self
            .hotkey_bindings
            .iter()
            .find(|(binding_id, _)| *binding_id == id)
            .and_then(|(_, binding)| binding.as_ref())
            .is_some()
            && !self.hotkey_conflicts.contains(&id);
        let result = {
            let Ok(mut hk) = p.hotkey.lock() else {
                return;
            };
            hk.register(id, accel.clone())
        };
        self.setup_ui.capturing = None;
        match result {
            Ok(()) => {
                // OK: clear any conflict, store the new binding.
                self.hotkey_conflicts.retain(|c| *c != id);
                self.hotkey_failures
                    .retain(|(failed_id, _)| *failed_id != id);
                self.set_binding(id, Some(accel));
            }
            Err(e) => {
                // Preserve a prior working binding. If this action had no usable
                // binding to fall back to, keep it flagged for attention.
                tracing::warn!(?id, error = %e, "rebind failed; existing chord preserved");
                if !had_working_binding && !self.hotkey_conflicts.contains(&id) {
                    self.hotkey_conflicts.push(id);
                }
                if !had_working_binding {
                    if let Some((_, message)) = self
                        .hotkey_failures
                        .iter_mut()
                        .find(|(failed_id, _)| *failed_id == id)
                    {
                        *message = e.to_string();
                    } else {
                        self.hotkey_failures.push((id, e.to_string()));
                    }
                }
                self.services.notification.notify(
                    NoticeLevel::Warn,
                    "Hotkey unchanged",
                    &format!("Could not register the new chord: {e}"),
                );
            }
        }
    }

    /// Update the live binding for `id` and persist the full envelope (FR-G2.1).
    fn set_binding(&mut self, id: HotkeyId, accel: Option<Accelerator>) {
        if let Some(slot) = self.hotkey_bindings.iter_mut().find(|(i, _)| *i == id) {
            slot.1 = accel;
        } else {
            self.hotkey_bindings.push((id, accel));
        }
        // Persist the whole versioned binding map (all four ids) off-thread.
        let store = self.services.store.clone();
        let bindings = self.hotkey_bindings.clone();
        tokio::spawn(async move {
            if let Err(e) = store.set_hotkeys(&bindings).await {
                tracing::warn!(error = %e, "failed to persist hotkeys_json");
            }
        });
    }

    /// Write a freshly-entered OpenAI API key to the Keychain (§4.0.2) via the DI
    /// writer seam, then re-resolve dependencies so the row flips to Configured
    /// and recording un-gates (the Setup gate closes when the blocker clears).
    fn submit_api_key(&mut self, key: &str) {
        let Some(p) = PLATFORM_FOR_UI.get() else {
            return;
        };
        use shama::config::paths::{KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};
        if let Err(e) = p
            .keychain_writer
            .write(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, key)
        {
            tracing::warn!(error = %e, "failed to write API key to Keychain");
            self.services.notification.notify(
                NoticeLevel::Error,
                "Shama",
                "Could not save the API key to the Keychain.",
            );
            return;
        }
        // Re-run the §4.0.2 resolution + severity check with the key now present.
        // Production reads the Keychain (ignoring OPENAI_API_KEY unless the dev
        // gate is set), matching the launch-time resolution.
        let allow_env = bootstrap::env_fallback_allowed(
            cfg!(debug_assertions),
            std::env::var(bootstrap::DEV_ENV_FALLBACK_VAR)
                .ok()
                .as_deref(),
        );
        let api_key = bootstrap::resolve_api_key(
            &bootstrap::OsKeychainReader,
            std::env::var("OPENAI_API_KEY").ok(),
            allow_env,
        );
        let claude_available = self.services.deps.claude_available;
        let config_parse_error = self.services.deps.config_parse_error;
        self.services.deps = DependencyReport {
            api_key_source: api_key.source,
            claude_available,
            config_parse_error,
        };
        // The transcription backend was built at launch with the (absent) key, so
        // it remains the missing-key stub until relaunch. Surface that explicitly
        // rather than silently appearing un-gated.
        if !self.services.deps.requires_setup_gate() {
            self.services.notification.notify(
                NoticeLevel::Info,
                "Shama",
                "API key saved. Relaunch Shama to start transcribing.",
            );
            // Close the first-run gate; the row now reads Configured.
            self.setup_open = false;
        }
    }
}

// ===========================================================================
// macOS menu-bar-app polish (FR-G1.3 / § 4.0.3 step 3-4 deep links).
// ===========================================================================

/// System Settings privacy deep-link for Microphone access (§ 4.0.3 step 3).
const PRIVACY_MICROPHONE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
/// System Settings privacy deep-link for Input Monitoring (§ 4.0.3 step 4).
const PRIVACY_INPUT_MONITORING: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";

/// Launch a System Settings privacy pane via `open <url>` (macOS). Best-effort:
/// a spawn failure is logged, never fatal. No-op on non-macOS (the Setup deep
/// links are a macOS affordance).
fn open_privacy_settings(url: &str) {
    #[cfg(target_os = "macos")]
    {
        match std::process::Command::new("open").arg(url).spawn() {
            Ok(_) => tracing::debug!(url, "opened System Settings privacy pane"),
            Err(e) => tracing::warn!(url, error = %e, "failed to open System Settings"),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
    }
}

/// Make Shama a pure menu-bar app (no Dock icon) by setting the
/// `NSApplicationActivationPolicy` to `Accessory` (FR-G1.3). macOS only;
/// best-effort (a failure to acquire the main-thread marker is logged, not
/// fatal). Must run on the main thread, before/early in the eframe loop.
///
/// TODO(on-device): under `Accessory` the root Setup window does not auto-focus
/// when shown from a background menu-bar process; verify on-device that the
/// first-run Setup gate (and the tray "Setup" reopen) still come forward — if
/// not, call `NSApp.activate(ignoringOtherApps:)` / `makeKeyAndOrderFront:` on
/// the show edge in `run_eframe`'s `Visible(true)` path.
#[cfg(target_os = "macos")]
fn set_accessory_activation_policy() {
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation::MainThreadMarker;
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("not on the main thread; skipping NSApplicationActivationPolicy::Accessory");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    tracing::debug!("set NSApplicationActivationPolicy::Accessory (menu-bar-only)");
}

// ===========================================================================
// Tracing setup (§ 5.8): rolling file logs + stderr in dev.
// ===========================================================================

/// Initialize `tracing`. In debug builds we log to stderr; release builds also
/// keep a rolling file under the logs dir (best-effort — a failure to open the
/// log file never blocks startup). Sensitive payloads are redacted upstream.
fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(if cfg!(debug_assertions) {
            "info"
        } else {
            "warn"
        })
    });
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use shama::domain::ids::Mode;

    struct RecordingHotkeyBackend {
        fail: Option<HotkeyId>,
        registered: Arc<std::sync::Mutex<Vec<HotkeyId>>>,
        tx: broadcast::Sender<shama::platform::HotkeyEvent>,
    }

    impl RecordingHotkeyBackend {
        fn new(fail: Option<HotkeyId>, registered: Arc<std::sync::Mutex<Vec<HotkeyId>>>) -> Self {
            let (tx, _rx) = broadcast::channel(8);
            Self {
                fail,
                registered,
                tx,
            }
        }
    }

    impl HotkeyBackend for RecordingHotkeyBackend {
        fn register(&mut self, id: HotkeyId, _accel: Accelerator) -> Result<()> {
            if self.fail == Some(id) {
                return Err(shama::AppError::Platform("test conflict".into()));
            }
            self.registered.lock().unwrap().push(id);
            Ok(())
        }

        fn unregister(&mut self, _id: HotkeyId) {}

        fn events(&self) -> broadcast::Receiver<shama::platform::HotkeyEvent> {
            self.tx.subscribe()
        }
    }

    #[test]
    fn apply_hotkeys_skips_unbound_and_returns_partial_failures() {
        let registered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut backend: Box<dyn HotkeyBackend> = Box::new(RecordingHotkeyBackend::new(
            Some(HotkeyId::CorrectLast),
            Arc::clone(&registered),
        ));
        let bindings = vec![
            (
                HotkeyId::RecordClipboard,
                Some(Accelerator::default_for(HotkeyId::RecordClipboard)),
            ),
            (HotkeyId::RecordShell, None),
            (
                HotkeyId::CorrectLast,
                Some(Accelerator::default_for(HotkeyId::CorrectLast)),
            ),
            (
                HotkeyId::OpenHistory,
                Some(Accelerator::default_for(HotkeyId::OpenHistory)),
            ),
        ];

        let failures = apply_hotkeys(&mut backend, &bindings);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, HotkeyId::CorrectLast);
        assert!(failures[0].1.contains("test conflict"));
        assert_eq!(
            *registered.lock().unwrap(),
            vec![HotkeyId::RecordClipboard, HotkeyId::OpenHistory]
        );
    }

    #[tokio::test]
    async fn hotkey_forwarder_delivers_domain_command_from_current_phase() {
        let (event_tx, _) = broadcast::channel(8);
        let (command_tx, mut command_rx) = mpsc::channel(8);
        let (state_tx, state_rx) = watch::channel(AppState::default());
        let shutdown = Arc::new(AtomicBool::new(false));
        spawn_hotkey_forwarder(
            event_tx.subscribe(),
            command_tx,
            state_rx,
            Arc::clone(&shutdown),
        );

        state_tx.send_modify(|state| state.phase = Phase::Recording);
        event_tx
            .send(shama::platform::HotkeyEvent {
                id: HotkeyId::RecordClipboard,
            })
            .unwrap();
        let command = tokio::time::timeout(Duration::from_secs(1), command_rx.recv())
            .await
            .expect("forwarder timed out")
            .expect("forwarder channel closed");
        assert!(matches!(command, Command::StopRecording));
        shutdown.store(true, Ordering::SeqCst);
    }

    // ---- hotkey_to_command: FR-G2.1 press-to-toggle resolution ----

    #[test]
    fn record_chord_toggles_start_and_stop_by_phase() {
        // Idle → start clipboard; Recording → stop.
        assert!(matches!(
            hotkey_to_command(HotkeyId::RecordClipboard, &Phase::Idle),
            Some(Command::StartRecording(Mode::Clipboard))
        ));
        assert!(matches!(
            hotkey_to_command(HotkeyId::RecordClipboard, &Phase::Recording),
            Some(Command::StopRecording)
        ));
    }

    #[test]
    fn shell_chord_starts_in_shell_mode() {
        assert!(matches!(
            hotkey_to_command(HotkeyId::RecordShell, &Phase::Idle),
            Some(Command::StartRecording(Mode::Shell))
        ));
    }

    #[test]
    fn record_chord_drives_dictation_in_correction_window() {
        // FR-G7.5: the record chord starts/stops the dictated-instruction
        // sub-recording while a correction window is open.
        assert!(matches!(
            hotkey_to_command(
                HotkeyId::RecordClipboard,
                &Phase::CorrectingAwaitingInstructions
            ),
            Some(Command::StartDictateInstructions)
        ));
        assert!(matches!(
            hotkey_to_command(HotkeyId::RecordClipboard, &Phase::CorrectingRecordingInstr),
            Some(Command::StopDictateInstructions)
        ));
    }

    #[test]
    fn busy_non_recording_phase_sends_start_for_actor_to_ignore() {
        // Transcribing/Cleaning: the actor applies §5.3 ignore semantics; we
        // forward a Start which it rejects with the busy notice.
        assert!(matches!(
            hotkey_to_command(HotkeyId::RecordClipboard, &Phase::Transcribing),
            Some(Command::StartRecording(Mode::Clipboard))
        ));
    }

    #[test]
    fn correct_and_history_chords_map_directly_regardless_of_phase() {
        for phase in [Phase::Idle, Phase::Recording, Phase::Transcribing] {
            assert!(matches!(
                hotkey_to_command(HotkeyId::CorrectLast, &phase),
                Some(Command::CorrectLast)
            ));
            assert!(matches!(
                hotkey_to_command(HotkeyId::OpenHistory, &phase),
                Some(Command::OpenHistory)
            ));
        }
    }

    // ---- Root window visibility: tray-first, hidden unless Setup is up ----

    #[test]
    fn want_root_visible_only_for_the_setup_surface() {
        // Tray-first (spec §1 / FR-G1.3): no window in the normal Ok/Degraded
        // idle state — UI appears only via hotkeys.
        assert!(!want_root_window_visible(false, Health::Ok));
        assert!(!want_root_window_visible(false, Health::Degraded));
        assert!(!want_root_window_visible(false, Health::Conflict));
        // Shown when the user opened Setup, or a hard blocker forces Health::Setup.
        assert!(want_root_window_visible(true, Health::Ok));
        assert!(want_root_window_visible(false, Health::Setup));
    }

    #[test]
    fn root_window_hidden_on_launch_without_setup_gate() {
        // Regression (this task): eframe force-shows the root window after the
        // first painted frame regardless of `with_visible(false)`, so a no-Setup
        // launch must emit an explicit hide on the first reconcile — otherwise an
        // empty idle window is stranded on screen.
        let mut vis = RootWindowVisibility::new();
        assert_eq!(vis.reconcile(false), Some(false));
        assert_eq!(vis.reconcile(false), None); // idempotent thereafter
    }

    #[test]
    fn root_window_stays_visible_when_setup_gate_required() {
        // First-run Setup gate: eframe's force-show is exactly what we want, so
        // the first reconcile must NOT hide it.
        let mut vis = RootWindowVisibility::new();
        assert_eq!(vis.reconcile(true), None);
    }

    #[test]
    fn root_window_toggles_on_open_and_close_setup() {
        let mut vis = RootWindowVisibility::new();
        assert_eq!(vis.reconcile(false), Some(false)); // launch → hidden
        assert_eq!(vis.reconcile(true), Some(true)); // open Setup → shown
        assert_eq!(vis.reconcile(true), None);
        assert_eq!(vis.reconcile(false), Some(false)); // close Setup → back to tray
    }
}
