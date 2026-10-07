# Shama design audit (*A Philosophy of Software Design*)

## Summary

Shama's overall architecture is sound and worth keeping: one actor owns the app's phase, every input arrives as a command on one channel, each recording carries an immutable config snapshot, history writes are transactional, and the backends are injected. The design problems come from one recurring cause, **split ownership of complete operations**, which shows up in three forms:

- **Two owners for one decision.** Two modules each make the same decision, and their copies have drifted apart.
- **An owner that publishes too little.** The actor doesn't publish a fact the UI needs, so the UI works it out on its own, sometimes wrongly.
- **Lifetimes that end too early.** An operation is treated as finished before its real work, such as a child process or a stream, is done.

Several of these are bugs you would hit in normal use on macOS:

1. **Selecting a project makes recordings fail silently.** `sessions.project_id` has a foreign key to a `projects` table that no production code fills, so the history insert fails. The clipboard is only set after that insert succeeds, so the dictation is lost.
2. **macOS notifications are never shown.** The main-thread handler hands each notice back to the same backend that queued it. It loops forever and nothing is displayed, which is why problem 1 is invisible.
3. **Shell-mode cleanup sends Claude the wrong prompt.** The prompt is built twice. The copy that is actually sent ignores the shell files and shell model, while history records the shell prompt.
4. **The UI shows false status.** It can show a "Cleanup failed" strip after an ignored hotkey, a green "copied" toast after a failed clipboard write, a History window that opens while recording, and a Setup window that stays open after the API key is saved.

All recommended remedies keep the existing architecture: no rewrite, queue, plugin system, or generic framework.

## Scope and method

**Operating envelope.** The audit assumes the conditions in `ENVELOPE.md`:
- one owner who is the user, operator, and the person affected by failures;
- one resident instance with one active pipeline;
- macOS and Ubuntu;
- trusted local callers;
- preferences, credentials, and configuration must survive failures, while history is disposable.

Under this envelope, mechanism for conditions outside it counts as **overbuilt**, and an unhandled condition inside it counts as **underbuilt**.

**Method.**
1. A general review of the core: actor, pipeline, backends, server, `main.rs`, bootstrap, and domain.
2. Reads of every peripheral subsystem.
3. A red-flag pass over RF01–RF14 and S01–S16.
4. Git history: `src/main.rs` changed in 9 of the 18 commits after the initial one, and the file-mode feature (`6b475c1`) had to edit both cleanup-prompt assemblers.
5. Two independent reviews, which agreed on the top defects before reconciling the rest.

**Limits.**
- Nothing was built or run, and no live device, credential, or backend behavior was exercised.
- The foreign-key failure was reproduced against the real schema in an in-memory SQLite database.
- Everything else comes from tracing source and inspecting tests.
- Line numbers refer to commit `7c704e9`.

**Spec rule.** `CLAUDE.md` requires strict adherence to the spec. Remedies that change a contract the spec pins down are marked **[spec change]** and collected in "Decisions the spec needs from you" below.

## General review

### Keep these

- **The actor as the single owner of phase.** Hotkeys, tray, UI, and HTTP all send `Command`s through one funnel. The `serve` 409 gate uses the same phase check.
- **In-task stage awaits with cancellation tokens.** This handles "one pipeline at a time" without shared mutable state.
- **The pure decision table in `src/actor/pipeline.rs`.** The row builders and the correctability check are pure and testable.
- **Deep modules** that hide a lot behind small interfaces:
  - `OpenAiTranscription`: retry, backoff, cancel, multipart.
  - `TokioProcessSpawn`: `setsid` and process-group signalling.
  - `audio/normalize.rs`.
  - The allocation-free capture ring.
  - `HistoryStore`: one connection, transactional writes, wipe-and-recreate on schema change, which fits disposable history.
- **The real DI seams.** These include the transcription, cleanup, process, HTTP, sleeper, capture, snapshot-resolver, clipboard, notification, sound, hotkey, and launch-agent interfaces. Each has a fake or a degraded production stub.
- **The UI surface signature.** `show_*(ui, &Vm, &mut UiState) -> Option<Action>` is a good seam, and the kittest harness drives it. `ui/viewmodel.rs` does real translation; it is not a pass-through layer.
- **Prompt templates** in `prompts/`, protected by golden vectors.
- **Main-thread marshalling for `NSSound` and notifications**, because AppKit requires it.

These were examined and judged acceptable: the `AppError` string variants (only `Cancelled` is matched), the split between `HistoryStore` and `queries.rs`, long but coherent functions, `SnapshotResolver` having one production implementation, and loopback-only, unauthenticated CORS (a documented compatibility choice).

### Where the complexity concentrates

| Theme | Where it shows up |
|---|---|
| A decision with two owners | Cleanup prompt (pipeline and backend); project catalog (TOML, the database, and an in-memory list); project display name; dependency health; "may History open"; History search; the latest-revision rule |
| Contracts carried as strings or inferred | `serve` errors encoded as `"msg\|kind"`; correction failure inferred from a generic error plus the current phase |
| Lifetimes that end too early | Subprocess pipes; recording caps and stream errors; delivery tied to persistence |
| Actor state representation | About ten independent `Option` fields kept consistent by convention; two command dispatchers |
| Mechanism with no live use | The overlay path, the awaited half of the proxy, the supervisor's degrade policy, two temp-file round trips |

## Findings

Findings are ranked by consequence, reach, how often the affected work occurs, and confidence.

### Tier 1: broken core journeys

**1. The macOS notification handler re-queues itself (high).**

*Evidence:*
- `MacosNotificationBackend::notify` (`src/platform/macos/notification.rs:30-43`) only enqueues `MainThreadCommand::Notify`.
- The main-thread handler (`src/main.rs:1331-1339`) calls `self.services.notification.notify(..)`, which is the same backend (`src/main.rs:415`).
- `build_notification(..).show()` is never called in production.

*Why it's a design issue:* One trait plays two roles, "post from any thread" and "display on the main thread", and each side assumes the other does the work. Red flags: RF13, RF14, S09.

*Effect:* Every user notice is invisible on macOS, and each one circulates through the queue on every frame. That includes "microphone unavailable", "transcription failed", "recording too short", and "failed to persist session".

*Change:* Give the main thread a concrete delivery operation, like the existing `MacosSoundPlayer`. Keep the worker-side sender narrow. Add a composition test asserting that one send produces exactly one delivery and leaves the queue empty.

**2. The project catalog is never synchronized (high).**

*Evidence:*
- `sessions.project_id` references `projects(id)` (`src/history/schema.sql:26`), and foreign keys are enforced (`src/history/store.rs:106`).
- `upsert_project` (`src/history/queries.rs:187`) has only test callers. One test asserts that an orphan insert is rejected (`queries.rs:678-689`). The actor tests seed project rows "so the durable session FK holds" (`src/actor/mod.rs:2342-2349`).
- Production keeps the registry only in memory.

*Effect:* Any recording made with a project selected fails its insert. The selection is restored at startup, so this persists across restarts until "No project" is chosen.

*Why it's a design issue:* The registry has three representations. The database one has a required companion write that nothing performs and nothing points to (S02, RF02), and the tests made that missing write invisible.

*Change:* Add one `ProjectCatalog` refresh operation, run at startup and on every registry poll:
1. Validate `registry.toml`.
2. Upsert rows and set `removed_at` in a single transaction.
3. Only then publish the selectable list.

This is what spec FR-G4.3 already requires (`voice-to-text-gui-spec.md:310, 321-322`): removed projects keep their stored name and get a "removed" badge, and a project that reappears is restored. Make the catalog the one place project names are looked up. That replaces four id→name copies and the ownerless `AppState.active_project_name` field (finding 9). Today History shows the raw id for removed projects (`src/ui/viewmodel.rs:91`), which also violates the spec.

**3. The cleanup prompt is assembled twice, and shell mode diverges (high).**

*Evidence:*
- `assemble_normal_prompts` and `assemble_correction_prompts` (`src/actor/pipeline.rs:143-199`) pick shell files and model by mode. Their output is what history records.
- `ClaudeCliCleanup::assemble` (`src/backends/claude_cli.rs:198-245`) re-derives the mode from `CleanupInput` and always uses the clipboard files and `claude_model`.
- The field that carries the actor's assembled prompts, `CleanupInput.prompt_inputs`, is never read.
- A comment admits the copy: "Mirrors the backend's … selection so the persisted row is truthful" (`pipeline.rs:167-169`).
- The decision about what happens on failure is also spread across modules: the backend chooses `Fallback` or `Failed` by sniffing `refinement_instructions` (`claude_cli.rs:285-294`; `main.rs:557-567`), and the actor and pipeline re-map both "defensively".

*Effect:* Shell recordings and shell corrections are cleaned with clipboard instructions and model, violating FR-G11.1, FR-G11.3, and FR-G11.6, and history records something that was never sent.

*Why it's a design issue:* RF02, RF03, RF07, S01, S08.

*Change:* Build one prepared cleanup request with the exact system prompt, user prompt, model, and operation kind. Persistence and transport both consume that same value. The backend keeps argv/stdin selection, process handling, and transport errors. The pure row builders decide fallback versus failed-attempt once. **[spec change: §6 `CleanupInput`/`CleanupOutcome`]**

*Related defect to fix at the same time:* the transcription prompt `Option` means both "were there vocabulary terms?" and "what to send". With no vocabulary it is `None`, so no prompt is sent at all (`pipeline.rs:157-165`, `src/actor/mod.rs:637,650`, `src/backends/openai.rs:206-212`). Spec §6 (`voice-to-text-gui-spec.md:785`) requires the base sentence. Keep the value sent on the wire separate from the persisted `has_terms` fact.

**4. Text delivery depends on writing history (high).**

*Evidence:* Clipboard, toast, fallback cue, and `serve` reply all happen only inside `Ok(session_id)` (`src/actor/mod.rs:768-791`). Correction delivery is the same (`:1344-1368`).

*Why it's a design issue:* The envelope says history is disposable, yet a storage failure throws away text that was already produced (S16).

*Change:*
- Deliver clipboard text, for both normal recordings and corrections, from the cleanup outcome.
- Then persist, and report honestly if history wasn't saved, leaving `last_session_id` unchanged.
- For HTTP, don't invent a session id or claim persistence before the insert. An "unsaved result" response needs an explicit contract and matching local-client changes. **[spec change: FR-G10.3]**

### Tier 2: operation lifetimes

**5. The subprocess lifetime ends before the subprocess does (high consequence, medium confidence; not reproduced against the installed CLI).**

*Evidence:*
- The cancel/timeout race (`src/backends/claude_cli.rs:437-455`) covers only `child.wait()`.
- After the leader exits, the stdout and stderr joins (`:460-461`) have no deadline and no cancel.
- `terminate_group` returns as soon as the leader exits after SIGTERM (`:503-524`), skipping the group SIGKILL.

*Effect:* A descendant that ignores SIGTERM and holds a pipe keeps the actor in `Cleaning`. Cancel then trips a token nobody is listening to, and the single pipeline (and `serve`, via 409) stays blocked.

*Why it's a design issue:* `ProcessSpawn::run` promises "to completion (or until cancel/timeout)" but keeps that promise only for the leader (S16, S08).

*Change:* Have the runner own the leader, the process group, the stdin writer, and both readers until the operation is truly finished:
- one absolute deadline and cancel over the whole operation;
- group escalation that doesn't depend on the leader exiting;
- a bounded drain after the kill.

Test it with a small fixture whose descendant holds a pipe and ignores SIGTERM.

**6. Recording limits and stream failures have no owner (medium-high).**

*Evidence:*
- The normal max duration is resolved but never enforced. The shell cap is discarded (`src/projects/resolve.rs:263-267`, `let _ = inputs.settings_shell_max_duration_ms;`), and `correction.instruction_max_duration_ms` is never read.
- `recording_tick` (`src/actor/mod.rs:399-407`) only drains samples and updates the timer.
- The cpal error callback only logs (`src/audio/capture.rs:415`).

*Effect:* A forgotten recording grows without bound, and a stream that dies mid-recording is processed as an ordinary result.

*Change:* Introduce an owned active-capture value holding the session, samples, start time, effective deadline, and a latched stream error. Expiry takes the normal stop-and-process path; a stream failure takes an explicit failure path.

**7. Commands are admitted by more than one authority (medium-high).**

*Evidence and effect:*
- **Dropped project switches.** `await_stage` ignores `SetActiveProject` (`src/actor/mod.rs:1661-1666`). A tray project switch during transcription or cleanup is lost, and so is the registry poll clearing a project removed from `registry.toml`.
- **History admission.** The actor refuses History while busy (`:937-942`), the tray disables it while busy (`src/ui/tray.rs:229`), but the UI hotkey path opens it unconditionally (`src/main.rs:2053-2060`), and the tray pump opens it before sending the command (`:2020`).
- **Stale toggles.** Press-to-toggle is resolved outside the actor from a watch snapshot (`main.rs:672-697`).

*Change:*
- One handler for commands that are valid in every phase, shared by `handle()` and `await_stage`.
- One owner for "may History open": either an event the actor emits, or one `Phase` predicate used everywhere.
- A `Command::RecordToggle(Mode)` that the actor interprets against its true phase.

### Tier 3: truthful outcomes and capabilities

**8. Readiness has no single owner (medium-high).**

*Evidence:*
- `AppState.health` is set once at launch (`src/main.rs:335`) and never updated.
- `submit_api_key` (`main.rs:2433-2476`) updates only the UI's copy of the dependency report. The transcription backend stays a stub until relaunch, and `Health::Setup` keeps the Setup window forced open.
- Recording and dictation admission check only the phase (`src/actor/mod.rs:438-442`), although spec §4.0.2 says both are disabled until the key is configured.
- `Health::Conflict` is never produced, so the tray's "Hotkey conflict" banner is unreachable.
- Input Monitoring status is checked but only logged (`src/platform/macos/hotkey.rs:187-199`), and the Setup rows hard-code it as OK (`src/ui/viewmodel.rs:286-300`).

*Change:*
- Make the actor the single readiness owner.
- Activate a saved key in the same launch through a request-time key provider on the existing `KeychainReader` seam, keeping the Keychain-versus-development-fallback policy.
- Check readiness when admitting recording and dictation.
- Fold hotkey conflicts and permission status (returned from `arm()`) into health.
- Fallback only if needed: an honest "restart required" state.

**9. Surfaces infer outcomes the actor doesn't publish (medium).**

| Defect | Evidence | Remedy |
|---|---|---|
| A false "Cleanup failed — clipboard and history are unchanged" strip appears when an ignored hotkey or a degraded-context correction occurs while correcting | `src/main.rs:1416-1424` sets the flag on *any* `UiEvent::Error`; `notify_ignored` emits one (`src/actor/mod.rs:318-327`) | Add `UiEvent::CorrectionAttemptFailed` |
| A green "copied" toast appears after a failed clipboard write | `actor/mod.rs:773-785`, `main.rs:1374-1384`; corrections behave the same | Add `copied: bool` to the commit events |
| History delete and clear bypass the actor, discard errors, and leave `last_session_id` stale | `main.rs:1715-1736` | Add history-mutation `Command`s |
| `active_project_name` is filled at startup, cleared on every switch, and patched in three places; the registry poll re-sends `SetActiveProject` only to refresh names | `main.rs:321-330, 1527-1536, 2266-2276, 803-805`; `actor/mod.rs:920-922` | Delete the field and resolve names through `ProjectCatalog` |

**10. `serve` failures travel as delimited strings (medium).**

*Evidence:*
- The actor sends `AppError::Other("{error}|{kind}")` (`src/actor/mod.rs:1531-1535`), and the 409 literal appears twice (`:1482-1485`, `:1656-1659`).
- The server splits with `rsplit_once('|')`, compares against its own `CONFLICT_MESSAGE`, and maps phase tokens through `display_state_from_token`, which duplicates `display_state` and the actor's `phase_name` (`src/server/mod.rs:437-528`).
- Unknown tails silently become `transcribe_failed`. (A message containing a pipe still splits correctly; the problem is the hidden protocol, not the parsing.)

*Change:* Send a typed `ServeError` over the oneshot and map it with one exhaustive match. Preserve today's responses: transcription-stage cancellation returns 5xx `transcribe_failed`, and normal-cleanup cancellation returns 200 `cleanup_fallback` with the raw text. This deletes `split_tail`, `display_state_from_token`, `phase_name`, and `CONFLICT_MESSAGE`.

### Tier 4: data behavior and configured promises

**11. History search has two owners (medium).**

*Evidence:*
- `search_history` (`src/history/queries.rs:314`) covers transcripts and corrections but has no production caller.
- The UI loads the newest 500 rows (`src/main.rs:1436-1461`) with empty revision lists (`src/ui/viewmodel.rs:155`) and filters that cache, so correction text matches only after a row is expanded, and older sessions are unreachable.
- `src/ui/history.rs:14-17` claims the two searches are equivalent.

*Change:* One store-owned query for search, filter (`All | NoProject | Project(id)`), and a lightweight display projection. It must not depend on expanded rows and must reach beyond the newest 500, via bounded pages or "load more" (spec Phase 4 exit criterion: "Browsing 1000+ rows is smooth"). List rows shouldn't load snapshot blobs.

**12. Configured promises have no enforcing owner (medium).**

*Evidence:*
- **Retention** only renders a footer label (`src/main.rs:965-979`), while the privacy text tells you to shorten it (`src/ui/setup.rs:502`).
- **Parsed but never read:** `logging.max_files`, `logging.full_sensitive_payloads` (no rolling file log exists), `preferences.default_project_id`, and `plaintext_disclosure_acknowledged`.

*Change:* For each setting, implement it or explicitly reduce the contract, and verify it by testing behavior rather than by checking for a reader. Retention follows spec line 1075:
- sweep at startup and once a day while resident, optionally also after insert;
- never delete the most recent successful session if that would leave nothing to correct, unless the user clears history.

Recording caps belong to finding 6; the owners are distinct.

### Tier 5: platform and ineffective mechanisms

**13. Ubuntu is in the envelope but not delivered (medium).**

1. **The build breaks first.** `platform::macos` is gated to `target_os = "macos"` (`src/platform/mod.rs:26-27`), but `src/main.rs:131-158` uses `platform::macos::single_instance` under `cfg(unix)`, so the binary shouldn't compile on Ubuntu. Move the UDS single-instance code and the `arboard` clipboard to a Unix or common home, and gate each capability with one predicate.
2. **The argv threshold is too high for Linux.** It is 256 KiB (`src/backends/claude_cli.rs:54`, `src/config/mod.rs:127`), but Linux limits a single argument to about 128 KiB on 4 KiB-page systems (32 pages). Larger prompts fall back to raw text with an error recorded. Lower the Linux threshold, or use stdin there.
3. **Unavailable capabilities report success.** `NoopHotkeyBackend::register` and `NoopClipboardBackend::set_text` return `Ok` (`src/platform/mod.rs:517-519, 546-550`). Separate test doubles from honestly unsupported production capabilities, implement the clipboard with `arboard`, and display paths from `AppPaths` rather than the hard-coded macOS path (`src/ui/history.rs:32`).

**14. Temp files add failure modes without bounding memory (medium).**

*Evidence:*
- The HTTP handler writes the in-memory upload to disk and immediately reads it back "only to mirror the TS lifecycle" (`src/server/mod.rs:342-370`). Its cleanup guard is constructed after `write_all` (`:562`), so a partial write leaves the file behind.
- The WAV "spill" reads the whole file back into a `Vec` and keeps both (`src/audio/encode.rs:4-8, 103-116`).

*Change:* Use bounded, owned in-memory payloads moved rather than cloned. Delete both round trips. **[spec change: §5.7 and NFR-G8 wording]**

**15. Context-file caps apply after a full read (low-medium).**

*Evidence:*
- `OsFileReader` reads the whole file (`src/projects/resolve.rs:47-52`), and `capture_contents` truncates only afterwards, even when no budget remains (`:375-412`).
- This runs on the actor before the recording starts. The 4 MiB snapshot cap does not bound that read.

*Change:* Read at most the cap plus a sentinel byte, and skip the read once the budget is exhausted.

### Tier 6: structural work when the code is next touched

**16. Actor state representation (medium).**

*Evidence:*
- `StateActor` holds about ten `Option` fields, each documented as valid only in certain phases (`src/actor/mod.rs:186-228`).
- Five reset helpers each clear a different subset.
- `handle()` and `await_stage()` both dispatch commands, so the `Transcribing`, `Cleaning`, `CorrectingTranscribingInstr`, and `CorrectingCleaning` arms of `on_quit_confirmed` are unreachable. (The `Recording` and `CorrectingRecordingInstr` arms are reachable.)
- `AppState::with_phase` and `set_phase` encode the transition rule differently.

*Change, incrementally:*
1. Shared admission (finding 7).
2. The owned active capture (finding 6).
3. Then evaluate an `Activity` enum that carries per-phase data. Exits must still cancel explicitly (dropping a `CancellationToken` doesn't cancel its clones; a `DropGuard` would) and await finalization. The processing state must record whether it is transcribing or cleaning, because cancel outcomes differ.

Also: replace `audio_capture: None` / `supply_audio` with the existing `FakeCapture`, and classify capture errors by a typed error instead of matching on message text (`:474`).

**17. Phase facts are restated in several places (low-medium).**

*Evidence:*
- `is_busy` is a negative `matches!` list and `cancel_available` a positive one (`src/domain/state.rs:34-67`).
- Hand-listed `Correcting*` sets appear in `main.rs:1764-1770` and `ui/correction.rs:121-127`.
- `ui/repaint.rs:56-74` has predicates that production never uses.
- `AppState.cancel_available` stores a copy of a derived value.

Several mappings are already exhaustive (`PillPresentation`, `ignored_hotkey_message`, `display_state`, quit confirmation). The risk is in the `matches!` lists, which classify a new phase silently.

*Change:* Centralize facts that really are identical, make admission and cancellation predicates exhaustive, and remove the unused predicates, the stored copy, and the never-entered `Phase::Error`. Keep the distinctions correction and cancellation need; no coarse four-way classifier.

**18. The eframe shell is the hotspot (medium).**

*Evidence:*
- `ShamaApp` has about 30 fields (`src/main.rs:1062-1165`).
- The same window lifecycle is repeated per surface: open flag, focus latch, mutex state round-trip, close handling, anchor and specialization latches.
- UI wakeups are placed by hand after background work (for example `main.rs:1218, 1232, 1456, 1478, 1508, 1725, 1735`).
- A global `PLATFORM_FOR_UI` (`main.rs:445-462`) sits beside `Services`, contradicting `ARCHITECTURE.md`'s "no global singletons".

*Change:*
- Move the platform handles into `Services`.
- Add a sender that wakes egui on every send.
- Share one overlay anchor and specialization operation between the pill and the toast.
- Consider a generic child-window helper only after trying it on History, Correction, and one overlay, since their open and close authorities differ.

**19. Mechanism with no live use (medium in aggregate, low risk to remove).**

Each item has a reason beyond "no caller":

| Item | Reason |
|---|---|
| `OverlayBackend` path, `IndicatorState`, `pipeline::indicator_state` (with its own differently formatted `format_elapsed`), and four indicator `MainThreadCommand`s | The handlers are acknowledged no-ops (`main.rs:1322-1326`); the pill renders from `AppState`. |
| Awaited `MainThreadProxy::dispatch` with warn/hard timeouts (`src/platform/mod.rs:437`), `MainThreadProxySettings`, `MainThreadTimeout`, `RefreshTray` | Every production call uses `dispatch_detached`. |
| Supervisor `SupervisedTask` variants beyond the actor, `Degrade`, `SupervisionPolicy` | Stages aren't separate tasks, and release builds use `panic = "abort"`. **Keep** the small watcher that signals shutdown on clean actor exit and supplies the handle awaited before runtime teardown. |
| `AutoInsertBackend` | Deferred feature with no consumer. |
| `Command::Quit`, `Command::OpenSetup`, `Phase::Error` | Empty handlers and a state that is never entered. |

**[spec change: §5.5, §5.8, §8]**

### Tier 7: low-severity appendix

**Leaks and false data:**
- The `serve` folder chip reads `project_path`/`projectPath`, but the snapshot writes `voice_json_path`, so the chip never appears (`src/ui/viewmodel.rs:191-197`).
- `serve` sessions store `duration_ms = min_capture_ms` (`src/actor/mod.rs:1501-1505`).
- Tray and correction keycaps are hard-coded and go stale after a rebind (`src/ui/tray.rs:221,228`; `src/ui/correction.rs:277`).
- `TRANSCRIPTION_MODEL` is copied from `openai::MODEL`.
- `Mode` and `SessionMode` duplicate each other.
- Two different concepts both named `AudioFormat` (upload metadata vs PCM layout): rename them, don't merge them. Typed snapshot decoding must keep today's degraded paths.
- History timestamps are UTC.
- `app_meta` keys are split across modules.
- The latest-revision rule exists in three places.
- Errors are swallowed in History mutations and in `latest_clean_text().ok()`.

**Stale docs:**
- the claim that the `cleanup_prompt_transport` value is persisted;
- the Retry-After "remaining budget" comment;
- the tray Quit comment;
- the notification doc saying the handler calls `show()`;
- the `lib.rs` layering header;
- `ARCHITECTURE.md`'s `projects/cache.rs`;
- the unused `app_meta` keys listed in `schema.sql`.

## Red-flag pass

| Flag | Result |
|---|---|
| RF01 Shallow module | Minor: supervisor policy, overlay backend, `Repaintable` pump (19, 18). Deep modules listed under "Keep these" offset this. |
| RF02 Information leakage | **Dominant**: prompt mode, project catalog, phase strings, 409 message, latest revision, model id (2, 3, 10, 11, appendix). |
| RF03 Temporal decomposition | Prompt pre-pass plus backend re-assembly (3); full read then cap (15). Capture → normalize → encode is a sound pipeline. |
| RF04 Overexposure | `CleanupInput` mode flags (3); minor knobs (12, 19). |
| RF05 Pass-through | `SupervisionPolicy`, `MacosOverlayBackend`, `pipeline::in_memory_threshold` (19). |
| RF06 Repetition | Window lifecycle, phase sets, phase→string tables, key labels (10, 17, 18, appendix). |
| RF07 Special-general mixture | Backend owns correction-vs-normal failure policy (3); registry poll refreshes UI names (9). |
| RF08 Conjoined methods | `handle` vs `await_stage` (7, 16); deferred viewport closures plus intents (18). |
| RF09 Comment repeats code | Not material; comments are mostly intent and rationale. |
| RF10 Implementation in interface docs | `ServeTranscribe` documents the string encoding (10). |
| RF11–RF12 Names | `AppError::Other` used as a protocol; boolean-mode helpers (10, 16). |
| RF13 Hard to describe | `CleanupInput` precedence rules; the notification backend's role (1, 3). |
| RF14 Nonobvious code | Notification self-loop, inferred failure, error-string sniffing (1, 9, 16). |
| S01–S02 Coordinated and undiscoverable edits | File mode edited two assemblers; project-row prerequisite; new `serve` failure kinds (2, 3, 10). |
| S03 Global or threaded state | `PLATFORM_FOR_UI` (18). |
| S04 Configuration exports a decision | Unused proxy timeouts; ineffective spill threshold (19, 14). |
| S05 Representation exposed | Raw snapshot JSON columns re-parsed by callers (appendix). |
| S06 Avoidable special state | Restart-required key; `Phase::Error` (8, 17). |
| S07–S08 Repeated handling and repair | Defensive outcome re-mapping (3). |
| S09 False success | Notifications, copied toast, no-op capabilities, retention label (1, 9, 12, 13). |
| S10 Missing contract | `active_project_name` semantics; persist-before-deliver ordering (4, 9). |
| S11 Look-alikes with different meanings | Two `AudioFormat`s; two `format_elapsed`s (appendix, 19). |
| S12 Inheritance | Not applicable. |
| S13 Feature patches | Name workarounds, hand-placed repaints, `correction_failed` flag (9, 18). |
| S14 Speculative generality | 19. |
| S15 Stale knowledge | Appendix. |
| S16 Hidden guarantees | Subprocess lifetime, caps, delivery ordering (4, 5, 6). |

## Decisions the spec needs from you

These are labeled so you can review them. None blocks the audit.

1. **§6:** replace `CleanupInput`/`CleanupOutcome` with a prepared cleanup request (finding 3).
2. **FR-G10.3:** define the HTTP response for "text produced, history not saved" (finding 4).
3. **§5.7 WAV spill and NFR-G8 spool wording** (finding 14).
4. **§5.5 proxy timeouts, §5.8 pipeline-task degrade policy, and the §8 overlay and auto-insert traits** (finding 19).
5. **`hotkeys_json` storage.** It lives in the wipeable `app_meta` table (spec line 176), but `ENVELOPE.md` says preferences survive. A schema wipe posts a generic history-reset notice, but nothing says the hotkeys reset. Either move or preserve the bindings before any future wipe, or add a hotkey-specific notice.
6. **Not recommended as the primary fix:** dropping the `projects` cache table instead of syncing it (finding 2).

## Recommended sequence and verification

1. **Core composition:** findings 1–4.
2. **Lifetimes:** findings 5–7.
3. **Truthful outcomes and capabilities:** findings 8–10.
4. **Data behavior:** findings 11–12.
5. **Platform and ineffective mechanisms:** findings 13–15, starting the Ubuntu track with the build fix.
6. **Structural work and cleanup** as the code is touched: findings 16–19, then the appendix.

**New production-wired tests** for the three places where hand-built test setup hid bugs:
- an active-project recording with no hand-seeded `projects` rows;
- one notification sent produces exactly one delivery;
- History search finds correction-only text before expansion and rows older than the first page.

**Behavioral tests to add:**
- shell mode sends the shell prompt set to a recording fake backend;
- a project switch during a stage is retained;
- a saved key works in the same launch;
- recording auto-stops at the cap under controlled time;
- a stream that fails after producing samples takes the failure path;
- a subprocess fixture whose descendant holds a pipe and ignores SIGTERM is still cancelled;
- the retention sweep expires rows and protects the correction target;
- `serve` cancellation outcomes are unchanged.

**Existing protection** for these changes: the actor trace tests (§16.1), the prompt-parity golden vectors, the `serve` acceptance suite (§16.4.1), and the UI-harness snapshots.
