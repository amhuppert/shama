# Shama

A native desktop background app (Rust / egui) for macOS and experimental Linux
X11 that turns voice into clean text: press a global hotkey, speak, and the
cleaned transcript lands on your clipboard. Transcription runs through the
OpenAI transcription API; cleanup runs through the `claude` CLI with
per-project, configurable instructions. Shama is the resident GUI successor to
the `voice-to-text` TypeScript CLI.

> **Linux support is X11-only.** Native Wayland sessions, the Wayland global
> shortcuts portal, and Wayland-native window behavior are out of scope. Use an
> X11 session; XWayland behavior is not supported or tested.

It is a single binary: a Tokio runtime hosting a state-actor pipeline, the
platform integrations (global hotkeys, tray, recording indicator, OS credential
storage, notifications), an optional localhost HTTP `serve` API, and an egui UI
on the main thread. There is no daemon/UI split and no internal IPC (FR-G1.1).

- **Behavior contract:** [`voice-to-text-gui-spec.md`](voice-to-text-gui-spec.md)
- **Build contract / module map:** [`ARCHITECTURE.md`](ARCHITECTURE.md)
- **Visual truth:** [`shama-handoff/`](shama-handoff/)

## Names and platform paths

| Thing | macOS | Linux/X11 |
|---|---|---|
| crate / binary | `shama` | `shama` |
| app identity | bundle id / LaunchAgent label `com.alexhuppert.shama` | XDG directory name `shama` |
| configuration | `~/Library/Application Support/Shama/` | `$XDG_CONFIG_HOME/shama/` (normally `~/.config/shama/`) |
| logs | `~/Library/Logs/Shama/` | `$XDG_STATE_HOME/shama/logs/` (normally `~/.local/state/shama/logs/`) |
| credentials | Keychain service `shama`, account `openai` | Secret Service item for service `shama`, account `openai` |
| SQLite | `~/Library/Application Support/Shama/history.sqlite` | `$XDG_DATA_HOME/shama/history.sqlite` (normally `~/.local/share/shama/history.sqlite`) |
| single-instance socket | `$TMPDIR/com.alexhuppert.shama/instance.sock` | `$XDG_RUNTIME_DIR/shama/instance.sock` (temporary-directory fallback) |

## Dependencies at launch (§ 4.0.2)

1. **OpenAI API key** — read from the platform credential store: the macOS
   Keychain or a Linux Secret Service provider (`shama` / `openai`). Linux must
   have an unlocked Secret Service implementation available on the session bus,
   such as GNOME Keyring or KWallet. Missing/invalid is a **hard blocker**:
   recording is disabled until it is set (the Setup window opens). In
   **development** the `OPENAI_API_KEY` env var is honored as a fallback (always
   in debug builds; in release builds only when
   `VOICE_TO_TEXT_DEV_ENV_FALLBACK=1`). A key saved in Setup takes effect immediately.
2. **`claude` CLI** — resolved from `app_meta.claude_path` (cache) → `$PATH` →
   common install locations (`/opt/homebrew/bin`, `/usr/local/bin`,
   `~/.local/bin`, `~/.claude/local`). Missing `claude` is **degraded**, not
   blocking: recording still works and produces raw transcripts
   (`status = cleanup_fallback`); correction cleanup is disabled.

## Build & test

Shama requires Rust **1.92 or newer**.

On Debian/Ubuntu Linux, install the native build dependencies and an
AppIndicator runtime before building:

```sh
sudo apt install build-essential pkg-config libasound2-dev libgtk-3-dev libdbus-1-dev libxkbcommon-x11-0 libayatana-appindicator3-1
```

`libappindicator3-1` can replace `libayatana-appindicator3-1` where the Ayatana
package is unavailable. Other distributions need the equivalent C toolchain,
ALSA, GTK 3, and D-Bus development packages plus XKB/X11 and an Ayatana
AppIndicator or AppIndicator 3 runtime.
The desktop must also expose an AppIndicator-compatible tray; some GNOME setups
require an AppIndicator extension.

```sh
cargo build              # debug build of the whole workspace
cargo test               # unit + integration tests
cargo build --release    # optimized single binary (LTO, stripped)
```

The workspace must stay green (`cargo build` + `cargo test`). Unit tests are
colocated in each module behind `#[cfg(test)]`; cross-module integration tests
live in `tests/` (history bootstrap/wipe, prompt-vector parity, and a headless
trace of HTTP dictation beside the actor). `tests/live_*.rs` call OpenAI and
Claude for real and run only with `-- --ignored`.

## Install (global)

A production install places the release binary on a **stable** path:

```sh
cargo install --locked --path .   # release profile (LTO, stripped) → ~/.cargo/bin/shama
```

`~/.cargo/bin` is on `$PATH` and survives `cargo clean` (unlike
`target/release/`). Launch it once and complete **Setup**. Setup stores the
OpenAI key in the macOS Keychain or Linux Secret Service; a release build does
**not** read `OPENAI_API_KEY` from the environment unless
`VOICE_TO_TEXT_DEV_ENV_FALLBACK=1` (§ 4.0.2).

```sh
shama   # first launch opens the Setup window
```

To install into `/usr/local/bin` instead of `~/.cargo/bin`:

```sh
cargo build --release
sudo install -m 755 target/release/shama /usr/local/bin/shama   # sudo only if not writable
```

### macOS launch at login

On macOS, Setup can write a LaunchAgent so Shama starts at login. The agent
bakes in the absolute path resolved via `std::env::current_exe()` at install
time ([`platform::macos::launch_agent`](src/platform/macos/launch_agent.rs)), so
the binary must be in its final location before enabling **Launch at login**.
Moving it afterward leaves launchd pointing at the old path.

### Linux/X11 startup

Linux has no built-in launch-at-login integration in this release. Setup does
not show an Enable/Disable action for it. Start `shama` manually, or configure
your desktop environment's autostart mechanism outside Shama if desired.

### Update

```sh
cargo install --locked --path . --force   # rebuild + replace in place
```

On macOS, restart the resident LaunchAgent after updating:

```sh
launchctl kickstart -k gui/$(id -u)/com.alexhuppert.shama
```

`--force` reuses the same path, so an existing macOS LaunchAgent stays valid.
On Linux, quit the running instance from the tray and start `shama` again.

## Dev loop (running the resident app locally)

Shama enforces **single-instance** execution via a Unix-domain socket
(FR-G1.5). On a second launch it sends the running instance a focus request and
exits 0.

### macOS

If the LaunchAgent copy is already resident, `cargo run` will *not* take over;
it prints the exact command to free the socket:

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

### Linux/X11

Quit any installed instance from the tray, then run the development build from
an X11 session:

```sh
OPENAI_API_KEY=sk-... cargo run
```

There is no Shama-managed service to stop or restore on Linux.

Useful env knobs:

- `RUST_LOG=shama=debug` — verbose tracing to stderr (e.g.
  `RUST_LOG=shama=debug cargo run`). Default level is `info` (debug) / `warn`
  (release). Sensitive prompt/transcript payloads are redacted by char-count.
- `VOICE_TO_TEXT_DEV_ENV_FALLBACK=1` — allow the `OPENAI_API_KEY` env fallback
  in a **release** build (§ 4.0.2). Not needed for `cargo run` (debug).

### macOS LaunchAgent details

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

Enabled by default on `127.0.0.1:7880` (`settings.toml` `[serve]`). Other local
apps use it to dictate into their own text fields. A client posts the recording
together with a description of the field, and gets back text shaped for it.
Requests run beside the hotkeys and do not touch the clipboard. See
[`SERVE_API.md`](SERVE_API.md).

To develop a client without disturbing an installed Shama, run the API alone,
with temporary history, on another port:

```sh
cargo run --example serve -- 7881
```

## Manual release checklist

Behavior outside CI's reach is verified against
[`tests/manual/RELEASE_CHECKLIST.md`](tests/manual/RELEASE_CHECKLIST.md) (§ 16.5).
