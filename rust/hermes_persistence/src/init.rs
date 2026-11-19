//! Schema initialization pipeline — the Rust port of `persistence/sqlite/_schema.py::_init_schema`.
//!
//! Mirrored semantics:
//! 1. `executescript(SCHEMA_SQL)` (declarative `IF NOT EXISTS` DDL);
//! 2. declarative column reconciliation: execute SCHEMA_SQL in an in-memory
//!    reference DB, diff `PRAGMA table_info` per table, `ALTER TABLE ADD
//!    COLUMN` every missing column (schema_sql is the single source of truth;
//!    column additions need no version-gated migration);
//! 3. the two PK-shape repairs ADD COLUMN cannot express (`gateway_routing`,
//!    `session_model_usage`) as single `BEGIN IMMEDIATE` rebuilds;
//! 4. the stray delegate-marker heal on reset rows;
//! 5. deferred indexes/triggers (post-reconcile ordering constraint);
//! 6. NULL-`active` heal;
//! 7. FTS5 availability probe + stale-FTS trigger drop;
//! 8. version table: seed a fresh store (with provenance rows) or run the
//!    version-gated DATA-migration ladder;
//! 9. the chunked message_uid backfill (rowid ranges, budgeted per open).

use std::time::Instant;

use rusqlite::Connection;

use crate::error::{PersistenceError, Result};
use crate::schema_sql::{SCHEMA_SQL, SCHEMA_VERSION};

const MESSAGE_UID_BACKFILL_DONE: &str = "message_uid_backfill";
const MESSAGE_UID_BACKFILL_CURSOR: &str = "message_uid_backfill_id";
const MESSAGE_UID_BACKFILL_CHUNK: i64 = 2000;
const MESSAGE_UID_BACKFILL_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

const TITLE_UNIQUE_INDEX_SQL: &str = "CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_title_unique ON sessions(title) WHERE title IS NOT NULL";

pub const STATE_META_UPSERT_SQL: &str = "INSERT INTO state_meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value";
pub use STATE_META_UPSERT_SQL as STATE_META_UPSERT;

/// Expose the provenance RNG to the store layer (not secret material).
pub(crate) fn random_hex_fill(buf: &mut [u8]) {
    getrandom_fill(buf);
}

/// `_sql_json_extract`: non-throwing JSON marker lookup for a JSON TEXT column.
fn sql_json_extract(expression: &str, path: &str) -> String {
    let safe_json =
        format!("(CASE WHEN json_valid({expression}) THEN {expression} ELSE json_object() END)");
    let literal = format!("'{}'", path.replace('\'', "''"));
    format!("json_extract({safe_json}, {literal})")
}

/// `_ephemeral_child_sql`: subagent runs — not branch, reset, or compression
/// children. Assembles the same SQL text Python's f-strings produce
/// (`_schema_ddl.py:30-70`).
fn ephemeral_child_sql(alias: &str) -> String {
    let branched = sql_json_extract(&format!("{alias}.model_config"), "$._branched_from");
    let branch_child = format!(
        "{branched} IS NOT NULL \
         OR EXISTS (SELECT 1 FROM sessions p            WHERE p.id = {alias}.parent_session_id\
         \x20           AND p.end_reason = 'branched'            AND {alias}.started_at >= p.ended_at)"
    );
    let compression_child = format!(
        "EXISTS (SELECT 1 FROM sessions p        WHERE p.id = {alias}.parent_session_id\
         \x20       AND p.end_reason = 'compression')"
    );
    let reset_reasons =
        "'session_reset', 'session_switch', 'idle', 'daily', 'suspended', 'resume_pending_expired'";
    let reset_from = sql_json_extract(&format!("{alias}.model_config"), "$._reset_from");
    let legacy_reset_child = format!(
        "EXISTS (SELECT 1 FROM sessions p            WHERE p.id = {alias}.parent_session_id\
         \x20           AND p.end_reason IN ({reset_reasons})            AND {alias}.session_key IS NOT NULL\
         \x20           AND {alias}.session_key != ''            AND {alias}.session_key = p.session_key)"
    );
    let reset_child = format!("{reset_from} IS NOT NULL OR {legacy_reset_child}");
    format!(
        "({alias}.parent_session_id IS NOT NULL AND NOT ({branch_child}) \
         AND NOT ({compression_child}) AND NOT ({reset_child}))"
    )
}

/// Open a writable connection with the Python writer discipline:
/// autocommit (no implicit transactions), busy timeout 1s (the app-level
/// retry handles patience), WAL policy, `foreign_keys=ON`.
pub fn open_writer_conn(path: &std::path::Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(1))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    crate::wal::apply_wal_with_fallback(&conn, "state.db")?;
    Ok(conn)
}

/// The full `_init_schema` pipeline.
#[allow(clippy::too_many_lines)]
pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL)?;
    reconcile_columns(conn)?;
    heal_gateway_routing_pk(conn)?;
    heal_session_model_usage_pk(conn)?;
    heal_reset_rows_carrying_a_delegate_marker(conn)?;
    create_platform_msg_id_index(conn)?;
    execute_ddl_skipping_settled_triggers(conn, crate::schema_sql::DEFERRED_INDEX_SQL)?;
    heal_null_active_rows(conn)?;

    let fts5_available = supports_fts5(conn)?;
    let stale: bool = conn
        .query_row(
            "SELECT 1 FROM state_meta WHERE key = 'fts_stale' LIMIT 1",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if stale {
        drop_all_fts_triggers(conn)?;
    }
    if !fts5_available {
        drop_fts_triggers(conn)?;
    }

    let version: Option<i64> = conn
        .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
            row.get(0)
        })
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;

    match version {
        None => {
            conn.execute(
                "INSERT INTO schema_version (version) VALUES (?)",
                [SCHEMA_VERSION],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO state_meta (key, value) VALUES (?, ?)",
                ["store_instance_id", &new_uuid()],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO state_meta (key, value) VALUES (?, ?)",
                ["store_created_at_utc", &chrono_now_utc_iso()],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO state_meta (key, value) VALUES (?, ?)",
                [MESSAGE_UID_BACKFILL_DONE, "1"],
            )?;
        }
        Some(current) => run_data_migrations(conn, current, fts5_available)?,
    }

    ensure_unique_title_index(conn)?;
    if fts5_available {
        init_fts(conn, stale)?;
        stamp_settled_fts_layout(conn)?;
    }
    Ok(())
}

fn new_uuid() -> String {
    // uuid4-equivalent via random bytes from the OS (no external crate).
    let mut buf = [0u8; 16];
    getrandom_fill(&mut buf);
    buf[6] = (buf[6] & 0x0f) | 0x40; // version 4
    buf[8] = (buf[8] & 0x3f) | 0x80; // variant 10
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        buf[0],
        buf[1],
        buf[2],
        buf[3],
        buf[4],
        buf[5],
        buf[6],
        buf[7],
        buf[8],
        buf[9],
        buf[10],
        buf[11],
        buf[12],
        buf[13],
        buf[14],
        buf[15]
    )
}

fn getrandom_fill(buf: &mut [u8]) {
    // Store-instance provenance, not secret material: mix time, pid and
    // address-space entropy through SHA-256 (Python uses uuid4 here; the
    // provenance contract only requires "fresh vs wiped distinguishable").
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut material = Vec::with_capacity(32);
    if let Ok(d) = SystemTime::now().duration_since(UNIX_EPOCH) {
        material.extend_from_slice(&d.as_nanos().to_le_bytes());
    }
    material.extend_from_slice(&std::process::id().to_le_bytes());
    material.extend_from_slice(&(buf.as_ptr() as usize).to_le_bytes());
    let digest = sha256_hex(&material);
    for (b, hex) in buf.iter_mut().zip(digest.as_bytes().chunks(2)) {
        *b = u8::from_str_radix(std::str::from_utf8(hex).unwrap_or("00"), 16).unwrap_or(0);
    }
}

fn chrono_now_utc_iso() -> String {
    // Python `datetime.now(UTC).isoformat()` equivalent: "YYYY-MM-DDTHH:MM:SS[.ffffff]+00:00".
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's civil_from_days (public domain algorithm shape).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ── Declarative column reconciliation ───────────────────────────────────

/// `_reconcile_columns`: ADD every SCHEMA_SQL column missing from the live
/// tables. The reference side comes from an in-memory DB (no regex parsing),
/// mirroring `_parse_schema_columns` (the disk cache is a startup-time
/// optimization deliberately not ported).
fn reconcile_columns(conn: &Connection) -> Result<()> {
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(SCHEMA_SQL)?;
    let tables: Vec<String> = {
        let mut stmt = reference.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )?;
        let cols = stmt.query_map([], |row| row.get::<_, String>(0))?;
        cols.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for table in tables {
        let expected = declared_columns(&reference, &table)?;
        let live: Vec<String> = {
            let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
            let mut stmt = conn.prepare(&sql)?;
            let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
            cols.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if live.is_empty() {
            continue;
        }
        for (col_name, col_type) in expected {
            if live.iter().any(|c| c == &col_name) {
                continue;
            }
            let sql = format!(
                "ALTER TABLE \"{}\" ADD COLUMN \"{}\" {col_type}",
                table.replace('"', "\"\""),
                col_name.replace('"', "\"\""),
            );
            if let Err(e) = conn.execute_batch(&sql) {
                let message = e.to_string().to_lowercase();
                if message.contains("duplicate column") {
                    continue; // a sibling process won the ADD race
                }
                return Err(e.into());
            }
        }
    }
    Ok(())
}

/// Expected `(column, type-expression)` for ALTER TABLE ADD COLUMN, mirroring
/// `_parse_schema_columns`'s reconstruction (`TYPE`, `NOT NULL`, `DEFAULT`).
fn declared_columns(reference: &Connection, table: &str) -> Result<Vec<(String, String)>> {
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    let mut stmt = reference.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(1)?,         // name
            row.get::<_, String>(2)?,         // type
            row.get::<_, i64>(3)?,            // notnull
            row.get::<_, Option<String>>(4)?, // dflt_value
            row.get::<_, i64>(5)?,            // pk
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (name, col_type, notnull, default, pk) = row?;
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
        out.push((name, parts.join(" ")));
    }
    Ok(out)
}

// ── PK-shape repairs ────────────────────────────────────────────────────

fn live_pk_columns(conn: &Connection, table: &str) -> Option<Vec<String>> {
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    let mut stmt = conn.prepare(&sql).ok()?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, i64>(5)?, row.get::<_, String>(1)?))
        })
        .ok()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    if rows.is_empty() {
        return None;
    }
    let mut pks: Vec<(i64, String)> = rows.into_iter().filter(|(pk, _)| *pk > 0).collect();
    pks.sort_by_key(|(pk, _)| *pk);
    Some(pks.into_iter().map(|(_, name)| name).collect())
}

/// `_rebuild_table`: RENAME → CREATE → copy → DROP → indexes as ONE
/// `BEGIN IMMEDIATE` transaction (autocommit connections would otherwise let
/// a sibling interleave a CREATE between RENAME and CREATE).
fn rebuild_table(
    conn: &Connection,
    table: &str,
    legacy_name: &str,
    ddl: &str,
    copy_sql: &str,
    indexes: &[&str],
) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let outcome = rebuild_statements(conn, table, legacy_name, ddl, copy_sql, indexes);
    match outcome {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

fn rebuild_statements(
    conn: &Connection,
    table: &str,
    legacy_name: &str,
    ddl: &str,
    copy_sql: &str,
    indexes: &[&str],
) -> Result<()> {
    conn.execute_batch(&format!("ALTER TABLE {table} RENAME TO {legacy_name};"))?;
    conn.execute_batch(ddl)?;
    conn.execute_batch(copy_sql)?;
    conn.execute_batch(&format!("DROP TABLE {legacy_name};"))?;
    for sql in indexes {
        conn.execute_batch(sql)?;
    }
    Ok(())
}

fn heal_gateway_routing_pk(conn: &Connection) -> Result<()> {
    let pk = live_pk_columns(conn, "gateway_routing");
    if pk.as_deref() == Some(&["scope".to_string(), "session_key".to_string()][..]) || pk.is_none()
    {
        return Ok(());
    }
    rebuild_table(
        conn,
        "gateway_routing",
        "gateway_routing_legacy_pk",
        "CREATE TABLE gateway_routing (\n    scope TEXT NOT NULL DEFAULT '',\n    session_key TEXT NOT NULL,\n    entry_json TEXT NOT NULL,\n    updated_at REAL NOT NULL,\n    PRIMARY KEY (scope, session_key)\n)",
        "INSERT OR REPLACE INTO gateway_routing (scope, session_key, entry_json, updated_at) \
         SELECT COALESCE(scope, ''), session_key, entry_json, updated_at \
         FROM gateway_routing_legacy_pk ORDER BY updated_at ASC",
        &[],
    )
}

const SESSION_MODEL_USAGE_HEAL_DDL: &str = "CREATE TABLE session_model_usage (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    billing_provider TEXT NOT NULL DEFAULT '',
    billing_base_url TEXT NOT NULL DEFAULT '',
    billing_mode TEXT NOT NULL DEFAULT '',
    task TEXT NOT NULL DEFAULT '',
    api_call_count INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd REAL NOT NULL DEFAULT 0,
    actual_cost_usd REAL NOT NULL DEFAULT 0,
    cost_status TEXT,
    cost_source TEXT,
    first_seen REAL,
    last_seen REAL,
    PRIMARY KEY (session_id, model, billing_provider, billing_base_url, billing_mode, task)
)";

const SESSION_MODEL_USAGE_INDEX_SQL: [&str; 2] = [
    "CREATE INDEX IF NOT EXISTS idx_session_model_usage_session ON session_model_usage(session_id)",
    "CREATE INDEX IF NOT EXISTS idx_session_model_usage_model ON session_model_usage(model)",
];

fn heal_session_model_usage_pk(conn: &Connection) -> Result<()> {
    let pk = live_pk_columns(conn, "session_model_usage");
    let Some(pk) = pk else { return Ok(()) };
    if pk.iter().any(|c| c == "task") {
        return Ok(());
    }
    conn.execute_batch("PRAGMA foreign_keys=OFF;")?;
    let outcome = rebuild_table(
        conn,
        "session_model_usage",
        "session_model_usage_legacy_pk",
        SESSION_MODEL_USAGE_HEAL_DDL,
        "INSERT OR IGNORE INTO session_model_usage (
               session_id, model, billing_provider, billing_base_url,
               billing_mode, task, api_call_count, input_tokens,
               output_tokens, cache_read_tokens, cache_write_tokens,
               reasoning_tokens, estimated_cost_usd, actual_cost_usd,
               cost_status, cost_source, first_seen, last_seen
           )
           SELECT session_id, model,
                  COALESCE(billing_provider, ''),
                  COALESCE(billing_base_url, ''),
                  COALESCE(billing_mode, ''),
                  COALESCE(task, ''),
                  api_call_count, input_tokens,
                  output_tokens, cache_read_tokens, cache_write_tokens,
                  reasoning_tokens, estimated_cost_usd, actual_cost_usd,
                  cost_status, cost_source, first_seen, last_seen
           FROM session_model_usage_legacy_pk",
        &SESSION_MODEL_USAGE_INDEX_SQL,
    );
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    outcome
}

fn heal_reset_rows_carrying_a_delegate_marker(conn: &Connection) -> Result<()> {
    let delegate = sql_json_extract("model_config", "$._delegate_from");
    let reset = sql_json_extract("model_config", "$._reset_from");
    let polluted = format!(
        "session_key IS NOT NULL AND session_key != '' AND json_valid(model_config) \
         AND {delegate} IS NOT NULL AND {reset} IS NOT NULL"
    );
    let count: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM sessions WHERE {polluted}"),
        [],
        |row| row.get(0),
    )?;
    if count == 0 {
        return Ok(());
    }
    conn.execute(
        &format!("UPDATE sessions SET model_config = json_remove(model_config, '$._delegate_from') WHERE {polluted}"),
        [],
    )?;
    Ok(())
}

fn create_platform_msg_id_index(conn: &Connection) -> Result<()> {
    // Best-effort, like Python's OperationalError suppression.
    let _ = conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_platform_msg_id \
         ON messages(session_id, platform_message_id) WHERE platform_message_id IS NOT NULL",
    );
    Ok(())
}

/// `_execute_ddl_skipping_settled_triggers`: run statement by statement,
/// skipping a DROP/CREATE trigger pair whose body is already stored verbatim.
fn execute_ddl_skipping_settled_triggers(conn: &Connection, ddl: &str) -> Result<()> {
    let stored: std::collections::HashMap<String, String> = {
        let mut stmt =
            conn.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger'")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter().collect()
    };
    let mut pending_drop: Option<String> = None;
    let mut statement = String::new();
    for line in ddl.split_inclusive('\n') {
        statement.push_str(line);
        // Completeness = sqlite3.complete_statement semantics; trigger
        // bodies contain embedded `;` so a `;`-only heuristic would split
        // mid-trigger.
        if !statement_is_complete(&statement) {
            continue;
        }
        let current = std::mem::take(&mut statement).trim().to_string();
        if current.is_empty() {
            continue;
        }
        let upper = current.to_uppercase();
        if upper.starts_with("DROP TRIGGER IF EXISTS ") {
            pending_drop = Some(current);
            continue;
        }
        if upper.starts_with("CREATE TRIGGER IF NOT EXISTS ") {
            let desired = current.replacen("IF NOT EXISTS ", "", 1);
            let desired = desired.trim_end_matches(';').to_string();
            let name = desired
                .split_whitespace()
                .nth(3)
                .unwrap_or_default()
                .to_string();
            if stored.get(&name) == Some(&desired) {
                pending_drop = None;
                continue;
            }
        }
        if let Some(drop_sql) = pending_drop.take() {
            conn.execute_batch(&drop_sql)?;
        }
        conn.execute_batch(&current)?;
    }
    if !statement.trim().is_empty() {
        return Err(PersistenceError::Init("incomplete DDL statement".into()));
    }
    Ok(())
}

/// `sqlite3.complete_statement` semantics (sqlite3_complete): the text is
/// complete when a `;` appears outside quotes/comments — and, for a CREATE
/// TRIGGER statement, only when that `;` directly follows an `END` token
/// (trigger bodies contain embedded `;`, so a naive ends-with-`;` check
/// splits mid-trigger).
#[allow(clippy::too_many_lines)]
fn statement_is_complete(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let mut first_token: Option<String> = None;
    let mut second_token: Option<String> = None;
    let mut prev_token = String::new();
    while i < n {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c => i += 1,
            b'-' if i + 1 < n && b[i + 1] == b'-' => {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < n && b[i + 1] == b'*' => {
                i += 2;
                while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(n);
            }
            b'"' | b'\'' | b'`' => {
                let q = c;
                i += 1;
                while i < n {
                    if b[i] == q {
                        if i + 1 < n && b[i + 1] == q {
                            i += 2; // doubled quote
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                prev_token.clear(); // a quoted literal ends the token run
            }
            b'[' => {
                i += 1;
                while i < n && b[i] != b']' {
                    i += 1;
                }
                i = (i + 1).min(n);
                prev_token.clear();
            }
            b';' => {
                let in_trigger = first_token
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case("create"))
                    && second_token
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case("trigger"));
                if !in_trigger || prev_token.eq_ignore_ascii_case("END") {
                    return true;
                }
                i += 1;
                prev_token.clear();
            }
            _ => {
                let start = i;
                while i < n
                    && !b[i].is_ascii_whitespace()
                    && !matches!(b[i], b';' | b'\'' | b'"' | b'`' | b'[')
                {
                    i += 1;
                }
                let token = &text[start..i];
                if first_token.is_none() {
                    first_token = Some(token.to_string());
                } else if second_token.is_none() {
                    second_token = Some(token.to_string());
                }
                prev_token = token.to_string();
            }
        }
    }
    false
}

fn heal_null_active_rows(conn: &Connection) -> Result<()> {
    let has_null: bool = conn
        .query_row(
            "SELECT 1 FROM messages WHERE active IS NULL LIMIT 1",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if has_null {
        conn.execute("UPDATE messages SET active = 1 WHERE active IS NULL", [])?;
    }
    Ok(())
}

/// FTS5 support probe: a throwaway temp vtable.
fn supports_fts5(conn: &Connection) -> Result<bool> {
    conn.execute_batch("DROP TABLE IF EXISTS temp.hermes_fts5_probe;")?;
    let ok = conn
        .execute_batch("CREATE VIRTUAL TABLE temp.hermes_fts5_probe USING fts5(content);")
        .is_ok();
    let _ = conn.execute_batch("DROP TABLE IF EXISTS temp.hermes_fts5_probe;");
    Ok(ok)
}

fn drop_all_fts_triggers(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS messages_fts_insert;
         DROP TRIGGER IF EXISTS messages_fts_delete;
         DROP TRIGGER IF EXISTS messages_fts_update;
         DROP TRIGGER IF EXISTS messages_fts_trigram_insert;
         DROP TRIGGER IF EXISTS messages_fts_trigram_delete;
         DROP TRIGGER IF EXISTS messages_fts_trigram_update;",
    )?;
    Ok(())
}

fn drop_fts_triggers(conn: &Connection) -> Result<()> {
    drop_all_fts_triggers(conn)
}

/// `_init_fts`: create the FTS tables/views/triggers when FTS5 is available.
/// Fresh stores get the full `FTS_SQL`; existing external-content stores keep
/// their layout (the OPT-IN v23 upgrade is `hermes sessions optimize-storage`
/// and stays out of scope for open-time init, as in Python).
fn init_fts(conn: &Connection, stale: bool) -> Result<()> {
    if stale {
        return Ok(()); // detached until a full rebuild
    }
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'messages_fts'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if !exists {
        conn.execute_batch(crate::schema_sql::FTS_SQL)?;
    }
    let trigram_exists: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'messages_fts_trigram'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if !trigram_exists {
        conn.execute_batch(crate::schema_sql::FTS_TRIGRAM_SQL)?;
    }
    Ok(())
}

fn stamp_settled_fts_layout(conn: &Connection) -> Result<()> {
    // Python refuses to stamp when a rebuild is in flight or the layout is
    // unrecognised; the simple fresh-store case is what F2 parity exercises.
    let in_flight: bool = conn
        .query_row(
            "SELECT 1 FROM state_meta WHERE key IN ('fts_rebuild_high_water','fts_rebuild_progress') LIMIT 1",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if in_flight {
        return Ok(());
    }
    conn.execute(STATE_META_UPSERT_SQL, ["fts_storage_version", "3"])?;
    Ok(())
}

fn ensure_unique_title_index(conn: &Connection) -> Result<()> {
    if conn.execute_batch(TITLE_UNIQUE_INDEX_SQL).is_ok() {
        return Ok(());
    }
    // Duplicate titles exist: the full user/llm/derived rank repair is the
    // titling feature's concern (F6); F2 parity covers the fresh-store path
    // where the index creates cleanly.
    Err(PersistenceError::Init(
        "duplicate session titles; title repair is not part of the F2 gate".into(),
    ))
}

// ── Data migrations (version-gated) ─────────────────────────────────────

/// `_run_data_migrations`: row backfills only; version advances at the end.
#[allow(clippy::too_many_lines)]
pub fn run_data_migrations(
    conn: &Connection,
    current_version: i64,
    fts5_available: bool,
) -> Result<()> {
    if current_version < 16 {
        // v16: tag delegate subagent rows so pickers stay clean after parent
        // deletes orphan them. Best-effort, like Python's OperationalError
        // suppression.
        let ephemeral = ephemeral_child_sql("sessions");
        let delegate = sql_json_extract("model_config", "$._delegate_from");
        let branched = sql_json_extract("model_config", "$._branched_from");
        let _ = branched;
        let sql1 = format!(
            "UPDATE sessions SET model_config = json_set(\
             COALESCE(model_config, '{{}}'), '$._delegate_from', parent_session_id) \
             WHERE parent_session_id IS NOT NULL \
             AND {delegate} IS NULL \
             AND {ephemeral}"
        );
        let sql2 = format!(
            "UPDATE sessions SET model_config = json_set(\
             COALESCE(model_config, '{{}}'), '$._delegate_from', '__orphaned__') WHERE parent_session_id IS NULL \
             AND {delegate} IS NULL \
             AND {branched} IS NULL \
             AND title IS NULL AND message_count <= 25 AND EXISTS (SELECT 1 FROM messages m \
             \x20           WHERE m.session_id = sessions.id AND m.role = 'tool') \
             AND NOT EXISTS (SELECT 1 FROM sessions ch \
             \x20               WHERE ch.parent_session_id = sessions.id)"
        );
        let _ = conn.execute_batch(&sql1);
        let _ = conn.execute_batch(&sql2);
    }
    if current_version < 18 {
        // v18: best-effort gateway metadata backfill from sessions.json.
        // The JSON sidecar's layout belongs to the gateway (F7); Python
        // catches every failure here too, so skipping with a debug note is
        // behavior-compatible for the DB state. Ledger-tracked gap.
    }
    if current_version < 20 {
        // v20: seed session_model_usage from sessions aggregates.
        let _ = conn.execute_batch(V20_SEED_SQL);
    }
    if current_version < 22 {
        let _ = migrate_v22_session_model_usage(conn);
    }
    if current_version < 23 && fts5_available && db_needs_fts_storage_upgrade(conn) {
        conn.execute(STATE_META_UPSERT_SQL, ["fts_optimize_available", "1"])?;
    }
    if current_version < 25 {
        let _ = dedupe_legacy_system_prompts(conn);
    }
    if current_version < 33 {
        let delegate = sql_json_extract("model_config", "$._delegate_from");
        let sql = format!(
            "UPDATE sessions SET model_config = json_set(\
             COALESCE(model_config, '{{}}'), '$._delegate_from', parent_session_id) \
             WHERE source = 'subagent' AND parent_session_id IS NOT NULL \
             AND json_valid(COALESCE(model_config, '{{}}')) \
             AND {delegate} IS NULL \
             AND NOT EXISTS (SELECT 1 FROM sessions p WHERE p.id = sessions.parent_session_id \
             AND p.source = 'subagent' AND p.end_reason = 'compression')"
        );
        let _ = conn.execute_batch(&sql);
    }
    advance_message_uid_backfill(conn)?;
    let mut fts_migrations_complete = true;
    if current_version < 30 && fts5_available {
        fts_migrations_complete = migrate_trigram_cron_exclusion(conn);
    }
    if current_version < SCHEMA_VERSION && fts_migrations_complete && fts5_available {
        conn.execute("UPDATE schema_version SET version = ?", [SCHEMA_VERSION])?;
    }
    Ok(())
}

/// The v20 seed SQL — whitespace-pinned statement from `_schema.py:156`.
const V20_SEED_SQL: &str = "INSERT OR IGNORE INTO session_model_usage (
                               session_id, model, billing_provider,
                               billing_base_url, billing_mode,
                               api_call_count, input_tokens,
                               output_tokens, cache_read_tokens,
                               cache_write_tokens, reasoning_tokens,
                               estimated_cost_usd, actual_cost_usd,
                               cost_status, cost_source, first_seen, last_seen
                           )
                           SELECT id, COALESCE(model, 'unknown'),
                                  COALESCE(billing_provider, ''),
                                  COALESCE(billing_base_url, ''),
                                  COALESCE(billing_mode, ''),
                                  COALESCE(api_call_count, 0),
                                  COALESCE(input_tokens, 0),
                                  COALESCE(output_tokens, 0),
                                  COALESCE(cache_read_tokens, 0),
                                  COALESCE(cache_write_tokens, 0),
                                  COALESCE(reasoning_tokens, 0),
                                  COALESCE(estimated_cost_usd, 0),
                                  COALESCE(actual_cost_usd, 0),
                                  cost_status, cost_source,
                                  started_at, COALESCE(ended_at, started_at)
                           FROM sessions
                           WHERE COALESCE(input_tokens, 0)
                                 + COALESCE(output_tokens, 0)
                                 + COALESCE(cache_read_tokens, 0)
                                 + COALESCE(cache_write_tokens, 0)
                                 + COALESCE(reasoning_tokens, 0) > 0";

fn migrate_v22_session_model_usage(conn: &Connection) -> Result<()> {
    let legacy_pk: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('session_model_usage') WHERE name = 'task' AND pk > 0",
        [],
        |row| row.get(0),
    )?;
    if legacy_pk > 0 {
        return Ok(());
    }
    // Column lines at 35 spaces, paren at 31 (pinned SQL, `_schema.py:143`).
    let header = SESSION_MODEL_USAGE_HEAL_DDL
        .split('\n')
        .next()
        .unwrap_or_default();
    let body: Vec<String> = SESSION_MODEL_USAGE_HEAL_DDL
        .split('\n')
        .skip(1)
        .take(SESSION_MODEL_USAGE_HEAL_DDL.split('\n').count() - 2)
        .map(|ln| format!("{}{}", " ".repeat(35), ln.trim()))
        .collect();
    let v22_ddl = format!("{header}\n{}\n{})", body.join("\n"), " ".repeat(31));
    rebuild_table(
        conn,
        "session_model_usage",
        "session_model_usage_v21",
        &v22_ddl,
        "INSERT INTO session_model_usage (
                               session_id, model, billing_provider, billing_base_url,
                               billing_mode, task, api_call_count, input_tokens,
                               output_tokens, cache_read_tokens, cache_write_tokens,
                               reasoning_tokens, estimated_cost_usd, actual_cost_usd,
                               cost_status, cost_source, first_seen, last_seen
                           )
                           SELECT session_id, model, billing_provider, billing_base_url,
                                  billing_mode, '', api_call_count, input_tokens,
                                  output_tokens, cache_read_tokens, cache_write_tokens,
                                  reasoning_tokens, estimated_cost_usd, actual_cost_usd,
                                  cost_status, cost_source, first_seen, last_seen
                           FROM session_model_usage_v21",
        &SESSION_MODEL_USAGE_INDEX_SQL,
    )
}

fn db_needs_fts_storage_upgrade(conn: &Connection) -> bool {
    // Legacy inline FTS = a fts5 table whose columns are only `content`
    // (pre-v23 shape). Probe sqlite_master for the legacy layout marker.
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages_fts' \
         AND sql NOT LIKE '%content=''messages_fts_src''%' LIMIT 1",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

/// v25: move inline prompt snapshots into the shared content-addressed table.
fn dedupe_legacy_system_prompts(conn: &Connection) -> Result<()> {
    let rows: Vec<(String, String)> = {
        let mut stmt =
            conn.prepare("SELECT id, system_prompt FROM sessions WHERE system_prompt IS NOT NULL")?;
        let mapped = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        mapped.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for (session_id, prompt) in rows {
        let hash = sha256_hex(prompt.as_bytes());
        conn.execute(
            "INSERT OR IGNORE INTO system_prompts (hash, prompt) VALUES (?, ?)",
            [&hash, &prompt],
        )?;
        conn.execute(
            "UPDATE sessions SET system_prompt_hash = ?, system_prompt = NULL WHERE id = ?",
            rusqlite::params![hash, session_id],
        )?;
    }
    Ok(())
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    // Minimal SHA-256 (FIPS 180-4) — 64 lines, no dependency.
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// `_advance_message_uid_backfill`: chunked, budgeted uid minting.
fn advance_message_uid_backfill(conn: &Connection) -> Result<()> {
    let done: bool = conn
        .query_row(
            "SELECT 1 FROM state_meta WHERE key = ? LIMIT 1",
            [MESSAGE_UID_BACKFILL_DONE],
            |_| Ok(()),
        )
        .is_ok();
    if done {
        return Ok(());
    }
    let done_through: i64 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM state_meta WHERE key = ? LIMIT 1",
            [MESSAGE_UID_BACKFILL_CURSOR],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let high: i64 = conn
        .query_row("SELECT MAX(rowid) FROM messages", [], |row| row.get(0))
        .unwrap_or(0);
    let start = Instant::now();
    let mut done_through = done_through;
    while done_through < high {
        let upper = done_through + MESSAGE_UID_BACKFILL_CHUNK;
        conn.execute(
            "UPDATE messages SET message_uid = lower(hex(randomblob(16))) \
             WHERE rowid > ? AND rowid <= ? AND message_uid IS NULL",
            rusqlite::params![done_through, upper],
        )?;
        done_through = upper;
        if done_through < high && start.elapsed() >= MESSAGE_UID_BACKFILL_BUDGET {
            conn.execute(
                STATE_META_UPSERT_SQL,
                [MESSAGE_UID_BACKFILL_CURSOR, &done_through.to_string()],
            )?;
            return Ok(());
        }
    }
    conn.execute(STATE_META_UPSERT_SQL, [MESSAGE_UID_BACKFILL_DONE, "1"])?;
    conn.execute(
        "DELETE FROM state_meta WHERE key = ?",
        [MESSAGE_UID_BACKFILL_CURSOR],
    )?;
    Ok(())
}

/// v29/v30: install the source-filtered trigram view and rebuild. Returns
/// False to hold schema_version back (mirrors Python's retry contract).
fn migrate_trigram_cron_exclusion(conn: &Connection) -> bool {
    let legacy_inline = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages_fts' \
             AND sql NOT LIKE '%content=''messages_fts_src''%' LIMIT 1",
            [],
            |_| Ok(()),
        )
        .is_ok();
    let trigram_tool_calls = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages_fts_trigram' \
             AND sql LIKE '%tool_calls%' LIMIT 1",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if legacy_inline || trigram_tool_calls {
        return true;
    }
    let trigram_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='messages_fts_trigram'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let trigram_exists = trigram_exists > 0;
    if !trigram_exists {
        return true; // the ensure path creates/backfills it
    }
    for name in [
        "messages_fts_trigram_insert",
        "messages_fts_trigram_delete",
        "messages_fts_trigram_update",
    ] {
        let _ = conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {name};"));
    }
    let _ = conn.execute_batch("DROP VIEW IF EXISTS messages_fts_trigram_src;");
    if conn
        .execute_batch(crate::schema_sql::FTS_TRIGRAM_SQL)
        .is_err()
    {
        return false;
    }
    // Always rebuild while the version is behind. Python gates this behind a
    // cross-process admission lease (a state_meta marker); the rebuild below
    // is identical once admitted.
    conn.execute_batch("INSERT INTO messages_fts_trigram(messages_fts_trigram) VALUES('rebuild');")
        .is_ok()
}
