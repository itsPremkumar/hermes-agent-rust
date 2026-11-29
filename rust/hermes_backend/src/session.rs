//! JSONL-style session persistence (the default) and an opt-in SQLite store.
//!
//! The JSON path is unchanged: without opting in, a native binary keeps its
//! own versioned JSON session files and the Python agent's `state.db` stays
//! untouched. [`SessionStore::with_sqlite`] opts in to a real `state.db` at a
//! caller-injected path, writes sessions/messages through
//! `hermes_persistence::bridge` into the same schema Python uses, and reads
//! from that DB only — a corrupt or unreadable DB fails closed with an error
//! instead of silently falling back to JSON or returning invented transcripts.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::error::{BackendError, Result};
use crate::llm::{Message, ToolCall};

/// The backing store of a [`SessionStore`]. JSON is the default; SQLite is
/// only ever selected through [`SessionStore::with_sqlite`].
enum SessionBackend {
    Json,
    Sqlite { db_path: PathBuf },
}

pub struct SessionStore {
    dir: PathBuf,
    backend: SessionBackend,
}

impl SessionStore {
    pub fn new(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            backend: SessionBackend::Json,
        })
    }

    /// Opt in to the real SQLite `state.db` session store.
    ///
    /// `db_path` is injected by the caller: this function never derives a
    /// path from the environment, the process home, or a profile name, so two
    /// profiles can only ever see their own injected database. The JSON `dir`
    /// is retained for API shape, but in SQLite mode every read and write goes
    /// to the DB — there is no silent JSON fallback.
    pub fn with_sqlite(dir: PathBuf, db_path: PathBuf) -> Result<Self> {
        init_sqlite_store(&db_path)?;
        Ok(Self {
            dir,
            backend: SessionBackend::Sqlite { db_path },
        })
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    pub fn save(&self, id: &str, messages: &[Message]) -> Result<PathBuf> {
        match &self.backend {
            SessionBackend::Json => {
                let path = self.path_for(id);
                let payload: Value = json!({
                    "version": 1,
                    "id": id,
                    "created_at": crate::time::now_rfc3339(),
                    "messages": messages,
                });
                fs::write(&path, serde_json::to_string_pretty(&payload)?)?;
                Ok(path)
            }
            SessionBackend::Sqlite { db_path } => save_sqlite(db_path, id, messages),
        }
    }

    pub fn load(&self, id: &str) -> Result<Vec<Message>> {
        match &self.backend {
            SessionBackend::Json => {
                let path = self.path_for(id);
                let raw = fs::read_to_string(path)?;
                let payload: Value = serde_json::from_str(&raw)?;
                let messages = payload
                    .get("messages")
                    .cloned()
                    .unwrap_or(Value::Array(Vec::new()));
                Ok(serde_json::from_value(messages)?)
            }
            SessionBackend::Sqlite { db_path } => load_sqlite(db_path, id),
        }
    }

    pub fn list(&self) -> Result<Vec<String>> {
        match &self.backend {
            SessionBackend::Json => {
                let mut ids = Vec::new();
                for entry in fs::read_dir(&self.dir)? {
                    let entry = entry?;
                    let path: PathBuf = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("json") {
                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                            ids.push(stem.to_string());
                        }
                    }
                }
                ids.sort_unstable();
                Ok(ids)
            }
            SessionBackend::Sqlite { db_path } => list_sqlite(db_path),
        }
    }
}

/// Generate a sortable, collision-resistant session id.
pub fn new_session_id() -> String {
    crate::time::now_millis_stamp()
}

/// Reject session ids that could escape the sessions directory.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && Path::new(id).file_name().and_then(|s| s.to_str()) == Some(id)
}

// ── SQLite backend (opt-in) ──────────────────────────────────────────────

/// Open the injected DB with the Python writer discipline and initialize the
/// shared schema only when the `sessions` table is absent. `quick_check`
/// keeps a damaged file from being silently adopted as an empty store.
fn init_sqlite_store(db_path: &Path) -> Result<()> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = hermes_persistence::init::open_writer_conn(db_path).map_err(sqlite_open_error)?;
    let check: String = conn
        .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
        .map_err(sqlite_open_error)?;
    if !check.eq_ignore_ascii_case("ok") {
        return Err(BackendError::Session(format!(
            "sqlite session store is corrupt or unreadable: quick_check returned {check}"
        )));
    }
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'sessions'",
            [],
            |row| row.get(0),
        )
        .map_err(sqlite_open_error)?;
    if tables == 0 {
        hermes_persistence::init::init_schema(&conn).map_err(sqlite_open_error)?;
    }
    Ok(())
}

fn sqlite_open_error<E: std::fmt::Display>(error: E) -> BackendError {
    BackendError::Session(format!(
        "sqlite session store is corrupt or unreadable: {error}"
    ))
}

fn sqlite_write_error<E: std::fmt::Display>(error: E) -> BackendError {
    BackendError::Session(format!("sqlite session write failed: {error}"))
}

fn sqlite_read_error<E: std::fmt::Display>(error: E) -> BackendError {
    BackendError::Session(format!(
        "sqlite session read failed (corrupt database?): {error}"
    ))
}

/// `save` is a full-transcript replace in JSON mode, so clear the prior rows
/// and the writer's counters before the bridge appends the current messages.
/// Parameter binding keeps ids with punctuation out of the SQL text.
fn clear_sqlite_transcript(db_path: &Path, id: &str) -> Result<()> {
    let conn = hermes_persistence::init::open_writer_conn(db_path).map_err(sqlite_open_error)?;
    conn.execute("DELETE FROM messages WHERE session_id = ?1", [id])
        .map_err(sqlite_write_error)?;
    conn.execute(
        "UPDATE sessions SET message_count = 0, tool_call_count = 0 WHERE id = ?1",
        [id],
    )
    .map_err(sqlite_write_error)?;
    Ok(())
}

fn save_sqlite(db_path: &Path, id: &str, messages: &[Message]) -> Result<PathBuf> {
    if !valid_session_id(id) {
        return Err(BackendError::Session(format!("invalid session id: {id}")));
    }
    let session = json!({
        "id": id,
        "source": "cli",
        "started_at": now_epoch_seconds(),
    });
    hermes_persistence::bridge::create_session(db_path, &session.to_string())
        .map_err(sqlite_write_error)?;
    clear_sqlite_transcript(db_path, id)?;
    for message in messages {
        let payload = message_to_bridge_json(id, message);
        hermes_persistence::bridge::append_message(db_path, &payload.to_string())
            .map_err(sqlite_write_error)?;
    }
    Ok(db_path.to_path_buf())
}

/// The subset of `bridge::append_message`'s JSON input that `Message` carries.
/// Absent fields are omitted so their SQL columns stay NULL (matching the
/// `skip_serializing_if` behaviour of the JSON store).
fn message_to_bridge_json(id: &str, message: &Message) -> Value {
    let mut map = Map::new();
    map.insert("session_id".to_string(), Value::String(id.to_string()));
    map.insert("role".to_string(), Value::String(message.role.clone()));
    if let Some(content) = &message.content {
        map.insert("content".to_string(), content.clone());
    }
    if let Some(tool_call_id) = &message.tool_call_id {
        map.insert(
            "tool_call_id".to_string(),
            Value::String(tool_call_id.clone()),
        );
    }
    if let Some(tool_calls) = &message.tool_calls {
        map.insert(
            "tool_calls".to_string(),
            serde_json::to_value(tool_calls).unwrap_or(Value::Null),
        );
    }
    Value::Object(map)
}

fn load_sqlite(db_path: &Path, id: &str) -> Result<Vec<Message>> {
    if !valid_session_id(id) {
        return Err(BackendError::Session(format!("invalid session id: {id}")));
    }
    let literal = sql_text_literal(id);
    let found = hermes_persistence::bridge::read_sql(
        db_path,
        &format!("SELECT id FROM sessions WHERE id = {literal}"),
    )
    .map_err(sqlite_read_error)?;
    if !found.as_array().is_some_and(|rows| !rows.is_empty()) {
        return Err(BackendError::Session(format!(
            "sqlite session not found: {id}"
        )));
    }
    let rows = hermes_persistence::bridge::read_sql(
        db_path,
        &format!(
            "SELECT role, content, tool_call_id, tool_calls FROM messages \
             WHERE session_id = {literal} AND active = 1 ORDER BY id"
        ),
    )
    .map_err(sqlite_read_error)?;
    let Some(rows) = rows.as_array() else {
        return Err(BackendError::Session(
            "sqlite session read returned an unexpected shape".into(),
        ));
    };
    let mut messages = Vec::with_capacity(rows.len());
    for row in rows {
        let role = row
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Session("sqlite session row has no role".into()))?;
        let content = match row.get("content") {
            Some(Value::String(raw)) => Some(hermes_persistence::store::decode_content(raw)),
            Some(Value::Null) | None => None,
            _ => {
                return Err(BackendError::Session(
                    "sqlite session row has invalid content".into(),
                ));
            }
        };
        let tool_call_id = match row.get("tool_call_id") {
            Some(Value::String(value)) => Some(value.clone()),
            Some(Value::Null) | None => None,
            _ => {
                return Err(BackendError::Session(
                    "sqlite session row has invalid tool_call_id".into(),
                ));
            }
        };
        let tool_calls = match row.get("tool_calls") {
            Some(Value::String(raw)) => {
                Some(serde_json::from_str::<Vec<ToolCall>>(raw).map_err(|error| {
                    BackendError::Session(format!(
                        "sqlite session row has invalid tool_calls: {error}"
                    ))
                })?)
            }
            Some(Value::Null) | None => None,
            _ => {
                return Err(BackendError::Session(
                    "sqlite session row has invalid tool_calls".into(),
                ));
            }
        };
        messages.push(Message {
            role: role.to_string(),
            content,
            tool_calls,
            tool_call_id,
        });
    }
    Ok(messages)
}

fn list_sqlite(db_path: &Path) -> Result<Vec<String>> {
    let rows = hermes_persistence::bridge::read_sql(db_path, "SELECT id FROM sessions")
        .map_err(sqlite_read_error)?;
    let Some(rows) = rows.as_array() else {
        return Err(BackendError::Session(
            "sqlite session list returned an unexpected shape".into(),
        ));
    };
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Session("sqlite session row has no id".into()))?;
        ids.push(id.to_string());
    }
    ids.sort_unstable();
    Ok(ids)
}

/// Quote a string as a SQLite blob literal cast to TEXT. Byte-level hex
/// encoding means ids containing quotes or separators cannot become SQL.
fn sql_text_literal(value: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        hex.push(DIGITS[(byte >> 4) as usize] as char);
        hex.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    format!("CAST(X'{hex}' AS TEXT)")
}

fn now_epoch_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::FunctionCall;

    static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("hermes-session-{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn wire(messages: &[Message]) -> Value {
        serde_json::to_value(messages).expect("messages serialize")
    }

    #[test]
    fn session_id_validation() {
        assert!(valid_session_id("20260101T120000123"));
        assert!(!valid_session_id("../escape"));
        assert!(!valid_session_id(""));
    }

    #[test]
    fn sqlite_round_trip_and_schema_init() {
        let dir = temp_dir("roundtrip");
        let db = dir.join("state.db");
        let store = SessionStore::with_sqlite(dir.clone(), db.clone()).expect("sqlite store");
        let schema =
            hermes_persistence::bridge::read_sql(&db, "SELECT version FROM schema_version")
                .expect("schema readable");
        assert!(schema[0]["version"].as_i64().unwrap_or(0) > 0);

        let messages = vec![
            Message::text("system", "you are hermes"),
            Message::text("user", "hello"),
            Message {
                role: "assistant".to_string(),
                content: Some(json!([{"type": "text", "text": "hi"}])),
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: "echo".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            Message::tool("call_1".to_string(), "done".to_string()),
        ];
        store.save("sess-1", &messages).expect("save");
        let loaded = store.load("sess-1").expect("load");
        assert_eq!(wire(&loaded), wire(&messages));
        assert_eq!(store.list().expect("list"), vec!["sess-1".to_string()]);

        let count = hermes_persistence::bridge::read_sql(&db, "SELECT COUNT(*) AS n FROM messages")
            .expect("count");
        assert_eq!(count[0]["n"].as_i64(), Some(messages.len() as i64));

        // `save` replaces the transcript, as it does in JSON mode.
        store.save("sess-1", &messages[..2]).expect("re-save");
        let loaded = store.load("sess-1").expect("reload");
        assert_eq!(wire(&loaded), wire(&messages[..2]));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn json_default_is_unchanged() {
        let dir = temp_dir("json");
        let store = SessionStore::new(dir.clone()).expect("json store");
        let messages = vec![Message::text("user", "hello")];
        let path = store.save("json-1", &messages).expect("save");
        assert_eq!(path, dir.join("json-1.json"));

        let raw = fs::read_to_string(&path).expect("read");
        let payload: Value = serde_json::from_str(&raw).expect("json");
        assert_eq!(payload["version"], json!(1));
        assert_eq!(payload["id"], "json-1");
        assert!(
            payload["created_at"]
                .as_str()
                .is_some_and(|stamp| stamp.ends_with("+00:00"))
        );
        assert_eq!(payload["messages"], wire(&messages));
        assert_eq!(wire(&store.load("json-1").expect("load")), wire(&messages));
        assert_eq!(store.list().expect("list"), vec!["json-1".to_string()]);
        assert!(
            !dir.join("state.db").exists(),
            "JSON mode never creates a DB"
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupt_db_is_refused_and_never_returns_fake_messages() {
        let dir = temp_dir("corrupt-open");
        let db = dir.join("state.db");
        fs::write(&db, b"this is not a sqlite database").expect("garbage db");
        let error = match SessionStore::with_sqlite(dir.clone(), db.clone()) {
            Ok(_) => panic!("a corrupt db must be refused"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("corrupt") || error.to_string().contains("unreadable"),
            "{error}"
        );

        let live_dir = temp_dir("corrupt-live");
        let live_db = live_dir.join("state.db");
        let store = SessionStore::with_sqlite(live_dir.clone(), live_db.clone()).expect("store");
        store
            .save("sess-1", &[Message::text("user", "hi")])
            .expect("save");
        fs::write(&live_db, b"this is not a sqlite database").expect("corrupt live db");
        assert!(store.load("sess-1").is_err(), "load must fail closed");
        assert!(store.list().is_err(), "list must fail closed");
        assert!(store.save("sess-2", &[]).is_err(), "save must fail closed");
        fs::remove_dir_all(dir).ok();
        fs::remove_dir_all(live_dir).ok();
    }

    #[test]
    fn injected_db_path_prevents_cross_profile_leakage() {
        let dir_a = temp_dir("profile-a");
        let dir_b = temp_dir("profile-b");
        let db_a = dir_a.join("state.db");
        let db_b = dir_b.join("state.db");
        let a = SessionStore::with_sqlite(dir_a.clone(), db_a.clone()).expect("store a");
        let b = SessionStore::with_sqlite(dir_b.clone(), db_b.clone()).expect("store b");

        a.save("shared-id", &[Message::text("user", "A-only")])
            .expect("save a");
        b.save("shared-id", &[Message::text("user", "B-only")])
            .expect("save b");

        assert_eq!(
            a.load("shared-id").expect("load a")[0].text_content(),
            "A-only"
        );
        assert_eq!(
            b.load("shared-id").expect("load b")[0].text_content(),
            "B-only"
        );
        assert_eq!(a.list().expect("list a"), vec!["shared-id".to_string()]);
        assert_eq!(b.list().expect("list b"), vec!["shared-id".to_string()]);
        assert!(db_a.exists() && db_b.exists());
        for dir in [&dir_a, &dir_b] {
            let json_files = fs::read_dir(dir)
                .expect("dir")
                .filter_map(std::result::Result::ok)
                .filter(|entry| {
                    entry.path().extension().and_then(|ext| ext.to_str()) == Some("json")
                })
                .count();
            assert_eq!(json_files, 0, "SQLite mode must not write JSON transcripts");
        }
        fs::remove_dir_all(dir_a).ok();
        fs::remove_dir_all(dir_b).ok();
    }
}
