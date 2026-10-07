The main design problem is **split ownership of complete operations**. The module layout is generally sensible, but several production paths require separately implemented pieces to agree about prompts, project identity, command admission, readiness, or resource lifetime. Those agreements have already drifted into incorrect behavior.

I used the [ousterhout-software-design skill](/Users/alex/.codex/plugins/cache/posd/posd/0.5.0/skills/ousterhout-software-design/SKILL.md), first for a general architecture review, then for a red-flag and diagnostic-question pass. I inspected the production Rust subsystems, their bootstrap/UI wiring, schema, configuration, and relevant tests. The exported HTML/React handoff is a visual prototype, not a second production application.

The assumed operating envelope is the current [ENVELOPE.md](/Users/alex/github/shama/.worktrees/design-review-661ab0/ENVELOPE.md): one owner, one resident process and active pipeline, macOS and Ubuntu, trusted local callers, ordinary malformed inputs and failures, persistent configuration, and disposable history. Recommendations below do not assume public consumers, distributed writers, durable job queues, or high request volume.

**General assessment.** Keep the single-process actor architecture, immutable per-recording configuration snapshots, transactional history operations, pure prompt builders, and injectable network/process/hardware backends. These hide useful complexity and fit the workload. The audio capture → normalize → encode sequence has meaningful contracts; sequential execution alone does not make it bad temporal decomposition. Likewise, neither the actor's length nor the existence of a trait with one production implementation establishes a design problem. The most valuable changes deepen existing operations and exercise their production composition.

The findings below are ordered approximately by consequence and confidence. “High” means a core journey fails or can become stuck; “medium” means a narrower correctness problem or recurring complexity with a concrete consequence. Except where explicitly noted, the evidence is a source trace rather than an observed live failure.

1. **High — Notification dispatch loops back into its sender instead of delivering a notification.**

   The [macOS notification backend](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/platform/macos/notification.rs:31) enqueues `MainThreadCommand::Notify`. The [main-thread handler](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:1331) calls the same proxy-backed notification object again. Each dequeue therefore produces another queued notification; it never calls the OS notification sink. The 64-command drain limit prevents an infinite single-frame loop, but the notification remains in circulation. `build_notification` has only a test caller.

   The design issue is that the sender and executor have the same apparent capability without a clear terminal owner. Main-thread marshalling is justified; routing the executor through the marshaller is not.

   Give the main-thread side a distinct delivery operation and invoke `build_notification(...).show()` there, analogous to the existing main-thread sound player. Keep the worker-side sender narrow. Verify sender → main-thread dispatch → one delivery, with no command left queued. Existing tests check marshalling and notification construction separately and cannot detect this composition error. **RF05, RF14, S09; Q21–22, Q38.**

2. **High — Project selection has a hidden database prerequisite that production never fulfills.**

   [Sessions reference the projects table](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/history/schema.sql:26), and [the store API documents the required upsert](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/history/queries.rs:181). However, `upsert_project` has no production callers. [Startup](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:295) and registry polling populate an in-memory project list; the actor accepts its IDs independently. Recording under a newly registered project consequently fails its session insert. Because [clipboard delivery is inside the successful insert branch](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:768), the failure also prevents delivery of the completed dictation.

   This is duplicated ownership of one catalog, with an initialization obligation exported to callers. Tests manually seed the database, concealing the missing production step. I reproduced the foreign-key failure using the repository schema in an isolated in-memory SQLite database; the identical insert succeeds after adding the project row.

   Introduce one catalog refresh operation that validates the registry, synchronizes its database cache, and publishes selectable projects, used at startup and reload. That is the smaller change given the current historical-project requirements. Removing the redundant relational catalog and storing project display metadata in session snapshots is a viable alternative only if its current semantics are deliberately simplified. Verify startup → registry selection → completed recording without test-only database seeding. **RF02, RF08, S02; Q03, Q15, Q25.**

3. **High — Cleanup input is assembled twice, and shell execution already disagrees with history.**

   [The actor's prompt assembly](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/pipeline.rs:143) selects shell-specific files and model and prepares the inputs saved in history. [The actor passes those inputs with the unchanged configuration snapshot](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:703). But [the real Claude backend](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/backends/claude_cli.rs:198) ignores `prompt_inputs`, rebuilds the prompts, and always selects the clipboard file sets and `claude_model`. Shell cleanup and shell correction therefore execute different instructions/model from those recorded in history.

   Shared low-level template functions do not remove the duplicated higher-level decision about which template, files, and model to use. Adding a mode parameter to the second assembler would preserve that maintenance obligation.

   Assemble one prepared cleanup request containing the exact system prompt, user prompt, selected model, and operation kind. Persist and execute that same value. Keep argv/stdin selection, subprocess handling, and transport errors inside the backend. Verify the real backend with a fake process boundary and distinct clipboard/shell inputs; compare the transmitted request with the persisted request across normal, correction, and serve-context paths. **RF02, RF06, RF07, S01; Q01, Q12, Q25, Q32.**

4. **High — The subprocess timeout covers child exit, not completion of the subprocess operation.**

   [The process runner](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/backends/claude_cli.rs:438) races cancellation/timeout against the direct child's exit, then awaits stdout/stderr readers without either protection. A descendant that retains a pipe can keep those waits pending after the leader exits. Moreover, [group termination](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/backends/claude_cli.rs:511) returns when the leader exits, skipping escalation against descendants still alive in the group. The actor keeps awaiting cooperative backend completion, so subsequent Cancel can fail to release the single active pipeline.

   This is a credible lifecycle failure under the existing CLI/subagent process model, not a need for distributed recovery. It has not been reproduced against the installed Claude CLI.

   Make the process runner own the leader, process group, input writer, and output readers until terminal completion. Apply an absolute deadline and cancellation to the entire operation, make group escalation independent of leader exit, and bound output draining. Test with a small executable fixture whose descendant retains a pipe and ignores TERM; existing real-process tests explicitly omit process-group escalation. **S08, S16; Q15, Q37–39.**

5. **Medium — The recording operation does not own its limits or terminal device failure.**

   Configuration defines normal, shell, and instruction-recording caps. [Resolution discards the shell cap](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/projects/resolve.rs:263), and [the recording tick](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:399) only appends samples and updates elapsed time. No runtime path consumes the normal snapshot maximum or instruction maximum. A forgotten recording can therefore grow the sample vector indefinitely despite the configured limits.

   Separately, [the CPAL error callback](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/audio/capture.rs:415) only logs. The capture-session contract cannot tell its caller that a stream failed, so an interrupted recording can remain apparently active and later process partial audio as an ordinary result.

   Resolve an effective capture policy when arming each mode. Let one active-recording owner keep the deadline, collected samples, and terminal capture status; give it coherent stop/finish behavior. The low-level callback can latch an error for the actor to consume. Expiry should take the defined stop/process transition; device failure should take an explicit failure path. No general scheduler is needed. Verify all recording modes with controlled time and a fake stream that fails after supplying samples. **RF08, S09, S16; Q15–16, Q37–38.**

6. **Medium — Command admission has multiple authorities with inconsistent results.**

   [The ordinary actor dispatcher](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:415) accepts project changes and applies them to the next recording. [The nested dispatcher during backend waits](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:1661) drops them. A tray selection or registry-removal command works during capture but disappears during transcription/cleanup. The immutable snapshot correctly protects the current job; it does not justify dropping the next selection.

   History opening exhibits the opposite inconsistency: [the actor refuses a busy-state open](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:937), while [an independent UI hotkey subscription](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:2053) opens the window anyway. The advertised single command authority is therefore only partial.

   Centralize admission of domain commands across ordinary and awaited-stage handling. A shared handler for commands valid in all phases is enough to fix project updates; a complete actor rewrite is unnecessary. For History, choose one owner: either emit an actor-approved UI effect, or make it explicitly UI-owned and remove the actor's ineffective guard. Verify project changes while a backend is blocked and a busy-state History hotkey through the actual UI adapter. **RF02, RF06, S01, S13; Q30, Q48, Q50.**

7. **Medium — Dependency readiness is represented separately from the runtime capability it claims to describe.**

   [Backend construction](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:484) fixes the transcription client at launch. [Saving a key](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:2459) updates `Services.deps`, but neither the backend nor actor health. The code explicitly requires relaunch, so retaining the original backend is not itself an overlooked bug. The actual contradictions are that the dependency row becomes configured while the actor remains `Health::Setup`, which continues forcing Setup visible, and [recording admission checks only phase](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:438), so the stated setup blocker does not prevent capture.

   Give readiness one owner and distinguish available, missing, and restart-required capabilities. The smaller remedy is to represent the existing restart requirement honestly and use that capability state to gate recording/dictation. Live key application is another option, but it must replace the backend and publish readiness together. Avoid fixing each UI flag independently. A first-run test should cover missing key → save key → the chosen restart/apply behavior → attempted recording. **RF02, S05, S11, S16; Q09, Q16, Q38, Q50.**

8. **High within the stated Ubuntu envelope — Production fallbacks report success without providing core capabilities.**

   [Non-macOS wiring](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:474) selects inert fallback backends. [Hotkey registration and clipboard writes](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/platform/mod.rs:517) return success while installing nothing and discarding text. The live tray is also macOS-only. Ubuntu thus cannot provide the stated hotkey-to-clipboard journey, while callers cannot distinguish missing capabilities from successful operations.

   Separate test doubles from unavailable production implementations. Report unsupported capabilities honestly, provide the required Ubuntu entrypoints, and implement its clipboard operation using the existing cross-platform dependency where supported. Keep deferred auto-insert explicitly unsupported. This recommendation follows `ENVELOPE.md`; older README/fallback comments describe macOS-only delivery, so platform support documentation also needs reconciliation. If Ubuntu were intentionally excluded, the implementation scope would shrink, but production no-ops should still not masquerade as delivery. **S09, S11; Q38, Q50, Q63.**

9. **Medium — History search has two owners searching different datasets.**

   [The store's search](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/history/queries.rs:314) searches persisted transcripts and all successful correction instructions/text. Production does not call it. Instead, [the UI loads only the newest 500 sessions](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:1436), projects them with an empty revision list, and [searches the display cache](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/ui/history.rs:87). Revisions are added only after expansion; the local haystack also omits `latest_text`. A correction-only term can become searchable only after expanding its row, and older sessions remain unreachable.

   Put search, project filtering, and pagination behind one store operation returning the same row projection used for display. Use an explicit `All / NoProject / Project(id)` filter, since the current optional project ID cannot represent all three. The UI should render results rather than reconstruct search semantics from partially loaded detail. Verify a correction-only match before expansion and a match older than the first page. The existing UI test manually supplies revisions and therefore misses this production behavior. **RF02, RF06, S16; Q12, Q30, Q56.**

10. **Medium — Temporary-file mechanisms add failures without changing the in-memory payload contract.**

    [HTTP upload handling](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/server/mod.rs:346) receives the complete audio buffer, writes it to disk, immediately reads another buffer, and sends that buffer to the actor. The comment says the round trip mirrors the former TypeScript lifecycle. It provides neither streaming nor a smaller memory requirement. Worse, [the cleanup guard is constructed after `write_all`](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/server/mod.rs:562), so a partial write failure can leave audio behind.

    [WAV encoding's spill path](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/audio/encode.rs:81) similarly claims a memory bound but reads the entire file back into a `Vec`; its payload interface still requires all bytes in memory.

    For this single-job tool, prefer a bounded, owned in-memory payload and remove the HTTP disk round trip and ineffective WAV spill branch once capture/input bounds are enforced. Move or share bytes rather than repeatedly cloning them. If actual clip sizes require streaming, carry a guarded file/stream through upload instead. Do not retain both representations merely to satisfy a cleanup test. This is removal of unnecessary failure paths, not an unmeasured performance optimization. **RF01, RF03, S14, S16; Q15, Q22, Q27, Q37, Q57–59.**

11. **Medium — Context-file caps are enforced after the unbounded operation they appear to limit.**

    [The file-reader interface](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/projects/resolve.rs:40) returns an entire string. [Snapshot capture](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/projects/resolve.rs:386) then truncates it to per-file and remaining-snapshot caps, even reading when no budget remains. The cap limits stored prompt contents, but not the synchronous read/allocation during snapshot preparation. Accidentally selecting a large ordinary file is sufficient to expose this; hostile filesystem assumptions are unnecessary.

    Move bounded content capture into the I/O owner: read at most the effective cap plus a truncation sentinel, preserve the UTF-8 boundary rules, and skip content reads when the budget is exhausted. Return captured contents and truncation information together. Existing output-truncation tests remain useful; add a reader-boundary assertion that oversized input is not fully consumed. **RF03, S16; Q15–16, Q25.**

12. **Medium, envelope-driven recommendation — Disposable history should not be a prerequisite for delivering completed dictation.**

    Independently of the project-catalog defect, [normal result delivery](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:768) and successful correction delivery depend on history insertion succeeding. A storage failure discards usable generated text and reports failure after external work has completed. This ordering is intentional in existing comments, so it is an operating-envelope mismatch rather than an accidental violation of the current internal contract.

    Separate text production/delivery from history recording. Preserve or deliver the result, report that history was not saved, and leave the last saved session pointer unchanged. For HTTP, define an explicit response for successful text without a saved session ID; do not invent an ID or silently claim persistence. The unpublished local clients can change together. This is more proportionate than adding reliable-history infrastructure when the envelope explicitly accepts history loss. Verify store failure after successful cleanup and assert that text remains available with an honest persistence outcome. **S16; Q16, Q35, Q37, Q64.**

The second pass through the skill's catalogs produced the following conclusions. Flags were treated as hypotheses, not as a quota of findings.

| Diagnostic area | Catalog coverage | Investigation result |
| --- | --- | --- |
| Change amplification and hidden companion work | RF02, RF06; S01–S02; Q01–08 | Confirmed in prompt selection, catalog synchronization, and command admission. |
| Module depth and complete operations | RF01, RF03–RF04, RF08; S03–S05; Q09–16, Q25–32 | Confirmed incomplete lifecycle/bounds and redundant spooling. Explicit dependency injection, `AppPaths`, data-transfer snapshots, and separate parsing/resolution are justified. Configuration defaults exist; exposing tunables alone is not a finding. |
| Abstraction changes and policy ownership | RF05, RF07; S13–S14; Q17–24 | Notification dispatch has no terminal executor; prompt policy is duplicated in transport. Main-thread marshalling and backend interfaces otherwise earn their boundaries. |
| Error semantics and guarantees | S06–S09, S16; Q33–40 | Confirmed hidden capture failure, false capability success, incomplete subprocess lifetime, and unnecessary disk-error paths. Missing optional configuration and empty results already have useful ordinary semantics. |
| Names, comments, and discoverability | RF09–RF14; S10–S11, S15; Q41–52 | Several comments promise behavior absent from the composed implementation: notification delivery, setup gating, and memory bounds. Update those contracts with their fixes. No separate rename campaign or blanket comment deletion is justified. |
| Evolution and verification | S12–S14; Q53–56 | No relevant inheritance hierarchy problem. Tests often construct valid component inputs manually, bypassing production assembly and lifecycle. Add composition tests at the identified boundaries, not a parallel framework. |
| Performance and proportionality | Q57–64 | No benchmark supports broader optimization. Remove ineffective mechanisms and enforce existing limits; retain the real-time audio buffer and single actor. Prefer bounded ownership repairs over a rewrite. |

I would first repair notification delivery, project synchronization, and prompt preparation, then subprocess/capture lifetime and command/readiness ownership. These changes protect the primary dictation journey. Next, connect History search to its real data owner and remove the unnecessary file representations. Ubuntu capability work is required if the current envelope remains authoritative.

Validation for this review consisted of production call-site tracing, repository-wide caller searches, comparison with existing test assertions, and the isolated SQLite reproduction described above. I did not run `cargo test`, launch the app, access real credentials, invoke paid backends, or reproduce OS/device/process-group behavior live. Only this requested review artifact was written; implementation recommendations remain unimplemented.
