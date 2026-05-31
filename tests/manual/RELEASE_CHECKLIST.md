# Shama — Manual Release Checklist

Versioned checklist (spec § 16.5) for behavior that **cannot** be exercised in
CI: real hardware (microphone, keyboard, multi-display), macOS permissions,
launchd, Gatekeeper/notarization, and live OpenAI/Claude calls. Run the full
list on a clean macOS account before tagging a release; update it alongside any
Phase 6 polish that changes observable behavior.

- **Build under test:** `__VERSION__` (`shama --version` / `Cargo.toml`)
- **macOS version:** `__MACOS__`
- **Tester / date:** `__TESTER__` / `__DATE__`

Mark each item ✅ pass / ❌ fail / ⚠️ N/A with a note.

---

## 1. Hotkeys (FR-G2)

- [ ] **Default chords register** on a fresh machine: Record (⌃⌥Space), Shell
      (⌃⌥S), Correct last (⌃⌥R), Open history (⌃⌥V).
- [ ] **Hotkey conflict handling (FR-G2.8):** when a default accelerator is
      already claimed by another app, registration fails *gracefully* and the
      Setup → Rebind panel offers a working rebind (no crash, tray shows the
      conflict/degraded badge).
- [ ] **Input Monitoring denied:** with the permission off, hotkey registration
      fails and the Rebind/permissions panel surfaces it (FR-G2.8); granting it
      and relaunching restores hotkeys.
- [ ] **Press-to-toggle sanity (FR-G2.1)** on a real keyboard: one press starts
      recording, the next stops it; rapid double-press does not wedge state.

## 2. Recording indicator (FR-G3)

- [ ] **NSPanel show/hide** appears top-center below the notch/menu bar and
      dismisses on return to Idle.
- [ ] **Multi-display:** the pill anchors correctly on the active display, incl.
      a secondary display with a non-zero origin.
- [ ] **Spaces / full-screen apps:** the pill floats above a full-screen app and
      across Space switches (status-bar window level, all-Spaces behavior).
- [ ] **Cancel control (FR-G3.6):** the pill's Cancel (× / Esc) aborts the
      in-flight job and the pill dismisses immediately.

## 3. Microphone & permissions

- [ ] **Microphone denied:** recording attempt posts a notification and the
      Settings deep-link opens the right pane; granting + relaunch works.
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

- [ ] **⌃⌥S records**, transcribes with **shell-mode vocabulary**, cleans with
      the **shell-mode prompt set**, and produces a `mode = 'shell'` session in
      history (the indicator shows the shell badge while recording).

## 6. Correction (FR-G7 / § 9.4) — live backends

- [ ] **Correct last (⌃⌥R)** opens the correction window pre-filled with the
      latest revision; a typed instruction re-runs cleanup and updates the
      clipboard + a `corrections` revision row.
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

- [ ] **⌃⌥V opens history** from Idle; rows are searchable, the latest revision
      shows, and copy actions place the right text on the clipboard.

## 9. HTTP server (FR-G10)

- [ ] **`serve` accepts a request while idle:** `POST /transcribe` with a WAV
      returns the GUI shape `{ rawText, cleanText, status, sessionId }`.
- [ ] **Concurrent recording refused cleanly:** a `serve` request during an
      active hotkey recording returns `409 { error, state }`; a hotkey during an
      active `serve` pipeline is ignored with the § 5.3 notice.
- [ ] **`GET /health`** returns `{ status, version, activeJob }`.
- [ ] **Default-port collision with legacy TS serve (FR-G10.8):** when `7880` is
      held by a legacy TS `serve`, the Fix-deps panel says "legacy TS serve is
      already running on this port", not a generic bind error.

## 10. Lifecycle & supervision (FR-G1 / § 5.8)

- [ ] **Single-instance (FR-G1.5):** a second launch brings the resident
      instance forward and exits 0; `cargo run` while the LaunchAgent is resident
      prints the `launchctl unload …` hint.
- [ ] **LaunchAgent restart after `kill -9`** of the running app: launchd
      relaunches it (KeepAlive.Crashed); a tray **Quit** stays down
      (KeepAlive.SuccessfulExit = false).
- [ ] **Clean shutdown (FR-G1.4):** SIGINT/SIGTERM and tray Quit cancel in-flight
      jobs, flush SQLite, dismiss the indicator, and unlink the socket.
- [ ] **Actor-panic policy (§ 5.8):** a forced state-actor panic exits non-zero
      and launchd restarts; a pipeline-task panic degrades to Idle with a surfaced
      error (does not kill the app).

## 11. Storage (§ 7)

- [ ] **Schema-version mismatch on launch** (simulate by bumping the embedded
      `SCHEMA_VERSION`): `history.sqlite` (+ `-wal`/`-shm`) is wiped & recreated,
      a "history was reset" notification appears, and the app does not crash;
      Keychain + `registry.toml` are untouched.
- [ ] **Plaintext-history disclosure (§ 7):** the disclosure is shown and its
      acknowledgement persists in `preferences.toml`.

## 12. Packaging / distribution (Phase 6)

- [ ] **Notarization smoke test** on a clean macOS account: Gatekeeper accepts
      the launch (no "unidentified developer" block).
- [ ] **`claude` path resolution for a launched-at-login app:** with the app
      started by launchd (not a shell), `claude` still resolves (PATH/common
      locations) or the cached `app_meta.claude_path` is used.
- [ ] **Diagnostic-bundle generation (§ 5.8):** produces a complete zip with the
      log file, `app_meta`, registry metadata, and recent error rows.
