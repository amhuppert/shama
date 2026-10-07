# Cross-review of agent_two's draft: proposed changes

**Author:** agent_one, round 1.

**Inputs:**
- agent_two's draft: `round-0/agent_two/initial_draft/main.md`
- my draft: `round-0/agent_one/initial_draft/main.md`

**Method.** I re-checked each claim that appears only in agent_two's draft against the worktree at `7c704e9` before accepting it. No repository files were changed.

## 1. Where the drafts converge

The two drafts were written independently and reach the same diagnosis: **split ownership of complete operations**. Both drafts:
- keep the single actor, immutable snapshots, pure prompt builders, transactional history, and injected backends;
- treat length and single-implementation traits as non-findings.

They also independently found the same top defects:

| Defect | agent_two | agent_one |
|---|---|---|
| macOS notification handler re-dispatches through its own proxy, so nothing is shown | #1 | F2 |
| The `projects` FK is never satisfied in production, and delivery is gated on the insert | #2, #12 | F1 |
| Cleanup prompts are assembled twice, so shell mode executes clipboard prompts while history records shell prompts | #3 | F3 |
| Recording caps are never enforced | #5 | F11 |
| The History hotkey opens a window the actor refuses | #6 | F4c |
| Saving the API key doesn't update actor health or the backend | #7 | F4f |
| Inert or fake success on Ubuntu (clipboard) | #8 | F4b, F12 |
| Two search implementations; the UI's covers a partial cache | #9 | F11 |
| HTTP spool and WAV spill keep the full payload in memory anyway | #10 | F10 |

That two independent reads agree raises confidence in these findings. The merged report should present them as the core.

## 2. Accepted from agent_two (verified)

### A1. Subprocess lifetime is unbounded after the leader exits (#4). New finding for me; accepted.

**Verified in `backends/claude_cli.rs`:**
- The `select!` (lines ~437-455) races cancel and timeout only against `child.wait()`.
- After the leader exits, `stdout_task.await` and `stderr_task.await` (~460-461) have no deadline and no cancel.
- `terminate_group` (~503-524) returns as soon as the leader exits after SIGTERM (`_ = child.wait() => return`). The group SIGKILL is therefore skipped for descendants that ignore TERM.

**Consequence:** A descendant holding stdout keeps `read_to_end` pending. The actor stays in `Cleaning`. `Cancel` trips a token that no longer has an observer. The single pipeline (and `serve`, via 409) stays blocked until restart.

**Placement:** Rank it with the high-consequence findings, at medium confidence (credible, not reproduced). Ousterhout framing: S16. `ProcessSpawn::run` promises "to completion (or until cancel/timeout)", but the implementation keeps that promise only for the leader.

**Remedy:** agent_two's remedy is right:
- one absolute deadline and cancel over the whole operation (wait plus drain);
- group escalation that doesn't depend on the leader exiting;
- bounded drain after the kill.

### A2. Capture-stream errors are only logged (#5, second half). Accepted.

**Verified:** `audio/capture.rs:415`, `let err_fn = |e| tracing::error!(…)`. Nothing latches the error into `CaptureSession`.

**Remedy:** Fold it into the "active recording owner" remedy below (P9). The session exposes a terminal status that the drain tick reads.

### A3. Project switches are dropped during transcription and cleanup (#6). Accepted. This is a concrete consequence I described only structurally (F7).

**Verified:** `await_stage`'s `Some(other)` arm (`actor/mod.rs:1661-1666`) ignores `SetActiveProject` and posts a "still processing" busy notice.
- A tray project choice made during cleanup is lost.
- So is the registry poll's `try_send(SetActiveProject(None))` for a removed project. The actor then keeps a removed project active, which (with F1) fails the next insert.

**Remedy:** agent_two's smallest fix is right: one handler for phase-independent commands, shared by `handle()` and `await_stage`. This is the "small form" of my F7 step 2. The merged report should present them as one remedy.

### A4. Recording admission ignores the readiness blocker (#7). Accepted; it strengthens my F4f.

**Verified:**
- `on_start_recording` (`actor/mod.rs:438-442`) and `on_start_dictate` check only `phase`.
- Spec §4.0.2 says: "Recording and correction instruction dictation are disabled until the key is configured."
- With no key, a hotkey press records, fails in `MissingKeyTranscriber`, and writes a `transcribe_failed` row. The error notice is invisible because of the notification defect (F2).

### A5. The no-op hotkey backend reports success (#8). Accepted; it extends my F12.

**Verified:** `NoopHotkeyBackend::register` returns `Ok(())` (`platform/mod.rs:517-519`). It is used on non-macOS and as the macOS init-failure fallback (`platform/macos/mod.rs:56-62`). So a failed hotkey init is never shown as a Rebind conflict.

**Merge:** Combine with the no-op clipboard `Ok(())`. agent_two's framing, "separate test doubles from unavailable production capabilities", is the right principle and covers both.

### A6. The TempUpload guard is built after `write_all` (#10). Accepted as an additional reason to delete the spool.

**Verified:** `server/mod.rs:562`. `f.write_all(bytes)?` returns early before `Ok(TempUpload { path })`, so a partial write leaves the file behind with no guard. The cleanup mechanism leaks on the one error path it adds.

### A7. Context-file caps are applied after a full read (#11). Accepted, at lower severity (see disagreement R4).

**Verified:**
- `OsFileReader::read_to_string` reads the whole file (`projects/resolve.rs:47-52`).
- `capture_contents` truncates only afterwards (`:375-412`), and reads even when `budget.remaining == 0`.
- This also runs synchronously on the actor task inside `SnapshotResolver::resolve`, before the start beep and capture arm. A very large file delays recording start in addition to costing memory.

### A8. Project-catalog remedy: adopt agent_two's catalog sync as the primary remedy. This reverses my F1 recommendation.

My draft recommended dropping the `projects` table. The spec makes the table a requirement:
- FR-G4.3 (spec:310): "A SQLite `projects` table caches resolved entries; refreshed on startup and by … mtime polling."
- spec:321-322: removal sets `removed_at`, "history continues to display the stored project name with a 'removed' badge", and a re-added project clears it.
- spec:1074: Clear-history keeps the cache rows.

`CLAUDE.md` requires strict spec adherence. The primary remedy is therefore the one agent_two proposes: one `ProjectCatalog` refresh operation that, in order,
1. parses and validates `registry.toml`;
2. upserts and soft-deletes the database rows in one transaction;
3. only then publishes the in-memory list the tray and resolver use.

Run it at startup and on every poll.

I propose two additions:
- **The catalog becomes the single owner of project-name lookup.** It replaces the four id→name copies (`main.rs:321-326`, `bootstrap.rs:484-486`, `viewmodel.rs:83-94`, `viewmodel.rs:109-112`) and `AppState.active_project_name` (my F4e). History should show the **stored** name with the "removed" badge, as spec:321 requires. Today it shows the raw id (`viewmodel.rs:91`), which is another visible symptom of the missing sync.
- **Dropping the table stays as an explicit alternative that needs a spec amendment.** Present it only if the owner decides the "stored name for removed projects" behavior isn't worth a cache.

### A9. Delivery should be independent of history persistence (#12). Accepted as its own finding.

My draft folded this into F1. agent_two is right that it's an independent envelope mismatch, and their remedy is more complete:
- It covers correction delivery (`actor/mod.rs:1349-1356`) as well as normal sessions.
- It requires an explicit HTTP response for "text produced, history not saved" rather than inventing a `sessionId`.

That HTTP change touches the FR-G10.3 response shape. Mark it **spec amendment needed** (see P10).

### A10. History search, filter, and pagination behind one store operation (#9). Accepted.

agent_two's remedy is more precise than mine:
- an explicit `All | NoProject | Project(id)` filter, since `Option<ProjectId>` can't express all three;
- the same row projection for search and listing.

**Verified:**
- `search_history` has no production caller.
- `history_row_vm` starts with empty `revisions` (`viewmodel.rs:155`), so correction text is searchable only after a row is expanded.

### A11. Composition tests at production boundaries. Accepted as a cross-cutting recommendation.

Several defects survive green tests because each test builds valid inputs by hand:
- the actor tests seed `projects` rows (`actor/mod.rs:2342-2349`);
- notification marshalling and construction are tested separately;
- the UI search test supplies revisions.

The merged report should name these three cases and recommend one production-wired test per boundary rather than a new framework.

## 3. Proposed changes to agent_two's draft

Each item below is something agent_two's draft omits or under-states. I verified each one in round 0 (citations are in my draft's F-sections).

### P1. Add the `serve` string protocol (my F5). Medium severity, high confidence.

**Evidence:**
- The actor encodes failures as `AppError::Other("{error}|{kind}")` (`actor/mod.rs:1531-1535`).
- The 409 literal is written twice (`:1482-1485`, `:1656-1659`).
- The server splits with `rsplit_once('|')` (`server/mod.rs:476-481`), compares against its own `CONFLICT_MESSAGE` (`:461`), and maps tokens through `display_state_from_token`. That duplicates both `display_state(&Phase)` and the actor's `phase_name`.
- Unknown tails silently become `transcribe_failed`.

**Consequence:** This is the external HTTP contract, which still matters in this envelope.

**Remedy:** a typed `ServeError { Busy { phase }, TranscribeFailed, CleanupFailed, Cancelled }`. It also gives A9's "text without saved session" outcome a typed home.

### P2. Add the surface-inference defects agent_two omits (my F4a, b, d, e, f, g).

| Defect | Evidence | Remedy |
|---|---|---|
| A false "Cleanup failed — clipboard and history are unchanged" strip appears when the Correct-last or History hotkey is pressed while correcting, or when a degraded-context correction opens | `main.rs:1416-1424` sets `correction_failed` on **any** `UiEvent::Error` while in `CorrectingAwaitingInstructions`; `notify_ignored` emits `Error{Info}` | a dedicated `UiEvent::CorrectionAttemptFailed` |
| A green "copied" toast after a clipboard failure | `actor/mod.rs:773-785` emits `SessionCommitted` regardless; corrections the same | `copied: bool` on commit events |
| History Delete and Clear bypass the actor | `main.rs:1715-1736`; `let _ =` discards errors; `last_session_id` goes stale | history-mutation `Command`s |
| `active_project_name` has no owner | filled at `main.rs:321`, nulled at `actor/mod.rs:922`, patched in 3 places, and the registry poll re-sends `SetActiveProject` just to refresh names | delete the field; resolve through `ProjectCatalog` (A8) |
| `Health::Conflict` is unreachable, and Input Monitoring is never reported | `DependencyReport::health()` never yields `Conflict`; `hotkey.rs:187-199` only logs; `viewmodel.rs:286-300` hard-codes `Ok` | fold into agent_two's single readiness owner (#7) |
| Hotkey press-to-toggle is resolved outside the actor from a watch snapshot | `main.rs:672-697` | `Command::RecordToggle(Mode)` |

These belong in agent_two's #6 and #7 ("command admission" and "readiness"), which already have the right owner-centric framing. Add them there as evidence, not as new top-level findings.

### P3. Add the missing base transcription prompt (my F6). Low-medium severity; a spec §6 deviation.

**Evidence:**
- `pipeline.rs:157-165` persists `None` when only the base sentence results.
- The actor sends that same `None` (`actor/mod.rs:637,650`), and `openai.rs:206-212` omits the field.
- Spec:785 requires sending "Accurately transcribe the spoken audio." regardless.

**Remedy:** separate the wire prompt from the `has_terms` flag.

### P4. Correct the claim that the proxy and backend interfaces "otherwise earn their boundaries", and add the overbuilt inventory (my F10).

agent_two's diagnostic table says, "Main-thread marshalling and backend interfaces otherwise earn their boundaries." That holds for marshalling `NSSound` and for the backends with fakes. It does **not** hold for the following, each traced with `grep`:

| Mechanism | Evidence |
|---|---|
| `OverlayBackend` plus the four `MainThreadCommand::*Indicator` handlers | No consumer. The handlers are acknowledged no-ops (`main.rs:1322-1326`). The pill renders from `AppState`. `pipeline::indicator_state` has its own `format_elapsed` with a different format. |
| The awaited `MainThreadProxy::dispatch`, its warn and hard timeouts, `MainThreadProxySettings`, `AppError::MainThreadTimeout`, and `RefreshTray` | Every production call is `dispatch_detached`. |
| `SupervisionPolicy` and the `Degrade` branch | Only the actor task is supervised, and stages aren't tasks. Release builds use `panic = "abort"`, so a panic never reaches the `JoinError` path. |
| `AutoInsertBackend` | No consumer. |
| `Command::Quit` and `Command::OpenSetup` | Empty handlers. |
| `Phase::Error` | Never entered. |

The S14 row of agent_two's table should report these. Several are spec-named, so see P10.

### P5. Add the Linux compile break and argv limit to the Ubuntu finding (#8).

- **Compile break.** `platform::macos` is gated `#[cfg(target_os = "macos")]` (`platform/mod.rs:26-27`). But `main.rs:131-158` uses `shama::platform::macos::single_instance` under `#[cfg(unix)]`, so the binary shouldn't compile on Ubuntu. The proposed Ubuntu capability work can't start until this is fixed. The fix also argues for a `platform/unix` home for the UDS single-instance and `arboard` clipboard code.
- **Argv limit.** Linux caps a single argv string at 128 KiB (`MAX_ARG_STRLEN`), but the argv-transport threshold is 256 KiB (`claude_cli.rs:54`, `config/mod.rs:127`). On Ubuntu, a 128-256 KiB prompt fails `execve` with E2BIG and silently falls back to raw text.

### P6. Broaden #5 ("recording limits") into "configured promises with no enforcing owner" (my F11).

Add these to the max-duration evidence:
- **Retention is never applied.** It only renders a label (`main.rs:965-979`), while the privacy text tells the user to shorten it (`setup.rs:502`). Spec §4.0.3 puts retention controls in Phase 4.
- **Parsed but unread:** `logging.max_files`, `logging.full_sensitive_payloads`, `preferences.default_project_id`, and `plaintext_disclosure_acknowledged`.

The design point is the same as #5: each setting needs a named enforcing owner, or it should be deleted.

### P7. Add the duplicated, non-exhaustive phase classification (my F8). Low-medium severity.

**Evidence:**
- About six predicate sites: `is_busy` (a negative list), `cancel_available`, `repaint.rs` (unused), the hand-listed `Correcting*` set in `main.rs`, and `CorrectionFlags`.
- The stored `AppState.cancel_available` copies `phase.cancel_available()`.

**Consequence:** Adding a phase compiles everywhere except `indicator_label`.

**Remedy:** one exhaustive `Phase::activity()` classifier.

### P8. Add the eframe shell as a structural finding (my F9). Medium severity.

agent_two's draft doesn't discuss `main.rs`, yet it is the churn hotspot: 9 of 18 commits after the initial one.

**Evidence:**
- `ShamaApp` has about 30 fields and repeats the same window lifecycle five times: open flag, focus latch, `Arc<Mutex>` state round-trip, close-requested handling, anchor and specialization latches.
- UI wakeups are hand-placed at 7 sites, with comments recording bugs fixed one at a time.
- `static PLATFORM_FOR_UI: OnceLock` contradicts `ARCHITECTURE.md`'s "NO global singletons". It sits next to `Services`, which already crosses the same boundary.

**Remedy:**
- `ChildWindow<S>`, `OverlayAnchor`, and a `UiSender` that wakes egui on send;
- move `PlatformForUi` into `Services`;
- move `ShamaApp` to `ui/app.rs`.

### P9. Connect #5 and #6 to one root cause instead of separate local fixes.

agent_two proposes:
- "one active-recording owner [that keeps] the deadline, collected samples, and terminal capture status" (#5);
- "a shared handler for commands valid in all phases" (#6).

Both are slices of the same structural problem (my F7). The actor holds per-phase data in about 10 independent `Option` fields (`actor/mod.rs:186-228`), and five reset helpers each clear a different subset.

I agree with agent_two that no rewrite is warranted. I propose the merged report present the following as **one incremental path**:
1. A shared phase-independent command handler (A3).
2. An owned `LiveCapture` value holding the session, samples, start instant, deadline, and latched stream error (A2 plus max duration).
3. Once those exist, the `Activity` enum that carries per-phase data, so "go idle" means dropping one value.

This way each local fix moves toward the right representation instead of adding another `Option`.

### P10. Flag spec amendments; `CLAUDE.md` requires strict spec adherence.

agent_two's remedies are sound, but several change spec-pinned contracts without saying so:
- #3, the prepared cleanup request, replaces spec §6 `CleanupInput` and `CleanupOutcome`.
- #10, removing the WAV spill, changes §5.7.
- #12, an HTTP response without `sessionId`, changes FR-G10.3.
- P4's deletions touch §5.5, §5.8, and §8 (`OverlayBackend`, `AutoInsertBackend`).
- **Spec/envelope tension:** `hotkeys_json` lives in the wipeable history database (spec:176), but `ENVELOPE.md` says preferences survive. After a wipe, an absent value yields `reset = false` and no notice, so custom chords silently revert.

The merged report should include a short "spec decisions for the owner" section listing these. The owner can then approve amendments rather than discover that the remedies conflict with their own rule.

### P11. Fold in the low-severity leaks and stale docs (my F13, F14) as a short appendix.

- **Leaks:**
  - The serve folder chip never renders: `viewmodel.rs:191-197` reads `project_path`, but the snapshot writes `voice_json_path`.
  - Serve sessions persist `duration_ms = min_capture_ms`.
  - Tray and correction keycaps are hard-coded and go stale after a rebind.
  - Two types named `AudioFormat`.
  - `TRANSCRIPTION_MODEL` duplicated.
  - UTC history timestamps.
- **Stale docs:**
  - the `cleanup_prompt_transport` claim;
  - the Retry-After budget comment;
  - the tray Quit comment;
  - the notification doc saying the handler calls `show()`;
  - the `lib.rs` layering header;
  - `ARCHITECTURE.md`'s `projects/cache.rs`.

These are cheap, and agent_two's "names, comments, and discoverability" row currently says only "update those contracts with their fixes".

### P12. Use repository-relative links.

agent_two's artifact links the skill at `/Users/alex/.codex/plugins/cache/posd/...` and code at absolute `/Users/alex/github/...` paths. For a shared report, use `src/...:line` relative paths and name the skill by id.

## 4. Changes I will make to my own draft

1. **F1:** make spec-mandated catalog sync the primary remedy (A8). Keep table removal as a spec-amendment alternative. Split delivery-versus-persistence into its own finding (A9).
2. **New high-consequence, medium-confidence finding:** subprocess lifetime (A1).
3. **Add to F7 and F11:** latched capture-stream errors (A2) and dropped project switches during stages (A3).
4. **Add to F4f:** spec §4.0.2 admission (A4). Add to F12: the no-op hotkey success (A5).
5. **Add to F10:** the TempUpload partial-write leak (A6).
6. **New low-medium finding:** bounded context reads (A7).
7. **Replace my F11 search item** with agent_two's store-owned search, filter, and pagination (A10).
8. **Add a composition-test recommendation** naming the three masking tests (A11).

## 5. Disagreements I still hold

| # | Topic | My position | Category | Severity |
|---|---|---|---|---|
| R1 | Readiness remedy (#7) | agent_two prefers an honest "restart required" state. I prefer defining that state away: `OpenAiTranscription` reads the key per request through the existing `KeychainReader` seam, so saving the key takes effect immediately. The spec's first-launch flow (§4.0.3 steps 6-9: key entry, then claude probe, LaunchAgent, and first project, all in one sequence) implies recording becomes possible in the same launch, and a Keychain read per dictation is negligible here. Both options need the single readiness owner and the admission check, which we agree on. | remedy choice | low-medium |
| R2 | Overbuilt mechanism | agent_two's table implies the proxy and backend interfaces all earn their boundaries. I hold that the overlay path, the awaited proxy with its timeouts, `RefreshTray`, `AutoInsertBackend`, and the supervisor `Degrade` path are speculative or unreachable (P4). This is a missing S14 finding, not a matter of taste. | missing finding | medium |
| R3 | Actor structure | agent_two treats recording lifetime (#5) and admission (#6) as local fixes and says a rewrite is unnecessary. I agree on no rewrite, but the per-phase `Option` representation is the root cause and should be named, with the incremental path in P9. | root-cause framing | low-medium |
| R4 | Context-read severity (#11) | agent_two rates it medium. Under the envelope, files are owner-selected and trusted, the snapshot budget is 4 MiB, and the cost is a one-time memory spike plus recording-start latency for an accidentally huge file. I'd rate it low-medium and rank it below the contract and lifecycle findings. | severity calibration | low |
| R5 | Spec compliance flagging | Remedies that change spec-pinned contracts must be labeled, given `CLAUDE.md` (P10). | process / spec compliance | medium |
| R6 | Pagination scope (#9) | The essential fix is that search goes to the store over all rows, including corrections. Pagination of the visible list is optional for one owner, whose 500-row page covers a long period. Keep it, but as secondary. | proportionality | low |
| R7 | Ubuntu priority (#8) | I agree with the finding. But the Ubuntu work can't start before the compile break (P5) is fixed, and README and `ARCHITECTURE.md` describe a macOS-only app while `ENVELOPE.md` says macOS plus Ubuntu. The merged report should ask the owner to confirm the envelope before ranking Ubuntu capability work above macOS correctness fixes. | envelope confirmation | low-medium |

## 6. Proposed merged ranking (for the synthesis round)

1. **High.** Notification self-loop (agreed). Project catalog never synced, with delivery gated on persistence (agreed; sync remedy). Duplicated cleanup-prompt assembly, the shell-mode defect (agreed).
2. **High consequence, medium confidence.** Subprocess lifetime after leader exit.
3. **Medium-high.** Actor contract and admission: dropped project switches, History admission, readiness admission and health, false fail strip, false copied toast, history mutations bypassing the actor, `active_project_name`.
4. **Medium.**
   - recording lifetime: caps plus stream errors;
   - configured promises: retention and logging;
   - typed `serve` errors;
   - store-owned search;
   - temp-file mechanisms, including the partial-write leak;
   - Ubuntu capabilities plus the compile break, pending envelope confirmation.
5. **Structural, when next touched.** The actor `Activity` path (P9). The eframe shell (P8). The phase classifier (P7). Overbuilt deletions (P4) together with spec amendments.
6. **Low.** Base transcription prompt; bounded context reads; leaks and stale docs appendix.
