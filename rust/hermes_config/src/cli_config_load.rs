//! F1 CLI-config-load **decision cores**: built-in CLI defaults, prefill-file load
//! verdict, the config→env mirror and the composed `load_cli_config` pipeline.
//!
//! Rust port of the real definitions in `hermes_cli/cli_config_load.py` (found by
//! grep, not invented):
//!
//! * [`cli_config_defaults`] — `_cli_config_defaults`. The two impure inputs
//!   (`cfg_get(DEFAULT_CONFIG, ...)` and `DEFAULT_SANDBOX_IMAGE`) are injected as
//!   facts; the literal default dict is reproduced verbatim.
//! * [`prefill_messages_verdict`] — `_load_prefill_messages` as a decision core:
//!   the path's existence and parsed JSON are injected, no file is opened, and the
//!   refusal reason is returned instead of a log warning.
//! * [`mirror_env_verdict`] — `_mirror_config_to_env` as a decision core: the
//!   current env names, `os.getcwd()` answer and `gateway.run` import marker are
//!   injected; the ordered env writes and the in-place mutation of `defaults` are
//!   returned instead of touching the process environment.
//! * [`cli_config_verdict`] — the composed `load_cli_config`: defaults → file merge
//!   → `${VAR}` expansion → managed overlay → env mirror, all over injected facts.
//!
//! The four helpers already carried by [`crate::config_effective`]
//! (`merge_file_config`, `resolve_prefill_messages_file`, `parse_reasoning_effort`,
//! `parse_service_tier`) are deliberately NOT duplicated here; this module composes
//! the same siblings the Python pipeline does. `_init_logging_and_display_from_config`
//! is pure side effects (logging/skin/display) and has no decision value to port.
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads, LLM or real secrets. Log-only messages, the relative-path
//! `base_dir` join, and the concrete `Path`/`sys.modules` plumbing are not replayed and
//! are recorded as an honest PARTIAL in the fixture generator's docstring.
//! Fixtures: `migration/fixtures/cli_config_load.json` (generator
//! `migration/gen_cli_config_load_fixtures.py`).

use std::collections::BTreeMap;

use crate::config_effective::{
    deep_merge, expand_env_vars, merge_file_config, normalize_root_model_keys,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Pinned `hermes_cli.config_defaults.DEFAULT_SANDBOX_IMAGE`.
pub const DEFAULT_SANDBOX_IMAGE: &str = "nousresearch/hermes-sandbox:desktop";

/// `terminal.<key>` → env var, in the exact Python insertion order
/// (`_TERMINAL_ENV_MAPPINGS`, including the `env_type` prefix and the last
/// `sudo_password` entry).
const TERMINAL_ENV_MAPPINGS: &[(&str, &str)] = &[
    ("env_type", "TERMINAL_ENV"),
    ("degraded_mode", "TERMINAL_DEGRADED_MODE"),
    ("cwd", "TERMINAL_CWD"),
    ("timeout", "TERMINAL_TIMEOUT"),
    ("home_mode", "TERMINAL_HOME_MODE"),
    ("lifetime_seconds", "TERMINAL_LIFETIME_SECONDS"),
    ("docker_image", "TERMINAL_DOCKER_IMAGE"),
    ("docker_forward_env", "TERMINAL_DOCKER_FORWARD_ENV"),
    ("modal_image", "TERMINAL_MODAL_IMAGE"),
    ("daytona_image", "TERMINAL_DAYTONA_IMAGE"),
    ("vercel_runtime", "TERMINAL_VERCEL_RUNTIME"),
    ("vercel_image", "TERMINAL_VERCEL_IMAGE"),
    ("ssh_host", "TERMINAL_SSH_HOST"),
    ("ssh_user", "TERMINAL_SSH_USER"),
    ("ssh_port", "TERMINAL_SSH_PORT"),
    ("ssh_key", "TERMINAL_SSH_KEY"),
    ("container_cpu", "TERMINAL_CONTAINER_CPU"),
    ("container_memory", "TERMINAL_CONTAINER_MEMORY"),
    ("container_disk", "TERMINAL_CONTAINER_DISK"),
    ("container_persistent", "TERMINAL_CONTAINER_PERSISTENT"),
    ("docker_volumes", "TERMINAL_DOCKER_VOLUMES"),
    ("docker_env", "TERMINAL_DOCKER_ENV"),
    ("docker_extra_args", "TERMINAL_DOCKER_EXTRA_ARGS"),
    ("docker_shm_size", "TERMINAL_DOCKER_SHM_SIZE"),
    (
        "docker_mount_cwd_to_workspace",
        "TERMINAL_DOCKER_MOUNT_CWD_TO_WORKSPACE",
    ),
    ("docker_network", "TERMINAL_DOCKER_NETWORK"),
    (
        "docker_run_as_host_user",
        "TERMINAL_DOCKER_RUN_AS_HOST_USER",
    ),
    ("docker_snap_compat", "TERMINAL_DOCKER_SNAP_COMPAT"),
    (
        "docker_persist_across_processes",
        "TERMINAL_DOCKER_PERSIST_ACROSS_PROCESSES",
    ),
    (
        "docker_shared_container_key",
        "TERMINAL_DOCKER_SHARED_CONTAINER_KEY",
    ),
    ("docker_orphan_reaper", "TERMINAL_DOCKER_ORPHAN_REAPER"),
    ("sandbox_dir", "TERMINAL_SANDBOX_DIR"),
    ("persistent_shell", "TERMINAL_PERSISTENT_SHELL"),
    ("sudo_password", "SUDO_PASSWORD"),
];

/// `_AUXILIARY_TASK_ENV`: per-task endpoint keys and their env carriers.
const AUXILIARY_TASK_ENV: &[(&str, &[(&str, &str)])] = &[
    (
        "vision",
        &[
            ("provider", "AUXILIARY_VISION_PROVIDER"),
            ("model", "AUXILIARY_VISION_MODEL"),
            ("base_url", "AUXILIARY_VISION_BASE_URL"),
            ("api_key", "AUXILIARY_VISION_API_KEY"),
        ],
    ),
    (
        "approval",
        &[
            ("provider", "AUXILIARY_APPROVAL_PROVIDER"),
            ("model", "AUXILIARY_APPROVAL_MODEL"),
            ("base_url", "AUXILIARY_APPROVAL_BASE_URL"),
            ("api_key", "AUXILIARY_APPROVAL_API_KEY"),
        ],
    ),
];

/// `_CWD_PLACEHOLDERS`: non-local terminal cwd values popped for per-backend defaults.
const CWD_PLACEHOLDERS: &[&str] = &[".", "auto", "cwd"];

/// Every external fact the CLI-config-load decisions read. Nothing comes from process
/// globals: `env` holds `${VAR}` answers, `env_present` the env names already set,
/// `cwd` the `os.getcwd()` answer, `is_gateway` the `gateway.run` import marker, and
/// the prefill facts stand in for the file read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CliConfigFacts {
    /// Injected `cfg_get(DEFAULT_CONFIG, "agent", "max_turns")` (pinned: `null`).
    pub agent_max_turns: Value,
    /// Injected `cfg_get(DEFAULT_CONFIG, "delegation", "max_iterations")` (pinned: 250).
    pub delegation_max_iterations: Value,
    /// Injected `DEFAULT_SANDBOX_IMAGE`.
    pub sandbox_image: String,
    /// Injected `HERMES_IGNORE_USER_CONFIG == "1"` answer.
    pub ignore_user_config: bool,
    /// Injected `config_exists(config_path)` answer.
    pub config_exists: bool,
    /// Parsed `config.yaml` document (a non-mapping is a refused load, fail-open).
    pub file_config: Value,
    /// Injected env-var lookups used by `${VAR}` expansion.
    pub env: BTreeMap<String, String>,
    /// Parsed administrator overlay; `{}` means "no managed scope".
    pub managed: Value,
    /// Injected `os.getcwd()` answer for a local terminal backend.
    pub cwd: String,
    /// Injected `"gateway.run" in sys.modules` answer.
    pub is_gateway: bool,
    /// Env names already set (env wins for all but forced `TERMINAL_CWD`).
    pub env_present: Vec<String>,
    /// Injected prefill-file path; empty means "no prefill file".
    pub prefill_path: String,
    /// Injected `Path.exists()` answer for the prefill file.
    pub prefill_exists: bool,
    /// Parsed prefill JSON; only an array is accepted.
    pub prefill_parsed: Value,
    /// Injected `json.load` failure for the prefill file.
    pub prefill_parse_error: bool,
}

impl Default for CliConfigFacts {
    fn default() -> Self {
        Self {
            agent_max_turns: Value::Null,
            delegation_max_iterations: Value::from(250),
            sandbox_image: DEFAULT_SANDBOX_IMAGE.to_string(),
            ignore_user_config: false,
            config_exists: false,
            file_config: Value::Object(Map::new()),
            env: BTreeMap::new(),
            managed: Value::Object(Map::new()),
            cwd: String::new(),
            is_gateway: false,
            env_present: Vec::new(),
            prefill_path: String::new(),
            prefill_exists: false,
            prefill_parsed: Value::Array(Vec::new()),
            prefill_parse_error: false,
        }
    }
}

impl CliConfigFacts {
    /// Build facts from a compact JSON fixture object. Missing optional facts take the
    /// pinned Python defaults (not Rust's bare `Default`), so a partial record still
    /// replays the same Python behaviour.
    pub fn from_value(value: &Value) -> Self {
        let base = Self::default();
        let val = |key: &str, fallback: Value| value.get(key).cloned().unwrap_or(fallback);
        let flag =
            |key: &str, fallback: bool| value.get(key).and_then(Value::as_bool).unwrap_or(fallback);
        let text = |key: &str, fallback: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_string()
        };
        Self {
            agent_max_turns: val("agent_max_turns", base.agent_max_turns),
            delegation_max_iterations: val(
                "delegation_max_iterations",
                base.delegation_max_iterations,
            ),
            sandbox_image: text("sandbox_image", &base.sandbox_image),
            ignore_user_config: flag("ignore_user_config", base.ignore_user_config),
            config_exists: flag("config_exists", base.config_exists),
            file_config: val("file_config", base.file_config),
            env: value
                .get("env")
                .and_then(Value::as_object)
                .map(|fields| {
                    fields
                        .iter()
                        .filter_map(|(key, item)| {
                            item.as_str().map(|v| (key.clone(), v.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            managed: val("managed", base.managed),
            cwd: text("cwd", &base.cwd),
            is_gateway: flag("is_gateway", base.is_gateway),
            env_present: value
                .get("env_present")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            prefill_path: text("prefill_path", &base.prefill_path),
            prefill_exists: flag("prefill_exists", base.prefill_exists),
            prefill_parsed: val("prefill_parsed", base.prefill_parsed),
            prefill_parse_error: flag("prefill_parse_error", base.prefill_parse_error),
        }
    }
}

/// `_load_prefill_messages` verdict: an accepted JSON array or an empty array with
/// the refusal reason that Python only logged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrefillVerdict {
    /// The accepted list, or `[]` on every refusal path.
    pub messages: Value,
    /// `empty_path` | `missing` | `parse_error` | `not_array` | `ok`.
    pub reason: String,
}

/// One `os.environ[key] = value` decision recorded by [`mirror_env_verdict`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvWrite {
    pub key: String,
    pub value: String,
}

/// Result of `_mirror_config_to_env`: the mutated config plus the ordered env writes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorVerdict {
    /// `defaults` after the in-place terminal cwd/backend mutations.
    pub config: Value,
    /// Env assignments in Python call order (a repeated key keeps every write).
    pub writes: Vec<EnvWrite>,
}

/// The full CLI-config-load verdict over [`CliConfigFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CliConfigVerdict {
    /// `_cli_config_defaults()` output before any file overlay.
    pub defaults: Value,
    /// `_load_prefill_messages` decision core.
    pub prefill: PrefillVerdict,
    /// Config after merge → expansion → managed overlay, before env mirroring.
    pub loaded: Value,
    /// `load_cli_config()` return value (after the mirror's in-place mutation).
    pub config: Value,
    /// Ordered env writes the real helper would make.
    pub mirror_writes: Vec<EnvWrite>,
    /// `"terminal" in file_config` on the parsed file document.
    pub file_has_terminal_config: bool,
}

fn object(fields: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in fields {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

/// Python truthiness of a JSON value (used by the managed overlay guard).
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

/// Python `json.dumps` with the default `", "` / `": "` separators and
/// `ensure_ascii=True` (the exact shape `json.dumps(val)` uses in the env mirror).
fn py_json_dumps(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_quote(text),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_json_dumps)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(fields) => {
            let parts: Vec<String> = fields
                .iter()
                .map(|(key, item)| format!("{}: {}", py_quote(key), py_json_dumps(item)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn py_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0x7f => {
                for unit in c.encode_utf16(&mut [0u16; 2]) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Python `str(value)` for the scalar env values the helpers bridge. Containers are
/// rendered with `json.dumps` (the terminal mapping's explicit converter); Python's
/// single-quoted `repr` for a container reaching the other bridges is not replayed.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => py_json_dumps(value),
    }
}

/// `_cli_config_defaults`: the built-in dict the file overlays.
pub fn cli_config_defaults(facts: &CliConfigFacts) -> Value {
    object(vec![
        (
            "model",
            object(vec![
                ("default", Value::String(String::new())),
                ("base_url", Value::String(String::new())),
                ("provider", Value::String("auto".to_string())),
            ]),
        ),
        (
            "terminal",
            object(vec![
                ("env_type", Value::String("local".to_string())),
                ("cwd", Value::String(".".to_string())),
                ("home_mode", Value::String("auto".to_string())),
                ("lifetime_seconds", Value::from(300)),
                ("docker_image", Value::String(facts.sandbox_image.clone())),
                ("docker_forward_env", Value::Array(Vec::new())),
                ("modal_image", Value::String(facts.sandbox_image.clone())),
                ("daytona_image", Value::String(facts.sandbox_image.clone())),
                ("docker_volumes", Value::Array(Vec::new())),
                ("docker_mount_cwd_to_workspace", Value::Bool(false)),
                ("docker_shared_container_key", Value::String(String::new())),
            ]),
        ),
        (
            "browser",
            object(vec![
                ("inactivity_timeout", Value::from(120)),
                ("engine", Value::String("auto".to_string())),
            ]),
        ),
        (
            "compression",
            object(vec![
                ("enabled", Value::Bool(true)),
                ("threshold", Value::from(0.5)),
                ("min_tail_user_messages", Value::from(1)),
            ]),
        ),
        (
            "agent",
            object(vec![
                ("max_turns", facts.agent_max_turns.clone()),
                ("verbose", Value::Bool(false)),
                ("system_prompt", Value::String(String::new())),
                ("prefill_messages_file", Value::String(String::new())),
                ("reasoning_effort", Value::String(String::new())),
                ("service_tier", Value::String(String::new())),
                ("personalities", Value::Object(Map::new())),
            ]),
        ),
        (
            "display",
            object(vec![
                ("compact", Value::Bool(false)),
                ("resume_display", Value::String("full".to_string())),
                ("resume_exchanges", Value::from(10)),
                ("resume_max_user_chars", Value::from(300)),
                ("resume_max_assistant_chars", Value::from(200)),
                ("resume_max_assistant_lines", Value::from(3)),
                ("resume_skip_tool_only", Value::Bool(true)),
                ("show_reasoning", Value::Bool(true)),
                ("reasoning_full", Value::Bool(false)),
                ("streaming", Value::Bool(true)),
                ("busy_input_mode", Value::String("interrupt".to_string())),
                ("cli_layout", Value::String("modern".to_string())),
                ("persistent_output", Value::Bool(true)),
                ("persistent_output_max_lines", Value::from(200)),
                ("cli_rebuild_scrollback_on_redraw", Value::Bool(false)),
                ("persist_prompts", Value::Bool(true)),
                ("skin", Value::String("default".to_string())),
            ]),
        ),
        (
            "code_execution",
            object(vec![
                ("timeout", Value::from(300)),
                ("max_tool_calls", Value::from(50)),
            ]),
        ),
        (
            "auxiliary",
            object(vec![(
                "vision",
                object(vec![
                    ("provider", Value::String("auto".to_string())),
                    ("model", Value::String(String::new())),
                    ("base_url", Value::String(String::new())),
                    ("api_key", Value::String(String::new())),
                ]),
            )]),
        ),
        (
            "delegation",
            object(vec![
                ("max_iterations", facts.delegation_max_iterations.clone()),
                ("model", Value::String(String::new())),
                ("provider", Value::String(String::new())),
                ("base_url", Value::String(String::new())),
                ("api_key", Value::String(String::new())),
            ]),
        ),
        (
            "onboarding",
            object(vec![("seen", Value::Object(Map::new()))]),
        ),
    ])
}

/// `_load_prefill_messages` as a decision core over injected file facts.
pub fn prefill_messages_verdict(facts: &CliConfigFacts) -> PrefillVerdict {
    let empty = Value::Array(Vec::new());
    if facts.prefill_path.is_empty() {
        return PrefillVerdict {
            messages: empty,
            reason: "empty_path".to_string(),
        };
    }
    if !facts.prefill_exists {
        return PrefillVerdict {
            messages: empty,
            reason: "missing".to_string(),
        };
    }
    if facts.prefill_parse_error {
        return PrefillVerdict {
            messages: empty,
            reason: "parse_error".to_string(),
        };
    }
    if !facts.prefill_parsed.is_array() {
        return PrefillVerdict {
            messages: empty,
            reason: "not_array".to_string(),
        };
    }
    PrefillVerdict {
        messages: facts.prefill_parsed.clone(),
        reason: "ok".to_string(),
    }
}

/// The managed half of `managed_scope.apply_managed_overlay`: normalize and expand the
/// injected mapping alone, promote a bare string `model`, then deep-merge it ON TOP.
fn apply_managed_overlay(config: Value, managed: &Value, env: &BTreeMap<String, String>) -> Value {
    if !py_truthy(managed) {
        return config;
    }
    let mut expanded = normalize_root_model_keys(&expand_env_vars(managed, env));
    if let Some(fields) = expanded.as_object_mut() {
        if let Some(name) = fields
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            let mut model = Map::new();
            model.insert("default".to_string(), Value::String(name));
            fields.insert("model".to_string(), Value::Object(model));
        }
    }
    deep_merge(&config, &expanded)
}

/// The `load_cli_config` stages before env mirroring: defaults merge → expansion →
/// managed overlay. A non-mapping file document is fail-open, matching Python's
/// `try/except` around the file read (the defaults survive unchanged).
pub fn cli_config_loaded(facts: &CliConfigFacts, defaults: &Value) -> (Value, bool) {
    let mut merged = defaults.clone();
    let mut file_has_terminal = false;
    if !facts.ignore_user_config && facts.config_exists && facts.file_config.is_object() {
        let normalized = normalize_root_model_keys(&facts.file_config);
        file_has_terminal = normalized.get("terminal").is_some();
        merged = merge_file_config(&merged, &normalized);
    }
    let expanded = expand_env_vars(&merged, &facts.env);
    (
        apply_managed_overlay(expanded, &facts.managed, &facts.env),
        file_has_terminal,
    )
}

/// `_mirror_config_to_env` as a decision core. `config` is the already-loaded dict;
/// no environment is mutated — every assignment becomes an [`EnvWrite`].
pub fn mirror_env_verdict(
    config: &Value,
    facts: &CliConfigFacts,
    file_has_terminal_config: bool,
) -> MirrorVerdict {
    let mut result = config.as_object().cloned().unwrap_or_default();
    let mut terminal = result
        .get("terminal")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(backend) = terminal.get("backend").cloned() {
        terminal.insert("env_type".to_string(), backend);
    }
    let effective_backend = terminal
        .get("env_type")
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_string();
    if effective_backend == "local" {
        terminal.insert("cwd".to_string(), Value::String(facts.cwd.clone()));
        if result.get("terminal").is_some_and(Value::is_object) {
            result.insert("terminal".to_string(), Value::Object(terminal.clone()));
        }
    } else if terminal
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| CWD_PLACEHOLDERS.contains(&cwd))
    {
        terminal.remove("cwd");
        if result.get("terminal").is_some_and(Value::is_object) {
            result.insert("terminal".to_string(), Value::Object(terminal.clone()));
        }
    }

    let mut writes = Vec::new();
    for (key, env_var) in TERMINAL_ENV_MAPPINGS {
        let Some(value) = terminal.get(*key) else {
            continue;
        };
        if *env_var == "TERMINAL_CWD" {
            if !facts.is_gateway {
                writes.push(EnvWrite {
                    key: (*env_var).to_string(),
                    value: py_str(value),
                });
            }
        } else if file_has_terminal_config
            || !facts
                .env_present
                .iter()
                .any(|name| name.as_str() == *env_var)
        {
            let rendered = if value.is_array() || value.is_object() {
                py_json_dumps(value)
            } else {
                py_str(value)
            };
            writes.push(EnvWrite {
                key: (*env_var).to_string(),
                value: rendered,
            });
        }
    }

    if let Some(timeout) = result
        .get("browser")
        .and_then(Value::as_object)
        .and_then(|browser| browser.get("inactivity_timeout"))
    {
        writes.push(EnvWrite {
            key: "BROWSER_INACTIVITY_TIMEOUT".to_string(),
            value: py_str(timeout),
        });
    }

    for (task, fields) in AUXILIARY_TASK_ENV {
        let Some(task_config) = result
            .get("auxiliary")
            .and_then(Value::as_object)
            .and_then(|aux| aux.get(*task))
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (field, env_var) in *fields {
            let raw = task_config
                .get(*field)
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            let bridged = py_str(&raw).trim().to_string();
            if !bridged.is_empty() && !(*field == "provider" && bridged == "auto") {
                writes.push(EnvWrite {
                    key: (*env_var).to_string(),
                    value: bridged,
                });
            }
        }
    }

    if let Some(redact) = result
        .get("security")
        .and_then(Value::as_object)
        .and_then(|security| security.get("redact_secrets"))
        .filter(|value| !value.is_null())
    {
        writes.push(EnvWrite {
            key: "HERMES_REDACT_SECRETS".to_string(),
            value: py_str(redact).to_lowercase(),
        });
    }

    if let Some(slow_ms) = result
        .get("sessions")
        .and_then(Value::as_object)
        .and_then(|sessions| sessions.get("search_slow_ms"))
    {
        writes.push(EnvWrite {
            key: "HERMES_SEARCH_SLOW_MS".to_string(),
            value: py_str(slow_ms),
        });
    }

    MirrorVerdict {
        config: Value::Object(result),
        writes,
    }
}

/// Compose every CLI-config-load decision over one injected fact bundle.
pub fn cli_config_verdict(facts: &CliConfigFacts) -> CliConfigVerdict {
    let defaults = cli_config_defaults(facts);
    let prefill = prefill_messages_verdict(facts);
    let (loaded, file_has_terminal_config) = cli_config_loaded(facts, &defaults);
    let mirror = mirror_env_verdict(&loaded, facts, file_has_terminal_config);
    CliConfigVerdict {
        defaults,
        prefill,
        loaded: loaded.clone(),
        config: mirror.config,
        mirror_writes: mirror.writes,
        file_has_terminal_config,
    }
}
