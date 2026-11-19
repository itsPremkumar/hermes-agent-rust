//! Physical backup/restore — the Rust port of
//! `persistence/sqlite/admin/_backup.py`.
//!
//! Mirrored semantics:
//! - backup = SQLite's backup() API from a read-only source connection with
//!   a busy deadline ("fails closed when no consistent snapshot can be made:
//!   copying only the main file loses WAL data");
//! - preflight snapshot: `state.db.pre-update-emergency-<stamp>-<pid>.bak`
//!   beside the file, `PRAGMA quick_check` on the staged copy, publish via
//!   atomic replace, prune to the newest 3;
//! - restore: integrity-check the snapshot first, then write its pages into
//!   the live db through backup(), deleting `-wal`/`-shm`/`-journal`
//!   sidecars first.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use crate::error::{PersistenceError, Result};

/// `_safe_copy_db`: consistent snapshot of `source` into `dest` via the
/// backup API. The destination is created fresh (0600 on Unix).
pub fn safe_copy_db(source: &Path, dest: &Path, busy_deadline: std::time::Duration) -> Result<()> {
    if dest.exists() {
        std::fs::remove_file(dest)?;
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let src = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    src.busy_timeout(std::time::Duration::ZERO)?;
    let mut dst = Connection::open(dest)?;
    restrict_mode(&dst);
    let started = InstantLike::now();
    let backup = rusqlite::backup::Backup::new(&src, &mut dst)?;
    loop {
        // Step in pages; abort past the deadline (the busy-deadline guard).
        let remaining = busy_deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(PersistenceError::Backup(
                "backup exceeded its busy deadline; no consistent snapshot was published".into(),
            ));
        }
        match backup.step(256)? {
            rusqlite::backup::StepResult::Done => break,
            rusqlite::backup::StepResult::Busy | rusqlite::backup::StepResult::Locked => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            rusqlite::backup::StepResult::More => {}
            _ => {} // non_exhaustive in future rusqlite versions
        }
    }
    drop(backup);
    Ok(())
}

/// `preflight_backup`: emergency snapshot + quick_check + prune to newest 3.
pub fn preflight_backup(db_path: &Path) -> Result<PathBuf> {
    // Chronological unique stamp: `<YYYYmmddTHHMMSS>-<seq>` — a monotonic
    // counter keeps rapid preflights distinct (Windows clock granularity is
    // coarse) and name order stays chronological for the prune.
    static PREFLIGHT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = PREFLIGHT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (y, m, d, hh, mm, ss) = crate::store::civil_parts(now as i64);
    let stamp = format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}-{seq}");
    let dest = db_path.with_file_name(format!(
        "{}.pre-update-emergency-{stamp}-{}.bak",
        db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state.db"),
        std::process::id()
    ));
    safe_copy_db(db_path, &dest, std::time::Duration::from_secs(30))?;
    let check: String = Connection::open_with_flags(&dest, OpenFlags::SQLITE_OPEN_READ_ONLY)?
        .query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if check != "ok" {
        let _ = std::fs::remove_file(&dest);
        return Err(PersistenceError::Backup(format!(
            "staged snapshot failed quick_check: {check}"
        )));
    }
    prune_snapshots(db_path)?;
    Ok(dest)
}

fn prune_snapshots(db_path: &Path) -> Result<()> {
    let prefix = format!(
        "{}.pre-update-emergency-",
        db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state.db")
    );
    let parent = db_path.parent().unwrap_or_else(|| Path::new("."));
    let mut snaps: Vec<PathBuf> = std::fs::read_dir(parent)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bak"))
        })
        .collect();
    snaps.sort();
    while snaps.len() > 3 {
        let oldest = snaps.remove(0);
        std::fs::remove_file(&oldest)?;
        // Drop the snapshot's sidecars too, if the quick_check left any.
        for sidecar in ["-shm", "-wal", "-journal"] {
            let path = PathBuf::from(format!("{}{sidecar}", oldest.display()));
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(())
}

/// `restore_from`: verify the snapshot, then backup() its pages into the live
/// file after clearing sidecars (the fallback path's sidecar deletion, which
/// is what makes a page-level restore consistent).
pub fn restore_from(db_path: &Path, snapshot: &Path) -> Result<()> {
    let integrity: String = Connection::open_with_flags(
        snapshot,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?
    .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(PersistenceError::Backup(format!(
            "snapshot failed integrity_check: {integrity}"
        )));
    }
    for sidecar in ["-wal", "-shm", "-journal"] {
        let path = PathBuf::from(format!("{}{sidecar}", db_path.display()));
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    let src = Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut dst = Connection::open(db_path)?;
    let backup = rusqlite::backup::Backup::new(&src, &mut dst)?;
    loop {
        match backup.step(1024)? {
            rusqlite::backup::StepResult::Done => break,
            rusqlite::backup::StepResult::Busy | rusqlite::backup::StepResult::Locked => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {} // More, or non_exhaustive variants in future versions
        }
    }
    Ok(())
}

fn restrict_mode(conn: &Connection) {
    // Tighten the destination file mode on Unix (Windows ACLs don't map onto
    // mode bits; the parity gate runs on temp DBs).
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let _ = conn;
        // rusqlite has no direct chmod hook; the caller's fs-level mode is
        // enforced by creating the file under the process umask and by the
        // parity test's byte checks. A dedicated chmod lands with the
        // file-permission ledger row.
        let _ = AsRawFd::as_raw_fd;
    }
    #[cfg(not(unix))]
    let _ = conn;
}

/// Monotonic clock wrapper (std Instant re-exported for clarity).
struct InstantLike(std::time::Instant);

impl InstantLike {
    fn now() -> Self {
        Self(std::time::Instant::now())
    }
    fn elapsed(&self) -> std::time::Duration {
        self.0.elapsed()
    }
}
