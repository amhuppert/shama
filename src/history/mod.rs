//! SQLite history persistence (spec § 7).
//!
//! L0 owns the embedded schema and the row/enum models. L2 adds the
//! `tokio-rusqlite` store ([`store`]) and the typed query/write helpers
//! ([`queries`]).

pub mod hotkeys;
pub mod models;
pub mod queries;
pub mod store;

/// The embedded DDL applied to a fresh database (spec § 7). Connection-init
/// pragmas are issued per-connection by the L2 store, not embedded here.
pub const SCHEMA_SQL: &str = include_str!("schema.sql");

/// The schema version embedded in the binary. A mismatch with the stored
/// `app_meta.schema_version` triggers wipe-and-recreate (spec § 7).
pub const SCHEMA_VERSION: i64 = 1;

pub use models::{
    AttemptSource, AttemptStatus, Correction, CorrectionAttempt, CorrectionSource, Session,
    SessionMode, SessionStatus,
};
pub use queries::{HistoryRow, NewCorrection, NewCorrectionAttempt, NewSession, SessionDetail};
pub use store::{HistoryStore, NoopWipeNotifier, OpenOutcome, WipeNotifier};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_sql_is_embedded_and_has_all_tables() {
        for table in [
            "CREATE TABLE projects",
            "CREATE TABLE sessions",
            "CREATE TABLE correction_attempts",
            "CREATE TABLE corrections",
            "CREATE TABLE app_meta",
        ] {
            assert!(SCHEMA_SQL.contains(table), "missing: {table}");
        }
        // CHECK constraints present.
        assert!(SCHEMA_SQL
            .contains("status IN ('ok', 'cleanup_fallback', 'transcribe_failed', 'cancelled')"));
        assert!(SCHEMA_SQL.contains("mode IN ('clipboard', 'shell', 'serve')"));
        // Pragmas documented as a comment (run per-connection, not in DDL).
        assert!(SCHEMA_SQL.contains("PRAGMA journal_mode = WAL"));
        assert!(SCHEMA_SQL.contains("PRAGMA foreign_keys = ON"));
    }

    #[test]
    fn schema_is_valid_sqlite_ddl() {
        // Apply the schema to an in-memory db to prove it parses & executes.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_SQL)
            .expect("schema.sql must be valid DDL");
        // Spot-check a table and an index exist.
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='sessions'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        let idx: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND name='idx_corrections_attempt'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1);
    }

    #[test]
    fn schema_version_is_one() {
        assert_eq!(SCHEMA_VERSION, 1);
    }
}
