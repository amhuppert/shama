# Shama — Implementation Architecture (build contract)

Internal contract for implementing `voice-to-text-gui-spec.md` as the **Shama** app.
This file pins the module map, shared type/trait signatures, build-layer order, and DI
wiring so independently-implemented modules compile together. **Spec is behavior truth;
design handoff is visual truth.** See `MEMORY` notes for naming reconciliation.

## Supported desktop targets

- macOS uses the native hotkey, overlay, clipboard, LaunchAgent, notification,
  sound, and Keychain integrations defined by the behavior specification.
- Linux support is experimental and **X11-only**. It uses X11 global shortcuts,
  ALSA audio, GTK/AppIndicator tray integration, freedesktop notifications, the
  Secret Service credential API, and XDG paths.
- Native Wayland, the Wayland global-shortcuts portal, and Wayland-native window
  behavior are explicitly out of scope. XWayland is not a supported substitute.
- The minimum supported Rust toolchain is **1.92**. Debian/Ubuntu Linux builds
  require `build-essential`, `pkg-config`, `libasound2-dev`, `libgtk-3-dev`, and
  `libdbus-1-dev`; running the X11 UI also requires `libxkbcommon-x11-0`, and the tray
  requires an AppIndicator 3 runtime such as
  `libayatana-appindicator3-1` (or `libappindicator3-1`) and a desktop tray host.

## Naming and paths (locked)

| Concern | macOS | Linux/X11 |
|---|---|---|
| app identity | crate/binary `shama`; bundle id / LaunchAgent label `com.alexhuppert.shama` | crate/binary `shama`; XDG directory `shama` |
| config | `~/Library/Application Support/Shama/` | `$XDG_CONFIG_HOME/shama/` (default `~/.config/shama/`) |
| logs | `~/Library/Logs/Shama/` | `$XDG_STATE_HOME/shama/logs/` (default `~/.local/state/shama/logs/`) |
| credential | Keychain service `shama`, account `openai` | Secret Service item for service `shama`, account `openai` |
| SQLite | `~/Library/Application Support/Shama/history.sqlite` | `$XDG_DATA_HOME/shama/history.sqlite` (default `~/.local/share/shama/history.sqlite`) |

## Module map (single binary crate; colocate tests in each file with `#[cfg(test)]`)
```
src/
  main.rs            bootstrap: tokio runtime + eframe; wire DI; single-instance; setup gate
  lib.rs             pub mod re-exports so integration tests can use the crate
  error.rs           AppError (thiserror), Result alias
  config/
    mod.rs           AppConfig (settings.toml + preferences.toml parse, compiled defaults)
    paths.rs         all filesystem paths (App Support, logs, registry, sqlite, sock, plist)
  domain/
    mod.rs           re-exports
    ids.rs           HotkeyId, ProjectId, SessionId, JobId(Uuid)
    state.rs         AppState (phase enum incl Correcting sub-states) + transition helpers
    commands.rs      Command enum (input to actor)
    events.rs        UiEvent enum + ErrorLevel
    snapshot.rs      RecordingConfigSnapshot, ResolvedFileSnapshot, FileSource, AudioFormat
    job.rs           RecordingJob, CorrectionJob
    prompt.rs        PersistedPromptInputs
  prompts/
    mod.rs           transcription vocab prompt + cleanup system/user prompt assembly (PARITY)
    correction.rs    NEW correction prompt shape (raw + prior_clean + instructions)
  audio/
    capture.rs       cpal configured-but-not-armed stream → SPSC ring (trait AudioCapture)
    normalize.rs     channel mixdown + i16 saturating + resample to 16k (pure, tested)
    encode.rs        hound WAV writer (in-mem → tempfile fallback)
  backends/
    mod.rs           TranscriptionBackend, CleanupBackend traits + types (CleanupOutcome…)
    openai.rs        OpenAiTranscription (reqwest multipart, timeouts, 1 retry)
    claude_cli.rs    ClaudeCliCleanup (tokio process, setsid, argv/large-prompt transport)
  projects/
    registry.rs      registry.toml read + validation
    voice_json.rs    voice.json serde schema (parse-all-keys, ignore-with-warning)
    cache.rs         mtime-invalidated cache (voice.json + registry)
    resolve.rs       §4.0.4 config resolution → RecordingConfigSnapshot (PARITY semantics)
  history/
    schema.sql       embedded via include_str!
    store.rs         HistoryStore (tokio-rusqlite): bootstrap, wipe-and-recreate, txn writes
    queries.rs       typed query helpers (history list, latest-revision CTE, search)
    models.rs        Session, Correction, CorrectionAttempt row structs + enums
  actor/
    mod.rs           StateActor: owns AppState, watch+broadcast senders, runs the pipeline
    pipeline.rs      record→transcribe→clean; correction flow; cancellation; persistence
    supervisor.rs    JoinHandle supervision; fatal vs degraded panic policy
  platform/
    mod.rs           ALL trait defs (Hotkey/Overlay/Clipboard/AutoInsert/LaunchAgent/
                     Notification/FeedbackSound Backends) + value types + MainThreadProxy
    macos/           macOS impls (cfg(target_os="macos"))
      hotkey.rs overlay.rs clipboard.rs launch_agent.rs notification.rs sound.rs
      single_instance.rs (UDS)
    linux/           Linux/X11 impls (cfg(target_os="linux"))
      hotkey.rs clipboard.rs notification.rs
    fallback.rs      no-op building blocks for unsupported targets + tests
  server/
    mod.rs           axum router (in-process), /health /transcribe OPTIONS, CORS, 409 gate
  ui/
    theme.rs         design tokens → egui Visuals/Color32/fonts/spacing (VISUAL truth)
    widgets.rs       shared primitives: btn, chip, field, dot, keycap, level meter, spinner
    tray.rs          tray-icon + muda menu build/update (FR-G8)
    indicator.rs     pill viewport (NSPanel-wrapped on macOS)
    toast.rs         result toast (auto-dismiss ~2.6s)
    history.rs       history viewport (virtualized)
    correction.rs    correction viewport
    setup.rs         setup + fix-deps + rebind viewport
    repaint.rs       repaint pump: watch/broadcast → request_repaint on open viewports
```

## Build layers (bottom-up; each compiles+tests green before next)
L0 contracts: error, config/paths, domain/*, platform/mod traits, history/schema.sql, ui/theme
L1 pure logic (parallelizable, no cross-deps beyond L0):
   prompts/*, audio/normalize+encode, projects/voice_json+registry+resolve, history/models
L2 stores/backends: history/store+queries, backends/openai+claude_cli, audio/capture,
   platform/macos, platform/linux
L3 actor: actor/* (depends L0–L2 via trait objects)
L4 surfaces: server/*, ui/* widgets+viewports, platform single_instance
L5 main.rs wiring + integration tests + manual checklist

## Shared type/trait signatures (authoritative — implementers import these verbatim)

### error.rs
```rust
pub type Result<T> = std::result::Result<T, AppError>;
#[derive(Debug, thiserror::Error)]
pub enum AppError {
  #[error("io: {0}")] Io(#[from] std::io::Error),
  #[error("sqlite: {0}")] Sqlite(String),
  #[error("transcription: {0}")] Transcription(String),
  #[error("cleanup: {0}")] Cleanup(String),
  #[error("config: {0}")] Config(String),
  #[error("audio: {0}")] Audio(String),
  #[error("platform: {0}")] Platform(String),
  #[error("cancelled")] Cancelled,
  #[error("main-thread proxy timeout")] MainThreadTimeout,
  #[error("{0}")] Other(String),
}
```

### domain/ids.rs
```rust
pub type ProjectId = String;           // matches registry.toml id
pub type SessionId = i64;
#[derive(Clone,Copy,PartialEq,Eq,Hash,Debug)] pub enum HotkeyId { RecordClipboard, RecordShell, CorrectLast, OpenHistory }
#[derive(Clone,Copy,PartialEq,Eq,Hash,Debug)] pub struct JobId(pub uuid::Uuid);
#[derive(Clone,Copy,PartialEq,Eq,Debug)] pub enum Mode { Clipboard, Shell, Serve } // sessions.mode
#[derive(Clone,Copy,PartialEq,Eq,Debug)] pub enum HotkeySource { Hotkey, Tray, Serve }
```

### domain/state.rs  (single source of truth for phase)
```rust
#[derive(Clone,PartialEq,Debug)]
pub enum Phase {
  Idle, Recording, Transcribing, Cleaning,
  CorrectingAwaitingInstructions, CorrectingRecordingInstr,
  CorrectingTranscribingInstr, CorrectingCleaning, Error,
}
#[derive(Clone,Debug)]
pub struct AppState {
  pub phase: Phase,
  pub active_project_id: Option<ProjectId>,
  pub active_project_name: Option<String>,
  pub last_session_id: Option<SessionId>,
  pub mode: Mode,                  // current pipeline mode
  pub elapsed_ms: u64,
  pub cancel_available: bool,
  pub health: Health,             // Ok/Degraded/Conflict/Setup
}
#[derive(Clone,Copy,PartialEq,Debug)] pub enum Health { Ok, Degraded, Conflict, Setup }
```
Indicator phase label mapping per FR-G3.2; pill is hidden in CorrectingAwaitingInstructions.

### domain/commands.rs  &  events.rs
```rust
pub enum Command {
  StartRecording(Mode), StopRecording, Cancel,
  SetActiveProject(Option<ProjectId>),
  OpenHistory, OpenSetup, CorrectLast,
  SubmitCorrection { instructions: String },
  StartDictateInstructions, StopDictateInstructions,
  Quit, QuitConfirmed,
  ServeTranscribe { /* audio + optional project path + oneshot reply */ },
}
pub enum UiEvent { SessionCommitted{session_id:i64}, CorrectionCommitted{session_id:i64,correction_id:i64},
  ActiveProjectChanged, Error{level:ErrorLevel, message:String} }
pub enum ErrorLevel { Info, Warn, Error }
```
`watch::Sender<AppState>` (latest) + `broadcast::Sender<UiEvent>` cap **256**.

### backends/mod.rs  (DI seam — actor holds `Arc<dyn …>`)
```rust
#[async_trait] pub trait TranscriptionBackend: Send + Sync {
  async fn transcribe(&self, audio: AudioBytes, ctx: &TranscriptionContext<'_>, cancel: CancellationToken) -> Result<RawTranscript>;
}
#[async_trait] pub trait CleanupBackend: Send + Sync {
  async fn clean(&self, input: CleanupInput<'_>, cancel: CancellationToken) -> Result<CleanupOutcome>;
}
pub enum CleanupOutcome { Ok{text:String}, Fallback{text:String,error:String}, Failed{error:String} }
pub struct TranscriptionContext<'a>{ pub vocabulary_prompt: Option<&'a str>, pub language_hint: Option<&'a str> }
pub struct CleanupInput<'a>{ pub raw_transcript:&'a str, pub config_snapshot:&'a RecordingConfigSnapshot,
  pub prompt_inputs: Option<&'a PersistedPromptInputs>, pub prior_clean: Option<&'a str>, pub refinement_instructions: Option<&'a str> }
pub struct AudioBytes(pub Vec<u8>); pub struct RawTranscript(pub String);
```
Mock impls (`FakeTranscriber`, `FakeCleanup`) live behind `#[cfg(test)]` in backends/mod.rs for actor tests (spec §16.1).

### platform/mod.rs traits — copy signatures from spec §8 verbatim.
All return `Result<…>` using `crate::error`. Provide `NoopX` fallbacks + a `MainThreadProxy`
(`mpsc::UnboundedSender<MainThreadCommand>` + oneshot replies; warn 500ms, hard timeout 2s).

## DI wiring (main.rs)
Construct `Arc<dyn TranscriptionBackend>`, `Arc<dyn CleanupBackend>`, platform backends, and
`HistoryStore` once; pass into `StateActor::new(...)`. Tests substitute fakes. NO global singletons.
Backends/platform are selected by `cfg(target_os)`: macOS uses `platform/macos`,
Linux uses the X11-oriented `platform/linux` set, and unsupported targets use
fallback building blocks so pure-logic tests can still compile. Linux deliberately
uses a no-op launch-agent backend; the Setup projection must omit launch-at-login
controls instead of presenting an action that cannot succeed.

## Testing (spec §16)
- actor unit tests: Command-in → (AppState, Vec<UiEvent>)-out with fakes (§16.1)
- sqlite bootstrap + wipe-and-recreate integration (§16.2, tests/)
- prompt-vector parity (§16.3, tests/fixtures/prompt-vectors/*.json, ≥1 over 256 KiB)
- audio normalize unit tests incl. FFT sine check, saturating clamp, 5.1 mixdown, sub-300ms discard (§16.4)
- serve HTTP acceptance with mocked backends (§16.4.1, 12 cases)
- tests/manual/RELEASE_CHECKLIST.md (§16.5)
```
