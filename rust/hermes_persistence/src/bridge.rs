//! The test/parity bridge surface: schema dump + write verbs as JSON-in /
//! JSON-out functions. Used by `hermes_rs` (PyO3) for the differential
//! persistence parity suite; all write paths run on temp/copy databases.

use std::path::Path;

use rusqlite::Connection;

use crate::error::Result;
use crate::{backup, holder::Holder, store};

/// Full declared-shape dump: tables (with reconstructed column type
/// expressions), views, indexes, triggers, versions — the parity comparison
/// surface.
pub fn dump_schema(conn: &Connection) -> Result<serde_json::Value> {
    let objects = |kind: &str| -> Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT name, sql FROM sqlite_master WHERE type = '{kind}' AND name NOT LIKE 'sqlite_%' ORDER BY name"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    };
    let mut tables = serde_json::Map::new();
    for (name, _sql) in objects("table")? {
        let sql = format!("PRAGMA table_info(\"{}\")", name.replace('"', "\"\""));
        let mut stmt = conn.prepare(&sql)?;
        let cols = stmt.query_map([], |row| {
            let name: String = row.get(1)?;
            let col_type: String = row.get(2)?;
            let notnull: i64 = row.get(3)?;
            let default: Option<String> = row.get(4)?;
            let pk: i64 = row.get(5)?;
            let mut parts: Vec<String> = Vec::new();
            if !col_type.is_empty() {
                parts.push(col_type);
            }
            if notnull != 0 && pk == 0 {
                parts.push("NOT NULL".into());
            }
            if let Some(d) = default {
                parts.push(format!("DEFAULT {d}"));
            }
            Ok((name, parts.join(" ")))
        })?;
        let mut map = serde_json::Map::new();
        for row in cols {
            let (col, ty) = row?;
            map.insert(col, serde_json::Value::String(ty));
        }
        tables.insert(name, serde_json::Value::Object(map));
    }
    let to_map = |rows: Vec<(String, String)>| -> serde_json::Value {
        let mut m = serde_json::Map::new();
        for (k, v) in rows {
            m.insert(k, serde_json::Value::String(v));
        }
        serde_json::Value::Object(m)
    };
    let version: i64 = conn
        .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap_or(0);
    let fts_version: i64 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM state_meta WHERE key = 'fts_storage_version'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    Ok(serde_json::json!({
        "tables": serde_json::Value::Object(tables),
        "views": to_map(objects("view")?),
        "indexes": to_map(objects("index")?),
        "triggers": to_map(objects("trigger")?),
        "schema_version": version,
        "fts_storage_version": fts_version,
    }))
}

/// Open (creating + initializing) a store, then dump its schema.
pub fn open_and_dump(path: &Path) -> Result<serde_json::Value> {
    let holder = Holder::open(path)?;
    holder.read(dump_schema)
}

/// Run raw SQL (no init) — for pre-seeding version stamps in migration tests.
pub fn raw_sql(path: &Path, script: &str) -> Result<()> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(script)?;
    Ok(())
}

/// Read-only SQL query returning rows as JSON arrays of objects.
pub fn read_sql(path: &Path, sql: &str) -> Result<serde_json::Value> {
    let conn = Holder::open_read_only(path)?;
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let rows = stmt.query_map([], |row| {
        let mut obj = serde_json::Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                rusqlite::types::ValueRef::Null => serde_json::Value::Null,
                rusqlite::types::ValueRef::Integer(v) => serde_json::json!(v),
                rusqlite::types::ValueRef::Real(v) => serde_json::json!(v),
                rusqlite::types::ValueRef::Text(t) => {
                    serde_json::Value::String(String::from_utf8_lossy(t).into_owned())
                }
                rusqlite::types::ValueRef::Blob(b) => {
                    serde_json::Value::String(format!("blob:{}", b.len()))
                }
            };
            obj.insert(name.clone(), value);
        }
        Ok(serde_json::Value::Object(obj))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(serde_json::Value::Array(out))
}

/// Write verbs on one connection per call (temp-DB parity shape).
pub fn create_session(path: &Path, session_json: &str) -> Result<()> {
    let session = json_to_session(session_json)?;
    let holder = Holder::open(path)?;
    holder.write_default(|conn| store::create_session(conn, &session))
}

fn json_to_session(v: &str) -> Result<store::NewSession> {
    let value: serde_json::Value = serde_json::from_str(v)?;
    Ok(store::NewSession {
        id: value
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        source: value
            .get("source")
            .and_then(|x| x.as_str())
            .unwrap_or("local")
            .to_string(),
        created_source: opt_str(&value, "created_source"),
        user_id: opt_str(&value, "user_id"),
        session_key: opt_str(&value, "session_key"),
        chat_id: opt_str(&value, "chat_id"),
        chat_type: opt_str(&value, "chat_type"),
        thread_id: opt_str(&value, "thread_id"),
        model: opt_str(&value, "model"),
        model_config: value.get("model_config").cloned(),
        system_prompt: opt_str(&value, "system_prompt"),
        parent_session_id: opt_str(&value, "parent_session_id"),
        cwd: opt_str(&value, "cwd"),
        profile_name: opt_str(&value, "profile_name"),
        transport_profile: opt_str(&value, "transport_profile"),
        git_repo_root: opt_str(&value, "git_repo_root"),
        origin_json: value.get("origin_json").map(|v| v.to_string()),
        display_name: opt_str(&value, "display_name"),
        started_at: value.get("started_at").and_then(|x| x.as_f64()),
    })
}

fn opt_str(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key).and_then(|x| x.as_str()).map(str::to_string)
}

pub fn append_message(path: &Path, message_json: &str) -> Result<i64> {
    let value: serde_json::Value = serde_json::from_str(message_json)?;
    let msg = store::MessageAppend {
        content_raw: None,
        session_id: value
            .get("session_id")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        role: value
            .get("role")
            .and_then(|x| x.as_str())
            .unwrap_or("user")
            .to_string(),
        content: value.get("content").cloned(),
        tool_call_id: opt_str(&value, "tool_call_id"),
        tool_calls: value.get("tool_calls").filter(|v| !v.is_null()).cloned(),
        tool_name: opt_str(&value, "tool_name"),
        effect_disposition: opt_str(&value, "effect_disposition"),
        timestamp: value.get("timestamp").and_then(|x| x.as_f64()),
        token_count: value.get("token_count").and_then(|x| x.as_i64()),
        finish_reason: opt_str(&value, "finish_reason"),
        reasoning: opt_str(&value, "reasoning"),
        reasoning_content: opt_str(&value, "reasoning_content"),
        reasoning_details: value
            .get("reasoning_details")
            .filter(|v| !v.is_null())
            .cloned(),
        codex_reasoning_items: value
            .get("codex_reasoning_items")
            .filter(|v| !v.is_null())
            .cloned(),
        codex_message_items: value
            .get("codex_message_items")
            .filter(|v| !v.is_null())
            .cloned(),
        platform_message_id: opt_str(&value, "platform_message_id"),
        observed: value.get("observed").and_then(|x| x.as_bool()),
        api_content: value.get("api_content").cloned(),
        display_kind: opt_str(&value, "display_kind"),
        display_metadata: value
            .get("display_metadata")
            .filter(|v| !v.is_null())
            .cloned(),
        message_uid: opt_str(&value, "message_uid"),
        absorbed_message_uids: value
            .get("absorbed_message_uids")
            .filter(|v| !v.is_null())
            .cloned(),
        tool_call_uids: value
            .get("tool_call_uids")
            .filter(|v| !v.is_null())
            .cloned(),
        tool_call_uid: opt_str(&value, "tool_call_uid"),
    };
    let holder = Holder::open(path)?;
    holder.write_default(|conn| store::append_message(conn, &msg))
}

pub fn end_session(
    path: &Path,
    session_id: &str,
    end_reason: &str,
    ended_at: Option<f64>,
) -> Result<()> {
    let holder = Holder::open(path)?;
    holder.write_default(|conn| {
        store::end_session(conn, session_id, end_reason, ended_at).map(|_| ())
    })
}

pub fn backup(path: &Path, dest: &Path) -> Result<()> {
    backup::safe_copy_db(path, dest, std::time::Duration::from_secs(30))
}

pub fn preflight_backup(path: &Path) -> Result<String> {
    backup::preflight_backup(path).map(|p| p.display().to_string())
}

pub fn restore(path: &Path, snapshot: &Path) -> Result<()> {
    backup::restore_from(path, snapshot)
}
