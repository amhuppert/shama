//! `tokio-rusqlite` history store: bootstrap, wipe-and-recreate, and the
//! transactional write path (spec § 7, § 16.2).
//!
//! ## Connection model
//!
//! `tokio-rusqlite` 0.7 spawns one OS thread per [`tokio_rusqlite::Connection`]
//! handle and owns a single `rusqlite::Connection` on it. There is no built-in
//! N-connection pool; a `HistoryStore` therefore owns exactly one handle and the
//! actor serializes writes through it (the single-writer model SQLite + WAL
//! wants anyway). The spec's "pool initializer issues the pragmas on **every**
//! connection it hands out" requirement is honored by routing *every* path that
//! opens a `rusqlite::Connection` — the live store and the wipe-time bootstrap —
//! through [`init_connection`], so the pragmas are never a "set once at boot"
//! assumption (spec § 7).
//!
//! ## Wipe-and-recreate (no migrations, spec § 7 "Schema versioning")
//!
//! On open we compare the binary's [`SCHEMA_VERSION`] against the stored
//! `app_meta.schema_version`. A mismatch triggers the narrow wipe: only
//! `history.sqlite` + its `-wal` / `-shm` siblings are deleted and recreated;
//! Keychain, registry, and the TOML files are untouched (§ 7 wipe-scope table).
//! A wipe notifies the user via the injected [`WipeNotifier`] (DI seam so § 16.2
//! tests can assert the notification without a real OS toast).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection as SqliteConnection, OptionalExtension};
use tokio_rusqlite::Connection;

use crate::config::paths::AppPaths;
use crate::error::{AppError, Result};
use crate::history::{SCHEMA_SQL, SCHEMA_VERSION};

pub const APP_META_CLAUDE_PATH: &str = "claude_path";

/// `app_meta.schema_version` key.
pub(crate) const KEY_SCHEMA_VERSION: &str = "schema_version";
/// `app_meta.last_session_id` key (spec § 7 `app_meta` rules).
pub(crate) const KEY_LAST_SESSION_ID: &str = "last_session_id";
/// `app_meta.last_active_project_id` key (spec § 7 `app_meta` rules).
pub(crate) const KEY_LAST_ACTIVE_PROJECT_ID: &str = "last_active_project_id";
/// `app_meta.hotkeys_json` key — the versioned hotkey binding envelope (FR-G2.1).
pub(crate) const KEY_HOTKEYS_JSON: &str = "hotkeys_json";

/// Notified when the database is wiped due to a schema-version mismatch
/// (spec § 7 step 4.4, § 16.2 case 3). A DI seam so tests can capture the
/// notification and the real app can route it to the macOS notification backend.
pub trait WipeNotifier: Send + Sync {
    /// Called exactly once after a successful wipe-and-recreate, before the
    /// store returns. `from`/`to` are the old (if parseable) and new schema
    /// versions for the user-facing message.
    fn notify_history_reset(&self, from: Option<i64>, to: i64);
}

/// A [`WipeNotifier`] that does nothing (production default until L4 wires the
/// real notification backend; also the default in non-wipe code paths).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopWipeNotifier;

impl WipeNotifier for NoopWipeNotifier {
    fn notify_history_reset(&self, _from: Option<i64>, _to: i64) {}
}

/// How the store was opened, for diagnostics and § 16.2 assertions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenOutcome {
    /// `history.sqlite` did not exist; created fresh (spec § 7 step 1).
    CreatedFresh,
    /// Stored schema version matched; opened as-is (spec § 7 step 3).
    OpenedExisting,
    /// Stored schema version mismatched; wiped + recreated (spec § 7 step 4).
    Wiped { from: Option<i64> },
}

/// Async SQLite history store. Cheap to clone (clones the background-thread
/// handle). Holds the resolved file paths so the wipe path can delete the exact
/// `-wal` / `-shm` siblings.
#[derive(Clone)]
pub struct HistoryStore {
    /// `pub(crate)` so the sibling [`super::queries`] module can issue calls on
    /// the same handle without a public accessor.
    pub(crate) conn: Connection,
    db_path: PathBuf,
    wal_path: PathBuf,
    shm_path: PathBuf,
}

impl std::fmt::Debug for HistoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryStore")
            .field("db_path", &self.db_path)
            .finish()
    }
}

/// Issue the connection-init pragmas the spec mandates on **every** connection
/// (spec § 7). `journal_mode` is per-database but cheap to reassert; the rest
/// are per-connection state, so this runs on each freshly-opened connection.
///
/// `journal_mode = WAL` returns a row (`"wal"`), so it is issued via `pragma_update`
/// / `query_row` rather than `execute_batch` to avoid the "execute returned
/// results" error rusqlite raises for result-bearing statements.
pub fn init_connection(conn: &SqliteConnection) -> rusqlite::Result<()> {
    // journal_mode returns the resulting mode as a row; consume it.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(())
}

/// A missing or malformed version triggers a reset. SQLite read failures must
/// reach the caller so a failed probe cannot authorize deleting the database.
fn read_schema_version(conn: &SqliteConnection) -> rusqlite::Result<Option<i64>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_meta')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let version = conn
        .query_row(
            "SELECT value FROM app_meta WHERE key = ?1",
            [KEY_SCHEMA_VERSION],
            |r| {
                Ok(r.get_ref(0)?
                    .as_str()
                    .ok()
                    .and_then(|s| s.trim().parse().ok()))
            },
        )
        .optional()?;
    Ok(version.flatten())
}

/// Apply the embedded schema and stamp `app_meta.schema_version` in one go on a
/// fresh (empty) database file. Runs inside the calling connection.
fn bootstrap_schema(conn: &SqliteConnection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA_SQL)?;
    conn.execute(
        "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![KEY_SCHEMA_VERSION, SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

/// Set owner-only (`0600`) permissions on a path where the platform permits
/// (spec § 7 "File permissions"). Best-effort: a failure is non-fatal (the file
/// still works; the disclosure covers the plaintext stance).
#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o600);
        let _ = std::fs::set_permissions(path, perms);
    }
}
#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

impl HistoryStore {
    /// Open (or bootstrap, or wipe-and-recreate) the store at the app's data
    /// directory, running the full spec § 7 startup sequence.
    ///
    /// Ensures the parent data directory exists first (so a first launch on a
    /// clean machine does not fail to create `history.sqlite`).
    pub async fn open(paths: &AppPaths, notifier: Arc<dyn WipeNotifier>) -> Result<Self> {
        if let Some(parent) = paths.history_sqlite().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let store = Self::open_at(
            paths.history_sqlite(),
            paths.history_sqlite_wal(),
            paths.history_sqlite_shm(),
            notifier,
        )
        .await?;
        Ok(store.0)
    }

    /// Like [`open`](Self::open) but returns the [`OpenOutcome`] for § 16.2
    /// assertions, and takes explicit paths so tests can point at a tempdir.
    pub async fn open_at(
        db_path: PathBuf,
        wal_path: PathBuf,
        shm_path: PathBuf,
        notifier: Arc<dyn WipeNotifier>,
    ) -> Result<(Self, OpenOutcome)> {
        let existed = db_path.exists();

        // Phase 1: probe the stored schema version on a transient connection so
        // we can decide fresh / open / wipe BEFORE handing out the live handle.
        let outcome = if !existed {
            OpenOutcome::CreatedFresh
        } else {
            let probe = SqliteConnection::open(&db_path).map_err(map_sqlite)?;
            init_connection(&probe).map_err(map_sqlite)?;
            let stored = read_schema_version(&probe).map_err(map_sqlite)?;
            drop(probe); // release the handle before any file deletion
            match stored {
                Some(v) if v == SCHEMA_VERSION => OpenOutcome::OpenedExisting,
                other => OpenOutcome::Wiped { from: other },
            }
        };

        // Phase 2: if wiping, delete the db + WAL/SHM siblings (narrow scope,
        // spec § 7). Any delete failure takes the startup-error path (§ 7 step
        // 4.5, § 16.2 case 4) — we surface the error rather than partially wipe.
        if matches!(outcome, OpenOutcome::Wiped { .. }) {
            Self::delete_db_files(&db_path, &wal_path, &shm_path)?;
        }

        // Phase 3: open the live handle and bootstrap if the file is now absent
        // (fresh launch or post-wipe). Pragmas run on this connection too.
        let needs_bootstrap = !db_path.exists();
        let conn = Connection::open(&db_path).await.map_err(map_sqlite)?;
        conn.call(move |c| {
            init_connection(c)?;
            if needs_bootstrap {
                bootstrap_schema(c)?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .map_err(map_tokio_sqlite)?;

        if needs_bootstrap {
            restrict_permissions(&db_path);
            restrict_permissions(&wal_path);
            restrict_permissions(&shm_path);
        }

        if let OpenOutcome::Wiped { from } = outcome {
            notifier.notify_history_reset(from, SCHEMA_VERSION);
        }

        Ok((
            HistoryStore {
                conn,
                db_path,
                wal_path,
                shm_path,
            },
            outcome,
        ))
    }

    /// Delete `history.sqlite` and its `-wal`/`-shm` siblings (spec § 7 step
    /// 4.2). A `NotFound` is fine (idempotent); any other error is propagated so
    /// the caller takes the startup-error path instead of a partial wipe.
    fn delete_db_files(db: &Path, wal: &Path, shm: &Path) -> Result<()> {
        for p in [db, wal, shm] {
            match std::fs::remove_file(p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(AppError::Sqlite(format!(
                        "schema-mismatch wipe failed to delete {}: {e}",
                        p.display()
                    )))
                }
            }
        }
        Ok(())
    }

    /// The underlying async connection handle (for [`queries`](super::queries)).
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Resolved `history.sqlite` path (diagnostics / disclosure).
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// WAL sidecar path.
    pub fn wal_path(&self) -> &Path {
        &self.wal_path
    }

    /// SHM sidecar path.
    pub fn shm_path(&self) -> &Path {
        &self.shm_path
    }

    /// Read `app_meta.last_session_id` (spec § 7). `None` when unset or when the
    /// stored value is not a valid integer (treated as "no eligible session").
    pub async fn last_session_id(&self) -> Result<Option<i64>> {
        let raw = self.get_meta(KEY_LAST_SESSION_ID).await?;
        Ok(raw.and_then(|s| s.parse::<i64>().ok()))
    }

    pub async fn initial_project_id(
        &self,
        default_project_id: Option<String>,
    ) -> Result<Option<String>> {
        Ok(match self.get_meta(KEY_LAST_ACTIVE_PROJECT_ID).await? {
            Some(id) => {
                if id.is_empty() {
                    None
                } else {
                    Some(id)
                }
            }
            None => default_project_id,
        })
    }

    /// Read `app_meta.last_active_project_id` (spec § 7).
    pub async fn last_active_project_id(&self) -> Result<Option<String>> {
        Ok(self
            .get_meta(KEY_LAST_ACTIVE_PROJECT_ID)
            .await?
            .filter(|id| !id.is_empty()))
    }

    /// Write (upsert) `app_meta.last_active_project_id`; `None` deletes the row
    /// (spec § 7: invalid/absent resolves to NULL active project).
    pub async fn set_last_active_project_id(&self, project_id: Option<String>) -> Result<()> {
        match project_id {
            Some(id) => self.set_meta(KEY_LAST_ACTIVE_PROJECT_ID, id).await,
            None => {
                self.set_meta(KEY_LAST_ACTIVE_PROJECT_ID, String::new())
                    .await
            }
        }
    }

    /// Read + parse `app_meta.hotkeys_json` into resolved bindings (FR-G2.1).
    /// Applies the versioned-envelope rules ([`hotkeys::parse_envelope`]): no
    /// stored value ⇒ defaults; unknown version / bad JSON ⇒ defaults with
    /// `reset = true` (caller notifies); a single bad binding is left unbound.
    pub async fn hotkeys(&self) -> Result<crate::history::hotkeys::ParsedHotkeys> {
        let raw = self.get_meta(KEY_HOTKEYS_JSON).await?;
        Ok(crate::history::hotkeys::parse_envelope(raw.as_deref()))
    }

    /// Persist the full hotkey binding map as the versioned `hotkeys_json`
    /// envelope (FR-G2.1). All four V1 ids are always written (cleared ⇒ `null`).
    pub async fn set_hotkeys(
        &self,
        bindings: &[(
            crate::domain::ids::HotkeyId,
            Option<crate::platform::Accelerator>,
        )],
    ) -> Result<()> {
        let json = crate::history::hotkeys::serialize_envelope(bindings);
        self.set_meta(KEY_HOTKEYS_JSON, json).await
    }

    /// Read an arbitrary `app_meta` value.
    pub async fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let key = key.to_string();
        self.conn
            .call(move |c| {
                c.query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Upsert an arbitrary `app_meta` key/value.
    pub async fn set_meta(&self, key: &str, value: String) -> Result<()> {
        let key = key.to_string();
        self.conn
            .call(move |c| {
                c.execute(
                    "INSERT INTO app_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    rusqlite::params![key, value],
                )?;
                Ok(())
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Delete an `app_meta` key (no-op if absent).
    pub async fn delete_meta(&self, key: &str) -> Result<()> {
        let key = key.to_string();
        self.conn
            .call(move |c| {
                c.execute("DELETE FROM app_meta WHERE key = ?1", [key])?;
                Ok(())
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// Assert `PRAGMA foreign_keys` is ON on the live connection (spec § 16.2
    /// case 1: "verify `PRAGMA foreign_keys = ON` on the active connection").
    pub async fn foreign_keys_enabled(&self) -> Result<bool> {
        self.conn
            .call(|c| {
                let v: i64 = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
                Ok(v == 1)
            })
            .await
            .map_err(map_tokio_sqlite)
    }

    /// The current `app_meta.schema_version` on the live connection.
    pub async fn schema_version(&self) -> Result<Option<i64>> {
        let raw = self.get_meta(KEY_SCHEMA_VERSION).await?;
        Ok(raw.and_then(|s| s.trim().parse::<i64>().ok()))
    }
}

/// Map a bare `rusqlite::Error` into [`AppError::Sqlite`].
pub(crate) fn map_sqlite(e: rusqlite::Error) -> AppError {
    AppError::Sqlite(e.to_string())
}

/// Map a `tokio_rusqlite::Error` (connection-closed / wrapped rusqlite) into
/// [`AppError::Sqlite`].
pub(crate) fn map_tokio_sqlite(e: tokio_rusqlite::Error) -> AppError {
    AppError::Sqlite(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Capturing notifier for wipe assertions.
    #[derive(Default)]
    struct CapturingNotifier {
        calls: AtomicUsize,
        last_from: std::sync::Mutex<Option<Option<i64>>>,
        last_to: std::sync::Mutex<Option<i64>>,
    }
    impl WipeNotifier for CapturingNotifier {
        fn notify_history_reset(&self, from: Option<i64>, to: i64) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_from.lock().unwrap() = Some(from);
            *self.last_to.lock().unwrap() = Some(to);
        }
    }

    fn tmp_paths() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.sqlite");
        let wal = dir.path().join("history.sqlite-wal");
        let shm = dir.path().join("history.sqlite-shm");
        (dir, db, wal, shm)
    }

    #[test]
    fn init_connection_sets_pragmas_on_a_raw_conn() {
        let c = SqliteConnection::open_in_memory().unwrap();
        init_connection(&c).unwrap();
        let fk: i64 = c
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        let bt: i64 = c
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bt, 5000);
        let ts: i64 = c.query_row("PRAGMA temp_store", [], |r| r.get(0)).unwrap();
        assert_eq!(ts, 2); // 2 == MEMORY
    }

    #[tokio::test]
    async fn fresh_open_bootstraps_and_stamps_version() {
        let (_d, db, wal, shm) = tmp_paths();
        let (store, outcome) =
            HistoryStore::open_at(db.clone(), wal, shm, Arc::new(NoopWipeNotifier))
                .await
                .unwrap();
        assert_eq!(outcome, OpenOutcome::CreatedFresh);
        assert!(db.exists());
        assert_eq!(store.schema_version().await.unwrap(), Some(SCHEMA_VERSION));
        assert!(store.foreign_keys_enabled().await.unwrap());
    }

    #[tokio::test]
    async fn metadata_read_reports_sql_errors() {
        let (_d, db, wal, shm) = tmp_paths();
        let (store, _) = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap();
        assert_eq!(store.get_meta("missing").await.unwrap(), None);
        store
            .conn()
            .call(|c| c.execute("DROP TABLE app_meta", []))
            .await
            .unwrap();
        assert!(store.get_meta("missing").await.is_err());
    }

    #[tokio::test]
    async fn same_version_reopen_keeps_meta() {
        let (_d, db, wal, shm) = tmp_paths();
        {
            let (store, _) = HistoryStore::open_at(
                db.clone(),
                wal.clone(),
                shm.clone(),
                Arc::new(NoopWipeNotifier),
            )
            .await
            .unwrap();
            store
                .set_meta(KEY_LAST_SESSION_ID, "42".into())
                .await
                .unwrap();
            // Drop closes the bg thread / sqlite handle.
        }
        let (store2, outcome) = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap();
        assert_eq!(outcome, OpenOutcome::OpenedExisting);
        assert_eq!(store2.last_session_id().await.unwrap(), Some(42));
    }

    #[tokio::test]
    async fn version_mismatch_wipes_and_notifies() {
        let (_d, db, wal, shm) = tmp_paths();
        // Seed a DB stamped with a *different* version, plus a stray app_meta row.
        {
            let c = SqliteConnection::open(&db).unwrap();
            init_connection(&c).unwrap();
            c.execute_batch(SCHEMA_SQL).unwrap();
            c.execute(
                "INSERT INTO app_meta (key, value) VALUES (?1, ?2)",
                rusqlite::params![KEY_SCHEMA_VERSION, (SCHEMA_VERSION + 1).to_string()],
            )
            .unwrap();
            c.execute(
                "INSERT INTO app_meta (key, value) VALUES ('stale', 'x')",
                [],
            )
            .unwrap();
        }
        let notifier = Arc::new(CapturingNotifier::default());
        let (store, outcome) = HistoryStore::open_at(db, wal, shm, notifier.clone())
            .await
            .unwrap();
        assert_eq!(
            outcome,
            OpenOutcome::Wiped {
                from: Some(SCHEMA_VERSION + 1)
            }
        );
        // Recreated empty at the new version; stale row gone.
        assert_eq!(store.schema_version().await.unwrap(), Some(SCHEMA_VERSION));
        assert_eq!(store.get_meta("stale").await.unwrap(), None);
        // Notified exactly once with from/to.
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *notifier.last_from.lock().unwrap(),
            Some(Some(SCHEMA_VERSION + 1))
        );
        assert_eq!(*notifier.last_to.lock().unwrap(), Some(SCHEMA_VERSION));
    }

    #[tokio::test]
    async fn unparseable_version_triggers_wipe_with_none_from() {
        let (_d, db, wal, shm) = tmp_paths();
        {
            let c = SqliteConnection::open(&db).unwrap();
            init_connection(&c).unwrap();
            c.execute_batch(SCHEMA_SQL).unwrap();
            c.execute(
                "INSERT INTO app_meta (key, value) VALUES (?1, 'not-an-int')",
                [KEY_SCHEMA_VERSION],
            )
            .unwrap();
        }
        let (_store, outcome) = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap();
        assert_eq!(outcome, OpenOutcome::Wiped { from: None });
    }

    #[tokio::test]
    async fn default_project_applies_only_before_an_explicit_selection() {
        let (_d, db, wal, shm) = tmp_paths();
        let (store, _) = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap();
        assert_eq!(
            store
                .initial_project_id(Some("default".into()))
                .await
                .unwrap()
                .as_deref(),
            Some("default")
        );
        store.set_last_active_project_id(None).await.unwrap();
        assert_eq!(
            store
                .initial_project_id(Some("default".into()))
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn hotkeys_json_roundtrips_and_defaults_when_absent() {
        use crate::domain::ids::HotkeyId;
        use crate::platform::Accelerator;
        let (_d, db, wal, shm) = tmp_paths();
        let (store, _) = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap();
        // Absent → defaults, not a reset.
        let parsed = store.hotkeys().await.unwrap();
        assert!(!parsed.reset);
        assert_eq!(
            parsed.get(HotkeyId::RecordClipboard),
            Some(&Accelerator::default_for(HotkeyId::RecordClipboard))
        );
        // Persist a custom binding for one id; read it back through the envelope.
        let custom = Accelerator::new(crate::platform::Modifiers::CTRL_ALT, "KeyT");
        let bindings: Vec<_> = HotkeyId::ALL
            .iter()
            .map(|id| {
                if *id == HotkeyId::OpenHistory {
                    (*id, Some(custom.clone()))
                } else {
                    (*id, Some(Accelerator::default_for(*id)))
                }
            })
            .collect();
        store.set_hotkeys(&bindings).await.unwrap();
        let parsed = store.hotkeys().await.unwrap();
        assert!(!parsed.reset);
        assert_eq!(parsed.get(HotkeyId::OpenHistory), Some(&custom));
    }

    #[tokio::test]
    async fn last_active_project_roundtrips_and_clears() {
        let (_d, db, wal, shm) = tmp_paths();
        let (store, _) = HistoryStore::open_at(db, wal, shm, Arc::new(NoopWipeNotifier))
            .await
            .unwrap();
        assert_eq!(store.last_active_project_id().await.unwrap(), None);
        store
            .set_last_active_project_id(Some("proj-a".into()))
            .await
            .unwrap();
        assert_eq!(
            store.last_active_project_id().await.unwrap(),
            Some("proj-a".into())
        );
        store.set_last_active_project_id(None).await.unwrap();
        assert_eq!(store.last_active_project_id().await.unwrap(), None);
    }
}
