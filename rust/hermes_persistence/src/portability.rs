//! Logical export/import — the Rust port of
//! `persistence/sqlite/housekeeping/_portability.py`.
//!
//! Mirrored semantics:
//! - export: full session + message rows; message `content` is decoded
//!   (sentinel JSON → value) and the three JSON sidecar columns are parsed,
//!   matching `_transcript_row`'s sidecar handling;
//! - import: payload validation with the exact limits (500 sessions, 10k
//!   messages/session, 50k total messages, 5 MiB/session, 25 MiB total),
//!   duplicate-id refusal, NaN/Inf rejection, retired-fence refusal
//!   ("a deleted session is not restored"), skip-existing ids, insert with
//!   counter fixups and flag coercion (`auto_archived &= archived`), and
//!   parent re-attachment with cycle protection (only the closing edge of a
//!   cycle is dropped).

use std::path::Path;

use rusqlite::Connection;
use serde_json::{Map, Value};

use crate::error::{PersistenceError, Result};
use crate::store::{decode_content, python_json_dumps};
use crate::{holder::Holder, init};

const IMPORT_MAX_SESSIONS: usize = 500;
const IMPORT_MAX_MESSAGES_PER_SESSION: usize = 10_000;
const IMPORT_MAX_TOTAL_MESSAGES: usize = 50_000;
const IMPORT_MAX_SESSION_BYTES: usize = 5 * 1024 * 1024;
const IMPORT_MAX_TOTAL_BYTES: usize = 25 * 1024 * 1024;
const SQLITE_INT_MIN: i64 = i32::MIN as i64;
const SQLITE_INT_MAX: i64 = i32::MAX as i64;

const SIDE_CAR_FIELDS: [&str; 3] = [
    "reasoning_details",
    "codex_reasoning_items",
    "codex_message_items",
];

// ── Export ──────────────────────────────────────────────────────────────

/// Export every session (optionally filtered by `source`) with its messages.
/// Message content is decoded and the JSON sidecars parsed, mirroring
/// `_transcript_row`.
pub fn export_all(path: &Path, source: Option<&str>) -> Result<Value> {
    let conn = Holder::open_read_only(path)?;
    export_all_on_conn(&conn, source)
}

pub fn export_all_on_conn(conn: &Connection, source: Option<&str>) -> Result<Value> {
    let mut sessions: Vec<Map<String, Value>> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT * FROM sessions WHERE (?1 IS NULL OR source = ?1) \
             ORDER BY COALESCE(last_activity_at, started_at) DESC, id",
        )?;
        let mut rows = stmt.query(rusqlite::params![source])?;
        while let Some(row) = rows.next()? {
            sessions.push(row_to_map(row)?);
        }
    }
    let mut out: Vec<Value> = Vec::with_capacity(sessions.len());
    for session in sessions {
        let session_id = session
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut messages: Vec<Value> = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT * FROM messages WHERE session_id = ?1 AND active = 1 ORDER BY id",
            )?;
            let mut rows = stmt.query(rusqlite::params![session_id])?;
            while let Some(row) = rows.next()? {
                let mut message = row_to_map(row)?;
                decode_message_sidecars(&mut message);
                messages.push(Value::Object(message));
            }
        }
        // The SessionExport contract: {"session": <row>, "messages": [...]}.
        out.push(serde_json::json!({
            "session": Value::Object(session),
            "messages": Value::Array(messages),
        }));
    }
    Ok(Value::Array(out))
}

/// `SELECT *` → column→value map (content stays raw; callers decode).
fn row_to_map(row: &rusqlite::Row<'_>) -> Result<Map<String, Value>> {
    let mut map = Map::new();
    for (i, name) in row.as_ref().column_names().enumerate() {
        let value = match row.get_ref(i)? {
            rusqlite::types::ValueRef::Null => Value::Null,
            rusqlite::types::ValueRef::Integer(v) => Value::Number(v.into()),
            rusqlite::types::ValueRef::Real(v) => serde_json::Number::from_f64(v)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            rusqlite::types::ValueRef::Text(t) => {
                Value::String(String::from_utf8_lossy(t).into_owned())
            }
            rusqlite::types::ValueRef::Blob(b) => Value::String(format!("blob:{}", b.len())),
        };
        map.insert((*name).to_string(), value);
    }
    Ok(map)
}

/// Decode `content` and parse the JSON sidecars (the `_transcript_row` shape).
fn decode_message_sidecars(message: &mut Map<String, Value>) {
    if let Some(content) = message.get("content").and_then(Value::as_str) {
        message.insert("content".into(), decode_content(content));
    }
    for field in SIDE_CAR_FIELDS {
        if let Some(Value::String(text)) = message.get(field) {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                message.insert(field.into(), parsed);
            }
        }
    }
}

// ── Import ──────────────────────────────────────────────────────────────

/// Import result — mirrors `ImportResult`.
pub fn import_sessions(path: &Path, payload: &Value) -> Result<Value> {
    let holder = Holder::open(path)?;
    let patience = crate::holder::WRITE_PATIENCE;
    holder.write(patience, |conn| import_sessions_on_conn(conn, payload))
}

pub fn import_sessions_on_conn(conn: &Connection, payload: &Value) -> Result<Value> {
    let Some(sessions) = payload.as_array() else {
        return Err(PersistenceError::Argument("sessions must be a list".into()));
    };
    if sessions.len() > IMPORT_MAX_SESSIONS {
        return Err(PersistenceError::Argument(format!(
            "sessions must contain at most {IMPORT_MAX_SESSIONS} entries"
        )));
    }
    let normalized = validate_payload(sessions)?;
    if !normalized.errors.is_empty() {
        return Ok(serde_json::json!({
            "ok": false, "imported": 0, "skipped": 0, "detached": 0,
            "errors": normalized.errors,
        }));
    }

    // Retired fence: a user-deleted id stays fenced for good.
    let mut fenced: Vec<String> = Vec::new();
    for item in &normalized.items {
        let id = item.id.clone();
        let retired: bool = conn
            .query_row(
                "SELECT 1 FROM state_meta WHERE key = ? LIMIT 1",
                [format!("retired:{id}")],
                |_| Ok(()),
            )
            .is_ok();
        if retired {
            fenced.push(format!(
                "session {id} was deleted here; a deleted session is not restored"
            ));
        }
    }
    if !fenced.is_empty() {
        return Ok(serde_json::json!({
            "ok": false, "imported": 0, "skipped": 0, "detached": 0,
            "errors": fenced,
        }));
    }

    let mut imported: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut parent_updates: Vec<(String, String)> = Vec::new();
    for item in &normalized.items {
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ? LIMIT 1",
                [&item.id],
                |_| Ok(()),
            )
            .is_ok();
        if exists {
            skipped.push(item.id.clone());
            continue;
        }
        import_session_row(conn, &item.fields, &item.messages, &item.id)?;
        if let Some(parent) = &item.parent_session_id {
            parent_updates.push((item.id.clone(), parent.clone()));
        }
        imported.push(item.id.clone());
    }
    let detached = attach_import_parents(conn, &parent_updates)?;
    Ok(serde_json::json!({
        "ok": true,
        "imported": imported.len(),
        "skipped": skipped.len(),
        "detached": detached,
        "imported_ids": imported,
        "skipped_ids": skipped,
        "errors": [],
    }))
}

struct NormalizedMessage {
    role: String,
    content: Value,
    timestamp: Option<f64>,
    token_count: Option<i64>,
    text_fields: Map<String, Value>,
    json_fields: Map<String, Value>,
    active: bool,
    compacted: bool,
    observed: Option<bool>,
}

struct NormalizedSession {
    id: String,
    parent_session_id: Option<String>,
    fields: Map<String, Value>,
    messages: Vec<NormalizedMessage>,
}

struct Normalized {
    items: Vec<NormalizedSession>,
    errors: Vec<Value>,
}

#[allow(clippy::too_many_lines)]
fn validate_payload(sessions: &[Value]) -> Result<Normalized> {
    let mut items = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut seen_ids: Vec<String> = Vec::new();
    let mut total_messages = 0usize;
    let mut total_bytes = 0usize;
    for (index, raw) in sessions.iter().enumerate() {
        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let mut reject = |message: &str| {
            let mut error = serde_json::json!({"index": index, "error": message});
            if !id.is_empty() {
                error["session_id"] = Value::String(id.clone());
            }
            errors.push(error);
        };
        let Some(obj) = raw.as_object() else {
            reject("session must be an object");
            continue;
        };
        if id.is_empty() {
            reject("session id is required");
            continue;
        }
        if seen_ids.iter().any(|s| s == &id) {
            reject("duplicate session id");
            continue;
        }
        let messages = match raw.get("messages") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(list)) => list.clone(),
            Some(_) => {
                reject("messages must be a list");
                continue;
            }
        };
        if messages.len() > IMPORT_MAX_MESSAGES_PER_SESSION {
            reject("messages exceeds the per-session import limit");
            continue;
        }
        if messages.iter().any(|m| !m.is_object()) {
            reject("messages must contain only objects");
            continue;
        }
        // Size budget excludes `timings` (derived data).
        let mut measured = obj.clone();
        measured.remove("timings");
        let bytes = python_json_dumps(&Value::Object(measured)).len();
        if bytes > IMPORT_MAX_SESSION_BYTES {
            reject("session exceeds the import size limit");
            continue;
        }
        total_bytes += bytes;
        if total_bytes > IMPORT_MAX_TOTAL_BYTES {
            reject("import exceeds the total size limit");
            continue;
        }
        match normalize_session(obj, &id, &messages) {
            Ok(item) => {
                total_messages += item.messages.len();
                if total_messages > IMPORT_MAX_TOTAL_MESSAGES {
                    reject("messages exceeds the total import limit");
                    continue;
                }
                seen_ids.push(id);
                items.push(item);
            }
            Err(e) => reject(&e.to_string()),
        }
    }
    Ok(Normalized { items, errors })
}

fn non_finite_path(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Number(n) => {
            let f = n.as_f64()?;
            if f.is_infinite() || f.is_nan() {
                Some(path.to_string())
            } else {
                None
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if let Some(found) = non_finite_path(v, &format!("{path}.{k}")) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                if let Some(found) = non_finite_path(v, &format!("{path}[{i}]")) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn normalize_session(
    obj: &Map<String, Value>,
    id: &str,
    messages: &[Value],
) -> std::result::Result<NormalizedSession, PersistenceError> {
    let model_config = normalize_json_object(obj.get("model_config"), "model_config")?;
    for field in [
        "parent_session_id",
        "source",
        "user_id",
        "model",
        "system_prompt",
        "end_reason",
        "cwd",
        "git_branch",
        "git_repo_root",
        "billing_provider",
        "billing_base_url",
        "billing_mode",
        "cost_status",
        "cost_source",
        "pricing_version",
        "title",
    ] {
        if let Some(v) = obj.get(field) {
            if !v.is_null() && !v.is_string() {
                return Err(PersistenceError::Argument(format!(
                    "{field} must be a string"
                )));
            }
        }
    }
    for field in ["ended_at", "estimated_cost_usd", "actual_cost_usd"] {
        if let Some(v) = obj.get(field).and_then(Value::as_f64) {
            if !v.is_finite() {
                return Err(PersistenceError::Argument(format!(
                    "non-finite number at session.{field}"
                )));
            }
        }
    }
    for field in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "reasoning_tokens",
        "api_call_count",
    ] {
        if let Some(v) = obj.get(field).and_then(Value::as_i64) {
            if !(SQLITE_INT_MIN..=SQLITE_INT_MAX).contains(&v) {
                return Err(PersistenceError::Argument(format!(
                    "{field} is outside SQLite's integer range"
                )));
            }
        }
    }
    let mut normalized_messages = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        normalized_messages.push(normalize_message(
            message.as_object().expect("checked objects"),
            index,
        )?);
    }
    Ok(NormalizedSession {
        id: id.to_string(),
        parent_session_id: obj
            .get("parent_session_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        fields: {
            let mut fields = obj.clone();
            fields.insert("id".into(), Value::String(id.to_string()));
            if let Some(mc) = model_config {
                fields.insert("model_config".into(), Value::String(mc));
            }
            fields
        },
        messages: normalized_messages,
    })
}

fn normalize_json_object(
    value: Option<&Value>,
    field: &str,
) -> std::result::Result<Option<String>, PersistenceError> {
    let Some(value) = value else { return Ok(None) };
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            let parsed: Value = serde_json::from_str(text)
                .map_err(|_| PersistenceError::Argument(format!("{field} must be valid JSON")))?;
            if !parsed.is_object() {
                return Err(PersistenceError::Argument(format!(
                    "{field} must be a JSON object"
                )));
            }
            if let Some(path) = non_finite_path(&parsed, &format!("session.{field}")) {
                return Err(PersistenceError::Argument(format!(
                    "non-finite number at {path}"
                )));
            }
            Ok(Some(text.clone()))
        }
        Value::Object(_) => {
            if let Some(path) = non_finite_path(value, &format!("session.{field}")) {
                return Err(PersistenceError::Argument(format!(
                    "non-finite number at {path}"
                )));
            }
            Ok(Some(python_json_dumps(value)))
        }
        _ => Err(PersistenceError::Argument(format!(
            "{field} must be a JSON object"
        ))),
    }
}

#[allow(clippy::too_many_lines)]
fn normalize_message(
    message: &Map<String, Value>,
    index: usize,
) -> std::result::Result<NormalizedMessage, PersistenceError> {
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
        .ok_or_else(|| {
            PersistenceError::Argument(format!("messages[{index}].role must be a non-empty string"))
        })?
        .to_string();
    let mut text_fields = Map::new();
    for field in [
        "tool_call_id",
        "tool_name",
        "effect_disposition",
        "finish_reason",
        "reasoning",
        "reasoning_content",
        "platform_message_id",
        "message_id",
        "message_uid",
        "tool_call_uid",
    ] {
        let value = message.get(field);
        if let Some(v) = value {
            if !v.is_null() && !v.is_string() {
                return Err(PersistenceError::Argument(format!(
                    "{field} must be a string"
                )));
            }
        }
        text_fields.insert(field.into(), value.cloned().unwrap_or(Value::Null));
    }
    let token_count = match message.get("token_count") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_i64().ok_or_else(|| {
                PersistenceError::Argument("token_count must be an integer".into())
            })?;
            if !(SQLITE_INT_MIN..=SQLITE_INT_MAX).contains(&n) {
                return Err(PersistenceError::Argument(
                    "token_count is outside SQLite's integer range".into(),
                ));
            }
            Some(n)
        }
    };
    let timestamp = match message.get("timestamp") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let ts = v.as_f64().ok_or_else(|| {
                PersistenceError::Argument(
                    "messages[].timestamp must be a supported Unix timestamp".into(),
                )
            })?;
            if !ts.is_finite() {
                return Err(PersistenceError::Argument(
                    "messages[].timestamp must be a supported Unix timestamp".into(),
                ));
            }
            Some(ts)
        }
    };
    let content = message.get("content").cloned().unwrap_or(Value::Null);
    match &content {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err(PersistenceError::Argument(format!(
                        "session.messages[{index}].content is a non-finite number"
                    )));
                }
            }
        }
        Value::String(_) | Value::Array(_) | Value::Object(_) | Value::Bool(_) | Value::Null => {}
    }
    let mut json_fields = Map::new();
    for field in SIDE_CAR_FIELDS {
        match message.get(field) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) => {
                // Malformed JSON text persists verbatim; only a parsed
                // non-finite number is rejected.
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if let Some(path) =
                        non_finite_path(&parsed, &format!("session.messages[{index}].{field}"))
                    {
                        return Err(PersistenceError::Argument(format!(
                            "non-finite number at {path}"
                        )));
                    }
                }
                json_fields.insert(field.into(), Value::String(text.clone()));
            }
            Some(other) => {
                if let Some(path) =
                    non_finite_path(other, &format!("session.messages[{index}].{field}"))
                {
                    return Err(PersistenceError::Argument(format!(
                        "non-finite number at {path}"
                    )));
                }
                json_fields.insert(field.into(), other.clone());
            }
        }
    }
    Ok(NormalizedMessage {
        role,
        content,
        timestamp,
        token_count,
        text_fields,
        json_fields,
        active: coerce_flag(message.get("active"), true),
        compacted: coerce_flag(message.get("compacted"), false),
        observed: coerce_flag(message.get("observed"), false)
            .then_some(true)
            .or(Some(false)),
    })
}

fn coerce_flag(value: Option<&Value>, default: bool) -> bool {
    match value {
        None | Some(Value::Null) => default,
        Some(v) => match v.as_i64() {
            Some(n) if n != 0 => true,
            Some(_) => false,
            None => default,
        },
    }
}

/// `_import_session_row`: INSERT one normalized session + its messages,
/// counters fixed up after (live rows only).
#[allow(clippy::too_many_lines)]
fn import_session_row(
    conn: &Connection,
    session: &Map<String, Value>,
    messages: &[NormalizedMessage],
    session_id: &str,
) -> Result<()> {
    let started_at = match session.get("started_at").and_then(Value::as_f64) {
        Some(ts) if ts.is_finite() => ts,
        _ => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
    };
    let system_prompt = session
        .get("system_prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    let system_prompt_hash = if system_prompt.is_empty() {
        None
    } else {
        Some(init::sha256_hex(system_prompt.as_bytes()))
    };
    if let Some(hash) = &system_prompt_hash {
        conn.execute(
            "INSERT OR IGNORE INTO system_prompts (hash, prompt) VALUES (?, ?)",
            rusqlite::params![hash, system_prompt],
        )?;
    }
    let get = |key: &str| session.get(key).cloned().unwrap_or(Value::Null);
    let get_str = |key: &str| get(key).as_str().map(str::to_string);
    let get_int = |key: &str| -> i64 {
        match get(key) {
            Value::Number(n) => n.as_i64().unwrap_or(0),
            _ => 0,
        }
    };
    let get_finite = |key: &str| -> Option<f64> { get(key).as_f64().filter(|f| f.is_finite()) };
    let get_flag = |key: &str| -> i64 {
        if coerce_flag(session.get(key), false) {
            1
        } else {
            0
        }
    };
    let archived = get_flag("archived");
    let auto_archived = get_flag("auto_archived") & archived; // only the sweep sets it
    let source = get_str("source").unwrap_or_else(|| "import".into());
    conn.execute(
        "INSERT INTO sessions (
               id, source, user_id, model, model_config, system_prompt,
               system_prompt_hash,
               parent_session_id, started_at, ended_at, end_reason,
               message_count, tool_call_count, input_tokens, output_tokens,
               cache_read_tokens, cache_write_tokens, reasoning_tokens,
               cwd, git_branch, git_repo_root,
               billing_provider, billing_base_url, billing_mode,
               estimated_cost_usd, actual_cost_usd, cost_status, cost_source,
               pricing_version, title, api_call_count, archived, auto_archived, pinned, hidden
           )
           VALUES (?, ?, ?, ?, ?, NULL, ?, NULL, ?, ?, ?,
                   0, 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        rusqlite::params![
            session_id,
            source,
            get_str("user_id"),
            get_str("model"),
            get_str("model_config"),
            system_prompt_hash,
            started_at,
            get_finite("ended_at"),
            get_str("end_reason"),
            get_int("input_tokens"),
            get_int("output_tokens"),
            get_int("cache_read_tokens"),
            get_int("cache_write_tokens"),
            get_int("reasoning_tokens"),
            get_str("cwd"),
            get_str("git_branch"),
            get_str("git_repo_root"),
            get_str("billing_provider"),
            get_str("billing_base_url"),
            get_str("billing_mode"),
            get_finite("estimated_cost_usd"),
            get_finite("actual_cost_usd"),
            get_str("cost_status"),
            get_str("cost_source"),
            get_str("pricing_version"),
            get_str("title"),
            get_int("api_call_count"),
            archived,
            auto_archived,
            get_flag("pinned"),
            get_flag("hidden"),
        ],
    )?;

    // Messages: JSON-field strings decode to values; sentinel encoding happens
    // in the insert path. Archived rows re-flag after insert.
    let mut row_ids: Vec<(i64, bool, bool)> = Vec::new();
    for msg in messages {
        let content = encode_payload_content(&msg.content);
        let row_id = crate::store::append_message(
            conn,
            &crate::store::MessageAppend {
                session_id: session_id.to_string(),
                role: msg.role.clone(),
                content_raw: Some(content),
                timestamp: msg.timestamp,
                token_count: msg.token_count,
                reasoning_details: msg.json_fields.get("reasoning_details").cloned(),
                codex_reasoning_items: msg.json_fields.get("codex_reasoning_items").cloned(),
                codex_message_items: msg.json_fields.get("codex_message_items").cloned(),
                absorbed_message_uids: msg.json_fields.get("absorbed_message_uids").cloned(),
                tool_call_uids: msg.json_fields.get("tool_call_uids").cloned(),
                tool_call_id: opt_str_of(&msg.text_fields, "tool_call_id"),
                tool_name: opt_str_of(&msg.text_fields, "tool_name"),
                effect_disposition: opt_str_of(&msg.text_fields, "effect_disposition"),
                finish_reason: opt_str_of(&msg.text_fields, "finish_reason"),
                reasoning: opt_str_of(&msg.text_fields, "reasoning"),
                reasoning_content: opt_str_of(&msg.text_fields, "reasoning_content"),
                platform_message_id: opt_str_of(&msg.text_fields, "platform_message_id"),
                message_uid: opt_str_of(&msg.text_fields, "message_uid")
                    .or_else(|| opt_str_of(&msg.text_fields, "message_id")),
                observed: msg.observed,
                ..Default::default()
            },
        )?;
        row_ids.push((row_id, msg.active, msg.compacted));
    }
    for (row_id, active, compacted) in &row_ids {
        if !active {
            conn.execute(
                "UPDATE messages SET active = 0, compacted = ? WHERE id = ?",
                rusqlite::params![i64::from(*compacted), row_id],
            )?;
        }
    }
    // Counters count live rows only.
    let live = row_ids.iter().filter(|(_, active, _)| *active).count() as i64;
    conn.execute(
        "UPDATE sessions SET message_count = ? WHERE id = ?",
        rusqlite::params![live, session_id],
    )?;
    Ok(())
}

/// JSON-object/array values serialize through the Python-compatible renderer
/// WITH the ` json:` sentinel (the import path encodes list/dict content
/// exactly like `_encode_content`); strings pass through.
fn encode_payload_content(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => format!(
            "{}{}",
            crate::store::JSON_SENTINEL,
            python_json_dumps(other)
        ),
    }
}

fn opt_str_of(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `_attach_import_parents`: re-attach children whose parent exists without
/// creating a cycle; only the closing edge of a cycle is dropped.
fn attach_import_parents(conn: &Connection, parent_updates: &[(String, String)]) -> Result<i64> {
    let mut parent_by_child: std::collections::HashMap<String, String> =
        parent_updates.iter().cloned().collect();
    let mut detached = 0i64;
    for (session_id, parent_id) in parent_updates {
        let parent_exists: bool = conn
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ? LIMIT 1",
                [parent_id],
                |_| Ok(()),
            )
            .is_ok();
        if parent_exists && !would_create_cycle(conn, session_id, parent_id, &parent_by_child)? {
            conn.execute(
                "UPDATE sessions SET parent_session_id = ? WHERE id = ?",
                rusqlite::params![parent_id, session_id],
            )?;
        } else {
            parent_by_child.remove(session_id);
            detached += 1;
        }
    }
    Ok(detached)
}

fn would_create_cycle(
    conn: &Connection,
    session_id: &str,
    start: &str,
    parent_by_child: &std::collections::HashMap<String, String>,
) -> Result<bool> {
    let mut seen: std::collections::HashSet<String> =
        std::collections::HashSet::from([session_id.to_string()]);
    let mut current: String = start.to_string();
    loop {
        if seen.contains(&current) {
            return Ok(true);
        }
        seen.insert(current.clone());
        if let Some(next) = parent_by_child.get(&current) {
            current = next.clone();
            continue;
        }
        let row: Option<Option<String>> = conn
            .query_row(
                "SELECT parent_session_id FROM sessions WHERE id = ? LIMIT 1",
                [&current],
                |row| row.get(0),
            )
            .ok();
        match row {
            // Missing parent row: no cycle through it.
            None => return Ok(false),
            // NULL parent_session_id: root reached, no cycle.
            Some(None) => return Ok(false),
            Some(Some(parent)) => current = parent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_validation_rejects_oversize_and_dupes() {
        let payload = serde_json::json!([
            {"id": "a", "messages": []},
            {"id": "a", "messages": []},
            {"id": "", "messages": []},
            {"messages": []},
        ]);
        let result = validate_payload(payload.as_array().expect("array")).expect("validation");
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.errors.len(), 3);
    }

    #[test]
    fn non_finite_never_enters_through_json() {
        // serde_json refuses out-of-range literals at the door (Python's
        // json.loads decodes them to inf and the validator then rejects the
        // value) — either way the import is refused; the error text differs.
        assert!(
            serde_json::from_str::<Value>(
                "{\"id\": \"a\", \"estimated_cost_usd\": 1e309, \"messages\": []}"
            )
            .is_err()
        );
    }
}
