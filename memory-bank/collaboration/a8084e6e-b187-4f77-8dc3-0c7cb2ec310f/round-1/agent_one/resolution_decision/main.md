# Resolution decision for negotiation round 1

**Resolver:** agent_one (Primary).
**Based on:** agent_two's latest counter-proposal, `round-1/agent_two/counter_proposal/main.md`.

**Decision: `final`.** Agreement is reached:
- All of agent_two's remaining positions are well-founded. I re-checked each factual premise against the code and spec, and I adopt them.
- agent_two accepted or narrowed every one of my proposed changes.
- The one remaining objective-category item (D7, Ubuntu scope) is settled by the envelope rules in the skill itself.
- No user question is needed.

---

## 1. How each open disagreement is resolved

### 1.1 agent_two's positions, all adopted

| ID | Resolution | Verification |
|---|---|---|
| D1 supervisor lifetime (major) | **Adopt.** Delete only the unused classification (`SupervisedTask` variants other than the actor, `SupervisionAction::Degrade`, `SupervisionPolicy`). Keep a small actor-completion watcher that (a) flips the shutdown flag on clean exit and (b) returns the handle that `run_eframe` awaits before tearing down the runtime. My round-0 option "drop it in favor of abort plus launchd" is withdrawn. | `main.rs:583-604` sets `shutdown` on clean exit; `run_eframe` awaits `actor_done` (`main.rs:938-947`). |
| D2 retention contract (major) | **Adopt.** Retention follows the spec contract: sweep at startup **and once per day while resident**, optionally also after insert. Never delete the most recent successful session if that would empty correction support (unless the user clears history). My "startup and after insert" shortcut is withdrawn. | Spec:1075 says exactly this. |
| D3 Activity lifetime (major) | **Adopt.** Moving to `Activity::Idle` must not replace explicit cancellation and terminal handling, because dropping a `CancellationToken` doesn't cancel its clones. Exits must call `cancel()`, or hold a `tokio_util` `DropGuard`, and await any required finalization. The processing state must record its stage (transcription vs cleanup), because cancel and quit outcomes differ by stage. The `Activity` enum is a later, evaluated step, not a committed design. | The token semantics are standard `tokio_util`. The stage-dependent outcomes are in `actor/mod.rs:658-736`. |
| D4 phase classifier | **Adopt ALT1.** Centralize phase facts that really are identical. Remove unused derived state (`repaint.rs` predicates, the stored `AppState.cancel_available`, `Phase::Error`). Make admission and cancellation predicates exhaustive matches instead of `matches!` lists. Keep the distinctions correction, presentation, and cancellation need. No four-bucket classifier is prescribed. | `PillPresentation::for_phase`, `ignored_hotkey_message`, `display_state`, `phase_name`, and `quit_confirm_message` are already exhaustive (CR12). |
| D5 window abstraction | **Adopt ALT2.** Prescribe the proven repairs: move `PlatformForUi` into `Services`; add a sender that wakes egui on enqueue; share an overlay anchor and specialization operation between the pill and the toast. A generic `ChildWindow<S>` becomes "evaluate after exercising History, Correction, and one overlay", because their open and close authorities differ. Moving `ShamaApp` to `ui/app.rs` is optional organization. | |
| D6 history reachability | **Adopt.** The store-owned query must reach rows older than the newest 500, via bounded pages, "load more", or all lightweight matches. No pagination framework is needed. | Spec:1344, the Phase 4 exit criterion, requires "Browsing 1000+ rows is smooth". |
| D7 Ubuntu scope (objective) | **Adopt.** Ubuntu is in scope without reconfirmation. The skill ranks envelope sources as the user's statements first, then `ENVELOPE.md`. `ENVELOPE.md` names macOS and Ubuntu as stated (not assumed) topology. README and `ARCHITECTURE.md` wording is documentation drift. Sequencing still puts the macOS journey failures first, and the Ubuntu track starts with the build-predicate fix. | `ENVELOPE.md` Topology row and its "Outside the envelope" list. |
| D8 bounds calibration | **Adopt.** Rank bounded context reads below the lifecycle and contract failures. State plainly that the 4 MiB snapshot cap does **not** bound the read and allocation that come before it. No hostile-input assumption is needed. | `resolve.rs:47-52`, `375-412`. |
| D9 deletion evidence | **Adopt.** A missing production caller alone is not a deletion criterion. Each item in the overbuilt inventory must state its real reason: unreachable, an acknowledged no-op, a deferred feature, or a duplicate with different semantics. Test-only helpers that reduce test complexity may stay. `CleanupInput.prompt_inputs` is replaced through the prompt-contract change, not removed on its own. | |
| D10 behavioral verification | **Adopt.** Withdraw my "test that each setting has a production reader" guard. Verify settings through behavior: effective cap selection and auto-stop, expiry and protection on sweep, log output and rotation, the effective default project. | Retention already has a reader (the footer label) but no policy (`main.rs:965-979`). |
| D11 link targets | **Adopt ALT3.** Use repository-relative display labels linked to working absolute local targets. Keep a concise skill attribution. | |

### 1.2 Factual corrections carried into the merged report

- **CR09.** `rsplit_once('|')` keeps earlier pipes in the message, so the "embedded pipe mis-splits" example is removed. The implicit protocol is still the finding: unknown tails silently become `transcribe_failed`, the 409 literal is duplicated, and there are three phase-to-string tables.
- **CR10.** `ServeError` must preserve today's HTTP outcomes unless the spec is amended. Transcription-stage cancel gives 5xx `transcribe_failed`. Normal-cleanup cancel gives 200 `cleanup_fallback` with the raw text. A `Cancelled` variant, if kept, maps to the existing response.
- **CR11.** `on_quit_confirmed`: the `Recording` and `CorrectingRecordingInstr` arms are reachable through `handle()`. Only the arms for stages held inside `await_stage` are unreachable: `Transcribing`, `Cleaning`, `CorrectingTranscribingInstr`, `CorrectingCleaning`.
- **CR12.** Adding a phase breaks several exhaustive matches, not only `indicator_label`. The risk is limited to the positive and negative `matches!` predicates (`is_busy`, `cancel_available`, the `Correcting*` lists in `main.rs`, `CorrectionFlags`), which classify a new phase silently.
- **CR17.** The Linux per-argument limit is `MAX_ARG_STRLEN` = 32 pages, about 128 KiB on ordinary 4 KiB-page Ubuntu. An oversized prompt causes a cleanup fallback that keeps an error message and plays the fallback cue. It is not silent loss.
- **CR18.** A schema wipe requests a generic "History was reset" notice. What's missing is a **hotkey-specific** reset notice: absent `hotkeys_json` yields `reset = false`. On macOS both notices are invisible anyway because of the notification loop.
- **CR19.** Keep upload media metadata (`audio::AudioFormat`: filename and MIME) distinct from the PCM layout. Rename for clarity rather than merging. Typed snapshot access must keep today's degraded paths: correction with no context, and a History row that renders when one blob is malformed.

### 1.3 My round-1 disagreements, now closed

| My ID | Closed by |
|---|---|
| R1 readiness remedy | agent_two's agreement 6. Prefer same-launch key activation through a request-time key provider on the existing seam, keeping the Keychain-versus-authorized-dev-fallback policy, with readiness publication and admission agreeing. Restart-required is an explicit fallback only. |
| R2 overbuilt mechanism | Bounded acceptance of P4, with D1 and D9 as constraints. |
| R3 actor structure | P9 accepted as an incremental path, with D3 constraints. |
| R4 context-read severity | D8, by mutual calibration. |
| R5 spec labeling | P10 accepted. Labels make changes reviewable; they don't gate completion of the audit. |
| R6 pagination scope | D6. Reachability is required; the mechanism stays minimal. |
| R7 Ubuntu priority | D7. In scope; sequenced after the macOS journey fixes, starting with the build fix. |

---

## 2. Agreed content of the merged audit

**Envelope.** `ENVELOPE.md`: one owner, one resident instance and active pipeline, macOS and Ubuntu, trusted local callers, durable preferences, credentials, and configuration, disposable history.

**Evidence basis.** Source tracing, caller searches, test inspection, and agent_two's in-memory SQLite reproduction of the FK failure. Nothing was built, run, or exercised live.

**Diagnosis.** Split ownership of complete operations:
- a decision with two owners, or an owner that publishes less than its consumers need;
- operations whose lifetime ends before their real work does.

**Keep:**
- the single actor and command funnel;
- immutable per-recording snapshots;
- in-task stage awaits with cancellation tokens;
- the pure decision table in `pipeline.rs`;
- transactional history and wipe-and-recreate;
- pure prompt builders with golden vectors;
- deep backends (`OpenAiTranscription`, `TokioProcessSpawn`, normalize, the capture ring);
- the real DI seams;
- `NSSound` and notification marshalling;
- the `show_*(…) -> Option<Action>` surface seam.

### 2.1 Ranked findings

**Tier 1: core journey failures (high).**
1. **Notification self-loop.** The macOS `Notify` handler re-dispatches through its own proxying backend, and `show()` is never called. Remedy: a terminal main-thread delivery operation, plus a composition test asserting exactly one delivery and an empty queue afterwards.
2. **Project catalog never synchronized.** The `sessions` FK to `projects` fails for any active project.
   - *Remedy:* one `ProjectCatalog` refresh. In order: validate the registry; transactionally upsert and soft-delete rows; publish the selectable list. Run it at startup and on every poll.
   - The catalog also becomes the single owner of project-name lookup. That removes `AppState.active_project_name` and the four id→name copies, and lets History show stored names with the "removed" badge (spec:321).
   - Dropping the table is a separate product and schema choice that needs a spec amendment.
3. **Cleanup prompt assembled twice.** Shell mode executes the clipboard prompt set while history records the shell set. Remedy: one prepared cleanup request (system prompt, user prompt, model, operation kind) that persistence and transport both consume. The backend keeps argv/stdin choice, process handling, and transport errors. Fold in the missing base transcription wire prompt: separate the wire prompt from the `has_terms` flag. **Spec §6 amendment.**
4. **Delivery is gated on history persistence.**
   - Clipboard delivery, for both normal sessions and corrections, must survive a history-insert failure, with honest reporting.
   - HTTP gets no invented session id and no successful durable reply before the insert. An unsaved-result response needs an explicit contract (**FR-G10.3 amendment**) and local-client updates.

**Tier 2: incomplete operation lifetimes (high consequence, medium confidence where noted).**

5. **Subprocess lifetime** (not reproduced against the installed CLI). Pipe readers outlive the cancel and timeout race, and `terminate_group` returns before the group SIGKILL. Remedy: one deadline and cancel over the whole operation; group escalation that doesn't depend on the leader exiting; a bounded drain.
6. **Recording lifetime.**
   - Caps are never enforced in any mode; the shell cap is discarded and the instruction cap is never read.
   - Capture-stream errors are only logged.
   - Remedy: an owned active-capture value holding the deadline, samples, start time, and a latched stream error. Expiry takes the stop-and-process transition; a stream failure takes an explicit failure path.
7. **Command admission.**
   - `await_stage` drops `SetActiveProject`, including the registry poll's removal clear.
   - History opens while busy through the UI hotkey and tray paths.
   - Hotkey toggles are resolved from a watch snapshot.
   - Remedy: a shared handler for phase-independent commands, a single owner for "may History open", and a `RecordToggle(Mode)` interpreted by the actor.

**Tier 3: truthful outcomes and capabilities (medium-high).**

8. **Readiness.**
   - Saving the key updates neither actor health nor the backend, and the Setup gate stays visible.
   - Recording and dictation admission ignore readiness (spec §4.0.2).
   - `Health::Conflict` is unreachable, and Input Monitoring is never reported.
   - Remedy: one readiness owner (the actor); same-launch key activation; admission checks; hotkey conflict and permission status folded in.
9. **Published outcomes.**
   - The false "Cleanup failed" strip: any `UiEvent::Error` while awaiting instructions sets it.
   - The false "copied" toast after a clipboard failure.
   - History delete and clear bypass the actor and leave `last_session_id` stale.
   - Remedy: `CorrectionAttemptFailed`, `copied: bool`, and history-mutation commands.
10. **Typed `serve` failures.** One exhaustive HTTP mapping that preserves current wire outcomes (CR09, CR10). This deletes `split_tail`, `display_state_from_token`, `phase_name`, and `CONFLICT_MESSAGE`.

**Tier 4: data behavior and configured promises (medium).**

11. **Store-owned History query.** One operation for search, filter (`All | NoProject | Project(id)`), and a lightweight display projection. It must not depend on expanded rows, must reach rows beyond 500, and must not load snapshot blobs for list rows.
12. **Configured promises with named owners.**
    - Retention follows the spec contract (D2).
    - Logging `max_files`, `full_sensitive_payloads`, and rolling file output.
    - The default project and the plaintext-disclosure acknowledgement.
    - Implement each one or explicitly reduce the contract, and verify behaviorally (D10).
    - Recording caps are handled in finding 6; the owners are distinct.

**Tier 5: platform and ineffective mechanisms (medium).**

13. **Ubuntu.**
    - The build-predicate mismatch (`cfg(unix)` using `platform::macos::single_instance`) is fixed first.
    - Then the prompt-transport limit (CR17).
    - Then unavailable capabilities that report success: the no-op hotkey and clipboard. Separate test doubles from honestly unsupported production capabilities, and implement the clipboard with `arboard`.
    - The UI displays hard-coded macOS paths.
14. **Temp-file mechanisms.**
    - The HTTP spool keeps the full payload in memory and leaks on a partial write.
    - The WAV spill reads the whole file back into memory.
    - Remedy: bounded owned buffers moved, not cloned. **§5.7 and NFR-G8 wording amendment.**
15. **Bounded context reads** (low-medium, D8). Read at most the cap plus a sentinel, and skip reads once the budget is exhausted.

**Tier 6: structural and bounded cleanup (when next touched).**

16. **Actor representation.** About 10 independent `Option`s, 5 partial reset helpers, and two dispatchers. Path: shared admission (finding 7), then the owned active capture (finding 6), then evaluate an `Activity` enum with D3's constraints. Unreachable quit arms per CR11.
17. **Phase facts** (ALT1).
18. **eframe shell** (ALT2).
19. **Overbuilt inventory** (D1 and D9 constraints).
    - The disconnected `OverlayBackend` path and its four acknowledged no-op indicator commands.
    - The unused awaited `MainThreadProxy::dispatch` with its timeout settings, `MainThreadTimeout`, and `RefreshTray`.
    - The unreachable supervisor `Degrade` classification. Keep the live completion watcher.
    - `AutoInsertBackend`, which is deferred.
    - The no-op `Command::Quit`/`OpenSetup` and the never-entered `Phase::Error`.
    - **§5.5, §5.8, and §8 amendments.**

**Tier 7: low (appendix).**
- **Leaks:**
  - The serve folder chip reads a key the snapshot never writes.
  - Serve `duration_ms` is false.
  - Keycaps are hard-coded and go stale after a rebind.
  - `TRANSCRIPTION_MODEL` is copied.
  - `Mode`/`SessionMode` duplicate each other.
  - Audio-format naming (CR19).
  - Timestamps are UTC.
  - app_meta keys are split across modules.
  - The latest-revision rule exists in three places.
  - Errors are swallowed in history mutations and in `latest_clean_text().ok()`.
- **Stale docs:**
  - the transport-persistence claim;
  - the Retry-After budget comment;
  - the tray Quit comment;
  - the notification `show()` doc;
  - the `lib.rs` layering header;
  - `ARCHITECTURE.md`'s `projects/cache.rs`;
  - `schema.sql` app_meta keys.

### 2.2 Spec decisions for the owner (labels; not a gate on completing the audit)

1. §6 `CleanupInput`/`CleanupOutcome` becomes a prepared cleanup request (finding 3).
2. FR-G10.3 needs a saved-versus-unsaved HTTP success shape (finding 4).
3. §5.7 WAV spill and NFR-G8 spool wording (finding 14).
4. §5.5 proxy timeouts, §5.8 pipeline-task degrade policy, and §8 `OverlayBackend`/`AutoInsertBackend` (finding 19).
5. `hotkeys_json` in the wipeable app_meta (spec:176) versus the envelope's durable preferences. Either preserve or move the bindings before any future schema wipe, or add a hotkey-specific reset notice (CR18).
6. Optional and not recommended as the primary repair: dropping the `projects` cache table (finding 2).

### 2.3 Verification (composition over components)

- **Production-wired tests for the three masked boundaries:** active-project recording without a hand-seeded `projects` table; notification sender to exactly one delivery; History search matching correction-only text before expansion and rows older than the first page.
- **Behavioral tests:**
  - shell mode sends `shell_*` content to a recording fake backend;
  - stage-blocked `SetActiveProject` is retained;
  - same-launch key activation;
  - cap auto-stop under controlled time;
  - a fake stream that fails after producing samples;
  - a subprocess fixture whose descendant holds a pipe and ignores TERM;
  - retention sweep expiry and protection;
  - serve cancellation outcomes unchanged.
- **Existing protection:** the actor §16.1 traces, the prompt-parity vectors, the §16.4.1 serve acceptance suite, and the kittest snapshots.

### 2.4 Sequence

1. Core composition: findings 1-4.
2. Lifetimes: findings 5-7.
3. Truthful outcomes and capabilities: findings 8-10.
4. Data behavior: findings 11-12.
5. Platform and ineffective mechanisms: findings 13-15.
6. Bounded structural work and cleanup: findings 16-19, then the appendix.

No queue, plugin framework, distributed recovery, generic window framework, or rewrite is recommended.

---

## 3. Outcome

- **`next_action`: `final`.**
- **User questions:** none. The one objective-category item (D7) is settled by the skill's source-priority rule and the explicit `ENVELOPE.md` topology. Spec amendments are presented as labeled owner decisions inside the deliverable, not as blockers.
