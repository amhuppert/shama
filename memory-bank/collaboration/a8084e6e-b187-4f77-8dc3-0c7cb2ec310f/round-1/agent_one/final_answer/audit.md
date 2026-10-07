# Negotiation audit

**Participants.** agent_one (Primary) and agent_two.

**Rounds.** Initial drafts (round 0), cross-reviews, then one negotiation round: proposed changes, a counter-proposal, and a resolution.

**Outcome.** Final, with agreement reached and no user questions.

## Starting point

The two drafts were written independently and reached the same diagnosis: split ownership of complete operations. They also flagged the same top defects:
- the macOS notification self-loop;
- the unsynced `projects` foreign key, with delivery gated on history;
- cleanup prompts assembled twice, so shell mode diverges;
- unenforced recording caps;
- History admission bypass;
- readiness not updated after the key is saved;
- Ubuntu no-op capabilities;
- ineffective temp-file round trips.

**Found only by agent_one:**
- typed `serve` errors;
- the false correction-failure strip and the false "copied" toast;
- the missing base transcription prompt;
- the overbuilt-mechanism inventory;
- the Linux build-predicate break;
- the actor-state and eframe-shell structure.

**Found only by agent_two:**
- subprocess pipe and process-group lifetime;
- capture stream errors that are only logged;
- project switches dropped during a stage;
- recording admission ignoring readiness;
- the TempUpload partial-write leak;
- context-file reads not bounded before allocation;
- delivery versus persistence as a separate finding.

## Key changes during negotiation

- **Project catalog.** agent_one reversed its "drop the table" remedy. Spec FR-G4.3 requires the cache, removed-project names, and reappearance handling, so the primary repair became one transactional catalog sync before publishing projects. Dropping the table is now an optional spec change.
- **Supervisor.** Only the unused classification is deleted. The live clean-exit and shutdown watcher stays (agent_two D1).
- **Retention.** Adopts the spec's daily sweep and its protection of the correction target (spec:1075, D2).
- **Actor state.** An `Activity` enum is a later, evaluated step. Exits must cancel explicitly, and the processing state must record its stage (D3).
- **Phase classifier.** Narrowed to centralizing only the truly identical facts (ALT1).
- **Window abstraction.** Narrowed to proven repairs only; a generic `ChildWindow` is deferred until tried on real surfaces (ALT2).
- **History.** Must stay reachable beyond 500 rows (spec:1344, D6).
- **Settings verification.** By testing behavior, not by checking that a reader exists (D10).
- **Deletion criteria.** Each unused item states a real reason; test helpers can stay (D9).
- **Readiness.** Both agents converged on activating a saved key in the same launch through a request-time key provider.
- **Spec labeling.** Remedies that change spec-pinned contracts are labeled for owner review, not used as a gate.
- **Ubuntu scope.** In scope per `ENVELOPE.md`, with no reconfirmation, sequenced after the macOS journey fixes and starting with the build fix (D7).

## Factual corrections adopted

- `rsplit_once` keeps earlier pipes (CR09).
- `serve` cancellation outcomes are preserved (CR10).
- Only the quit arms held inside `await_stage` are unreachable (CR11).
- Several phase matches are already exhaustive (CR12).
- The Linux argv limit depends on page size, and the fallback keeps its error (CR17).
- A schema wipe posts a generic notice (CR18).
- Audio metadata and PCM layout stay distinct concepts, and snapshot degradation is preserved (CR19).

## Verification basis

- Source tracing and caller searches by both agents.
- agent_one re-checked each claim from the other agent and from its own sub-reviews before accepting it.
- agent_two reproduced the foreign-key failure in in-memory SQLite.
- No builds, test runs, or live device, credential, or backend exercise.
- No repository source files were modified.
