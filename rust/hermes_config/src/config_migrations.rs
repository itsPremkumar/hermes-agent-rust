//! F1 config-migration **pure helpers**: version gates, step-ladder decisions and
//! the decision cores of the config-migration steps over injected dictionaries.
//!
//! Rust port of the decision layers of two pinned Python siblings:
//!
//! * [`due_steps`] / [`run_migrations_decision`] — the version gate and
//!   stop-on-failure ladder of `hermes_cli/config_migrations.py::run_migrations`:
//!   a step is due when `current_ver < target_ver` or the version is in
//!   `STAMP_INDEPENDENT_STEPS`; an unversioned config gets only `LEGACY_KEY_STEPS`.
//!   Step bodies are injected as `failures` (version → exception text) instead of
//!   being executed, so nothing reads a config file.
//! * [`lower_is`], [`matches_stale_default`], [`rewrite_stale_defaults_due`] — the
//!   predicates built by `_lower_is`, `_rewrite_stale_default` and the `due`
//!   comprehension of `_rewrite_stale_defaults`.
//! * [`write_approval_from_mode`], [`folded_async_children`], [`cleaned_toolsets`],
//!   [`disabled_mcp_servers`] — the decision cores of steps 29, 33, 39 and 46.
//! * [`config_decided`], [`backend_removed_note`], [`browser_value_from_env`] and
//!   [`move_agent_browser_env`] — the pure helpers of
//!   `hermes_cli/config_migrations_browser.py` (step 52). Its dotenv/process-env
//!   read (`_agent_browser_env`), filesystem check (`_inside_pm_store`) and
//!   host-dependent `os.path` answers are injected facts, never read here.
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads or logs. Printing, warnings and persistence in the Python
//! originals are not part of any return value and are intentionally dropped.
//! Fixtures: `migration/fixtures/config_migrations.json` (generator
//! `migration/gen_config_migrations_fixtures.py`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `SUPPORT_FLOOR_VERSION` of `hermes_cli/config_migrations.py`.
pub const SUPPORT_FLOOR_VERSION: i64 = 12;

/// Target versions of `config_migrations.MIGRATIONS`, in registry order.
pub const MIGRATION_VERSIONS: &[i64] = &[
    12, 13, 14, 16, 17, 21, 23, 25, 29, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45,
    46, 47, 48, 49, 50, 51, 52, 53,
];

/// `config_migrations.LEGACY_KEY_STEPS`: the only steps an unversioned config gets.
pub const LEGACY_KEY_STEPS: &[i64] = &[12, 14, 16, 17, 29, 33, 38, 39, 42, 43, 46, 50, 51, 52];

/// `config_migrations.STAMP_INDEPENDENT_STEPS`: due whatever the stamp says.
pub const STAMP_INDEPENDENT_STEPS: &[i64] = &[46, 50];

/// `_AGENT_BROWSER_ENV_KEYS`: the five injected env names → `browser.*` keys, in order.
pub const BROWSER_ENV_KEYS: &[(&str, &str)] = &[
    ("AGENT_BROWSER_EXECUTABLE_PATH", "executable_path"),
    ("AGENT_BROWSER_PROFILE", "user_data_dir"),
    ("AGENT_BROWSER_ARGS", "chromium_args"),
    ("AGENT_BROWSER_HEADED", "headed"),
    ("AGENT_BROWSER_ENGINE", "engine"),
];

/// `config_migrations_browser._BACKEND_REASONS`, the retired `browser.backend` notes.
const BACKEND_REASONS: &[(&str, &str)] = &[
    (
        "browser-use",
        "browser_exec (Browser Use mode) is the only browser now",
    ),
    (
        "agent-browser",
        "agent-browser left Hermes; browser_exec is the browser now",
    ),
    (
        "camofox",
        "Camofox is now the camofox plugin (`hermes plugins install camofox`)",
    ),
    (
        "local",
        "browser_exec launches Hermes's packaged Chromium itself (browser.cloud_provider: local)",
    ),
    (
        "browserbase",
        "a cloud browser is chosen with browser.cloud_provider (`hermes tools` → Browser Automation)",
    ),
    (
        "firecrawl",
        "a cloud browser is chosen with browser.cloud_provider (`hermes tools` → Browser Automation)",
    ),
    (
        "nous",
        "a cloud browser is chosen with browser.cloud_provider (`hermes tools` → Browser Automation)",
    ),
];

/// Host-dependent answers `config_migrations_browser` would get from the filesystem
/// and `os.path`. Synthetic values are injected by the caller; nothing is resolved here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserPathFacts {
    /// Home used by `os.path.expanduser` for a leading `~`.
    pub home: String,
    /// cwd used by `os.path.abspath` for a relative `user_data_dir`.
    pub cwd: String,
    /// Executable-path values for which `_inside_pm_store` answers true.
    pub pm_store_paths: Vec<String>,
}

/// Every external fact the migration decisions read. The config layers, per-step
/// failures and AGENT_BROWSER_* values are injected; no global state is consulted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MigrationFacts {
    /// On-disk `_config_version`, captured ONCE before any step runs.
    pub current_version: i64,
    /// No `_config_version` stamp: only `LEGACY_KEY_STEPS` may run.
    pub unversioned: bool,
    /// Step version → exception text, standing in for a step that raises.
    pub failures: BTreeMap<i64, String>,
    /// `run_migrations(stop_at_failure=...)`.
    pub stop_at_failure: bool,
    /// Injected raw config mapping the step decision cores inspect.
    pub config: Value,
    /// Injected AGENT_BROWSER_* values, as `_agent_browser_env` would return them.
    pub agent_browser_env: BTreeMap<String, String>,
    /// Injected answers for the browser path predicates.
    pub paths: BrowserPathFacts,
}

/// The pure part of `run_migrations`: which steps were due, which actually ran and
/// where the ladder stopped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LadderVerdict {
    /// Versions whose two gates are open (what would run with no failures).
    pub due_steps: Vec<i64>,
    /// Versions reached before the first failure (or the whole ladder).
    pub executed_steps: Vec<i64>,
    /// First step version that raised, if any.
    pub failed_step: Option<i64>,
    /// Exact `run_migrations` warning for that failure, if any.
    pub failed_warning: Option<String>,
}

/// Result of the pure core of `move_agent_browser_env`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserMove {
    /// The browser mapping after the env values were moved into it.
    pub browser: Value,
    /// `NAME → browser.key` records, in `_AGENT_BROWSER_ENV_KEYS` order.
    pub moved: Vec<String>,
    /// Notices for relative profiles pinned to an absolute directory.
    pub pinned: Vec<String>,
}

/// Full verdict of the pure migration-decision layer over [`MigrationFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MigrationVerdict {
    pub due_steps: Vec<i64>,
    pub executed_steps: Vec<i64>,
    pub failed_step: Option<i64>,
    pub failed_warning: Option<String>,
    /// `_migrate_to_29`: `write_mode` → `write_approval` per persisted subsystem.
    pub write_approval: Value,
    /// `_migrate_to_33`: raised `max_concurrent_children`, when a deprecated value folds in.
    pub folded_async_children: Option<i64>,
    /// `_migrate_to_39`: saved toolset lists with the retired `bfl` entry removed.
    pub cleaned_toolsets: Value,
    /// `_migrate_to_46`: MCP servers whose `disabled` became `enabled: false`, sorted.
    pub disabled_mcp_servers: Vec<String>,
    /// `_config_decided` for each `browser.*` key, in `_AGENT_BROWSER_ENV_KEYS` order.
    pub browser_decided: Value,
    /// `_backend_removed_note` when a `browser.backend` was persisted.
    pub backend_note: Option<String>,
    /// Browser mapping after the pure env move.
    pub browser: Value,
    pub browser_moves: Vec<String>,
    pub browser_pinned: Vec<String>,
    /// `current_ver < SUPPORT_FLOOR_VERSION` (the caller's gate, not `run_migrations`).
    pub below_floor: bool,
}

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`, `null`
/// are falsy).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str(value)` for the scalar shapes config keys use.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value)
            .unwrap_or_default()
            .replace('"', "'"),
    }
}

/// Python `==` on JSON values: `1 == 1.0`, `True == 1`, recursive on containers.
fn py_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(xi), Some(yi)) => xi == yi,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Bool(x), Value::Number(y)) | (Value::Number(y), Value::Bool(x)) => {
            let number = if *x { 1.0 } else { 0.0 };
            y.as_f64() == Some(number)
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| py_equal(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(key, value)| y.get(key).is_some_and(|other| py_equal(value, other)))
        }
        _ => false,
    }
}

/// Python `int(value)` for the JSON shapes a config value can take, or `None` when
/// Python would raise `TypeError`/`ValueError`.
fn python_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|n| n as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

/// `hermes_cli.config_migrations._parse_boolish` (via `tools/mcp_tool_common.py`).
fn parse_boolish(value: &Value, default: bool) -> bool {
    match value {
        Value::Null => default,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            _ => default,
        },
        Value::Array(_) | Value::Object(_) => default,
    }
}

/// The caller's below-floor gate for `SUPPORT_FLOOR_VERSION`.
pub fn below_floor(current_version: i64) -> bool {
    current_version < SUPPORT_FLOOR_VERSION
}

pub fn is_legacy_key_step(version: i64) -> bool {
    LEGACY_KEY_STEPS.contains(&version)
}

pub fn is_stamp_independent_step(version: i64) -> bool {
    STAMP_INDEPENDENT_STEPS.contains(&version)
}

/// The two gates of `run_migrations` at lines 978-979, over the pinned registry.
pub fn due_steps(current_version: i64, unversioned: bool) -> Vec<i64> {
    MIGRATION_VERSIONS
        .iter()
        .copied()
        .filter(|version| {
            (*version > current_version || is_stamp_independent_step(*version))
                && (!unversioned || is_legacy_key_step(*version))
        })
        .collect()
}

/// Replay the `run_migrations` ladder with every step body injected as a possible
/// failure. The first failure records the exact Python warning and, unless
/// `stop_at_failure` is false, ends the pass.
pub fn run_migrations_decision(
    current_version: i64,
    unversioned: bool,
    failures: &BTreeMap<i64, String>,
    stop_at_failure: bool,
) -> LadderVerdict {
    let due = due_steps(current_version, unversioned);
    let mut executed = Vec::new();
    let mut failed_step = None;
    let mut failed_warning = None;
    for version in due {
        executed.push(version);
        if let Some(exc) = failures.get(&version) {
            failed_step = Some(version);
            failed_warning = Some(format!(
                "config migration to v{version} failed: {exc}. It and the steps after it run again on the next start (`hermes doctor` shows it)"
            ));
            if stop_at_failure {
                break;
            }
        }
    }
    LadderVerdict {
        due_steps: due_steps(current_version, unversioned),
        executed_steps: executed,
        failed_step,
        failed_warning,
    }
}

/// `config_migrations._lower_is(word)`: a trimmed, case-insensitive string match.
pub fn lower_is(value: &Value, word: &str) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.trim().to_lowercase() == word)
}

/// The match of `_rewrite_stale_default`: only a still-equal OLD default is rewritten.
pub fn matches_stale_default(current: &Value, old: &Value) -> bool {
    py_equal(current, old)
}

/// The `due` comprehension of `_rewrite_stale_defaults` over injected `(key, old)` rows.
pub fn rewrite_stale_defaults_due(section: &Value, rows: &[(String, Value)]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, (key, old))| {
            section
                .get(key.as_str())
                .is_some_and(|value| py_equal(value, old))
        })
        .map(|(index, _)| index)
        .collect()
}

/// `_migrate_to_29`: `write_mode` → `write_approval`, only `"approve"` gates writes.
pub fn write_approval_from_mode(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.trim().to_lowercase() == "approve")
}

/// `_migrate_to_33`: fold a raised deprecated `max_async_children` into
/// `max_concurrent_children` (the max wins), then drop the old key. `None` means no
/// cap needs writing.
pub fn folded_async_children(delegation: &Value) -> Option<i64> {
    let old_async = python_int(delegation.get("max_async_children")?)?;
    if old_async <= 3 {
        return None;
    }
    let current = delegation.get("max_concurrent_children");
    let current_children = current.and_then(python_int).unwrap_or(3);
    if old_async > current_children {
        Some(old_async)
    } else {
        None
    }
}

/// `_migrate_to_39`: strip the retired `bfl` toolset from saved lists, preserving
/// every other entry and platform. Only changed sections are returned.
pub fn cleaned_toolsets(config: &Value) -> Value {
    let mut out = Map::new();
    for name in ["platform_toolsets", "known_builtin_toolsets"] {
        let Some(mapping) = config.get(name).and_then(Value::as_object) else {
            continue;
        };
        let mut changed = false;
        let mut result = Map::new();
        for (platform, toolsets) in mapping {
            match toolsets.as_array() {
                Some(list) if list.iter().any(|item| item.as_str() == Some("bfl")) => {
                    let cleaned: Vec<Value> = list
                        .iter()
                        .filter(|item| item.as_str() != Some("bfl"))
                        .cloned()
                        .collect();
                    result.insert(platform.clone(), Value::Array(cleaned));
                    changed = true;
                }
                _ => {
                    result.insert(platform.clone(), toolsets.clone());
                }
            }
        }
        if changed {
            out.insert(name.to_string(), Value::Object(result));
        }
    }
    Value::Object(out)
}

/// `_migrate_to_46`: MCP servers whose legacy truthy `disabled` becomes
/// `enabled: false`; sorted by server name as the Python step records them.
pub fn disabled_mcp_servers(config: &Value) -> Vec<String> {
    let Some(servers) = config.get("mcp_servers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut names: Vec<String> = servers
        .iter()
        .filter(|(_name, entry)| {
            entry.as_object().is_some_and(|fields| {
                fields.contains_key("disabled")
                    && parse_boolish(fields.get("disabled").unwrap_or(&Value::Null), false)
            })
        })
        .map(|(name, _entry)| name.clone())
        .collect();
    names.sort();
    names
}

/// `config_migrations_browser._config_decided`: whether the config value already
/// won over its AGENT_BROWSER_* variable.
pub fn config_decided(key: &str, current: &Value) -> bool {
    match key {
        "engine" => {
            let text = if py_truthy(current) {
                py_str(current)
            } else {
                String::new()
            };
            let word = text.trim().to_lowercase();
            word != "auto" && !word.is_empty()
        }
        "headed" => {
            if current.is_null() {
                false
            } else {
                let word = py_str(current).trim().to_lowercase();
                matches!(word.as_str(), "true" | "1" | "yes")
            }
        }
        _ => {
            !(current.is_null()
                || current.as_str() == Some("")
                || current.as_array().is_some_and(Vec::is_empty))
        }
    }
}

/// `config_migrations_browser._backend_removed_note`.
pub fn backend_removed_note(backend: &Value) -> String {
    let value = match backend {
        Value::Null | Value::Bool(_) => String::new(),
        other => py_str(other).trim().to_string(),
    };
    if value.is_empty() {
        return "removed browser.backend (unset)".to_string();
    }
    let lowered = value.to_lowercase();
    let reason = BACKEND_REASONS
        .iter()
        .find(|(name, _reason)| *name == lowered)
        .map_or("browser_exec is the only browser now", |(_, reason)| {
            *reason
        });
    format!("removed browser.backend: {value} — {reason}")
}

/// `os.path.expanduser` for the injected home: only `~` and `~/` are special here.
fn expanduser(value: &str, home: &str) -> String {
    if value == "~" {
        home.to_string()
    } else if let Some(rest) = value.strip_prefix("~/") {
        format!("{}/{}", home.trim_end_matches('/'), rest)
    } else {
        value.to_string()
    }
}

/// `os.path.isabs` (ntpath semantics: root or drive absolute).
fn is_abs(value: &str) -> bool {
    let mut chars = value.chars();
    let first = chars.next();
    let second = chars.next();
    matches!(first, Some('/') | Some('\\'))
        || matches!((first, second), (Some(c), Some(':')) if c.is_ascii_alphabetic())
}

/// `os.path.abspath` for a relative value, anchored at the injected cwd.
fn abspath(value: &str, cwd: &str) -> String {
    if is_abs(value) {
        return value.to_string();
    }
    format!("{}/{value}", cwd.trim_end_matches(['/', '\\']))
}

/// `config_migrations_browser._browser_value_from_env` with injected path facts.
pub fn browser_value_from_env(key: &str, value: &str, paths: &BrowserPathFacts) -> Option<Value> {
    match key {
        "chromium_args" => {
            let args: Vec<Value> = value
                .split(['\n', ','])
                .map(str::trim)
                .filter(|arg| !arg.is_empty())
                .map(|arg| Value::String(arg.to_string()))
                .collect();
            if args.is_empty() {
                None
            } else {
                Some(Value::Array(args))
            }
        }
        "headed" => matches!(value.to_lowercase().as_str(), "1" | "true" | "yes" | "on")
            .then_some(Value::Bool(true)),
        "engine" => {
            let lowered = value.to_lowercase();
            matches!(lowered.as_str(), "auto" | "lightpanda" | "chrome")
                .then_some(Value::String(lowered))
        }
        "executable_path" => {
            if paths
                .pm_store_paths
                .iter()
                .any(|path| path.as_str() == value)
            {
                None
            } else {
                Some(Value::String(value.to_string()))
            }
        }
        "user_data_dir" => {
            if is_abs(&expanduser(value, &paths.home)) {
                Some(Value::String(value.to_string()))
            } else {
                Some(Value::String(abspath(value, &paths.cwd)))
            }
        }
        _ => Some(Value::String(value.to_string())),
    }
}

/// Pure core of `config_migrations_browser.move_agent_browser_env`: the env values,
/// path facts and config mapping are all injected.
pub fn move_agent_browser_env(
    browser: &Value,
    env: &BTreeMap<String, String>,
    paths: &BrowserPathFacts,
) -> BrowserMove {
    let mut result = browser.as_object().cloned().unwrap_or_default();
    let mut moved = Vec::new();
    let mut pinned = Vec::new();
    for (name, key) in BROWSER_ENV_KEYS {
        let Some(value) = env.get(*name) else {
            continue;
        };
        let current = result.get(*key).cloned().unwrap_or(Value::Null);
        if config_decided(key, &current) {
            continue;
        }
        let Some(new) = browser_value_from_env(key, value, paths) else {
            continue;
        };
        result.insert((*key).to_string(), new.clone());
        moved.push(format!("{name} → browser.{key}"));
        if *key == "user_data_dir" && new != Value::String((*value).clone()) {
            let rendered = match &new {
                Value::String(text) => text.clone(),
                other => py_str(other),
            };
            pinned.push(format!(
                "pinned browser.user_data_dir to {rendered}: {name}={value} was relative to the directory Hermes ran in; check that the browser logins are there"
            ));
        }
    }
    BrowserMove {
        browser: Value::Object(result),
        moved,
        pinned,
    }
}

/// Compose every pure helper over one injected fact bundle.
pub fn migration_verdict(facts: &MigrationFacts) -> MigrationVerdict {
    let config = &facts.config;
    let ladder = run_migrations_decision(
        facts.current_version,
        facts.unversioned,
        &facts.failures,
        facts.stop_at_failure,
    );

    let mut approvals = Map::new();
    for name in ["memory", "skills"] {
        if let Some(mode) = config
            .get(name)
            .and_then(|section| section.get("write_mode"))
        {
            approvals.insert(
                name.to_string(),
                Value::Bool(write_approval_from_mode(mode)),
            );
        }
    }

    let folded = config.get("delegation").and_then(folded_async_children);

    let browser_value = config
        .get("browser")
        .filter(|section| section.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut decided = Map::new();
    for (_name, key) in BROWSER_ENV_KEYS {
        let current = browser_value.get(*key).cloned().unwrap_or(Value::Null);
        decided.insert(
            (*key).to_string(),
            Value::Bool(config_decided(key, &current)),
        );
    }

    let moved = move_agent_browser_env(&browser_value, &facts.agent_browser_env, &facts.paths);

    MigrationVerdict {
        due_steps: ladder.due_steps,
        executed_steps: ladder.executed_steps,
        failed_step: ladder.failed_step,
        failed_warning: ladder.failed_warning,
        write_approval: Value::Object(approvals),
        folded_async_children: folded,
        cleaned_toolsets: cleaned_toolsets(config),
        disabled_mcp_servers: disabled_mcp_servers(config),
        browser_decided: Value::Object(decided),
        backend_note: browser_value.get("backend").map(backend_removed_note),
        browser: moved.browser,
        browser_moves: moved.moved,
        browser_pinned: moved.pinned,
        below_floor: below_floor(facts.current_version),
    }
}
