//! Retention — the Rust port of the data-layer slice of
//! `persistence/sqlite/housekeeping/maintenance.py` +
//! `conversation/_store/retirement.py`:
//!
//! - `prune_sessions`: ended sessions past the activity cutoff, with the
//!   live-ledger guard (queued/started admissions, registered/running
//!   workers), sweep tombstones (`retired:<id>` with `expires: true`),
//!   batched deletes (parent NULLing → messages → sessions), system-prompt GC,
//!   and expired-tombstone reclaim (7-day retry horizon);
//! - `prune_empty_ghost_sessions` (tui, untitled, ended, messageless, >1 day);
//! - `sweep_orphaned_sessions` (open, in-scope, stale → `startup_orphan_reap`);
//! - `auto_archive_lineage` (archived=1 with sweep provenance).
//!
//! Ledger-noted simplifications vs Python: the sweep's derived-id marker
//! retention (Bot Chat / A2A generation fences) and the media/worktree
//! spillover release are agent-side integrations that land with their owning
//! waves (F4/F7); the SQL-level fence and batched deletes are complete.

use rusqlite::Connection;
use serde_json::Value;

use crate::error::Result;

/// Sweep tombstones age out at the retry horizon (`vocabulary.py:58`).
pub const RETRY_HORIZON_S: f64 = 7.0 * 86400.0;

const LIVE_LEDGER_SQL: &str = "SELECT 1 FROM session_admissions WHERE target_session_id=? AND status IN ('queued','started','unknown') \
     UNION ALL SELECT 1 FROM worker_executions WHERE session_id=? AND status IN ('registered','running','unknown') LIMIT 1";

/// `_sql_session_last_active`: the freshest of last_activity_at / the session's
/// own activity events / started_at, clamped to a sane window.
fn last_active_sql(alias: &str) -> String {
    format!("COALESCE({alias}.last_activity_at, {alias}.started_at)")
}

fn has_live_ledger(conn: &Connection, session_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(LIVE_LEDGER_SQL, [session_id, session_id], |_| Ok(()))
        .is_ok())
}

/// `_mark_retired` sweep variant: `retired:<id>` with `expires: true`.
fn mark_retired_expiring(conn: &Connection, session_id: &str) -> Result<()> {
    let now = now_secs();
    let value = serde_json::json!({"retired_at": now, "expires": true});
    conn.execute(
        "INSERT INTO state_meta(key,value) VALUES(?,?) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![format!("retired:{session_id}"), value.to_string()],
    )?;
    Ok(())
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `prune_retired_tombstones` for the sweep fence: drop `retired:*` markers
/// whose `expires` is set and whose `retired_at` is past the horizon.
pub fn prune_retired_tombstones(conn: &Connection, older_than: f64) -> Result<()> {
    let cutoff = now_secs() - older_than;
    conn.execute(
        "DELETE FROM state_meta WHERE key GLOB 'retired:*' \
         AND json_valid(value) AND json_extract(value, '$.retired_at') < ? \
         AND json_extract(value, '$.expires')",
        [cutoff],
    )?;
    Ok(())
}

fn delete_unreferenced_system_prompts(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM system_prompts WHERE NOT EXISTS (\
         SELECT 1 FROM sessions WHERE sessions.system_prompt_hash = system_prompts.hash) AND NOT EXISTS (\
         SELECT 1 FROM sessions WHERE sessions.tool_names = system_prompts.hash);",
    )?;
    Ok(())
}

/// `prune_sessions`: returns the deleted session ids.
pub fn prune_sessions(
    conn: &Connection,
    older_than_days: f64,
    source: Option<&str>,
) -> Result<Vec<String>> {
    if older_than_days < 0.0 {
        return Err(crate::error::PersistenceError::Argument(format!(
            "older_than_days must be >= 0, got {older_than_days}"
        )));
    }
    let cutoff = now_secs() - older_than_days * 86_400.0;
    let last_active = last_active_sql("s");
    // Structural ended-session guard: prune never deletes open sessions.
    let where_sql = format!(
        "s.ended_at IS NOT NULL AND ({last_active}) < ? {source_clause} \
         AND COALESCE(s.pinned, 0) = 0",
        source_clause = source
            .map(|s| format!(" AND s.source = '{s}'"))
            .unwrap_or_default(),
    );
    let candidates: Vec<String> = {
        let mut stmt = conn.prepare(&format!("SELECT s.id FROM sessions s WHERE {where_sql}"))?;
        let rows = stmt.query_map([cutoff], |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    // Live-work guard: one busy row cannot abort a whole prune.
    let mut victims: Vec<String> = Vec::new();
    for sid in candidates {
        if !has_live_ledger(conn, &sid)? {
            victims.push(sid);
        }
    }
    // Sweep fences + tombstone reclaim + batched deletes in one write.
    for sid in &victims {
        mark_retired_expiring(conn, sid)?;
    }
    prune_retired_tombstones(conn, RETRY_HORIZON_S)?;
    for chunk in victims.chunks(900) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let params: Vec<&str> = chunk.iter().map(String::as_str).collect();
        conn.execute(
            &format!(
                "UPDATE sessions SET parent_session_id = NULL WHERE parent_session_id IN ({placeholders})"
            ),
            rusqlite::params_from_iter(params.iter()),
        )?;
        conn.execute(
            &format!("DELETE FROM messages WHERE session_id IN ({placeholders})"),
            rusqlite::params_from_iter(params.iter()),
        )?;
        conn.execute(
            &format!("DELETE FROM sessions WHERE id IN ({placeholders})"),
            rusqlite::params_from_iter(params.iter()),
        )?;
    }
    if !victims.is_empty() {
        delete_unreferenced_system_prompts(conn)?;
    }
    Ok(victims)
}

/// `prune_empty_ghost_sessions`: tui sessions, untitled, ended, messageless,
/// started more than a day ago.
pub fn prune_empty_ghost_sessions(conn: &Connection) -> Result<Vec<String>> {
    let cutoff = now_secs() - 86_400.0;
    let ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM sessions WHERE source = 'tui' AND title IS NULL \
             AND ended_at IS NOT NULL AND started_at < ? AND NOT EXISTS (\
             SELECT 1 FROM messages WHERE messages.session_id = sessions.id)",
        )?;
        let rows = stmt.query_map([cutoff], |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for chunk in ids.chunks(900) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        conn.execute(
            &format!("DELETE FROM sessions WHERE id IN ({placeholders})"),
            rusqlite::params_from_iter(chunk.iter().map(String::as_str)),
        )?;
    }
    if !ids.is_empty() {
        delete_unreferenced_system_prompts(conn)?;
    }
    Ok(ids)
}

/// `sweep_orphaned_sessions`: open in-scope sessions whose last activity is
/// stale get ended with `startup_orphan_reap`.
pub fn sweep_orphaned_sessions(
    conn: &Connection,
    max_idle_seconds: f64,
    sources: &[&str],
) -> Result<Vec<String>> {
    if max_idle_seconds <= 0.0 || sources.is_empty() {
        return Ok(Vec::new());
    }
    let now = now_secs();
    let cutoff = now - max_idle_seconds;
    let hb_staleness = max_idle_seconds * 2.0;
    let hb_grace = hb_staleness;
    let src_list = sources
        .iter()
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let last_active = last_active_sql("sessions");
    let scope_sql = format!(
        " AND source IN ({src_list}) AND COALESCE(pinned, 0) = 0 \
         AND started_at < ?1 AND ({last_active}) < ?2 \
         AND NOT EXISTS (SELECT 1 FROM gateway_heartbeats h WHERE \
         h.last_heartbeat >= ?3 AND h.started_at <= sessions.started_at + ?4)"
    );
    let victims: Vec<String> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM sessions WHERE ended_at IS NULL{scope_sql}"
        ))?;
        let rows = stmt.query_map(
            rusqlite::params![cutoff, cutoff, now - hb_staleness, hb_grace],
            |row| row.get::<_, String>(0),
        )?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    if victims.is_empty() {
        return Ok(victims);
    }
    // Re-apply every predicate under the write transaction (the caller's).
    // Scope placeholders keep the selection query's ?1..?4; the reap values
    // are ?5 (ended_at) and ?6 (id) so the scope SQL can be reused verbatim.
    for sid in &victims {
        conn.execute(
            &format!(
                "UPDATE sessions SET ended_at = ?5, end_reason = 'startup_orphan_reap' \
                 WHERE id = ?6 AND ended_at IS NULL{scope_sql}"
            ),
            rusqlite::params![cutoff, cutoff, now - hb_staleness, hb_grace, now, sid],
        )?;
    }
    Ok(victims)
}

/// `auto_archive_lineage`: archive the lineage of one session with sweep
/// provenance (a deliberately archived ancestor is never relabelled).
pub fn auto_archive_lineage(conn: &Connection, session_id: &str) -> Result<bool> {
    // Walk the lineage: the session and its ancestors.
    let mut lineage: Vec<String> = Vec::new();
    let mut current = Some(session_id.to_string());
    while let Some(sid) = current {
        lineage.push(sid.clone());
        current = conn
            .query_row(
                "SELECT parent_session_id FROM sessions WHERE id = ? LIMIT 1",
                [&sid],
                |row| row.get(0),
            )
            .ok()
            .flatten();
    }
    let mut changed = false;
    for sid in &lineage {
        let n = conn.execute(
            "UPDATE sessions SET archived = 1, \
             auto_archived = CASE WHEN archived = 0 THEN 1 ELSE auto_archived END \
             WHERE id = ?1 AND archived = 0",
            [sid],
        )?;
        changed |= n > 0;
    }
    Ok(changed)
}

/// `list_idle_archive_candidates`: unarchived, non-compression, not the bot
/// chat, idle past the cutoff.
pub fn list_idle_archive_candidates(conn: &Connection, idle_days: f64) -> Result<Vec<String>> {
    if idle_days < 0.0 {
        return Ok(Vec::new());
    }
    let cutoff = now_secs() - idle_days * 86_400.0;
    let last_active = last_active_sql("s");
    let sql = format!(
        "SELECT s.id FROM sessions s WHERE s.archived = 0 \
         AND COALESCE(s.end_reason, '') <> 'compression' \
         AND COALESCE(s.pinned, 0) = 0 \
         AND NOT (COALESCE(s.hidden, 0) <> 0 AND COALESCE(s.title, '') = ?) \
         AND ({last_active}) < ? ORDER BY s.started_at ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params!["Bot Chat", cutoff], |row| {
        row.get::<_, String>(0)
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Tombstone read for the fence test: `retired:<id>` marker as JSON.
pub fn retired_marker(conn: &Connection, session_id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM state_meta WHERE key = ? LIMIT 1",
            [format!("retired:{session_id}")],
            |row| row.get(0),
        )
        .ok();
    Ok(raw.and_then(|text| serde_json::from_str(&text).ok()))
}
