# Voice-to-Text GUI — Design Specification

**Status:** Approved architecture; UI design phase pending; implementation not yet started.
**Audience:** Implementing engineer or agent picking up this project cold.
**Companion document:** `voice-to-text/PRODUCT_REQUIREMENTS.md` (existing TS CLI requirements — referenced throughout).

---

## 1. Overview

### 1.1 What we are building

A standalone, Rust-implemented, native macOS background app (with optional X11 Linux support) that **fully replaces** the current TypeScript voice-to-text CLI. The Rust app is the long-term home for all voice-to-text functionality; the TS CLI is retired once GUI v1 ships. The app is always running, mostly invisible, surfaces visible UI only in response to global hotkeys, and hosts the existing `serve` HTTP API alongside global-hotkey-driven recording in a single resident process.

### 1.2 Why we are building it

The current TS CLI works well but has three structural limitations:
1. **It is bound to one project at a time** — context resolution is anchored to the process working directory (FR7.3, FR7.6 of the existing PRD). You cannot have one daemon serving multiple projects.
2. **There is no history** — only `.voice-last.json` (single overwriting cache, FR5.12). Past transcriptions are unrecoverable.
3. **There is no correction loop** — if cleanup mangles a result, the only recovery is to re-record.

The Rust GUI removes all three limitations and adds always-on, low-footprint background presence with visible status feedback.

### 1.3 Non-goals

- Not a replacement for the existing per-project `voice.json` config format. The format is preserved verbatim.
- Not a redesign of the prompts, vocabulary, or instructions formats. (Locked in by user answer #1.)
- Not a migration off the Claude CLI cleanup path. v1 uses the exact current Claude CLI invocation contract. (Locked in by user answer #2.)
- Not a Wayland Linux release. Wayland is documented out of scope for v1.

**CLI replacement scope (explicit).** The Rust app "fully replaces" the TS CLI in the sense of *distribution and retirement* — once V1 ships, the TS CLI is the retired install path. The Rust V1 feature surface is: clipboard-mode hotkey recording, shell-command-mode hotkey recording (FR-G11), HTTP `serve` API (FR-G10), correction (FR-G7), project switching (FR-G4), and history (FR-G6). **File-output mode and auto-insert remain deferred** post-V1; they exist in the TS CLI but are not required for retirement because clipboard-mode covers the dominant TS use case and the deferred features can be added later behind their existing `voice.json` keys without architectural change.

**TS retirement gate (Phase 6 blocker).** Phase 6 must not retire the TS CLI install path until at least one of the following is true for each deferred mode:

- The mode is implemented in the Rust GUI and reaches functional parity with the TS CLI behavior, OR
- An explicit, documented in-product warning is shipped (in the Setup panel and in the release notes) telling users of that mode that they should remain on the legacy TS install path or migrate to clipboard mode.

The release-readiness review for Phase 6 must enumerate every TS-only `voice.json` key still in use on Alex's machine (and any other known installers) and confirm the corresponding migration story before the TS install instructions are removed from documentation. "Silently break a working TS workflow" is not an acceptable Phase 6 exit.

---

## 2. Objectives

| # | Objective | Success looks like |
|---|---|---|
| O1 | **Always-available background app** | Single Rust binary running at login on macOS, presenting a tray icon, listening for global hotkeys, idle CPU < 0.1%, idle RAM < 40 MB. |
| O2 | **Visible recording feedback** | On hotkey press, a small always-on-top indicator pill appears in < 50 ms showing elapsed time, then transitions through `Transcribing…` → `Cleaning…` → dismissed. The active project name is always visible on the pill. |
| O3 | **Project switching without cwd coupling** | Multiple projects registered at the app level; switching the active project takes one click in the tray menu; switching mid-transcription does not corrupt the in-flight job. |
| O4 | **Browsable transcription history** | All past sessions persisted in SQLite. Popover viewer with virtualized scroll, project filter, search, and per-row copy. |
| O5 | **Correctable cleanup** | After a transcription, the user can press a hotkey, dictate or type refinement instructions, and the cleanup step re-runs against the same raw transcription. Multi-step refinement is supported; revisions are linked, not destructive. |
| O6 | **Ultra-high performance & low memory** | Native Rust, no webview, no embedded runtime. End-to-end latency dominated by network API calls (which Rust cannot speed up) rather than local processing. |
| O7 | **macOS first, X11 Linux best-effort** | Architecture supports Linux via swappable backends. Linux never forces architectural compromises on the macOS path. |

---

## 3. Tech Stack (locked)

| Layer | Choice | Notes |
|---|---|---|
| Language | Rust (stable, 2021 edition) | — |
| Async runtime | `tokio` | Powers state actor, HTTP, SQLite |
| GUI | `eframe` / `egui` (≥ 0.24, multi-viewport) | Pure-Rust, ephemeral viewports, decorationless windows |
| Audio capture | `cpal` | CoreAudio on macOS; ALSA/PulseAudio on Linux |
| Audio encoding | `hound` | WAV (16 kHz, mono, 16-bit PCM — matches existing FR2.2) |
| Global hotkeys | `global-hotkey` | macOS + X11 |
| Tray / menu bar | `tray-icon` | Cross-platform tray with menu items |
| macOS native bindings | `objc2` (+ `core-foundation`) | NSPanel for indicator, launchd plist writes |
| HTTP client | `reqwest` (rustls feature) | No OpenSSL; smaller binary |
| Storage | SQLite via `tokio-rusqlite` | Single file; FTS5 added later if needed |
| App-level config | `serde` + `toml` + SQLite `app_meta` | TOML `registry.toml` for project list; TOML `preferences.toml` for user-facing preferences (retention, default project); TOML `settings.toml` for operational tunables (timeouts, server bind, prompt caps, verbose logging); SQLite `app_meta` for pure runtime/machine-detected state (see § 4.0.3) |
| Per-project config | **Existing `voice.json` format** | Preserved verbatim; no migration |
| Clipboard | `arboard` | Cross-platform |
| Logging | `tracing` + `tracing-subscriber` + `tracing-appender` | Structured, async-aware; rotating file logs for diagnostics |
| Subprocess | `tokio::process::Command` | For exact current Claude CLI invocation (see § 6) |
| Packaging (macOS) | `cargo-bundle` → `.app`; codesign + notarize | Required for mic + Input Monitoring permissions |

### Rejected with reasons

| Alternative | Reason for rejection |
|---|---|
| Tauri | Webview overhead unjustified for tiny resident UI; pulls in JS tooling we don't want. |
| Slint | Real contender but adds DSL friction; revisit only if egui text rendering is inadequate for history viewer. |
| GPUI (Zed) | Unstable API; effectively macOS-only today. |
| Iced | Smaller ecosystem for tray and multi-window patterns. |
| Native Cocoa throughout | Too much code for too little gain. |
| Swift shell around Rust core | **Not v1.** Doubles toolchain & debugging surface. Reserved only as last-resort fallback if Rust-native macOS integration hits an intractable edge case during prototyping. If `eframe` specifically becomes inadequate, the fallback is Slint or GPUI — not a second language. |
| Direct Anthropic API for cleanup | **Not v1.** Shelling to `claude -p` is locked in for v1 (user answer #2) to preserve exact existing behavior. The `CleanupBackend` trait allows migration later. |
| Local Whisper (`whisper-rs`) | Not v1. Hosted OpenAI `gpt-4o-transcribe` matches existing FR3.1. `TranscriptionBackend` trait allows migration later. |
| Auto-insert at cursor | **Not v1** (user answer #5). The `AutoInsertBackend` trait exists structurally so it can be added later behind Accessibility permission. |

---

## 4. Requirements

The existing TypeScript CLI remains the behavior reference only where this document explicitly says the GUI inherits a behavior. GUI v1 intentionally narrows several CLI surfaces.

### 4.0 Relationship to the existing TypeScript PRD

| Existing area | GUI v1 disposition |
|---|---|
| Audio format and max duration | **Inherited.** 16 kHz, mono, 16-bit PCM WAV; 300 s default maximum for normal dictation. |
| OpenAI transcription | **Inherited.** `gpt-4o-transcribe` with the existing vocabulary prompt construction. |
| Cleanup prompt and fallback | **Inherited.** Same prompt assembly, Claude CLI invocation semantics, and raw-transcription fallback on cleanup failure. |
| `voice.json` schema | **Inherited for parsing.** No schema migration. Keys unsupported by GUI v1 are accepted and ignored with a warning, not treated as invalid. |
| Clipboard output | **Inherited.** Successful normal recordings copy the latest cleaned text to the system clipboard. |
| File output mode | **Deferred.** Existing `fileHotkey` and `outputFile` are parsed for compatibility but not active in GUI v1. |
| Shell-command mode | **In scope for v1.** The GUI honors shell-mode hotkeys and prompts (see FR-G11 and § 4.0.1). Shell-mode hotkey bindings are configurable in the resident GUI; per-project `shellHotkey` values are ignored with a warning because hotkeys are app-level. |
| Auto-insert at cursor | **Deferred.** Existing `autoInsert` is accepted but ignored in GUI v1. |
| Terminal fallback input | **Not applicable.** The GUI is a resident background app; permissions failures use notifications/settings UI instead of terminal input. |
| CLI argument layer for recordings | **Not applicable.** Individual recordings are driven by app state and settings, not per-recording CLI args. |
| Server mode | **In scope for v1.** The single resident GUI process hosts the existing `serve` HTTP API behavior alongside global hotkeys at the same time (FR-G10). The TS `serve` subcommand is retired with the rest of the TS CLI. |
| TS installer requirements | **Superseded.** GUI packaging uses a codesigned macOS app bundle and LaunchAgent. The TS CLI is retired; there is no parallel install path. |

### 4.0.1 `voice.json` compatibility table

All current TS config keys are valid input to the Rust parser. Unknown future keys are preserved in the cached raw config for diagnostics and ignored with a warning.

| Key | GUI v1 behavior |
|---|---|
| `hotkey` | Parsed; ignored with warning. Global OS hotkeys are app-level settings in the resident GUI, not project-local `voice.json` state. |
| `fileHotkey` | Parsed; ignored with warning because file mode is deferred. |
| `shellHotkey` | Parsed; ignored with warning. Shell-mode hotkeys are app-level configurable settings in the resident GUI, not project-local. |
| `contextFile` | Supported for cleanup prompt context; accumulates across config layers. |
| `vocabularyFile` | Supported for OpenAI transcription prompt and cleanup prompt vocabulary section; accumulates across config layers. |
| `instructionsFile` | Supported for cleanup prompt additional instructions; accumulates across config layers. |
| `shellContextFile` | Supported for shell-mode cleanup prompt context; accumulates across config layers. |
| `shellVocabularyFile` | Supported for shell-mode transcription prompt and cleanup prompt vocabulary section; accumulates across config layers. |
| `shellInstructionsFile` | Supported for shell-mode cleanup prompt additional instructions; accumulates across config layers. |
| `outputFile` | Parsed; ignored with warning because file mode is deferred. |
| `claudeModel` | Supported for normal cleanup. |
| `shellClaudeModel` | Supported for shell-mode cleanup. |
| `autoInsert` | Parsed; ignored with warning because auto-insert is deferred. |
| `beepEnabled` | **Supported in v1** via `FeedbackSoundBackend` (§ 8). When `true` (matches existing TS CLI default), the app plays short feedback sounds at recording-start, recording-stop, cleanup-fallback, and error-notification boundaries (see § 6 sound mapping). When `false`, no sounds play. macOS impl uses `AudioServicesPlaySystemSoundID` with built-in system sound IDs so no audio assets ship with the binary. |
| `notificationEnabled` | Supported. |
| `terminalOutputEnabled` | Parsed; ignored with warning in resident GUI mode. |
| `maxRecordingDuration` | Supported for normal dictation. |

### 4.0.2 Runtime dependencies and credentials

The app depends on two external resources that must be present and discoverable at launch:

1. **OpenAI API key.** Read from the macOS Keychain under service `voice-to-text-gui`, account `openai`. On first launch the Setup panel prompts for the key and writes it to the Keychain. The key is never persisted to disk in plaintext. The env var `OPENAI_API_KEY` is honored as a fallback only in development launches: debug builds, or release builds started with `VOICE_TO_TEXT_DEV_ENV_FALLBACK=1`. Production launches read the Keychain and ignore `OPENAI_API_KEY` unless that explicit development gate is present. A production first launch may show the standard Keychain access prompt before recording is possible.
2. **`claude` CLI binary.** Resolved by:
   1. Reading `app_meta.claude_path` if set (absolute path stored from Setup/Settings).
   2. Otherwise probing `$PATH` from the LaunchAgent environment.
   3. Otherwise probing common install locations (`/opt/homebrew/bin/claude`, `/usr/local/bin/claude`, `~/.local/bin/claude`, `~/.claude/local/claude`).
   The first successful probe is recorded to `app_meta.claude_path` to short-circuit subsequent launches. Setup/Settings can override or clear this value.

**Dependency severity.**

- Missing or invalid OpenAI API key is a hard setup blocker. Recording and correction instruction dictation are disabled until the key is configured because transcription cannot run.
- Missing or invalid `claude` is **not** a hard blocker for normal recording. The tray enters a degraded "cleanup unavailable" state; normal recording remains available and produces raw transcription output with `status = 'cleanup_fallback'`. Correction cleanup is disabled while `claude` is unavailable because corrections depend on re-running cleanup.

**Fix-dependencies panel.** If a hard blocker or degraded dependency exists at launch, the tray icon enters a setup/degraded state and clicking it surfaces a "Fix dependencies" panel listing each item with an actionable resolution (set API key, locate `claude` binary, clear cached path, re-run self-test, etc.).

### 4.0.3 First-launch Setup flow

Phase 2 ships a minimal **Setup** surface distinct from the broader Phase 6 Settings window. Setup is required because several v1 features depend on permissions and credentials before the app can function.

First-launch sequence:

1. Acquire the single-instance lock (FR-G1.5). If another instance owns it, bring that instance forward if possible or exit without starting a second resident app.
2. Show Setup if any required item is missing.
3. Request/check microphone permission; denial disables recording and shows the System Settings path.
4. Request/check Input Monitoring/global-hotkey permission; denial leaves hotkeys unavailable and opens the Rebind/permissions panel.
5. Request/check notification permission; denial keeps notifications disabled but does not block recording.
6. Prompt for the OpenAI API key and write it to Keychain.
7. Probe or locate the `claude` binary; if unavailable, enter degraded raw-transcript mode as described above.
8. Install/check LaunchAgent status.
9. Offer first project registration or allow `(no project)` operation using global config only.

The broader Phase 6 Settings window owns long-term preferences such as hotkey customization, default project, retention policy controls, max-duration controls, and Claude path editing. Phase 4 still includes the storage-path display and retention controls it needs for history management.

**App-level settings.** Resident-app settings live in three stores, separated by *audience* (who edits it), *lifecycle* (how often it changes), and *load policy* (when it is read):

1. **SQLite `app_meta`** — pure runtime state and machine-detected values, mutated by the app itself: `schema_version`, `last_active_project_id`, `last_session_id`, `hotkeys_json` (versioned binding map; see FR-G2.1), `claude_path` (auto-detected probe cache), `cleanup_prompt_transport` (Phase-0-validated transport selected at startup), `launch_at_login_status` (system-detected). The user never edits `app_meta` directly; values change as a side effect of using the app (Setup, Rebind UI, tray menu, autoprobing).

2. **`preferences.toml`** — user-facing preferences. Located at `~/Library/Application Support/voice-to-text/preferences.toml` (macOS) / `$XDG_CONFIG_HOME/voice-to-text/preferences.toml` (Linux). Keys here are the things the Phase 6 Settings UI will eventually toggle (and that knowledgeable users can hand-edit in v1): retention policy (`retention.mode`, `retention.max_age_days`, `retention.max_sessions`), default project id, notification preferences (subject to OS permission), and whether the plaintext-history disclosure has been acknowledged. UI-mutable in spirit; hand-edited in v1.

3. **`settings.toml`** — operational tunables only, never UI-mutable: all durations, network timeouts, retry policy, server bind address/port/CORS origin (`serve.*`), prompt-size caps, verbose-logging gates, main-thread proxy timeouts, registry polling interval, and log rotation limits. Located at `~/Library/Application Support/voice-to-text/settings.toml` (macOS) / `$XDG_CONFIG_HOME/voice-to-text/settings.toml` (Linux). The TOML file is the **only** way to change these values; the Settings UI does not surface them in v1 or Phase 6. This separation keeps a single source of truth per value and keeps the user-facing Settings UI focused on user-facing choices rather than operational knobs.

Both TOML files are read once on app startup. On parse failure, the app falls back to compiled-in defaults and surfaces the parse error in the Fix-dependencies panel; it does not crash. Per-key defaults live in code, so missing keys are equivalent to absent. Hot-reload is not v1; values change on next launch.

**Reload asymmetry, by design.** `registry.toml` (FR-G4.3) is polled by mtime every 5 seconds by default (`registry.poll_interval_ms = 5000`) while idle so users can add/remove projects without restart — the user expects "edit the file, see the project in the tray within seconds." `preferences.toml` and `settings.toml` are read only at startup because (a) changing a timeout or retention policy mid-recording would have surprising semantics, and (b) keeping the load policy explicit and predictable matters more than the convenience of live reload for tunables that change rarely. The Settings UI in Phase 6 will write through to these files and then prompt the user to relaunch when the change requires it.

**`maxRecordingDuration` precedence (and other scalar `voice.json` overrides).** `voice.json` per-project values override the app-level defaults from `settings.toml`. The resolution order for a scalar `voice.json` key like `maxRecordingDuration` is: local `voice.json` → global `~/.voice/voice.json` → `settings.toml` (e.g., `recording.max_duration_ms`) → compiled-in default. This means a project may shorten or lengthen its own max-duration without changing `settings.toml`, and the app-level cap is the floor when no per-project value is set. The shell-mode equivalent (`recording.shell_max_duration_ms`) follows the same chain. See § 4.0.4 for the file-list-key vs scalar-key rules.

These settings are separate from `voice.json`; switching active projects must never silently change global OS hotkeys or credentials.

### 4.0.4 Config resolution algorithm

For each `voice.json`-controlled key (`contextFile`, `vocabularyFile`, `instructionsFile`, `claudeModel`, etc.), the resolved value is the union of two sources, in order:

1. **Global** — `~/.voice/voice.json` if present (existing TS convention).
2. **Local** — the active project's `voice.json` resolved via the registry (FR-G4.2).

Resolution rules:

- **File-list keys** (`contextFile`, `vocabularyFile`, `instructionsFile`) accumulate: global entries first, local entries appended. Duplicates by resolved absolute path are removed, preserving the first occurrence.
- **Scalar keys** (`claudeModel`, `maxRecordingDuration`, `notificationEnabled`, …) follow local-wins-over-global. Unset locally falls back to global; unset in both falls back to the coded default. Hotkey-like keys are parsed for compatibility but ignored by the resident GUI because global OS hotkeys are app-level settings.
- **Path expansion** — all paths are expanded for `~` and environment variables, then canonicalized via `fs::canonicalize` when the file exists. Non-existent paths skip canonicalization but are still expanded.
- **File contents capture** — when building a `RecordingConfigSnapshot`, the *contents* of resolved files are captured by value (with the size caps from § 5.4), not just the paths. This makes snapshots reproducible even if the file is later edited.
- The `FileSource` enum is reduced to `Global | Local`. The TS CLI's per-invocation override layer (`Specified` / `CliEquivalent` variants) is not present in the resident GUI; if a future feature needs per-recording overrides, a new variant is added then.

### 4.1 Functional Requirements

#### FR-G1: Always-on background process
- FR-G1.1: One Rust binary, no daemon/UI split, and no internal daemon/UI IPC. The only intentional external communication surfaces are the single-instance Unix-domain socket (FR-G1.5) and the optional localhost HTTP API (FR-G10).
- FR-G1.2: Installed as a `LaunchAgent` on macOS (plist at `~/Library/LaunchAgents/com.alexhuppert.voice-to-text.plist`); starts at login. The bundle/agent identifier (`com.alexhuppert.voice-to-text`) **must be locked at the Phase 2 exit gate**, not Phase 6, because Phase 2 ships the LaunchAgent installer and the single-instance UDS path (FR-G1.5) both depend on the label being stable. Phase 6 owns codesigning + notarization, not the identifier choice. Once Phase 2 exits, the label is treated as an externally-observable name and cannot be changed without a documented breaking upgrade (uninstall old LaunchAgent → install new one) in release notes.
- FR-G1.3: Process exposes a tray icon at all times when running.
- FR-G1.4: Process exits cleanly on SIGINT / SIGTERM / tray-menu "Quit" — cancelling in-flight jobs, flushing SQLite, dismissing viewports.
- FR-G1.5: The app enforces single-instance execution with a **Unix-domain socket** at `$TMPDIR/com.alexhuppert.voice-to-text/instance.sock` (macOS) / `$XDG_RUNTIME_DIR/voice-to-text/instance.sock` (Linux). The socket is intentionally placed in a short runtime directory rather than `~/Library/Application Support/...` because macOS `sockaddr_un.sun_path` is short enough that long home-directory paths can fail to bind. The runtime directory is created `0700` when possible. UDS is chosen over PID/lock files to eliminate the well-known stale-lock failure modes (process crashes leaving a PID file, NFS/iCloud-synced paths returning ambiguous lock state, PID reuse on long-uptime machines). Implementation:
  - On startup, attempt to `bind()` the socket. Success: become the resident instance and begin `accept()` loop for FocusRequest messages from second launches.
  - Bind failure with `EADDRINUSE`: attempt `connect()` to verify a live listener. On connect success, send a `FocusRequest`, then exit 0. On connect failure (stale socket from a crashed previous run), `unlink()` the socket file and retry `bind()` once.
  - A second launch must never register hotkeys, open UI, or write to SQLite as a separate resident process. The FocusRequest message tells the resident instance to bring its Setup window forward (or no-op if none is appropriate). The second launch then exits 0 cleanly.
  - FocusRequest wire format is one newline-terminated UTF-8 JSON object: `{"type":"focus_request","reason":"second_launch","pid":12345}`. Unknown fields are ignored; invalid JSON is logged and dropped.
  - The resident instance `unlink()`s the socket on graceful shutdown (SIGINT/SIGTERM/Quit). Crash recovery relies on the bind-failure-then-stale-detect path above.
  - Development runs (`cargo run`) must report when the LaunchAgent instance already owns the socket. The reported message must include the command to stop the LaunchAgent (`launchctl unload ~/Library/LaunchAgents/com.alexhuppert.voice-to-text.plist`) so the developer can take over the socket without guesswork. See § 11 Phase 2 exit criteria.

#### FR-G2: Global hotkeys
- FR-G2.1: Default app-level hotkeys:
  - Record (clipboard mode) — **Control+Option+Space**.
  - Shell-command mode record — **Control+Option+S**.
  - Correct last result — **Control+Option+R**.
  - Open history viewer — **Control+Option+V**.
  These defaults intentionally do not preserve the TS CLI's `F9` default because `F9`, `Cmd+Shift+V`, and `Cmd+Shift+R` collide with common macOS/system/application shortcuts. Setup validates each default on the user's machine and opens the Rebind panel if any accelerator is reserved, denied by permissions, or already owned.

  **All hotkeys are user-configurable.** The V1 configurable hotkey set is enumerated below; any future hotkey added in later phases joins this set.

  | HotkeyId | Purpose | Default |
  |---|---|---|
  | `record_clipboard` | Start/stop normal recording (clipboard pipeline) | Control+Option+Space |
  | `record_shell` | Start/stop shell-command-mode recording | Control+Option+S |
  | `correct_last` | Open correction window for last session | Control+Option+R |
  | `open_history` | Open history viewer | Control+Option+V |

  Each hotkey can be rebound or cleared (unbound) from the Rebind/Settings UI. Cleared hotkeys leave the feature reachable via tray menu only. Bindings are persisted to `app_meta.hotkeys_json` as a **versioned** envelope:

  ```json
  {
    "version": 1,
    "bindings": {
      "record_clipboard": "Ctrl+Alt+Space",
      "record_shell":     "Ctrl+Alt+S",
      "correct_last":     "Ctrl+Alt+R",
      "open_history":     "Ctrl+Alt+V"
    }
  }
  ```

  All four V1 HotkeyIds are *always* present in `bindings`. This guarantees the Settings UI can enumerate the full configurable set by reading the stored map alone, without consulting a separate "known HotkeyId" list. The project quick-switch HUD is not implemented in v1 and has no v1 HotkeyId; adding it later is a normal hotkey envelope version bump.

  On read: if `version` is missing or unknown, the app discards the stored value, restores defaults, and posts a notification ("Your hotkey configuration was reset because it was saved by an incompatible version"). On unknown extra `bindings` keys: ignore with a `tracing` warning (forward-compat with later versions). On accelerator parse failure for any single binding: keep the rest, leave that binding as `null`, and surface a Rebind UI entry for the affected HotkeyId.

  Per-project `voice.json` hotkey keys (`hotkey`, `shellHotkey`, `fileHotkey`) are not honored — hotkeys are global app-level state. File-mode and auto-insert hotkeys are not in the V1 set because those modes themselves are deferred (see § 1.3 note on CLI replacement scope).

  Hotkeys are **press-to-toggle**: a single key-down event drives the state transition (start recording / stop recording), matching the existing TS CLI semantics. Push-to-talk (hold to record, release to stop) is not v1; it would require key-up detection and is left for a future configurable mode.
- FR-G2.2: Hotkeys are registered via `HotkeyBackend`; they survive sleep/wake and screen-locker transitions.
- FR-G2.3: During normal `Recording`, only the record hotkey stops recording and advances to transcription. Correction/history hotkeys are ignored with a notification "recording in progress".
- FR-G2.4: During normal `Transcribing` or `Cleaning`, the record, correction, and history hotkeys are all ignored with a notification "still processing". Cancellation in these states is not a hotkey — it is the Cancel control on the indicator (FR-G3.6) and the tray-menu Quit confirmation flow (FR-G9.4). The state actor never accepts a hotkey-driven state change while a job is in progress.
- FR-G2.5: During correction-instruction recording, only the correction hotkey or the correction window's Stop button stops the sub-recording. The record/history hotkeys are ignored with a notification "refinement recording in progress".
- FR-G2.6: The correction hotkey is unregistered when no persisted `last_session_id` points to a valid session in SQLite. If a platform backend cannot dynamically unregister, the chord remains registered but only focuses a notification explaining that no correctable session exists.
- FR-G2.7: The history hotkey behavior in non-idle states is defined by the state/event table in § 5.3; it must never implicitly stop a recording.
- FR-G2.8: Hotkey registration failure (e.g., another running app already owns the chord; macOS Input Monitoring permission denied) does not crash the app. Each failed registration produces:
  - A persistent notification with the failing chord and likely cause (permission, conflict).
  - A red badge on the tray icon and a "Hotkey conflicts" entry in the tray menu.
  - A minimal **Rebind panel** (Phase 2 scope, see § 11) listing each configured hotkey, its registration status (`OK` / `Failed: <reason>`), and a "Re-record chord" affordance that captures a new accelerator. Persisting a new chord retries registration immediately.

  Hotkeys that fail to register are not silently disabled; the affected feature reports a clear UI state (e.g., "Record hotkey unavailable — open Setup to re-bind").

#### FR-G3: Recording indicator
- FR-G3.1: A small, decorationless, transparent egui viewport appears within 50 ms of state entering `Recording`. To meet this target, the indicator viewport is created at app startup and kept hidden/offscreen until needed; cold-spawn timing is not relied on.
- FR-G3.2: Indicator displays:
  - Elapsed recording time (mm:ss, updated at ≥ 5 Hz).
  - Phase label from this table:
    | State | Label |
    |---|---|
    | `Recording` | `Recording` |
    | `Transcribing` | `Transcribing` |
    | `Cleaning` | `Cleaning` |
    | `Correcting::RecordingCorrInstr` | `Refining` |
    | `Correcting::TranscribingCorrInstr` | `Refining` |
    | `Correcting::Cleaning` | `Refining` |
  - **Active project name, always visible** (user answer #4) — dim text, truncated if long.

  The indicator is **not** shown during `Correcting::AwaitingInstructions`. That sub-state is interactive (the user is typing or about to dictate); the correction window is the focused user-facing surface and a separate floating pill saying `Refining` would be misleading because no work is actually in progress. The indicator is shown/dismissed on entry to / exit from the three Refining sub-states above.
- FR-G3.3: On macOS, the viewport is wrapped in an `NSPanel` (status-bar level, non-activating, all-Spaces).
- FR-G3.4: Indicator auto-dismisses when state returns to `Idle`.
- FR-G3.5: Position: top-center of primary display (configurable later). On macOS the app observes display-configuration changes and recomputes the primary-display position every time the indicator is shown, so lid close/open or monitor changes cannot strand the panel off-screen. **Notch handling.** On MacBook Pro displays with a sensor housing notch, the indicator's vertical origin must respect `NSScreen.safeAreaInsets.top` so the pill does not render under or be clipped by the notch. On non-notched displays the inset is zero and the indicator anchors to the menu-bar baseline (standard `NSStatusBar.systemStatusBar.thickness`). Phase 0 verifies this on a real notched display.
- FR-G3.6: Indicator includes a Cancel control during `Recording`, `Transcribing`, `Cleaning`, and the three Refining sub-states (`Correcting::RecordingCorrInstr`, `Correcting::TranscribingCorrInstr`, `Correcting::Cleaning`). The Cancel control's semantics are state-specific per the § 5.3 hotkey/state table and the "Durable attempt lifecycle" section that follows it:
  - During `Recording`: Cancel **discards** the in-progress audio without transcribing it. The record hotkey remains the way to **stop-and-process**; Cancel is the way to **stop-and-throw-away**. This separation matches the § 5.3 row for Recording (`Discard recording, record cancelled, return Idle`).
  - During `Transcribing` and refinement-instruction transcribing: Cancel aborts the HTTP request and writes a `cancelled` attempt row.
  - During normal `Cleaning`: Cancel preserves the already-produced raw transcript as `cleanup_fallback` rather than silently discarding it.
  - During correction `Cleaning`: Cancel writes a `cancelled` `correction_attempts` row and never mutates the base `sessions` row.

#### FR-G4: Project context — first-class app state
- FR-G4.1: Per-project config files remain in the existing `voice.json` format. No schema changes. (User answer #1.)
- FR-G4.2: An **app-level registry** at `~/Library/Application Support/voice-to-text/registry.toml` enumerates registered projects:
  ```toml
  [[project]]
  id = "ai-resources"
  name = "AI Resources"
  voice_json = "~/code/ai-resources/voice.json"   # explicit path
  # OR
  [[project]]
  id = "side-thing"
  name = "Side Thing"
  project_root = "~/code/side-thing"              # voice.json discovered at root
  ```
- FR-G4.3: Registry is human-editable. A SQLite `projects` table caches resolved entries; refreshed on startup and by lightweight mtime polling every 5 seconds by default (`registry.poll_interval_ms`) while the app is idle or when the tray menu opens. No file-watching crate is required for v1.
- FR-G4.4: `voice.json` files are themselves cached with file-mtime invalidation; edits picked up on next recording without app restart.
- FR-G4.5: The **active project** is held in the state actor and persisted as `app_meta.last_active_project_id` in SQLite (so it survives restarts). There is no separate `state.json` in v1.
- FR-G4.6: Project switching is a one-click radio-style menu in the tray icon. (UI surface for switching is otherwise deferred to the UI design phase.)
- FR-G4.7: `null` active project is permitted; sessions recorded without an active project are stored with `project_id = NULL`.
- FR-G4.8: Registry validation rules:
  - Duplicate project IDs are invalid; the later entry is ignored with a warning.
  - A project entry must specify exactly one of `voice_json` or `project_root`.
  - If `project_root` is specified, the voice config path is exactly `<project_root>/voice.json`. The GUI does not walk upward from arbitrary cwd like the TS CLI because the registry entry is already the explicit project boundary.
  - `~` and environment variables are expanded; paths are canonicalized when possible.
  - Missing or invalid `voice.json` marks the project unavailable but does not delete history.
  - Removing a project from `registry.toml` sets `projects.removed_at`; history continues to display the stored project name with a "removed" badge.
  - **Re-appearance:** if a previously removed project (matching `id`) reappears in `registry.toml`, the registry sync sets `removed_at = NULL` and refreshes `name` / `voice_json_path` from the new entry. History rows linked to that project automatically lose the "removed" badge. No history rewrite is required; the badge is rendered from the live `removed_at` value at query time.
  - Tray project radio list shows only non-removed, valid projects plus "None"; history filters include removed projects.

#### FR-G5: Transcription pipeline (parity with existing tool)
- FR-G5.1: Audio capture: 16 kHz, mono, 16-bit PCM, encoded to WAV (matches FR2.2/FR2.3).
- FR-G5.2: Transcription via `OpenAI gpt-4o-transcribe`, with vocabulary prompt built from existing `voice.json` `vocabularyFile` resolution semantics. `contextFile` is **not** sent to OpenAI as the transcription prompt in v1.
- FR-G5.3: Cleanup via subprocess to the `claude` binary resolved from the app launch environment. The cleanup model is configurable via existing `voice.json` `claudeModel`; there is no existing `voice.json` key for a custom Claude binary path.
- FR-G5.4: Cleanup prompt construction reuses existing `voice.json` `contextFile`, `vocabularyFile`, and `instructionsFile` resolution semantics (matches current TS behavior).
- FR-G5.5: On cleanup failure (CLI missing, non-zero exit, empty output, timeout, or user choosing "Stop cleanup and keep raw"), raw transcription is used as fallback (matches FR4.7). The cleanup backend returns an explicit fallback outcome carrying the raw text and error, so the actor can persist `status = 'cleanup_fallback'`, `cleanup_fallback = 1`, and the diagnostic message. A missing cold-start `claude` binary therefore degrades normal recording to raw-transcript output instead of blocking recording.
- FR-G5.6: Output goes to system clipboard. Auto-insert is **not** in v1 (user answer #5).
- FR-G5.7: Maximum recording duration: 300 s default (matches FR2.4). The app-level fallback is configurable via the TOML settings file (`recording.max_duration_ms`; shell mode uses `recording.shell_max_duration_ms` per FR-G11.7), but `voice.json.maxRecordingDuration` still overrides that fallback via the precedence chain in § 4.0.3.
- FR-G5.8: Temp audio files are deleted after processing, including on error.
- FR-G5.9: Recordings shorter than 300 ms of captured audio are discarded with a notification and no session row.
- FR-G5.10: If transcription fails, an attempt row/status is stored for diagnostics, but no successful session is created and `last_session_id` is unchanged.
- FR-G5.11: OpenAI transcription request timeouts and retries (all values configurable via the TOML settings file, § 4.0.3; no UI in v1):
  - **Connect timeout:** default 10 seconds (TCP + TLS handshake). Key: `transcription.connect_timeout_ms`.
  - **Total request timeout:** default 120 seconds (covers upload + transcription). Key: `transcription.total_timeout_ms`.
  - **Retry policy:** default retry the request **once** on `5xx`, `408`, or `429` responses. The retry adds a 500 ms jittered backoff unless a `429` response includes `Retry-After`, in which case the retry honors that header up to the total request timeout. No retry on `4xx` other than `408`/`429` (those are caller-side errors that retry will not fix). Keys: `transcription.retry_attempts`, `transcription.retry_backoff_ms`.
  - **Cancellation:** at any point during connect/upload/wait, the user-visible Cancel control aborts the HTTP request via the `CancellationToken` and the request future is dropped (closing the connection).
  - Timeout, retry, and cancel events are logged via `tracing` for diagnostics.
- FR-G5.12: Prompt-size budgets:
  - Transcription prompt hard cap: **8 KiB UTF-8** after vocabulary assembly. Terms beyond the cap are omitted with a `tracing` warning and a session diagnostic.
  - Cleanup prompt soft cap: **256 KiB UTF-8** for argv transport (§ 6). Larger prompts use the large-prompt transport path and record the chosen transport in `app_meta.cleanup_prompt_transport`.
  - Resolved file capture defaults: **256 KiB per file** and **4 MiB total per recording config snapshot**. Truncation sets `content_truncated = true` and records a diagnostic.

#### FR-G6: History
- FR-G6.1: Every non-discarded attempt writes durable history state (see schema § 7):
  - **Normal recordings:** successful sessions and cleanup fallbacks are stored in `sessions`; transcription failures and cancellations are stored with non-`ok` `status` for diagnostics. Sub-300 ms accidental recordings are discarded without a row.
  - **Corrections:** every correction attempt is recorded in `correction_attempts` (status: `ok` / `cleanup_failed` / `transcribe_failed` / `cancelled`), including the source instructions and error message when applicable. Successful revisions also write a row to `corrections` (one row per successful revision). The `corrections` table contains only successful revisions; the `correction_attempts` table is the durable diagnostic record for both successes and failures.
- FR-G6.2: History viewer popover opens on hotkey or tray-menu item.
- FR-G6.3: Viewer uses virtualized scroll (`egui::ScrollArea::show_rows`); supports thousands of rows without perf degradation.
- FR-G6.4: Each row shows: timestamp, project name badge, status, cleaned-text preview (truncated when available), copy button for cleaned text when available. Expand reveals: full cleaned text, raw transcription, all correction revisions, failure/cancel reason, and copy buttons for each available text.
- FR-G6.5: Filtering by project; search via escaped, case-insensitive `LIKE` initially, across raw text, clean text, correction instructions, and revised correction text. Search is debounced in the UI. FTS5 virtual table added if/when needed.
- FR-G6.6: Audio is **not** stored on disk by default. Audio retention is a future opt-in feature.
- FR-G6.7: History viewer supports delete-session and clear-history actions in v1. Clearing history deletes sessions/corrections and resets `app_meta.last_session_id`.
- FR-G6.8: The Phase-4 history UI exposes a local retention policy (`forever` by default; optional max age/count) and clearly displays the SQLite storage path. The broader Settings window can later host the same controls in Phase 6.

#### FR-G7: Cleanup correction (in scope for v1, user answer #3)
- FR-G7.1: Correction hotkey (default Control+Option+R) opens a small input window.
- FR-G7.2: The input window pre-fills with the **latest revision** of the target session's cleaned text for reference (read-only) and offers:
  - **A typed-instructions text field** — type refinement instructions ("don't strip the 'um's", "this is a name not a verb").
  - **A "Dictate instructions" button** — kicks off a nested recording flow (see § 4.1 FR-G7.5) so the user can speak the refinement.
- FR-G7.2.a: "Latest revision" is computed via the query pattern in § 7 (window-function select): it is the most recent `corrections.revised_clean_text` if any, falling back to `sessions.clean_text`. The pre-fill is sourced from this resolved value, not from `sessions.clean_text` unconditionally.
- FR-G7.3: The correction target is the persisted **global `last_session_id`**. It is not inferred from current clipboard contents and is not scoped by active project. The correction window displays the target session timestamp/project before submission. Correcting an arbitrary older history row is deferred.
- FR-G7.4: The cleanup call carries `{raw_transcription, previous_cleaned_text, refinement_instructions, config_snapshot_from_original_session}`. The original recording config snapshot is loaded from the session's persisted `config_snapshot_json` or equivalent prompt inputs. The transcription endpoint is **not** called again for the original audio.
- FR-G7.5: **Voice refinement (nested recording flow):**
  - State machine uses the `Correcting::AwaitingInstructions` sub-state (§ 5.3) as the rendezvous between typed and dictated instruction paths.
  - Pressing "Dictate instructions" enters a sub-recording. Indicator pill shows `Refining` phase label.
  - Stopping that recording transcribes via `OpenAI gpt-4o-transcribe` (no cleanup pass on the instruction itself).
  - Correction-instruction dictation has a default 60 s maximum duration; configurable via the TOML settings file (`correction.instruction_max_duration_ms`). There is no `voice.json` key for this.
  - The resulting transcribed instruction is shown in the correction window for review/edit before submit. (User can edit before sending — this avoids "I said X but it heard Y" frustration.)
- FR-G7.5.a: Correction-instruction transcription **reuses the original session's vocabulary prompt** (sourced from the persisted `config_snapshot_json` / `prompt_inputs_json`). The active-at-correction-time project's vocabulary is *not* used, because the user is correcting prior output and any unusual terms in their instructions are likely the same domain vocabulary used in the original recording. If the original session has no persisted vocabulary (e.g., legacy row written before § 7 added the columns), the instruction transcription runs with no vocabulary prompt.
- FR-G7.5.b: If the original session lacks persisted prompt inputs/config snapshot for any reason (e.g., older session written before the schema added those columns, or a row imported from an external source), correction degrades explicitly:
  - If raw transcription and latest clean text are present, typed correction can run with no project context after warning the user that original context was not retained.
  - Dictated correction instructions run with no vocabulary prompt unless a persisted transcription prompt is available.
  - If raw transcription is absent, correction is disabled for that session.
- FR-G7.5.c: Sessions whose project was removed from `registry.toml` remain correctable as long as the session's raw transcription and persisted prompt inputs/config snapshot still exist. Correction uses the by-value snapshot from the original session, not the live registry entry.
- FR-G7.5.d: `transcribe_failed` rows are not correctable in v1, even if `raw_text` contains a partial transcript for diagnostics. A correctable session must have `status = 'ok'` or `status = 'cleanup_fallback'`, non-null `raw_text`, and a latest clean text.
- FR-G7.6: On submit, cleanup is re-run. On `CleanupOutcome::Ok`, a row is inserted into `corrections` linked to the original session and the clipboard is replaced with the revised text. On `CleanupOutcome::Failed`, the app writes `correction_attempts.status = 'cleanup_failed'`, writes no `corrections` row, leaves clipboard unchanged, preserves `app_meta.last_session_id`, and keeps the latest revision unchanged.
- FR-G7.7: Multi-step refinement: pressing the correction hotkey again after a correction operates on the *latest revision* of the same session. (i.e. correction targets latest revision, not original cleaned text.)
- FR-G7.8: The correction window can be cancelled before dictation/transcription/cleanup starts with no durable row. Once a dictated-instruction recording, instruction transcription, or correction cleanup has started, cancellation writes `correction_attempts.status = 'cancelled'` and does not mutate the base `sessions` row.
- FR-G7.9: After a successful normal session or correction, `app_meta.last_session_id` is updated to the base session ID. It is hydrated on startup and validated before enabling the correction hotkey.

#### FR-G8: Tray menu
- FR-G8.1: Tray icon present whenever the app is running.
- FR-G8.2: Menu items (minimum):
  - Active project: radio list of registered projects + "None".
  - Open history viewer.
  - Open Setup.
  - Quit.
- FR-G8.3: Tray menu reflects current state (e.g. disabled "Open history viewer" while recording is fine; "Quit" cancels in-flight job with confirmation).

#### FR-G9: Cancellation and shutdown
- FR-G9.1: User-visible Cancel is available from the indicator during `Recording`, `Transcribing`, `Cleaning`, and the three Refining sub-states. Per FR-G3.6, Cancel during `Recording` means **discard** (the record hotkey remains the stop-and-process action).
- FR-G9.2: Cancel requests the job's `CancellationToken`, stops pending network/subprocess work where possible, dismisses transient UI, and returns to `Idle`. Persistence is state-specific:
  - Recording or transcribing cancellation records `status = 'cancelled'` when enough metadata exists and preserves the prior `last_session_id`.
  - Normal cleanup cancellation stops cleanup only, writes `status = 'cleanup_fallback'`, sets `clean_text = raw_text`, copies the raw transcript to the clipboard, and updates `last_session_id`.
  - Correction cleanup cancellation writes `correction_attempts.status = 'cancelled'`, writes no `corrections` row, and preserves the base session.
- FR-G9.3: Tray-menu Quit during recording asks whether to discard the recording and quit. It does not stop-and-process implicitly.
- FR-G9.4: Tray-menu Quit during processing asks whether to cancel the in-flight job and quit. If the current state is normal `Cleaning` and raw text already exists, accepting the confirmation follows the same durable behavior as the indicator Cancel control: write `status = 'cleanup_fallback'`, copy raw text to the clipboard, then quit. It does not discard already-produced raw text.

#### FR-G10: HTTP server mode (in scope for v1)
- FR-G10.1: The single resident GUI process exposes the existing TS `serve` HTTP API behavior over localhost. The server runs in-process on the same Tokio runtime as the state actor and global hotkeys; there is no second process and no internal daemon/UI IPC.
- FR-G10.2: The HTTP server and global hotkeys operate concurrently in one Rust process. Both input sources route through the same state actor; **exactly one audio pipeline may be active at a time across hotkey, shell, and serve requests.** A request that arrives while a pipeline is active is rejected synchronously with HTTP `409 Conflict` and the body `{"error":"recording or transcription already in progress","state":"<current state>"}`. Hotkey presses that arrive while a serve-initiated pipeline is active are no-ops with the same notification semantics defined in § 5.3 ("recording in progress" / "still processing").
- FR-G10.3: **HTTP API compatibility and intentional drift.** V1 keeps the TS `serve` endpoint paths, request fields, default bind, status-code classes, and CORS defaults, but intentionally changes the `POST /transcribe` success response shape. Response headers, internal logging strings, and timing are implementation details:
  - `POST /transcribe` — multipart form. Fields: `audio` (binary, required, the WAV payload), `projectPath` (string, optional — resolves to a registered project or falls back to per-request `RecordingConfigSnapshot` built from that path). **Breaking response-shape change from TS `serve`:** the TS server returned `200 application/json { "text": "<cleaned text>" }`; Rust GUI v1 returns `200 application/json { "rawText": "...", "cleanText": "...", "status": "ok" | "cleanup_fallback", "sessionId": <int> }` and intentionally does not include the legacy `text` field. Clients must read `cleanText` instead. Errors: `400` (missing/invalid `audio`), `409` (concurrent attempt, FR-G10.2), `5xx` (transcription/cleanup pipeline failure mapped to `{ "error": "...", "status": "transcribe_failed" | "cleanup_failed" }`).
  - `GET /health` — additive-compatible with TS `serve`: `200 application/json { "status": "ok", "version": "<semver>", "activeJob": "<state>" | null }`. Existing clients that read `status` and `version` continue to work; `activeJob` is new.
  - `OPTIONS *` — CORS preflight: `Access-Control-Allow-Origin: *` by default (or `serve.cors_allow_origin` if configured), `Access-Control-Allow-Methods: POST, GET, OPTIONS`, `Access-Control-Allow-Headers: Content-Type`.
  - Temp-file lifecycle: any temp audio created by the request handler is removed on success, error, and cancellation paths (same guarantee as the hotkey pipeline, NFR-G8).
  - `projectPath` resolution: matches TS `serve` behavior — if the path is a registered project, use its `voice.json`; otherwise resolve `voice.json` at that path as a one-off snapshot without mutating the registry.
  - Verbose logging gate: a TOML `serve.verbose_logging` boolean (default off) enables request/response tracing via `tracing`; bodies are redacted by character count (matching § 6 redaction rules).
  - Drift policy: the `POST /transcribe` response-shape break is recorded in § 14. If any other observable API behavior is intentionally changed during implementation, § 14 records the diff so clients of the TS `serve` API know what to update.
- FR-G10.4: The server bind address and port are configurable via the TOML settings file (`serve.bind_address`, `serve.bind_port`). The default `serve.bind_address` is **`127.0.0.1`** (loopback only). The default `serve.bind_port` mirrors the TS CLI default.
- FR-G10.4.a: **Security model (loopback-only by default, no authentication).** The HTTP server has no authentication, no API key check, wildcard CORS by default, and no rate limiting. Anyone who can send a packet to the bind address can post audio for transcription and spend the user's OpenAI quota. With the default loopback bind, this includes local processes and browser pages running on the user's machine that can reach `127.0.0.1`. This is an explicit v1 compatibility trade-off: the defaults stay aligned with TS `serve` so existing local clients keep working. The user can disable the server with `serve.enabled = false` or change CORS with `serve.cors_allow_origin`, but no authentication is added automatically in v1.

  If `serve.bind_address` is set to anything other than `127.0.0.1` / `::1` / a Unix-domain socket path, the app:
  1. Logs a `WARN` via `tracing` naming the configured address.
  2. Surfaces a persistent "HTTP server exposed beyond loopback" entry in the Fix-dependencies panel and a tray badge.
  3. Posts a notification at startup explaining the implication ("anyone on your network can use this API to transcribe audio with your OpenAI key").
  4. Does **not** add authentication automatically. Adding auth (bearer token, mTLS, etc.) is a deferred feature; the v1 stance is "if you turn this on, you understand what you are doing."

  Bind failures (port in use, permission denied for low ports) follow FR-G10.8. Loopback is enforced only by the default value, not by code that rejects non-loopback configurations.
- FR-G10.5: The server is **enabled by default** so the Rust GUI replaces the TS `serve` subcommand on first launch — otherwise existing `serve` API clients would silently break when users migrate. A TOML setting (`serve.enabled = false`) disables the server entirely.
- FR-G10.6: Server-initiated recordings use the active project's `RecordingConfigSnapshot` exactly as hotkey-initiated recordings do, **unless** the request supplies `projectPath`. When `projectPath` is supplied, a per-request snapshot is built (matching TS `serve` behavior) and the active project is not changed. If the supplied path does not match a registered project, the request does **not** mutate the registry; any resulting `sessions` row has `project_id = NULL`, while the persisted snapshot still carries `voice_json_path` and any displayable path/name metadata for history detail.
- FR-G10.7: Server-initiated recordings write `sessions` rows with `mode = 'serve'`, the same status semantics as hotkey-initiated recordings (`ok` / `cleanup_fallback` / `transcribe_failed` / `cancelled`), and the same persisted prompt inputs / config snapshot. History rows for unregistered `projectPath` requests render a "serve path" hint from the snapshot rather than a project badge.
- FR-G10.8: Bind failures (port already in use, permission denied) surface in the Fix-dependencies panel and as a tray badge; they do not crash the app, and global hotkeys continue to work. If binding the default port fails, the app probes `GET /health` on that port. If the response matches legacy TS `serve` (`{ "status": "ok", "version": ... }` without the GUI-only fields), the Fix-dependencies panel says "legacy TS serve is already running on this port" and offers to keep the GUI server disabled or stop the legacy process; other bind failures use the generic diagnostic path.
- FR-G10.9: V1 `POST /transcribe` produces normal (clipboard-pipeline) output only — there is no shell-mode HTTP entry point in V1. Shell mode is hotkey-only in V1. Adding `mode=shell` to the HTTP form is reserved for a post-V1 follow-up.

#### FR-G11: Shell-command mode (in scope for v1)
- FR-G11.1: Shell-command mode reuses the existing TS CLI shell-mode prompt assembly: `shellContextFile`, `shellVocabularyFile`, `shellInstructionsFile`, and `shellClaudeModel` resolve via the same global+local layering as their non-shell siblings (§ 4.0.4).
- FR-G11.2: Pressing the shell-record hotkey (default Control+Option+S, configurable per FR-G2.1) starts a recording whose pipeline is `Recording → Transcribing → Cleaning (shell prompt set)`. Indicator phase labels are reused from § FR-G3.2; the indicator shows the active project plus a `shell` mode badge.
- FR-G11.3: The cleanup step uses the same Claude CLI invocation contract (§ 6) but with the shell-mode prompt set and `shellClaudeModel` when configured.
- FR-G11.4: Output goes to the system clipboard like normal recordings. Auto-execution of the resulting shell command is **not** in v1 — clipboard-only — matching the v1 scope decision for auto-insert.
- FR-G11.5: Shell-mode recordings write `sessions` rows with `mode = 'shell'`. History viewer filters and badges reflect this mode.
- FR-G11.6: Correction (FR-G7) applies to shell-mode sessions on the same terms as normal sessions; the persisted `config_snapshot_json` / `prompt_inputs_json` captures the shell-mode prompt set so correction reproduces it.
- FR-G11.7: Maximum shell-mode recording duration defaults to the same value as normal recording and is configurable via the TOML settings file. A separate setting is provided so shell mode can have a tighter cap if desired.

### 4.2 Non-Functional Requirements

| # | Requirement |
|---|---|
| NFR-G1 | Idle RAM ≤ 40 MB, measured with the prewarmed indicator viewport, uploaded fonts/textures, configured-but-not-armed audio stream, tray icon, and Tokio runtime loaded. |
| NFR-G2 | Idle CPU ≤ 0.1% on Apple Silicon. |
| NFR-G3 | Time from hotkey press to audio capture start ≤ 30 ms. The implementation strategy is a **configured-but-not-armed `cpal` stream**: the input device is opened and the stream object is constructed at app startup or on project-change but `stream.play()` is *not* called until the hotkey fires. The first sample is then captured within one buffer cycle. Phase 0 measures actual hotkey-to-first-sample latency on a real device; if 30 ms is unachievable, an approved revised target is recorded in § 11 Phase 0 exit notes. |
| NFR-G4 | Time from state entering `Recording` to indicator visible ≤ 50 ms. |
| NFR-G5 | Binary size ≤ 25 MB stripped (release build, LTO on, rustls). |
| NFR-G6 | No blocking I/O on UI thread. SQLite, network, subprocess all async via Tokio. |
| NFR-G7 | No crash on any single API failure, missing dependency, or permission denial. Graceful fallbacks throughout (matches the spirit of existing NFR2). |
| NFR-G8 | All temp files cleaned up, including on error paths. |
| NFR-G9 | Cleanup config validation (`voice.json` schema) prevents malformed settings from causing runtime errors; warnings are shown via `NotificationBackend`. |
| NFR-G10 | History writes are durable (SQLite `WAL` mode, `synchronous = NORMAL`). |

---

## 5. Architecture

### 5.1 Process model

**One Rust binary, single process, multi-viewport.** No daemon/UI split and no internal daemon/UI IPC. This is a deliberate architectural commitment: if `eframe` is ever inadequate, we replace `eframe`, not introduce a second process or a second language. The single-instance UDS and the HTTP server are external surfaces, not an internal UI/daemon split.

```
┌──────────────────────────────────────────────────────────────┐
│ voice-to-text-gui  (single Rust binary, Tokio runtime)       │
│                                                              │
│  Inputs                                                      │
│   ├── HotkeyBackend         ──┐                              │
│   ├── Audio (cpal)          ──┤                              │
│   └── Tray events           ──┼──► State Actor (mpsc queue)  │
│                               │      Idle / Recording /      │
│                               │      Transcribing / Cleaning │
│                               │      Correcting (+sub:       │
│                               │        AwaitingInstructions, │
│                               │        RecordingCorrInstr,   │
│                               │        TranscribingCorrInstr,│
│                               │        Cleaning)             │
│                               │      Error                   │
│                               │      + active_project_id     │
│                               │      + last_session_id       │
│                               │                              │
│                               ├─► watch::Sender<AppState>    │
│                               └─► broadcast::Sender<UiEvent> │
│                                       │                      │
│  Outputs (state actor calls into)     ▼                      │
│   ├── TranscriptionBackend  ─┐  Viewports (egui, on-demand): │
│   ├── CleanupBackend         │   • Tray menu (live)          │
│   ├── ClipboardBackend       │   • Recording indicator       │
│   ├── NotificationBackend    │     (NSPanel on macOS)        │
│   ├── (AutoInsertBackend)    │   • History popover           │
│   └── SQLite (tokio-rusqlite)│   • Correction window         │
│                              │   • Settings                  │
└──────────────────────────────────────────────────────────────┘
```

### 5.2 Module layout

```
voice-to-text-gui/
├── Cargo.toml
├── src/
│   ├── main.rs                 -- bootstrap: tokio runtime, eframe app
│   ├── app/
│   │   ├── mod.rs
│   │   ├── controller.rs       -- state actor
│   │   ├── state.rs            -- enum + transitions
│   │   ├── commands.rs         -- Command enum (input to actor)
│   │   ├── events.rs           -- UiEvent enum (output broadcast)
│   │   └── job.rs              -- RecordingJob, CorrectionJob structs
│   ├── audio/
│   │   ├── capture.rs          -- cpal stream management
│   │   └── encode.rs           -- WAV via hound
│   ├── backends/
│   │   ├── mod.rs              -- TranscriptionBackend, CleanupBackend traits
│   │   ├── openai.rs           -- gpt-4o-transcribe impl
│   │   └── claude_cli.rs       -- shell to `claude -p`
│   ├── projects/
│   │   ├── registry.rs         -- registry.toml read/write
│   │   ├── voice_json.rs       -- per-project voice.json schema (Zod-equivalent: serde + validator)
│   │   ├── cache.rs            -- mtime-invalidated cache
│   │   └── snapshot.rs         -- RecordingConfigSnapshot (immutable, by value)
│   ├── history/
│   │   ├── schema.sql
│   │   ├── store.rs            -- tokio-rusqlite wrapper
│   │   └── queries.rs          -- typed query helpers
│   ├── platform/
│   │   ├── mod.rs              -- trait definitions
│   │   ├── macos/
│   │   │   ├── hotkey.rs
│   │   │   ├── overlay.rs      -- NSPanel via objc2
│   │   │   ├── clipboard.rs    -- arboard wrapper
│   │   │   ├── launch_agent.rs
│   │   │   └── notification.rs
│   │   └── linux/              -- X11 impls (best-effort)
│   ├── ui/
│   │   ├── mod.rs
│   │   ├── tray.rs
│   │   ├── indicator.rs        -- recording pill
│   │   ├── history.rs          -- popover
│   │   ├── correction.rs       -- correction window
│   │   └── settings.rs
│   └── config.rs               -- app config + paths
└── platform/                   -- (alternative: keep platform/ as a workspace crate)
```

### 5.3 State machine

```
                  ┌───────────────────────────────────────┐
                  │                                       │
                  ▼                                       │
        ┌─────────────────┐                               │
   ┌───►│      Idle       │◄──────────────────────────┐   │
   │    └────────┬────────┘                           │   │
   │             │ hotkey:record                      │   │
   │             ▼                                    │   │
   │    ┌─────────────────┐  hotkey:stop or maxDur    │   │
   │    │    Recording    ├─────────────┐             │   │
   │    └─────────────────┘             │             │   │
   │           timer→indicator          ▼             │   │
   │                          ┌─────────────────┐     │   │
   │                          │  Transcribing   ├─err─┤   │
   │                          └────────┬────────┘     │   │
   │                                   │ ok           │   │
   │                                   ▼              │   │
   │                          ┌─────────────────┐     │   │
   │                          │    Cleaning     ├─err─┤   │
   │                          └────────┬────────┘     │   │
   │                                   │ ok           │   │
   │                                   ▼              │   │
   │             ┌─►  clipboard set, session inserted │   │
   │             │   last_session_id updated  ────────┘   │
   │             │                                        │
   │             │                                        │
   │   hotkey:correct (only if last_session exists)       │
   │             │                                        │
   │             ▼                                        │
   │    ┌────────────────────────────┐                    │
   │    │ Correcting                 │                    │
   │    │  ├─ AwaitingInstructions   │  user can:         │
   │    │  │   (typed or dictate)    │   - type, submit   │
   │    │  ├─ RecordingCorrInstr     │   - dictate (sub-recording)
   │    │  ├─ TranscribingCorrInstr  │   - cancel         │
   │    │  └─ Cleaning               │                    │
   │    └────────────┬───────────────┘                    │
   │                 │ ok                                 │
   │                 ▼                                    │
   │   clipboard replaced, correction row inserted        │
   │   linked to original session ────────────────────────┘
   │
   └── On any err: log via tracing, NotificationBackend, record failed status
       when appropriate, return to Idle.
       last_session_id is preserved across errors so correction is still possible.
```

#### Hotkey and command behavior by state

| State | Record hotkey | Correct hotkey | History hotkey | Cancel | Quit |
|---|---|---|---|---|---|
| `Idle` | Start normal recording | Open correction if valid `last_session_id`; otherwise disabled | Open history | No-op | Quit |
| `Recording` | Stop recording and process | Ignore + notify `recording in progress` | Ignore + notify `recording in progress` | Discard recording, record `cancelled`, return `Idle` | Confirm discard and quit |
| `Transcribing` | Ignore + notify `still processing` | Ignore + notify `still processing` | Ignore + notify `still processing` | Cancel job, record `cancelled`, return `Idle` | Confirm cancel and quit |
| `Cleaning` | Ignore + notify `still processing` | Ignore + notify `still processing` | Ignore + notify `still processing` | Stop cleanup, persist raw transcript as `cleanup_fallback`, return `Idle` | Confirm cancel cleanup, persist raw transcript as `cleanup_fallback`, then quit |
| `Correcting::AwaitingInstructions` | Ignore + notify `correction in progress` | Focus correction window | Ignore + notify `correction in progress` | Cancel correction, no row written | Confirm cancel and quit |
| `Correcting::RecordingCorrInstr` | Ignore + notify `refinement recording in progress` | Stop refinement recording and transcribe instructions | Ignore + notify `refinement recording in progress` | Discard refinement recording, write cancelled attempt, return to `AwaitingInstructions` | Confirm discard and quit |
| `Correcting::TranscribingCorrInstr` | Ignore + notify `still processing` | Ignore + notify `still processing` | Ignore + notify `still processing` | Cancel instruction transcription, write cancelled attempt, return to `AwaitingInstructions` | Confirm cancel and quit |
| `Correcting::Cleaning` | Ignore + notify `still processing` | Ignore + notify `still processing` | Ignore + notify `still processing` | Cancel correction cleanup, write cancelled attempt, no correction row written | Confirm cancel and quit |

History opens only from `Idle` in v1. Copy buttons never change `last_session_id`.

#### Durable attempt lifecycle

The UI state machine and SQLite writes use the same attempt boundaries:

- **Normal recording attempt starts** when captured audio reaches the 300 ms minimum. Sub-300 ms recordings are accidental and write no row.
- **Recording/transcription cancellation** before usable raw text exists writes `sessions.status = 'cancelled'` only if enough metadata exists to make the diagnostic row useful; `last_session_id` is unchanged.
- **Transcription failure** writes `sessions.status = 'transcribe_failed'`, leaves `clean_text` null, and does not update `last_session_id`. In v1, a `transcribe_failed` row is never correctable, even if a backend happens to return partial raw text for diagnostics; the correction flow only targets rows with `status = 'ok'` or `status = 'cleanup_fallback'`.
- **Cleanup success** writes `sessions.status = 'ok'`, `clean_text`, prompt inputs/config snapshot, and updates `last_session_id`.
- **Cleanup failure or cleanup cancellation after raw text exists** writes `sessions.status = 'cleanup_fallback'`, `clean_text = raw_text`, `cleanup_fallback = 1`, and updates `last_session_id`.
- **Correction attempt starts** when the user starts dictated-instruction recording, starts instruction transcription, or submits typed/dictated instructions for cleanup. Merely opening or editing the correction window writes no row.
- **Correction cancellation/failure after attempt start** writes a `correction_attempts` row with `status = 'cancelled' | 'transcribe_failed' | 'cleanup_failed'` and never mutates the base `sessions` row. Correction cleanup failure leaves the clipboard unchanged, writes no `corrections` row, preserves `last_session_id`, and leaves the latest revision unchanged. The correction window should stay open with the failed instructions and a retry affordance unless the user explicitly closes it.
- **Correction success** writes both `correction_attempts.status = 'ok'` and a successful `corrections` row, then updates clipboard and keeps `last_session_id` pointing at the base session ID.

### 5.4 Concurrency: `RecordingJob` snapshot

The state actor creates an immutable `RecordingJob` at the moment `Recording` is entered. All subsequent pipeline stages operate on this snapshot, not on live state. This prevents project switches mid-flight from corrupting in-progress transcriptions.

The recording always carries a non-null `RecordingConfigSnapshot`. When no project is active, `project_id`, `project_name`, and `voice_json_path` are null, but global `~/.voice/voice.json` context/vocabulary/instructions still resolve into the snapshot. This avoids losing global config semantics for `(no project)` recordings.

```rust
#[derive(Clone)]
pub struct RecordingJob {
    pub job_id: Uuid,
    pub config_snapshot: RecordingConfigSnapshot,
    pub started_at: Instant,
    pub audio_format: AudioFormat,
    pub transcription_backend: TranscriptionBackendId,
    pub cleanup_backend: CleanupBackendId,
    pub hotkey_source: HotkeySource,
    pub cancel: CancellationToken,
}

#[derive(Clone)]
pub struct RecordingConfigSnapshot {
    pub project_id: Option<ProjectId>,
    pub project_name: Option<String>,
    pub voice_json_path: Option<PathBuf>,
    pub raw_voice_config: Option<serde_json::Value>,
    pub context_files: Vec<ResolvedFileSnapshot>,
    pub vocabulary_files: Vec<ResolvedFileSnapshot>,
    pub instructions_files: Vec<ResolvedFileSnapshot>,
    pub claude_model: Option<String>,
    pub max_recording_duration: Duration,
    pub correction_max_recording_duration: Duration, // from correction.instruction_max_duration_ms; default 60s
}

#[derive(Clone)]
pub struct ResolvedFileSnapshot {
    pub path: PathBuf,
    pub source: FileSource,       // Global | Local (see § 4.0.4)
    pub content: String,
    pub content_truncated: bool,
}
```

A separate `CorrectionJob` follows the same pattern for the correction flow, carrying a reference (by session_id) to the original session and an optional pre-recorded instruction transcription. For reproducible correction, the `RecordingConfigSnapshot` (or exact prompt inputs derived from it) is persisted with the session. File contents are captured with a default cap of **256 KiB per file** and **4 MiB per snapshot**; if a file exceeds the limit, content is truncated with `content_truncated = true` and a warning is stored in the session diagnostics.

### 5.5 Main-thread ownership

The app is single-process, but not every handle can move freely across threads.

- The `eframe` event loop, tray menu construction/updates, `NSPanel` operations, AppKit calls, and UserNotifications calls are main-thread pinned on macOS.
- `cpal::Stream` is treated as thread-affine and owned by the audio component that created it.
- The Tokio state actor owns durable state and backend orchestration, but it does not directly mutate main-thread UI/platform handles.
- Main-thread-only platform implementations satisfy `Send + Sync` trait boundaries by sending commands to a main-thread proxy, not by making raw OS handles `Send`.
- UI viewports emit actor commands through channels. The egui update loop polls latest state and discrete events, then calls `ctx.request_repaint()` or viewport-specific repaint APIs as needed.

**Main-thread proxy implementation.** The proxy is a Tokio `mpsc::UnboundedSender<MainThreadCommand>` shared by trait implementations. Each `MainThreadCommand` is a discriminated enum carrying a request payload and a `tokio::sync::oneshot::Sender<Result<Reply>>`. The eframe update loop drains this channel at the start of each tick (`try_recv` in a loop until empty), executes each command on the main thread, and responds via the oneshot. Trait implementations `.await` the oneshot receiver, surfacing platform results back to caller tasks.

Operations awaited from an async context emit a `tracing` warning after a default **500 ms** and have a hard timeout default of **2 seconds**; both are configurable via the TOML settings file (`main_thread_proxy.warn_after_ms`, `main_thread_proxy.hard_timeout_ms`). On hard timeout the call returns a `MainThreadTimeout` error rather than blocking indefinitely (e.g., if the eframe loop is stuck inside a slow user paint). Timeouts are logged via `tracing` and surfaced as `UiEvent::Error { level: Warn, ... }`. The proxy never blocks the eframe loop on Tokio work — every command handler must complete quickly on the main thread.

### 5.6 UI state and event delivery

The actor owns:

- `tokio::sync::watch::Sender<AppState>` for latest-value state such as phase, elapsed time, active project, and cancel availability.
- `tokio::sync::broadcast::Sender<UiEvent>` for discrete events such as session committed, correction committed, and errors.

Events include:

```rust
pub enum UiEvent {
    SessionCommitted { session_id: i64 },
    CorrectionCommitted { session_id: i64, correction_id: i64 },
    Error { level: ErrorLevel, message: String },
}
```

UI viewports never call backends directly; they only emit `Command`s back to the actor and consume latest state plus `UiEvent`s. The state actor is the single source of truth.

`UiEvent` uses a bounded broadcast channel with capacity **256**. Broadcast lag is expected under slow or hidden viewports; any consumer that receives `RecvError::Lagged` must discard incremental assumptions and refresh from durable state (`watch` state and SQLite query helpers). Events are hints to refresh UI, not the only source of truth for committed sessions/corrections.

**Repaint wakeups.** The main egui app keeps a registry of open viewport `egui::Context` handles. A lightweight repaint pump listens for `watch::Receiver::changed()` and broadcast events, then requests repaint on every relevant open viewport. Viewports must not rely on user interaction to notice actor state changes; Recording/Transcribing/Cleaning labels and correction-window updates repaint from actor notifications alone.

### 5.7 Audio pipeline

The `cpal` capture stream uses the device's native sample rate, channel count, and sample format. Normalization to the OpenAI-required format (16 kHz, mono, 16-bit PCM) happens in `audio/normalize.rs`, **not** in the capture callback (which must remain real-time-safe):

1. **Capture.** `cpal` pushes device-native frames into a lock-free SPSC ring buffer sized for ~5 s of audio at the configured device rate to absorb consumer stalls. The capture callback only pushes — no allocation, no blocking, no logging.
2. **Drain & convert.** A Tokio task drains the ring buffer and converts samples:
   - **Channel** — stereo or multi-channel is mixed down to mono by averaging samples per frame (no spatial mixing).
   - **Sample format** — `f32`/`i24`/etc. are converted to `i16` with **saturating clamp** at ±`i16::MAX` (no wrap-around, no silent clipping). Saturation events are counted in `prompt_inputs.diagnostics`.
   - **Sample rate** — resampled to 16 kHz via `rubato::SincFixedIn` (sinc resampler, low-latency preset; higher-quality preset opt-in later).
3. **Encode.** `hound::WavWriter` writes the normalized PCM as WAV to an in-memory buffer. If the recording exceeds an in-memory threshold (default 16 MB ≈ 8 min of 16 kHz mono i16), the writer falls back to a `tempfile::NamedTempFile` that is deleted on drop.
4. **Fallback path.** If a device's native format cannot be coerced (e.g., extremely high sample rate, unsupported sample format), the app falls back to opening the device at a `cpal` request of 16 kHz / mono / `i16` directly. If `cpal` cannot honor a 16 kHz request, recording fails with a notification "audio device incompatible" and no session row is written.

**Overflow policy.** If the ring buffer cannot accept new frames because the drain task has fallen behind, the app must never silently drop oldest or newest audio. It records a diagnostic `audio_buffer_overflow`, stops capture, writes a failed/cancelled attempt row when enough metadata exists, notifies the user that the recording could not be trusted, and returns to `Idle`.

**Device and sleep resilience.**

- The macOS implementation observes default-input-device changes and rebuilds the configured-but-not-armed stream while idle.
- If the selected input device is removed or changes mid-recording, the app stops capture, records an explicit device-lost diagnostic, notifies the user, and returns to `Idle` without producing a misleading transcript.
- The macOS implementation observes sleep/wake notifications. Sleep during recording or processing cancels the in-flight job with a clear diagnostic; wake rebuilds audio devices and hotkey registrations as needed.
- `Correcting::AwaitingInstructions` survives sleep/wake because no audio, network request, or cleanup subprocess is active; the correction window remains open and refocuses on wake if possible.
- The overlay backend observes display-configuration changes and recenters the indicator before every show.

### 5.8 Supervision and failure containment

The single-process commitment means an unrecovered panic terminates the app. Supervision policy keeps recoverable errors as `Result`s and treats panics as fatal (no in-process resurrection):

- **Expected errors** (`tokio` send/recv failures, decoded API errors, file I/O errors, subprocess non-zero exits, `CancellationToken` triggers) flow as `Result::Err` through the state actor. The actor logs via `tracing`, retries only where explicitly defined (FR-G5.11), and transitions to a recovery state with `status = 'transcribe_failed' | 'cleanup_fallback' | 'cancelled'`. The actor itself never panics on expected failures.
- **Async task supervision.** Every long-lived `tokio::spawn` (state actor, audio drain, network/subprocess pipelines, SQLite executor) is owned through a `JoinHandle` held by a supervisor task. The supervisor `.await`s these handles in a `tokio::select!` loop; an `Err(JoinError)` (panic in the task) is classified:
  - **State actor task panic — fatal.** Supervisor logs the panic, attempts a clean SQLite flush, and exits with non-zero status so launchd restarts the app.
  - **Pipeline task panic (audio drain / OpenAI HTTP / Claude CLI / SQLite write) — degraded.** Supervisor transitions the state machine to `Idle`, surfaces `UiEvent::Error { level: Error, ... }`, and marks the current normal session attempt (if any) with `status = 'cancelled'` plus an error message identifying the panicked component. During correction flows, it writes/updates `correction_attempts.status = 'cancelled'` and never overwrites the original successful `sessions` row.
- **Launchd restart.** The LaunchAgent plist is configured with `KeepAlive = { Crashed = true, SuccessfulExit = false }` so a fatal exit triggers automatic restart within seconds. Repeated rapid crashes back off via launchd's default throttle; the app does not attempt in-process panic recovery because partially-owned platform handles (`NSPanel`, `cpal::Stream`, tray icon) cannot be cleanly rebuilt from within a poisoned process.
- **Diagnostic bundle (Phase 6).** Settings exposes a "Generate diagnostic bundle" button that gathers the most recent `tracing` log file, the SQLite `app_meta` table, registry metadata, and the last N `sessions`/`correction_attempts` error rows into a single zip for user-driven bug reports.

**Log files and rotation.** File logging uses `tracing-appender` rolling daily by default. Logs live under `~/Library/Logs/voice-to-text/` (macOS) / `$XDG_STATE_HOME/voice-to-text/logs/` (Linux). Operational settings: `logging.max_files` default 7, `logging.full_sensitive_payloads` default false. The "Clear history" action rotates the active log file immediately by closing the current non-blocking writer and opening a new file; it does not delete old logs beyond the normal retention cap.

---

## 6. Backends (pluggable pipeline)

```rust
#[async_trait]
pub trait TranscriptionBackend: Send + Sync {
    async fn transcribe(
        &self,
        audio: AudioBytes,
        ctx: &TranscriptionContext,
        cancel: CancellationToken,
    ) -> Result<RawTranscript>;
}

pub struct TranscriptionContext<'a> {
    pub vocabulary_prompt: Option<&'a str>,   // built from voice.json vocabulary files
    pub language_hint: Option<&'a str>,
}

#[async_trait]
pub trait CleanupBackend: Send + Sync {
    async fn clean(
        &self,
        input: CleanupInput<'_>,
        cancel: CancellationToken,
    ) -> Result<CleanupOutcome>;
}

pub enum CleanupOutcome {
    Ok { text: CleanedText },
    Fallback { text: CleanedText, error: CleanupError },
    Failed { error: CleanupError },
}

pub struct CleanupInput<'a> {
    pub raw_transcript: &'a str,
    pub config_snapshot: &'a RecordingConfigSnapshot,
    pub prompt_inputs: Option<&'a PersistedPromptInputs>,
    pub prior_clean: Option<&'a str>,        // Some(...) only in correction flow
    pub refinement_instructions: Option<&'a str>,
}
```

### v1 implementations

- **`OpenAiTranscription`** — POSTs WAV to `https://api.openai.com/v1/audio/transcriptions` with `model=gpt-4o-transcribe`, builds vocabulary prompt from `voice.json` `vocabularyFile` entries. The prompt text matches the TS helper: `Accurately transcribe the spoken audio.` plus `Domain vocabulary: ...` when terms exist.
- **`ClaudeCliCleanup`** — Shells out to `claude` with the same prompt construction the TS tool uses today (FR4.1-FR4.5). Returns `CleanupOutcome::Fallback { text: raw_transcript, error }` for normal cleanup if the binary is missing, fails, exits non-zero, times out, or emits empty stdout. In correction cleanup, the same underlying subprocess failure maps to `CleanupOutcome::Failed { error }` so the actor records `correction_attempts.status = 'cleanup_failed'` and leaves the base session/clipboard unchanged.
- **`MacosFeedbackSound`** — Plays short system feedback sounds using `AudioServicesPlaySystemSoundID` (no audio assets bundled). The sound mapping is:

  | Event | macOS SystemSoundID intent | Plays only if |
  |---|---|---|
  | Recording started | "Tink" / a short ascending blip | `beepEnabled` is true (default) for the active project, and the state transition is `Idle → Recording` or `Correcting::AwaitingInstructions → Correcting::RecordingCorrInstr` |
  | Recording stopped (will process) | "Tink" / a short descending blip | `beepEnabled` is true and the user pressed the record/correction hotkey or the indicator Stop |
  | Cleanup-fallback (raw text used) | "Pop" / a soft single tone | `beepEnabled` is true and a session writes `status = 'cleanup_fallback'` |
  | Error notification | macOS user-notification sound (delegated to `NotificationBackend` rather than played here) | n/a |

  The concrete SystemSoundIDs are selected during Phase 2 implementation against macOS's built-in set (e.g., `kSystemSoundID_UserPreferredAlert`-style identifiers); the choice is recorded inline at implementation time. Sounds are best-effort and non-blocking — a failure to play does not delay or fail any pipeline transition. The Cancel path during recording does not play a stop sound (the user wanted nothing to happen).

### Claude CLI invocation contract

Rust v1 must match the current TS `runClaudeCli` behavior:

```text
claude -p <prompt> \
  --tools "" \
  --system-prompt <system-prompt> \
  --strict-mcp-config \
  --mcp-config '{"mcpServers": {}}' \
  [--model <claudeModel>]
```

Operational details:

- Timeout: default **180 seconds**; configurable via the TOML settings file (`cleanup.timeout_ms`). The default was raised from the historical 60 s because Claude CLI runs with large vocabulary/context prompts can legitimately take longer, and a 60 s default produced spurious cleanup-fallback rows under realistic workloads. 180 s leaves headroom without making "stuck process" debugging painful.
- Stdio: stdin ignored (or used as prompt transport, see below), stdout/stderr piped.
- Result: `CleanupOutcome::Ok` with trimmed stdout if exit code is 0 and stdout is non-empty.
- Fallback: `CleanupOutcome::Fallback` with `raw_transcript` for normal cleanup, or `CleanupOutcome::Failed` for correction cleanup. The state actor, not the backend, decides the durable row shape from the outcome and the active flow.
- Verbose/debug logging must redact prompt/system-prompt bodies, `raw_transcript`, and `clean_text` by logging character counts, not full text, unless an explicit debug setting asks for full sensitive logging.
- The `claude` binary is resolved from the LaunchAgent/app environment. Packaging must ensure that path resolution works for launched-at-login apps.
- **Process-group spawn (Unix).** The subprocess is spawned with `tokio::process::Command::pre_exec` calling `libc::setsid()` (or `setpgid(0, 0)` on Linux where session-leader semantics matter less) so the child becomes the leader of its own process group. This is a hard requirement, not a nice-to-have: the cancellation path below sends `SIGTERM` to the *process group* via `kill(-pid)`, which fails (`ESRCH`) if the child shares its parent's process group. Without the explicit `setsid`/`setpgid`, any subagents/MCP child processes forked by `claude` survive cancellation, leak resources, and may continue to spend the user's OpenAI/Anthropic quota.

### Cleanup invocation transport

macOS `argv` has a size limit (`ARG_MAX`, typically 1 MiB minus environment overhead). Cleanup prompts can grow large when vocabulary/context/instruction files are sizable, so the transport layer must handle both small and large prompts:

- **argv path (default).** Used when the combined `prompt + system-prompt` UTF-8 byte length is ≤ **256 KiB**. The threshold is well below `ARG_MAX` to leave headroom for environment variables and other args.
- **Large-prompt fallback.** When the threshold is exceeded, the prompt is written to a temp file in the app's tempdir and handed to the Claude CLI via the transport selected by the Phase 0 mini-spec (see below). The selected transport is recorded in `app_meta.cleanup_prompt_transport` together with the verified `claude --version` string so subsequent launches reuse it without re-probing while the CLI version is unchanged. The temp file is removed via a `Drop` guard regardless of success, failure, or cancellation.
- **Transport invalidation.** If the cached transport fails with the Phase-0-defined "unsupported transport" signature (for example unknown prompt-file flag, stdin mode rejected, or version mismatch), the app clears `app_meta.cleanup_prompt_transport`, records a diagnostic, and surfaces a Fix-dependencies self-test action. The next cleanup re-probes or falls back to the development-only transport path until the mini-spec is revalidated.
- **Cancellation.** `tokio::process::Command::kill_on_drop(true)` ensures the child dies when the future drops. On user-initiated cancel, the supervisor sends `SIGTERM` to the entire process group (`-pid`) so forked subagents/MCP processes are also terminated. This requires the subprocess-was-spawned-as-its-own-process-group-leader guarantee from "Operational details" above. If the group has not exited within a default **2 seconds** (`cleanup.sigkill_after_ms` in the TOML settings file), the supervisor sends `SIGKILL` to the same group.
- **Timeout.** The configured cleanup timeout (default 180 s, `cleanup.timeout_ms`) applies regardless of transport. On timeout, the cleanup is cancelled (same `SIGTERM`→`SIGKILL` sequence) and treated as a cleanup failure (raw-transcript fallback for normal cleanup; correction failure path for correction).

#### Large-prompt transport mini-spec (Phase 0 deliverable, recorded here)

Phase 0 **must** produce a written mini-spec for the chosen large-prompt transport and the mini-spec **must be recorded inline in this section** before Phase 2 begins implementation. Implementation reads from this design doc, not from external Phase 0 notes that may be lost or drift.

The mini-spec records exactly:

1. **Selected transport mechanism.** One of:
   - `argv` (rejected for large prompts because of `ARG_MAX`),
   - `prompt_file` — a CLI flag the installed `claude` binary supports for reading the prompt from a file (the exact flag name as verified against `claude --help` on the installed version), or
   - `stdin` — piping the prompt body into the subprocess's standard input and using a separate flag to signal "read prompt from stdin" if the CLI requires it.

2. **Exact argv shape used for the selected transport.** A literal command-line template, not a description. For example:

   ```text
   claude -p '' --tools "" --system-prompt <system-prompt> \
     --strict-mcp-config --mcp-config '{"mcpServers": {}}' \
     [--model <claudeModel>] --prompt-file <path-to-temp-file>
   ```

   (The above is *illustrative only*; Phase 0 fills in the actually-verified flag name and argv positioning before Phase 2 ships.)

3. **Stdin behavior** — whether stdin is closed, piped with the prompt, or left as `/dev/null`.

4. **Verified-against version.** The exact `claude --version` string the mini-spec was validated against, plus the date of validation. If the installed Claude CLI version on Alex's machine changes materially before Phase 2, the mini-spec is re-validated rather than assumed.

5. **Failure detection.** How the Rust code detects "CLI doesn't support this transport" (e.g., parsing stderr for an unknown-flag message, or non-zero exit with a specific code) so the app degrades gracefully rather than blocking cleanup.

Until the Phase 0 mini-spec is recorded above, Phase 2 may use a temporary stdin-pipe transport for development, but no V1 release is gated as ready until this section contains the verified mini-spec.

Prompt inputs persisted with each session:

```rust
pub struct PersistedPromptInputs {
    pub transcription_prompt: Option<String>,
    pub cleanup_system_prompt: String,
    pub cleanup_prompt: String,
    pub config_snapshot_json: Option<serde_json::Value>,
    pub diagnostics: Vec<String>,
}
```

### Future impls (not v1; trait exists so they slot in)

- `WhisperRsTranscription` — local Whisper for offline transcription.
- `AnthropicApiCleanup` — direct Anthropic API to remove subprocess dependency.

---

## 7. Storage Schema

SQLite at `~/Library/Application Support/voice-to-text/history.sqlite` (macOS) / `$XDG_DATA_HOME/voice-to-text/history.sqlite` (Linux).

**Connection-init pragmas (run on every connection by the `tokio-rusqlite` pool initializer, not only at schema creation):**

```sql
PRAGMA journal_mode = WAL;        -- writer-friendly, supports concurrent readers
PRAGMA synchronous = NORMAL;      -- WAL-safe durability/throughput tradeoff
PRAGMA foreign_keys = ON;         -- enforce FK constraints (off by default in SQLite)
PRAGMA busy_timeout = 5000;       -- ms; avoid SQLITE_BUSY under brief contention
PRAGMA temp_store = MEMORY;       -- keep temp tables/indexes off disk
```

These pragmas are per-connection state in SQLite (except `journal_mode`, which is per-database but cheap to reassert). The connection pool initializer issues them on every new connection it hands out; do not assume a "set once at boot" model.

**Schema:**

```sql

CREATE TABLE projects (
  id               TEXT PRIMARY KEY,            -- matches registry.toml [[project]].id
  name             TEXT NOT NULL,
  voice_json_path  TEXT NOT NULL,               -- resolved absolute path
  last_seen_mtime  INTEGER NOT NULL,
  removed_at       INTEGER                       -- soft-delete when removed from registry
);

CREATE TABLE sessions (
  id                   INTEGER PRIMARY KEY,
  created_at           INTEGER NOT NULL,         -- unix ms
  project_id           TEXT REFERENCES projects(id),  -- nullable
  status               TEXT NOT NULL CHECK (status IN ('ok', 'cleanup_fallback', 'transcribe_failed', 'cancelled')),
  raw_text             TEXT COLLATE NOCASE,      -- null when transcription failed before text existed
  clean_text           TEXT COLLATE NOCASE,      -- null unless status is 'ok' or 'cleanup_fallback'
  duration_ms          INTEGER NOT NULL DEFAULT 0,
  transcription_model  TEXT NOT NULL,
  cleanup_model        TEXT,                    -- model intended/attempted for cleanup; nullable only when cleanup was not reached
  mode                 TEXT NOT NULL CHECK (mode IN ('clipboard', 'shell', 'serve')), -- v1: hotkey clipboard, hotkey shell-command, and HTTP-server-initiated
  cleanup_fallback     INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_fallback IN (0, 1)),
  config_snapshot_json TEXT,                    -- serialized RecordingConfigSnapshot or null
  prompt_inputs_json   TEXT,                    -- serialized PersistedPromptInputs or null
  error_message        TEXT                     -- failure/cancel reason for diagnostics
);
CREATE INDEX idx_sessions_created_at ON sessions(created_at DESC);
CREATE INDEX idx_sessions_project    ON sessions(project_id, created_at DESC);
CREATE INDEX idx_sessions_status     ON sessions(status, created_at DESC);

-- Durable record of every correction attempt, including failures and cancellations.
-- `corrections` contains only successful revisions; this table is the diagnostic record.
-- `dictated_aborted` appears only here because successful `corrections` rows can only be typed or dictated.
-- Created before `corrections` because `corrections.correction_attempt_id` references it
-- and `foreign_keys = ON` requires the referenced table to exist at CREATE time.
CREATE TABLE correction_attempts (
  id                   INTEGER PRIMARY KEY,
  session_id           INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  started_at           INTEGER NOT NULL,
  status               TEXT NOT NULL CHECK (status IN ('ok', 'transcribe_failed', 'cleanup_failed', 'cancelled')),
  instructions_source  TEXT NOT NULL CHECK (instructions_source IN ('typed', 'dictated', 'dictated_aborted')),
  instructions         TEXT,                    -- nullable: null when dictation aborted before transcription
  error_message        TEXT                     -- failure/cancel reason
);
CREATE INDEX idx_correction_attempts_session ON correction_attempts(session_id, started_at DESC);
CREATE INDEX idx_correction_attempts_status  ON correction_attempts(status, started_at DESC);

CREATE TABLE corrections (
  id                     INTEGER PRIMARY KEY,
  session_id             INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  correction_attempt_id  INTEGER NOT NULL REFERENCES correction_attempts(id) ON DELETE CASCADE,
  created_at             INTEGER NOT NULL,
  instructions           TEXT NOT NULL COLLATE NOCASE, -- refinement instruction (typed or transcribed)
  instructions_source    TEXT NOT NULL CHECK (instructions_source IN ('typed', 'dictated')),
  revised_clean_text     TEXT NOT NULL COLLATE NOCASE,
  cleanup_model          TEXT
);
CREATE INDEX idx_corrections_session ON corrections(session_id, created_at);
CREATE UNIQUE INDEX idx_corrections_attempt ON corrections(correction_attempt_id);

-- Application metadata. Pure runtime/machine-detected state only.
-- Used for: schema_version, last_active_project_id, last_session_id,
-- claude_path (auto-probed), cleanup_prompt_transport (Phase-0 result),
-- hotkeys_json (versioned binding map), launch_at_login_status.
-- User-facing preferences (retention, default project) live in preferences.toml.
-- Operational tunables (timeouts, retry, server bind, prompt caps) live in
-- settings.toml. Single source of truth per value.
CREATE TABLE app_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
```

Session/correction writes and the corresponding `app_meta.last_session_id` update must happen in one transaction so history and correction eligibility cannot diverge. (`PRAGMA foreign_keys = ON` is asserted on every connection by the pool initializer above, not only at schema creation.)

`status` rules:

- `ok`: transcription and cleanup succeeded; `clean_text` contains cleaned text.
- `cleanup_fallback`: transcription succeeded, cleanup failed, and `clean_text = raw_text`.
- `transcribe_failed`: transcription failed before usable text existed; `raw_text` and `clean_text` may be null.
- `cancelled`: user cancelled a recording, transcription, cleanup, or correction path; text fields contain whatever was available, if anything.

`cleanup_model` stores the model that was intended or attempted for cleanup. It is not used to encode fallback status; `status` and `cleanup_fallback` carry that meaning.

`app_meta` rules:

- `schema_version` is mandatory. Stored value format is a base-10 integer string (`"1"`, `"2"`, ...). The binary compares it for exact numeric equality against its embedded schema integer; any mismatch triggers the wipe-and-recreate path below.
- `last_active_project_id` is the only persistent active-project source of truth.
- `last_session_id` is updated after successful normal sessions and successful corrections; it stores the base session ID, not a correction ID.
- On startup, invalid `last_active_project_id` resolves to `NULL`; invalid `last_session_id` disables correction until a new successful session exists.
- `cleanup_prompt_transport` records the Phase-0-validated large-prompt transport (`argv`, `prompt_file`, or `stdin`) and the validated `claude --version` string used by the current installed Claude CLI.

### Query patterns

- **Latest revision for a session.** Use a window function over `corrections` and `LEFT JOIN` to the session:
  ```sql
  WITH latest AS (
    SELECT
      session_id,
      revised_clean_text,
      ROW_NUMBER() OVER (
        PARTITION BY session_id
        ORDER BY created_at DESC, id DESC
      ) AS rn
    FROM corrections
  )
  SELECT
    s.id,
    COALESCE(latest.revised_clean_text, s.clean_text) AS latest_clean_text
  FROM sessions s
  LEFT JOIN latest ON latest.session_id = s.id AND latest.rn = 1
  WHERE s.id = ?;
  ```
  The same window-function CTE drives the history-viewer query when a "latest revision" column is shown alongside session rows.
- **History viewer.** `SELECT ... FROM sessions WHERE (?project_id IS NULL OR project_id = ?project_id) ORDER BY created_at DESC LIMIT ? OFFSET ?`, joined with the `latest` CTE above when a revised-text column is needed.
- **Session detail with revisions.** Fetch session by id; fetch all corrections ordered ascending; render chain.
- **Search.** `sessions.raw_text` and `sessions.clean_text` declare `COLLATE NOCASE` so direct `LIKE` against those columns is case-insensitive without per-query collation. To match a session whose *correction* text contains the term, use `EXISTS` rather than `JOIN`+`DISTINCT`:
  ```sql
  SELECT s.*
  FROM sessions s
  WHERE (?project_id IS NULL OR s.project_id = ?project_id)
    AND (
         s.raw_text   LIKE ?pattern ESCAPE '\'
      OR s.clean_text LIKE ?pattern ESCAPE '\'
      OR EXISTS (
        SELECT 1 FROM corrections c
        WHERE c.session_id = s.id
          AND (c.instructions       LIKE ?pattern ESCAPE '\'
            OR c.revised_clean_text LIKE ?pattern ESCAPE '\')
      )
    )
  ORDER BY s.created_at DESC
  LIMIT ? OFFSET ?;
  ```
  - `?pattern` is the user input with SQL `LIKE` metacharacters (`%`, `_`, `\`) escaped, then wrapped as `%input%`.
  - The `correction_attempts` table is **not** searched in v1 (failed attempts are diagnostics, not user-discoverable content). Prompt/config snapshot JSON is also not searched even when retained.
  - FTS5 (see below) replaces the `LIKE`+`EXISTS` shape when search grows slow.

### Schema versioning: wipe-and-recreate

There is **no SQL migration system in v1.** When the embedded schema version does not match the stored `app_meta.schema_version`, the SQLite database files are deleted and recreated from the current schema. No in-place migration runs and no automatic `.bak` database copy is kept.

Startup sequence:

1. If `history.sqlite` does not exist, create it with the current schema and write `app_meta.schema_version`.
2. If `history.sqlite` exists, read `app_meta.schema_version`.
3. If the stored version matches the binary's expected version, continue normally.
4. If the stored version does **not** match:
   1. Close the database.
   2. Delete `history.sqlite`, `history.sqlite-wal`, and `history.sqlite-shm` if they exist.
   3. Recreate the database from the current schema and write the new `app_meta.schema_version`.
   4. Post a notification informing the user that history was reset due to a schema change.
   5. If any delete step fails (e.g., filesystem error, file held open by another reader), take the startup-error path instead of partially deleting or partially recreating; surface the error in the Fix-dependencies panel.

**Wipe scope (V1 — narrow reading, locked).** The user's directive *"all application state should be deleted and the database recreated"* is implemented as the **narrow** reading below: only the SQLite database (and its WAL/SHM) is deleted; Keychain credentials, registry, preferences, operational settings, and logs all survive so the user does not re-enter their OpenAI key or re-add projects on every schema bump. The broad reading (wipe Keychain + TOML files) was rejected as user-hostile for a schema-bump operation that the user did not initiate.

| Deleted then recreated by wipe | Survives wipe untouched |
|---|---|
| `history.sqlite` | `~/Library/Application Support/voice-to-text/registry.toml` |
| `history.sqlite-wal` | `~/Library/Application Support/voice-to-text/preferences.toml` |
| `history.sqlite-shm` | `~/Library/Application Support/voice-to-text/settings.toml` |
| `sessions` rows (recreated empty) | Keychain entries (service `voice-to-text-gui`, account `openai`) |
| `corrections` rows (recreated empty) | `tracing` log files |
| `correction_attempts` rows (recreated empty) | LaunchAgent plist |
| `projects` cache rows (rebuilt from `registry.toml` at next sync) | App bundle / binary |
| `app_meta` rows (recreated empty) | `instance.sock` (FR-G1.5 single-instance UDS) |

No automated migration or backup recovery path is provided in v1. Users who need to preserve history across schema changes must export it before upgrading; export tooling that produces a portable transcript dump is **not** in v1 scope.

### History retention

The SQLite database holds the user's transcripts (`sessions.raw_text`, `sessions.clean_text`), refinement instructions, captured prompt inputs, captured config snapshots, and diagnostic error messages. Retention controls and a privacy disclosure are explicit:

- **Plaintext-storage disclosure.** All transcript text in `sessions`, `corrections`, and `correction_attempts` is stored in **plaintext, unencrypted** in the SQLite file at the path noted at the top of this section. The OpenAI API key is the only sensitive value protected by an OS secure store (macOS Keychain) — transcripts are not. Setup surfaces this fact explicitly on first launch ("Your transcripts are saved to disk in plain text at <path> so you can browse history later. Use 'Clear history' or shorten the retention policy if this is not what you want."), and the Phase 4 history viewer links back to this disclosure.
- **File permissions.** The SQLite database and its `-wal` / `-shm` siblings are created with owner-only permissions (`0600`) where the platform permits it. The OpenAI API key is held in Keychain, never in SQLite.
- **No encryption at rest in v1.** Adding SQLCipher or equivalent is a future opt-in; the v1 stance is "if you would not want the file at the disclosure path to leak, use a short retention policy or Clear History."
- **Delete-session** removes a single `sessions` row and its dependent `corrections` / `correction_attempts` rows (FK `ON DELETE CASCADE`).
- **Clear-history** deletes all rows in `sessions`, `corrections`, `correction_attempts`, and rotates the `tracing` log file. It resets `app_meta.last_session_id` and keeps `projects` registry cache rows.
- **Retention policy** (`preferences.toml` `retention.*`, since retention is a user preference and not an operational tunable) supports only `mode = "forever" | "age" | "count"` plus `max_age_days` and `max_sessions`. Default is `forever`. The retention sweep runs at startup and once per day while running; it never deletes the most recent successful session if doing so would empty correction support, unless the user explicitly clears history.
- **Audio is never stored** in v1. A future opt-in feature is required to retain WAV blobs (deferred — § 12).

### FTS5 (deferred)

The escaped-LIKE search in § Query patterns is sufficient until the `sessions` row count grows large or the user reports perceptible search lag. The trigger threshold for migrating to FTS5 is **either** (a) `sessions` row count exceeds **5,000**, **or** (b) measured p95 search latency exceeds **100 ms** on Alex's machine. Either condition triggers a future minor-release task that adds the virtual tables and content-sync triggers below:

```sql
CREATE VIRTUAL TABLE sessions_fts USING fts5(
  raw_text, clean_text, content='sessions', content_rowid='id'
);
CREATE VIRTUAL TABLE corrections_fts USING fts5(
  instructions, revised_clean_text, content='corrections', content_rowid='id'
);
-- + INSERT/UPDATE/DELETE triggers on sessions and corrections to keep FTS in sync
-- + a one-shot backfill on first run after the FTS5 schema bump
```

Adding FTS5 is a `schema_version` bump and therefore triggers the wipe-and-recreate path. The retention disclosure already warns the user that schema bumps wipe history; v1 does not create automatic pre-wipe database backups.

---

## 8. Platform Trait Surface

The egui layer never calls platform APIs directly. All platform behavior is mediated by these traits. v1 implements only the macOS variants. Traits may be implemented by a proxy that sends commands to a main-thread owner; the raw platform handle itself does not need to be `Send`.

```rust
pub trait HotkeyBackend: Send + Sync {
    fn register(&mut self, id: HotkeyId, accel: Accelerator) -> Result<()>;
    fn unregister(&mut self, id: HotkeyId);
    fn events(&self) -> broadcast::Receiver<HotkeyEvent>;
}

pub trait OverlayBackend: Send + Sync {
    fn prepare_indicator(&self, cfg: IndicatorConfig) -> Result<OverlayHandle>; // create hidden/prewarmed viewport
    fn show(&self, handle: &OverlayHandle) -> Result<()>;
    fn update(&self, handle: &OverlayHandle, state: IndicatorState);
    fn dismiss(&self, handle: OverlayHandle);
}

pub trait ClipboardBackend: Send + Sync {
    fn set_text(&self, s: &str) -> Result<()>;
}

pub trait AutoInsertBackend: Send + Sync {
    fn supported(&self) -> bool;          // v1 macOS impl returns false (not implemented)
    fn insert_text(&self, s: &str) -> Result<()>;
}

pub trait LaunchAgentBackend: Send + Sync {
    fn install(&self) -> Result<()>;
    fn uninstall(&self) -> Result<()>;
    fn status(&self) -> LaunchStatus;
}

pub trait NotificationBackend: Send + Sync {
    fn notify(&self, level: NoticeLevel, title: &str, body: &str);
}

pub trait FeedbackSoundBackend: Send + Sync {
    /// Play a short, non-blocking feedback sound for the given event.
    /// Failures are best-effort and must not delay or fail pipeline transitions.
    /// The `beep_enabled` argument is the resolved per-recording flag from the
    /// active `RecordingConfigSnapshot` (default `true` matches existing TS CLI).
    fn play(&self, event: FeedbackSoundEvent, beep_enabled: bool);
}

pub enum FeedbackSoundEvent {
    RecordingStarted,
    RecordingStopped,
    CleanupFallback,
    // Errors route through NotificationBackend, which carries the user's
    // OS notification-sound preference; no event here for that path.
}
```

### v1 implementation matrix

| Trait | macOS impl | Linux X11 impl (best-effort) |
|---|---|---|
| `HotkeyBackend` | `global-hotkey` (Carbon-style) | `global-hotkey` (X11) |
| `OverlayBackend` | Prewarmed egui viewport wrapped in `NSPanel` via `objc2`, validated by Phase 0 spike | egui viewport with `always_on_top` + `decorations(false)` + `transparent(true)` |
| `ClipboardBackend` | `arboard` | `arboard` |
| `AutoInsertBackend` | stub (`supported() == false`) | stub |
| `LaunchAgentBackend` | launchd plist writer at `~/Library/LaunchAgents/com.alexhuppert.voice-to-text.plist` (label finalized at codesign, see FR-G1.2) | systemd user unit (out of v1 scope unless trivial) |
| `NotificationBackend` | `UserNotifications` via `objc2` (or `notify-rust` if simpler) | `notify-rust` |
| `FeedbackSoundBackend` | `AudioServicesPlaySystemSoundID` via `objc2` (built-in macOS sounds, no bundled assets) | Best-effort `notify-rust` sound; otherwise no-op stub |

---

## 9. Feature Wiring

### 9.1 Record → transcribe → cleanup → clipboard

1. User presses the record hotkey (`Control+Option+Space` by default).
2. `HotkeyBackend` emits event → state actor receives `Command::StartRecording`.
3. Actor:
   - Resolves `RecordingConfigSnapshot` from global config plus the active project if any.
   - Constructs `RecordingJob`.
   - Transitions `Idle → Recording`.
   - Starts or arms the prewarmed `cpal` stream into a bounded ring buffer.
   - Shows the prewarmed indicator viewport with active project name.
4. User presses the record hotkey (or maxDuration fires).
5. Actor:
   - Stops `cpal` stream.
   - If captured duration is < 300 ms, discards with notification and returns to `Idle`.
   - Encodes buffered PCM to WAV (`hound`).
   - Transitions `Recording → Transcribing` (indicator updates).
   - Calls `TranscriptionBackend::transcribe`.
6. On success:
   - Transitions `Transcribing → Cleaning` (indicator updates).
   - Calls `CleanupBackend::clean`.
7. On cleanup outcome:
   - If `CleanupOutcome::Ok`, writes `sessions.status = 'ok'`.
   - If `CleanupOutcome::Fallback`, writes `sessions.status = 'cleanup_fallback'`, `clean_text = raw_text`, `cleanup_fallback = 1`, and persists the error message.
   - Updates `app_meta.last_session_id`.
   - Sets clipboard.
   - Transitions `Cleaning → Idle`; indicator dismisses.
8. On transcription failure or cancellation: record `status = 'transcribe_failed'` or `status = 'cancelled'` when enough metadata exists, notification, transition to `Idle`, indicator dismisses, `last_session_id` preserved.

### 9.2 Project switching

1. User opens tray menu → clicks a project radio item.
2. Tray emits `Command::SetActiveProject(id)`.
3. Actor:
   - Updates `active_project_id`.
   - Persists to `app_meta.last_active_project_id`.
   - Emits `UiEvent::ActiveProjectChanged`.
4. If a recording is in flight when switch happens: the in-flight `RecordingJob` is unaffected (it carries its own snapshot). The change applies to the *next* recording.

### 9.3 History viewer

1. User presses the history hotkey (`Control+Option+V` by default) or clicks tray "History".
2. Actor receives `Command::OpenHistory` → spawns history viewport (if not already open).
3. Viewport queries `sessions` with pagination, virtualizes rows.
4. Per-row "copy cleaned" / "copy raw" → calls `ClipboardBackend::set_text` via the actor.
5. Copy actions do **not** update `last_session_id`; correction of arbitrary historical rows is deferred.
6. Expanding a row fetches that session's `corrections` chain.
7. Search input filters by escaped case-insensitive `LIKE` across raw, clean, correction instruction, and revised text (later FTS5).

### 9.4 Correction (in scope for v1)

Initiated when `app_meta.last_session_id` points to a valid session.

1. User presses the correction hotkey (`Control+Option+R` by default) or clicks "Correct last" in tray.
2. Actor transitions `Idle → Correcting::AwaitingInstructions`.
3. Spawns correction viewport showing:
   - Target session timestamp and project name.
   - Read-only preview of the latest revision's cleaned text.
   - Text input for typed instructions.
   - "Dictate instructions" button.
   - Submit / Cancel buttons.
4. If user types and submits: actor goes straight to `Correcting::Cleaning`.
5. If user clicks "Dictate":
   - Actor transitions to `Correcting::RecordingCorrInstr`.
   - Spawns the recording indicator with phase label `Refining`.
   - User speaks; presses the correction hotkey or Stop button to stop (or correction maxDuration fires).
   - Actor transitions to `Correcting::TranscribingCorrInstr`; calls `TranscriptionBackend::transcribe` (no cleanup pass on the instruction).
   - On success: transcribed text is pre-filled into the typed-instructions field; user can edit before submitting.
6. On submit:
   - Actor transitions to `Correcting::Cleaning`.
   - Calls `CleanupBackend::clean` with `CleanupInput { raw_transcript: <original raw>, config_snapshot: <original snapshot>, prior_clean: <latest revision>, refinement_instructions: Some(...) }`.
7. On cleanup success:
   - Inserts `corrections` row linked to original `session_id`.
   - Updates `app_meta.last_session_id` to the original session ID.
   - Updates clipboard to revised text.
   - Returns to `Idle`.
8. On correction cleanup failure:
   - Inserts/updates `correction_attempts.status = 'cleanup_failed'` with the error.
   - Writes no `corrections` row.
   - Leaves clipboard, `last_session_id`, base session row, and latest revision unchanged.
   - Keeps the correction window open with the failed instructions and a retry affordance unless the user closes it.
9. Multi-step refinement: `prior_clean` always = latest revision; the chain grows.
10. Cancel from the editing-only sub-state → return to `Idle` with no row. Cancel after dictated recording/transcription/cleanup starts → write a cancelled `correction_attempts` row and return to `Idle`.

---

## 10. Performance Targets

| Metric | Target | Verification |
|---|---|---|
| Idle RAM | ≤ 40 MB | `vmmap <pid>` post-launch + 10 min idle |
| Idle CPU | ≤ 0.1% | Activity Monitor 60s sample |
| Hotkey → audio capture active | ≤ 30 ms | `tracing` span at hotkey event → first captured sample. Requires prewarmed audio stream or an approved revised target from Phase 0. |
| Recording state → indicator visible | ≤ 50 ms | `tracing` span at state transition → first visible frame. Requires hidden/prewarmed indicator viewport or an approved revised target from Phase 0. |
| Binary size | ≤ 25 MB | `ls -l target/release/voice-to-text-gui` after `strip` |
| Indicator update latency | ≤ 100 ms after state change | `watch` state update → viewport render |

End-to-end latency from "stop recording" to "clipboard ready" is dominated by network API calls (OpenAI transcription + Claude CLI cleanup). Rust is protecting idle footprint, responsiveness, and reliability — not making the API calls themselves faster.

Idle RAM and binary size are budget targets validated during Phase 0. They do not by themselves force an architecture change unless measured values exceed the budget by a material margin after release-mode optimization.

---

## 11. Phasing

Each phase is independently shippable.

### Phase 0 — Risk spike
- Validate eframe multi-viewport + macOS `NSPanel` wrapping. If brittle, choose a documented fallback before Phase 2.
- Validate `NSPanel` status-bar-level behavior across fullscreen apps, Spaces, display changes, and shielding-window contexts; if the panel cannot reliably stay visible without stealing focus, choose a documented overlay fallback before Phase 2.
- Validate the `tray-icon` crate against current target macOS versions and NSStatusBar behavior from a codesigned/notarized app launched by launchd.
- Measure the final single-instance UDS path byte length on macOS and Linux and verify it fits each platform's `sockaddr_un.sun_path` limit with room for the socket filename.
- Validate LaunchAgent environment and `claude` subprocess resolution from a codesigned/notarized app context, including PATH handling and the cleanup transport mechanism.
- Validate `tokio::process::Command::pre_exec` + `libc::setsid()` / `setpgid()` process-group setup under a Tokio runtime, because process-group cancellation is load-bearing for `claude` child cleanup.
- **Produce the large-prompt transport mini-spec and record it inline in § 6** ("Large-prompt transport mini-spec"). This includes the selected transport, the exact argv shape, stdin behavior, the verified Claude CLI version string, and the failure-detection strategy. Phase 2 reads from § 6, not from Phase 0 notes.
- Validate the representative macOS main-thread surface in one codesigned bundle launched by launchd: tray menu open/close, NSPanel show/hide, UserNotifications post, Keychain read, `claude` subprocess spawn, and a `FeedbackSoundBackend::play` call without thread-affinity panics or main-thread stalls.
- Prototype prewarmed indicator and the configured-but-not-armed `cpal` stream (NFR-G3); measure hotkey-to-audio and state-to-visible-indicator latency on real macOS hardware (Apple Silicon).
- **Microphone-active indicator check (privacy-critical).** Confirm that macOS's orange microphone-active indicator dot in the menu bar does **not** appear while the `cpal` stream is constructed-but-not-armed (`stream.play()` not yet called). The indicator must only light up at the moment recording actually starts. If the indicator appears during the prewarmed state, the configured-but-not-armed strategy is rejected and an alternative latency strategy (e.g., open-on-hotkey with measured latency) must be evaluated before Phase 2.
- **Notched-display indicator check.** On a real notched MacBook Pro display, confirm the indicator anchor respects `NSScreen.safeAreaInsets.top` (FR-G3.5) and is not clipped/obscured by the notch across orientation changes and external display attach/detach.
- Build release binary with LTO/strip and measure **realistic** idle RAM/CPU/binary size, including the prewarmed indicator viewport and configured-but-not-armed audio stream actually loaded (not a minimal Hello-World). Record the measured baseline so NFR-G1/NFR-G5 budgets can be confirmed or revised with data.

**Phase 0 authority — explicit scope:**

Phase 0 **may** revise (with a written rationale recorded in the spec):
- The `OverlayBackend` strategy. Acceptable fallbacks include raw winit/AppKit indicator window, **Slint or GPUI for the indicator viewport only** (single-process, indicator only — the rest of the UI stays in egui), or a revised overlay primitive. The single-process and no-internal-daemon/UI-IPC commitments are preserved.
- The NFR-G3 / NFR-G4 latency targets — replacing the 30 ms / 50 ms numbers with measured-and-justified values.
- The NFR-G1 RAM budget — replacing the 40 MB ceiling with a measured-and-justified value.
- The NFR-G5 binary-size budget — replacing the 25 MB ceiling with a measured-and-justified value.
- The cleanup transport mechanism (`--prompt-file` vs stdin streaming, § 6).

Phase 0 **may not** reopen:
- The implementation language (Rust).
- The GUI library family for non-indicator UI (eframe/egui).
- The single-process architecture, no-internal-daemon/UI-IPC commitment, or no-second-language commitment.
- The v1 cleanup backend (Claude CLI subprocess, locked by user answer Q2).
- The v1 transcription backend (OpenAI `gpt-4o-transcribe`, locked by inheritance from the TS CLI).
- The `voice.json` schema reuse (locked by user answer Q1).

**Exit criteria:** macOS overlay/tray/notification/Keychain/subprocess path has a known viable implementation in a launchd-launched app bundle; latency, footprint, and binary-size targets are either confirmed or explicitly revised with measurement notes recorded in this section.

### Phase 1 — Headless Rust core (parity)
- Audio capture (cpal) → WAV (hound) → OpenAI transcribe → Claude CLI cleanup → clipboard.
- Reads existing `voice.json` from cwd only as a temporary Phase-1 harness; this does not reintroduce cwd coupling into the resident app architecture.
- Parses every current `voice.json` key per § 4.0.1.
- Writes `sessions` rows to SQLite with status and persisted prompt inputs/config snapshot; Phase-1 harness rows use `project_id = NULL`.
- No UI yet (logs to stderr).
- **Exit criteria:** behaves like the existing TS CLI's clipboard mode end-to-end, run as a CLI subcommand for testing.

### Phase 2 — macOS resident app
- `eframe` shell, tray icon, recording indicator (NSPanel), launchd plist.
- **Lock the LaunchAgent label** (FR-G1.2). Once chosen here, it cannot change without a documented breaking upgrade.
- Global record hotkey drives Phase-1 pipeline.
- Indicator shows elapsed time, phase label, `(no project)`. Notch-aware anchor (FR-G3.5).
- Minimal Setup surface: first-launch wizard, Fix-dependencies panel, Rebind panel, microphone/Input Monitoring/notification handling, OpenAI key entry, `claude` path/self-test, launch-at-login status, and the plaintext-storage disclosure (§ 7 History retention).
- User-visible cancel for processing jobs and for in-progress `Recording` (discard semantics per FR-G3.6).
- Single-instance via Unix-domain socket (FR-G1.5).
- `FeedbackSoundBackend` macOS impl wired to recording-start, recording-stop, and cleanup-fallback events (§ 6 sound mapping; honors per-project `beepEnabled`).
- TOML settings file parser with compiled-in defaults for all configurable tunables (§ 4.0.3, FR-G5.7, FR-G5.11, § 5.5, § 6), plus the `preferences.toml` parser.
- Dev-loop docs: a short note in the project README/CONTRIBUTING-style file explaining how to run `cargo run` against the LaunchAgent (`launchctl unload`/`load` of the plist) so contributors are not blocked by the single-instance socket.
- **Exit criteria:** Launches at login. Hotkey works system-wide or Setup/Rebind explains why it cannot. Indicator appears and dismisses correctly, anchored correctly on a notched display. `beepEnabled = true` produces feedback sounds; `beepEnabled = false` is silent. Permission/dependency failures produce actionable UI/notifications. A second launch does not start a second resident process and reports a usable message to a developer running `cargo run`. The LaunchAgent label is recorded in the spec and the codebase, identical between the two.

### Phase 3 — Project registry + switching
- `registry.toml` reader.
- SQLite `projects` table sync.
- Voice.json cache with mtime invalidation.
- Tray menu: project radio list, set-active.
- Active project persisted in SQLite `app_meta`.
- Indicator shows active project name.
- `RecordingJob` carries `RecordingConfigSnapshot`.
- **Exit criteria:** Multiple projects registered; switching is one click; mid-recording switch does not corrupt result.

### Phase 4 — History viewer + shell-command mode + HTTP server
- Hotkey + tray-menu opens viewport.
- Virtualized list, per-row copy, expand-to-detail, project filter.
- Escaped case-insensitive `LIKE` search across raw, clean, instructions, and revisions.
- Delete-session, clear-history, storage-path display, and retention policy.
- **Shell-command mode (FR-G11)**: shell-record hotkey wired to a shell-mode `RecordingConfigSnapshot`; shell-mode prompt set assembly; sessions written with `mode = 'shell'`; history badge/filter for shell rows.
- **HTTP server mode (FR-G10)**: in-process Axum/Hyper server on the same Tokio runtime; endpoint paths/defaults match TS `serve` except for the documented breaking `POST /transcribe` response-shape change; bind address/port configurable via TOML; sessions written with `mode = 'serve'`; concurrent operation with hotkeys validated.
- **Exit criteria:** Browsing 1000+ rows is smooth; copy buttons work; project filter/search works; retention operations work. Shell-mode hotkey produces a `mode = 'shell'` session with clipboard output. HTTP server accepts a recording request while a hotkey-initiated recording is idle, and refuses to start a second recording while one is in flight.

### Phase 5 — Correction mode (incl. voice refinement)
- Correction hotkey + correction viewport.
- Typed and dictated refinement instructions.
- Multi-step refinement (including against shell-mode and serve-mode sessions).
- `corrections` rows linked to sessions; history viewer renders chain.
- **Exit criteria:** Can correct a result with typed instructions; can correct with dictated instructions; can correct a correction; can correct a shell-mode or serve-mode session.

### Phase 6 — Polish
- Settings window (hotkey rebind for all configurable hotkeys, default project, retention controls, etc.).
- Polished permissions onboarding (mic + Input Monitoring) with helpful explainer screens.
- Robust error notifications.
- Diagnostic bundle generation.
- Codesign + notarize pipeline for distribution.
- TS CLI retirement: distribute Rust app as the only supported install path; remove TS install instructions from documentation.

### Phase 7 — Linux X11 (optional)
- Implement Linux variants of `HotkeyBackend`, `OverlayBackend`, `LaunchAgentBackend`.
- Only if it does not require architectural compromises on the macOS path.
- Wayland remains out of scope.

---

## 12. Open Items (deferred or TBD)

| Item | Deferred to |
|---|---|
| Exact UI design of each viewport (layout, typography, color, dimensions, motion). | Separate UI design phase (per Alex's instruction). |
| Full settings UI schema beyond required v1 controls. | Phase 6. |
| Audio retention as opt-in feature (storing WAV alongside sessions). | Future. |
| FTS5 full-text search. | When `LIKE` becomes too slow. |
| Direct Anthropic API cleanup (replacing subprocess). | Behind `CleanupBackend` trait, post-v1. |
| Local Whisper transcription. | Behind `TranscriptionBackend` trait, post-v1. |
| Auto-insert at cursor. | Behind `AutoInsertBackend` trait, post-v1. |
| Wayland Linux support. | Indefinite. |
| Multi-device history sync. | Out of project scope. |
| **Update strategy** — auto-update channel (Sparkle / built-in updater / Homebrew cask only), signing/notarization pipeline integration, rollback story, telemetry-free update check. | Phase 6 (codesign + notarize) packaging design. |

---

## 13. Locked User Decisions (this conversation)

| # | Question | Decision |
|---|---|---|
| Q1 | Reuse existing TS prompts and vocabulary format, or redesign? | **Reuse verbatim for v1.** No `voice.json` schema changes. |
| Q2 | Cleanup backend on day 1: subprocess to Claude CLI or direct Anthropic API? | **Shell out to Claude CLI** using the exact current invocation contract. Direct API behind trait, later. |
| Q3 | Correction input: typed only, or typed + voice? | **Voice corrections in scope for v1.** Nested recording flow with editable transcribed-instruction text. |
| Q4 | Indicator project name display? | **Always visible** (dim text) so the active project is never ambiguous. |
| Q5 | Auto-insert in v1? | **No.** Clipboard-only output. Trait exists for future opt-in. |

---

## 13.1 Locked Technical Decisions

| Decision | Rationale |
|---|---|
| Single process, no daemon/UI split, no internal daemon/UI IPC in v1 | Keeps install/debug surface small and matches the always-on resident app goal. External surfaces are limited to the single-instance UDS and HTTP API. |
| Rust-native UI first | Avoids webview and embedded JS runtime overhead. |
| SQLite is mandatory | Required for history, corrections, attempts, and app metadata. Schema changes wipe-and-recreate (§ 7) rather than migrate. |
| `app_meta` is authoritative for active project and last session | Avoids split-brain between JSON state files and SQLite. |
| Current TS prompt formats are behavior contracts | Preserves known cleanup/transcription behavior for v1. |
| Phase 0 must validate macOS overlay/subprocess/performance assumptions | Prevents Phase 2 from depending on unproven AppKit/LaunchAgent behavior. |

---

## 14. Reference: How this maps to existing tool's PRD

| Existing FR | v1 GUI behavior |
|---|---|
| FR1 (hotkeys) | App-level global hotkeys replace `voice.json` hotkey configuration. Defaults are Control+Option+Space for record, Control+Option+S for shell-record, Control+Option+R for correct, and Control+Option+V for history. All hotkeys are user-configurable (FR-G2.1). Terminal fallback obsolete (GUI replaces it). Hotkey behavior is state-specific per § 5.3. |
| FR2 (audio) | Same format (16 kHz mono 16-bit PCM → WAV). cpal instead of sox/arecord. |
| FR3 (transcription) | Same model (`gpt-4o-transcribe`), same vocabulary-prompt construction from `vocabularyFile`. |
| FR4 (cleanup) | Same Claude CLI invocation, prompt assembly, and fallback. Exact flags are specified in § 6. |
| FR5 (output) | Clipboard for normal (`mode = 'clipboard'`) and shell (`mode = 'shell'`) recordings; auto-execution of shell output is deferred. File mode keys are parsed but ignored with warning. |
| FR6 (feedback) | Visible indicator pill replaces terminal status. **Beeps are supported in v1** via `FeedbackSoundBackend` (§ 8) using built-in macOS system sounds — no bundled audio assets; per-project `beepEnabled` (default true, matches TS CLI) gates playback. Error and notification sounds remain routed through `NotificationBackend`. |
| FR7 (config) | Per-project `voice.json` parsed verbatim per § 4.0.1, including shell-mode keys. CLI-arg layer obsolete for individual recordings. Active project replaces cwd-based resolution. |
| FR8 (lifecycle) | Background app via launchd. Tray icon replaces ready-message. The Rust GUI fully replaces the TS CLI; there is no parallel CLI install path. |
| FR9 (server mode) | **In scope for v1.** The single resident GUI process hosts the existing `serve` HTTP API behavior (FR-G10) in-process alongside global hotkeys. The Rust server keeps TS-compatible endpoint paths, request fields, status-code classes, CORS defaults, and default bind. **Intentional breaking change:** `POST /transcribe` no longer returns `{ "text": "<cleaned text>" }`; it returns `{ "rawText", "cleanText", "status", "sessionId" }`, and clients must read `cleanText`. `GET /health` remains additive-compatible with TS by preserving `status` and `version` while adding `activeJob`. The TS `serve` subcommand is retired with the rest of the TS CLI. |
| FR10 (installer) | Rust-side: codesigned `.app` bundle, launchd plist install on first run, permissions onboarding. |
| Shell-command mode | **In scope for v1** (FR-G11). Shell-mode `voice.json` keys (`shellContextFile`, `shellVocabularyFile`, `shellInstructionsFile`, `shellClaudeModel`) are honored. |

---

## 15. Glossary

- **Session** — one record → transcribe → cleanup attempt, stored as one `sessions` row with a status. Successful sessions have `status = "ok"` or `status = "cleanup_fallback"`.
- **Correction** — a re-cleanup of an existing session's raw transcription with refinement instructions; stored as a `corrections` row linked to the session.
- **Revision** — a session plus all its corrections in temporal order. The "latest revision" is the most recent correction's `revised_clean_text`, or the session's `clean_text` if no corrections exist.
- **Active project** — the project whose `voice.json` will be used for the next recording.
- **Registry** — the app-level TOML file that enumerates known projects and their `voice.json` locations; synchronized into SQLite for history display and active-project lookup.
- **Recording config snapshot** — an immutable, by-value copy of global plus active-project `voice.json`-derived configuration and resolved file contents, captured at recording start and persisted with the session for reproducible correction. It may have no project ID when recording with `(no project)`.
- **`RecordingJob`** — the immutable state carried through the recording → transcribe → cleanup pipeline.
- **Viewport** — an egui window (multi-viewport mode), spawned on demand and torn down when dismissed.

---

## 16. Testing strategy

Testing is layered to match the resident-app architecture: deterministic actor tests at the core, integration tests for storage and prompt assembly, audio-pipeline unit tests for normalization, and a versioned manual checklist for everything that cannot be exercised in CI.

### 16.1 State-actor unit tests

The state actor exposes deterministic `Command`-in / `(AppState, Vec<UiEvent>)`-out transitions. Tests are written as state-machine traces with mocked backends:

```rust
#[tokio::test]
async fn record_transcribe_clean_happy_path() {
    let mut harness = StateActorHarness::with_mocks()
        .transcription(FakeTranscriber::ok("hello world"))
        .cleanup(FakeCleanup::ok("Hello, world."))
        .build();

    harness.send(Command::StartRecording).await;
    harness.assert_state(matches!(_, AppState::Recording { .. }));
    harness.send(Command::StopRecording).await;
    harness.run_until_idle().await;

    harness.assert_state_idle();
    let session = harness.last_session().expect("session written");
    assert_eq!(session.status, "ok");
    assert_eq!(session.clean_text.as_deref(), Some("Hello, world."));
}
```

Coverage targets:

- Every state transition in § 5.3 (including all four `Correcting::*` sub-states).
- Every cancel path (FR-G3.6, FR-G9.x) — verify state-specific persistence: cleanup cancellation writes `cleanup_fallback`, pre-attempt correction cancel writes no row, and post-attempt correction cancel writes a cancelled `correction_attempts` row.
- Cleanup outcome mapping: normal cleanup `CleanupOutcome::Ok` writes `status = 'ok'`; normal `CleanupOutcome::Fallback` writes `status = 'cleanup_fallback'` plus diagnostic error; correction `CleanupOutcome::Failed` writes `correction_attempts.status = 'cleanup_failed'`, writes no `corrections` row, leaves clipboard/latest revision unchanged, and keeps the correction UI retryable.
- Recording-config-snapshot stability across mid-flight project switches (FR-G4 / § 5.4).
- Correction multi-step (latest-revision pre-fill, FR-G7.2.a; vocabulary reuse, FR-G7.5.a).
- Hotkey ignore semantics during non-`Idle` states (§ 5.3 hotkey table).

### 16.2 SQLite schema bootstrap and wipe-and-recreate integration tests

There is no migration system to test (§ 7 wipe-and-recreate). The integration test suite covers:

1. **Initial bootstrap.** Create a fresh empty database, run the schema bootstrap, assert `app_meta.schema_version`, verify `PRAGMA foreign_keys = ON` on the active connection, and exercise delete-session cascade behavior.
2. **Same-version reopen.** Seed a database with one session and one correction, close it, reopen at the same schema version, and assert that the seeded rows are still present and queryable.
3. **Version mismatch wipe.** Seed a database with sessions/corrections/correction_attempts/projects rows under schema version `N`, then run startup against a binary built for schema version `N+1`. Assert that:
   - The `history.sqlite`, `history.sqlite-wal`, and `history.sqlite-shm` files are deleted, not renamed aside.
   - A new database is created with `app_meta.schema_version = N+1` and the new schema.
   - The `projects` registry cache, OpenAI Keychain entry, and `registry.toml` are untouched.
   - A user-facing notification was produced indicating history was reset.
4. **Wipe failure handling.** Simulate a filesystem error during wipe (e.g., file held open by another reader) and assert the startup error path is taken instead of partial deletion.

### 16.3 Prompt-assembly snapshot tests against TS CLI vectors

To enforce parity with the TS CLI cleanup prompt (the § 6 contract), the test suite includes prompt vectors checked in at `tests/fixtures/prompt-vectors/`. Each vector is a JSON file produced by a reproducible dump command from a pinned TS CLI commit. The fixture metadata records the TS commit SHA, dump command, and GUI fixture version. Each vector contains:

- **Input:** `voice.json`, vocabulary/context/instruction file contents, the raw transcript text.
- **Expected output:** the assembled `transcription_prompt`, `cleanup_system_prompt`, and `cleanup_prompt` strings exactly as the TS CLI produces them today.

Rust tests load each vector, run the Rust prompt assembly, and assert byte-for-byte equality with the expected output. Any prompt drift requires both an explicit fixture update **and** a documented behavior note in this design's § 14 PRD-mapping table.

At least one vector must exceed the 256 KiB argv threshold to exercise and lock the large-prompt transport path selected in Phase 0.

### 16.4 Audio pipeline unit tests

A small synthesized audio fixture set (`tests/fixtures/audio/`) exercises `audio/normalize.rs` without requiring real hardware:

- 48 kHz stereo `i16` → 16 kHz mono `i16` (correctness via known sine-wave content, FFT-based frequency assertion).
- `f32` with sample magnitudes > 1.0 → saturating clamp without wraparound; saturation event count surfaces in `prompt_inputs.diagnostics`.
- Multi-channel (5.1) mixdown to mono.
- Pathological cases: empty buffer, sub-300-ms buffer (verify discard semantics).

CI does not exercise the `cpal` device path itself (requires hardware). The fallback `cpal` 16 kHz/mono/i16 request is covered by the manual checklist.

### 16.4.1 `serve` HTTP API compatibility tests

Because the V1 GUI intentionally keeps the TS `serve` endpoint paths/defaults while changing the `POST /transcribe` success response shape (FR-G10.3), the HTTP surface needs its own acceptance suite. Tests spin up the in-process server against the production state actor with **mocked** `TranscriptionBackend` and `CleanupBackend` (so HTTP-layer behavior is decoupled from real OpenAI/Claude calls). Required cases:

1. **`GET /health`** returns `200` with `{ "status": "ok", "version": "...", "activeJob": null }` when idle.
2. **`OPTIONS /transcribe`** preflight returns the headers enumerated in FR-G10.3.
3. **`POST /transcribe` missing `audio`** returns `400` with `{ "error": "..." }`; no session row written.
4. **`POST /transcribe` happy path** (mocked backends `ok`) returns `200` with `{ "rawText", "cleanText", "status": "ok", "sessionId" }`; it intentionally does **not** return the legacy `{ "text": ... }` success shape. Session written with `mode = 'serve'`, `status = 'ok'`.
5. **`POST /transcribe` cleanup-fallback** (mocked cleanup fails) returns `200` with `status: "cleanup_fallback"`; session written with `status = 'cleanup_fallback'`.
6. **`POST /transcribe` transcription failure** (mocked transcription fails) returns `5xx` with `{ "error": "...", "status": "transcribe_failed" }`; session written with `status = 'transcribe_failed'`.
7. **`POST /transcribe` while pipeline active** (drive state to `Transcribing` via a separate channel; issue HTTP request) returns `409` with `{ "error": "...", "state": "Transcribing" }`; no second session is written.
8. **Hotkey rejects while serve-initiated pipeline is active** — symmetric: drive a serve request to in-flight, then simulate a hotkey press, assert it is ignored with the § 5.3 notification.
9. **Temp-file cleanup** — after success, error, and cancellation, no temp WAVs remain in the app's tempdir (matches NFR-G8).
10. **`projectPath` resolution** — request with a registered-project path uses the registry's `voice.json`; request with an unregistered path resolves `voice.json` at that path as a per-request snapshot without mutating the registry and writes `sessions.project_id = NULL`.
11. **`serve.enabled = false`** — server does not bind; `GET /health` returns connection-refused; hotkeys still work.
12. **Default-port collision with legacy TS `serve`** — when binding the default port fails and `GET /health` on that port returns the legacy TS shape, the Fix-dependencies diagnostic says "legacy TS serve is already running on this port" rather than the generic bind-failure message.

If TS `serve` adds endpoints or fields post-V1, fixtures are updated and § 14 records the diff.

### 16.5 Manual release checklist

Versioned at `tests/manual/RELEASE_CHECKLIST.md`, updated alongside Phase 6 polish. Covers behavior outside CI's reach:

- Hotkey conflict handling (e.g., default accelerator already claimed by another app or denied by Input Monitoring) → FR-G2.8 rebind panel works.
- Press-to-toggle sanity (FR-G2.1) on a real keyboard.
- NSPanel show/hide on multi-display setups; correct behavior across Spaces and full-screen apps.
- LaunchAgent restart after manual `kill -9` of the running app (FR-G1.4 / § 5.8).
- Microphone permission denied → notification + Settings deep-link works.
- Input Monitoring permission denied → hotkey registration failure UI (FR-G2.8) works.
- Notarization smoke test on a clean macOS account (Gatekeeper accepts the launch).
- Diagnostic-bundle generation (§ 5.8) produces a complete zip with log file, `app_meta`, registry metadata, and recent error rows.
- HTTP server (FR-G10) accepts a `serve` API request while a hotkey-initiated recording is idle, and refuses concurrent recording attempts cleanly.
- Shell-command-mode hotkey (FR-G11) records, transcribes with shell-mode vocabulary, cleans with shell-mode prompt set, and produces a `mode = 'shell'` session in history.
- Schema-version mismatch on launch (simulate by bumping the embedded version) wipes `history.sqlite` and notifies the user without crashing.
