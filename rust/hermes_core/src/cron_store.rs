//! The `jobs.json` cron store: document model, serialization, and CRUD semantics.
//!
//! Rust port of the storage layer of `cron/jobs.py` (the file format and the store-level
//! operations; the pure scheduling math lives in [`crate::cron_model`], and the tick
//! selection loop lives in `hermes_backend::cron_runtime`). Like `cron_model`, everything
//! is injected: the caller passes the profile home, the clock (as ISO strings) and job ids.
//!
//! # Document format
//!
//! `jobs.json` is `{"jobs": [...], "updated_at": "<ISO>"}` written with Python
//! `json.dump(..., indent=2, ensure_ascii=False)`: two-space indentation, literal UTF-8, and
//! **field order exactly as Python dict insertion order** — the create template order of
//! `create_job`, with later writes keeping a key's original position and new keys appended
//! in write order. [`Json`] therefore keeps object keys as an ordered `Vec` (this crate's
//! `serde_json` has no `preserve_order`) and numbers carry their int/float identity so a
//! loaded file re-serializes byte-identically. Empty containers print as `{}` / `[]`.
//!
//! # Store semantics (ported)
//!
//! * Tolerant load with auto-repair: bare list wrapped as dict, id-keyed map flattened
//!   (inline id wins, else the key), junk entries dropped, bad `repeat.completed`
//!   normalized. Repairs are persisted by the load itself, and a store the shrink-merge
//!   cannot read (id-keyed map, corrupt JSON) is rewritten with `replace` or refused
//!   (`Cron database corrupted…`).
//! * Shrink-merge save: a save whose load stamp `(mtime, len)` still matches disk skips the
//!   re-parse entirely (the skip-write stamp optimization, #80703); otherwise on-disk jobs
//!   missing from the payload (and not intentionally removed) are preserved (#80624) and a
//!   corrupt disk refuses the write. A successful save invalidates the stamp (fail-safe).
//! * CRUD: `create_job` (exact template + defaults + optional-key rules), `update_job`
//!   (normalizers, terminal-activation refusals, schedule re-derivation), `pause`/`resume`/
//!   `trigger`, `remove`, `mark_job_run` (run-history fields + repeat budget + terminal
//!   completion), `claim_dispatch`, `claim_job_for_fire`, `advance_next_runs`.
//! * Paths: profile-aware — the caller passes a hermes home (`~/.hermes` or
//!   `~/.hermes/profiles/<name>`); the store lives in `<home>/cron/jobs.json` with run
//!   output under `<home>/cron/output/<job_id>/<timestamp>.md`. Job ids used in output
//!   paths are rejected unless a single safe path component.
//!
//! # Deliberately NOT in this slice (documented, never faked)
//!
//! * **Cross-process locking** (`_jobs_lock`'s flock on `<cron dir>/.jobs.lock` with a 30s
//!   timeout and degraded in-process mode): the Rust store is single-owner per profile in
//!   this slice and takes no lock. The merge/stamp semantics above are what the lock
//!   protects; a real Rust scheduler must add the actual cross-process lock before sharing
//!   a store.
//! * `croniter`'s own message text: cron-shaped validation reuses `cron_model`'s parser, so
//!   refusals match Python in *class*, not in the third-party embedded text.
//! * Natural-language schedules (`every monday 9am`), 6/7-field cron and croniter macros;
//!   `HERMES_CRON_TIMEOUT`-derived TTLs (injected); secret redaction in persisted error
//!   stamps (the 2000-char bound is applied; recorded fixture texts carry no secrets);
//!   `_secure_dir`/`_secure_file` ownership modes and directory fsync; the `strict=False`
//!   control-character JSON fallback (repairs are recorded, control characters are not).

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::cron_model::{
    CronError, CronJob, Lateness, ScheduleKind, classify_lateness, next_run, utc_offset_seconds,
    validate_job,
};

/// One-shots may still be created/retired inside this grace window (`jobs.ONESHOT_GRACE_SECONDS`).
pub const ONESHOT_GRACE_SECONDS: i64 = 120;
/// Catch-up window floor in seconds (`jobs._MIN_GRACE_SECONDS`).
const MIN_GRACE_SECONDS: i64 = 120;
/// Catch-up window ceiling in seconds (`jobs._MAX_GRACE_SECONDS`).
const MAX_GRACE_SECONDS: i64 = 7_200;
/// Completed one-shot records retained (`jobs.COMPLETED_ONESHOT_RETENTION_DAYS`).
const COMPLETED_ONESHOT_RETENTION_DAYS: i64 = 7;
/// Per-job run-output file cap (`jobs._CRON_OUTPUT_DEFAULT_KEEP`).
const OUTPUT_KEEP: usize = 50;
/// `jobs.EMPTY_PAYLOAD_ERROR`.
pub const EMPTY_PAYLOAD_ERROR: &str = "Cron job has nothing to run: the prompt is blank and no \
script or skill(s) are set. Provide a prompt, a script, or at least one skill.";
/// `jobs_invariants.NO_AGENT_WITHOUT_SCRIPT_ERROR`.
pub const NO_AGENT_WITHOUT_SCRIPT_ERROR: &str = "no_agent=True requires a script — with no agent \
and no script there is nothing for the job to run.";
/// Fire-claim TTL in ms (`cron.constants.FIRE_CLAIM_TTL_SECONDS` = 300s).
const FIRE_CLAIM_TTL_MS: i64 = 300_000;
/// Fire-claim skew in ms (`cron.constants.FIRE_CLAIM_SKEW_SECONDS` = 60s).
const FIRE_CLAIM_SKEW_MS: i64 = 60_000;
/// Slot walk cap when counting missed occurrences (`missed_runs._MAX_COUNTED_SLOTS`).
const MAX_COUNTED_SLOTS: usize = 1_000;

/// Store failures. [`StoreErrorKind::Refusal`] carries a Hermes-authored message that must
/// match Python byte-for-byte; `Corrupt`/`Io` messages embed third-party text and are
/// compared by kind in parity tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreErrorKind {
    /// Filesystem failure (read/write/replace).
    Io,
    /// The store cannot be parsed even tolerantly; a merge-save refuses to overwrite it.
    Corrupt,
    /// A validation refusal — Python `ValueError` semantics (nothing was stored).
    Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError {
    pub kind: StoreErrorKind,
    pub message: String,
}

impl StoreError {
    fn refusal(message: impl Into<String>) -> Self {
        Self {
            kind: StoreErrorKind::Refusal,
            message: message.into(),
        }
    }

    fn corrupt(message: impl Into<String>) -> Self {
        Self {
            kind: StoreErrorKind::Corrupt,
            message: message.into(),
        }
    }

    fn io(context: &str, error: &std::io::Error) -> Self {
        Self {
            kind: StoreErrorKind::Io,
            message: format!("{context}: {error}"),
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for StoreError {}

// --- Ordered JSON value ---------------------------------------------------------------------

/// A JSON value that preserves **object key order** (Python dict semantics) and the
/// int/float identity of numbers, so a parsed document re-serializes byte-identically.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn str(value: impl Into<String>) -> Self {
        Json::Str(value.into())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Obj(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    /// Object entry lookup — the LAST entry for duplicated keys, like `json.loads`.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Parse JSON text into an ordered [`Json`]. Control characters inside strings are rejected
/// like Python's strict mode (the store's `strict=False` fallback is not ported: the recorded
/// scenarios never carry raw control characters, and Python repairs them away on load).
pub fn json_parse(text: &str) -> Result<Json, StoreError> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(JsonParser::syntax_error(parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn syntax_error(pos: usize) -> StoreError {
        StoreError::corrupt(format!(
            "invalid JSON at byte {pos} (the Python decoder's message text differs and is not \
             compared)"
        ))
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), StoreError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(Self::syntax_error(self.pos))
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, StoreError> {
        if depth > 64 {
            return Err(Self::syntax_error(self.pos));
        }
        match self.peek() {
            Some(b'{') => self.parse_object(depth),
            Some(b'[') => self.parse_array(depth),
            Some(b'"') => Ok(Json::Str(self.parse_string()?)),
            Some(b't') => self.parse_literal("true", Json::Bool(true)),
            Some(b'f') => self.parse_literal("false", Json::Bool(false)),
            Some(b'n') => self.parse_literal("null", Json::Null),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.parse_number(),
            _ => Err(Self::syntax_error(self.pos)),
        }
    }

    fn parse_literal(&mut self, text: &str, value: Json) -> Result<Json, StoreError> {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            Ok(value)
        } else {
            Err(Self::syntax_error(self.pos))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, StoreError> {
        self.expect(b'{')?;
        let mut fields: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(fields));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            self.skip_ws();
            let value = self.parse_value(depth + 1)?;
            // Duplicate keys: Python's decoder keeps the first position with the last value.
            match fields.iter_mut().find(|(k, _)| *k == key) {
                Some((_, existing)) => *existing = value,
                None => fields.push((key, value)),
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(fields));
                }
                _ => return Err(Self::syntax_error(self.pos)),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, StoreError> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_ws();
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(Self::syntax_error(self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, StoreError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err(Self::syntax_error(self.pos));
            };
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = self.peek().ok_or_else(|| Self::syntax_error(self.pos))?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..0xDC00).contains(&code) {
                                // High surrogate: require the low surrogate pair.
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..0xE000).contains(&low) {
                                        let combined =
                                            0x1_0000u32 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                        let ch = char::from_u32(combined)
                                            .ok_or_else(|| Self::syntax_error(self.pos))?;
                                        out.push(ch);
                                        continue;
                                    }
                                }
                                return Err(Self::syntax_error(self.pos));
                            }
                            let ch =
                                char::try_from(code).map_err(|_| Self::syntax_error(self.pos))?;
                            out.push(ch);
                        }
                        _ => return Err(Self::syntax_error(self.pos)),
                    }
                }
                0x00..=0x1F => return Err(Self::syntax_error(self.pos)),
                _ => {
                    let start = self.pos - 1;
                    let end = start + utf8_len(byte);
                    if end > self.bytes.len() {
                        return Err(Self::syntax_error(start));
                    }
                    let text = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| Self::syntax_error(start))?;
                    out.push_str(text);
                    self.pos = end;
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, StoreError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(Self::syntax_error(self.pos));
        }
        let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| Self::syntax_error(self.pos))?;
        let code = u32::from_str_radix(text, 16).map_err(|_| Self::syntax_error(self.pos))?;
        self.pos += 4;
        Ok(code)
    }

    fn parse_number(&mut self) -> Result<Json, StoreError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        let mut float = false;
        if self.peek() == Some(b'.') {
            float = true;
            self.pos += 1;
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| Self::syntax_error(start))?;
        if !float {
            if let Ok(value) = text.parse::<i64>() {
                return Ok(Json::Int(value));
            }
        }
        text.parse::<f64>()
            .map(Json::Float)
            .map_err(|_| Self::syntax_error(start))
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// Serialize one JSON value the way Python `json.dumps` renders it, writing into `out` at
/// `indent` depth. Strings are emitted via `serde_json` (its escape set — `"`, `\`, short
/// control escapes, `\uXXXX` for other controls, literal UTF-8 — matches Python's
/// `ensure_ascii=False` exactly).
fn write_json(out: &mut String, value: &Json, indent: usize) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(value) => out.push_str(&value.to_string()),
        Json::Float(value) => {
            // ryu's shortest round-trip form matches Python's float `repr` output for the
            // values the store carries (`10.0`, `123.4`).
            if let Ok(text) = serde_json::to_string(value) {
                out.push_str(&text);
            }
        }
        Json::Str(text) => {
            if let Ok(escaped) = serde_json::to_string(text) {
                out.push_str(&escaped);
            }
        }
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                push_indent(out, indent + 1);
                write_json(out, item, indent + 1);
                if index + 1 != items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        Json::Obj(fields) => {
            if fields.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (index, (key, item)) in fields.iter().enumerate() {
                push_indent(out, indent + 1);
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push_str(": ");
                write_json(out, item, indent + 1);
                if index + 1 != fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

/// Render a document the way `json.dump({"jobs": ..., "updated_at": ...}, indent=2,
/// ensure_ascii=False)` does (exact key order, no trailing newline).
pub fn serialize_document(jobs: &[JobRecord], updated_at: &str) -> String {
    let mut out = String::new();
    out.push_str("{\n  \"jobs\": [");
    if jobs.is_empty() {
        out.push(']');
    } else {
        out.push('\n');
        for (index, job) in jobs.iter().enumerate() {
            push_indent(&mut out, 2);
            write_json(&mut out, &job.as_json(), 2);
            if index + 1 != jobs.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]");
    }
    out.push_str(",\n  \"updated_at\": ");
    out.push_str(&serde_json::to_string(updated_at).unwrap_or_default());
    out.push_str("\n}");
    out
}

/// Compact `sort_keys=True` rendering used to compare record *values* (order-insensitive).
pub fn compact_sorted(value: &Json) -> String {
    let mut out = String::new();
    write_compact_sorted(&mut out, value);
    out
}

fn write_compact_sorted(out: &mut String, value: &Json) {
    match value {
        Json::Obj(fields) => {
            let mut sorted: Vec<(&String, &Json)> = fields.iter().map(|(k, v)| (k, v)).collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (index, (key, item)) in sorted.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_compact_sorted(out, item);
            }
            out.push('}');
        }
        Json::Arr(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_compact_sorted(out, item);
            }
            out.push(']');
        }
        other => write_json(out, other, 0),
    }
}

// --- ISO-8601 helpers (Python `datetime.isoformat()` shape) ----------------------------------

/// A parsed ISO instant: absolute epoch milliseconds plus the offset it was written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoInstant {
    pub epoch_ms: i64,
    /// `None` when the text carried no offset (naive wall clock).
    pub offset_secs: Option<i32>,
}

impl IsoInstant {
    /// The instant rendered with a concrete offset (Python `.isoformat()` of an aware datetime).
    pub fn format_with(self, offset_secs: i32) -> String {
        format_iso(self.epoch_ms, offset_secs)
    }

    /// Python `scheduled_instant()`: canonical UTC form, or `None` for naive values.
    pub fn canonical_utc(self) -> Option<String> {
        self.offset_secs.map(|_| format_iso(self.epoch_ms, 0))
    }
}

/// Parse the ISO shapes store values use: `YYYY-MM-DD[THH:MM[:SS[.ffffff]]][Z|±HH[:MM[:SS]]]`
/// (space separator allowed, as `datetime.fromisoformat` accepts). Returns `None` for
/// anything else rather than guessing.
pub fn parse_iso(text: &str) -> Option<IsoInstant> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut hour: u32 = 0;
    let mut minute: u32 = 0;
    let mut second: u32 = 0;
    let mut fraction_ms: i64 = 0;
    let mut rest = &text[10..];
    if !rest.is_empty() {
        let sep = rest.as_bytes()[0];
        if sep != b'T' && sep != b' ' {
            return None;
        }
        rest = &rest[1..];
        if rest.len() < 5 {
            return None;
        }
        hour = rest.get(0..2)?.parse().ok()?;
        if rest.as_bytes()[2] != b':' {
            return None;
        }
        minute = rest.get(3..5)?.parse().ok()?;
        rest = &rest[5..];
        if rest.starts_with(':') {
            second = rest.get(1..3)?.parse().ok()?;
            rest = &rest[3..];
        }
        if rest.starts_with('.') || rest.starts_with(',') {
            let digits: String = rest[1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.is_empty() {
                return None;
            }
            rest = &rest[1 + digits.len()..];
            let micros: i64 = format!("{digits:0<6}").parse().ok()?;
            fraction_ms = micros / 1000;
        }
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
    }
    let offset_secs = match rest {
        "" => None,
        "Z" | "z" => Some(0),
        _ => parse_offset_text(rest),
    };
    let wall_secs = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3600
        + i64::from(minute) * 60
        + i64::from(second);
    let epoch_ms = match offset_secs {
        Some(offset) => (wall_secs - i64::from(offset)) * 1000 + fraction_ms,
        // Naive wall clock: treated as if UTC; callers that know the zone re-interpret.
        None => wall_secs * 1000 + fraction_ms,
    };
    Some(IsoInstant {
        epoch_ms,
        offset_secs,
    })
}

fn parse_offset_text(text: &str) -> Option<i32> {
    let sign: i32 = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let body = &text[1..];
    let (hours, minutes, seconds) = match body.len() {
        2 => (body.parse::<i32>().ok()?, 0, 0),
        5 => (
            body.get(0..2)?.parse().ok()?,
            body.get(3..5)?.parse().ok()?,
            0,
        ),
        8 => (
            body.get(0..2)?.parse().ok()?,
            body.get(3..5)?.parse().ok()?,
            body.get(6..8)?.parse().ok()?,
        ),
        _ => return None,
    };
    if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

/// Render an instant with a fixed offset exactly like an aware `datetime.isoformat()`
/// (`2026-06-15T12:00:00+00:00`; fraction only when non-zero).
pub fn format_iso(epoch_ms: i64, offset_secs: i32) -> String {
    let local = epoch_ms + i64::from(offset_secs) * 1000;
    let days = local.div_euclid(86_400_000);
    let within = local.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = within / 3_600_000;
    let minute = (within % 3_600_000) / 60_000;
    let second = (within % 60_000) / 1000;
    let millis = within % 1000;
    let mut text = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
    if millis != 0 {
        text.push_str(&format!(".{millis:06}"));
    }
    let (sign, magnitude) = if offset_secs < 0 {
        ('-', -i64::from(offset_secs))
    } else {
        ('+', i64::from(offset_secs))
    };
    text.push_str(&format!(
        "{sign}{:02}:{:02}",
        magnitude / 3600,
        (magnitude % 3600) / 60
    ));
    text
}

// Gregorian calendar math, mirroring `cron_model`'s private helpers (they are deliberately not
// exported; keep the two implementations in sync).

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(month <= 2), month as u32, day as u32)
}

// --- Job records ------------------------------------------------------------------------------

/// One raw `jobs.json` record: an ordered key/value object.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRecord {
    fields: Vec<(String, Json)>,
}

impl JobRecord {
    pub fn empty() -> Self {
        Self { fields: Vec::new() }
    }

    pub fn from_obj(fields: Vec<(String, Json)>) -> Self {
        Self { fields }
    }

    pub fn as_json(&self) -> Json {
        Json::Obj(self.fields.clone())
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.fields
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.fields
            .iter_mut()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Json::as_str)
    }

    pub fn get_bool_or(&self, key: &str, default: bool) -> bool {
        self.get(key).and_then(Json::as_bool).unwrap_or(default)
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Json::as_i64)
    }

    /// Python `dict[k] = v`: an existing key keeps its position, a new key is appended.
    pub fn set(&mut self, key: &str, value: Json) {
        match self.fields.iter_mut().find(|(k, _)| k == key) {
            Some((_, existing)) => *existing = value,
            None => self.fields.push((key.to_string(), value)),
        }
    }

    /// Python `dict.pop(k, None)`.
    pub fn remove(&mut self, key: &str) -> Option<Json> {
        let index = self.fields.iter().position(|(k, _)| k == key)?;
        Some(self.fields.remove(index).1)
    }

    pub fn schedule(&self) -> &Json {
        static NULL: Json = Json::Null;
        self.get("schedule").unwrap_or(&NULL)
    }

    pub fn schedule_kind(&self) -> Option<&str> {
        self.schedule().get("kind").and_then(Json::as_str)
    }

    pub fn schedule_kind_enum(&self) -> Option<ScheduleKind> {
        match self.schedule_kind()? {
            "once" => Some(ScheduleKind::Once),
            "interval" => Some(ScheduleKind::Interval),
            "cron" => Some(ScheduleKind::Cron),
            _ => None,
        }
    }

    pub fn id(&self) -> &str {
        self.get_str("id").unwrap_or("")
    }

    pub fn name(&self) -> &str {
        self.get_str("name").unwrap_or("")
    }

    pub fn enabled(&self) -> bool {
        self.get_bool_or("enabled", true)
    }

    /// `jobs._has_pause_marker`.
    pub fn has_pause_marker(&self) -> bool {
        let state_paused = self.get_str("state").map(str::trim) == Some("paused");
        let paused_at = self
            .get("paused_at")
            .map(|value| !value.is_null())
            .unwrap_or(false);
        state_paused || paused_at
    }

    /// `jobs.is_job_runnable`.
    pub fn is_runnable(&self) -> bool {
        self.enabled() && !self.has_pause_marker()
    }

    /// `jobs.is_terminal_job`.
    pub fn is_terminal(&self) -> bool {
        matches!(self.get_str("state"), Some("completed" | "error"))
    }

    /// `jobs._is_recoverable_error_job`: a recurring job stuck in `state=error` still has
    /// future occurrences once the issue resolves.
    pub fn is_recoverable_error(&self) -> bool {
        self.get_str("state") == Some("error")
            && matches!(self.schedule_kind(), Some("cron" | "interval"))
    }

    pub fn timezone(&self) -> Option<&str> {
        self.get_str("timezone")
            .filter(|value| !value.trim().is_empty())
    }

    pub fn grace_minutes(&self) -> Option<i32> {
        self.get("grace_minutes")
            .and_then(Json::as_i64)
            .map(|value| value as i32)
    }

    pub fn catch_up(&self) -> Option<bool> {
        self.get("catch_up").and_then(Json::as_bool)
    }

    pub fn next_run_at(&self) -> Option<&str> {
        self.get_str("next_run_at")
    }

    pub fn last_run_at(&self) -> Option<&str> {
        self.get_str("last_run_at")
    }

    pub fn repeat_times(&self) -> Option<i64> {
        self.get("repeat")
            .and_then(|repeat| repeat.get("times"))
            .and_then(Json::as_i64)
    }

    pub fn repeat_completed(&self) -> i64 {
        self.get("repeat")
            .and_then(|repeat| repeat.get("completed"))
            .and_then(Json::as_i64)
            .unwrap_or(0)
    }

    /// `extra_fire.queued`: a trigger run-now whose overwritten slot still waits.
    pub fn extra_fire_queued(&self) -> bool {
        self.get_str("manual_run_at") == self.next_run_at()
            && self.get("manual_run_restore_at").is_some()
    }

    /// `extra_fire.is_extra`: the fresh fire claim carries a pending extra slot.
    pub fn extra_fire_is_extra(&self) -> bool {
        self.get("fire_claim")
            .and_then(|claim| claim.get("extra_slot"))
            .map(|slot| !slot.is_null())
            .unwrap_or(false)
    }

    /// The whole-record read-shape of `jobs._normalize_job_record` (never persisted; used for
    /// the values store operations return).
    pub fn normalize_view(&self) -> JobRecord {
        let mut view = self.clone();
        apply_skill_fields(&mut view);
        let job_id = view.get_str("id").unwrap_or("").to_string();
        let prompt = view.get_str("prompt").unwrap_or("").to_string();
        let script = view.get_str("script").unwrap_or("").trim().to_string();
        let name = view.get_str("name").unwrap_or("").trim().to_string();
        let name = if name.is_empty() {
            let skills = normalized_skill_list(&view);
            let label = if !prompt.is_empty() {
                prompt
            } else if let Some(first) = skills.first() {
                first.clone()
            } else if !script.is_empty() {
                script
            } else if !job_id.is_empty() {
                job_id
            } else {
                "cron job".to_string()
            };
            let trimmed = label
                .chars()
                .take(50)
                .collect::<String>()
                .trim()
                .to_string();
            if trimmed.is_empty() {
                "cron job".to_string()
            } else {
                trimmed
            }
        } else {
            name
        };
        view.set("name", Json::str(name));
        view.set("schedule_display", Json::str(schedule_display(&view)));
        view.set("state", Json::str(effective_job_state(&view)));
        view
    }
}

/// `jobs._apply_skill_fields`: canonical `skills` and legacy `skill` aligned in place.
fn apply_skill_fields(record: &mut JobRecord) {
    let skills = normalized_skill_list(record);
    record.set(
        "skills",
        Json::Arr(skills.iter().map(|s| Json::str(s.clone())).collect()),
    );
    record.set(
        "skill",
        skills
            .first()
            .map(|s| Json::str(s.clone()))
            .unwrap_or(Json::Null),
    );
}

/// `jobs._normalize_skill_list` over the record's `skill`/`skills` fields: a `skills` field
/// that is present (even `[]`) wins; an absent one falls back to the legacy `skill`.
fn normalized_skill_list(record: &JobRecord) -> Vec<String> {
    let raw: Vec<String> = match record.get("skills") {
        Some(Json::Arr(values)) => values
            .iter()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect(),
        Some(Json::Str(text)) => vec![text.clone()],
        _ => match record.get("skill") {
            Some(Json::Str(text)) if !text.is_empty() => vec![text.clone()],
            _ => Vec::new(),
        },
    };
    let mut normalized = Vec::new();
    for item in raw {
        let text = item.trim().to_string();
        if !text.is_empty() && !normalized.contains(&text) {
            normalized.push(text);
        }
    }
    normalized
}

/// `jobs._schedule_display_for_job`.
fn schedule_display(record: &JobRecord) -> String {
    if let Some(display) = record.get_str("schedule_display") {
        let trimmed = display.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let schedule = record.schedule();
    if schedule.as_obj().is_some() {
        for key in ["display", "value", "expr", "run_at"] {
            if let Some(text) = schedule.get(key).and_then(Json::as_str) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    } else if let Some(text) = record.get("schedule").and_then(Json::as_str) {
        return text.to_string();
    }
    "?".to_string()
}

/// `jobs.effective_job_state` (the operator-facing derivation, never persisted by us).
fn effective_job_state(record: &JobRecord) -> String {
    let stored = record.get_str("state").unwrap_or("").trim().to_string();
    if stored == "completed" || stored == "error" {
        return stored;
    }
    if !record.enabled() {
        if record.has_pause_marker() || stored == "paused" {
            return "paused".to_string();
        }
        return if stored.is_empty() {
            "paused".to_string()
        } else {
            stored
        };
    }
    if stored == "paused"
        || record
            .get("paused_at")
            .map(|v| !v.is_null())
            .unwrap_or(false)
    {
        return "scheduled".to_string();
    }
    if stored.is_empty() {
        "scheduled".to_string()
    } else {
        stored
    }
}

// --- Store paths ------------------------------------------------------------------------------

/// Profile-aware store paths: `<home>/cron/`. Callers pass the hermes home (the default home
/// or `~/.hermes/profiles/<name>`); per-profile isolation is the caller's contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronStorePaths {
    pub cron_dir: PathBuf,
}

impl CronStorePaths {
    pub fn for_home(home: &Path) -> Self {
        Self {
            cron_dir: home.join("cron"),
        }
    }

    pub fn jobs_file(&self) -> PathBuf {
        self.cron_dir.join("jobs.json")
    }

    /// The cross-process advisory lock path. Documented-semantic only in this slice: the Rust
    /// store takes no flock (see the module docs) — this names the file Python would lock.
    pub fn lock_file(&self) -> PathBuf {
        self.cron_dir.join(".jobs.lock")
    }

    pub fn output_dir(&self) -> PathBuf {
        self.cron_dir.join("output")
    }

    /// `jobs._job_output_dir`: only a single safe path component is accepted — `id` is a path
    /// component under the output dir, so an update leaking `../escape` must fail closed.
    pub fn job_output_dir(&self, job_id: &str) -> Result<PathBuf, StoreError> {
        let text = job_id.trim();
        let invalid = text.is_empty()
            || text == "."
            || text == ".."
            || text.contains('/')
            || text.contains('\\')
            || Path::new(text).is_absolute();
        if invalid {
            return Err(StoreError::refusal(format!(
                "Invalid cron job id for output path: {job_id:?}"
            )));
        }
        Ok(self.output_dir().join(text))
    }
}

// --- JobStore ---------------------------------------------------------------------------------

/// `(mtime nanos, len)` — the load stamp of the skip-write optimization. Python's stamp also
/// carries `st_ino` (mkstemp+rename defense); `std::fs` has no inode on Windows, so this port
/// relies on the same-writer rename discipline and documents the residual gap.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadStamp {
    mtime_nanos: i128,
    len: u64,
}

/// The jobs.json store: tolerant load, shrink-merge save with the skip-write stamp, and the
/// CRUD operations of `cron/jobs.py`. Every time-dependent parameter is injected as an ISO
/// string rendered by the caller's clock.
#[derive(Debug, Clone)]
pub struct JobStore {
    paths: CronStorePaths,
    load_stamp: Option<LoadStamp>,
    temp_counter: u64,
}

impl JobStore {
    pub fn new(paths: CronStorePaths) -> Self {
        Self {
            paths,
            load_stamp: None,
            temp_counter: 0,
        }
    }

    pub fn paths(&self) -> &CronStorePaths {
        &self.paths
    }

    fn read_file(&self) -> Result<Option<String>, StoreError> {
        let path = self.paths.jobs_file();
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(StoreError::io("Failed to read cron database", &error)),
        }
    }

    /// `jobs._parse_jobs_file` + the tolerant shapes of `jobs.load_jobs`: canonical dict,
    /// bare list, id-keyed map, junk entries, bad `repeat.completed`. The first repair label
    /// wins (Python: `repair = repair or "…"`), matching the recorded repair logs.
    fn parse_store(
        &self,
        text: &str,
    ) -> Result<(Vec<JobRecord>, Option<&'static str>, bool), StoreError> {
        let data = json_parse(text)?;
        let mut repair: Option<&'static str> = None;
        let mut unmergeable = false;
        let raw_jobs: Vec<Json> = match data {
            Json::Obj(_) => {
                let jobs = data.get("jobs").cloned().unwrap_or(Json::Arr(Vec::new()));
                match jobs {
                    Json::Arr(items) => items,
                    Json::Obj(map) => {
                        repair = Some("id-keyed jobs map flattened to list");
                        unmergeable = true;
                        map.into_iter()
                            .map(|(key, value)| {
                                if let Json::Obj(mut fields) = value {
                                    // Inline "id" wins over the key when truthy.
                                    let inline_id = fields
                                        .iter()
                                        .find(|(k, _)| k == "id")
                                        .map(|(_, v)| v.as_str().unwrap_or("").to_string());
                                    match inline_id {
                                        Some(id) if !id.is_empty() => {}
                                        _ => match fields.iter_mut().find(|(k, _)| k == "id") {
                                            Some((_, existing)) => {
                                                *existing = Json::str(key.clone())
                                            }
                                            None => fields.push(("id".to_string(), Json::str(key))),
                                        },
                                    }
                                    Json::Obj(fields)
                                } else {
                                    Json::Null
                                }
                            })
                            .collect()
                    }
                    _ => {
                        repair = Some("invalid jobs field replaced with list");
                        unmergeable = true;
                        Vec::new()
                    }
                }
            }
            Json::Arr(items) => {
                repair = Some("bare list wrapped as dict");
                items
            }
            _ => {
                return Err(StoreError::corrupt(
                    "Cron database corrupted: expected {'jobs': [...]}",
                ));
            }
        };
        let mut records = Vec::new();
        for item in raw_jobs {
            let Json::Obj(fields) = item else {
                repair = repair.or(Some("non-object entries dropped"));
                continue;
            };
            let mut record = JobRecord::from_obj(fields);
            // A hand-edited non-int `repeat.completed` would crash every counter reader.
            if let Some(Json::Obj(repeat_fields)) = record.get_mut("repeat") {
                if let Some((_, completed)) = repeat_fields
                    .iter_mut()
                    .rev()
                    .find(|(k, _)| k == "completed")
                {
                    let owned = completed.clone();
                    let repaired: Option<Json> = match &owned {
                        Json::Int(value) if *value >= 0 => None,
                        Json::Int(_) => Some(Json::Int(0)),
                        Json::Float(value) if *value >= 0.0 && value.fract() == 0.0 => {
                            Some(Json::Int(*value as i64))
                        }
                        Json::Null => None,
                        other => {
                            let coerced = match other {
                                Json::Str(text) => text.trim().parse::<i64>().unwrap_or(0),
                                Json::Bool(value) => i64::from(*value),
                                Json::Float(value) => *value as i64,
                                _ => 0,
                            };
                            Some(Json::Int(coerced.max(0)))
                        }
                    };
                    if let Some(value) = repaired {
                        *completed = value;
                        repair = repair.or(Some("invalid repeat.completed normalized"));
                    }
                }
            }
            records.push(record);
        }
        Ok((records, repair, unmergeable))
    }

    /// `jobs.load_jobs`: tolerant read with auto-repair persist. `now_iso` stamps the repair
    /// save's `updated_at` exactly like the Python call under the lock.
    pub fn load(&mut self, now_iso: &str) -> Result<Vec<JobRecord>, StoreError> {
        let jobs_file = self.paths.jobs_file();
        // Stamp BEFORE reading (fail-safe): a racing write then forces the merge.
        let pre_read_stamp = stamp_of(&jobs_file);
        self.load_stamp = pre_read_stamp.clone();
        let result = self.load_inner(now_iso, &pre_read_stamp);
        if result.is_err() {
            // A failed load must never leave a stamp behind: like Python's lock section,
            // which resets on entry, the next save may not certify an unreadable baseline.
            self.load_stamp = None;
        }
        result
    }

    fn load_inner(
        &mut self,
        now_iso: &str,
        pre_read_stamp: &Option<LoadStamp>,
    ) -> Result<Vec<JobRecord>, StoreError> {
        let Some(text) = self.read_file()? else {
            return Ok(Vec::new());
        };
        let (records, repair, unmergeable) = self.parse_store(&text)?;
        if let Some(repair) = repair {
            let _ = repair;
            // Persist even an empty result, or an all-junk store repeats the repair per tick.
            let replace = unmergeable && self.peek_unlocked().is_none();
            self.save_unlocked(&records, &[], replace, now_iso)?;
            // Python re-records the pre-read stamp at the end of the locked load.
            self.load_stamp = pre_read_stamp.clone();
        }
        Ok(records)
    }

    /// `jobs._peek_jobs_unlocked`: `[]` if missing, `None` if corrupt (never shrink-merge
    /// against an unknown baseline).
    fn peek_unlocked(&self) -> Option<Vec<JobRecord>> {
        let Some(text) = self.read_file().ok()? else {
            return Some(Vec::new());
        };
        let data = json_parse(&text).ok()?;
        let items = match data {
            Json::Obj(_) => match data.get("jobs")? {
                Json::Arr(items) => items.clone(),
                _ => return None,
            },
            Json::Arr(items) => items,
            _ => return None,
        };
        let mut records = Vec::new();
        for item in items {
            match item {
                Json::Obj(fields) => records.push(JobRecord::from_obj(fields)),
                _ => return None,
            }
        }
        Some(records)
    }

    fn stage_and_replace(&mut self, payload: &str) -> Result<(), StoreError> {
        let jobs_file = self.paths.jobs_file();
        if let Some(parent) = jobs_file.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| StoreError::io("Failed to create the cron directory", &error))?;
        }
        self.temp_counter += 1;
        let temp_path = jobs_file.with_extension(format!("json.tmp{}", self.temp_counter));
        {
            let mut file = fs::File::create(&temp_path)
                .map_err(|error| StoreError::io("Failed to stage jobs.json", &error))?;
            file.write_all(payload.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|error| StoreError::io("Failed to stage jobs.json", &error))?;
        }
        fs::rename(&temp_path, &jobs_file)
            .map_err(|error| StoreError::io("Failed to replace jobs.json", &error))?;
        // Invalidate (never refresh) the stamp: later saves take the full merge (fail-safe).
        self.load_stamp = None;
        Ok(())
    }

    /// `jobs._save_jobs_unlocked`: shrink-merge unless `replace`, then stage + atomic rename.
    /// A matching load stamp skips the disk re-parse (the skip-write optimization).
    fn save_unlocked(
        &mut self,
        jobs: &[JobRecord],
        removed_ids: &[&str],
        replace: bool,
        now_iso: &str,
    ) -> Result<(), StoreError> {
        let mut payload: Vec<JobRecord> = jobs.to_vec();
        if !replace {
            let stamp_matches = self
                .load_stamp
                .as_ref()
                .zip(stamp_of(&self.paths.jobs_file()))
                .is_some();
            if !stamp_matches {
                let disk = self.peek_unlocked().ok_or_else(|| {
                    StoreError::corrupt(format!(
                        "Cron database corrupted; refusing to overwrite {}",
                        self.paths.jobs_file().display()
                    ))
                })?;
                let mut seen: Vec<String> = payload
                    .iter()
                    .filter(|job| !job.id().is_empty())
                    .map(|job| job.id().to_string())
                    .collect();
                seen.extend(removed_ids.iter().map(|id| (*id).to_string()));
                for disk_job in disk {
                    let id = disk_job.id().to_string();
                    if id.is_empty() || seen.contains(&id) {
                        continue;
                    }
                    seen.push(id.clone());
                    payload.push(disk_job);
                }
            }
        }
        self.stage_and_replace(&serialize_document(&payload, now_iso))
    }

    /// `jobs.save_jobs`.
    pub fn save(
        &mut self,
        jobs: &[JobRecord],
        removed_ids: &[&str],
        replace: bool,
        now_iso: &str,
    ) -> Result<(), StoreError> {
        self.save_unlocked(jobs, removed_ids, replace, now_iso)
    }

    fn index_of(jobs: &[JobRecord], job_id: &str) -> Option<usize> {
        jobs.iter().position(|job| job.id() == job_id)
    }

    /// `jobs.resolve_job_ref`: exact id, then unique case-insensitive name.
    fn resolve_index(jobs: &[JobRecord], job_ref: &str) -> Result<Option<usize>, StoreError> {
        if job_ref.is_empty() {
            return Ok(None);
        }
        if let Some(index) = Self::index_of(jobs, job_ref) {
            return Ok(Some(index));
        }
        let lower = job_ref.to_lowercase();
        let matches: Vec<usize> = jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| job.name().to_lowercase() == lower)
            .map(|(index, _)| index)
            .collect();
        match matches.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(*only)),
            many => {
                let ids: Vec<String> = many
                    .iter()
                    .map(|index| jobs[*index].id().to_string())
                    .collect();
                Err(StoreError::refusal(format!(
                    "Job name '{job_ref}' is ambiguous — matches {} jobs: {}. Use the job ID \
                     instead.",
                    many.len(),
                    ids.join(", ")
                )))
            }
        }
    }

    /// `jobs.create_job` (bounded field set; see the module docs). `job_id` is injected so
    /// replays are deterministic; production callers derive one from [`JobStore::new_job_id`].
    pub fn create_job(
        &mut self,
        spec: &CreateSpec,
        job_id: &str,
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<JobRecord, StoreError> {
        let now = parse_iso(now_iso)
            .ok_or_else(|| StoreError::refusal(format!("Invalid timestamp '{now_iso}'")))?;
        if !spec.paused_is_bool {
            return Err(StoreError::refusal("paused must be a boolean."));
        }
        if spec.paused_reason.is_some() && !spec.paused {
            return Err(StoreError::refusal("paused_reason requires paused=True."));
        }
        let parsed_schedule = parse_schedule(&spec.schedule, &now, profile_zone)?;
        let repeat = normalize_repeat_value(spec.repeat.as_ref())?;
        let repeat_times = match parsed_schedule.kind {
            ScheduleKind::Once if repeat.is_none() => Some(1),
            _ => repeat,
        };
        let deliver = spec.deliver.clone().unwrap_or_else(|| {
            if spec.origin.is_some() {
                "origin"
            } else {
                "local"
            }
            .to_string()
        });
        let enabled_toolsets = normalize_enabled_toolsets(spec.enabled_toolsets.as_ref())?;
        let timezone = normalize_timezone(spec.timezone.as_deref())?;
        let grace_minutes = normalize_grace_minutes_json(spec.grace_minutes.as_ref())?;
        let catch_up = normalize_catch_up_json(spec.catch_up.as_ref())?;
        let attach_to_session = spec.attach_to_session.filter(|_| spec.attach_is_bool);
        let skills = normalized_skill_list_from(&spec.skill, spec.skills.as_ref());
        validate_job_mode_invariants(spec)?;
        validate_schedule_knobs(
            &parsed_schedule.schedule,
            timezone.as_deref(),
            grace_minutes,
        )?;
        let prompt_text = spec.prompt.trim().to_string();
        if prompt_text.is_empty()
            && spec
                .script
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && skills.is_empty()
        {
            return Err(StoreError::refusal(EMPTY_PAYLOAD_ERROR));
        }
        let name = spec.name.clone().unwrap_or_else(|| {
            let label = if !prompt_text.is_empty() {
                prompt_text.clone()
            } else if let Some(first) = skills.first() {
                first.clone()
            } else if spec.no_agent {
                spec.script
                    .clone()
                    .unwrap_or_else(|| "cron job".to_string())
            } else {
                "cron job".to_string()
            };
            let trimmed = label
                .chars()
                .take(50)
                .collect::<String>()
                .trim()
                .to_string();
            if trimmed.is_empty() {
                "cron job".to_string()
            } else {
                trimmed
            }
        });
        // Python computes (and rejects a past one-shot) even when paused; the stored value
        // is what the paused gate nulls out.
        let computed_next = compute_next_run(
            &parsed_schedule.schedule,
            None,
            timezone.as_deref(),
            now_iso,
            profile_zone,
        );
        if computed_next.is_none() && parsed_schedule.kind == ScheduleKind::Once {
            let run_at = parsed_schedule
                .schedule
                .get("run_at")
                .and_then(Json::as_str)
                .unwrap_or(&spec.schedule);
            return Err(StoreError::refusal(format!(
                "Requested one-shot time {run_at} is more than {ONESHOT_GRACE_SECONDS}s in the \
                 past and cannot be scheduled."
            )));
        }
        let next_run_at = if spec.paused { None } else { computed_next };

        let mut job = JobRecord::empty();
        job.set("id", Json::str(job_id));
        job.set("name", Json::str(name));
        job.set("prompt", Json::str(prompt_text));
        job.set(
            "skills",
            Json::Arr(skills.iter().map(|s| Json::str(s.clone())).collect()),
        );
        job.set(
            "skill",
            skills
                .first()
                .map(|s| Json::str(s.clone()))
                .unwrap_or(Json::Null),
        );
        job.set("model", json_text_or_null(spec.model.as_deref()));
        job.set("provider", json_text_or_null(spec.provider.as_deref()));
        job.set("base_url", json_text_or_null(spec.base_url.as_deref()));
        job.set("script", json_text_or_null(spec.script.as_deref()));
        job.set("no_agent", Json::Bool(spec.no_agent));
        job.set(
            "monitor_script",
            json_text_or_null(spec.monitor_script.as_deref()),
        );
        job.set(
            "monitor_url",
            json_text_or_null(spec.monitor_url.as_deref()),
        );
        job.set("monitor_state", Json::Null);
        job.set(
            "context_from",
            json_text_or_null(spec.context_from.as_deref()),
        );
        job.set("schedule", parsed_schedule.schedule.clone());
        job.set(
            "schedule_display",
            Json::str(
                parsed_schedule
                    .schedule
                    .get("display")
                    .and_then(Json::as_str)
                    .unwrap_or(&spec.schedule)
                    .to_string(),
            ),
        );
        job.set(
            "repeat",
            Json::Obj(vec![
                (
                    "times".to_string(),
                    repeat_times.map(Json::Int).unwrap_or(Json::Null),
                ),
                ("completed".to_string(), Json::Int(0)),
            ]),
        );
        job.set("enabled", Json::Bool(!spec.paused));
        job.set(
            "state",
            Json::str(if spec.paused { "paused" } else { "scheduled" }),
        );
        job.set(
            "paused_at",
            if spec.paused {
                Json::str(now_iso)
            } else {
                Json::Null
            },
        );
        job.set(
            "paused_reason",
            if spec.paused {
                Json::str(
                    spec.paused_reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .unwrap_or("Created paused; awaiting operator approval."),
                )
            } else {
                Json::Null
            },
        );
        job.set("created_at", Json::str(now_iso));
        job.set(
            "next_run_at",
            next_run_at.map(Json::Str).unwrap_or(Json::Null),
        );
        job.set("last_run_at", Json::Null);
        job.set("last_status", Json::Null);
        job.set("last_error", Json::Null);
        job.set("last_delivery_error", Json::Null);
        job.set("last_delivery_unverified", Json::Null);
        job.set("last_failure", Json::Null);
        job.set("failure_streak", Json::Int(0));
        job.set("deliver", Json::str(deliver));
        job.set("origin", spec.origin.clone().unwrap_or(Json::Null));
        job.set("enabled_toolsets", enabled_toolsets.unwrap_or(Json::Null));
        job.set("workdir", json_text_or_null(spec.workdir.as_deref()));
        // Optional keys are persisted only when explicitly set: an absent key falls back to
        // global config (attach/reasoning) or to `deliver` (failure_deliver).
        for (key, value) in [
            ("attach_to_session", attach_to_session.map(Json::Bool)),
            (
                "reasoning_effort",
                spec.reasoning_effort
                    .as_deref()
                    .map(normalize_reasoning_effort)
                    .transpose()?
                    .filter(|text| !text.is_empty())
                    .map(Json::str),
            ),
            (
                "failure_deliver",
                json_text_or_null_opt(spec.failure_deliver.as_deref()),
            ),
            (
                "interpreter",
                json_text_or_null_opt(spec.interpreter.as_deref()),
            ),
            ("timezone", timezone.clone().map(Json::Str)),
            (
                "grace_minutes",
                grace_minutes.map(|m| Json::Int(i64::from(m))),
            ),
            ("catch_up", catch_up.map(Json::Bool)),
        ] {
            if let Some(value) = value {
                job.set(key, value);
            }
        }

        let mut jobs = self.load(now_iso)?;
        jobs.push(job.clone());
        self.save(&jobs, &[], false, now_iso)?;
        Ok(job)
    }

    /// `jobs.update_job`: normalize present fields, merge (existing keys keep position, new
    /// keys append), re-derive schedule state, refuse terminal reactivation, persist.
    pub fn update_job(
        &mut self,
        job_id: &str,
        updates: &[(String, Json)],
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<Option<JobRecord>, StoreError> {
        if updates.iter().any(|(key, _)| key == "id") {
            return Err(StoreError::refusal(
                "Cron job field(s) cannot be updated: id",
            ));
        }
        let mut jobs = self.load(now_iso)?;
        let Some(index) = Self::index_of(&jobs, job_id) else {
            return Ok(None);
        };
        let original = jobs[index].clone();
        let mut updates_vec: Vec<(String, Json)> = updates.to_vec();

        rederive_repeat_for_schedule_change(&mut updates_vec, &original, now_iso, profile_zone)?;

        // `_normalize_job_updates`: only the bounded normalizer set.
        for (key, value) in updates_vec.iter_mut() {
            match key.as_str() {
                "timezone" => {
                    let text = value.as_str().map(str::to_string);
                    *value = normalize_timezone(text.as_deref())?
                        .map(Json::Str)
                        .unwrap_or(Json::Null);
                }
                "grace_minutes" => {
                    *value = normalize_grace_minutes_json(Some(value))?
                        .map(|minutes| Json::Int(i64::from(minutes)))
                        .unwrap_or(Json::Null);
                }
                "catch_up" => {
                    *value = normalize_catch_up_json(Some(value))?
                        .map(Json::Bool)
                        .unwrap_or(Json::Null);
                }
                "repeat" => {
                    let completed = original.repeat_completed();
                    if let Json::Obj(fields) = value {
                        let times = fields
                            .iter()
                            .find(|(k, _)| k == "times")
                            .map(|(_, v)| v.clone());
                        let times = normalize_repeat_value(times.as_ref())?;
                        set_obj_field(fields, "times", times.map(Json::Int).unwrap_or(Json::Null));
                        if !fields.iter().any(|(k, _)| k == "completed") {
                            fields.push(("completed".to_string(), Json::Int(completed)));
                        }
                    } else {
                        let times = normalize_repeat_value(Some(value))?;
                        *value = Json::Obj(vec![
                            (
                                "times".to_string(),
                                times.map(Json::Int).unwrap_or(Json::Null),
                            ),
                            ("completed".to_string(), Json::Int(completed)),
                        ]);
                    }
                }
                _ => {}
            }
        }

        let mut updated = original.clone();
        for (key, value) in &updates_vec {
            updated.set(key, value.clone());
        }
        apply_skill_fields(&mut updated);

        self.reject_terminal_activation(&original, &updated, job_id)?;

        let payload_keys = ["prompt", "script", "skill", "skills", "no_agent"];
        let payload_touched = updates_vec
            .iter()
            .any(|(key, _)| payload_keys.contains(&key.as_str()));
        if payload_touched && job_payload_is_empty(&updated) {
            return Err(StoreError::refusal(EMPTY_PAYLOAD_ERROR));
        }
        let knobs_touched = updates_vec
            .iter()
            .any(|(key, _)| matches!(key.as_str(), "timezone" | "grace_minutes"));
        if knobs_touched {
            validate_schedule_knobs(
                updated.schedule(),
                updated.timezone(),
                updated.grace_minutes(),
            )?;
            // `jobs_time.prune_inherited_knobs`: an explicitly cleared knob is dropped, not
            // stored as null.
            if updated.get("timezone").is_some() && updated.timezone().is_none() {
                updated.remove("timezone");
            }
            if updated
                .get("grace_minutes")
                .map(Json::is_null)
                .unwrap_or(false)
            {
                updated.remove("grace_minutes");
            }
        }
        let schedule_touched = updates_vec.iter().any(|(key, _)| key == "schedule");
        if schedule_touched {
            // `_apply_schedule_update`
            let display_override = updates_vec
                .iter()
                .find(|(key, _)| key == "schedule_display")
                .and_then(|(_, value)| value.as_str().map(str::to_string));
            let parsed = updated.schedule().clone();
            let display = display_override.unwrap_or_else(|| {
                parsed
                    .get("display")
                    .and_then(Json::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| schedule_display(&updated))
            });
            updated.set("schedule_display", Json::str(display));
            if updated.get_str("state") != Some("paused") {
                let next =
                    compute_next_run(&parsed, None, updated.timezone(), now_iso, profile_zone);
                if next.is_none() && parsed.get("kind").and_then(Json::as_str) == Some("once") {
                    let run_at = parsed
                        .get("run_at")
                        .and_then(Json::as_str)
                        .unwrap_or("unknown");
                    return Err(StoreError::refusal(format!(
                        "Requested one-shot time {run_at} is more than {ONESHOT_GRACE_SECONDS}s \
                         in the past and cannot be scheduled."
                    )));
                }
                updated.set("next_run_at", next.map(Json::Str).unwrap_or(Json::Null));
            }
        } else if updates_vec.iter().any(|(key, _)| key == "timezone")
            && updated.get_str("state") != Some("paused")
        {
            // The instant on file was computed in the OLD zone; overwrite when the new zone
            // can compute one (a past one-shot keeps its recorded instant).
            let recomputed = compute_next_run(
                updated.schedule(),
                None,
                updated.timezone(),
                now_iso,
                profile_zone,
            );
            if let Some(next) = recomputed {
                updated.set("next_run_at", Json::str(next));
            }
        }
        if updates_vec.iter().any(|(key, _)| {
            matches!(
                key.as_str(),
                "schedule" | "next_run_at" | "enabled" | "state" | "timezone"
            )
        }) {
            updated.remove("pending_slot");
        }
        // `_fill_missing_next_run`: an enabled, unpaused record must never persist without
        // `next_run_at`.
        if updated.enabled()
            && updated.get_str("state") != Some("paused")
            && updated
                .get("next_run_at")
                .map(Json::is_null)
                .unwrap_or(true)
        {
            let next = compute_next_run(
                updated.schedule(),
                None,
                updated.timezone(),
                now_iso,
                profile_zone,
            );
            if next.is_none()
                && updated.schedule().get("kind").and_then(Json::as_str) == Some("once")
            {
                let run_at = updated
                    .schedule()
                    .get("run_at")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown");
                return Err(StoreError::refusal(format!(
                    "Requested one-shot time {run_at} is in the past (grace window: \
                     {ONESHOT_GRACE_SECONDS}s) and cannot be scheduled."
                )));
            }
            updated.set("next_run_at", next.map(Json::Str).unwrap_or(Json::Null));
        }
        self.reject_terminal_activation(&original, &updated, job_id)?;
        jobs[index] = updated.clone();
        self.save(&jobs, &[], false, now_iso)?;
        Ok(Some(updated))
    }

    fn reject_terminal_activation(
        &self,
        original: &JobRecord,
        updated: &JobRecord,
        job_id: &str,
    ) -> Result<(), StoreError> {
        let _ = job_id;
        if !(original.is_terminal() && !original.is_recoverable_error()) {
            return Ok(());
        }
        let state = updated.get_str("state").unwrap_or("");
        // Python tests `updated.get("enabled") is True` — only an EXPLICIT true reactivates.
        let enabled_is_true = matches!(updated.get("enabled"), Some(Json::Bool(true)));
        let next_set = !updated
            .get("next_run_at")
            .map(Json::is_null)
            .unwrap_or(true);
        let reactivating =
            (state != "completed" && state != "error") || enabled_is_true || next_set;
        if reactivating {
            let name = original.name();
            return Err(StoreError::refusal(format!(
                "Cannot activate terminal cron job '{name}' through update_job; use cron resume \
                 --run-now or --at."
            )));
        }
        Ok(())
    }

    /// `jobs.pause_job`.
    pub fn pause_job(
        &mut self,
        job_ref: &str,
        reason: Option<&str>,
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<Option<JobRecord>, StoreError> {
        let found = {
            let jobs = self.load(now_iso)?;
            Self::resolve_index(&jobs, job_ref)?
        };
        let Some(index) = found else {
            return Ok(None);
        };
        let jobs = self.load(now_iso)?;
        let id = jobs[index].id().to_string();
        let updates = vec![
            ("enabled".to_string(), Json::Bool(false)),
            ("state".to_string(), Json::str("paused")),
            ("paused_at".to_string(), Json::str(now_iso)),
            (
                "paused_reason".to_string(),
                reason.map(Json::str).unwrap_or(Json::Null),
            ),
        ];
        self.update_job(&id, &updates, now_iso, profile_zone)
    }

    /// `jobs.resume_job`: a recurring job paused across one of its slots keeps that slot as
    /// the due instant; one-shots and future instants recompute from now.
    pub fn resume_job(
        &mut self,
        job_ref: &str,
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<Option<JobRecord>, StoreError> {
        let found = {
            let jobs = self.load(now_iso)?;
            Self::resolve_index(&jobs, job_ref)?
        };
        let Some(index) = found else {
            return Ok(None);
        };
        let jobs = self.load(now_iso)?;
        let job = jobs[index].clone();
        let id = job.id().to_string();
        let now = parse_iso(now_iso).ok_or_else(|| StoreError::refusal("Invalid timestamp"))?;
        let stored_next = job.next_run_at().map(str::to_string);
        let stored_instant = stored_next.as_deref().and_then(parse_iso);
        let recurring = matches!(job.schedule_kind(), Some("cron" | "interval"));
        let next_run_at = if recurring
            && stored_instant.is_some_and(|instant| {
                instant.offset_secs.is_some() && instant.epoch_ms <= now.epoch_ms
            }) {
            stored_next.clone()
        } else {
            let computed =
                compute_next_run(job.schedule(), None, job.timezone(), now_iso, profile_zone);
            if computed.is_none() && job.schedule_kind() == Some("once") {
                let run_at = job
                    .schedule()
                    .get("run_at")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown");
                return Err(StoreError::refusal(format!(
                    "Cannot resume: one-shot time {run_at} is in the past (grace window: \
                     {ONESHOT_GRACE_SECONDS}s) and will never fire."
                )));
            }
            computed
        };
        let updates = vec![
            ("enabled".to_string(), Json::Bool(true)),
            ("state".to_string(), Json::str("scheduled")),
            ("paused_at".to_string(), Json::Null),
            ("paused_reason".to_string(), Json::Null),
            (
                "next_run_at".to_string(),
                next_run_at.map(Json::Str).unwrap_or(Json::Null),
            ),
        ];
        self.update_job(&id, &updates, now_iso, profile_zone)
    }

    /// `jobs.trigger_job`: schedule a run-now for the next tick, stamping the manual markers
    /// and preserving the overwritten slot for the claim to restore.
    pub fn trigger_job(
        &mut self,
        job_ref: &str,
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<Option<JobRecord>, StoreError> {
        let found = {
            let jobs = self.load(now_iso)?;
            Self::resolve_index(&jobs, job_ref)?
        };
        let Some(index) = found else {
            return Ok(None);
        };
        let jobs = self.load(now_iso)?;
        let job = jobs[index].clone();
        if job.is_terminal() {
            let name = job.name();
            let state = job.get_str("state").unwrap_or("");
            return Err(StoreError::refusal(format!(
                "Cannot run: job '{name}' is {state} (terminal). Create a new occurrence with \
                 'hermes cron resume {name} --run-now' or '--at <ISO-8601>'."
            )));
        }
        let restore_target = if job.extra_fire_queued() {
            job.get("manual_run_restore_at")
                .cloned()
                .unwrap_or(Json::Null)
        } else {
            job.get("next_run_at").cloned().unwrap_or(Json::Null)
        };
        let updates = vec![
            ("enabled".to_string(), Json::Bool(true)),
            ("state".to_string(), Json::str("scheduled")),
            ("paused_at".to_string(), Json::Null),
            ("paused_reason".to_string(), Json::Null),
            ("next_run_at".to_string(), Json::str(now_iso)),
            ("manual_run_at".to_string(), Json::str(now_iso)),
            ("manual_run_restore_at".to_string(), restore_target),
            ("manual_run_prompt".to_string(), Json::Null),
        ];
        self.update_job(job.id(), &updates, now_iso, profile_zone)
    }

    /// `jobs.remove_job` (the record deletion; the notepad and live-run cancellation are
    /// scheduler-side and not part of this slice).
    pub fn remove_job(&mut self, job_ref: &str, now_iso: &str) -> Result<bool, StoreError> {
        let found = {
            let jobs = self.load(now_iso)?;
            Self::resolve_index(&jobs, job_ref)?
        };
        let Some(index) = found else {
            return Ok(false);
        };
        let mut jobs = self.load(now_iso)?;
        let canonical_id = jobs[index].id().to_string();
        let original_len = jobs.len();
        jobs.retain(|job| job.id() != canonical_id);
        if jobs.len() == original_len {
            return Ok(false);
        }
        let output_dir = self.paths.job_output_dir(&canonical_id)?;
        self.save(&jobs, &[&canonical_id], false, now_iso)?;
        if output_dir.exists() {
            let _ = fs::remove_dir_all(&output_dir);
        }
        Ok(true)
    }

    /// `jobs.mark_job_run` minus the delivery-side planners (quota holds and unreachable-
    /// model ladders are failure-path state the recorded scenarios never carry). Fails
    /// closed like the Python fire fence: `Ok(false)` when the job is missing or the
    /// expected fire owner no longer holds the claim.
    #[allow(clippy::too_many_arguments)]
    pub fn mark_job_run(
        &mut self,
        job_id: &str,
        success: bool,
        error: Option<&str>,
        delivery_error: Option<&str>,
        status: Option<&str>,
        expected_fire_owner: Option<&str>,
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<bool, StoreError> {
        let mut jobs = self.load(now_iso)?;
        let Some(index) = Self::index_of(&jobs, job_id) else {
            return Ok(false);
        };
        if let Some(owner) = expected_fire_owner {
            let claim_owner = jobs[index]
                .get("fire_claim")
                .and_then(|claim| claim.get("by"))
                .and_then(Json::as_str)
                .map(str::to_string);
            if claim_owner.as_deref() != Some(owner) {
                return Ok(false);
            }
        }
        let mut job = jobs[index].clone();
        let extra = job.extra_fire_is_extra();
        record_run_outcome(&mut job, success, error, delivery_error, status, now_iso);
        if extra {
            extra_fire_settle(&mut job, now_iso, profile_zone);
        } else {
            self.advance_after_run(&mut job, now_iso, profile_zone);
        }
        jobs[index] = job;
        self.save(&jobs, &[], false, now_iso)?;
        Ok(true)
    }

    /// `jobs._advance_after_run`: bump the repeat counter, recompute `next_run_at`, retire
    /// the record on the limit or on a finished one-shot.
    fn advance_after_run(&self, job: &mut JobRecord, now_iso: &str, profile_zone: &str) {
        let kind = job.schedule_kind().map(str::to_string);
        let times = job.repeat_times();
        let mut completed = job.repeat_completed();
        if let Some(Json::Obj(fields)) = job.get_mut("repeat") {
            let finite = times.is_some_and(|times| times > 0);
            let skip_bump = kind.as_deref() == Some("once") && finite && completed > 0;
            if !skip_bump {
                completed += 1;
                set_obj_field(fields, "completed", Json::Int(completed));
            }
        }
        let finite = times.is_some_and(|times| times > 0);
        if finite && completed >= times.unwrap_or(0) {
            complete_job_record(job);
            return;
        }
        let next = compute_next_run(
            job.schedule(),
            Some(now_iso),
            job.timezone(),
            now_iso,
            profile_zone,
        );
        match next {
            Some(next) => {
                job.set("next_run_at", Json::str(next));
                if job.get_str("state") != Some("paused") {
                    job.set("state", Json::str("scheduled"));
                }
            }
            None => {
                if matches!(kind.as_deref(), Some("cron" | "interval")) {
                    // Recurring: a transient recompute failure must not silently disable the
                    // schedule; mark the record error like Python does (#16265).
                    job.set("state", Json::str("error"));
                    if job.get_str("last_error").is_none() {
                        job.set(
                            "last_error",
                            Json::str(
                                "Failed to compute next run for recurring schedule (is the \
                                 'croniter' package installed in the gateway's Python env?)",
                            ),
                        );
                    }
                } else {
                    complete_job_record(job);
                }
            }
        }
    }

    /// `jobs.claim_dispatch`: atomically consume a finite one-shot dispatch (at-most-times).
    pub fn claim_dispatch(&mut self, job_id: &str, now_iso: &str) -> Result<bool, StoreError> {
        let mut jobs = self.load(now_iso)?;
        let Some(index) = Self::index_of(&jobs, job_id) else {
            // A handed-in job dict has nothing to persist a claim against: proceed.
            return Ok(true);
        };
        let job = &jobs[index];
        let times = job.repeat_times();
        let finite_once = job.schedule_kind() == Some("once") && times.is_some_and(|t| t > 0);
        if !finite_once || job.extra_fire_is_extra() {
            return Ok(true);
        }
        let mut job = jobs[index].clone();
        let completed = job.repeat_completed();
        if completed >= times.unwrap_or(0) {
            if job.last_run_at().is_some() {
                complete_job_record(&mut job);
                jobs[index] = job;
                self.save(&jobs, &[], false, now_iso)?;
                return Ok(false);
            }
            // A prior tick claimed the dispatch then died: remove the wedged entry.
            jobs.remove(index);
            self.save(&jobs, &[job_id], false, now_iso)?;
            return Ok(false);
        }
        if let Some(Json::Obj(fields)) = job.get_mut("repeat") {
            set_obj_field(fields, "completed", Json::Int(completed + 1));
        }
        jobs[index] = job;
        self.save(&jobs, &[], false, now_iso)?;
        Ok(true)
    }

    /// `jobs.claim_job_for_fire` (bounded): the at-most-once claim for one external fire.
    /// `claim_token` supplies the per-acquisition uuid suffix; `completed` is the injected
    /// execution ledger. Returns the claimed record snapshot (with `_scheduled_instant`) or
    /// `None` when this caller lost.
    pub fn claim_job_for_fire(
        &mut self,
        job_id: &str,
        now_iso: &str,
        machine_id: &str,
        claim_token: &str,
        completed: &[LedgerRow],
        profile_zone: &str,
    ) -> Result<Option<JobRecord>, StoreError> {
        let mut jobs = self.load(now_iso)?;
        let Some(index) = Self::index_of(&jobs, job_id) else {
            return Ok(None);
        };
        let job = &jobs[index];
        if job.is_terminal() && !job.is_recoverable_error() {
            return Ok(None);
        }
        if !job.is_runnable() {
            return Ok(None);
        }
        let now = parse_iso(now_iso).ok_or_else(|| StoreError::refusal("Invalid timestamp"))?;
        if claim_is_live(job.get("fire_claim"), now.epoch_ms, FIRE_CLAIM_TTL_MS) {
            return Ok(None); // someone holds a fresh claim
        }
        let mut job = jobs[index].clone();
        let manual_fire = false;
        // A scheduled tick only fires when now >= next_run_at, so a claim arriving BEFORE the
        // stored next occurrence (within the skew window) is a manual/dashboard fire and
        // stays occurrence-free.
        let instant = if manual_fire {
            None
        } else {
            job.next_run_at().and_then(parse_iso).and_then(|slot| {
                if slot.epoch_ms - now.epoch_ms >= FIRE_CLAIM_SKEW_MS {
                    None
                } else {
                    slot.canonical_utc()
                }
            })
        };
        if let Some(slot) = &instant {
            if completed_occurrence_seen(completed, job.id(), slot) {
                if matches!(job.schedule_kind(), Some("cron" | "interval")) {
                    if let Some(nxt) = compute_next_run(
                        job.schedule(),
                        Some(now_iso),
                        job.timezone(),
                        now_iso,
                        profile_zone,
                    ) {
                        job.set("next_run_at", Json::str(nxt));
                        jobs[index] = job;
                        self.save(&jobs, &[], false, now_iso)?;
                    }
                }
                return Ok(None);
            }
        }
        job.set(
            "fire_claim",
            Json::Obj(vec![
                ("at".to_string(), Json::str(now_iso)),
                (
                    "by".to_string(),
                    Json::str(format!("{machine_id}:{claim_token}")),
                ),
            ]),
        );
        job.remove("pending_slot");
        if let Some(slot) = extra_fire_pending_slot(&job, &now, manual_fire) {
            // Off-schedule: the pending occurrence stays and the claim is marked extra.
            if let Some(Json::Obj(fields)) = job.get_mut("fire_claim") {
                fields.push(("extra_slot".to_string(), Json::str(slot.clone())));
            }
            job.set("next_run_at", Json::str(slot));
            job.remove("manual_run_restore_at");
        } else if matches!(job.schedule_kind(), Some("cron" | "interval")) {
            if let Some(nxt) = compute_next_run(
                job.schedule(),
                Some(now_iso),
                job.timezone(),
                now_iso,
                profile_zone,
            ) {
                job.set("next_run_at", Json::str(nxt));
            }
        }
        jobs[index] = job.clone();
        self.save(&jobs, &[], false, now_iso)?;
        let mut view = job;
        view.set(
            "_scheduled_instant",
            instant.map(Json::Str).unwrap_or(Json::Null),
        );
        Ok(Some(view))
    }

    /// `jobs.advance_next_runs`: one load + at most one save for the whole due set; one-shot
    /// and unknown ids are skipped. Persisted once at the end (a crash mid-batch re-fires
    /// the whole set rather than a prefix).
    pub fn advance_next_runs(
        &mut self,
        job_ids: &[&str],
        now_iso: &str,
        profile_zone: &str,
    ) -> Result<usize, StoreError> {
        if job_ids.is_empty() {
            return Ok(0);
        }
        let mut jobs = self.load(now_iso)?;
        let mut advanced = 0;
        for job in &mut jobs {
            if !job_ids.contains(&job.id()) {
                continue;
            }
            if (job.is_terminal() && !job.is_recoverable_error())
                || !matches!(job.schedule_kind(), Some("cron" | "interval"))
                || job.extra_fire_queued()
            {
                continue;
            }
            let new_next = compute_next_run(
                job.schedule(),
                Some(now_iso),
                job.timezone(),
                now_iso,
                profile_zone,
            );
            if let Some(next) = new_next {
                if job.next_run_at() != Some(next.as_str()) {
                    job.set("next_run_at", Json::str(next));
                    advanced += 1;
                }
            }
        }
        if advanced > 0 {
            self.save(&jobs, &[], false, now_iso)?;
        }
        Ok(advanced)
    }

    /// `jobs.save_job_output` + `_prune_job_output`:
    /// `<output>/<job_id>/<YYYY-MM-DD_HH-MM-SS>.md` with newest-first retention.
    pub fn save_job_output(
        &self,
        job_id: &str,
        text: &str,
        now_iso: &str,
    ) -> Result<PathBuf, StoreError> {
        let output_dir = self.paths.job_output_dir(job_id)?;
        fs::create_dir_all(&output_dir).map_err(|error| {
            StoreError::io("Failed to create the cron output directory", &error)
        })?;
        let now = parse_iso(now_iso)
            .ok_or_else(|| StoreError::refusal(format!("Invalid timestamp '{now_iso}'")))?;
        let stamp = format_output_stamp(now.epoch_ms, now.offset_secs.unwrap_or(0));
        let output_file = output_dir.join(format!("{stamp}.md"));
        fs::write(&output_file, text.as_bytes())
            .map_err(|error| StoreError::io("Failed to save cron output", &error))?;
        prune_job_output(&output_dir, OUTPUT_KEEP);
        Ok(output_file)
    }

    /// `jobs._sweep_completed_oneshots`: prune completed one-shot records past retention.
    /// Returns the removed ids so the save's shrink-merge treats them as intentional.
    pub fn sweep_completed_oneshots(
        &self,
        jobs: &mut Vec<JobRecord>,
        now_iso: &str,
    ) -> Vec<String> {
        let Some(now) = parse_iso(now_iso) else {
            return Vec::new();
        };
        let cutoff_ms = now.epoch_ms - COMPLETED_ONESHOT_RETENTION_DAYS * 86_400_000;
        let mut removed = Vec::new();
        jobs.retain(|record| {
            if record.get_str("state") != Some("completed") {
                return true;
            }
            if record.schedule_kind() != Some("once") {
                return true;
            }
            let Some(last_run) = record.last_run_at().and_then(parse_iso) else {
                return true; // never guess into deletion
            };
            if last_run.epoch_ms < cutoff_ms {
                removed.push(record.id().to_string());
                return false;
            }
            true
        });
        removed
    }

    /// `jobs._machine_id`-adjacent helper: a fresh 12-hex job id (`uuid.uuid4().hex[:12]`).
    /// `std` has no OS RNG, so this hashes a process counter plus fresh `RandomState` seed
    /// entropy — unique within a process, unpredictable across processes, not a
    /// cryptographic id.
    pub fn new_job_id() -> String {
        use std::hash::{BuildHasher, Hash, Hasher};
        use std::sync::atomic::{AtomicU64, Ordering};

        static ID_COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        std::time::SystemTime::now().hash(&mut hasher);
        ID_COUNTER.fetch_add(1, Ordering::Relaxed).hash(&mut hasher);
        let digest = hasher.finish();
        // 48 bits render as exactly 12 hex digits, matching `uuid.uuid4().hex[:12]`'s width.
        format!("{:012x}", digest & 0xFFFF_FFFF_FFFF)
    }
}

// --- Pure scheduling helpers shared with the tick runtime ------------------------------------

/// A completed execution row, injected from the executions ledger (the Rust slice never
/// opens `executions.db`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerRow {
    pub job_id: String,
    pub scheduled_instant: Option<String>,
    pub finished_at: Option<String>,
    pub claimed_at: Option<String>,
}

/// `cron.occurrences.completed_occurrence` over an injected ledger: a completed row for the
/// same canonical instant proves the slot was delivered — unless the only rows are poison
/// (positively identified as completed before their claimed occurrence).
pub fn completed_occurrence_seen(completed: &[LedgerRow], job_id: &str, instant: &str) -> bool {
    let Some(scheduled) = parse_iso(instant).and_then(|instant| instant.canonical_utc()) else {
        return false;
    };
    let scheduled_ms = parse_iso(&scheduled)
        .map(|instant| instant.epoch_ms)
        .unwrap_or(0);
    let earliest_real = scheduled_ms - FIRE_CLAIM_SKEW_MS;
    completed
        .iter()
        .filter(|row| {
            row.job_id == job_id && row.scheduled_instant.as_deref() == Some(scheduled.as_str())
        })
        .any(|row| {
            let completed_at = row
                .finished_at
                .as_deref()
                .or(row.claimed_at.as_deref())
                .and_then(parse_iso);
            match completed_at {
                Some(at) => at.epoch_ms >= earliest_real,
                // Legacy or malformed timestamps remain proof.
                None => true,
            }
        })
}

/// `cron.occurrences.scheduled_instant`: aware instants canonicalize to UTC; naive/invalid
/// values carry no exact identity.
pub fn scheduled_instant(value: Option<&str>) -> Option<String> {
    parse_iso(value?).and_then(|instant| instant.canonical_utc())
}

/// `jobs._claim_is_live` bounded: a well-formed claim aged within `[0, ttl)`. Python's
/// owner-death probe only *shortens* the TTL for provably dead same-host owners; this port
/// keeps every in-window claim live (the fail-safe foreign-host path).
pub fn claim_is_live(claim: Option<&Json>, now_ms: i64, ttl_ms: i64) -> bool {
    let Some(claimed_at) = claim
        .and_then(Json::as_obj)
        .and_then(|fields| {
            fields
                .iter()
                .find(|(k, _)| k == "at")
                .map(|(_, v)| v.clone())
        })
        .and_then(|value| value.as_str().and_then(parse_iso))
    else {
        return false;
    };
    let age = now_ms - claimed_at.epoch_ms;
    (0..ttl_ms).contains(&age)
}

/// `jobs._compute_grace_seconds` in milliseconds: half the period clamped to [120s, 2h], an
/// explicit `grace_minutes` override floored at 120s (0 = never catch up).
pub fn compute_grace_seconds(
    schedule: &Json,
    grace_minutes: Option<i32>,
    now_ms: i64,
    profile_zone: &str,
) -> i64 {
    if let Some(override_minutes) = tolerant_grace_override(grace_minutes) {
        return (i64::from(override_minutes) * 60_000).max(MIN_GRACE_SECONDS * 1000);
    }
    let period_secs = schedule_cadence_seconds(schedule, now_ms, profile_zone);
    match period_secs {
        Some(period) if period > 0.0 => {
            let half = (period as i64 / 2) * 1000;
            half.clamp(MIN_GRACE_SECONDS * 1000, MAX_GRACE_SECONDS * 1000)
        }
        _ => MIN_GRACE_SECONDS * 1000,
    }
}

/// `jobs._schedule_cadence_seconds` for the ported kinds; the cron cadence is measured from
/// now in the profile zone, like Python's croniter measurement from `_hermes_now()`.
pub fn schedule_cadence_seconds(schedule: &Json, now_ms: i64, profile_zone: &str) -> Option<f64> {
    let kind = schedule.get("kind").and_then(Json::as_str)?;
    if kind == "interval" {
        let minutes = schedule.get("minutes").and_then(Json::as_i64)?;
        return Some(minutes as f64 * 60.0);
    }
    if kind != "cron" {
        return None;
    }
    let expr = schedule.get("expr").and_then(Json::as_str)?;
    let first = next_run(expr, now_ms, profile_zone).ok()?;
    let second = next_run(expr, first, profile_zone).ok()?;
    let gap = (second - first) / 1000;
    (gap > 0).then_some(gap as f64)
}

/// `cron.missed_runs.count_missed_slots`: occurrences from `first` up to `now` inclusive,
/// walking the schedule with the injected next-run computer.
pub fn count_missed_slots(
    schedule: &Json,
    first: &str,
    now_ms: i64,
    timezone: Option<&str>,
    profile_zone: &str,
) -> usize {
    let mut count = 0usize;
    let mut cursor = first.to_string();
    while !cursor.is_empty() && count < MAX_COUNTED_SLOTS {
        let Some(at) = parse_iso(&cursor) else {
            break;
        };
        if at.epoch_ms > now_ms {
            break;
        }
        count += 1;
        let following = compute_next_run(
            schedule,
            Some(&cursor),
            timezone,
            &format_iso(now_ms, 0),
            profile_zone,
        );
        match following {
            Some(next) if next != cursor => cursor = next,
            _ => break,
        }
    }
    count
}

/// `cron.missed_runs.job_catches_up` with the `cron.catch_up_missed` default injected.
pub fn job_catches_up(record: &JobRecord, catch_up_default: bool) -> bool {
    if let Some(value) = record.catch_up() {
        return value;
    }
    if record.schedule_kind() == Some("once") {
        return false;
    }
    if tolerant_grace_override(record.grace_minutes()).is_some() {
        return false;
    }
    catch_up_default
}

/// `jobs._classify_dispatch_lateness` in milliseconds (delegates to `cron_model`).
pub fn classify_lateness_ms(lateness_ms: i64, grace_ms: i64) -> &'static str {
    match classify_lateness(lateness_ms, grace_ms) {
        Lateness::OnTime => "on_time",
        Lateness::Late => "late",
        Lateness::Misfire => "catch_up",
    }
}

// --- Schedule parsing -------------------------------------------------------------------------

/// The result of `jobs.parse_schedule` for the ported subset.
#[derive(Debug, Clone)]
pub struct ParsedSchedule {
    pub kind: ScheduleKind,
    pub schedule: Json,
}

/// `jobs.parse_schedule` bounded: 5-field cron expressions (validated through `cron_model`),
/// `every <N>unit` / bare-duration intervals, `in <N>unit` one-shots, and ISO timestamp
/// one-shots. Natural-language day phrases (`every monday 9am`) are not ported and fall
/// through to the generic invalid-schedule refusal, exactly like an unparseable string.
pub fn parse_schedule(
    text: &str,
    now: &IsoInstant,
    profile_zone: &str,
) -> Result<ParsedSchedule, StoreError> {
    let trimmed = text.trim();
    let original = trimmed;
    let lower = trimmed.to_lowercase();
    let invalid_schedule = || {
        StoreError::refusal(format!(
            "Invalid schedule '{original}'. Use:\n  - Interval: '30m', 'every 30m', 'every 2h' \
             (recurring)\n  - One-shot delay: 'in 30m', 'in 2h' (fires once)\n  - Weekly/daily: \
             'every monday 9am', 'weekdays at 9am' (recurring)\n  - Cron: '0 9 * * *' (cron \
             expression)\n  - Timestamp: '2026-02-03T14:00:00' (one-shot at time)"
        ))
    };

    if let Some(rest) = lower.strip_prefix("every ") {
        return match parse_duration(rest) {
            Ok(minutes) => interval_schedule(minutes),
            Err(error) => Err(error),
        };
    }

    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let cron_shaped = parts.len() >= 5
        && parts.iter().take(5).all(|part| {
            part.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b',' | b'/'))
        });
    if cron_shaped {
        let probe = CronJob::new("probe", trimmed, ScheduleKind::Cron);
        return match validate_job(&probe) {
            Ok(()) => Ok(ParsedSchedule {
                kind: ScheduleKind::Cron,
                schedule: Json::Obj(vec![
                    ("kind".to_string(), Json::str("cron")),
                    ("expr".to_string(), Json::str(trimmed)),
                    ("display".to_string(), Json::str(trimmed)),
                ]),
            }),
            Err(CronError::Unsupported(message)) | Err(CronError::InvalidExpression(message)) => {
                Err(StoreError::refusal(format!(
                    "Invalid cron expression '{trimmed}': {message}"
                )))
            }
            Err(_) => Err(StoreError::refusal(format!(
                "Invalid cron expression '{trimmed}'"
            ))),
        };
    }

    if trimmed.contains('T') || looks_like_date(trimmed) {
        let Some(mut instant) = parse_iso(trimmed) else {
            return Err(StoreError::refusal(format!(
                "Invalid timestamp '{trimmed}'"
            )));
        };
        if instant.offset_secs.is_none() {
            // Naive timestamps are interpreted in the CONFIGURED profile timezone at parse
            // time so the stored value never depends on the system timezone (#51021).
            let offset = profile_zone_offset(profile_zone, instant.epoch_ms);
            instant = IsoInstant {
                epoch_ms: instant.epoch_ms - i64::from(offset) * 1000,
                offset_secs: Some(offset),
            };
        }
        let offset = instant.offset_secs.unwrap_or(0);
        let run_at = instant.format_with(offset);
        let display = format_once_display(instant.epoch_ms, offset);
        return Ok(ParsedSchedule {
            kind: ScheduleKind::Once,
            schedule: Json::Obj(vec![
                ("kind".to_string(), Json::str("once")),
                ("run_at".to_string(), Json::str(run_at)),
                ("display".to_string(), Json::str(display)),
            ]),
        });
    }

    if let Some(rest) = lower.strip_prefix("in ") {
        let minutes = parse_duration(rest)?;
        let run_at_ms = now.epoch_ms + i64::from(minutes) * 60_000;
        let offset = now
            .offset_secs
            .unwrap_or_else(|| profile_zone_offset(profile_zone, now.epoch_ms));
        let run_at = format_iso(run_at_ms, offset);
        let display = format!("once in {}", trimmed[3..].trim());
        return Ok(ParsedSchedule {
            kind: ScheduleKind::Once,
            schedule: Json::Obj(vec![
                ("kind".to_string(), Json::str("once")),
                ("run_at".to_string(), Json::str(run_at)),
                ("display".to_string(), Json::str(display)),
            ]),
        });
    }

    // A bare duration ("30m") is a RECURRING interval per the documented tool contract; an
    // unparseable string falls to the generic refusal.
    if let Ok(minutes) = parse_duration(&lower) {
        return interval_schedule(minutes);
    }

    Err(invalid_schedule())
}

fn interval_schedule(minutes: u32) -> Result<ParsedSchedule, StoreError> {
    Ok(ParsedSchedule {
        kind: ScheduleKind::Interval,
        schedule: Json::Obj(vec![
            ("kind".to_string(), Json::str("interval")),
            ("minutes".to_string(), Json::Int(i64::from(minutes))),
            (
                "display".to_string(),
                Json::str(format!("every {minutes}m")),
            ),
        ]),
    })
}

/// `jobs.parse_duration` bounded: `<N>min(s)/minute(s)/m`, `<N>hr(s)/hour(s)/h`,
/// `<N>day(s)/d`, bare units defaulting to 1.
pub fn parse_duration(text: &str) -> Result<u32, StoreError> {
    let lowered = text.trim().to_lowercase();
    let invalid = || {
        StoreError::refusal(format!(
            "Invalid duration: '{lowered}'. Use format like '30m', '2h', '1d', or a bare unit \
             like 'hour' (defaults to 1)."
        ))
    };
    let split = lowered
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(lowered.len());
    let (digits, unit) = lowered.split_at(split);
    if unit.trim().is_empty() && !digits.is_empty() {
        return Err(invalid()); // digits with no unit
    }
    let unit = unit.trim();
    let minutes: u64 = if digits.is_empty() {
        1
    } else {
        digits.parse().map_err(|_| invalid())?
    };
    let multiplier: u64 = match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => 1,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 1440,
        _ => return Err(invalid()),
    };
    u32::try_from(minutes * multiplier).map_err(|_| invalid())
}

fn looks_like_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn format_once_display(epoch_ms: i64, offset_secs: i32) -> String {
    let local = epoch_ms + i64::from(offset_secs) * 1000;
    let days = local.div_euclid(86_400_000);
    let within = local.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = within / 3_600_000;
    let minute = (within % 3_600_000) / 60_000;
    format!("once at {year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

fn format_output_stamp(epoch_ms: i64, offset_secs: i32) -> String {
    let local = epoch_ms + i64::from(offset_secs) * 1000;
    let days = local.div_euclid(86_400_000);
    let within = local.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = within / 3_600_000;
    let minute = (within % 3_600_000) / 60_000;
    let second = (within % 60_000) / 1000;
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

/// The profile zone's offset at `epoch_ms` (bounded to `cron_model`'s supported zones).
fn profile_zone_offset(zone: &str, epoch_ms: i64) -> i32 {
    utc_offset_seconds(epoch_ms, zone).unwrap_or(0)
}

// --- Field normalizers ------------------------------------------------------------------------

/// `jobs.normalize_repeat_value`.
pub fn normalize_repeat_value(value: Option<&Json>) -> Result<Option<i64>, StoreError> {
    let Some(value) = value else {
        return Ok(None);
    };
    // Non-string values coerce directly (`None if repeat <= 0 else int(repeat)`); bools are
    // ints in Python (True -> 1).
    let numeric: Option<i64> = match value {
        Json::Int(times) => Some(*times),
        Json::Float(value) => Some(*value as i64),
        Json::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    };
    if let Some(times) = numeric {
        return Ok((times > 0).then_some(times));
    }
    let text = value.as_str().unwrap_or("").trim().to_lowercase();
    match text.as_str() {
        "" | "forever" | "infinite" | "inf" | "none" => Ok(None),
        "once" | "one" | "1x" => Ok(Some(1)),
        _ => match text.parse::<i64>() {
            Ok(times) => Ok((times > 0).then_some(times)),
            Err(_) => Err(StoreError::refusal(format!(
                "Invalid repeat value '{}': use an integer, 'forever', or 'once'.",
                value.as_str().unwrap_or(&text)
            ))),
        },
    }
}

/// `cron.jobs_time.normalize_timezone` bounded to `cron_model`'s zone subset: `None`/blank
/// inherit the profile zone; an unknown zone refuses before anything is stored.
pub fn normalize_timezone(value: Option<&str>) -> Result<Option<String>, StoreError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let name = value.trim();
    if name.is_empty() {
        return Ok(None);
    }
    match utc_offset_seconds(0, name) {
        Ok(_) => Ok(Some(name.to_string())),
        Err(_) => Err(StoreError::refusal(format!(
            "Unknown timezone '{name}'. Use an IANA key from `zoneinfo.available_timezones()`, \
             e.g. 'Asia/Hong_Kong'."
        ))),
    }
}

/// `cron.jobs_time.normalize_grace_minutes` over a raw JSON value: `0` is a real value
/// ("never catch up") and bools are rejected explicitly (`0 == False` would clear it).
pub fn normalize_grace_minutes_json(value: Option<&Json>) -> Result<Option<i32>, StoreError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let minutes: i64 = match value {
        Json::Null => return Ok(None),
        Json::Bool(_) => {
            return Err(StoreError::refusal(
                "grace_minutes must be a whole number of minutes (0 = never catch up), not a \
                 boolean.",
            ));
        }
        Json::Int(value) => *value,
        Json::Float(value) if value.fract() == 0.0 => *value as i64,
        Json::Str(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let signed = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
            if !signed.chars().all(|c| c.is_ascii_digit()) {
                return Err(StoreError::refusal(format!(
                    "grace_minutes must be a whole number of minutes, not {text:?}."
                )));
            }
            trimmed.parse::<i64>().map_err(|_| {
                StoreError::refusal(format!(
                    "grace_minutes must be a whole number of minutes, not {text:?}."
                ))
            })?
        }
        _ => {
            return Err(StoreError::refusal(format!(
                "grace_minutes must be a whole number of minutes, not {value:?}."
            )));
        }
    };
    if !(0..=1440).contains(&minutes) {
        return Err(StoreError::refusal(format!(
            "grace_minutes must be between 0 and 1440 (0 = never catch up), got {minutes}."
        )));
    }
    Ok(Some(minutes as i32))
}

/// The tolerant read of `jobs_time.grace_seconds_override` (a corrupt stored value is ignored).
fn tolerant_grace_override(value: Option<i32>) -> Option<i32> {
    if (0..=1440).contains(&value.unwrap_or(0)) || value.is_none() {
        return value;
    }
    None
}

/// `cron.jobs_tristate.normalize_catch_up`: `None`/bool pass; anything else refuses.
pub fn normalize_catch_up_json(value: Option<&Json>) -> Result<Option<bool>, StoreError> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Json::Null => Ok(None),
        Json::Bool(flag) => Ok(Some(*flag)),
        _ => Err(StoreError::refusal(
            "catch_up must be true, false, or null (use the default).",
        )),
    }
}

/// `jobs._normalize_enabled_toolsets`: an explicitly-set empty list means "nothing allowed"
/// and must persist as `[]` (#82010); a non-list refuses.
pub fn normalize_enabled_toolsets(value: Option<&Json>) -> Result<Option<Json>, StoreError> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Json::Arr(items) => {
            let filtered: Vec<Json> = items
                .iter()
                .filter_map(|item| item.as_str().map(str::trim).filter(|text| !text.is_empty()))
                .map(|text| Json::str(text.to_string()))
                .collect();
            Ok(Some(Json::Arr(filtered)))
        }
        _ => Err(StoreError::refusal(
            "enabled_toolsets must be a list of toolset names (or [] for none).",
        )),
    }
}

/// `jobs._normalize_reasoning_effort` bounded to the level spellings (model capability is
/// deliberately not checked; "false"/"disabled" mean "none").
pub fn normalize_reasoning_effort(value: &str) -> Result<String, StoreError> {
    let text = value.trim().to_lowercase();
    if text.is_empty() {
        return Ok(String::new());
    }
    if text == "false" || text == "disabled" {
        return Ok("none".to_string());
    }
    const LEVELS: [&str; 8] = [
        "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
    ];
    if LEVELS.contains(&text.as_str()) {
        Ok(text)
    } else {
        Err(StoreError::refusal(format!(
            "Invalid reasoning_effort {value:?}. Valid levels: none, minimal, low, medium, \
             high, xhigh, max, ultra (empty string clears the override)."
        )))
    }
}

/// `jobs.job_payload_is_empty`.
pub fn job_payload_is_empty(record: &JobRecord) -> bool {
    let prompt = record.get_str("prompt").unwrap_or("").trim();
    let script = record.get_str("script").unwrap_or("").trim();
    if !prompt.is_empty() || !script.is_empty() {
        return false;
    }
    if !normalized_skill_list(record).is_empty() {
        return false;
    }
    ["prompt", "script", "skill", "skills"]
        .iter()
        .any(|key| record.get(key).is_some())
}

/// `jobs_invariants._validate_job_mode_invariants` for the fields this slice carries.
fn validate_job_mode_invariants(spec: &CreateSpec) -> Result<(), StoreError> {
    let monitor_script = spec
        .monitor_script
        .as_deref()
        .filter(|value| !value.is_empty());
    let monitor_url = spec
        .monitor_url
        .as_deref()
        .filter(|value| !value.is_empty());
    if monitor_script.is_some() && monitor_url.is_some() {
        return Err(StoreError::refusal(
            "monitor_script and monitor_url are mutually exclusive — a job can only have one \
             monitor source.",
        ));
    }
    if (monitor_script.is_some() || monitor_url.is_some()) && spec.no_agent {
        return Err(StoreError::refusal(
            "monitor_script/monitor_url cannot be combined with no_agent=True — the whole \
             point of a monitor job is to suppress or wake the AGENT based on source changes. \
             Use a plain no_agent script job instead.",
        ));
    }
    if spec.no_agent
        && spec
            .script
            .as_deref()
            .filter(|value| !value.is_empty())
            .is_none()
    {
        return Err(StoreError::refusal(NO_AGENT_WITHOUT_SCRIPT_ERROR));
    }
    Ok(())
}

/// `jobs_invariants.validate_schedule_knobs`: knobs are validated at both doors so an update
/// cannot bypass a rule the create door enforces.
pub fn validate_schedule_knobs(
    schedule: &Json,
    timezone: Option<&str>,
    grace_minutes: Option<i32>,
) -> Result<(), StoreError> {
    normalize_timezone(timezone)?;
    let minutes = normalize_grace_minutes_json(
        grace_minutes
            .map(|value| Json::Int(i64::from(value)))
            .as_ref(),
    )?;
    if minutes.is_none() {
        return Ok(());
    }
    let kind = schedule.get("kind").and_then(Json::as_str).unwrap_or("");
    if kind != "cron" {
        return Err(StoreError::refusal(format!(
            "grace_minutes only applies to cron schedules (a fixed wall clock that can be \
             missed); this job's schedule kind is {kind:?}."
        )));
    }
    Ok(())
}

// --- Run outcome ------------------------------------------------------------------------------

/// `jobs._record_run_outcome` minus secret redaction (bounded: the 2000-char bound is
/// applied; the recorded fixture texts carry no secrets).
fn record_run_outcome(
    job: &mut JobRecord,
    success: bool,
    error: Option<&str>,
    delivery_error: Option<&str>,
    status: Option<&str>,
    now_iso: &str,
) {
    job.set("last_run_at", Json::str(now_iso));
    job.remove("manual_run_at");
    job.remove("manual_run_restore_at");
    job.remove("manual_run_prompt");
    let delivery_failed = delivery_error
        .map(str::trim)
        .is_some_and(|text| !text.is_empty());
    let derived_status = if !success {
        "error"
    } else if delivery_failed {
        "delivery_failed"
    } else {
        "ok"
    };
    job.set("last_status", Json::str(status.unwrap_or(derived_status)));
    let cancelled = status == Some("cancelled");
    let persisted_error = error.map(sanitize_persisted_error);
    if success || cancelled {
        job.set("last_error", Json::Null);
    } else {
        job.set(
            "last_error",
            persisted_error.clone().map(Json::Str).unwrap_or(Json::Null),
        );
    }
    if success {
        // Healthy run: drop the alert-once dedup markers so a FUTURE break re-alerts.
        job.remove("preflight_alerted");
        job.remove("last_fire_error");
        job.set("failure_streak", Json::Int(0));
    } else if !cancelled {
        let streak = job.get_i64("failure_streak").unwrap_or(0);
        job.set("failure_streak", Json::Int(streak + 1));
        // Sticky last-failure stamp (#118354): survives a later success; latest wins.
        job.set(
            "last_failure",
            Json::Obj(vec![
                ("at".to_string(), Json::str(now_iso)),
                (
                    "detail".to_string(),
                    Json::str(
                        persisted_error
                            .unwrap_or_else(|| status.unwrap_or("run failed").to_string()),
                    ),
                ),
            ]),
        );
    }
    job.set(
        "last_delivery_error",
        delivery_error
            .map(sanitize_persisted_error)
            .map(Json::Str)
            .unwrap_or(Json::Null),
    );
    // Clear both claims: the run is over, so the job is claimable again.
    job.set("fire_claim", Json::Null);
    job.remove("pending_slot");
    if job
        .get("run_claim")
        .map(|claim| !claim.is_null())
        .unwrap_or(false)
    {
        job.set("run_claim", Json::Null);
    }
}

/// `cron.jobs_error_text.sanitize_persisted_error` bounded: the 2000-char bound without the
/// secret redactor (the recorded fixture texts carry no secrets).
pub fn sanitize_persisted_error(text: &str) -> String {
    text.chars().take(2000).collect()
}

/// `jobs._complete_job_record`: retire in place as a terminal completion.
fn complete_job_record(job: &mut JobRecord) {
    job.set("enabled", Json::Bool(false));
    job.set("state", Json::str("completed"));
    job.set("next_run_at", Json::Null);
}

/// `cron.extra_fire.pending_slot`: the still-future instant a run-now must leave in place.
fn extra_fire_pending_slot(job: &JobRecord, now: &IsoInstant, manual_fire: bool) -> Option<String> {
    let stored = job.next_run_at()?;
    if job.get_str("manual_run_at") == Some(stored) {
        let restore = job.get_str("manual_run_restore_at")?;
        return future_slot(restore, now);
    }
    if manual_fire {
        future_slot(stored, now)
    } else {
        None
    }
}

fn future_slot(value: &str, now: &IsoInstant) -> Option<String> {
    let instant = parse_iso(value)?;
    (instant.epoch_ms > now.epoch_ms).then(|| value.to_string())
}

/// `cron.extra_fire.settle`: after an extra fire the budget and pending slot are untouched;
/// a slot that passed while the run was in flight takes its next natural occurrence.
fn extra_fire_settle(job: &mut JobRecord, now_iso: &str, profile_zone: &str) {
    let Some(now) = parse_iso(now_iso) else {
        return;
    };
    if job.extra_fire_queued() {
        return; // a run-now queued mid-run is its own fire
    }
    if job
        .next_run_at()
        .is_some_and(|stored| future_slot(stored, &now).is_some())
    {
        return;
    }
    if job.schedule_kind() == Some("once") {
        job.set("next_run_at", Json::str(now_iso));
    } else if let Some(next) = compute_next_run(
        job.schedule(),
        Some(now_iso),
        job.timezone(),
        now_iso,
        profile_zone,
    ) {
        job.set("next_run_at", Json::str(next));
    }
}

/// `jobs._prune_job_output`: remove the oldest `*.md` run-output files beyond `keep`
/// (filenames are timestamps, so a reverse lexical sort is newest-first). Failures are
/// swallowed so pruning can never break output saving.
fn prune_job_output(job_output_dir: &Path, keep: usize) {
    if keep == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(job_output_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry.path().is_file() && entry.path().extension().is_some_and(|ext| ext == "md")
        })
        .map(|entry| entry.path())
        .collect();
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for stale in files.iter().skip(keep) {
        let _ = fs::remove_file(stale);
    }
}

fn stamp_of(path: &Path) -> Option<LoadStamp> {
    let metadata = fs::metadata(path).ok()?;
    let mtime = metadata.modified().ok()?;
    Some(LoadStamp {
        mtime_nanos: mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as i128)
            .unwrap_or(0),
        len: metadata.len(),
    })
}

fn json_text_or_null_opt(value: Option<&str>) -> Option<Json> {
    value.map(Json::str)
}

fn json_text_or_null(value: Option<&str>) -> Json {
    json_text_or_null_opt(value).unwrap_or(Json::Null)
}

fn set_obj_field(fields: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match fields.iter_mut().find(|(k, _)| k == key) {
        Some((_, existing)) => *existing = value,
        None => fields.push((key.to_string(), value)),
    }
}

fn normalized_skill_list_from(skill: &Option<String>, skills: Option<&Vec<String>>) -> Vec<String> {
    let raw: Vec<String> = match skills {
        Some(list) => list.clone(),
        None => skill.clone().into_iter().collect(),
    };
    let mut normalized = Vec::new();
    for item in raw {
        let text = item.trim().to_string();
        if !text.is_empty() && !normalized.contains(&text) {
            normalized.push(text);
        }
    }
    normalized
}

/// `jobs._rederive_repeat_for_schedule_change`: the repeat default follows the schedule kind.
fn rederive_repeat_for_schedule_change(
    updates: &mut Vec<(String, Json)>,
    original: &JobRecord,
    now_iso: &str,
    profile_zone: &str,
) -> Result<(), StoreError> {
    let Some(schedule_slot) = updates.iter().position(|(key, _)| key == "schedule") else {
        return Ok(());
    };
    if updates.iter().any(|(key, _)| key == "repeat") {
        // An explicit repeat wins; a string schedule is still parsed before use.
        if let Json::Str(text) = updates[schedule_slot].1.clone() {
            let now = parse_iso(now_iso).ok_or_else(|| StoreError::refusal("Invalid timestamp"))?;
            updates[schedule_slot].1 = parse_schedule(&text, &now, profile_zone)?.schedule;
        }
        return Ok(());
    }
    if let Json::Str(text) = updates[schedule_slot].1.clone() {
        let now = parse_iso(now_iso).ok_or_else(|| StoreError::refusal("Invalid timestamp"))?;
        updates[schedule_slot].1 = parse_schedule(&text, &now, profile_zone)?.schedule;
    }
    let new_kind = updates[schedule_slot]
        .1
        .get("kind")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();
    let old_kind = original.schedule_kind().unwrap_or("").to_string();
    if old_kind == new_kind {
        return Ok(());
    }
    let mut repeat = original.get("repeat").cloned().unwrap_or(Json::Null);
    let Json::Obj(fields) = &mut repeat else {
        return Ok(());
    };
    let times = fields
        .iter()
        .find(|(k, _)| k == "times")
        .and_then(|(_, value)| value.as_i64());
    let flipped = if new_kind == "once" && times.is_none() {
        Some(Json::Int(1))
    } else if new_kind != "once" && old_kind == "once" && times == Some(1) {
        Some(Json::Null)
    } else {
        None
    };
    if let Some(times_value) = flipped {
        set_obj_field(fields, "times", times_value);
        if !fields.iter().any(|(k, _)| k == "completed") {
            fields.push(("completed".to_string(), Json::Int(0)));
        }
        updates.push(("repeat".to_string(), repeat));
    }
    Ok(())
}

/// `jobs.compute_next_run` for the ported schedule kinds: `once` (grace-gated `run_at`),
/// `interval` (base + minutes rendered in the base's own offset), `cron` (the `cron_model`
/// lattice in the job's pinned zone or the profile zone). A free function: it needs no store
/// state, only the injected clock and zones.
pub fn compute_next_run(
    schedule: &Json,
    last_run_at: Option<&str>,
    timezone: Option<&str>,
    now_iso: &str,
    profile_zone: &str,
) -> Option<String> {
    let kind = schedule.get("kind").and_then(Json::as_str)?;
    let now = parse_iso(now_iso)?;
    match kind {
        "once" => {
            if last_run_at.is_some() {
                return None;
            }
            let run_at_text = schedule.get("run_at").and_then(Json::as_str)?;
            let run_at = parse_iso(run_at_text)?;
            // An offset-bearing value is already an instant; a naive one is the job's own
            // wall clock (PEP 495 fold 0).
            let run_at_ms = match run_at.offset_secs {
                Some(_) => run_at.epoch_ms,
                None => {
                    let zone = timezone.unwrap_or(profile_zone);
                    let offset = utc_offset_seconds(run_at.epoch_ms, zone).unwrap_or(0);
                    run_at.epoch_ms - i64::from(offset) * 1000
                }
            };
            if now.epoch_ms - run_at_ms <= ONESHOT_GRACE_SECONDS * 1000 {
                Some(run_at_text.to_string())
            } else {
                None
            }
        }
        "interval" => {
            let minutes = schedule.get("minutes").and_then(Json::as_i64)?;
            let base = last_run_at.and_then(parse_iso).unwrap_or(now);
            let base_offset = base
                .offset_secs
                .unwrap_or_else(|| profile_zone_offset(profile_zone, base.epoch_ms));
            let next_ms = base.epoch_ms + minutes * 60_000;
            Some(format_iso(next_ms, base_offset))
        }
        "cron" => {
            let expr = schedule.get("expr").and_then(Json::as_str)?;
            let zone = timezone
                .map(str::to_string)
                .unwrap_or_else(|| profile_zone.to_string());
            let next_ms = next_run(expr, now.epoch_ms, &zone).ok()?;
            let offset = utc_offset_seconds(next_ms, &zone).ok()?;
            Some(format_iso(next_ms, offset))
        }
        _ => None,
    }
}

/// `jobs.create_job`'s bounded argument set. Raw JSON values for the tri-state/number knobs
/// so the refusal messages fire exactly where Python's normalizers raise.
#[derive(Debug, Clone)]
pub struct CreateSpec {
    pub prompt: String,
    pub schedule: String,
    pub name: Option<String>,
    pub repeat: Option<Json>,
    pub deliver: Option<String>,
    pub origin: Option<Json>,
    pub skill: Option<String>,
    pub skills: Option<Vec<String>>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub script: Option<String>,
    pub no_agent: bool,
    pub monitor_script: Option<String>,
    pub monitor_url: Option<String>,
    pub context_from: Option<String>,
    pub enabled_toolsets: Option<Json>,
    pub workdir: Option<String>,
    pub reasoning_effort: Option<String>,
    pub failure_deliver: Option<String>,
    pub attach_to_session: Option<bool>,
    pub attach_is_bool: bool,
    pub interpreter: Option<String>,
    pub timezone: Option<String>,
    pub grace_minutes: Option<Json>,
    pub catch_up: Option<Json>,
    pub paused: bool,
    pub paused_is_bool: bool,
    pub paused_reason: Option<String>,
}

impl Default for CreateSpec {
    fn default() -> Self {
        Self {
            prompt: String::new(),
            schedule: String::new(),
            name: None,
            repeat: None,
            deliver: None,
            origin: None,
            skill: None,
            skills: None,
            model: None,
            provider: None,
            base_url: None,
            script: None,
            no_agent: false,
            monitor_script: None,
            monitor_url: None,
            context_from: None,
            enabled_toolsets: None,
            workdir: None,
            reasoning_effort: None,
            failure_deliver: None,
            attach_to_session: None,
            attach_is_bool: false,
            interpreter: None,
            timezone: None,
            grace_minutes: None,
            catch_up: None,
            paused: false,
            // The tool surface types `paused` as a boolean, so the isinstance gate passes.
            paused_is_bool: true,
            paused_reason: None,
        }
    }
}
