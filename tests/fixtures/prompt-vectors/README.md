# Prompt-assembly parity vectors (spec § 16.3)

Each `*.json` here pairs prompt-assembly **inputs** with the **expected** output
strings, dumped from the **actual** TS voice-to-text CLI prompt code so the Rust
assembly in `src/prompts/` can be asserted byte-for-byte against it
(`tests/prompt_parity.rs`).

## Provenance

- **TS source repo:** `~/github/my-ai-resources/voice-to-text`
- **Pinned TS commit:** `721356279314bcf43b7909c9cc0a10c0b60dc8c8`
  (also recorded in each fixture's `meta.ts_commit`; the parity test asserts
  every fixture matches this commit).
- **Dump command:** from the TS repo root,
  `bun run scripts/dump-prompt-vectors.ts <out-dir>`
  (the generator is checked in at `voice-to-text/scripts/dump-prompt-vectors.ts`).

The generator calls the real exported `buildTranscriptionPrompt`
(`utils/context.ts`) and `createCleanupService(...).cleanup(...)`
(`services/cleanup.ts`); a fake `spawnFn` both prevents launching `claude` and
captures the exact `--system-prompt` argument, so the cleanup **system prompt**
is dumped verbatim from TS rather than hand-transcribed. File inputs are written
to temp files so TS's `existsSync`/`readFileSync` path runs as in production.

## Fixtures

| File | Purpose |
|---|---|
| `minimal_no_files.json` | Bare transcript, no context/vocab/instructions. |
| `global_and_local_sections.json` | Global+local sections, duplicate/blank vocab lines, a `claudeModel`. |
| `large_over_256kib.json` | Vocabulary large enough that cleanup prompt + system prompt exceeds the **256 KiB** argv cap (§ 6), locking the large-prompt transport path (§ 16.3). |
| `correction_golden.json` | **GUI-native** (not TS-derived): the correction/refinement prompt (`src/prompts/correction.rs`). The TS CLI has no correction flow, so this is a frozen golden — it has **no** `meta.ts_commit` and is excluded from the pinned-commit scan. Asserted by `correction_golden_prompt_is_frozen`. |
| `file_mode_golden.json` | **File mode** (`src/prompts/file_mode.rs`): the serve `POST /transcribe` `context` form field → `<prior-output>` cleanup prompt (FR-G10.3 parity). File mode is a TS feature but **postdates the pinned commit** (it lives at TS HEAD `2fd87d82a379c133f9b2648a04183244310f76dc`, recorded in this fixture's `meta.ts_commit`), so it is excluded from the pinned-commit scan and asserted by `file_mode_golden_prompt_is_frozen`. Dumped from the real TS `createCleanupService(...).cleanup(..., priorOutput)` with a fake `spawnFn` (same technique as the others). |

## Regenerating / updating

Any intentional prompt change requires re-running the dump command **and** a
documented behavior note in the spec § 14 PRD-mapping table (§ 16.3). Do not
hand-edit the `expected.*` strings — regenerate them from the pinned TS commit.
