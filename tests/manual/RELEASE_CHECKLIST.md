# Shama — Manual Release Checklist

Versioned checklist (spec § 16.5) for behavior that **cannot** be exercised in
CI: real hardware (microphone, keyboard, multi-display), desktop permissions and
services, launchd, Gatekeeper/notarization, Linux X11/AppIndicator integration,
and live OpenAI/Claude calls. Run every item that applies to the target platform
on a clean account before tagging a release; mark platform-specific items N/A on
the other target.

- **Build under test:** `__VERSION__` (`shama --version` / `Cargo.toml`)
- **Platform / OS version:** `__PLATFORM__` / `__OS_VERSION__`
- **Linux session / desktop (if applicable):** `__XDG_SESSION_TYPE__` / `__DESKTOP__`
- **Tester / date:** `__TESTER__` / `__DATE__`

Mark each item ✅ pass / ❌ fail / ⚠️ N/A with a note.

---

## 1. Hotkeys (FR-G2)

- [ ] **Default chords register** on a fresh machine: Record (⌃⌥Space on macOS,
      Ctrl+Alt+Space on Linux), Shell (⌃⌥S / Ctrl+Alt+S), Correct last
      (⌃⌥R / Ctrl+Alt+R), Open history (⌃⌥V / Ctrl+Alt+V).
- [ ] **Hotkey conflict handling (FR-G2.8):** when a default accelerator is
      already claimed by another app, registration fails *gracefully* and the
      Setup → Rebind panel offers a working rebind (no crash, tray shows the
      conflict/degraded badge).
- [ ] **macOS — Input Monitoring denied:** with the permission off, hotkey
      registration fails and the Rebind/permissions panel surfaces it (FR-G2.8);
      granting it and relaunching restores hotkeys.
- [ ] **Linux/X11 global shortcuts:** in an X11 session, the default chords work
      outside Shama and a deliberate XGrabKey conflict is reported as
      "Failed: unavailable or in use"; Setup calls the dependency "X11 global
      shortcuts" and offers no macOS System Settings action.
- [ ] **Wayland support boundary:** native Wayland is documented and surfaced as
      out of scope; do not treat XWayland behavior as a supported configuration.
- [ ] **Press-to-toggle sanity (FR-G2.1)** on a real keyboard: one press starts
      recording, the next stops it; rapid double-press does not wedge state.

## 2. Recording indicator (FR-G3)

The NSPanel/Spaces checks are macOS-only. Use the final item on Linux/X11.

- [ ] **NSPanel show/hide** appears top-center below the notch/menu bar and
      dismisses on return to Idle.
- [ ] **Multi-display:** the pill anchors correctly on the active display, incl.
      a secondary display with a non-zero origin.
- [ ] **Spaces / full-screen apps:** the pill floats above a full-screen app and
      across Space switches (status-bar window level, all-Spaces behavior).
- [ ] **Cancel control (FR-G3.6):** the pill's Cancel (× / Esc) aborts the
      in-flight job and the pill dismisses immediately.
- [ ] **Linux/X11 indicator:** the egui indicator appears above ordinary windows,
      updates through recording/transcribing/cleaning, and dismisses on Idle.

## 3. Microphone & permissions

- [ ] **macOS — Microphone denied:** recording attempt posts a notification and
      the Settings deep-link opens the right pane; granting + relaunch works.
- [ ] **Linux — ALSA capture:** with a working input device, recording captures
      audio; with device access unavailable, the error is surfaced without a
      fake System Settings action.
- [ ] **Notification permission denied:** recording still works; no notifications
      appear and nothing blocks (FR-G — notifications are best-effort).

## 4. Pipeline (FR-G5 / § 9.1) — live backends

- [ ] **Clipboard mode happy path:** speak → cleaned text on the clipboard; a
      `mode = 'clipboard'`, `status = 'ok'` row appears in history.
- [ ] **Sub-300 ms discard (FR-G5.9):** a too-short clip is discarded with the
      "too short" notice and writes **no** history row.
- [ ] **`claude` unavailable (degraded, § 4.0.2):** with `claude` not on PATH,
      recording still yields raw transcript output and a `cleanup_fallback` row;
      the fallback feedback sound plays.
- [ ] **Transcription failure:** force an OpenAI error (e.g. bad key after
      launch) → notification + `transcribe_failed` row; `last_session_id`
      unchanged.

## 5. Shell-command mode (FR-G11)

- [ ] **Shell hotkey** (⌃⌥S on macOS, Ctrl+Alt+S on Linux/X11) records,
      transcribes with **shell-mode vocabulary**, cleans with the **shell-mode
      prompt set**, and produces a `mode = 'shell'` session in history (the
      indicator shows the shell badge while recording).

## 6. Correction (FR-G7 / § 9.4) — live backends

- [ ] **Correct-last hotkey** (⌃⌥R on macOS, Ctrl+Alt+R on Linux/X11) opens the
      correction window pre-filled with the latest revision; a typed instruction
      re-runs cleanup and updates the clipboard + a `corrections` revision row.
- [ ] **Dictated instructions (FR-G7.5):** dictate a refinement; it transcribes
      (reusing the original vocabulary) and pre-fills the field before submit.
- [ ] **Multi-step:** a second correction targets the *latest* revision
      (FR-G7.2.a), not the original clean text.
- [ ] **Cleanup failure stays retryable (FR-G7.6):** a failed correction writes a
      `cleanup_failed` attempt, leaves the clipboard/latest revision unchanged,
      and keeps the window open for retry.

## 7. Project context (FR-G4)

- [ ] **Registry hot-add (FR-G4.3):** edit `registry.toml`; the new project
      appears in the tray within ~5 s without a restart.
- [ ] **Active-project switch (§ 9.2):** switching projects mid-recording does
      **not** corrupt the in-flight job; the persisted session is attributed to
      the project that was active at record start (§ 5.4).
- [ ] **Removed active project (FR-G4.7):** deleting the active project from the
      registry clears the active selection (tray reflects `(no project)`).

## 8. History viewer (FR-G6)

- [ ] **Open-history hotkey** (⌃⌥V on macOS, Ctrl+Alt+V on Linux/X11) opens
      history from Idle; rows are searchable, the latest revision shows, and
      copy actions place the right text on the clipboard.

## 9. HTTP server (FR-G10)

- [ ] **Dictation from a browser:** `cargo test --test live_openai -- --ignored`
      transcribes the WebM/Opus fixture, and a clip recorded in Command Center
      comes back as cleaned text.
- [ ] **Field prompts:** `cargo test --test live_field_prompts -- --ignored`
      passes against the installed Claude CLI.
- [ ] **Independent of the hotkeys:** a `POST /transcribe` during an active
      hotkey recording completes; the indicator, clipboard, and hotkey recording
      are unaffected.
- [ ] **Default-port collision with legacy TS serve (FR-G10.8):** when `7880` is
      held by a legacy TS `serve`, the Fix-deps panel says "legacy TS serve is
      already running on this port", not a generic bind error.

## 10. Lifecycle & supervision (FR-G1 / § 5.8)

- [ ] **Single-instance (FR-G1.5):** a second launch brings the resident instance
      forward and exits 0. On macOS, `cargo run` while the LaunchAgent is
      resident prints the `launchctl unload …` hint; on Linux it does not print
      macOS/launchctl instructions.
- [ ] **macOS — LaunchAgent restart after `kill -9`:** launchd relaunches the app
      (KeepAlive.Crashed); a tray **Quit** stays down
      (KeepAlive.SuccessfulExit = false).
- [ ] **Linux — no fake launch-at-login:** Setup contains no Launch at login row
      or Enable/Disable button. Shama starts manually unless the user configures
      desktop autostart outside the app.
- [ ] **Clean shutdown (FR-G1.4):** SIGINT/SIGTERM and tray Quit cancel in-flight
      jobs, flush SQLite, dismiss the indicator, and unlink the socket.
- [ ] **Actor-panic policy (§ 5.8):** a forced state-actor panic exits non-zero
      and launchd restarts; a pipeline-task panic degrades to Idle with a surfaced
      error (does not kill the app).

## 11. Storage (§ 7)

- [ ] **Schema-version mismatch on launch** (simulate by bumping the embedded
      `SCHEMA_VERSION`): `history.sqlite` (+ `-wal`/`-shm`) is wiped & recreated,
      a "history was reset" notification appears, and the app does not crash;
      the platform credential store + `registry.toml` are untouched.
- [ ] **Plaintext-history disclosure (§ 7):** the disclosure is shown and its
      acknowledgement persists in `preferences.toml`. It names
      `~/Library/Application Support/Shama/history.sqlite` and Keychain on macOS,
      or `$XDG_DATA_HOME/shama/history.sqlite` (normally
      `~/.local/share/shama/history.sqlite`) and Secret Service on Linux.
- [ ] **Linux — XDG override:** with a temporary `XDG_DATA_HOME`, history is
      created under `$XDG_DATA_HOME/shama/history.sqlite`, not under the macOS
      Application Support path.

## 12. Packaging / distribution (Phase 6)

- [ ] **macOS — Notarization smoke test** on a clean account: Gatekeeper accepts
      the launch (no "unidentified developer" block).
- [ ] **macOS — `claude` path resolution for a launched-at-login app:** with the app
      started by launchd (not a shell), `claude` still resolves (PATH/common
      locations) or the cached `app_meta.claude_path` is used.
- [ ] **Linux/X11 — clean build host:** Rust 1.92 or newer plus
      `build-essential`, `pkg-config`, `libasound2-dev`, `libgtk-3-dev`,
      `libdbus-1-dev`, and `libxkbcommon-x11-0` builds all targets successfully.
- [ ] **Linux/X11 — AppIndicator runtime:** with
      `libayatana-appindicator3-1` (or `libappindicator3-1`) and an
      AppIndicator-compatible tray host installed, the tray icon and menu appear
      and GTK events remain responsive.
- [ ] **Linux — Secret Service:** with an unlocked Secret Service provider on the
      session bus, Setup saves the OpenAI key and transcription works immediately
      and after relaunch. Without a provider,
      the failure is surfaced and the app does not claim the key was saved.
- [ ] **Diagnostic-bundle generation (§ 5.8):** produces a complete zip with the
      log file, `app_meta`, registry metadata, and recent error rows.
