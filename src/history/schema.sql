-- Shama history schema (spec § 7). Embedded via include_str! by history/store.rs.
--
-- Connection-init pragmas are NOT part of this DDL: per spec § 7 they are
-- per-connection state run by the tokio-rusqlite pool initializer on EVERY
-- connection it hands out (not once at boot). The initializer issues:
--
--   PRAGMA journal_mode = WAL;        -- writer-friendly, concurrent readers
--   PRAGMA synchronous = NORMAL;      -- WAL-safe durability/throughput tradeoff
--   PRAGMA foreign_keys = ON;         -- enforce FK constraints (off by default)
--   PRAGMA busy_timeout = 5000;       -- ms; avoid SQLITE_BUSY under contention
--   PRAGMA temp_store = MEMORY;       -- keep temp tables/indexes off disk
--
-- (journal_mode is per-database but cheap to reassert.)

CREATE TABLE projects (
  id               TEXT PRIMARY KEY,            -- matches registry.toml [[project]].id
  name             TEXT NOT NULL,
  voice_json_path  TEXT NOT NULL,               -- resolved absolute path
  last_seen_mtime  INTEGER NOT NULL,
  removed_at       INTEGER                       -- soft-delete when removed from registry
);

CREATE TABLE sessions (
  id                   INTEGER PRIMARY KEY,
  created_at           INTEGER NOT NULL,         -- unix ms
  project_id           TEXT REFERENCES projects(id),  -- nullable
  status               TEXT NOT NULL CHECK (status IN ('ok', 'cleanup_fallback', 'transcribe_failed', 'cancelled')),
  raw_text             TEXT COLLATE NOCASE,      -- null when transcription failed before text existed
  clean_text           TEXT COLLATE NOCASE,      -- null unless status is 'ok' or 'cleanup_fallback'
  duration_ms          INTEGER NOT NULL DEFAULT 0,
  transcription_model  TEXT NOT NULL,
  cleanup_model        TEXT,                    -- model intended/attempted for cleanup; nullable only when cleanup was not reached
  mode                 TEXT NOT NULL CHECK (mode IN ('clipboard', 'shell', 'serve')), -- v1: hotkey clipboard, hotkey shell-command, and HTTP-server-initiated
  cleanup_fallback     INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_fallback IN (0, 1)),
  config_snapshot_json TEXT,                    -- serialized RecordingConfigSnapshot or null
  prompt_inputs_json   TEXT,                    -- serialized PersistedPromptInputs or null
  error_message        TEXT                     -- failure/cancel reason for diagnostics
);
CREATE INDEX idx_sessions_created_at ON sessions(created_at DESC);
CREATE INDEX idx_sessions_project    ON sessions(project_id, created_at DESC);
CREATE INDEX idx_sessions_status     ON sessions(status, created_at DESC);

-- Durable record of every correction attempt, including failures and cancellations.
-- `corrections` contains only successful revisions; this table is the diagnostic record.
-- `dictated_aborted` appears only here because successful `corrections` rows can only be typed or dictated.
-- Created before `corrections` because `corrections.correction_attempt_id` references it
-- and `foreign_keys = ON` requires the referenced table to exist at CREATE time.
CREATE TABLE correction_attempts (
  id                   INTEGER PRIMARY KEY,
  session_id           INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  started_at           INTEGER NOT NULL,
  status               TEXT NOT NULL CHECK (status IN ('ok', 'transcribe_failed', 'cleanup_failed', 'cancelled')),
  instructions_source  TEXT NOT NULL CHECK (instructions_source IN ('typed', 'dictated', 'dictated_aborted')),
  instructions         TEXT,                    -- nullable: null when dictation aborted before transcription
  error_message        TEXT                     -- failure/cancel reason
);
CREATE INDEX idx_correction_attempts_session ON correction_attempts(session_id, started_at DESC);
CREATE INDEX idx_correction_attempts_status  ON correction_attempts(status, started_at DESC);

CREATE TABLE corrections (
  id                     INTEGER PRIMARY KEY,
  session_id             INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  correction_attempt_id  INTEGER NOT NULL REFERENCES correction_attempts(id) ON DELETE CASCADE,
  created_at             INTEGER NOT NULL,
  instructions           TEXT NOT NULL COLLATE NOCASE, -- refinement instruction (typed or transcribed)
  instructions_source    TEXT NOT NULL CHECK (instructions_source IN ('typed', 'dictated')),
  revised_clean_text     TEXT NOT NULL COLLATE NOCASE,
  cleanup_model          TEXT
);
CREATE INDEX idx_corrections_session ON corrections(session_id, created_at);
CREATE UNIQUE INDEX idx_corrections_attempt ON corrections(correction_attempt_id);

-- Application metadata. Pure runtime/machine-detected state only.
-- Used for: schema_version, last_active_project_id, last_session_id,
-- claude_path (auto-probed), cleanup_prompt_transport (Phase-0 result),
-- hotkeys_json (versioned binding map), launch_at_login_status.
-- User-facing preferences (retention, default project) live in preferences.toml.
-- Operational tunables (timeouts, retry, server bind, prompt caps) live in
-- settings.toml. Single source of truth per value.
CREATE TABLE app_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
