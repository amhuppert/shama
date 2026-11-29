//! Integration tests for the SQLite history store (spec § 16.2).
//!
//! These are cross-module tests (they touch the real filesystem and the full
//! [`HistoryStore::open_at`] startup sequence), so per `ARCHITECTURE.md` they
//! live in `tests/` rather than as colocated unit tests. The four mandated
//! cases from spec § 16.2 are covered:
//!
//! 1. initial bootstrap (+ FK on active connection + delete-session cascade);
//! 2. same-version reopen (seeded rows survive);
//! 3. version-mismatch wipe (files deleted not renamed; new schema; untouched
//!    siblings; user notified);
//! 4. wipe-failure handling (startup-error path, no partial deletion).
//!
//! Plus an explicit latest-revision-query check (spec § 16.2 last paragraph).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use shama::history::store::{HistoryStore, OpenOutcome, WipeNotifier};
use shama::history::{
    AttemptSource, AttemptStatus, NewCorrection, NewCorrectionAttempt, NewSession, SessionMode,
    SessionStatus, SCHEMA_SQL, SCHEMA_VERSION,
};

/// Test notifier that records every wipe notification.
#[derive(Default)]
struct RecordingNotifier {
    calls: AtomicUsize,
    events: Mutex<Vec<(Option<i64>, i64)>>,
}
impl WipeNotifier for RecordingNotifier {
    fn notify_history_reset(&self, from: Option<i64>, to: i64) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.events.lock().unwrap().push((from, to));
    }
}

struct Paths {
    _dir: tempfile::TempDir,
    db: PathBuf,
    wal: PathBuf,
    shm: PathBuf,
}

fn paths() -> Paths {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("history.sqlite");
    let wal = dir.path().join("history.sqlite-wal");
    let shm = dir.path().join("history.sqlite-shm");
    Paths {
        _dir: dir,
        db,
        wal,
        shm,
    }
}

fn ok_session(created_at: i64, clean: &str) -> NewSession {
    NewSession {
        created_at,
        project_id: None,
        status: SessionStatus::Ok,
        raw_text: Some(format!("raw {clean}")),
        clean_text: Some(clean.to_string()),
        duration_ms: 1234,
        transcription_model: "gpt-4o-transcribe".into(),
        cleanup_model: Some("claude-sonnet-4-5".into()),
        mode: SessionMode::Clipboard,
        cleanup_fallback: false,
        config_snapshot_json: None,
        prompt_inputs_json: None,
        error_message: None,
    }
}

fn ok_revision(session_id: i64, created_at: i64, text: &str) -> NewCorrection {
    NewCorrection {
        session_id,
        correction_attempt_id: 0, // assigned inside the write tx
        created_at,
        instructions: "tweak".into(),
        instructions_source: shama::history::CorrectionSource::Typed,
        revised_clean_text: text.into(),
        cleanup_model: Some("claude-sonnet-4-5".into()),
    }
}

// ---- § 16.2 case 1: initial bootstrap ------------------------------------

#[tokio::test]
async fn case1_initial_bootstrap_sets_version_fk_and_cascades() {
    let p = paths();
    let (store, outcome) = HistoryStore::open_at(
        p.db.clone(),
        p.wal.clone(),
        p.shm.clone(),
        Arc::new(RecordingNotifier::default()),
    )
    .await
    .unwrap();

    assert_eq!(outcome, OpenOutcome::CreatedFresh);
    assert!(p.db.exists(), "history.sqlite must be created");
    assert_eq!(store.schema_version().await.unwrap(), Some(SCHEMA_VERSION));
    // FK enforcement on the *active* connection (spec § 16.2 case 1).
    assert!(store.foreign_keys_enabled().await.unwrap());

    // Delete-session cascade behavior.
    let sid = store.insert_session(ok_session(1, "hello")).await.unwrap();
    let (att, corr) = store
        .insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: sid,
                started_at: 2,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("tweak".into()),
                error_message: None,
            },
            Some(ok_revision(sid, 2, "revised")),
        )
        .await
        .unwrap();
    assert!(att > 0 && corr.is_some());

    assert_eq!(store.delete_session(sid).await.unwrap(), 1);
    assert!(store.session_detail(sid).await.unwrap().is_none());
    assert!(store
        .list_correction_attempts(sid)
        .await
        .unwrap()
        .is_empty());
}

// ---- § 16.2 case 2: same-version reopen ----------------------------------

#[tokio::test]
async fn case2_same_version_reopen_preserves_rows() {
    let p = paths();
    let sid;
    {
        let (store, outcome) = HistoryStore::open_at(
            p.db.clone(),
            p.wal.clone(),
            p.shm.clone(),
            Arc::new(RecordingNotifier::default()),
        )
        .await
        .unwrap();
        assert_eq!(outcome, OpenOutcome::CreatedFresh);
        sid = store.insert_session(ok_session(10, "seed")).await.unwrap();
        store
            .insert_correction_attempt(
                NewCorrectionAttempt {
                    session_id: sid,
                    started_at: 11,
                    status: AttemptStatus::Ok,
                    instructions_source: AttemptSource::Typed,
                    instructions: Some("tweak".into()),
                    error_message: None,
                },
                Some(ok_revision(sid, 11, "seed-rev")),
            )
            .await
            .unwrap();
        // store dropped here → background thread/handle closed
    }

    let (store2, outcome) = HistoryStore::open_at(
        p.db.clone(),
        p.wal.clone(),
        p.shm.clone(),
        Arc::new(RecordingNotifier::default()),
    )
    .await
    .unwrap();
    assert_eq!(outcome, OpenOutcome::OpenedExisting);

    let detail = store2.session_detail(sid).await.unwrap().unwrap();
    assert_eq!(detail.session.clean_text.as_deref(), Some("seed"));
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].revised_clean_text, "seed-rev");
    assert_eq!(store2.last_session_id().await.unwrap(), Some(sid));
}

// ---- § 16.2 case 3: version-mismatch wipe --------------------------------

#[tokio::test]
async fn case3_version_mismatch_wipes_files_and_notifies_but_keeps_siblings() {
    let p = paths();

    // Sibling files that must SURVIVE the wipe (registry.toml + a fake keychain
    // marker) live in the same dir; spec § 7 wipe-scope keeps them untouched.
    let registry = p.db.with_file_name("registry.toml");
    std::fs::write(&registry, "registry contents").unwrap();
    let keychain_marker = p.db.with_file_name("keychain.marker");
    std::fs::write(&keychain_marker, "openai-key").unwrap();

    // Seed a DB stamped at the WRONG version (N-1) with rows in every table.
    {
        let c = rusqlite::Connection::open(&p.db).unwrap();
        shama::history::store::init_connection(&c).unwrap();
        c.execute_batch(SCHEMA_SQL).unwrap();
        c.execute(
            "INSERT INTO app_meta (key, value) VALUES ('schema_version', ?1)",
            [(SCHEMA_VERSION - 1).to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO projects (id, name, voice_json_path, last_seen_mtime) \
             VALUES ('p', 'P', '/p/voice.json', 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO sessions (created_at, status, transcription_model, mode) \
             VALUES (1, 'ok', 'gpt-4o-transcribe', 'clipboard')",
            [],
        )
        .unwrap();
        let sid = c.last_insert_rowid();
        c.execute(
            "INSERT INTO correction_attempts (session_id, started_at, status, instructions_source) \
             VALUES (?1, 2, 'ok', 'typed')",
            [sid],
        )
        .unwrap();
        let aid = c.last_insert_rowid();
        c.execute(
            "INSERT INTO corrections (session_id, correction_attempt_id, created_at, instructions, \
               instructions_source, revised_clean_text) VALUES (?1, ?2, 2, 'x', 'typed', 'y')",
            [sid, aid],
        )
        .unwrap();
        // Force WAL/SHM siblings to exist on disk (a checkpoint-free write).
        c.execute("INSERT INTO app_meta (key, value) VALUES ('k', 'v')", [])
            .unwrap();
    }
    // Keep the original db file open so Unix cannot recycle its inode before we
    // inspect the replacement. Some filesystems immediately reuse the inode of
    // a closed, unlinked file, making a metadata-only comparison unreliable.
    #[cfg(unix)]
    let original_db = std::fs::File::open(&p.db).unwrap();
    #[cfg(unix)]
    let original_inode = {
        use std::os::unix::fs::MetadataExt;
        original_db.metadata().unwrap().ino()
    };

    let notifier = Arc::new(RecordingNotifier::default());
    let (store, outcome) =
        HistoryStore::open_at(p.db.clone(), p.wal.clone(), p.shm.clone(), notifier.clone())
            .await
            .unwrap();

    // Wiped, with the old version reported.
    assert_eq!(
        outcome,
        OpenOutcome::Wiped {
            from: Some(SCHEMA_VERSION - 1)
        }
    );

    // No "rename aside" — there must be no leftover *.bak / renamed db, and the
    // new db file must be a DIFFERENT inode than the deleted one.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let new_inode = std::fs::metadata(&p.db).unwrap().ino();
        assert_eq!(
            original_db.metadata().unwrap().nlink(),
            0,
            "the original db must be unlinked"
        );
        assert_ne!(
            new_inode, original_inode,
            "db must be deleted+recreated, not reused/renamed"
        );
    }
    let stray: Vec<_> = std::fs::read_dir(p.db.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".bak") || n.contains("history.sqlite.old"))
        .collect();
    assert!(
        stray.is_empty(),
        "no renamed-aside db expected, found {stray:?}"
    );

    // New empty DB at the new version: tables exist but the seeded rows are gone.
    assert_eq!(store.schema_version().await.unwrap(), Some(SCHEMA_VERSION));
    assert!(store.list_history(None, 100, 0).await.unwrap().is_empty());
    assert_eq!(store.get_meta("k").await.unwrap(), None);

    // Siblings untouched (registry.toml + keychain marker survive — spec § 7).
    assert_eq!(
        std::fs::read_to_string(&registry).unwrap(),
        "registry contents"
    );
    assert_eq!(
        std::fs::read_to_string(&keychain_marker).unwrap(),
        "openai-key"
    );

    // User-facing notification produced exactly once (spec § 16.2 case 3).
    assert_eq!(notifier.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        notifier.events.lock().unwrap().as_slice(),
        &[(Some(SCHEMA_VERSION - 1), SCHEMA_VERSION)]
    );
}

// ---- § 16.2 case 4: wipe-failure handling --------------------------------

/// On a filesystem error during the wipe, the startup-error path is taken and
/// no partial deletion/recreation happens (spec § 7 step 4.5, § 16.2 case 4).
///
/// We simulate the error by making the containing directory read-only so
/// `remove_file` fails with `PermissionDenied`. Skipped when running as root
/// (root bypasses the directory mode bits).
#[cfg(unix)]
#[tokio::test]
async fn case4_wipe_failure_takes_startup_error_path_without_partial_delete() {
    use std::os::unix::fs::PermissionsExt;

    // Running as root ignores dir permission bits; the simulated failure would
    // not trigger, so skip rather than report a false pass.
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } == 0 {
        eprintln!("skipping case4: running as root, dir perms are bypassed");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("history.sqlite");
    let wal = dir.path().join("history.sqlite-wal");
    let shm = dir.path().join("history.sqlite-shm");

    // Seed a wrong-version DB so open_at decides to wipe.
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        shama::history::store::init_connection(&c).unwrap();
        c.execute_batch(SCHEMA_SQL).unwrap();
        c.execute(
            "INSERT INTO app_meta (key, value) VALUES ('schema_version', ?1)",
            [(SCHEMA_VERSION + 1).to_string()],
        )
        .unwrap();
    }

    // Make the directory read+execute but NOT writable, so file deletion fails.
    let dir_path = dir.path().to_path_buf();
    std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o555)).unwrap();

    let result =
        HistoryStore::open_at(db.clone(), wal, shm, Arc::new(RecordingNotifier::default())).await;

    // Restore writability so the tempdir can clean up regardless of assertions.
    std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Startup-error path: open_at returns Err, not a partially-wiped store.
    let err = result.expect_err("wipe failure must surface as a startup error");
    assert!(
        matches!(err, shama::error::AppError::Sqlite(_)),
        "expected AppError::Sqlite, got {err:?}"
    );

    // No partial deletion: the original (wrong-version) db still exists and is
    // still stamped at the old version (nothing was recreated).
    assert!(
        db.exists(),
        "db must NOT be partially deleted on wipe failure"
    );
    let c = rusqlite::Connection::open(&db).unwrap();
    let v: String = c
        .query_row(
            "SELECT value FROM app_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(v, (SCHEMA_VERSION + 1).to_string());
}

// ---- § 16.2 latest-revision query check ----------------------------------

#[tokio::test]
async fn latest_revision_query_returns_newest_then_falls_back_to_clean_text() {
    let p = paths();
    let (store, _) = HistoryStore::open_at(
        p.db.clone(),
        p.wal.clone(),
        p.shm.clone(),
        Arc::new(RecordingNotifier::default()),
    )
    .await
    .unwrap();

    // Session with no revisions → latest is its own clean_text.
    let no_rev = store
        .insert_session(ok_session(1, "only-clean"))
        .await
        .unwrap();
    assert_eq!(
        store.latest_clean_text(no_rev).await.unwrap(),
        Some(Some("only-clean".into()))
    );

    // Session with two revisions → latest by (created_at, id) wins.
    let sid = store.insert_session(ok_session(2, "base")).await.unwrap();
    store
        .insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: sid,
                started_at: 3,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("tweak".into()),
                error_message: None,
            },
            Some(ok_revision(sid, 3, "rev-old")),
        )
        .await
        .unwrap();
    store
        .insert_correction_attempt(
            NewCorrectionAttempt {
                session_id: sid,
                started_at: 4,
                status: AttemptStatus::Ok,
                instructions_source: AttemptSource::Typed,
                instructions: Some("tweak".into()),
                error_message: None,
            },
            Some(ok_revision(sid, 4, "rev-new")),
        )
        .await
        .unwrap();

    assert_eq!(
        store.latest_clean_text(sid).await.unwrap(),
        Some(Some("rev-new".into()))
    );
    // The history list COALESCEs to the latest revision for this row, while a
    // revision-free row shows its own clean_text.
    let rows = store.list_history(None, 100, 0).await.unwrap();
    let by_id = |id: i64| rows.iter().find(|r| r.session.id == id).unwrap();
    assert_eq!(by_id(sid).latest_clean_text.as_deref(), Some("rev-new"));
    assert_eq!(
        by_id(no_rev).latest_clean_text.as_deref(),
        Some("only-clean")
    );
}

// ---- DB errors must propagate, not read as "session not found" ------------

#[tokio::test]
async fn unreadable_version_preserves_history() {
    use std::io::{Seek, SeekFrom, Write};

    let p = paths();
    let page_offset = {
        let db = rusqlite::Connection::open(&p.db).unwrap();
        db.execute_batch(SCHEMA_SQL).unwrap();
        db.execute(
            "INSERT INTO app_meta (key, value) VALUES ('schema_version', ?1)",
            [SCHEMA_VERSION.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions (created_at, status, transcription_model, mode)
             VALUES (1, 'ok', 'test', 'clipboard')",
            [],
        )
        .unwrap();
        let page: u64 = db
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name = 'app_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let page_size: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
        (page - 1) * page_size
    };
    // Damage only the app_meta table page. The session is still readable.
    {
        let mut file = std::fs::OpenOptions::new().write(true).open(&p.db).unwrap();
        file.seek(SeekFrom::Start(page_offset)).unwrap();
        file.write_all(&[0]).unwrap();
    }
    let notifier = Arc::new(RecordingNotifier::default());
    let result = HistoryStore::open_at(p.db.clone(), p.wal, p.shm, notifier.clone()).await;
    assert!(result.is_err(), "a failed version read must stop startup");
    assert_eq!(notifier.calls.load(Ordering::SeqCst), 0);
    let db = rusqlite::Connection::open(&p.db).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn corrupt_enum_column_is_an_error_not_session_not_found() {
    let p = paths();
    let (store, _) = HistoryStore::open_at(
        p.db.clone(),
        p.wal.clone(),
        p.shm.clone(),
        Arc::new(RecordingNotifier::default()),
    )
    .await
    .unwrap();

    let sid = store.insert_session(ok_session(1, "clean")).await.unwrap();

    // A genuinely absent session is still `Ok(None)` — that is the contract.
    assert!(store.get_session(sid + 999).await.unwrap().is_none());
    assert!(store.latest_clean_text(sid + 999).await.unwrap().is_none());

    // Corrupt the status enum string and put a BLOB where text belongs (as a
    // future schema version or disk corruption could), bypassing the CHECK
    // constraint.
    store
        .conn()
        .call(move |c| {
            c.execute_batch("PRAGMA ignore_check_constraints = ON;")?;
            c.execute(
                "UPDATE sessions SET status = 'mystery', clean_text = x'00ff' WHERE id = ?1",
                [sid],
            )?;
            c.execute_batch("PRAGMA ignore_check_constraints = OFF;")?;
            Ok::<_, tokio_rusqlite::Error>(())
        })
        .await
        .unwrap();

    // The corrupt row must surface as an error, not be swallowed into
    // `Ok(None)` ("session not found").
    assert!(store.get_session(sid).await.is_err());
    assert!(store.latest_clean_text(sid).await.is_err());
}
