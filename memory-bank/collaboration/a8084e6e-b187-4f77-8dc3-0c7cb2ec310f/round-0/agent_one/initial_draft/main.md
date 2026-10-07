# Shama design audit: *A Philosophy of Software Design*

**Author:** agent_one, initial draft. Review only: no repository files were changed.

## 0. Scope, operating envelope, and method

**Envelope assumed.** This review uses `ENVELOPE.md`:
- One owner is the user, the operator, and the person affected by failures.
- One resident instance runs on macOS or Ubuntu, with one active transcription pipeline.
- UI events, cancellation, and background work can overlap inside that instance.
- History is disposable. Preferences, project configuration, and credentials must survive.
- There are no public consumers, but the OpenAI, Claude CLI, and local HTTP `serve` contracts still matter.

Under this envelope, two kinds of finding count:
- **Overbuilt:** a mechanism for a condition the envelope excludes.
- **Underbuilt:** an in-envelope condition that nothing handles.

**Spec constraint.** `CLAUDE.md` says to "strictly adhere to the spec". Some remedies below remove mechanisms that the spec names, so those are marked **spec amendment needed** and gathered in §5.

**Method.**
1. **General review of the core.** I read these myself: `actor/mod.rs`, `actor/pipeline.rs`, `actor/supervisor.rs`, `backends/*`, `server/mod.rs`, `main.rs`, `bootstrap.rs`, `domain/*`, and `error.rs`.
2. **Parallel peripheral reads.** Three sub-reviews covered audio/backends/prompts, history/projects/config, and ui/platform. I re-checked every high- and medium-severity claim from them against the code before including it.
3. **Red-flag pass.** I checked RF01–RF14 and S01–S16 systematically (table in §3).
4. **Git history.** There are 19 commits.
   - `src/main.rs` changed in 9 of the 18 commits after the initial one, making it the hotspot.
   - The file-mode feature (`6b475c1`) touched 8 files, including **both** cleanup-prompt assemblers.
   - The latest "Bug fixes" commit (`7c704e9`) touched 12 files.

**Limits.**
- Nothing was built or run.
- The Linux compile failure (F12) is inferred from `cfg` predicates.
- UI claims come from tracing the code; the egui harness was not run.
- Line numbers refer to the current worktree at `7c704e9`.

---

## 1. Summary: the most consequential problems

Most problems trace to one root cause: **a decision with two owners, or an owner that publishes less than its consumers need**, so those consumers reconstruct it on their own. Four of these are behavior defects the owner would hit in normal use:

1. **Choosing an active project makes recordings fail silently** (F1).
   - `sessions.project_id` has a foreign key to a `projects` table that no production code writes.
   - The clipboard is set only after the history insert succeeds.
   - So any recording with a project selected loses the user's text.
2. **macOS notifications are never shown** (F2). The main-thread handler calls back into the same proxying backend, so each notice re-queues itself every frame and `show()` is never called. Together with F1, failures are invisible.
3. **Shell-mode cleanup sends Claude the clipboard prompt set** (F3).
   - Cleanup prompts are assembled twice, once in `actor/pipeline.rs` and once in `ClaudeCliCleanup::assemble`.
   - The backend copy ignores the `shell_*` files and `shell_claude_model`.
   - History records the shell prompt that was never sent.
4. **Surfaces infer state the actor doesn't publish** (F4). This shows a false "Cleanup failed" strip, a green "copied" toast after a clipboard failure, a History window opening while busy, a Setup gate that can't close after the key is saved, and hotkey conflicts that never reach the tray.

The structural costs behind recurring work:
- The actor stores per-phase data in about 10 independent `Option` fields and dispatches commands from two places (F7).
- The eframe shell repeats the same window-lifecycle machinery for every surface (F9).
- A noticeable share of the code is mechanism with no live use (F10): the overlay backend, the awaited main-thread proxy, supervisor degrade paths, and two temp-file spools.

**Recommended order:**
1. Fix F1–F3 with small, ownership-correcting changes.
2. Complete the actor's published contract (F4, F5).
3. Delete dead mechanism (F10), with spec amendments where needed.
4. Restructure the actor's state (F7) and the eframe shell (F9) when the next feature touches them.

---

## 2. General review

### 2.1 What the design gets right (keep these)

- **The actor is the one owner of phase, with one command funnel.** Hotkeys, tray, UI, and HTTP all send `Command`s on one `mpsc` (`domain/commands.rs`). `serve` 409 gating rides the same phase check. This is the right shape for "one pipeline at a time" in this envelope.
- **Stages are awaited inside the actor task, not spawned.** Combined with `CancellationToken`s, cancellation works without shared mutable state. This fits one pipeline and one instance.
- **The pure decision table in `actor/pipeline.rs`.** The row builders (`session_from_cleanup`, `correction_from_cleanup`, `evaluate_correctability`) are pure and testable.
- **Deep modules that hide a lot behind small interfaces:**
  - `OpenAiTranscription`: retry, backoff, cancel, and multipart.
  - `TokioProcessSpawn`: `setsid`, process-group SIGTERM→SIGKILL, concurrent pipe draining, timeout.
  - `audio/normalize.rs`: mixdown, resample, saturation.
  - The capture ring: allocation-free callback.
  - `HistoryStore`: one connection, transactional session plus `last_session_id`, and wipe-and-recreate on a schema bump. That last one is proportionate because history loss is acceptable.
- **Real DI seams**, each with a fake or a degraded production stub:
  - `TranscriptionBackend`, `CleanupBackend`, `ProcessSpawn`, `HttpExecutor`, `Sleeper`, `AudioCapture`, `SnapshotResolver`.
  - `ClipboardBackend`, `NotificationBackend`, `FeedbackSoundBackend`, `HotkeyBackend`, `LaunchAgentBackend`.
- **The UI surface signature.** `show_*(ui, &Vm, &mut UiState, …) -> Option<Action>` is a good seam; the kittest harness drives it. `ui/viewmodel.rs` does real translation and is not a pass-through layer.
- **Prompt templates** in `prompts/` are shared by all three cleanup modes and pinned by golden vectors.
- **Comment quality is generally high.** Comments state intent and rationale, with spec references. The problems in F14 are stale comments, not echo comments.

### 2.2 Where complexity concentrates

| Theme | Where | Findings |
|---|---|---|
| A decision with two owners | Cleanup prompt (pipeline vs backend), registry (TOML vs `projects` table vs in-memory list), project display name, dependency health, "is a correction in progress / did it fail", "may History open", latest revision text | F1, F3, F4, F8, F13 |
| Contracts carried as strings or inference | `serve` errors as `"msg\|kind"`; failure inferred from `UiEvent::Error` plus current phase; `e.to_string().contains("incompatible")` | F4, F5 |
| Actor state representation | About 10 `Option` fields tied to `Phase` by convention; two command dispatchers | F7, F8 |
| eframe shell hotspot | `ShamaApp`: about 30 fields; one repeated window-lifecycle pattern; ad hoc repaint wakeups; a global `PLATFORM_FOR_UI` | F9 |
| Mechanism without a live use | Overlay path, awaited proxy, supervisor degrade, temp spools, no-op commands, `Phase::Error` | F10 |
| Promises with no enforcing owner | Max recording duration, retention, logging, default project, Input Monitoring status | F11 |
| Platform selection | `cfg(unix)` vs `cfg(target_os = "macos")` disagree for the same decision | F12 |

---

## 3. Red-flag pass

Every red flag and diagnostic was checked. "Found" means it was substantiated and links to the findings in §4. "Not material" means it was checked and judged acceptable.

| ID | Red flag | Result |
|---|---|---|
| RF01 | Shallow module | Found, minor. `SupervisionPolicy::on_task_exit` forwards to `classify_join_failure`. `MacosOverlayBackend` forwards to no-op handlers. `Repaintable`/`run_pump` is generalized for one context. Deep modules exist alongside them (§2.1). → F10 |
| RF02 | Information leakage | **Found, dominant.** Prompt-mode selection, registry/project rows, phase→string maps, the 409 message, the latest-revision rule, app_meta keys, the model id. → F1, F3, F5, F8, F13 |
| RF03 | Temporal decomposition | Found. Prompts are assembled before transcription (empty transcript, vocab only), again after it, and a third time inside the backend. Each stage knows the mode rules. → F3, F6 |
| RF04 | Overexposure | Found, minor. `CleanupInput` makes every caller set five mode-defining fields. `HistoryStore::open_at` takes three paths that SQLite derives itself. A few untunable knobs exist. → F3, F10, F11 |
| RF05 | Pass-through method | Found, minor. `SupervisionPolicy`, `pipeline::in_memory_threshold`, `MacosOverlayBackend`. → F10 |
| RF06 | Repetition | Found. The window lifecycle ×4 in `main.rs`. Phase sets in about 6 places. The conflict string ×2 in the actor plus a constant in the server. Phase→string maps ×3. Key-label code ×2. The latest-revision rule ×3. → F5, F8, F9, F13 |
| RF07 | Special-general mixture | Found. `CleanupBackend` holds the correction-vs-normal flow policy (`Fallback` vs `Failed`). The config resolver stamps an audio format. The registry poll re-sends `SetActiveProject` to refresh UI names. → F3, F4, F13 |
| RF08 | Conjoined methods | Found. `handle` and `await_stage` split command handling. You can't follow `on_quit_confirmed` without knowing that `await_stage` consumes the same command. Deferred-viewport closures plus `UiIntent` plus `SharedUiData` must be read together. → F7, F9 |
| RF09 | Comment repeats code | Not material. Comments are mostly intent and rationale. |
| RF10 | Implementation docs in interface | Found, minor. `ServeTranscribe` documents the `AppError::Other` encoding. `claude_cli.rs` documents an `app_meta` write that doesn't exist. → F5, F14 |
| RF11 | Vague name | Found, minor. `AppError::Other` used as a protocol. `indicator_project_name` used for the root window. `Health::Setup`. → F5, F13 |
| RF12 | Hard to pick name | Found, minor. `write_transcribe_failed_or_cancelled_correction(cancelled: bool, …)`. `ActorBackends` holds non-backends (resolver, capture). → F7 |
| RF13 | Hard to describe | Found. `CleanupInput`: "correction when `refinement_instructions` is set, else file mode when non-empty `prior_output`, else normal; correction wins". `MacosNotificationBackend` says the handler calls `show()`, but it doesn't. → F2, F3 |
| RF14 | Nonobvious code | Found. The notification self-loop, failure inferred from a generic error, error-string sniffing, unreachable arms in `on_quit_confirmed`, production branches that exist for tests (`audio_capture: None`, `supply_audio`). → F2, F4, F7 |
| S01 | Coordinated edits for one decision | Found. File mode needed edits to both assemblers. Adding a `Phase` needs edits in about 6 predicate sites, most not compiler-checked. → F3, F8 |
| S02 | Undiscoverable companion changes | **Found, severe.** A project selection needs a matching `projects` row, which only tests create. A new serve failure kind silently maps to `transcribe_failed`. → F1, F5 |
| S03 | State threaded through uninterested layers / global bag | Found. `PLATFORM_FOR_UI` `OnceLock` global next to `Services`. → F9 |
| S04 | Configuration exports an unsolved decision | Found. `main_thread_proxy.*` tunes a path that is never awaited; `recording.in_memory_threshold_bytes` changes nothing; settings are parsed but never read. → F10, F11 |
| S05 | Accessors expose a representation | Found. `Session` exposes raw JSON columns and each caller re-parses them; the UI reads a key that doesn't exist. Generic `get_meta`/`set_meta` are public. → F13 |
| S06 | Avoidable error or special state | Found. `MissingKeyTranscriber` needs a relaunch. `Phase::Error` is never entered. `CleanupOutcome::Fallback.text` is never read. → F4, F8, F3 |
| S07 | Repeated handlers for the same response | Found, minor. Five `write_*correction*` helpers. Cancelled→Fallback mapping in several places. → F3, F7 |
| S08 | Every caller repairs the same failure | Found. The actor maps backend `Err` to `Fallback` "defensively". `pipeline.rs` maps `Failed`→fallback and `Fallback`→failed "defensively". → F3 |
| S09 | False success after a failure | **Found.** Clipboard failure followed by a success toast. Notifications that never show. A retention label with no pruning. `let _ = store.delete_session(..)`. `latest_clean_text(..).ok()` turns a DB error into "no text". → F2, F4, F11 |
| S10 | Missing informal contract | Found. What `AppState.active_project_name` means; that clipboard delivery depends on persistence. → F1, F4 |
| S11 | Familiar appearance, different meaning | Found. Two `AudioFormat` types; two `format_elapsed` (`"01:05"` vs `"1:05"`); `Mode` vs `SessionMode`; two project-name helpers with different removed-id semantics. → F13 |
| S12 | Inheritance coupling | Not applicable. Only a trait default `arm()`. |
| S13 | Feature patches accumulate | Found. `active_project_name` workarounds in 3 places; `request_repaint` calls added bug by bug; the `correction_failed` flag. → F4, F9 |
| S14 | Speculative generality | **Found.** → F10 |
| S15 | Stale or duplicated design knowledge | Found. → F14 |
| S16 | Simple interface hides an essential guarantee | Found. "Persist before deliver"; max duration never enforced; Input Monitoring status hidden. → F1, F11, F4 |

---

## 4. Findings

Findings are ranked by consequence, reach, how often the affected work occurs, and confidence. Each lists evidence, consequence, mechanism, remedy, and tradeoff.

### F1. Recordings with an active project fail to persist, and the clipboard depends on history. Severity high, confidence high.

*Red flags:* S02, RF02, S16, envelope consistency.

**Evidence:**
- `history/schema.sql:15-26`: `projects` is a "registry cache", and `sessions.project_id TEXT REFERENCES projects(id)`. `store.rs:106` turns `PRAGMA foreign_keys` on.
- `HistoryQueries::upsert_project` (`queries.rs:187`) is the only writer to `projects`, and only tests call it:
  - `queries.rs:669-684` explicitly asserts that an orphan session insert is rejected.
  - `actor/mod.rs:2342-2349` seeds project rows "so the durable session FK holds".
- In production, selecting a tray project sends `SetActiveProject(Some(id))`. The selection is persisted and restored at startup (`main.rs:319`). `RecordingJob` carries `project_id` into `insert_session`.
- `commit_normal_session` (`actor/mod.rs:768-791`) sets the clipboard, plays the fallback sound, emits `SessionCommitted`, and replies to `serve` **only inside `Ok(session_id)`**. On `Err` it raises an error (invisible on macOS, see F2) and returns to Idle.

**Consequence:**
- Once the owner picks any project, every hotkey recording fails with an FK violation. The cleaned text never reaches the clipboard, and no toast appears.
- Because the selection is restored, this persists across restarts until "No project" is chosen.
- `serve` requests pass `project_id: None` and keep working, which hides the problem.

**Mechanism:** The registry has three representations:
- `registry.toml`, the source of truth.
- `Arc<RwLock<Vec<ValidProject>>>`, the live list.
- The `projects` table, a planned cache that was never built: `ARCHITECTURE.md:45` lists `projects/cache.rs`, which doesn't exist.

The FK makes session persistence depend on a companion write that nothing performs and nothing points to. The test harness made the missing write invisible by doing it itself.

Separately, "deliver output" is ordered after "persist history", even though the envelope says history is disposable and the dictation is what the owner wants.

**Remedy:**
1. Drop the `projects` table and the FK, keep `project_id` as plain TEXT, and bump `SCHEMA_VERSION`. The resulting wipe is acceptable under the envelope. The UI already resolves names from the live registry and marks unknown ids as removed (`viewmodel.rs:83-94`).
2. Make delivery independent of persistence:
   - Set the clipboard and reply to `serve` from the cleanup outcome first.
   - Then persist.
   - On a persistence error, warn, but don't take back the output.
3. Add one headless test that records with an active project using **production** wiring. Production setup should not depend on rows the harness inserts.

*Tradeoff:* History loses a stored snapshot of the project's name, which a live-registry lookup already covers. If the owner wants the old name of a removed project, store `project_name` on the session row instead of adding a table. Both are spec §7 schema changes.

### F2. macOS notifications are never shown, and each one loops through the main-thread queue. Severity high, confidence high.

*Red flags:* RF13, RF14, S09.

**Evidence:**
- `MacosNotificationBackend::notify` (`platform/macos/notification.rs:30-43`) only calls `proxy.dispatch_detached(MainThreadCommand::Notify{..})`. Its module doc says: "The actual `Notification::show()` lives in the main-thread handler."
- The handler (`main.rs:1331-1339`) does `self.services.notification.notify(level, &title, &body)`. `services.notification` is `platform.notification.clone()` (`main.rs:415`), the same `MacosNotificationBackend`. So it dispatches another `Notify`.
- `build_notification` is only called from its own test. `.show()` appears nowhere in `src`.

**Consequence:**
- Every actor notice, including "microphone unavailable", "transcription failed", "recording too short", "failed to persist session", the history-wipe notice, and the hotkey-reset notice, never reaches the user on macOS.
- Each notice re-enqueues one copy per processed frame indefinitely. `drain_main_thread` processes up to 64 per frame.

**Mechanism:** One trait name plays two roles: "post a notice from any thread" and "actually display it on the main thread". Each side assumes the other does the work. The handler depends on the abstraction where it should use the concrete OS call.

**Remedy:** Split the roles explicitly. The main-thread handler should call a concrete `macos::notification::show(level, title, body)`, which builds and shows the notification. Keep only the marshalling backend behind `NotificationBackend`. Add a unit test asserting the `Notify` handler doesn't re-enter the proxy. One option: make the handler a free function that takes the concrete shower.

*Tradeoff:* None worth noting.

### F3. Cleanup prompts are assembled twice. Shell mode cleans with the wrong prompt set, and the backend owns flow policy. Severity high, confidence high.

*Red flags:* RF02, RF03, RF07, RF13, S01, S08.

**Evidence:**
- **Owner 1.** `actor/pipeline.rs:143-199` (`assemble_normal_prompts`, `assemble_correction_prompts`) picks the file set by `PromptSet::for_mode(mode)`, so shell uses `shell_*` and `shell_claude_model`. This is what gets persisted to `sessions.prompt_inputs_json` and `cleanup_model`.
- **Owner 2.** `ClaudeCliCleanup::assemble` (`backends/claude_cli.rs:198-245`) re-derives the mode from `CleanupInput` fields and **always** reads `snap.context_files`, `snap.vocabulary_files`, `snap.instructions_files`, and `snap.claude_model`. No other code reads `shell_*` (`grep`: only `resolve.rs` writes them and `pipeline.rs` reads them).
- `pipeline.rs:167-169` admits the copy: "Mirrors the backend's `ClaudeCliCleanup::assemble` selection so the persisted row is truthful."
- `CleanupInput.prompt_inputs` carries the actor's assembled prompts, but no backend reads it (`grep`: tests only).
- **Change amplification.** Commit `6b475c1` (file mode) added the same `prior_output.filter(|p| !p.is_empty())` rule to both assemblers.
- **Flow policy is spread out.** The backend chooses `Fallback` vs `Failed` by `refinement_instructions.is_some()` (`claude_cli.rs:285-294`). `MissingClaudeCleanup` repeats that rule (`main.rs:557-567`). The actor then re-maps `Err` to `Fallback`/`Failed` itself (`actor/mod.rs:717-736`, `1306-1316`). `pipeline.rs:262-268` and `:385` map the "impossible" variants "defensively". `CleanupOutcome::Fallback.text` is never read (`pipeline.rs:256` binds `text: _`).

**Consequence:**
- Shell-mode recordings, and corrections of shell sessions, are cleaned with the clipboard instructions and model. This violates FR-G11.1, FR-G11.3, and FR-G11.6.
- History says otherwise, so correction "reproduction" is a fiction.
- Any future template or mode change needs coordinated edits in two modules plus the fake.

**Mechanism:** Cleanup has two parts that change for different reasons:
- **Prompt assembly** (what to say): which template and which file set.
- **Transport** (how to run `claude`): argv vs stdin, process group, timeout.

They were split across a module boundary that leaked both, and the leftover `CleanupInput` encodes mode as a precedence rule over three optional fields.

**Remedy (design it twice):**

*Option A (recommended): the actor assembles, and the backend transports.*
- `CleanupBackend::clean(&self, req: &CleanupRequest, cancel) -> Result<String>`, where `CleanupRequest { system_prompt, user_prompt, model: Option<String> }` is exactly `AssembledPrompts` minus the vocabulary prompt.
- Delete `ClaudeCliCleanup::assemble`, `AssembledCleanup`, the `is_correction` flag, `CleanupInput`'s five fields, and `MissingClaudeCleanup`'s flow sniffing. The missing-claude stub just returns `Err(Cleanup("claude not found"))`.
- The pure row builders in `pipeline.rs`, which already know the flow, decide the result once:
  - normal cleanup → keep raw text as fallback;
  - correction → failed attempt, no revision.
- `Cancelled` stays a distinct `AppError`.

Persisted equals sent by construction, because the persisted value is the request.

*Option B: the backend assembles and returns what it sent* (`CleanupResult { text, sent: AssembledPrompts }`). This keeps one owner, but the transcription vocabulary prompt and correction reuse still need assembly in the actor, so ownership splits again.

A is simpler: one owner of "what we say to models", and backends become plain transport.

*Tradeoffs:*
- This departs from the spec §6 `CleanupOutcome`/`CleanupInput` shapes (**spec amendment needed**).
- The `assemble_*` tests move from `claude_cli.rs` to `pipeline.rs`.
- Fakes and serve tests that script `Fallback{..}` need small rewrites.

Golden prompt vectors (`tests/prompt_parity.rs`) protect the assembly behavior during the move.

### F4. The actor's published contract is incomplete, so surfaces reconstruct facts, sometimes wrongly. Severity medium-high, confidence high.

*Red flags:* RF02, RF14, S09, S10, S13, S16.

`AppState` plus `UiEvent` is the contract between the actor and every surface. Where it omits a fact a surface needs, each surface infers it, and the inferences disagree.

**(a) False "Cleanup failed" strip.**
- `main.rs:1416-1424` sets `correction_failed = true` on **any** `UiEvent::Error` whenever the current phase is `CorrectingAwaitingInstructions`.
- `notify_ignored` emits `UiEvent::Error{Info}` (`actor/mod.rs:318-327`), and `ignored_hotkey_message(CorrectingAwaitingInstructions)` = "correction in progress" (`pipeline.rs:519-527`).
- So pressing the Correct-last or History hotkey while the correction window is open shows "Cleanup failed — clipboard and history are unchanged… Retry" (`ui/correction.rs:282-305`).
- The same happens on opening a degraded-context correction: the Warn is emitted just before `set_phase(CorrectingAwaitingInstructions)` (`actor/mod.rs:1010-1032`), and the UI reads the phase after.
- *Remedy:* a dedicated `UiEvent::CorrectionAttemptFailed { error }`, or `last_attempt_error` in the published correction state.

**(b) Success toast after a failed clipboard write.**
- `actor/mod.rs:773-785` reports a `set_text` error through `error()` (invisible, F2), then emits `SessionCommitted`. The UI shows "Cleaned · copied" (`main.rs:1374-1384`). Corrections behave the same (`:1350-1356`).
- `NoopClipboardBackend::set_text` returns `Ok(())` and is the non-macOS clipboard.
- *Remedy:* `copied: bool` on the commit events; the toast picks its variant from it.

**(c) "May History open?" has three answers.**
- The actor ignores it when not Idle (`actor/mod.rs:937-942`).
- The tray disables it when busy (`ui/tray.rs:229`).
- The hotkey pump opens it unconditionally (`main.rs:2053-2060`), and the tray pump opens it before sending the command (`main.rs:2020`).
- *Remedy:* one owner. Either the actor emits `UiEvent::OpenHistory` when allowed, or there is one `Phase::can_open_history()` used by all three.

**(d) Clear and Delete history bypass the actor.**
- The History window calls `store.delete_session` and `clear_history` directly, with errors discarded (`main.rs:1715-1736`).
- The actor's cached `last_session_id` goes stale, so tray "Correct last" stays enabled and then produces "no correctable session".
- `ui/mod.rs` says surfaces never call backends.
- *Remedy:* `Command::DeleteSession(id)` and `Command::ClearHistory`, so the actor maintains `last_session_id`.

**(e) `active_project_name` has no owner.**
- `main.rs:321-330` fills it at startup, and the actor sets it to `None` on every switch (`actor/mod.rs:920-922`).
- Three places compensate: `main.rs:1527-1536`, `main.rs:2266-2276`, and `viewmodel::indicator_project_name`, whose doc explains the workaround.
- The registry poll re-sends `SetActiveProject(Some(id))` just to refresh names (`main.rs:803-805`). That rewrites app_meta and emits `ActiveProjectChanged` each time `registry.toml` changes.
- *Remedy:* delete the field. Surfaces resolve names through one `ProjectRegistry::name_of(id)`, a small type around the shared `RwLock<Vec<ValidProject>>`. The poll stops sending commands except to clear a removed project.

**(f) Dependency health is frozen at launch, and part of it is unreachable.**
- `AppState.health` is set once from `DependencyReport::health()` (`main.rs:335`) and never updated.
- `DependencyReport::health` never yields `Health::Conflict`, so the tray's "Hotkey conflict" banner (`tray.rs:143,195,434`) is unreachable. Hotkey conflicts live in a separate UI-owned list.
- After the key is saved in Setup, `submit_api_key` updates the UI's copy of `deps`, but:
  - the actor still publishes `Health::Setup`;
  - `want_root_window_visible` and `ui()` keep showing Setup;
  - the transcription backend stays `MissingKeyTranscriber` until relaunch (`main.rs:2464-2471` admits this).
- Input Monitoring is checked (`platform/macos/hotkey.rs:187-199`) but only logged, because `HotkeyBackend::arm` returns `()`. The Setup rows hard-code `DepState::Ok` (`viewmodel.rs:286-300`).
- *Remedy:*
  1. Give health one owner, the actor. Add `Command::DependenciesChanged(DependencyReport)` and fold in hotkey conflicts and Input Monitoring (`arm()` returns its status).
  2. Define the missing-key error out of existence: `OpenAiTranscription` takes a `KeyProvider` (the existing `KeychainReader` seam) and reads the key per request. Saving the key then takes effect immediately, and `MissingKeyTranscriber` disappears.
  3. Fit to envelope: a Keychain read per dictation is negligible for one user.

**(g) Hotkey press-to-toggle is resolved outside the actor from a possibly stale snapshot.**
- `hotkey_to_command` (`main.rs:672-697`) reads `state_rx.borrow().phase` in the forwarder task and picks Start, Stop, StartDictate, or StopDictate.
- The actor re-checks the phase anyway. Fast double presses or tray-plus-hotkey races can produce "recording in progress" ignore notices.
- *Remedy:* `Command::RecordToggle(Mode)`, interpreted by the actor against its true phase. The forwarder becomes a stateless mapping.

**(h) The correction window loads its target separately from the actor's correction context.**
- The actor loads the base session and latest text into `CorrectionContext` (`actor/mod.rs:965-1030`).
- The UI separately queries `get_session` plus `session_detail` and recomputes "latest" as `corrections.last()` or `clean_text` (`main.rs:1485-1511`), keyed on `last_session_id`.
- They agree today because both orders match, but the rule lives in three places (two CTEs plus the Rust version).
- *Remedy:* publish the correction target when the actor enters `CorrectingAwaitingInstructions`, for example `UiEvent::CorrectionOpened { target }`.

### F5. The `serve` reply protocol is pipe-delimited strings in `AppError::Other`. Severity medium, confidence high.

*Red flags:* RF02, RF10, RF11, S02.

**Evidence:**
- The actor sends `AppError::Other(format!("{error}|{kind}"))` (`actor/mod.rs:1531-1535`).
- The 409 literal `"recording or transcription already in progress|{phase_name}"` appears twice (`:1482-1485`, `:1656-1659`).
- The server parses with `rsplit_once('|')` (`server/mod.rs:476-481`) and compares against its own `CONFLICT_MESSAGE` (`:461`). It maps tokens back with `display_state_from_token` (`:507-528`), which duplicates `display_state(&Phase)` (`:490-503`) and the actor's `phase_name` (`actor/mod.rs:1679-1691`).
- Unknown tails silently become `transcribe_failed`.
- Success uses a typed `ServeStatus`; failure doesn't.

**Consequence:** Adding a failure kind (say, `cancelled`) compiles and silently maps wrong. Three phase→string tables must agree. A conflict message containing `|` would mis-split. The HTTP contract is external, so it matters even in a one-user envelope.

**Remedy:** `type ServeReply = Result<ServeTranscribeResponse, ServeError>`, with:
```rust
enum ServeError {
    Busy { phase: Phase },
    TranscribeFailed(String),
    CleanupFailed(String),
    Cancelled,
}
```
The server maps it with one exhaustive `match` and one `display_state(&Phase)`. This deletes `split_tail`, `display_state_from_token`, `phase_name`, and `CONFLICT_MESSAGE`.

*Tradeoff:* None. Behavior is pinned by the §16.4.1 acceptance tests.

### F6. One `Option` means both "were there vocabulary terms?" and "what do we send?", so the base transcription prompt is never sent. Severity medium-low, confidence high.

*Red flags:* S11, RF03.

**Evidence:**
- `assemble_normal_prompts` stores `None` when the capped prompt equals `TRANSCRIPTION_BASE` (`pipeline.rs:157-165`). The comment says "we still send it to OpenAI but persist `None`".
- The actor sends that same `Option` (`actor/mod.rs:637,650`), and `openai.rs:206-212` omits the field for `None`.
- Spec §6 (`voice-to-text-gui-spec.md:785`): "`Accurately transcribe the spoken audio.` plus `Domain vocabulary: ...` when terms exist."
- The vocabulary pre-pass also assembles the whole cleanup prompt with an empty transcript and throws away its diagnostics (`actor/mod.rs:628-636`).

**Consequence:** Projects without vocabulary get no transcription prompt, a parity deviation the prompt-vector tests can't see because they test the builder, not the wire value.

**Remedy:** Separate the two values, for example `TranscriptionPrompt { wire: String, has_terms: bool, diagnostic }`, and build it independently of the cleanup prompt. This also removes the empty-transcript pre-pass.

### F7. The actor's per-phase data is in about 10 independent `Option`s, and command handling is split across two dispatchers. Severity medium (structural), confidence high.

*Red flags:* S16, RF08, RF06, RF14, RF12.

**Evidence:**
- `StateActor` (`actor/mod.rs:186-228`) holds these fields, each documented as "`Some` only while …":
  - `job`, `recording_session`, `captured`, `recording_samples`, `recording_started`
  - `correction`, `correction_audio`, `correction_cancel`
  - `serve_reply`, `quit_pending`
- Five reset helpers each clear a different subset: `finish_to_idle`, `return_correction_to_idle`, `stay_open_for_retry`, `discard_recording_session`, `shutdown`. For example, `finish_to_idle` doesn't clear `correction`; `on_cancel` must do that first (`:881-885`).
- **Two dispatchers.**
  - `handle()` (`:410-430`) runs when idle.
  - `await_stage()` (`:1615-1675`) runs during a stage and re-implements `Cancel`, `Quit`, `QuitConfirmed` (via the `quit_pending` flag), the `ServeTranscribe` 409, and the busy notice.
  - So `on_quit_confirmed`'s `Cleaning`/`Transcribing`/`Correcting*` arms (`:1558-1587`) are unreachable: those phases only occur inside `await_stage`. Its comment speculates "if it gets a chance".
- **Two transition implementations.** `AppState::with_phase` (`domain/state.rs:112-119`, test-only) and `StateActor::set_phase` (`:284-292`) both encode the phase-transition invariant, and differ: only `set_phase` resets `mode`.
- **Production branches for tests.**
  - `audio_capture: Option<..>`, where `None` means "tests".
  - `supply_audio` is public.
  - The `else` branches in `on_stop_recording` and `on_stop_dictate` exist for tests, though a `FakeCapture` exists in `audio::capture::test_support`.
- `e.to_string().contains("incompatible")` (`:474`) classifies an error by its message text.

**Consequence:**
- Every cancel, quit, or failure path requires knowing which subset of fields to reset. Bugs in this area show up in history: commit `52a5f77` "Fix audio capture drain, dictation capture, indicator timer…" (+169 lines in the actor), and `7c704e9` (+158).
- A reader can't tell from `on_quit_confirmed` how quitting during cleanup actually works.

**Mechanism:** The invariant "this data exists exactly in these phases" lives in comments, not in the type. Command semantics depend on whether a stage is in flight, so they are split by call stack.

**Remedy (incremental):**

1. **Make phase-carrying state a type.** Data then exists only in the phases that use it, and "go idle" is `self.activity = Activity::Idle`; dropping the old value releases the mic and tokens. The public `Phase` becomes `self.activity.phase()`.
   ```rust
   enum Activity {
       Idle,
       Recording { job: RecordingJob, capture: LiveCapture }, // session + samples + started
       Processing { job: RecordingJob, cancel: CancellationToken, reply: Option<ServeReplyTx> },
       Correcting { ctx: CorrectionContext, step: CorrectionStep },
   }
   enum CorrectionStep {
       Awaiting,
       Dictating(LiveCapture),
       TranscribingInstr(CancellationToken),
       Cleaning(CancellationToken),
   }
   ```
2. **One dispatcher.** Smallest step: have `await_stage` forward every command to a single `handle_while_busy(cmd)` that `handle()` also uses for busy phases, and remove the unreachable arms.
   - *Fuller step:* keep the in-flight stage as an owned future in the run loop (`select!` over `cmd_rx` and `stage`), so every command goes through `handle()` and stage completion arrives as an event.
   - Stage futures then need owned inputs. Backends are already `Arc`, and the audio is already cloned.
3. Replace `audio_capture: Option` and `supply_audio` with the existing `FakeCapture`.
4. Classify capture errors with a typed `AudioError` instead of matching on message text.

*Tradeoffs:* Moderate refactor of the most important module. The §16.1 trace tests drive `handle()` directly and pre-queue commands for `await_stage`, so the harness needs a `step()`-style driver for the fuller option. Do step 2's small form first; do the enum when a phase feature next touches the actor. Don't do it as a standalone rewrite.

### F8. The phase classification is written out in about 6 places, mostly without the compiler's exhaustiveness check. Severity low-medium, confidence high.

*Red flags:* RF06, S01, S02, S06.

**Evidence:**
- `domain/state.rs:34-67`: `indicator_label` is exhaustive; `is_busy` is a negative `matches!`; `cancel_available` is a positive list.
- `ui/repaint.rs:56-74`: `phase_shows_indicator` and `needs_continuous_repaint`, unused in production.
- `main.rs:1764-1770` lists the `Correcting*` phases by hand.
- `CorrectionFlags::from_phase` (`ui/correction.rs:121-127`) and `ignored_hotkey_message` (`pipeline.rs:519`).
- `AppState.cancel_available` stores a copy of `phase.cancel_available()`, built by hand at `main.rs:334`.
- `Phase::Error` is never entered (no `set_phase(Phase::Error)` anywhere), yet every match must handle it.

**Consequence:** Adding a phase (for example `Uploading`) makes only `indicator_label` fail to compile. `is_busy` silently says yes and `cancel_available` silently says no, so the pill would show with no Cancel.

**Remedy:**
- One exhaustive classifier, `Phase::activity() -> {Idle, Live, Processing, AwaitingInput}`, with the other predicates derived from it.
- Delete `Phase::Error`, the stored `cancel_available`, and the two unused repaint predicates.
- With F7's `Activity` enum, this classifier falls out naturally.

### F9. The eframe shell (`ShamaApp`, about 1,500 non-test lines in `main.rs`) repeats a window-lifecycle pattern and wakes the UI by convention. Severity medium, confidence high.

*Red flags:* RF06, RF08, S03, S13.

**Evidence:**
- **Churn.** `main.rs` is the churn hotspot: 9 of 18 post-initial commits, including "polish" (+241) and "succeed-notification-style" (+198).
- **Field count.** `ShamaApp` (`main.rs:1062-1165`) has about 30 fields. Most are per-window lifecycle state repeated for History, Correction, Quit-confirm, Indicator, and Toast:
  - `*_open`, `*_focus_pending: Arc<AtomicBool>`
  - `Arc<Mutex<*State>>` cloned in and out every frame
  - `*_anchor`, `*_specialized`
- **One repeated pattern.** Every `render_*` (`main.rs:1522-1946`, `2087-2130`) repeats: builder → focus latch → lock/clone state → `show_*` → write back → map action → `close_requested` → intent.
- **Data loading.** It is done three ways: `SharedUiData` mutexes, `spawn_*_load`, and `UiIntent`.
- **Wakeups.** Every background source must remember `request_repaint()`, at 7 hand-placed sites (`main.rs:1218,1232,1456,1478,1508,1725,1735`). The comments record bugs fixed one by one (`:1201-1208`, "the window would never open"). Meanwhile `ui::repaint::run_pump` is generalized over a list of `Repaintable`s for exactly one context.
- **A global next to the DI struct.** `static PLATFORM_FOR_UI: OnceLock<PlatformForUi>` (`main.rs:445-462`) holds launch_agent, clipboard, hotkey, and keychain_writer beside `Services`, which already crosses the same runtime→eframe boundary. Every use handles an impossible `None` (`:2300, 2355, 2384, 2434`). This contradicts `ARCHITECTURE.md`'s "NO global singletons".

**Consequence:** Each new window or overlay behavior is a copy-paste of the lifecycle, and each new background source is a chance to forget a wake. The history above shows these are exactly the recurring edits.

**Remedy (pull complexity down into two small, deep helpers):**
- **A child-window helper.** Something like `ChildWindow<S>` owns the viewport id and builder, open flag, focus-on-open latch, `Arc<Mutex<S>>` round-trip, and close-requested handling. Each surface supplies only its body closure and action mapping.
- **An overlay helper.** Something like `OverlayAnchor` owns the "sample focused display on show, specialize the `NSWindow` once, reset on hide" latch for the pill and toast.
- **A `UiSender<T>`** wraps a channel sender plus `egui::Context` and wakes on every `send`. It replaces the scattered `request_repaint` calls and `Repaintable`.
- Move `PlatformForUi` into `Services`.
- Group per-surface state into `HistoryWindow`, `CorrectionWindow`, and so on, and move `ShamaApp` out of `main.rs` into `ui/app.rs`.

*Tradeoff:* Purely structural, so it should land with kittest snapshots as protection. It is worthwhile because this file is where most recent work lands.

### F10. Mechanism with no live use (overbuilt for the envelope). Severity medium in aggregate, confidence high, low risk to remove.

*Red flags:* S14, RF05, RF01, S04.

Each item below was traced with `grep`.

| Mechanism | Evidence it's dead or no-benefit | Action |
|---|---|---|
| `OverlayBackend`, `MacosOverlayBackend`, `NoopOverlayBackend`, `IndicatorState`, `IndicatorConfig`, `OverlayHandle`, `pipeline::indicator_state`, and its own `format_elapsed` (`"01:05"`, vs the UI's `"1:05"`) | `ActorBackends` has no overlay. Nothing calls `OverlayBackend`. The four `MainThreadCommand::*Indicator` handlers are acknowledged no-ops ("the pushed `IndicatorState` is advisory", `main.rs:1322-1326`). The pill renders from `AppState` via `PillModel`. | Delete. **Spec amendment** (§8 lists `OverlayBackend`; spec Phase 7 wants a Linux variant, so re-add when that is real) |
| Awaited `MainThreadProxy::dispatch` with warn/hard timeouts, `MainThreadProxySettings`, `AppError::MainThreadTimeout`, reply oneshots on every `MainThreadCommand`, `RefreshTray` | Every production call is `dispatch_detached` (notification, sound, overlay). `RefreshTray` is only built in tests. `run_eframe`'s 5 s wait is justified by "worst-case main-thread proxy hard-timeout (2 s)" (`main.rs:938-943`), which is never awaited. | Reduce `MainThreadCommand` to `{Notify, PlaySound}` over a plain unbounded channel. Spec §5.5's timeouts apply to "operations awaited from an async context", and there are none. |
| `AutoInsertBackend` and its Noop | No consumer. Spec §1.3 defers auto-insert. | Delete. **Spec amendment** (the spec wants the trait "structurally") |
| `SupervisionPolicy`, `SupervisedTask::{AudioDrain, Transcription, Cleanup, SqliteWrite}`, `SupervisionAction::Degrade` | Only the actor task is supervised (`main.rs:583-604`). Pipeline stages are awaited in-task, not spawned, so `Degrade` can't occur. Release builds use `panic = "abort"` (`Cargo.toml`), so a `JoinError` from a panic never reaches the supervisor there; launchd's `KeepAlive{Crashed}` already restarts. | Replace with the 10-line `actor_handle.await` check in `main.rs`, or drop it in favor of abort plus launchd. **Spec amendment** for §5.8's pipeline-task policy |
| `TempUpload` in `server/mod.rs:532-594` | Writes the already in-memory upload to disk (0o600), reads it straight back, then deletes it. Its comment admits it exists "only to mirror the TS lifecycle". NFR-G8 requires cleaning temp files that exist, not creating them. Peak memory doubles. | Delete, with `with_temp_dir` and the two 500 paths |
| WAV temp-file "spill" (`audio/encode.rs:4-8, 103-116`) | Claims to bound peak memory, but reads the whole file back into a `Vec` and keeps both. The bytes are then copied again (`actor/mod.rs:599, 654`, plus per retry). `recording.in_memory_threshold_bytes` therefore only writes the user's voice to disk. | Delete. Pass one `Vec<u8>` by move. Streaming is unnecessary at about 16 MiB per 8 minutes. **Spec amendment** (§5.7) |
| `Command::Quit` (actor `on_quit` is an empty body; the tray intercepts Quit locally), `Command::OpenSetup` (empty arm) | `actor/mod.rs:417, 1545-1552`; `main.rs:2022-2040` | Delete, or give them real semantics (see F4c) |
| `Phase::Error`, `TranscriptionContext.language_hint` (always `None`), `CleanupInput.prompt_inputs` (never read), `AppState::with_phase` (test-only), `pipeline::in_memory_threshold`, `HistoryStore::open`, `openai::AUDIO_FILENAME`/`AUDIO_MIME`, `search_history` (unused in production; see F11) | `grep` shows no production readers | Delete |

*Benefit:* Fewer concepts to learn, fewer dead paths to edit by mistake (the pill's data exists in three forms), and fewer stale docs.

*Tradeoff:* The deletions that touch spec-named items need the owner's agreement (§5).

### F11. Settings and UI promises with no enforcing owner. Severity medium, confidence high.

*Red flags:* S16, S09, S04.

**Evidence (each value is parsed, but nothing enforces it):**
- **Max recording duration.**
  - `RecordingConfigSnapshot.max_duration_ms` is resolved (`projects/resolve.rs:263-265`). The shell value is discarded with `let _ = inputs.settings_shell_max_duration_ms;` (`:267`).
  - `correction.instruction_max_duration_ms` is never read.
  - No actor code stops a recording at the cap; `recording_tick` only drains and updates the timer.
- **Retention.** `preferences.retention` feeds only the footer label (`main.rs:965-979`). No pruning query exists. The privacy notice tells the user to choose "a shorter retention policy" (`ui/setup.rs:502`).
- **Other parsed-but-unread values.** `logging.max_files`, `logging.full_sensitive_payloads`, `preferences.default_project_id`, and `plaintext_disclosure_acknowledged`. The `init_tracing` doc describes a rolling file log the code doesn't create.
- **Search exists twice.** `HistoryQueries::search_history` escapes LIKE wildcards and covers corrections, but nothing in production calls it. The History window filters 500 rows in memory and only sees revisions of rows already expanded. `ui/history.rs:14-17` claims the two are equivalent.

**Consequence:**
- Forgotten recordings grow without bound.
- Plaintext transcripts are kept forever while the UI says otherwise.
- `voice.json` `maxRecordingDuration` silently does nothing.
- A setting that looks real is worse than no setting.

**Remedy:** For each one, wire it or delete it:
- **Max duration:** a few lines in `recording_tick`: auto-stop when `elapsed >= job.config_snapshot.max_duration_ms`, using the shell or instruction cap where applicable.
- **Retention:** one pruning query, run at startup and after insert.
- **Search:** route the window through `search_history`, or delete it and document the in-memory behavior.

As a cheap guard, add a test listing which `Settings` and `Preferences` fields have a production reader, so a parsed-but-unread knob is a visible decision.

### F12. Platform selection is inconsistent with the macOS-plus-Ubuntu envelope. Severity medium if Ubuntu is truly in scope, confidence high from code reading (not compiled).

*Red flags:* RF02, S01 (one decision, "which platform implementation", spelled differently in different places).

**Evidence:**
- **Linux won't compile.** `platform::macos` is gated `#[cfg(target_os = "macos")]` (`platform/mod.rs:26-27`). But `main.rs:131-158` uses `shama::platform::macos::single_instance::…` under `#[cfg(unix)]`, which is true on Linux. So the `shama` binary should fail to compile on Ubuntu.
- **Unix code lives under `macos/`.** The UDS single-instance code and the `arboard` clipboard are both cross-platform Unix code. On Ubuntu the clipboard falls back to `NoopClipboardBackend`, which returns `Ok(())` (see F4b).
- **Argv limit.** The 256 KiB argv-transport threshold (`claude_cli.rs:54`, `config/mod.rs:127`) is reasoned about for macOS only. Linux limits a single argv string to 128 KiB (`MAX_ARG_STRLEN`), so prompts of 128–256 KiB would fail `execve` with E2BIG and silently fall back to raw text.
- **macOS paths in user-facing text.** `ui/history.rs:32` and `ui/setup.rs:502` hard-code the macOS database path.

**Remedy:**
- Move platform-neutral Unix implementations (UDS single-instance, `arboard` clipboard) to `platform/unix/` or `platform/common/`, and gate them by one predicate per capability.
- Add a Linux `cargo check` in CI.
- Lower the argv threshold on Linux, or use stdin there.
- Source displayed paths from `AppPaths`.

If Ubuntu isn't actually needed, narrow `ENVELOPE.md` and drop the pretense (the `wayland`/`x11` eframe features, the fallback module). Either answer is fine; the current state is neither.

### F13. Smaller leaks, duplicated decisions, and look-alike names. Severity low, confidence high.

*Red flags:* RF02, RF06, S05, S11.

- **Two types named `AudioFormat`.** `audio::AudioFormat` (filename/MIME) and `domain::snapshot::AudioFormat` (rate/channels/bits). The config resolver stamps the latter into every snapshot (`projects/resolve.rs:291`), even for WebM uploads. Audio format is a capture fact, not a configuration decision. *Remedy:* record the actual `audio::AudioFormat` on the session row and remove it from the config snapshot.
- **The transcription model id is copied.** `pipeline::TRANSCRIPTION_MODEL` duplicates `openai::MODEL`, with an incorrect rationale: `pipeline.rs` already imports `crate::backends`. *Remedy:* `TranscriptionBackend::model()`, or include the model in `RawTranscript`.
- **Same enum twice.** `Mode` and `SessionMode` hold the same three values, with mappings in `history/models.rs:92`, `actor/mod.rs:1037-1043`, and `viewmodel.rs:232`. *Remedy:* one enum, with the SQL string mapping in `queries.rs`.
- **Raw JSON columns** (S05). `Session` exposes `config_snapshot_json` and `prompt_inputs_json` as raw strings, and each caller re-parses. `viewmodel::serve_path_from_snapshot` reads `"project_path"`/`"projectPath"`, which the snapshot never writes (it writes `voice_json_path`), so the serve folder chip never appears. `list_history` loads up to 500 snapshots of up to 4 MiB each to extract that chip. *Remedy:* typed decoding in the store; exclude blobs from the list query.
- **False data in history.** Serve sessions persist `duration_ms = min_capture_ms` (`actor/mod.rs:1501-1505`).
- **Key labels.** `viewmodel::key_token_label` copies `platform::chord_key_label`. The tray and correction footer hard-code `⌃⌥R`/`⌃⌥V` (`tray.rs:221,228`; `correction.rs:277`), so they're wrong after a rebind. *Remedy:* render from live bindings with the one label function.
- **Split app_meta keys.** The `last_session_id` key is defined twice ("kept in sync", `queries.rs:20-21`). `get_meta`/`set_meta` are public, and `bootstrap.rs` owns another key. *Remedy:* each key and its typed accessor in one place; generic KV private.
- **Timestamps are UTC.** History times are shifted by the owner's UTC offset (`viewmodel::format_timestamp`, documented as deliberate). A single-user desktop app should show local time.
- **IDs are bare `i64`.** `SessionId` and `ProjectId` are aliases, and the store API uses bare `i64`. `correction_from_cleanup(session_id: i64, started_at: i64, created_at: i64, …)` would compile with swapped arguments. No swap bug was found. A `SessionId(i64)` newtype is cheap and matches "prioritize type safety", but it's optional.

### F14. Stale or misleading design documentation. Severity low, confidence high.

*Red flag:* S15.

- **`claude_cli.rs`.** Lines 33-34, 61, and 72 say the chosen transport "is returned to the caller (the actor persists it in `app_meta.cleanup_prompt_transport`)". Nothing returns or writes it.
- **`openai.rs`.** Lines 226-232 say Retry-After is capped to "the remaining total-timeout budget". It is capped to the full timeout, and each attempt has its own timeout.
- **`tray.rs`.** Lines 84-86 say Quit goes through `Command::Quit` because "the actor decides whether a prompt is needed". `main.rs` intercepts Quit and the actor's `on_quit` is empty.
- **`notification.rs`.** Lines 10-11 say the handler calls `show()`, which it doesn't (F2).
- **`lib.rs` header.** It says L1–L5 modules are "intentionally absent here until implemented". All are present.
- **`ARCHITECTURE.md`.** It lists `projects/cache.rs` (never built) and pins `AppError` as "must not change shape without a contract update". `AppError::Other` already carries a hidden protocol (F5).
- **`schema.sql`.** Lines 73-77 list app_meta keys that are never written and settings that are never enforced (F11).
- **`store.rs`.** Lines 208-210 claim a wipe never leaves partial state, but the delete loop can remove the database and then fail on `-wal`.

*Remedy:* Fix in the same change as the related finding. Keep the build contract (`ARCHITECTURE.md`) in sync when F3, F5, and F10 change pinned signatures.

### Checked and rejected (don't refactor these)

- **`AppError` string variants.** Only `Cancelled` is matched; the rest are displayed. That's proportionate. The exception is `Other` used as a protocol (F5).
- **The `HistoryStore`/`queries.rs` split.** Store handles file lifecycle and queries handle rows; callers see one type. Fine, apart from the app_meta key split (F13).
- **Long functions in the actor and `main.rs`.** Length alone isn't the problem; the findings above are about duplicated ownership and repeated patterns.
- **`SnapshotResolver` with one production implementation.** It is the seam that keeps the actor off the filesystem, and tests use it.
- **The main-thread proxy as a concept.** `NSSound` is `!Send`, so marshalling is needed. Only the awaited/timeout half is dead (F10).
- **Wipe-and-recreate with no migrations.** Right-sized for disposable history. The one tension is that `hotkeys_json` lives in the disposable database (§5).
- **Wildcard CORS and no auth on the loopback server.** These are deliberate, documented compatibility tradeoffs, and the bind is loopback by default with a warning otherwise.

---

## 5. Spec tensions for the owner to decide

`CLAUDE.md` requires strict spec adherence. These recommendations conflict with the current spec text, or expose places where the spec itself is heavier than the envelope:

1. **§6 `CleanupInput`/`CleanupOutcome` shapes (F3).** The spec's types put flow policy (`Fallback` vs `Failed`) in the backend. Option A needs §6 to describe a transport-only backend.
2. **§8 `OverlayBackend` and `AutoInsertBackend` (F10).** Both are required "structurally", but no code path uses them. Recommend deferring to the phase that implements them.
3. **§5.5 proxy timeouts and §5.8 pipeline-task degrade policy (F10).** §5.5 is vacuous (no awaited main-thread calls). §5.8 is unreachable: stages aren't tasks, and release builds abort on panic.
4. **§5.7 WAV spill and NFR-G8 serve temp files (F10).** Neither bounds anything. NFR-G8 only needs cleanup of temp files that exist.
5. **§7 `projects` table (F1).** Remove it, or specify who maintains it. Today the spec requires an FK to a cache the spec never says how to fill.
6. **`hotkeys_json` in app_meta (spec line 176).**
   - User preferences sit in the database that is wiped on schema bumps.
   - After a wipe, an absent value yields `reset = false`, so no notice is shown.
   - `ENVELOPE.md` says preferences survive.
   - The spec choice is explicit, so this is the owner's call. Moving bindings to `preferences.toml` (written atomically) would match the envelope.

---

## 6. Recommended change sequence

Each step names the verification that protects it (Q56).

1. **Correctness, small and local.** Each is a few dozen lines.
   - F1: drop the `projects` FK, deliver before persisting, and add a production-wired active-project test.
   - F2: show notifications on the main thread. Add a handler test that asserts no re-dispatch.
   - F11: enforce max duration.
   - F4a: add `CorrectionAttemptFailed`. F4b: add `copied: bool`.
   - *Protection:* the actor §16.1 traces and `tests/history_store.rs`.
2. **One owner for cleanup prompts (F3, Option A)** and the separate transcription prompt (F6).
   - *Protection:* the prompt-parity golden vectors, plus a new actor trace asserting that shell mode sends `shell_*` content to a recording fake backend.
3. **Typed contracts at the actor boundary.**
   - F5: `ServeError`.
   - F4c–h: `RecordToggle`, history-mutation commands, delete `active_project_name`, actor-owned health with a lazy key provider, published correction target.
   - *Protection:* the §16.4.1 serve acceptance tests and kittest snapshots.
4. **Delete dead mechanism (F10)** together with the §5 spec amendments.
   - *Protection:* the compiler, plus existing tests. Expect fewer lines and fewer concepts, with no behavior change.
5. **Structural, when next touched.**
   - F7: one dispatcher first, then the `Activity` enum. F8: phase classifier.
   - F9: `ChildWindow`, `OverlayAnchor`, `UiSender`, and `PlatformForUi` into `Services`.
   - F12: platform layout and a Linux check.
   - F13 and F14 alongside.
   - *Protection:* the actor traces (with a `step()` driver) and the UI harness snapshots.

The design premise in steps 3 and 5 is that the actor's published state and events should be complete enough that no surface infers a fact. If the published contract later needs per-surface special cases to stay complete, revisit that premise, for example with dedicated per-surface view-state channels.
