# Operating envelope

Shama is an unpublished, local-only tool used and operated by its owner alone.
Its nearest archetype is a single-operator tool with a resident-app lifetime
(assumed from the README and runtime). Failures affect the owner's time, personal
data, and API usage (assumed).

| Dimension | Condition |
|---|---|
| Users | One person: the owner is the user, operator, and person affected by failures. Local scripts acting for the owner are assumed. |
| Trust | Assumed: callers and the local filesystem are trusted; uploaded audio, imported files, and service responses still require validation as data. Recordings, transcripts, and API credentials are personal data. |
| Concurrency | Only one instance runs at a time. Concurrent requests are unlikely and may never occur. Assumed: one active transcription pipeline; an accidental overlap can receive a plain busy error rather than queue. UI events, cancellation, and background work can still overlap within that instance. |
| Topology | Local only, on macOS and Ubuntu, with one active instance at a time. Assumed: one Shama process with a local `claude` child process, local SQLite/files, and an optional loopback HTTP API. OpenAI and Claude service calls cross the network; local-only does not mean offline. |
| Lifetime | Assumed: resident across a login session, with individual jobs lasting seconds to minutes. Preferences, project configuration, and credentials survive restarts. History may be lost. |
| Failure cost | Lost history is acceptable. Assumed: other failures cost lost dictation, retries, API charges, or damage to the owner's local data. Failed work can be retried or re-recorded; credentials and configuration deserve protection. |
| Compatibility | Unpublished, with no public consumers. Assumed: only the owner's local clients and stored configuration/history depend on interfaces; clients can be updated together. External API and CLI contracts still matter. |
| Scale | Assumed: one person's dictation clips, projects, context files, and local history; one job at a time, fitting on one machine. No sustained request load. |

## Outside the envelope

- Other users, tenants, public API consumers, or published package compatibility.
- Multiple active Shama instances or distributed state writers.
- Assumed: remote inbound access, hostile callers, horizontal scaling, or throughput requiring request queues and worker pools.
- Assumed: operating systems beyond macOS and Ubuntu.

## Accepted inputs

- Assumed: microphone audio, supported audio uploads, and owner-selected project/configuration/context files. Imported bytes are data, not executable code.
- Assumed: malformed, unsupported, oversized, or unreadable inputs receive a clear error; missing optional context can be skipped.
- Assumed: ordinary owner-managed paths. Hostile filesystem layouts and special files are unsupported; use a plain refusal rather than repair or exhaustive layout classification.

## Recovery

- Assumed: report a failed job and let the owner retry or re-record; no durable queue or cross-restart job resumption is needed. Unsaved microphone audio may be lost.
- Assumed: preserve credentials, preferences, and project configuration through ordinary failures; atomic replacement for rewritten files is a sufficient safeguard.
- History loss is acceptable, including resets on schema changes. History does not require lossless migrations, backups, or dedicated recovery.

## First version

- Assumed sizing baseline: hotkey → record → transcribe → clean → clipboard, with local history; localhost submissions reuse that pipeline. This is a representative journey, not a replacement for the existing feature contract.
- Assumed deferrals: additional backends add integration and configuration; bulk jobs add scheduling and recovery; extensibility adds contracts. Add these only for a concrete owner workflow.
