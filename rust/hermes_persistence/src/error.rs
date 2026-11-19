//! Typed persistence errors.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid argument: {0}")]
    Argument(String),
    #[error("table not allowed: {0}")]
    TableNotAllowed(String),
    #[error("database is locked (patience exhausted): {0}")]
    Locked(String),
    #[error("store init failed: {0}")]
    Init(String),
    #[error("backup failed: {0}")]
    Backup(String),
    /// Python `WalUnsupportedError`: WAL cannot be guaranteed on this file.
    #[error("WAL unsupported: {0}")]
    WalUnsupported(String),
}

pub type Result<T> = std::result::Result<T, PersistenceError>;
