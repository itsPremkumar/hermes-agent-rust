//! F1 config-version-stamp **pure helpers**: raw stamp detection and staleness
//! decisions over injected facts.
//!
//! Rust port of the decision layers of `hermes_cli/config_version_stamp.py`:
//!
//! * [`coerce_config_version`] / [`latest_from_default`] — `_coerce_config_version`
//!   and its `or 1` use against `DEFAULT_CONFIG["_config_version"]`.
//! * [`read_stamp`] — the branch tree of `read_config_version_stamp` (missing file,
//!   parse failure, non-mapping root, absent key, explicit value) and the exact
//!   `InvalidUserConfigError` text of a strict caller. `config_exists`,
//!   `read_config_doc`, `get_config_path` and the warning sink are injected facts.
//! * [`check_version`] / [`newer_stamp_message`] — `check_config_version`'s
//!   `(0 if stamp is None else stamp, latest)` composition and the newer-build
//!   explanation. The latest version is injected, never read from a module constant.
//! * [`note_first_stamp_core`] — the guard and the left-core/browser-env decisions
//!   of `note_first_stamp`; the frozen-worker answer, `LEFT_CORE` left-at versions
//!   and `adopt_agent_browser_env` moves are injected.
//! * [`missing_stamp_decision`] — the decision core of `stamp_missing_config`
//!   (file-exists / managed / no browser moves → no write).
//! * [`stamp_disposition`] — the inline version gate of
//!   `hermes_cli.config.py::migrate_config` (lines 1185, 1203-1220):
//!   `has_explicit_version`, `floor_refused`, `newer`, the warning and `stamp_to`.
//!   There is no named Python helper for that inline decision; the expressions are
//!   ported verbatim over injected facts, with the host-specific floor message
//!   injected as text.
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads or logs. Fixtures:
//! `migration/fixtures/config_version_stamp.json` (generator
//! `migration/gen_config_version_stamp_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Injected outcome of `config_backend.read_config_doc(config_path)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StampDocument {
    /// Exception text when `read_config_doc` raised (empty when it returned).
    pub error: String,
    /// True when `read_config_doc` raised instead of returning a document.
    pub failed: bool,
    /// The parsed document; `Null` stands for an empty file / bare document.
    pub value: Value,
}

/// Every external fact the stamp decisions read. The config document, the file and
/// managed flags, the frozen-worker answer, the left-core versions, the browser-env
/// moves and the migration failure are injected; no global state is consulted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StampFacts {
    /// `get_config_path()` rendered as text, used verbatim in strict refusal messages.
    pub config_path: String,
    /// `DEFAULT_CONFIG["_config_version"]` coerced with `or 1`, injected.
    pub latest_version: i64,
    /// `config_migrations.SUPPORT_FLOOR_VERSION`, injected.
    pub support_floor: i64,
    /// `config_backend.config_exists(config_path)`.
    pub config_exists: bool,
    /// `config_backend.read_config_doc(config_path)` outcome.
    pub document: StampDocument,
    /// `raise_on_parse_error` of the real reader.
    pub raise_on_parse_error: bool,
    /// `agent.safe_worker_policy.worker_config_snapshot() is not None`.
    pub worker_frozen: bool,
    /// Sorted `{feature.left_at for feature in LEFT_CORE if feature.left_at}`.
    pub left_core_versions: Vec<i64>,
    /// `hermes_cli.config.is_managed()`.
    pub managed: bool,
    /// Injected `adopt_agent_browser_env(home, to_write)` result for a first stamp.
    pub first_stamp_browser_moves: Vec<String>,
    /// The first migration step that raised, feeding `stamp_to` (or `None`).
    pub failed_step: Option<i64>,
    /// Injected `support_floor_message()` text (the real one embeds a host path).
    pub support_floor_message: String,
}

/// The `(stamp, latest)` result of the raw read, plus its fallback/refusal flags.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StampRead {
    /// `None` = parsed file with no `_config_version` key (legacy-key steps only).
    pub stamp: Option<i64>,
    /// `None` on a strict refusal (the real Python call raises instead of returning).
    pub latest: Option<i64>,
    /// Exact `InvalidUserConfigError` message for a strict refusal, if any.
    pub refusal: Option<String>,
    /// Missing file / unparseable / non-mapping root under a tolerant caller.
    pub reads_as_latest: bool,
}

/// `check_config_version`: `None` stamps read as version 0.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckedVersion {
    pub current_version: i64,
    pub latest: i64,
}

/// The observable core of `note_first_stamp`: which left-core rows are recorded and
/// which browser moves are returned (both empty on a short-circuit/frozen worker).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FirstStamp {
    pub core_versions: Vec<i64>,
    pub browser_moves: Vec<String>,
}

/// The observable core of `stamp_missing_config`: whether a config was written and
/// the first-stamp mapping it would contain.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MissingStamp {
    pub wrote: bool,
    pub config: Value,
}

/// The inline `migrate_config` gate over a raw stamp.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StampDisposition {
    pub has_explicit_version: bool,
    pub floor_refused: bool,
    pub newer: bool,
    /// Warning text when the gate refuses (`newer_stamp_message` or floor message).
    pub warning: Option<String>,
    /// Version stamped after the migration pass (`None` = stays unversioned).
    pub stamp_to: Option<i64>,
}

/// Full verdict of the pure version-stamp layer over [`StampFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StampVerdict {
    pub stamp: Option<i64>,
    pub latest: i64,
    pub current_version: i64,
    /// Parsed config with no version key: `run_migrations(unversioned=True)`.
    pub unversioned: bool,
    pub reads_as_latest: bool,
    pub refusal: Option<String>,
    /// `newer_stamp_message` when an explicit stamp is ahead of this build.
    pub newer_message: Option<String>,
    pub floor_refused: bool,
    pub newer: bool,
    pub refusal_warning: Option<String>,
    pub stamp_to: Option<i64>,
    pub first_stamp_core_versions: Vec<i64>,
    pub first_stamp_browser_moves: Vec<String>,
    pub wrote_missing_stamp: bool,
    pub first_stamp_config: Value,
}

/// Python `int(text)` for a decimal string (trims, optional sign, underscores only
/// between digits) or `None` when Python would raise `ValueError`.
fn parse_python_int(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (sign, digits) = match trimmed.as_bytes().first() {
        Some(b'+') => (1_i64, &trimmed[1..]),
        Some(b'-') => (-1_i64, &trimmed[1..]),
        _ => (1_i64, trimmed),
    };
    let bytes = digits.as_bytes();
    if bytes.first().is_none_or(|byte| !byte.is_ascii_digit())
        || bytes.last().is_none_or(|byte| !byte.is_ascii_digit())
    {
        return None;
    }
    let mut cleaned = String::with_capacity(digits.len());
    let mut after_underscore = false;
    for byte in bytes {
        if *byte == b'_' {
            if after_underscore {
                return None;
            }
            after_underscore = true;
        } else if byte.is_ascii_digit() {
            cleaned.push(*byte as char);
            after_underscore = false;
        } else {
            return None;
        }
    }
    cleaned.parse::<i64>().ok().map(|number| sign * number)
}

/// `hermes_cli.config_version_stamp._coerce_config_version` over a JSON-shaped value.
/// Booleans are invalid stamps (`0`), as in Python where `bool` is an `int` subclass
/// but is rejected before `int(value)`.
pub fn coerce_config_version(value: &Value) -> i64 {
    let parsed = match value {
        Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => 0,
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|number| number as i64))
            .unwrap_or(0),
        Value::String(text) => parse_python_int(text).unwrap_or(0),
    };
    parsed.max(0)
}

/// `_coerce_config_version(DEFAULT_CONFIG.get("_config_version", 1)) or 1`.
pub fn latest_from_default(value: &Value) -> i64 {
    coerce_config_version(value).max(1)
}

/// `hermes_cli.config_version_stamp.newer_stamp_message`, with `latest` injected
/// instead of read from the Python module constant.
pub fn newer_stamp_message(stamp: i64, latest: i64) -> String {
    format!(
        "config.yaml is at version {stamp}, written by a newer Hermes (this build knows up to {latest}). No migration runs on it, so this build does not rewrite settings the newer one wrote. Update Hermes to migrate it."
    )
}

/// Python `type(value).__name__` for the scalar shapes a YAML root can take.
fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Pure branch tree of `read_config_version_stamp` over injected facts.
pub fn read_stamp(
    config_exists: bool,
    document: &StampDocument,
    latest: i64,
    raise_on_parse_error: bool,
    config_path: &str,
) -> StampRead {
    if !config_exists {
        return StampRead {
            stamp: Some(latest),
            latest: Some(latest),
            reads_as_latest: true,
            ..Default::default()
        };
    }
    if document.failed {
        if raise_on_parse_error {
            return StampRead {
                refusal: Some(format!(
                    "Cannot inspect {config_path}: config.yaml is not valid YAML ({})",
                    document.error
                )),
                ..Default::default()
            };
        }
        return StampRead {
            stamp: Some(latest),
            latest: Some(latest),
            reads_as_latest: true,
            ..Default::default()
        };
    }
    let empty = Value::Object(Map::new());
    let parsed = if document.value.is_null() {
        &empty
    } else {
        &document.value
    };
    if !parsed.is_object() && raise_on_parse_error {
        return StampRead {
            refusal: Some(format!(
                "Cannot inspect {config_path}: config.yaml top-level value must be a mapping, got {}",
                python_type_name(parsed)
            )),
            ..Default::default()
        };
    }
    let stamp = parsed.get("_config_version").map(coerce_config_version);
    StampRead {
        stamp,
        latest: Some(latest),
        ..Default::default()
    }
}

/// `check_config_version`: a raw read of `None` is reported as version 0.
pub fn check_version(stamp: Option<i64>, latest: i64) -> CheckedVersion {
    CheckedVersion {
        current_version: stamp.unwrap_or(0),
        latest,
    }
}

/// The `note_first_stamp` guard: do nothing when the file is already stamped or the
/// pending write carries no version to stamp.
pub fn first_stamp_needed(on_disk: &Value, to_write: &Value) -> bool {
    !(on_disk.get("_config_version").is_some() || to_write.get("_config_version").is_none())
}

fn first_stamp_decision(
    worker_frozen: bool,
    left_core_versions: &[i64],
    browser_moves: &[String],
) -> FirstStamp {
    if worker_frozen {
        return FirstStamp::default();
    }
    let mut core_versions = left_core_versions.to_vec();
    core_versions.sort_unstable();
    core_versions.dedup();
    FirstStamp {
        core_versions,
        browser_moves: browser_moves.to_vec(),
    }
}

/// Pure core of `note_first_stamp` over the injected guard/side-effect answers.
pub fn note_first_stamp_core(
    on_disk: &Value,
    to_write: &Value,
    worker_frozen: bool,
    left_core_versions: &[i64],
    browser_moves: &[String],
) -> FirstStamp {
    if !first_stamp_needed(on_disk, to_write) {
        return FirstStamp::default();
    }
    first_stamp_decision(worker_frozen, left_core_versions, browser_moves)
}

/// Pure decision core of `stamp_missing_config`: no write when the file exists, the
/// home is managed, or the first stamp finds no browser settings to carry over.
pub fn missing_stamp_decision(
    config_exists: bool,
    managed: bool,
    first_stamp: &FirstStamp,
    latest: i64,
) -> MissingStamp {
    if config_exists || managed || first_stamp.browser_moves.is_empty() {
        return MissingStamp::default();
    }
    let mut config = Map::new();
    config.insert("_config_version".to_string(), Value::from(latest));
    MissingStamp {
        wrote: true,
        config: Value::Object(config),
    }
}

/// The inline `migrate_config` stamp gate, ported verbatim over injected facts.
pub fn stamp_disposition(
    stamp: Option<i64>,
    latest: i64,
    support_floor: i64,
    failed_step: Option<i64>,
    floor_message: &str,
) -> StampDisposition {
    let has_explicit_version = stamp.is_some();
    let current = stamp.unwrap_or(0);
    let floor_refused = has_explicit_version && current < support_floor && current < latest;
    let newer = has_explicit_version && current > latest;
    let warning = if newer {
        Some(newer_stamp_message(current, latest))
    } else if floor_refused {
        Some(floor_message.to_string())
    } else {
        None
    };
    let stamp_to = match failed_step {
        None => Some(latest),
        Some(failed) if has_explicit_version => Some(current.max(failed - 1)),
        Some(_) => None,
    };
    StampDisposition {
        has_explicit_version,
        floor_refused,
        newer,
        warning,
        stamp_to,
    }
}

/// Compose every pure stamp decision over one injected fact bundle.
pub fn stamp_verdict(facts: &StampFacts) -> StampVerdict {
    let read = read_stamp(
        facts.config_exists,
        &facts.document,
        facts.latest_version,
        facts.raise_on_parse_error,
        &facts.config_path,
    );
    let checked = check_version(read.stamp, facts.latest_version);
    let newer_message = read
        .stamp
        .filter(|stamp| *stamp > facts.latest_version)
        .map(|stamp| newer_stamp_message(stamp, facts.latest_version));
    let disposition = stamp_disposition(
        read.stamp,
        facts.latest_version,
        facts.support_floor,
        facts.failed_step,
        &facts.support_floor_message,
    );
    let mut to_write = Map::new();
    to_write.insert(
        "_config_version".to_string(),
        Value::from(facts.latest_version),
    );
    let first = note_first_stamp_core(
        &Value::Null,
        &Value::Object(to_write),
        facts.worker_frozen,
        &facts.left_core_versions,
        &facts.first_stamp_browser_moves,
    );
    let missing = missing_stamp_decision(
        facts.config_exists,
        facts.managed,
        &first,
        facts.latest_version,
    );
    StampVerdict {
        stamp: read.stamp,
        latest: checked.latest,
        current_version: checked.current_version,
        unversioned: read.stamp.is_none(),
        reads_as_latest: read.reads_as_latest,
        refusal: read.refusal,
        newer_message,
        floor_refused: disposition.floor_refused,
        newer: disposition.newer,
        refusal_warning: disposition.warning,
        stamp_to: disposition.stamp_to,
        first_stamp_core_versions: first.core_versions,
        first_stamp_browser_moves: first.browser_moves,
        wrote_missing_stamp: missing.wrote,
        first_stamp_config: missing.config,
    }
}
