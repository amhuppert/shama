# Shama Serve API (HTTP) — Contract & Behavior

The **serve API** is Shama's in-process HTTP server (`src/server/mod.rs`, FR-G10). Another
local app records audio for one of its own text fields, posts the clip with a description of
the field, and gets back text to insert.

**API version: 2** (`apiVersion` in [`GET /health`](#get-health)).

## What it is (and isn't)

- **In-process.** The server runs inside the desktop app on the same Tokio runtime
  (FR-G10.1). There is no second process.
- **Independent of the hotkeys.** The caller owns the microphone and the text field, so a
  request does not enter the recording pipeline (FR-G10.2). Several may run at once, none are
  refused because a hotkey recording is active, and the clipboard is never written.
- **Abandoned when the caller hangs up.** Closing the connection drops the OpenAI request or
  kills Claude. No history row is written.
- **Enabled by default**, bound to **loopback** (`127.0.0.1:7880`).
- **Not authenticated.** There is no API key, token, or rate limiting on the endpoint (see
  [Security](#security)). Treat access to the port as access to the user's OpenAI key.

---

## Endpoints

Base URL (default): `http://127.0.0.1:7880`

| Method & Path      | Purpose                              | Success      |
|--------------------|--------------------------------------|--------------|
| `POST /transcribe` | Transcribe + clean an audio clip     | `200` JSON   |
| `GET  /health`     | Liveness and readiness               | `200` JSON   |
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
| `request`     | no       | text (JSON)   | Describes the text field (see [The `request` field](#the-request-field)). At most 64 KiB. Without it, the text is cleaned the way a clipboard recording is. |

Unknown fields are accepted and ignored — the body is still drained so the request parses.

**Body size:** the total request body is capped at **64 MiB** (`MAX_UPLOAD_BYTES`),
well above any realistic clip (~an hour of WebM/Opus). This deliberately overrides
axum's 2 MiB default, which would otherwise reject longer recordings by resetting
the connection mid-upload — a client `fetch` sees that as an opaque
`TypeError: fetch failed` with no HTTP status and no history row. OpenAI's own
25 MB file limit is the effective downstream ceiling; a clip that passes this cap
but exceeds OpenAI's limit fails as a normal `transcribe_failed` (with a row).

#### The `request` field

```json
{
  "field": { "label": "Session name", "format": "title" },
  "before": "Fix ",
  "after": "",
  "surroundings": [
    { "label": "Last message", "text": "I fixed the retry loop in the auth client." }
  ],
  "terms": ["auth-refresh", "resolveCaptureDestination"]
}
```

| Key            | Required | Sent to         | Meaning |
|----------------|----------|-----------------|---------|
| `field.label`  | yes      | OpenAI, Claude  | The name the speaker sees on the field. |
| `field.format` | yes      | OpenAI, Claude  | How the text is shaped; see below. |
| `before`, `after` | no    | Claude          | Text already in the field on either side of the insertion point. The result continues it and does not repeat it. |
| `surroundings` | no       | Claude          | Labelled text on the speaker's screen. Claude may use it to recognise names, and is told never to copy from it or answer it. |
| `terms`        | no       | OpenAI, Claude  | Names the speaker is likely to say, spelled correctly. Sent to OpenAI as `keywords[]`, ahead of the project vocabulary. Terms containing `<`, `>` or a line break are left out. |

Unknown keys are rejected with `400`, so that a misspelled key is not silently ignored.

| `format`   | Result |
|------------|--------|
| `title`    | One line, sentence case, no closing period. |
| `line`     | One line, punctuated normally. |
| `search`   | One line, straight from the transcript. Claude is skipped to save time. |
| `markdown` | Free text; may use lists, paragraphs, and Markdown. |

**Success — `200 OK`**

```json
{
  "type":      "result",
  "rawText":   "call it auth token refresh",
  "cleanText": "Auth token refresh",
  "status":    "ok",
  "sessionId": 42,
  "historySaved": true
}
```

| Field       | Type   | Meaning |
|-------------|--------|---------|
| `rawText`   | string | The transcription before cleanup. |
| `cleanText` | string | The text to insert. |
| `status`    | string | `"ok"`; `"cleanup_fallback"` when Claude failed, so `cleanText` is the transcript as heard; `"no_speech"` when the clip held no words, so both texts are empty and nothing was recorded in history. |
| `sessionId` | number or null | Persisted session id, or null if nothing was saved. |
| `historySaved` | boolean | Whether the result was saved to History. Produced text is returned with HTTP 200 even if saving fails. |

**Streaming.** Cleanup takes about two seconds, and the transcript is ready before it. A
client that sends `Accept: application/x-ndjson` receives one JSON object per line, each as
soon as it is known:

```
{"type":"transcript","rawText":"call it auth token refresh"}
{"type":"result","rawText":"call it auth token refresh","cleanText":"Auth token refresh","status":"ok","sessionId":42,"historySaved":true}
```

A clip without speech sends only the result line. Errors happen before the first line and
arrive as ordinary HTTP errors.

> **Intentional divergence from the legacy TS API:** the success body is the **GUI shape**
> above and does **not** include the legacy `{ "text": ... }` field. Clients that read `text`
> must be updated to read `cleanText`.

**Errors**

| Status | Body                                     | When |
|--------|------------------------------------------|------|
| `400`  | `{ "error": "Missing audio file" }`      | No `audio` field. |
| `400`  | `{ "error": "<detail>" }`                | Malformed multipart, or an invalid `request`. Nothing has been sent to OpenAI. |
| `500`  | `{ "error": "<message>", "status": "transcribe_failed" }` | Transcription failed. A diagnostic session row is written with this status. |
| `503` | `{ "error": "<message>", "status": "transcribe_failed" }` | No OpenAI API key is saved. `GET /health` reports this before recording. |

Note the two error envelope shapes: `POST /transcribe` pipeline failures include a `status`
discriminator (`{ error, status }`); the `400` and `404` bodies are plain `{ error }`.

---

### `GET /health`

Tells a client whether dictation would work, so it can say so before the user speaks.

**Response — `200 OK`**

```json
{
  "status":     "ok",
  "version":    "0.1.0",
  "apiVersion": 2,
  "ready":      true,
  "reason":     null,
  "activeJob":  null
}
```

| Field       | Type            | Meaning |
|-------------|-----------------|---------|
| `status`    | string          | Always `"ok"` when the server answers. |
| `version`   | string          | Crate version (`CARGO_PKG_VERSION`). |
| `apiVersion`| number          | Version of this contract. Absent before version 2. |
| `ready`     | boolean         | Whether a dictation could succeed. |
| `reason`    | string \| null  | When not ready, one sentence for the user that says what to do. |
| `activeJob` | string \| null  | What the hotkey pipeline is doing (`"Recording"` / `"Transcribing"` / `"Cleaning"`), or `null`. It does not affect requests. |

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
# {"status":"ok","version":"0.1.0","apiVersion":2,"ready":true,"reason":null,"activeJob":null}
```

Transcribe a clip (no project context — global config only):

```bash
curl -s -X POST http://127.0.0.1:7880/transcribe \
  -F "audio=@clip.webm;type=audio/webm"
# {"rawText":"...","cleanText":"...","status":"ok","sessionId":42,"historySaved":true}
```

Dictate into a field of a project, and see the transcript before cleanup finishes:

```bash
curl -sN -X POST http://127.0.0.1:7880/transcribe \
  -H "Accept: application/x-ndjson" \
  -F "audio=@clip.webm;type=audio/webm" \
  -F "projectPath=/Users/me/code/my-project" \
  -F 'request={"field":{"label":"Session name","format":"title"},"terms":["auth-refresh"]}'
```

---

## Tests

Acceptance coverage lives in `src/server/mod.rs` (`#[cfg(test)] mod tests`), all driving real
HTTP over an ephemeral loopback port against the production `FieldDictation`:

- **The §16.4.1 cases** — health and readiness, preflight, bad forms, the `request` field, no
  speech, streaming, cleanup fallback, transcription failure, concurrent clips, hanging up,
  history failure, disabled bind, and the legacy-collision diagnostic.
- **`live_*`** — five cases that wire the **production `RegistrySnapshotResolver`** with
  on-disk `voice.json` fixtures and assert the durable resolved snapshot: global inheritance +
  local accumulation/ordering, dedup by absolute path, scalar local-wins / global-fallback,
  per-request project isolation, and the `project_id = NULL` / per-request-snapshot rule.

Transcription and cleanup backends are faked in these tests. `tests/live_openai.rs` and
`tests/live_field_prompts.rs` call the real services and run only with `-- --ignored`.
