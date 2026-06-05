# Shama

A native macOS background app (Rust / egui) that turns voice into clean text:
press a global hotkey, speak, and the cleaned transcript lands on your clipboard.
Transcription runs through the OpenAI transcription API; cleanup runs through the
`claude` CLI with per-project, configurable instructions. Shama is the resident
GUI successor to the `voice-to-text` TypeScript CLI.

It is a single binary: a Tokio runtime hosting a state-actor pipeline, the
platform integrations (global hotkeys, tray, recording indicator, Keychain,
notifications), an optional localhost HTTP `serve` API, and an egui UI on the
main thread. There is no daemon/UI split and no internal IPC (FR-G1.1).

- **Behavior contract:** [`voice-to-text-gui-spec.md`](voice-to-text-gui-spec.md)
- **Build contract / module map:** [`ARCHITECTURE.md`](ARCHITECTURE.md)
- **Visual truth:** [`shama-handoff/`](shama-handoff/)

## Locked names

| Thing | Value |
|---|---|
| crate / binary | `shama` |
| bundle id / LaunchAgent label | `com.alexhuppert.shama` |
| App Support | `~/Library/Application Support/Shama/` |
| Logs | `~/Library/Logs/Shama/` |
| Keychain | service `shama`, account `openai` |
| SQLite | `~/Library/Application Support/Shama/history.sqlite` |
| single-instance socket | `$TMPDIR/com.alexhuppert.shama/instance.sock` |

## Dependencies at launch (§ 4.0.2)

1. **OpenAI API key** — read from the macOS Keychain (`shama` / `openai`).
   Missing/invalid is a **hard blocker**: recording is disabled until it is set
   (the Setup window opens). In **development** the `OPENAI_API_KEY` env var is
   honored as a fallback (always in debug builds; in release builds only when
   `VOICE_TO_TEXT_DEV_ENV_FALLBACK=1`).
2. **`claude` CLI** — resolved from `app_meta.claude_path` (cache) → `$PATH` →
   common install locations (`/opt/homebrew/bin`, `/usr/local/bin`,
   `~/.local/bin`, `~/.claude/local`). Missing `claude` is **degraded**, not
   blocking: recording still works and produces raw transcripts
   (`status = cleanup_fallback`); correction cleanup is disabled.

## Build & test

```sh
cargo build              # debug build of the whole workspace
cargo test               # unit + integration tests
cargo build --release    # optimized single binary (LTO, stripped)
```

The workspace must stay green (`cargo build` + `cargo test`). Unit tests are
colocated in each module behind `#[cfg(test)]`; cross-module integration tests
live in `tests/` (history bootstrap/wipe, prompt-vector parity, the `serve`
HTTP suite, and the headless record→transcribe→clean pipeline trace).

## Install (global)

A production install is a release binary on a **stable** path plus a LaunchAgent
that points at it. The agent bakes in the absolute path resolved via
`std::env::current_exe()` at install time
([`platform::macos::launch_agent`](src/platform/macos/launch_agent.rs)), so the
binary must live at its final home **before** you run Setup — move it afterward
and launchd keeps launching the old path.

```sh
cargo install --path .   # release profile (LTO, stripped) → ~/.cargo/bin/shama
```

`~/.cargo/bin` is on `$PATH` and survives `cargo clean` (unlike
`target/release/`). Launch it once and complete **Setup**, which does the two
things that make the install resident:

- stores the OpenAI key in the Keychain (`shama` / `openai`) — a release build
  does **not** read `OPENAI_API_KEY` from the env unless
  `VOICE_TO_TEXT_DEV_ENV_FALLBACK=1` (§ 4.0.2);
- writes the LaunchAgent (see **LaunchAgent install** below) so Shama starts at
  login.

```sh
shama   # first launch opens the Setup window
```

To install into `/usr/local/bin` instead of `~/.cargo/bin`:

```sh
cargo build --release
sudo install -m 755 target/release/shama /usr/local/bin/shama   # sudo only if not writable
```

### Update

```sh
cargo install --path . --force                              # rebuild + replace in place
launchctl kickstart -k gui/$(id -u)/com.alexhuppert.shama   # restart the resident agent
```

`--force` reuses the same path, so the existing LaunchAgent stays valid — no
Setup re-run needed. (`kickstart` reports "no such process" if the agent isn't
loaded yet; just launch `shama` to start it.)

## Dev loop (running the resident app locally)

Shama enforces **single-instance** execution via a Unix-domain socket
(FR-G1.5). On a second launch it sends the running instance a focus request and
exits 0 — so if the LaunchAgent copy is already resident, `cargo run` will *not*
take over; it prints the exact command to free the socket:

```text
Shama is already running (the LaunchAgent owns the single-instance socket).
A focus request was sent to the resident instance.
To take over the socket for development, stop the LaunchAgent:
  launchctl unload ~/Library/LaunchAgents/com.alexhuppert.shama.plist
```

Typical loop:

```sh
# 1. Stop the resident LaunchAgent instance (if installed) so the dev build can
#    own the single-instance socket, hotkeys, and SQLite:
launchctl unload ~/Library/LaunchAgents/com.alexhuppert.shama.plist

# 2. Run the dev build (debug build allows the OPENAI_API_KEY env fallback):
OPENAI_API_KEY=sk-... cargo run

# 3. When done, restore the resident agent:
launchctl load ~/Library/LaunchAgents/com.alexhuppert.shama.plist
```

Useful env knobs:

- `RUST_LOG=shama=debug` — verbose tracing to stderr (e.g.
  `RUST_LOG=shama=debug cargo run`). Default level is `info` (debug) / `warn`
  (release). Sensitive prompt/transcript payloads are redacted by char-count
  unless `logging.full_sensitive_payloads` is set in `settings.toml`.
- `VOICE_TO_TEXT_DEV_ENV_FALLBACK=1` — allow the `OPENAI_API_KEY` env fallback
  in a **release** build (§ 4.0.2). Not needed for `cargo run` (debug).

### LaunchAgent install

The Setup flow writes `~/Library/LaunchAgents/com.alexhuppert.shama.plist`
(template: [`resources/com.alexhuppert.shama.plist`](resources/com.alexhuppert.shama.plist))
with `RunAtLoad = true` and `KeepAlive = { Crashed = true; SuccessfulExit =
false }` — a fatal crash relaunches; a clean Quit stays down (§ 5.8 / FR-G1.4).

## Configuration

Three stores, separated by who edits them and when they load (§ 4.0.3):

- **`app_meta`** (SQLite) — machine-detected runtime state (`schema_version`,
  `last_active_project_id`, `last_session_id`, `claude_path`, …). Never
  hand-edited.
- **`preferences.toml`** — user-facing prefs (retention policy, default project,
  notification preference, plaintext-history disclosure).
- **`settings.toml`** — operational tunables (timeouts, retry policy, prompt
  caps, `serve.*` bind/CORS, registry poll interval, log rotation). TOML is the
  only way to change these; read once at startup.

`registry.toml` (the project list) is polled by mtime every 5 s while idle so
projects can be added/removed without a restart (`registry.poll_interval_ms`).

## HTTP `serve` API (FR-G10)

Enabled by default on `127.0.0.1:7880` (`settings.toml` `[serve]`). It funnels
every request through the same state-actor as the hotkeys, so exactly one audio
pipeline runs at a time. `POST /transcribe` (multipart `audio` WAV + optional
`projectPath`) returns `{ rawText, cleanText, status, sessionId }`;
`GET /health` returns `{ status, version, activeJob }`.

## Manual release checklist

Behavior outside CI's reach is verified against
[`tests/manual/RELEASE_CHECKLIST.md`](tests/manual/RELEASE_CHECKLIST.md) (§ 16.5).
