//! `hermes_persistence` — Rust data layer for Hermes.
//!
//! F2 of the full-replacement program: the canonical schema (SQL constants
//! generated verbatim from `persistence/sqlite/_schema_ddl.py`), the init
//! pipeline with declarative reconciliation and the version-gated data
//! migrations, the WAL/locking discipline, the session/message write verbs,
//! and physical backup/restore. Real user `state.db` files are only ever
//! opened READ-OLD-ONLY by the parity tooling; all write paths are exercised
//! on temp/copy databases.

#![forbid(unsafe_code)]
#![deny(warnings)]

pub mod backup;
pub mod bridge;
pub mod db;
pub mod error;
pub mod holder;
pub mod init;
pub mod portability;
pub mod readers;
pub mod retention;
pub mod schema_sql;
pub mod store;
pub mod transcript_repair;
pub mod wal;

pub use db::Db;
pub use error::{PersistenceError, Result};
pub use holder::Holder;
pub use readers::{
    MessageRow, SearchHit, SessionRow, list_sessions, recent_messages, search_messages,
};
pub use schema_sql::{FTS_STORAGE_VERSION, SCHEMA_VERSION};
pub use store::{StoredMessage, append_message, create_session, decode_content, encode_content};
pub use transcript_repair::{
    CANONICAL_ROW, DB_PERSISTED_MARKER, DB_ROW_SNAPSHOT, LIVE_MISSING_METADATA, METADATA_ONLY,
    RepairFacts, RepairVerdict, SYNC_FIELDS, ToolHistoryFacts, repair_flushed_marker,
    sync_flushed_message_markers, text_of, tool_history_for_request,
};
