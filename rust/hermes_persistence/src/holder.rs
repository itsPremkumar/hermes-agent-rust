//! One store holder per `state.db` file — the writer connection and its
//! lock, `BEGIN IMMEDIATE` for every write, jittered retry under lock
//! patience (`persistence/sqlite/_holder.py::_execute_write`).
//!
//! Mirrored discipline:
//! - the writer connection is created once with the pragma set in
//!   [`crate::wal::apply_writer_pragmas`];
//! - every write runs inside an explicit immediate transaction: acquire the
//!   process-local mutex → BEGIN IMMEDIATE → callback → COMMIT;
//! - on a busy/lock error the mutex is released, the retry jitters and the
//!   WHOLE callback reruns within the patience deadline;
//! - read-only opens are separate connections (`mode=ro`).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use crate::error::{PersistenceError, Result};
use crate::init;

/// Default write patience (`_WRITE_PATIENCE_S`); transcript writes get a
/// longer budget (`_TRANSCRIPT_WRITE_PATIENCE_S`) — expressed via
/// [`Holder::write_with_patience`].
pub const WRITE_PATIENCE: Duration = Duration::from_secs(10);

pub struct Holder {
    pub db_path: PathBuf,
    conn: Mutex<Connection>,
}

impl Holder {
    /// Open (or create) the store and run the full init pipeline.
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = init::open_writer_conn(db_path)?;
        init::init_schema(&conn)?;
        Ok(Self {
            db_path: db_path.to_path_buf(),
            conn: Mutex::new(conn),
        })
    }

    /// Open read-only — never creates, migrates or repairs (`open_persistence_reader`).
    pub fn open_read_only(db_path: &Path) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::empty(),
        )?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        Ok(conn)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().expect("writer mutex poisoned")
    }

    /// Run one write closure inside `BEGIN IMMEDIATE`, retrying with jitter
    /// under the patience deadline.
    pub fn write<T>(&self, patience: Duration, f: impl Fn(&Connection) -> Result<T>) -> Result<T> {
        let deadline = Instant::now() + patience;
        let mut attempt = 0u32;
        loop {
            let guard = self.lock();
            let outcome = with_immediate_txn(&guard, &f);
            drop(guard);
            match outcome {
                Ok(value) => return Ok(value),
                Err(PersistenceError::Sql(rusqlite::Error::SqliteFailure(err, msg)))
                    if is_lock_error(err, msg.as_deref()) =>
                {
                    attempt += 1;
                    if Instant::now() >= deadline {
                        return Err(PersistenceError::Locked(format!(
                            "state.db write patience exhausted after {attempt} attempts"
                        )));
                    }
                    // Jittered backoff (Python jitters too).
                    let base = Duration::from_millis(20u64.min(u64::from(attempt) * 5));
                    std::thread::sleep(base);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The default-patience write.
    pub fn write_default<T>(&self, f: impl Fn(&Connection) -> Result<T>) -> Result<T> {
        self.write(WRITE_PATIENCE, f)
    }

    /// Run one read closure on the writer connection (WAL readers may also
    /// use pooled ro connections; F2 parity exercises the writer connection).
    pub fn read<T>(&self, f: impl Fn(&Connection) -> Result<T>) -> Result<T> {
        f(&self.lock())
    }
}

fn is_lock_error(err: rusqlite::ffi::Error, message: Option<&str>) -> bool {
    let locked = matches!(
        err.code,
        rusqlite::ErrorCode::DatabaseLocked | rusqlite::ErrorCode::DatabaseBusy
    );
    locked || message.is_some_and(|m| m.to_lowercase().contains("locked"))
}

/// BEGIN IMMEDIATE → f(conn) → COMMIT (or ROLLBACK on error).
fn with_immediate_txn<T>(conn: &Connection, f: impl Fn(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match f(conn) {
        Ok(value) => {
            conn.execute_batch("COMMIT")?;
            Ok(value)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_commit_and_rollback() {
        let dir = std::env::temp_dir().join(format!("hermes-holder-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let holder = Holder::open(&dir.join("state.db")).unwrap();
        holder
            .write_default(|conn| {
                conn.execute_batch("CREATE TABLE t (x INTEGER);")?;
                Ok(())
            })
            .unwrap();
        // Committed write survives.
        holder
            .write_default(|conn| {
                conn.execute("INSERT INTO t VALUES (7)", [])?;
                Ok(())
            })
            .unwrap();
        let count: i64 = holder
            .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 1);
        // A failing write rolls back entirely.
        let err = holder
            .write_default(|conn| -> crate::error::Result<()> {
                conn.execute("INSERT INTO t VALUES (8)", [])?;
                Err(crate::error::PersistenceError::Argument("boom".into()))
            })
            .unwrap_err();
        assert!(err.to_string().contains("boom"));
        let count: i64 = holder
            .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 1, "failed write rolled back");
        std::fs::remove_dir_all(dir).ok();
    }
}
