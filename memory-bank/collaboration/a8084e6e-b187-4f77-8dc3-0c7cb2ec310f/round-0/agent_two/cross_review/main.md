Agent_one's draft and mine agree on the dominant design problem: complete operations have several partial owners. The project foreign-key failure, notification redispatch loop, shell-prompt mismatch, incomplete command/readiness contracts, History search divergence, and ineffective audio spooling are well supported. I would retain those findings and the recommendation to keep the single actor, immutable job snapshots, useful backend seams, and transactional store operations.

The draft adds useful evidence I missed, particularly retention, the typed HTTP failure boundary, the Linux build predicate mismatch, and user hotkeys stored in disposable history. Its strongest additional contribution is showing how component tests bypass production composition.

I reviewed the full [agent_one draft](/Users/alex/github/shama/.worktrees/design-review-661ab0/memory-bank/collaboration/a8084e6e-b187-4f77-8dc3-0c7cb2ec310f/round-0/agent_one/initial_draft/main.md) against the relevant source and specification. Below, **objective** means a disagreement about required behavior, audit coverage, or a factual premise; **implementation** means a disagreement about the recommended design or verification. There are no blocking disagreements about the audit objective. The major items should be corrected before the recommendations guide implementation.

**Disagreements requiring substantive revision**

1. **CR01 — Objective; major. F1 and §5 incorrectly treat project-history semantics as unspecified or optional.**

   The draft says the spec never explains how to fill the catalog and suggests that current live-registry lookup covers historical names. [FR-G4.3](/Users/alex/github/shama/.worktrees/design-review-661ab0/voice-to-text-gui-spec.md:310) explicitly requires the SQLite cache to refresh at startup, polling, and tray opening. The [removal/reappearance rules](/Users/alex/github/shama/.worktrees/design-review-661ab0/voice-to-text-gui-spec.md:321) require retaining the stored name after removal and refreshing names/removal status on reappearance without rewriting history. The current [UI fallback](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/ui/viewmodel.rs:91) substitutes the raw ID, demonstrating missing behavior rather than proving that the behavior is unnecessary.

   Prefer one catalog synchronization owner as the immediate repair. Dropping the table is a possible deliberate product/schema simplification, but it is not an equivalent smaller repair as written. An immutable session-name snapshot alone also does not preserve the specified reappearance semantics. This strengthens the case for fixing ownership rather than deleting the unimplemented side of the contract.

2. **CR02 — Implementation; major. F1's “reply to serve first, then persist” leaves the response contract undefined.**

   [ServeTranscribeResponse](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/domain/commands.rs:15) requires a real `session_id: i64`; its surrounding contract describes a durable result. A successful response cannot precede insertion without deciding what that required ID means. Unpublished clients can change together, but that still requires an explicit new result contract.

   Decouple clipboard delivery from history failure now. For HTTP, either keep persistence before the existing successful reply, or define an unsaved-result variant with optional session ID and explicit history status, updating its local clients and acceptance tests. Do not manufacture an ID or describe the change as merely reordering operations. This is consistent with my own delivery recommendation, which explicitly called out the HTTP contract change.

3. **CR03 — Implementation; major. The proposed schema reset is sequenced before protecting durable user preferences.**

   F1 recommends dropping the catalog, bumping `SCHEMA_VERSION`, and treating the resulting wipe as acceptable. Yet the draft itself identifies `hotkeys_json` in the same database. [A version mismatch deletes the whole database](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/history/store.rs:208), not just disposable transcript history. Current rebindings therefore disappear; active selection also resets.

   Before recommending any such reset, move or preserve the user-owned settings with the required atomic-write behavior. Alternatively, repair synchronization without a schema change. The proposed sequence must make this a dependency, rather than leaving durable-hotkey storage as a later owner decision. Disposable history is not evidence that every datum colocated with history is disposable.

4. **CR04 — Objective; major. The audit omits an important subprocess-lifetime failure while praising the corresponding guarantees.**

   The general review describes `TokioProcessSpawn` as hiding process-group escalation, cancellation, draining, and timeout. That is a useful intended boundary, but its implementation does not complete that contract: [stdout/stderr joins occur after the cancellation/timeout race ends](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/backends/claude_cli.rs:438), and [group termination returns when the direct child exits](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/backends/claude_cli.rs:511). A descendant retaining a pipe can keep the sole pipeline pending; later actor cancellation still waits for backend completion.

   Add the complete-lifetime finding from my draft, qualify the praise, and prioritize it before optional structural cleanup. The runner should own the leader, group, input writer, and output readers until terminal completion, with cancellation/deadline coverage and bounded draining throughout. This is a source-supported failure path, not a claim that it was reproduced against the installed CLI. Also retain the separately substantiated capture-stream failure and bounded-context-read findings from my draft; neither is covered by enforcing recording duration alone.

5. **CR05 — Implementation; major. F10's supervisor-removal alternative would remove live completion behavior.**

   The unused task classifications and unreachable degradation policy are reasonable deletion candidates. However, [the live supervisor also sets shutdown on clean actor exit](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:583), and [its returned handle is awaited before runtime teardown](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/main.rs:943). “Drop it in favor of abort plus launchd” does not preserve those responsibilities. Launchd is also neither Ubuntu recovery nor guaranteed for a manually launched macOS process.

   Recommend the small join/completion replacement while explicitly retaining clean-exit propagation and bounded actor completion. Narrow “low risk to remove” to the verified unused policy machinery. Tests should protect shutdown ordering, not just compile after deletion.

6. **CR06 — Implementation; major. F10/F11 offer deleting History search as an equivalent fix, although it abandons required behavior.**

   The store search is unused because the production UI fails to call it. That is not evidence the capability is dead. [FR-G6.5](/Users/alex/github/shama/.worktrees/design-review-661ab0/voice-to-text-gui-spec.md:354) requires search over transcripts and correction instructions/revisions. Documenting 500-row, expansion-dependent filtering would preserve the bug and reduce the feature.

   Keep one store-owned search/filter/page operation and route the UI through it. A simple call to today's `search_history` is also incomplete: its optional project ID cannot distinguish All from NoProject, and its return projection differs from the displayed rows. Remove the duplicate UI search rule after the unified operation is wired. If search scope is deliberately reduced, label that as a product-contract change, not a behavior-preserving cleanup.

7. **CR07 — Implementation; major. F11's retention remedy omits resident-time expiry and the protected correction target.**

   The defect is real: retention only controls a footer label, and the disclosure recommends a shorter retention policy that nothing enforces. But “startup and after insert” misses age expiry while the resident app sits idle. The [retention contract](/Users/alex/github/shama/.worktrees/design-review-661ab0/voice-to-text-gui-spec.md:1075) also protects the latest successful correction target and specifies a daily sweep.

   Recommend a complete retention operation with the required schedule and protected-session semantics, reusing the store's transactional pointer handling. Verify age/count behavior, the retained correction target, and expiry without another recording. This remains a small local maintenance operation; it does not call for a general scheduler or durable job system.

8. **CR08 — Implementation; major. F7's Activity sketch needs explicit cancellation and processing-stage semantics.**

   Bundling phase-specific data is a reasonable direction, and sharing command handling first is proportionate. However, replacing the activity with Idle is not a complete cancellation operation: dropping a `CancellationToken` does not cancel its other clones or the work using them. [Current shutdown explicitly calls cancel](/Users/alex/github/shama/.worktrees/design-review-661ab0/src/actor/mod.rs:1591). The proposed `Processing` variant also omits the stage needed for `phase()` to distinguish transcription from cleanup.

   Preserve explicit cancellation or a deliberate cancellation drop guard, distinguish required stage semantics, and retain state-specific terminal delivery/persistence. Lead this finding with the proven consequence from my draft—project changes are dropped during backend waits—rather than field counts. Treat the enum as an incremental design option after the shared command policy is corrected, not a complete replacement contract yet.

**Smaller corrections and qualifications**

| ID | Category | Severity | Target | Requested correction |
| --- | --- | --- | --- | --- |
| CR09 | Objective | minor | F5 delimiter example | `rsplit_once('|')` preserves earlier delimiters inside the message. A message containing a pipe is not itself a demonstrated mis-split. The real defect is the implicit classification protocol and coordinated token/message mappings. |
| CR10 | Implementation | minor | F5 `Cancelled` variant | A new variant must preserve current HTTP behavior unless an API change is explicit: transcription cancellation currently maps to failure, while normal-cleanup cancellation returns raw fallback. Typed errors are justified without changing those outcomes. |
| CR11 | Objective | minor | F7 unreachable arms | The outer dispatcher handles recording and correction-instruction recording as well as Idle. It is too broad to call all Correcting quit arms unreachable. Qualify the claim to phases actually held inside backend awaits. |
| CR12 | Objective | minor | F8 exhaustiveness claim | A new Phase breaks more than `indicator_label`: `PillPresentation::for_phase`, `ignored_hotkey_message`, and other exhaustive matches also require updates. Positive `matches!` predicates still deserve scrutiny, but the evidence should be accurate. |
| CR13 | Implementation | minor | F8 four-category classifier | Idle/Live/Processing/AwaitingInput cannot derive every consumer's fact: normal versus correction work, instruction transcription versus cleanup, and cancellation outcomes remain distinct. Centralize identical decisions while preserving necessary semantic distinctions. |
| CR14 | Implementation | minor | F9 `ChildWindow<S>` | The repeated focus/anchor/wakeup mechanisms justify investigating narrow helpers. A generic window owner is not yet shown to simplify both user-opened History and phase-owned Correction, much less transient overlays. Exercise those actual callers before selecting it; file size, churn, and field counts are supporting context only. |
| CR15 | Implementation | minor | F10 test-only helpers | Test-only use does not establish that helpers such as `AppState::with_phase` have negative design value. Separate unused compatibility machinery from useful fixture construction and missing production wiring. Remove `prompt_inputs` only as part of its prepared-request replacement. |
| CR16 | Implementation | minor | F11 production-reader test | A test that merely finds a production reader cannot prove a setting works: retention already has one in the footer. Prefer observable policy tests over source-scanning tests tied to decomposition. |
| CR17 | Objective | minor | F12 wording | Ubuntu is already in the stated envelope, so the build defect need not be conditional on whether it is “truly” supported. Linux's per-string argv limit is 32 pages—about 128 KiB on ordinary 4 KiB-page Ubuntu—not universally 128 KiB. Failed cleanup retains an error/fallback outcome; avoid calling that inherently silent. |
| CR18 | Objective | minor | §5 hotkey reset notice | No hotkey-specific reset notice is requested after a schema wipe, but the store does request a generic history-reset notification. Its currently broken delivery is the separate notification finding. |
| CR19 | Implementation | minor | F13 audio/JSON remedies | The two AudioFormat types represent different concepts: upload media metadata and PCM sample layout. Rename/own them correctly rather than merging them. Typed snapshot decoding should preserve existing missing/invalid-context degradation instead of failing an entire History page on one malformed blob. |

These qualifications do not weaken the central ownership findings. In particular, I agree with documenting spec changes where a recommendation deliberately changes a pinned contract. That is part of making the recommendation reviewable; the audit itself does not need to wait for an implementation approval.

**revise_self — Changes I would make to my initial draft**

- **RS01 — Add typed HTTP failures.** Agent_one's F5 identifies a real internal string protocol and duplicated state translations. Recommend a typed failure boundary while preserving the current wire statuses and cancellation outcomes. Do not repeat the unsupported delimiter example.
- **RS02 — Add the lost base transcription prompt to prompt ownership.** The persistence convention turns the base-only prompt into `None`, and the same value reaches OpenAI, which omits it. Keep wire content separate from the “has vocabulary” fact. Describe this as contract/parity drift; do not claim an unmeasured transcription-quality impact.
- **RS03 — Expand the Ubuntu finding.** Before inert fallbacks become a runtime concern, `cfg(unix)` references a module removed by `cfg(target_os = "macos")`, producing a source-level Linux build blocker. Add the argv per-string limit after that build prerequisite. Neither has been compiled or exercised in this review.
- **RS04 — Add unenforced retention as a material finding.** Include the daily resident sweep and protected correction target. Include unused default-project/logging/disclosure settings as smaller implementation gaps, distinct from proven overengineering.
- **RS05 — Add durable-hotkey storage and qualify schema-reset praise.** Wipe-and-recreate fits disposable transcript history only after user-owned preferences are kept outside that reset scope or preserved explicitly. This changes the safe ordering of any schema simplification.
- **RS06 — Strengthen UI outcome semantics.** Add the verified false correction-failure strip caused by generic Error events and the “copied” toast after clipboard failure. Include direct History mutation leaving the actor's cached correction target stale. A published outcome should describe the actual delivery/attempt result; it should not be inferred from the current phase.
- **RS07 — Tighten project-catalog alternatives.** My synchronization recommendation remains preferred. Qualify my alternative of removing the relational catalog: simple session snapshots are not behaviorally equivalent to the existing removed/reappearing-project contract.
- **RS08 — Add the concrete history projection leak.** The serve chip reads project_path/projectPath, while snapshots store voice_json_path. Recommend a lightweight list projection and typed access with explicit degradation; avoid eagerly loading large snapshot blobs merely to derive a chip.
- **RS09 — Preserve live behavior when proposing cleanup.** Carry the actor-completion/shutdown contract through any supervisor simplification, and avoid presenting a general window abstraction or broad deletion list as already validated design choices.

For the next combined proposal, I would keep the agreed immediate fixes for notifications, catalog synchronization, and exact cleanup requests; add the omitted subprocess/capture completion guarantees; then repair typed outcomes, readiness/command admission, retention, History search, and Ubuntu support. Structural state/window cleanup should follow concrete caller examples and protect those behaviors. No implementation changes, live backend calls, builds, or test runs were made in this cross-review; only this requested artifact was written.
