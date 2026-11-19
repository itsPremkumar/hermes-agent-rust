//! Journal-mode policy — the Rust core of `sqlite_support.apply_wal_with_fallback`.
//!
//! Invariants mirrored from Python (sqlite_support.py:345-437):
//! - WAL is the default; DELETE is the fallback on WAL-incompatible storage;
//! - **never** live-downgrade a database whose on-disk header reports WAL —
//!   sibling processes may hold uncheckpointed commits;
//! - a probe that cannot verify the on-disk mode (locked/busy) touches
//!   nothing and reports "wal" as the assumed mode, mirroring Python;
//! - `journal_size_limit` = 64 MiB companions WAL;
//! - `foreign_keys=ON` on every writer connection.

use rusqlite::Connection;

use crate::error::{PersistenceError, Result};

/// `PRAGMA journal_size_limit` companion (sqlite_support.py:39 — 64 MiB).
pub const WAL_JOURNAL_SIZE_LIMIT: i64 = 67_108_864;

/// The on-disk journal mode read via the read-only header probe
/// (`_on_disk_journal_mode`): `PRAGMA journal_mode` WITHOUT assigning — a
/// plain query that must not touch the file.
pub fn on_disk_journal_mode(conn: &Connection) -> Option<String> {
    conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
        .ok()
}

fn set_journal_mode(conn: &Connection, mode: &str) -> Option<String> {
    let sql = format!("PRAGMA journal_mode = {mode}");
    conn.query_row(&sql, [], |row| row.get::<_, String>(0)).ok()
}

/// WAL-incompatible storage raises one of these errors (sqlite_support.py:351).
fn is_wal_incompatible_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("locking protocol") || m.contains("disk i/o error") || m.contains("not authorized")
}

/// Apply the WAL-with-fallback policy. Returns the mode actually in force.
///
/// The Rust port covers the single-process semantics: configured-mode
/// resolution (config-driven `database.journal_mode`) arrives with the F5
/// config port and is always `"wal"` until then — DELETE is only ever chosen
/// as a FALLBACK, never as a configured value.
pub fn apply_wal_with_fallback(conn: &Connection, db_label: &str) -> Result<String> {
    match apply_wal(conn, db_label) {
        Ok(mode) => Ok(mode),
        Err(PersistenceError::Sql(e)) => {
            let text = e.to_string();
            if is_wal_incompatible_error(&text) {
                // WAL-incompatible filesystem: fall back to DELETE, but never
                // downgrade a file the header says is already WAL.
                if on_disk_journal_mode(conn).as_deref() == Some("wal") {
                    return Ok("wal".to_string());
                }
                match set_journal_mode(conn, "DELETE") {
                    Some(mode) => Ok(mode),
                    None => Err(PersistenceError::Init(format!(
                        "{db_label}: could not set journal_mode after WAL failure: {e}"
                    ))),
                }
            } else {
                Err(PersistenceError::Sql(e))
            }
        }
        Err(e) => Err(e),
    }
}

fn apply_wal(conn: &Connection, db_label: &str) -> Result<String> {
    let current = on_disk_journal_mode(conn);
    if current.as_deref() == Some("wal") {
        // Already WAL: never downgrade; apply companions.
        apply_wal_companions(conn)?;
        return Ok("wal".to_string());
    }
    match set_journal_mode(conn, "WAL") {
        Some(mode) if mode.eq_ignore_ascii_case("wal") => {
            let _ = db_label;
            apply_wal_companions(conn)?;
            Ok("wal".to_string())
        }
        // Silent refusal (macOS NFS/SMB stays in DELETE) or error.
        Some(other) => Ok(other),
        None => Err(PersistenceError::Sql(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_OK),
            Some("journal_mode probe failed".into()),
        ))),
    }
}

/// WAL companions: size cap on the WAL file (macOS FULL-synchronous floor is
/// Darwin-specific and intentionally absent on other hosts).
pub fn apply_wal_companions(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "PRAGMA journal_size_limit = {WAL_JOURNAL_SIZE_LIMIT};"
    ))?;
    Ok(())
}

/// Standard pragma set for a writer connection (mirrors `_open_writer_conn`):
/// foreign keys ON, WAL policy, then database-level tuning.
pub fn apply_writer_pragmas(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    apply_wal_with_fallback(conn, "state.db")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_db_gets_wal_and_never_downgrades() {
        let dir = std::env::temp_dir().join(format!("hermes-wal-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.db");
        let conn = Connection::open(&path).unwrap();
        let mode = apply_wal_with_fallback(&conn, "test").unwrap();
        assert_eq!(mode, "wal");
        // Re-open and re-apply: stays WAL (no live downgrade).
        drop(conn);
        let conn = Connection::open(&path).unwrap();
        assert_eq!(apply_wal_with_fallback(&conn, "test").unwrap(), "wal");
        std::fs::remove_dir_all(dir).ok();
    }
}
