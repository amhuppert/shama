//! Typed query + write helpers over [`HistoryStore`] (spec § 7 "Query patterns",
//! "History retention"; § 16.2).
//!
//! Every helper takes/returns the typed row + enum models from
//! [`super::models`] (no stringly-typed status/source leaks past this boundary,
//! per CLAUDE.md). The write path is transactional: a session (and any
//! correction) write plus the `app_meta.last_session_id` update happen in a
//! single `rusqlite` transaction so "history and correction eligibility cannot
//! diverge" (spec § 7).

use rusqlite::{params, Transaction};

use crate::error::{AppError, Result};
use crate::history::models::{
    AttemptSource, AttemptStatus, Correction, CorrectionAttempt, CorrectionSource, Session,
    SessionMode, SessionStatus,
};
use crate::history::store::{map_tokio_sqlite, HistoryStore};

/// `app_meta.last_session_id` key (kept in sync with `store.rs`).
use crate::history::store::KEY_LAST_SESSION_ID;

const LATEST_TEXT: &str = "COALESCE((SELECT c.revised_clean_text FROM corrections c WHERE c.session_id=s.id ORDER BY c.created_at DESC,c.id DESC LIMIT 1),s.clean_text)";

// ---------------------------------------------------------------------------
// Write inputs (typed; no auto-increment id supplied by the caller).
// ---------------------------------------------------------------------------

/// A new `sessions` row to insert (id assigned by SQLite).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSession {
    pub created_at: i64,
    pub project_id: Option<String>,
    pub status: SessionStatus,
    pub raw_text: Option<String>,
    pub clean_text: Option<String>,
    pub duration_ms: i64,
    pub transcription_model: String,
    pub cleanup_model: Option<String>,
    pub mode: SessionMode,
    pub cleanup_fallback: bool,
    pub config_snapshot_json: Option<String>,
    pub prompt_inputs_json: Option<String>,
    pub error_message: Option<String>,
}

/// A new `correction_attempts` row (the durable diagnostic record).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCorrectionAttempt {
    pub session_id: i64,
    pub started_at: i64,
    pub status: AttemptStatus,
    pub instructions_source: AttemptSource,
    pub instructions: Option<String>,
    pub error_message: Option<String>,
}

/// A new `corrections` row (successful revisions only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCorrection {
    pub session_id: i64,
    pub correction_attempt_id: i64,
    pub created_at: i64,
    pub instructions: String,
    pub instructions_source: CorrectionSource,
    pub revised_clean_text: String,
    pub cleanup_model: Option<String>,
}

/// One row of the history-viewer list, joined with the latest-revision CTE so a
/// "latest clean text" column can be shown without a second round-trip
/// (spec § 7 "History viewer", FR-G6.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub session: Session,
    /// `COALESCE(latest revision, sessions.clean_text)` (spec § 7 query).
    pub latest_clean_text: Option<String>,
    pub serve_path: Option<String>,
}

/// A session plus its full, ascending correction chain (spec § 7 "Session
/// detail with revisions", FR-G6.4 expand view).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDetail {
    pub session: Session,
    pub corrections: Vec<Correction>,
}

// ---------------------------------------------------------------------------
// Row mappers (column order kept identical to the SELECT lists below).
// ---------------------------------------------------------------------------

/// The shared `sessions` projection used by every session query, so the
/// [`map_session_row`] column indices stay in lockstep with the SQL.
const SESSION_COLS: &str = "id, created_at, project_id, status, raw_text, clean_text, \
     duration_ms, transcription_model, cleanup_model, mode, cleanup_fallback, \
     config_snapshot_json, prompt_inputs_json, error_message";

fn map_session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    let status_s: String = r.get(3)?;
    let mode_s: String = r.get(9)?;
    let status = SessionStatus::from_str(&status_s).map_err(to_rusqlite)?;
    let mode = SessionMode::from_str(&mode_s).map_err(to_rusqlite)?;
    Ok(Session {
        id: r.get(0)?,
        created_at: r.get(1)?,
        project_id: r.get(2)?,
        status,
        raw_text: r.get(4)?,
        clean_text: r.get(5)?,
        duration_ms: r.get(6)?,
        transcription_model: r.get(7)?,
        cleanup_model: r.get(8)?,
        mode,
        cleanup_fallback: r.get::<_, i64>(10)? != 0,
        config_snapshot_json: r.get(11)?,
        prompt_inputs_json: r.get(12)?,
        error_message: r.get(13)?,
    })
}

const CORRECTION_COLS: &str = "id, session_id, correction_attempt_id, created_at, instructions, \
     instructions_source, revised_clean_text, cleanup_model";

fn map_correction_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Correction> {
    let src_s: String = r.get(5)?;
    let instructions_source = CorrectionSource::from_str(&src_s).map_err(to_rusqlite)?;
    Ok(Correction {
        id: r.get(0)?,
        session_id: r.get(1)?,
        correction_attempt_id: r.get(2)?,
        created_at: r.get(3)?,
        instructions: r.get(4)?,
        instructions_source,
        revised_clean_text: r.get(6)?,
        cleanup_model: r.get(7)?,
    })
}

const ATTEMPT_COLS: &str =
    "id, session_id, started_at, status, instructions_source, instructions, error_message";

fn map_attempt_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CorrectionAttempt> {
    let status_s: String = r.get(3)?;
    let src_s: String = r.get(4)?;
    Ok(CorrectionAttempt {
        id: r.get(0)?,
        session_id: r.get(1)?,
        started_at: r.get(2)?,
        status: AttemptStatus::from_str(&status_s).map_err(to_rusqlite)?,
        instructions_source: AttemptSource::from_str(&src_s).map_err(to_rusqlite)?,
        instructions: r.get(5)?,
        error_message: r.get(6)?,
    })
}

/// Wrap an [`AppError`] from enum parsing back into a `rusqlite::Error` so it
/// can flow out of a `query_map` closure.
fn to_rusqlite(e: AppError) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        e.to_string(),
    )))
}

/// Escape SQL `LIKE` metacharacters (`\`, `%`, `_`) using `\` as the escape
/// char, then wrap as `%term%` (spec § 7 "Search": `?pattern` is the escaped
/// user input wrapped for a contains-match, used with `ESCAPE '\'`).
///
/// `\` is escaped first so the escapes of `%`/`_` are not themselves re-escaped.
pub fn like_contains_pattern(term: &str) -> String {
    let mut escaped = String::with_capacity(term.len() + 2);
    for ch in term.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\"),
            '%' => escaped.push_str(r"\%"),
            '_' => escaped.push_str(r"\_"),
            other => escaped.push(other),
        }
    }
    format!("%{escaped}%")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HistoryFilter {
    #[default]
    All,
    NoProject,
    Project(String),
}

impl HistoryStore {
    /// One paged projection for every History surface; no snapshot/prompt blobs.
    pub async fn query_history(
        &self,
        term: String,
        filter: HistoryFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<HistoryRow>> {
        let (all, project) = match filter {
            HistoryFilter::All => (true, None),
            HistoryFilter::NoProject => (false, None),
            HistoryFilter::Project(id) => (false, Some(id)),
        };
        let pattern = like_contains_pattern(&term);
        let sql = format!("SELECT s.id,s.created_at,s.project_id,s.status,s.raw_text,s.clean_text,s.duration_ms,s.transcription_model,s.cleanup_model,s.mode,s.cleanup_fallback,NULL,NULL,s.error_message,
            {LATEST_TEXT}, CASE WHEN json_valid(s.config_snapshot_json) THEN json_extract(s.config_snapshot_json, '$.voice_json_path') END
            FROM sessions s
            WHERE (?1 OR s.project_id IS ?2)
              AND (?3 = '' OR s.raw_text LIKE ?4 ESCAPE '\\' OR s.clean_text LIKE ?4 ESCAPE '\\'
                OR EXISTS (SELECT 1 FROM corrections c WHERE c.session_id=s.id AND (c.instructions LIKE ?4 ESCAPE '\\' OR c.revised_clean_text LIKE ?4 ESCAPE '\\')))
            ORDER BY s.created_at DESC,s.id DESC LIMIT ?5 OFFSET ?6");
        self.conn
            .call(move |c| {
                let mut stmt = c.prepare(&sql)?;
                let rows = stmt
                    .query_map(
                        params![
                            all,
                            project,
                            term,
                            pattern,
                            limit.clamp(1, 500),
                            offset.max(0)
                        ],
                        |r| {
                            Ok(HistoryRow {
                                session: map_session_row(r)?,
                                latest_clean_text: r.get(14)?,
                                serve_path: r.get(15)?,
                            })
                        },
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Delete expired history transactionally, retaining the current correction target.
    pub async fn apply_retention(
        &self,
        policy: crate::config::RetentionPreferences,
        now_ms: i64,
    ) -> Result<usize> {
        use crate::config::RetentionMode;
        let (age_cutoff, count) = match policy.mode {
            RetentionMode::Forever => return Ok(0),
            RetentionMode::Age => match policy.max_age_days {
                Some(days) => (
                    Some(now_ms.saturating_sub(i64::from(days) * 86_400_000)),
                    None,
                ),
                None => return Ok(0),
            },
            RetentionMode::Count => match policy.max_sessions {
                Some(count) => (None, Some(count.min(i64::MAX as u64) as i64)),
                None => return Ok(0),
            },
        };
        self.conn.call(move |c| {
            let tx = c.transaction()?;
            let n = tx.execute("DELETE FROM sessions WHERE id != COALESCE(
                (SELECT CAST(value AS INTEGER) FROM app_meta WHERE key=?3),
                (SELECT id FROM sessions WHERE status IN ('ok','cleanup_fallback') ORDER BY created_at DESC,id DESC LIMIT 1), -1)
                AND ((?1 IS NOT NULL AND created_at < ?1) OR (?2 IS NOT NULL AND id IN (SELECT id FROM sessions ORDER BY created_at DESC,id DESC LIMIT -1 OFFSET COALESCE(?2,0))))", params![age_cutoff,count,KEY_LAST_SESSION_ID])?;
            tx.commit()?;
            Ok(n)
        }).await.map_err(map_tokio_sqlite)
    }

    /// Upsert a `projects` registry-cache row (spec § 7 `projects` table). The
    /// cache is rebuilt from `registry.toml` on sync; `sessions.project_id`
    /// references it, so a session for a project requires the project row to
    /// exist first (FK `foreign_keys = ON`). `removed_at` soft-deletes a project
    /// dropped from the registry without orphaning its sessions.
    pub async fn upsert_project(
        &self,
        id: String,
        name: String,
        voice_json_path: String,
        last_seen_mtime: i64,
        removed_at: Option<i64>,
    ) -> Result<()> {
        self.conn
            .call(move |c| {
                c.execute(
                    "INSERT INTO projects (id, name, voice_json_path, last_seen_mtime, removed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(id) DO UPDATE SET
                       name = excluded.name,
                       voice_json_path = excluded.voice_json_path,
                       last_seen_mtime = excluded.last_seen_mtime,
                       removed_at = excluded.removed_at",
                    params![id, name, voice_json_path, last_seen_mtime, removed_at],
                )?;
                Ok(())
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Insert a normal session and update `app_meta.last_session_id`
    /// **in one transaction** (spec § 7). `last_session_id` is updated only for
    /// rows whose status is correction-eligible (`ok` / `cleanup_fallback`);
    /// failures/cancellations leave it unchanged (spec § 7 `app_meta` rules,
    /// FR-G5.10). Field dictation leaves it unchanged too: its text went into
    /// another app, so "correct last" keeps pointing at the last recording made
    /// in Shama. Returns the new session id.
    pub async fn insert_session(&self, new: NewSession) -> Result<i64> {
        self.conn
            .call(move |c| {
                let tx = c.transaction()?;
                let id = insert_session_tx(&tx, &new)?;
                if new.status.is_correctable() && new.mode != SessionMode::Serve {
                    set_last_session_id_tx(&tx, id)?;
                }
                tx.commit()?;
                Ok(id)
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Record a correction attempt and, when it produced a successful revision,
    /// the `corrections` row + `last_session_id` bump — all in one transaction
    /// (spec § 7, § 5.3 durable attempt lifecycle).
    ///
    /// `revision` is `Some` only for `AttemptStatus::Ok`; the caller guarantees
    /// that invariant. `last_session_id` is set to the **base session id**, not
    /// a correction id (spec § 7 `app_meta` rule). Returns
    /// `(correction_attempt_id, Option<correction_id>)`.
    pub async fn insert_correction_attempt(
        &self,
        attempt: NewCorrectionAttempt,
        revision: Option<NewCorrection>,
    ) -> Result<(i64, Option<i64>)> {
        self.conn
            .call(move |c| {
                let tx = c.transaction()?;
                let attempt_id = insert_attempt_tx(&tx, &attempt)?;
                let correction_id = match revision {
                    Some(mut rev) => {
                        rev.correction_attempt_id = attempt_id;
                        let cid = insert_correction_tx(&tx, &rev)?;
                        set_last_session_id_tx(&tx, rev.session_id)?;
                        Some(cid)
                    }
                    None => None,
                };
                tx.commit()?;
                Ok((attempt_id, correction_id))
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// History-viewer page: sessions filtered by optional project, newest first,
    /// with the latest-revision column joined in (spec § 7 "History viewer").
    pub async fn list_history(
        &self,
        project_id: Option<String>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<HistoryRow>> {
        self.query_history(
            String::new(),
            project_id.map(HistoryFilter::Project).unwrap_or_default(),
            limit,
            offset,
        )
        .await
    }

    /// Escaped, case-insensitive `LIKE` + `EXISTS` search across session raw /
    /// clean text and *successful* correction instructions / revised text
    /// (spec § 7 "Search"). `correction_attempts` and prompt/config JSON are not
    /// searched (v1). Newest first, paginated.
    pub async fn search_history(
        &self,
        project_id: Option<String>,
        term: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Session>> {
        Ok(self
            .query_history(
                term.into(),
                project_id.map(HistoryFilter::Project).unwrap_or_default(),
                limit,
                offset,
            )
            .await?
            .into_iter()
            .map(|r| r.session)
            .collect())
    }

    /// The latest-revision resolved clean text for a session: most recent
    /// `corrections.revised_clean_text` if any, else `sessions.clean_text`
    /// (spec § 7 "Latest revision for a session", FR-G7.2.a). `Ok(None)` if the
    /// session id does not exist.
    pub async fn latest_clean_text(&self, session_id: i64) -> Result<Option<Option<String>>> {
        self.conn
            .call(move |c| {
                let sql = format!("SELECT {LATEST_TEXT} FROM sessions s WHERE s.id=?1");
                // Only "no such session" maps to `None`; any other error (type
                // mismatch, I/O fault) must propagate, not read as absent.
                match c.query_row(&sql, [session_id], |r| r.get::<_, Option<String>>(0)) {
                    Ok(text) => Ok(Some(text)),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(e),
                }
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Fetch a single session by id.
    pub async fn get_session(&self, session_id: i64) -> Result<Option<Session>> {
        let sql = format!("SELECT {SESSION_COLS} FROM sessions WHERE id = ?1");
        self.conn
            .call(
                // Only "no such session" maps to `None`; a corrupt row (bad
                // status/mode enum string) must propagate as an error.
                move |c| match c.query_row(&sql, [session_id], map_session_row) {
                    Ok(s) => Ok(Some(s)),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(e),
                },
            )
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Fetch a session and its full ascending correction chain (spec § 7
    /// "Session detail with revisions"). `Ok(None)` if the session is absent.
    pub async fn session_detail(&self, session_id: i64) -> Result<Option<SessionDetail>> {
        let session_sql = format!("SELECT {SESSION_COLS} FROM sessions WHERE id = ?1");
        let corr_sql = format!(
            "SELECT {CORRECTION_COLS} FROM corrections WHERE session_id = ?1 \
             ORDER BY created_at ASC, id ASC"
        );
        self.conn
            .call(move |c| {
                let session = match c.query_row(&session_sql, [session_id], map_session_row) {
                    Ok(s) => s,
                    Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let mut stmt = c.prepare(&corr_sql)?;
                let corrections = stmt
                    .query_map([session_id], map_correction_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Some(SessionDetail {
                    session,
                    corrections,
                }))
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// All correction attempts for a session, newest first (diagnostics; not
    /// user-searchable content). Useful for the expand view's failure history.
    pub async fn list_correction_attempts(
        &self,
        session_id: i64,
    ) -> Result<Vec<CorrectionAttempt>> {
        let sql = format!(
            "SELECT {ATTEMPT_COLS} FROM correction_attempts WHERE session_id = ?1 \
             ORDER BY started_at DESC, id DESC"
        );
        self.conn
            .call(move |c| {
                let mut stmt = c.prepare(&sql)?;
                let rows = stmt
                    .query_map([session_id], map_attempt_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Delete a single session and its dependent corrections / attempts via the
    /// `ON DELETE CASCADE` FKs (spec § 7 "Delete-session"; FR-G6.7). Returns the
    /// number of `sessions` rows removed (0 or 1). FK enforcement relies on the
    /// per-connection `PRAGMA foreign_keys = ON` from the store initializer.
    pub async fn delete_session(&self, session_id: i64) -> Result<usize> {
        self.conn
            .call(move |c| {
                let tx = c.transaction()?;
                let n = tx.execute("DELETE FROM sessions WHERE id = ?1", [session_id])?;
                // If we deleted the row pointed at by last_session_id, clear it
                // so correction eligibility cannot dangle (spec § 7 invariants).
                clear_last_session_id_if_matches(&tx, session_id)?;
                tx.commit()?;
                Ok(n)
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Clear all history: delete every `sessions` / `corrections` /
    /// `correction_attempts` row and reset `app_meta.last_session_id`; the
    /// `projects` registry cache is kept (spec § 7 "Clear-history", FR-G6.7).
    /// Log rotation is the caller's (L4) responsibility.
    pub async fn clear_history(&self) -> Result<()> {
        self.conn
            .call(|c| {
                let tx = c.transaction()?;
                // corrections / correction_attempts cascade from sessions, but
                // delete explicitly so the table is empty even if FKs were off.
                tx.execute("DELETE FROM corrections", [])?;
                tx.execute("DELETE FROM correction_attempts", [])?;
                tx.execute("DELETE FROM sessions", [])?;
                tx.execute("DELETE FROM app_meta WHERE key = ?1", [KEY_LAST_SESSION_ID])?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(map_tokio_sqlite)
    }
}

// ---------------------------------------------------------------------------
// Transaction-scoped insert helpers (sync; run inside `conn.call`).
// ---------------------------------------------------------------------------

fn insert_session_tx(tx: &Transaction<'_>, s: &NewSession) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO sessions
           (created_at, project_id, status, raw_text, clean_text, duration_ms,
            transcription_model, cleanup_model, mode, cleanup_fallback,
            config_snapshot_json, prompt_inputs_json, error_message)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            s.created_at,
            s.project_id,
            s.status.as_str(),
            s.raw_text,
            s.clean_text,
            s.duration_ms,
            s.transcription_model,
            s.cleanup_model,
            s.mode.as_str(),
            s.cleanup_fallback as i64,
            s.config_snapshot_json,
            s.prompt_inputs_json,
            s.error_message,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn insert_attempt_tx(tx: &Transaction<'_>, a: &NewCorrectionAttempt) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO correction_attempts
           (session_id, started_at, status, instructions_source, instructions, error_message)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            a.session_id,
            a.started_at,
            a.status.as_str(),
            a.instructions_source.as_str(),
            a.instructions,
            a.error_message,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn insert_correction_tx(tx: &Transaction<'_>, r: &NewCorrection) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO corrections
           (session_id, correction_attempt_id, created_at, instructions,
            instructions_source, revised_clean_text, cleanup_model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            r.session_id,
            r.correction_attempt_id,
            r.created_at,
            r.instructions,
            r.instructions_source.as_str(),
            r.revised_clean_text,
            r.cleanup_model,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn set_last_session_id_tx(tx: &Transaction<'_>, session_id: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO app_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![KEY_LAST_SESSION_ID, session_id.to_string()],
    )?;
    Ok(())
}

fn clear_last_session_id_if_matches(tx: &Transaction<'_>, session_id: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM app_meta WHERE key = ?1 AND value = ?2",
        params![KEY_LAST_SESSION_ID, session_id.to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::store::{HistoryStore, NoopWipeNotifier};
    use std::sync::Arc;

    async fn fresh_store() -> HistoryStore {
        let dir = tempfile::tempdir().unwrap();
        // Leak the tempdir for the test's lifetime (dropped at process exit).
        let dir = Box::leak(Box::new(dir));
        let db = dir.path().join("history.sqlite");
        let wal = dir.path().join("history.sqlite-wal");
        let shm = dir.path().join("history.sqlite-shm");
        HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap()
            .0
    }

    fn ok_session(created_at: i64, project: Option<&str>, clean: &str) -> NewSession {
        NewSession {
            created_at,
            project_id: project.map(|s| s.to_string()),
            status: SessionStatus::Ok,
            raw_text: Some(format!("raw {clean}")),
            clean_text: Some(clean.to_string()),
            duration_ms: 1000,
            transcription_model: "gpt-transcribe".into(),
            cleanup_model: Some("claude-sonnet-4-5".into()),
            mode: SessionMode::Clipboard,
            cleanup_fallback: false,
            config_snapshot_json: None,
            prompt_inputs_json: None,
            error_message: None,
        }
    }

    #[tokio::test]
    async fn search_reaches_old_corrections_without_expansion() {
        let s = fresh_store().await;
        let old = s
            .insert_session(ok_session(1, None, "original"))
            .await
            .unwrap();
        s.insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: old,
                started_at: 2,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("hidden needle".into()),
                error_message: None,
            },
            Some(NewCorrection {
                session_id: old,
                correction_attempt_id: 0,
                created_at: 2,
                instructions: "hidden needle".into(),
                instructions_source: CorrectionSource::Typed,
                revised_clean_text: "revised".into(),
                cleanup_model: None,
            }),
        )
        .await
        .unwrap();
        for n in 2..=503 {
            s.insert_session(ok_session(n, None, "new")).await.unwrap();
        }
        let rows = s
            .query_history("hidden needle".into(), HistoryFilter::All, 50, 0)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session.id, old);
        assert_eq!(rows[0].latest_clean_text.as_deref(), Some("revised"));
        let page = s
            .query_history("".into(), HistoryFilter::All, 50, 500)
            .await
            .unwrap();
        assert_eq!(page.len(), 3);
    }

    #[tokio::test]
    async fn retention_expires_rows_but_keeps_last_correctable_session() {
        let s = fresh_store().await;
        s.insert_session(ok_session(1, None, "older"))
            .await
            .unwrap();
        let last = s.insert_session(ok_session(2, None, "keep")).await.unwrap();
        let mut failed = ok_session(3, None, "failed");
        failed.status = SessionStatus::TranscribeFailed;
        s.insert_session(failed).await.unwrap();
        let removed = s
            .apply_retention(
                crate::config::RetentionPreferences {
                    mode: crate::config::RetentionMode::Count,
                    max_sessions: Some(0),
                    max_age_days: None,
                },
                100,
            )
            .await
            .unwrap();
        assert_eq!(removed, 2);
        assert_eq!(s.last_session_id().await.unwrap(), Some(last));
        assert_eq!(s.list_history(None, 50, 0).await.unwrap().len(), 1);
    }

    #[test]
    fn like_pattern_escapes_metacharacters_backslash_first() {
        assert_eq!(like_contains_pattern("a%b_c"), r"%a\%b\_c%");
        assert_eq!(like_contains_pattern(r"x\y"), r"%x\\y%");
        assert_eq!(like_contains_pattern("plain"), "%plain%");
    }

    #[tokio::test]
    async fn insert_ok_session_sets_last_session_id() {
        let s = fresh_store().await;
        let id = s
            .insert_session(ok_session(100, None, "hello"))
            .await
            .unwrap();
        assert!(id > 0);
        assert_eq!(s.last_session_id().await.unwrap(), Some(id));
        let got = s.get_session(id).await.unwrap().unwrap();
        assert_eq!(got.clean_text.as_deref(), Some("hello"));
        assert_eq!(got.status, SessionStatus::Ok);
    }

    #[tokio::test]
    async fn field_dictation_does_not_bump_last_session_id() {
        let s = fresh_store().await;
        let own = s
            .insert_session(ok_session(1, None, "hotkey"))
            .await
            .unwrap();
        let mut field = ok_session(2, None, "typed into another app");
        field.mode = SessionMode::Serve;
        s.insert_session(field).await.unwrap();
        assert_eq!(s.last_session_id().await.unwrap(), Some(own));
    }

    #[tokio::test]
    async fn transcribe_failed_session_does_not_bump_last_session_id() {
        // FR-G5.10 / spec § 7: only ok|cleanup_fallback update last_session_id.
        let s = fresh_store().await;
        let mut fail = ok_session(100, None, "x");
        fail.status = SessionStatus::TranscribeFailed;
        fail.raw_text = None;
        fail.clean_text = None;
        fail.cleanup_model = None;
        fail.error_message = Some("openai 500".into());
        let id = s.insert_session(fail).await.unwrap();
        assert!(id > 0);
        assert_eq!(s.last_session_id().await.unwrap(), None);
    }

    #[tokio::test]
    async fn cleanup_fallback_session_bumps_last_session_id() {
        let s = fresh_store().await;
        let mut fb = ok_session(100, None, "raw used");
        fb.status = SessionStatus::CleanupFallback;
        fb.cleanup_fallback = true;
        fb.clean_text = fb.raw_text.clone();
        fb.error_message = Some("claude exited 1".into());
        let id = s.insert_session(fb).await.unwrap();
        assert_eq!(s.last_session_id().await.unwrap(), Some(id));
    }

    /// Seed the two projects the project-filter test references (FK target).
    async fn seed_projects(s: &HistoryStore) {
        s.upsert_project(
            "p1".into(),
            "Project One".into(),
            "/p1/voice.json".into(),
            1,
            None,
        )
        .await
        .unwrap();
        s.upsert_project(
            "p2".into(),
            "Project Two".into(),
            "/p2/voice.json".into(),
            1,
            None,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn upsert_project_then_session_fk_holds_and_orphan_is_rejected() {
        let s = fresh_store().await;
        // A session referencing a non-existent project violates the FK.
        let err = s.insert_session(ok_session(100, Some("ghost"), "x")).await;
        assert!(matches!(err, Err(crate::error::AppError::Sqlite(_))));
        // After seeding the project, the same insert succeeds.
        s.upsert_project(
            "ghost".into(),
            "Ghost".into(),
            "/g/voice.json".into(),
            1,
            None,
        )
        .await
        .unwrap();
        let id = s
            .insert_session(ok_session(100, Some("ghost"), "x"))
            .await
            .unwrap();
        assert!(id > 0);
    }

    #[tokio::test]
    async fn history_list_orders_newest_first_and_filters_by_project() {
        let s = fresh_store().await;
        seed_projects(&s).await;
        s.insert_session(ok_session(100, Some("p1"), "first"))
            .await
            .unwrap();
        s.insert_session(ok_session(200, Some("p2"), "second"))
            .await
            .unwrap();
        s.insert_session(ok_session(300, Some("p1"), "third"))
            .await
            .unwrap();

        let all = s.list_history(None, 10, 0).await.unwrap();
        assert_eq!(all.len(), 3);
        // Newest (created_at 300) first.
        assert_eq!(all[0].session.clean_text.as_deref(), Some("third"));
        assert_eq!(all[2].session.clean_text.as_deref(), Some("first"));

        let only_p1 = s.list_history(Some("p1".into()), 10, 0).await.unwrap();
        assert_eq!(only_p1.len(), 2);
        assert!(only_p1
            .iter()
            .all(|r| r.session.project_id.as_deref() == Some("p1")));

        // Pagination.
        let page = s.list_history(None, 1, 1).await.unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].session.clean_text.as_deref(), Some("second"));
    }

    #[tokio::test]
    async fn latest_revision_overrides_clean_text_in_list_and_detail() {
        // Spec § 7 latest-revision window CTE + § 16.2 latest-revision query.
        let s = fresh_store().await;
        let sid = s
            .insert_session(ok_session(100, None, "original"))
            .await
            .unwrap();

        // First revision.
        let (att1, c1) = s
            .insert_correction_attempt(
                NewCorrectionAttempt {
                    session_id: sid,
                    started_at: 150,
                    status: AttemptStatus::Ok,
                    instructions_source: AttemptSource::Typed,
                    instructions: Some("fix it".into()),
                    error_message: None,
                },
                Some(NewCorrection {
                    session_id: sid,
                    correction_attempt_id: 0, // overwritten by the tx
                    created_at: 150,
                    instructions: "fix it".into(),
                    instructions_source: CorrectionSource::Typed,
                    revised_clean_text: "rev one".into(),
                    cleanup_model: Some("claude-sonnet-4-5".into()),
                }),
            )
            .await
            .unwrap();
        assert!(att1 > 0 && c1.is_some());

        // Second, later revision (must win).
        s.insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: sid,
                started_at: 250,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Dictated,
                instructions: Some("again".into()),
                error_message: None,
            },
            Some(NewCorrection {
                session_id: sid,
                correction_attempt_id: 0,
                created_at: 250,
                instructions: "again".into(),
                instructions_source: CorrectionSource::Dictated,
                revised_clean_text: "rev two".into(),
                cleanup_model: Some("claude-sonnet-4-5".into()),
            }),
        )
        .await
        .unwrap();

        // latest_clean_text helper returns the newest revision.
        assert_eq!(
            s.latest_clean_text(sid).await.unwrap(),
            Some(Some("rev two".into()))
        );
        // History list COALESCEs to the newest revision.
        let rows = s.list_history(None, 10, 0).await.unwrap();
        assert_eq!(rows[0].latest_clean_text.as_deref(), Some("rev two"));
        // But the base session clean_text is unchanged.
        assert_eq!(rows[0].session.clean_text.as_deref(), Some("original"));

        // Detail returns both corrections ascending.
        let detail = s.session_detail(sid).await.unwrap().unwrap();
        assert_eq!(detail.corrections.len(), 2);
        assert_eq!(detail.corrections[0].revised_clean_text, "rev one");
        assert_eq!(detail.corrections[1].revised_clean_text, "rev two");
    }

    #[tokio::test]
    async fn failed_attempt_records_diagnostic_without_correction_or_bump() {
        let s = fresh_store().await;
        let sid = s
            .insert_session(ok_session(100, None, "base"))
            .await
            .unwrap();
        // last_session_id is currently sid.
        assert_eq!(s.last_session_id().await.unwrap(), Some(sid));
        let (att, corr) = s
            .insert_correction_attempt(
                NewCorrectionAttempt {
                    session_id: sid,
                    started_at: 200,
                    status: AttemptStatus::CleanupFailed,
                    instructions_source: AttemptSource::Typed,
                    instructions: Some("nope".into()),
                    error_message: Some("claude timeout".into()),
                },
                None,
            )
            .await
            .unwrap();
        assert!(att > 0);
        assert!(corr.is_none());
        // No correction row; base session unchanged; last_session_id still sid.
        let detail = s.session_detail(sid).await.unwrap().unwrap();
        assert!(detail.corrections.is_empty());
        assert_eq!(s.last_session_id().await.unwrap(), Some(sid));
        let attempts = s.list_correction_attempts(sid).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, AttemptStatus::CleanupFailed);
    }

    #[tokio::test]
    async fn search_matches_raw_clean_and_correction_text_case_insensitively() {
        let s = fresh_store().await;
        let a = s
            .insert_session(ok_session(100, None, "The Quick Brown Fox"))
            .await
            .unwrap();
        let _b = s
            .insert_session(ok_session(200, None, "unrelated"))
            .await
            .unwrap();
        let c = s
            .insert_session(ok_session(300, None, "base text"))
            .await
            .unwrap();
        // Match via a correction's revised text on session c.
        s.insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: c,
                started_at: 350,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("make it mention zebra".into()),
                error_message: None,
            },
            Some(NewCorrection {
                session_id: c,
                correction_attempt_id: 0,
                created_at: 350,
                instructions: "make it mention zebra".into(),
                instructions_source: CorrectionSource::Typed,
                revised_clean_text: "now with ZEBRA".into(),
                cleanup_model: None,
            }),
        )
        .await
        .unwrap();

        // Case-insensitive clean_text match (COLLATE NOCASE).
        let fox = s.search_history(None, "brown FOX", 10, 0).await.unwrap();
        assert_eq!(fox.len(), 1);
        assert_eq!(fox[0].id, a);

        // Match via correction text (EXISTS), case-insensitive.
        let zebra = s.search_history(None, "zebra", 10, 0).await.unwrap();
        assert_eq!(zebra.len(), 1);
        assert_eq!(zebra[0].id, c);

        // No match.
        assert!(s
            .search_history(None, "giraffe", 10, 0)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn search_escapes_like_wildcards() {
        let s = fresh_store().await;
        s.insert_session(ok_session(100, None, "literal 50% off"))
            .await
            .unwrap();
        s.insert_session(ok_session(200, None, "fifty percent"))
            .await
            .unwrap();
        // A bare "%" would match everything if unescaped; escaped it matches the literal.
        let hits = s.search_history(None, "50%", 10, 0).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].clean_text.as_deref(), Some("literal 50% off"));
    }

    #[tokio::test]
    async fn delete_session_cascades_and_clears_last_session_id() {
        let s = fresh_store().await;
        let sid = s
            .insert_session(ok_session(100, None, "doomed"))
            .await
            .unwrap();
        s.insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: sid,
                started_at: 150,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("x".into()),
                error_message: None,
            },
            Some(NewCorrection {
                session_id: sid,
                correction_attempt_id: 0,
                created_at: 150,
                instructions: "x".into(),
                instructions_source: CorrectionSource::Typed,
                revised_clean_text: "y".into(),
                cleanup_model: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(s.last_session_id().await.unwrap(), Some(sid));

        let n = s.delete_session(sid).await.unwrap();
        assert_eq!(n, 1);
        // Cascade removed corrections + attempts.
        assert!(s.session_detail(sid).await.unwrap().is_none());
        assert!(s.list_correction_attempts(sid).await.unwrap().is_empty());
        // last_session_id cleared because it pointed at the deleted session.
        assert_eq!(s.last_session_id().await.unwrap(), None);
    }

    #[tokio::test]
    async fn clear_history_empties_tables_and_resets_last_session_id() {
        let s = fresh_store().await;
        let sid = s
            .insert_session(ok_session(100, None, "keepme?"))
            .await
            .unwrap();
        s.insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: sid,
                started_at: 150,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("x".into()),
                error_message: None,
            },
            Some(NewCorrection {
                session_id: sid,
                correction_attempt_id: 0,
                created_at: 150,
                instructions: "x".into(),
                instructions_source: CorrectionSource::Typed,
                revised_clean_text: "y".into(),
                cleanup_model: None,
            }),
        )
        .await
        .unwrap();

        s.clear_history().await.unwrap();
        assert!(s.list_history(None, 100, 0).await.unwrap().is_empty());
        assert!(s.session_detail(sid).await.unwrap().is_none());
        assert_eq!(s.last_session_id().await.unwrap(), None);
    }

    #[tokio::test]
    async fn get_and_detail_return_none_for_missing_session() {
        let s = fresh_store().await;
        assert!(s.get_session(999).await.unwrap().is_none());
        assert!(s.session_detail(999).await.unwrap().is_none());
        assert!(s.latest_clean_text(999).await.unwrap().is_none());
    }
}
