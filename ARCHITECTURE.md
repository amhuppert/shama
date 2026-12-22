# Shama implementation architecture

The behavior contract is [voice-to-text-gui-spec.md](voice-to-text-gui-spec.md); the visual reference is `shama-handoff/`. Shama is one resident process for one local user, with one active pipeline. History is disposable on schema changes. Credentials, project configuration, and TOML preferences survive history resets; stored hotkey bindings reset with history.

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

## Naming and paths

| Concern | macOS | Linux/X11 |
|---|---|---|
| app identity | crate/binary `shama`; bundle id / LaunchAgent label `com.alexhuppert.shama` | crate/binary `shama`; XDG directory `shama` |
| config | `~/Library/Application Support/Shama/` | `$XDG_CONFIG_HOME/shama/` (default `~/.config/shama/`) |
| logs | `~/Library/Logs/Shama/` | `$XDG_STATE_HOME/shama/logs/` (default `~/.local/state/shama/logs/`) |
| credential | Keychain service `shama`, account `openai` | Secret Service item for service `shama`, account `openai` |
| SQLite | `~/Library/Application Support/Shama/history.sqlite` | `$XDG_DATA_HOME/shama/history.sqlite` (default `~/.local/share/shama/history.sqlite`) |

## Ownership

`main.rs` composes services and owns egui/native UI objects. `Services` holds the platform handles, database, project catalog, configuration, and actor channels. There is no global service registry.

`actor/mod.rs` owns phase, readiness, active project, correction target, and admission to the hotkey pipeline. UI, tray, and hotkeys send `Command` values. Hotkeys send record-toggle intent; only the actor interprets the current phase. Shared command dispatch remains active during backend awaits, so project and readiness changes are not lost. History opens only after `HistoryRequested`; history mutations are admitted only while idle.

The actor publishes latest state through `watch` and discrete outcomes through `broadcast`. Phase predicates are exhaustive and cancel availability is derived. Correction failure has its own event; generic errors do not imply a failed correction. Clipboard success is explicit in result events. `WakeSender` wakes egui whenever deferred/background UI work is queued.

## Pipeline and resource lifetimes

A `RecordingJob` captures mode, project, configuration snapshot, and cancellation token. Snapshot files are read with a byte limit and one sentinel byte; an exhausted total budget prevents further reads. Project switches affect the next job.

`ActiveCapture` owns the capture session, samples, monotonic start, and duration limit. Native callbacks write to the bounded ring and latch stream/overflow failures. The actor drains periodically, stops at the normal/shell/instruction cap, and rejects unreliable audio. Stopping normalizes once and encodes directly to an owned WAV buffer. Uploads remain bounded in memory and move directly to `FieldDictation`; their undecoded duration is recorded as unknown (zero).

`actor/pipeline.rs` assembles prompts and applies outcome policy. A `PreparedCleanup` contains the exact system prompt, user prompt, model, and operation. Both execution and history use this value. Cleanup backends return text or an error; normal failures preserve raw text, while correction failures preserve the previous revision. A transcript without words ends the pipeline before cleanup (`domain/speech.rs`), because Claude answers an empty transcript instead of cleaning it.

`dictation.rs` owns HTTP dictation. It shares the actor's backends, resolver, history, and event channel, and holds no state of its own, so requests run concurrently and never touch the phase, clipboard, or correction target. The work is two futures: `listen` ends with the raw transcript and `write` with the cleaned text, which is what lets the server stream one before the other. Dropping either future is how a request is cancelled. `domain/field.rs` describes the destination field and `prompts/field.rs` turns it into prompts; on-screen text reaches Claude only.

`backends/openai.rs` resolves the key through its injected credential reader for each request. Saving a key updates actor readiness and works in the same launch. Environment fallback remains subject to the existing development gate.

`backends/claude_cli.rs` owns the child process group, stdin, stdout, and stderr under one deadline. Timeout/cancel drops pipe operations and escalates the whole group from SIGTERM to SIGKILL even if the leader has already exited. Reader/writer tasks are not detached. Linux uses stdin for the user prompt; macOS uses argv below its configured combined-size cap and stdin above it.

Clipboard delivery and history persistence are independent. A failed write does not discard produced text or advance `last_session_id`. If both delivery and saving fail, the UI retains the text in a recovery window. HTTP returns produced text with `sessionId: null` and `historySaved: false` when saving fails. Normal cleanup cancellation remains a successful raw fallback.

## Projects and history

`projects/catalog.rs` reads the registry, synchronizes SQLite project rows transactionally, then publishes a catalog. Removed entries keep their names and paths for historical display; restored entries become selectable again. Invalid reloads retain the previous catalog. Resolution, tray, indicator, and History share this lookup.

`history/store.rs` owns connection initialization, schema reset, metadata keys, and durable selection defaults. The default project is used only before an explicit selection; selecting no project is durable.

`history/queries.rs` owns writes, the latest-revision SQL rule, retention, and a paged History projection. One search query covers raw text, original clean text, correction instructions, and revisions. Filters distinguish all projects, no project, and a specific project. Collapsed rows omit large snapshot/prompt blobs. History loads 100 rows per page with an explicit Load more control; a request generation prevents stale searches replacing current results.

Retention runs at startup and daily when idle, retaining the current correction target. Explicit deletion clears a deleted target, and the actor refreshes its cached target after mutations. Store errors remain errors rather than masquerading as empty results.

## Platform and UI

`platform/clipboard.rs` uses arboard on supported desktop platforms. `platform/single_instance.rs` is shared Unix code. macOS provides the NSEvent hotkey monitor, LaunchAgent, notifications, and sound. `arm()` reports permission/unavailability to Setup and actor health. Worker notification/sound requests enqueue best-effort main-thread commands; concrete delivery does not enqueue again.

Linux uses X11 global hotkeys, freedesktop notifications, and a GTK/AppIndicator tray. Setup reports shortcut registration errors and omits launch-at-login. The root window provides recording controls when the tray or a recording shortcut is unavailable. A second launch asks the resident process to bring Setup forward.

The UI owns viewports. `OverlayPlacement` shares pill/toast placement and specialization. Other windows retain their different lifetime and focus policies. Current hotkey bindings supply displayed keycaps. Timestamps use local time; storage disclosures use the actual resolved database path.

The actor task has a small fatal-panic watcher. Expected failures recover through typed results. Unused supervisor policies, overlay/auto-insert traits, proxy deadlines, temporary audio transports, and speculative logging settings are removed.

## Validation

Behavior tests live with their modules; integration tests cover real local subprocesses, SQLite, HTTP, and egui rendering. No automated test needs a real microphone, Claude account, or OpenAI request. Actor tests use `FakeCapture` to feed the production ring/drain/encoder path.

`CommandCenter.json` registers bounded test, clippy, and format wrappers. Scope a TDD iteration to a single source file, for example `scripts/validate/test.sh src/actor/mod.rs`. Use `cctl validate run` once these commands are registered in the canonical project configuration. macOS privacy prompts, real audio devices, and Ubuntu desktop integration remain on-device release checks.
