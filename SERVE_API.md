# Shama Serve API (HTTP) — Contract & Behavior

The **serve API** is Shama's in-process HTTP server (`src/server/mod.rs`, FR-G10). It is
the drop-in replacement for the legacy `voice-to-text` TypeScript `serve` command: a local
HTTP endpoint that accepts a recorded audio clip, runs it through the **same** transcribe →
clean pipeline that the global hotkeys use, and returns the cleaned text.

## What it is (and isn't)

- **In-process, single runtime.** The server runs on the same Tokio runtime as the
  `StateActor` and the global hotkeys — there is no second process, no daemon, and no UI/IPC
  socket (FR-G10.1). Every request funnels through the actor's command channel exactly like a
  hotkey press.
- **One pipeline at a time.** Hotkey, shell, and serve inputs share a single audio pipeline
  (FR-G10.2). A request that arrives while a pipeline is already running is rejected with
  `409 Conflict` — it never queues and never runs concurrently.
- **Enabled by default**, bound to **loopback** (`127.0.0.1:7880`) so existing local `serve`
  clients keep working with no configuration.
- **Not authenticated.** There is no API key, token, or rate limiting on the endpoint — a
  deliberate v1 compatibility trade-off (see [Security](#security)). Treat access to the port
  as access to the user's OpenAI key.

---

Cancellation during transcription returns `500` with `transcribe_failed`. Cancellation during cleanup returns `200` with raw text and `cleanup_fallback`. Missing credentials return `503` until a key is saved in Setup.

## Endpoints

Base URL (default): `http://127.0.0.1:7880`

| Method & Path      | Purpose                              | Success      |
|--------------------|--------------------------------------|--------------|
| `POST /transcribe` | Transcribe + clean an audio clip     | `200` JSON   |
| `GET  /health`     | Liveness + active-job probe          | `200` JSON   |
| `OPTIONS *`        | CORS preflight                       | `204`        |
| any other path     | Not found                            | `404` JSON   |

Every response (success, error, and preflight) carries the [CORS headers](#cors).

---

### `POST /transcribe`

Transcribes an audio clip and returns the cleaned result. This is the only state-changing
endpoint.

**Request:** `multipart/form-data`

| Field         | Required | Type          | Notes |
|---------------|----------|---------------|-------|
| `audio`       | **yes**  | file          | The clip to transcribe. Legacy formats are preserved when forwarded to OpenAI: `wav`, `webm`, `mp3`, `ogg`, `flac`, and `m4a`. Unknown extensions/content types fall back to WAV metadata. |
| `projectPath` | no       | text (string) | Absolute path used to resolve per-project context (see [Context resolution](#context-resolution-projectpath)). A directory, or a path ending in `voice.json`. Empty/whitespace is treated as absent. |
| `context`     | no       | text (string) | Legacy prior-output field. Non-blank values switch cleanup to file mode; blank/whitespace is treated as absent. |

Unknown fields are accepted and ignored — the body is still drained so the request parses.

**Body size:** the total request body is capped at **64 MiB** (`MAX_UPLOAD_BYTES`),
well above any realistic clip (~an hour of WebM/Opus). This deliberately overrides
axum's 2 MiB default, which would otherwise reject longer recordings by resetting
the connection mid-upload — a client `fetch` sees that as an opaque
`TypeError: fetch failed` with no HTTP status and no history row. OpenAI's own
25 MB file limit is the effective downstream ceiling; a clip that passes this cap
but exceeds OpenAI's limit fails as a normal `transcribe_failed` (with a row).

**Success — `200 OK`**

```json
{
  "rawText":   "the raw transcript from OpenAI",
  "cleanText": "The cleaned-up text from Claude.",
  "status":    "ok",
  "sessionId": 42,
  "historySaved": true
}
```

| Field       | Type   | Meaning |
|-------------|--------|---------|
| `rawText`   | string | The verbatim transcription (pre-cleanup). |
| `cleanText` | string | The cleaned text. On `cleanup_fallback` this carries the **raw** transcript (cleanup was skipped/failed but the transcription succeeded). |
| `status`    | string | `"ok"` or `"cleanup_fallback"`. |
| `sessionId` | number or null | Persisted session id, or null if history saving failed. |
| `historySaved` | boolean | Whether the result was saved to History. Produced text is returned with HTTP 200 even if saving fails. |

> **Intentional divergence from the legacy TS API:** the success body is the **GUI shape**
> above and does **not** include the legacy `{ "text": ... }` field. Clients that read `text`
> must be updated to read `cleanText`.

**Errors**

| Status | Body                                     | When |
|--------|------------------------------------------|------|
| `400`  | `{ "error": "Missing audio file" }`      | No `audio` field. |
| `400`  | `{ "error": "<detail>" }`                | Malformed multipart / unreadable `audio` field. |
| `409`  | `{ "error": "recording or transcription already in progress", "state": "Transcribing" }` | A pipeline is already running (hotkey, shell, or another serve request). `state` is the current phase display name: `Idle` / `Recording` / `Transcribing` / `Cleaning`. **No session row is written for the rejected request.** |
| `500`  | `{ "error": "<message>", "status": "transcribe_failed" }` | Transcription failed. A diagnostic session row is written with this status. |
| `503` | `{ "error": "<message>", "status": "transcribe_failed" }` | Credentials are missing or the actor is unavailable. |

Note the two error envelope shapes: `POST /transcribe` pipeline failures include a `status`
discriminator (`{ error, status }`); the `400` and `404` bodies are plain `{ error }`.

---

### `GET /health`

Liveness probe and active-job indicator.

**Response — `200 OK`**

```json
{
  "status":    "ok",
  "version":   "0.1.0",
  "activeJob": null
}
```

| Field       | Type            | Meaning |
|-------------|-----------------|---------|
| `status`    | string          | Always `"ok"` when the server answers. |
| `version`   | string          | Crate version (`CARGO_PKG_VERSION`). |
| `activeJob` | string \| null  | The busy phase display name (`"Recording"` / `"Transcribing"` / `"Cleaning"`) while a pipeline runs, or `null` when idle. |

> **Legacy detection:** the GUI server is distinguished from a legacy TS `serve` by the
> presence of `activeJob`. The legacy server answers `/health` with `{ status, version }` and
> **no** `activeJob` key — Shama uses exactly this to detect a port collision with a legacy
> process (see [Binding & failure modes](#binding--failure-modes)).

---

### `OPTIONS *` (CORS preflight)

Any `OPTIONS` request short-circuits to `204 No Content` with the [CORS headers](#cors). This
is why the per-method routes do not need their own `OPTIONS` handlers.

### Unknown paths

Any other (non-`OPTIONS`) path returns `404 { "error": "Not found" }`, with CORS headers.

---

## Context resolution (`projectPath`)

The `projectPath` form field selects the per-project configuration (`voice.json`) used to
build the transcription vocabulary + cleanup prompt for that request, following the §4.0.4
resolution rules (FR-G10.6).

**Layering — global is always inherited:**

1. The **global** layer `~/.voice/voice.json` is always read.
2. The **local** layer is `<projectPath>/voice.json` (or `projectPath` itself if it ends in
   `voice.json`). Absent when `projectPath` is omitted or the file does not exist.
3. The two layers are merged:
   - **File-list keys** (`contextFile`, `vocabularyFile`, `instructionsFile`, and their
     `shell*` siblings) **accumulate** — global entries first, then local appended — and are
     **deduplicated by resolved absolute path** (first occurrence wins, so a file referenced
     by both layers is kept once as `global`).
   - **Scalar keys** (`claudeModel`, `maxRecordingDuration`, `beepEnabled`, …) are
     **local-wins-over-global**, then fall back to `settings.toml` / coded defaults.
   - `~` and `$ENV` are expanded; existing files are canonicalized; file contents are captured
     by value (256 KiB per file, 4 MiB per snapshot cap).

**Behavior summary:**

| `projectPath`                         | Local layer | Resolved context | `project_id` in history |
|---------------------------------------|-------------|------------------|-------------------------|
| omitted                               | none        | global only      | `NULL` |
| an existing project directory         | `<dir>/voice.json` | global + local (merged) | `NULL` |
| an unregistered / non-existent path   | absent      | global only; the (absent) `voice.json` path is still recorded on the snapshot | `NULL` |

> **`project_id` is always `NULL` for serve requests.** A serve `projectPath` produces a
> one-off, per-request snapshot resolved directly from that path's `voice.json`; it does **not**
> consult or mutate the project registry, even if a registered project happens to point at the
> same path. The resolved `voice.json` path is still recorded on the session snapshot as a
> history hint. Resolution is per-request, so different requests on the same running server get
> their own context with no cross-request leakage.

---

## CORS

Applied to **every** response (including errors and the `204` preflight):

| Header                          | Value |
|---------------------------------|-------|
| `Access-Control-Allow-Origin`   | `*` (default) or `serve.cors_allow_origin` |
| `Access-Control-Allow-Methods`  | `POST, GET, OPTIONS` |
| `Access-Control-Allow-Headers`  | `Content-Type` |

---

## Configuration — `[serve]` (settings.toml)

| Key                | Type   | Default       | Meaning |
|--------------------|--------|---------------|---------|
| `enabled`          | bool   | `true`        | Start the server. When `false`, no port is bound; hotkeys still work. |
| `bind_address`     | string | `"127.0.0.1"` | TCP listener address. Use `127.0.0.1` or `localhost` for IPv4 loopback and `::1` for IPv6 loopback. Binding to a non-loopback address such as `0.0.0.0` triggers an exposure warning. |
| `bind_port`        | u16    | `7880`        | Mirrors the legacy TS CLI default. |
| `cors_allow_origin`| string | `"*"`         | Value for `Access-Control-Allow-Origin`. |
| `verbose_logging`  | bool   | `false`       | When on, logs per-request method/path/status + **byte/char counts only** — never request/response bodies (§6 redaction). |

---

## Binding & failure modes (FR-G10.8)

A bind failure never crashes the app and never stops the global hotkeys; it is surfaced as a
diagnostic in the Fix-dependencies panel:

- **Disabled** — `serve.enabled = false`: no bind (not an error).
- **Legacy TS serve collision** — the default port is busy *and* a `GET /health` on it returns
  the legacy shape (`{ status, version }` with no `activeJob`): a specific diagnostic offers to
  stop the legacy process.
- **Generic** — any other bind error (port in use by a non-legacy process, permission denied).
- **Exposed beyond loopback** — the bind **succeeded** on a non-loopback address: the bind is
  **kept** (never rejected), but a persistent warning + notification fires:
  *"anyone on your network can use this API to transcribe audio with your OpenAI key."*

---

## Security

- **Loopback by default**, no authentication, no rate limiting — a deliberate v1 compatibility
  trade-off so existing local `serve` clients keep working. Anyone who can reach the port can
  spend the user's OpenAI quota.
- Upload bytes stay in the bounded request buffer and move directly to the pipeline. No audio spool files are created. Unknown upload duration is stored as zero and displayed as unknown.
- Bodies are never logged; verbose logging records byte/char counts only.

---

## Examples

Health check:

```bash
curl -s http://127.0.0.1:7880/health
# {"status":"ok","version":"0.1.0","activeJob":null}
```

Transcribe a clip (no project context — global config only):

```bash
curl -s -X POST http://127.0.0.1:7880/transcribe \
  -F "audio=@clip.webm;type=audio/webm"
# {"rawText":"...","cleanText":"...","status":"ok","sessionId":42,"historySaved":true}
```

Transcribe with per-project context:

```bash
curl -s -X POST http://127.0.0.1:7880/transcribe \
  -F "audio=@clip.webm;type=audio/webm" \
  -F "projectPath=/Users/me/code/my-project"
```

Conflict while a pipeline is already running:

```bash
# HTTP 409
# {"error":"recording or transcription already in progress","state":"Transcribing"}
```

---

## Tests

Acceptance coverage lives in `src/server/mod.rs` (`#[cfg(test)] mod tests`), all driving real
HTTP over an ephemeral loopback port against the production `StateActor`:

- **`case01`–`case12`** — the §16.4.1 HTTP-surface cases (health, preflight, missing audio,
  happy path, cleanup fallback, transcription failure, 409 conflict, hotkey-busy interaction,
  temp-file cleanup, `projectPath` resolution, disabled-bind, legacy-collision diagnostic).
  These inject a spy resolver to isolate the HTTP layer.
- **`live_*`** — five cases that wire the **production `RegistrySnapshotResolver`** with
  on-disk `voice.json` fixtures and assert the durable resolved snapshot: global inheritance +
  local accumulation/ordering, dedup by absolute path, scalar local-wins / global-fallback,
  per-request project isolation, and the `project_id = NULL` / per-request-snapshot rule.

Transcription and cleanup backends are faked in these tests (no OpenAI/Claude calls); the
server, actor, single-pipeline funnel, multipart parsing, and context resolver are all real.
