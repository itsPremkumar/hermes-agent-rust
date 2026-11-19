//! Dual-run inspection helper: prints JSON for Python↔Rust parity tests.
//!
//! Usage:
//!   inspect <db_path> tables
//!   inspect <db_path> version
//!   inspect <db_path> journal
//!   inspect <db_path> counts
//!   inspect <db_path> sessions <limit>
//!   inspect <db_path> messages <session_id> <limit>
//!   inspect <db_path> search <query> <limit>
//!   inspect <db_path> meta <key>

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use hermes_persistence::{Db, list_sessions, recent_messages, search_messages};
use serde_json::{Value, json};

fn parse_arg(args: &[String], index: usize, name: &str) -> std::result::Result<String, String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| format!("missing {name}"))
}

fn parse_usize(raw: &str, name: &str) -> std::result::Result<usize, String> {
    raw.parse::<usize>()
        .map_err(|e| format!("invalid {name}: {e}"))
}

fn run() -> std::result::Result<Value, String> {
    let args: Vec<String> = env::args().collect();
    let path = PathBuf::from(parse_arg(&args, 1, "db_path")?);
    let command = parse_arg(&args, 2, "command")?;
    let db = Db::open_read_only(&path).map_err(|e| format!("open failed: {e}"))?;

    match command.as_str() {
        "tables" => Ok(json!(db.tables().map_err(|e| e.to_string())?)),
        "version" => Ok(json!(db.schema_version().map_err(|e| e.to_string())?)),
        "journal" => Ok(json!(db.journal_mode().map_err(|e| e.to_string())?)),
        "counts" => Ok(json!({
            "sessions": db.count_rows("sessions").map_err(|e| e.to_string())?,
            "messages": db.count_rows("messages").map_err(|e| e.to_string())?,
            "state_meta": db.count_rows("state_meta").map_err(|e| e.to_string())?,
        })),
        "sessions" => {
            let limit = parse_usize(&parse_arg(&args, 3, "limit")?, "limit")?;
            Ok(json!(list_sessions(&db, limit).map_err(|e| e.to_string())?))
        }
        "messages" => {
            let id = parse_arg(&args, 3, "session_id")?;
            let limit = parse_usize(&parse_arg(&args, 4, "limit")?, "limit")?;
            Ok(json!(
                recent_messages(&db, &id, limit).map_err(|e| e.to_string())?
            ))
        }
        "search" => {
            let query = parse_arg(&args, 3, "query")?;
            let limit = parse_usize(&parse_arg(&args, 4, "limit")?, "limit")?;
            Ok(json!(
                search_messages(&db, &query, limit).map_err(|e| e.to_string())?
            ))
        }
        "meta" => {
            let key = parse_arg(&args, 3, "key")?;
            Ok(json!(db.state_meta(&key).map_err(|e| e.to_string())?))
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(value) => match serde_json::to_string(&value) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("serialization error: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
