//! Store write layer — the Rust port of the session/message verbs
//! (`persistence/sqlite/conversation/_store/`).
//!
//! Mirrored semantics:
//! - `create_session` is a keep-existing upsert (`ON CONFLICT(id) DO UPDATE`
//!   with COALESCEs — never overwrites existing values; a placeholder
//!   `source='unknown'` IS replaced); `system_prompt` is always NULL with the
//!   snapshot content-addressed into `system_prompts`; `started_at` is an
//!   epoch-seconds REAL;
//! - `append_message`: 27-column insert, list/dict content encoded with the
//!   `\x00json:` sentinel (a literal leading sentinel string is double-encoded
//!   so imports cannot smuggle the marker), `message_uid` minted once
//!   (uuid4-equivalent hex), timestamps coerced to epoch REAL, session
//!   counters bumped;
//! - transcript order is `messages.id` (AUTOINCREMENT), never the timestamp.

use rusqlite::Connection;

use crate::error::Result;
use crate::schema_sql::CRON_PRINCIPAL_ID;

/// Sentinel prefix marking JSON-encoded list/dict content (`messages.py:54`).
pub const JSON_SENTINEL: &str = "\u{0}json:";

/// Encode a message payload the way `_encode_content` does.
pub fn encode_content(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => {
            if s.starts_with(JSON_SENTINEL) {
                // Double-encode so a literal sentinel string round-trips.
                format!(
                    "{JSON_SENTINEL}{}",
                    python_json_dumps(&serde_json::json!(s))
                )
            } else {
                s.clone()
            }
        }
        other => format!("{JSON_SENTINEL}{}", python_json_dumps(other)),
    }
}

/// Python `json.dumps(obj, ensure_ascii=False)` byte-compatible rendering —
/// default separators `", "` / `": "` and the same string escaping. Python's
/// stored sentinel payloads use this shape, so parity is byte-exact.
pub fn python_json_dumps(value: &serde_json::Value) -> String {
    let mut out = String::new();
    render_json(value, &mut out);
    out
}

fn render_json(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => out.push_str(&n.to_string()),
        serde_json::Value::String(s) => render_json_string(s, out),
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                render_json(item, out);
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                render_json_string(k, out);
                out.push_str(": ");
                render_json(v, out);
            }
            out.push('}');
        }
    }
}

/// JSON string escaping matching Python's `json.dumps` with
/// ensure_ascii=False: ESC-escaped control chars, `"` and `\`.
fn render_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Decode — the inverse of [`encode_content`].
pub fn decode_content(raw: &str) -> serde_json::Value {
    match raw.strip_prefix(JSON_SENTINEL) {
        Some(rest) => match serde_json::from_str::<serde_json::Value>(rest) {
            Ok(inner) => inner,
            Err(_) => serde_json::Value::String(rest.to_string()),
        },
        None => serde_json::Value::String(raw.to_string()),
    }
}

/// `_coerce_timestamp`: epoch-seconds REAL, defaults to now, -0.0 → 0.0.
pub fn coerce_timestamp(ts: Option<f64>) -> f64 {
    let value = ts.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    });
    if value == 0.0 && value.is_sign_negative() {
        0.0
    } else {
        value
    }
}

/// Mint a `message_uid`: random, never derived from content (`turns.py:752`).
pub fn mint_message_uid() -> String {
    let mut bytes = [0u8; 16];
    crate::init::random_hex_fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Mint a session id: `<YYYYmmdd_HHMMSS>_<6 hex>` (`session_ids.py:56-60`).
pub fn mint_session_id(now_epoch: Option<f64>) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = now_epoch.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    });
    let (y, m, d, hh, mm, ss) = civil_parts(secs.floor() as i64);
    let mut hex = [0u8; 3];
    crate::init::random_hex_fill(&mut hex);
    let hex: String = hex.iter().map(|b| format!("{b:02x}")).collect();
    format!("{y:04}{m:02}{d:02}_{hh:02}{mm:02}{ss:02}_{hex}")
}

pub fn civil_parts(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = crate::init::civil_from_days(days);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

/// Store a system prompt content-addressed; returns its hash.
pub fn store_system_prompt(conn: &Connection, prompt: &str) -> Result<String> {
    let hash = crate::init::sha256_hex(prompt.as_bytes());
    conn.execute(
        "INSERT OR IGNORE INTO system_prompts (hash, prompt) VALUES (?, ?)",
        [&hash, prompt],
    )?;
    Ok(hash)
}

/// `insert_session_row_in_transaction`: the keep-existing upsert
/// (`worker_lifecycle.py:40-104`). Null/bindings follow the Python order.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn create_session(conn: &Connection, session: &NewSession) -> Result<()> {
    // A deleted-session tombstone refuses recreation with AuthorityRefusal.
    let retired: bool = conn
        .query_row(
            "SELECT 1 FROM state_meta WHERE key = ? LIMIT 1",
            [format!("retired:{}", session.id)],
            |_| Ok(()),
        )
        .is_ok();
    if retired {
        return Err(crate::error::PersistenceError::Argument(format!(
            "session {} was deleted; refusing to recreate",
            session.id
        )));
    }
    let system_prompt_hash = match &session.system_prompt {
        Some(prompt) => Some(store_system_prompt(conn, prompt)?),
        None => None,
    };
    let model_config_json = session
        .model_config
        .as_ref()
        .map(crate::store::python_json_dumps);
    conn.execute(
        "INSERT INTO sessions (
             id, source, created_source, user_id, session_key, chat_id, chat_type, thread_id,
             model, model_config, system_prompt, system_prompt_hash,
             parent_session_id, cwd, profile_name, transport_profile, git_repo_root,
             origin_json, display_name, started_at
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
         ON CONFLICT(id) DO UPDATE SET
             source = CASE WHEN sessions.source = 'unknown' THEN excluded.source ELSE sessions.source END,
             created_source = COALESCE(sessions.created_source, excluded.created_source),
             user_id = COALESCE(sessions.user_id, excluded.user_id),
             session_key = COALESCE(sessions.session_key, excluded.session_key),
             chat_id = COALESCE(sessions.chat_id, excluded.chat_id),
             chat_type = COALESCE(sessions.chat_type, excluded.chat_type),
             thread_id = COALESCE(sessions.thread_id, excluded.thread_id),
             model = COALESCE(sessions.model, excluded.model),
             model_config = COALESCE(sessions.model_config, excluded.model_config),
             system_prompt_hash = COALESCE(sessions.system_prompt_hash, excluded.system_prompt_hash),
             parent_session_id = COALESCE(sessions.parent_session_id, excluded.parent_session_id),
             cwd = COALESCE(sessions.cwd, excluded.cwd),
             profile_name = COALESCE(sessions.profile_name, excluded.profile_name),
             transport_profile = COALESCE(sessions.transport_profile, excluded.transport_profile),
             git_repo_root = COALESCE(sessions.git_repo_root, excluded.git_repo_root),
             origin_json = COALESCE(sessions.origin_json, excluded.origin_json),
             display_name = COALESCE(sessions.display_name, excluded.display_name),
             started_at = COALESCE(sessions.started_at, excluded.started_at)",
        rusqlite::params![
            session.id,
            session.source,
            session.created_source,
            session.user_id,
            session.session_key,
            session.chat_id,
            session.chat_type,
            session.thread_id,
            session.model,
            model_config_json,
            system_prompt_hash,
            session.parent_session_id,
            session.cwd,
            session.profile_name,
            session.transport_profile,
            session.git_repo_root,
            session.origin_json,
            session.display_name,
            coerce_timestamp(session.started_at),
        ],
    )?;
    // GC unreferenced system prompts (post-insert, `sessions.py:405-407`).
    conn.execute_batch(
        "DELETE FROM system_prompts WHERE hash NOT IN \
         (SELECT DISTINCT system_prompt_hash FROM sessions WHERE system_prompt_hash IS NOT NULL);",
    )?;
    Ok(())
}

/// The `NewSession` bind shape (the 20 insert columns).
#[derive(Debug, Clone, Default)]
pub struct NewSession {
    pub id: String,
    pub source: String,
    pub created_source: Option<String>,
    pub user_id: Option<String>,
    pub session_key: Option<String>,
    pub chat_id: Option<String>,
    pub chat_type: Option<String>,
    pub thread_id: Option<String>,
    pub model: Option<String>,
    pub model_config: Option<serde_json::Value>,
    pub system_prompt: Option<String>,
    pub parent_session_id: Option<String>,
    pub cwd: Option<String>,
    pub profile_name: Option<String>,
    pub transport_profile: Option<String>,
    pub git_repo_root: Option<String>,
    pub origin_json: Option<String>,
    pub display_name: Option<String>,
    pub started_at: Option<f64>,
}

/// `end_session`: first end_reason wins (`sessions.py:415-421`).
pub fn end_session(
    conn: &Connection,
    session_id: &str,
    end_reason: &str,
    ended_at: Option<f64>,
) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE sessions SET ended_at = ?, end_reason = ? WHERE id = ? AND ended_at IS NULL",
        rusqlite::params![coerce_timestamp(ended_at), end_reason, session_id],
    )?)
}

/// `reopen_session`: clear ended_at/end_reason.
pub fn reopen_session(conn: &Connection, session_id: &str) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE sessions SET ended_at = NULL, end_reason = NULL WHERE id = ?",
        [session_id],
    )?)
}

/// One message row for append/list.
#[derive(Debug, Clone, Default)]
pub struct MessageAppend {
    pub session_id: String,
    pub role: String,
    pub content: Option<serde_json::Value>,
    /// Pre-encoded stored bytes — bypasses [`encode_content`] (the import
    /// path encodes once at the payload boundary; a live append would
    /// double-encode a sentinel-prefixed string).
    pub content_raw: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<serde_json::Value>,
    pub tool_name: Option<String>,
    pub effect_disposition: Option<String>,
    pub timestamp: Option<f64>,
    pub token_count: Option<i64>,
    pub finish_reason: Option<String>,
    pub reasoning: Option<String>,
    pub reasoning_content: Option<String>,
    pub reasoning_details: Option<serde_json::Value>,
    pub codex_reasoning_items: Option<serde_json::Value>,
    pub codex_message_items: Option<serde_json::Value>,
    pub platform_message_id: Option<String>,
    pub observed: Option<bool>,
    pub api_content: Option<serde_json::Value>,
    pub display_kind: Option<String>,
    pub display_metadata: Option<serde_json::Value>,
    pub message_uid: Option<String>,
    pub absorbed_message_uids: Option<serde_json::Value>,
    pub tool_call_uids: Option<serde_json::Value>,
    pub tool_call_uid: Option<String>,
}

/// `append_message` (`messages.py:316-348` + `_INSERT_MESSAGE_SQL`, 27 columns).
pub fn append_message(conn: &Connection, msg: &MessageAppend) -> Result<i64> {
    let uid = msg.message_uid.clone().unwrap_or_else(mint_message_uid);
    let content = msg
        .content_raw
        .clone()
        .or_else(|| msg.content.as_ref().map(encode_content));
    let tool_calls = msg.tool_calls.as_ref().map(|v| v.to_string());
    let reasoning_details = msg.reasoning_details.as_ref().map(|v| v.to_string());
    let codex_reasoning = msg.codex_reasoning_items.as_ref().map(|v| v.to_string());
    let codex_message = msg.codex_message_items.as_ref().map(|v| v.to_string());
    let api_content = msg.api_content.as_ref().map(encode_content);
    let display_metadata = match &msg.display_metadata {
        Some(serde_json::Value::Object(map)) => {
            Some(serde_json::Value::Object(map.clone()).to_string())
        }
        Some(_) => None, // display_metadata serializes dicts only (messages.py:86-101)
        None => None,
    };
    let observed = msg.observed.map(|b| if b { 1 } else { 0 });
    conn.execute(
        "INSERT INTO messages (
             session_id, role, content, tool_call_id, tool_calls, tool_name,
             effect_disposition, timestamp, token_count, finish_reason,
             reasoning, reasoning_content, reasoning_details,
             codex_reasoning_items, codex_message_items, platform_message_id,
             observed, _compressed_summary, active, api_content,
             display_kind, display_metadata, message_uid,
             absorbed_message_uids, tool_call_uids, tool_call_uid
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 0, 1, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
        rusqlite::params![
            msg.session_id,
            msg.role,
            content,
            msg.tool_call_id,
            tool_calls,
            msg.tool_name,
            msg.effect_disposition,
            coerce_timestamp(msg.timestamp),
            msg.token_count,
            msg.finish_reason,
            msg.reasoning,
            msg.reasoning_content,
            reasoning_details,
            codex_reasoning,
            codex_message,
            msg.platform_message_id,
            observed,
            api_content,
            msg.display_kind,
            display_metadata,
            uid,
            msg.absorbed_message_uids.as_ref().map(|v| v.to_string()),
            msg.tool_call_uids.as_ref().map(|v| v.to_string()),
            msg.tool_call_uid,
        ],
    )?;
    let tool_count = msg
        .tool_calls
        .as_ref()
        .map_or(0, |v| v.as_array().map(|a| a.len()).unwrap_or(0)) as i64;
    conn.execute(
        "UPDATE sessions SET message_count = message_count + 1, tool_call_count = tool_call_count + ?, \
         last_activity_at = ? WHERE id = ?",
        rusqlite::params![tool_count, coerce_timestamp(msg.timestamp), msg.session_id],
    )?;
    Ok(conn.last_insert_rowid())
}

/// A transcript row as read back (`ORDER BY id`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredMessage {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: serde_json::Value,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<serde_json::Value>,
    pub tool_name: Option<String>,
    pub timestamp: f64,
    pub message_uid: Option<String>,
    pub active: bool,
    pub compacted: bool,
}

/// List the active transcript of a session, oldest first.
pub fn list_messages(
    conn: &Connection,
    session_id: &str,
    limit: usize,
) -> Result<Vec<StoredMessage>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, role, content, tool_call_id, tool_calls, tool_name, \
         timestamp, message_uid, active, compacted \
         FROM messages WHERE session_id = ?1 AND active = 1 ORDER BY id LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![session_id, limit as i64], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, f64>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, i64>(9)?,
            row.get::<_, i64>(10)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            session_id,
            role,
            content,
            tool_call_id,
            tool_calls,
            tool_name,
            timestamp,
            message_uid,
            active,
            compacted,
        ) = row?;
        out.push(StoredMessage {
            id,
            session_id,
            role,
            content: content
                .as_deref()
                .map(decode_content)
                .unwrap_or(serde_json::Value::Null),
            tool_call_id,
            tool_calls: tool_calls.and_then(|t| serde_json::from_str(&t).ok()),
            tool_name,
            timestamp,
            message_uid,
            active: active != 0,
            compacted: compacted != 0,
        });
    }
    Ok(out)
}

// ── state_meta ──────────────────────────────────────────────────────────

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let value = conn
        .query_row(
            "SELECT value FROM state_meta WHERE key = ? LIMIT 1",
            [key],
            |row| row.get::<_, String>(0),
        )
        .ok();
    Ok(value)
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(crate::init::STATE_META_UPSERT_SQL, [key, value])?;
    Ok(())
}

pub fn delete_meta(conn: &Connection, key: &str) -> Result<usize> {
    Ok(conn.execute("DELETE FROM state_meta WHERE key = ?", [key])?)
}

/// Session-key formats shared with the gateway (`session_keys.py`).
pub fn cron_session_key(job_id: &str, execution_id: &str) -> String {
    let _ = CRON_PRINCIPAL_ID; // the key format is `cron:<job>:<execution>`
    format!("cron:{job_id}:{execution_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_sentinel_roundtrip() {
        let list = serde_json::json!([{"image": "b64"}]);
        let encoded = encode_content(&list);
        assert!(encoded.starts_with(JSON_SENTINEL));
        assert_eq!(decode_content(&encoded), list);
        // A literal sentinel string double-encodes.
        let sneaky = serde_json::Value::String(format!("{JSON_SENTINEL}x"));
        let encoded = encode_content(&sneaky);
        assert_ne!(encoded, format!("{JSON_SENTINEL}x"));
        assert_eq!(decode_content(&encoded), sneaky);
        // Plain strings stay raw.
        assert_eq!(encode_content(&serde_json::json!("hello")), "hello");
        assert_eq!(decode_content("hello"), serde_json::json!("hello"));
    }

    #[test]
    fn timestamp_coercion() {
        assert_eq!(coerce_timestamp(Some(1.5)), 1.5);
        assert_eq!(coerce_timestamp(Some(-0.0)), 0.0);
        assert!(coerce_timestamp(None) > 1_700_000_000.0);
    }

    #[test]
    fn session_id_format() {
        let id = mint_session_id(Some(1_731_800_000.0));
        // 2024-12-06 22:40:00 UTC → YYYYmmdd_HHMMSS_hex (15_1_6 = 22 chars).
        assert_eq!(id.len(), 22, "{id}");
        let stamp = &id[..15];
        let hex = &id[16..];
        assert!(stamp.chars().take(8).all(|c| c.is_ascii_digit()), "{stamp}");
        assert_eq!(&stamp[8..9], "_");
        assert_eq!(hex.len(), 6);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
        // The timestamp part is stable for a fixed epoch.
        assert_eq!(mint_session_id(Some(1_731_800_000.0))[..15], id[..15]);
    }
}
