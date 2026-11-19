//! Read-only queries against Hermes' canonical tables.

use serde::Serialize;

use crate::db::Db;
use crate::error::Result;

#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    pub id: String,
    pub source: String,
    pub title: Option<String>,
    pub started_at: f64,
    pub message_count: i64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageRow {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: Option<String>,
    pub tool_name: Option<String>,
    pub timestamp: f64,
}

pub fn list_sessions(db: &Db, limit: usize) -> Result<Vec<SessionRow>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = db.conn().prepare(
        "SELECT id, source, title, started_at, message_count, model \
         FROM sessions ORDER BY started_at DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit], |row| {
        Ok(SessionRow {
            id: row.get(0)?,
            source: row.get(1)?,
            title: row.get(2)?,
            started_at: row.get(3)?,
            message_count: row.get(4)?,
            model: row.get(5)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn recent_messages(db: &Db, session_id: &str, limit: usize) -> Result<Vec<MessageRow>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = db.conn().prepare(
        "SELECT id, session_id, role, content, tool_name, timestamp \
         FROM messages WHERE session_id=?1 ORDER BY timestamp DESC, id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![session_id, limit], |row| {
        Ok(MessageRow {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            tool_name: row.get(4)?,
            timestamp: row.get(5)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub id: i64,
    pub session_id: String,
    pub snippet: String,
}

/// FTS5 search over `messages_fts`, using the parity-verified query sanitizer.
/// A syntax/tokenizer error returns no hits (fail-open) rather than failing the
/// caller, matching Python's `_match_rows`.
pub fn search_messages(db: &Db, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let sanitized = hermes_core::sanitize_fts5_query(query);
    if sanitized.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let sql = "SELECT m.id, m.session_id, \
               snippet(messages_fts, -1, '>>>', '<<<', '...', 40) AS snippet \
               FROM messages_fts \
               JOIN messages m ON m.id = messages_fts.rowid \
               WHERE messages_fts MATCH ?1 \
               ORDER BY m.timestamp DESC, rank LIMIT ?2";
    let mut stmt = match db.conn().prepare(sql) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };
    let rows = match stmt.query_map(rusqlite::params![sanitized, limit], |row| {
        Ok(SearchHit {
            id: row.get(0)?,
            session_id: row.get(1)?,
            snippet: row.get(2)?,
        })
    }) {
        Ok(r) => r,
        Err(_) => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(hit) => out.push(hit),
            Err(_) => return Ok(Vec::new()),
        }
    }
    Ok(out)
}
