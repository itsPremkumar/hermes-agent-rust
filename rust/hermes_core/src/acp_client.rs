//! Pure ACP client session / update / permission conversion decisions (F4/F6 context).
//!
//! Port of the CPU-bound, no-I/O decision cores in `agent/acp_client.py` (the 17 module-level
//! `def`s — class methods and nested closures are NOT in this slice). ACP clients drive a
//! short-lived agent CLI over stdio; every value that helper reads from the process, environment,
//! clock, filesystem, provider registry or user home is injected here as a literal fact. Nothing
//! in this module reads an env var, a clock, a file, a subprocess, a network socket or a secret,
//! and no LLM call is made.
//!
//! # What is ported (all 17 real helpers, with source citations)
//!
//! * `acp_supported` — `:64-90`: tri-state `--acp` probe. The subprocess/timeout/cache are injected
//!   as `probe` / `cache`; the advertised-flag decision still uses the exact Python regex.
//! * `resolve_home_dir` — `:93-104`: HOME → expanduser → pwd → tempdir ladder, injected as facts.
//! * `build_subprocess_env` — `:107-119`: base env + `HOME` assignment + the injected
//!   `apply_subprocess_home_env` projection.
//! * `jsonrpc_result` — `:122-123` and `jsonrpc_error` — `:126-127`: exact response frames.
//! * `never_disabled` — `:130-131`: the default "no entry rejected" predicate.
//! * `enabled_id_list` — `:134-146`: ordered unique ids, with the injected rejection predicate.
//! * `model_config_option` — `:149-151`, `session_model_ids` — `:154-158`,
//!   `legacy_session_model_ids` — `:161-162`, `model_selection_request` — `:165-184`: v1 config
//!   option vs pre-stabilization `session/set_model` decision over an injected session payload.
//! * `format_messages_as_prompt` — `:187-202` and `render_message_content` — `:205-216`: prompt
//!   assembly and content rendering (the tool-bridge section text is injected).
//! * `effective_timeout` — `:233-238`: float / httpx-like object → wall-clock seconds.
//! * `ensure_path_within_cwd` — `:219-230`: NT-namespace / absolute / containment decision;
//!   canonicalization and the external guard are injected.
//! * `fs_read_text_file` — `:241-253` and `fs_write_text_file` — `:256-264`: read-block / write
//!   denial / approval decisions plus line paging; the actual file I/O is injected.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * All I/O wrappers are decision cores. `probe`, `pwd_dir`/`temp_dir`, `base_env`, file bytes,
//!   path resolution, `get_*_error`, `redact_sensitive_text` and `is_write_approval_required` are
//!   facts recorded by the generator; Rust never performs the underlying action. A caller that
//!   attaches these to a live subprocess/session is Python-only.
//! * The injected `disabled` predicate reduces to the set of whole entries it rejects
//!   (`disabled_entries`); the vendor `_meta` inspection in `ACPClient.model_entry_disabled` is not
//!   reimplemented.
//! * `json.dumps(..., ensure_ascii=True, sort_keys=False)` is reproduced with sorted keys; fixtures
//!   keep dict insertion order sorted so this matches. Python's float `repr` edge cases and
//!   container-valued `str()` are out of scope. `str.strip()` uses Rust's Unicode whitespace set.
//! * `Path.relative_to` is emulated as a separator-aware string prefix over already-resolved paths;
//!   no real canonicalization happens here. The `fs_*` cores return `{"ok": ...}` / `{"error": ...}`
//!   verdicts instead of raising, and the bytes actually written are not asserted.

use regex::Regex;
use serde::Serialize;
use serde_json::{Number, Value};

/// All literal reads the 17 helpers make, grouped by source helper. Missing groups fall back to
/// their Python defaults in [`AcpClientFacts::from_value`].
#[derive(Debug, Clone, PartialEq)]
pub struct AcpClientFacts {
    pub acp_supported: Value,
    pub resolve_home_dir: Value,
    pub build_subprocess_env: Value,
    pub jsonrpc_result: Value,
    pub jsonrpc_error: Value,
    pub never_disabled: Value,
    pub enabled_id_list: Value,
    pub model_config_option: Value,
    pub session_model_ids: Value,
    pub legacy_session_model_ids: Value,
    pub model_selection_request: Value,
    pub format_messages: Value,
    pub render_message_content: Value,
    pub ensure_path: Value,
    pub effective_timeout: Value,
    pub fs_read: Value,
    pub fs_write: Value,
}

/// Python defaults for an absent fact group (`:46`, `:130`, `:165-167`, `:233-238`, `:241-264`).
fn default_fact(key: &str) -> Value {
    match key {
        "acp_supported" => {
            serde_json::json!({"args": [], "cache": null, "probe": {"kind": "help", "stdout": ""}})
        }
        "resolve_home_dir" => {
            serde_json::json!({"home_env": "", "expanded_home": "", "pwd_dir": null, "temp_dir": ""})
        }
        "build_subprocess_env" => {
            serde_json::json!({"base_env": {}, "resolved_home": "", "home_overrides": {}})
        }
        "jsonrpc_result" => serde_json::json!({"message_id": null, "result": null}),
        "jsonrpc_error" => serde_json::json!({"message_id": null, "code": 0, "message": ""}),
        "never_disabled" => serde_json::json!({"entry": null}),
        "enabled_id_list" => serde_json::json!({"entries": [], "key": "", "disabled_entries": []}),
        "model_config_option" => serde_json::json!({"session": {}}),
        "session_model_ids" => serde_json::json!({"session": {}, "disabled_entries": []}),
        "legacy_session_model_ids" => serde_json::json!({"session": {}, "disabled_entries": []}),
        "model_selection_request" => serde_json::json!({
            "session": {}, "requested_model": "", "placeholder": "", "disabled_entries": []
        }),
        "format_messages" => serde_json::json!({"messages": [], "bridge_sections": []}),
        "render_message_content" => serde_json::json!({"content": null}),
        "ensure_path" => serde_json::json!({
            "path_text": "", "cwd": "", "verb": "", "nt_error": null,
            "path_is_absolute": false, "resolved_path": "", "resolved_root": ""
        }),
        "effective_timeout" => serde_json::json!({"timeout": null}),
        "fs_read" => serde_json::json!({
            "params": {}, "cwd": "", "path_error": null, "resolved_path": "",
            "read_block_error": null, "file_content": "", "line": null,
            "limit": null, "redacted_content": ""
        }),
        "fs_write" => serde_json::json!({
            "params": {}, "cwd": "", "path_error": null, "resolved_path": "",
            "write_denied_error": null, "approval_required": false
        }),
        _ => Value::Null,
    }
}

impl AcpClientFacts {
    /// Parse injected facts from a JSON object. Unknown keys are ignored; absent groups take the
    /// Python default so a partially populated fixture still replays deterministically.
    pub fn from_value(value: &Value) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        let take =
            |key: &str| -> Value { value.get(key).cloned().unwrap_or_else(|| default_fact(key)) };
        Some(Self {
            acp_supported: take("acp_supported"),
            resolve_home_dir: take("resolve_home_dir"),
            build_subprocess_env: take("build_subprocess_env"),
            jsonrpc_result: take("jsonrpc_result"),
            jsonrpc_error: take("jsonrpc_error"),
            never_disabled: take("never_disabled"),
            enabled_id_list: take("enabled_id_list"),
            model_config_option: take("model_config_option"),
            session_model_ids: take("session_model_ids"),
            legacy_session_model_ids: take("legacy_session_model_ids"),
            model_selection_request: take("model_selection_request"),
            format_messages: take("format_messages"),
            render_message_content: take("render_message_content"),
            ensure_path: take("ensure_path"),
            effective_timeout: take("effective_timeout"),
            fs_read: take("fs_read"),
            fs_write: take("fs_write"),
        })
    }
}

// ---- Python value semantics (no external state) -----------------------------

fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)` for the scalar coercions in the source.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        other => py_json_dumps_ascii(other),
    }
}

/// Python `str(value or "")`: falsy values (None, "", 0, False, [], {}) become an empty string.
fn py_str_or_empty(value: &Value) -> String {
    if py_truthy(value) {
        py_str(value)
    } else {
        String::new()
    }
}

/// Python `isinstance(value, int)` (booleans included, floats excluded).
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::Bool(true) => Some(1),
        Value::Bool(false) => Some(0),
        _ => None,
    }
}

fn numeric_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(true) => Some(1.0),
        Value::Bool(false) => Some(0.0),
        _ => None,
    }
}

// ---- json.dumps(..., ensure_ascii=True) subset (sorted keys) -----------------

fn dump_string_ascii(value: &str, out: &mut String) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0x7f => {
                let code = c as u32;
                if code <= 0xffff {
                    out.push_str(&format!("\\u{:04x}", code));
                } else {
                    let offset = code - 0x10000;
                    let high = 0xd800 + (offset >> 10);
                    let low = 0xdc00 + (offset & 0x3ff);
                    out.push_str(&format!("\\u{:04x}\\u{:04x}", high, low));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn dump_value_ascii(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => dump_string_ascii(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_value_ascii(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(left, _)| *left);
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_string_ascii(key, out);
                out.push_str(": ");
                dump_value_ascii(item, out);
            }
            out.push('}');
        }
    }
}

fn py_json_dumps_ascii(value: &Value) -> String {
    let mut out = String::new();
    dump_value_ascii(value, &mut out);
    out
}

// ---- the 17 real helpers -----------------------------------------------------

/// `_acp_supported` (`:64-90`): `--acp` shortcut, cached verdict, then the injected probe outcome.
pub fn acp_supported(facts: &AcpClientFacts) -> Option<bool> {
    let field = &facts.acp_supported;
    let has_flag = field
        .get("args")
        .and_then(Value::as_array)
        .is_some_and(|args| args.iter().any(|item| item.as_str() == Some("--acp")));
    if !has_flag {
        return Some(true);
    }
    if let Some(cached) = field.get("cache").and_then(Value::as_bool) {
        return Some(cached);
    }
    let probe = field.get("probe").unwrap_or(&Value::Null);
    let kind = probe.get("kind").and_then(Value::as_str).unwrap_or("help");
    match kind {
        "missing" | "nonzero" => None,
        _ => {
            let stdout = probe.get("stdout").and_then(Value::as_str).unwrap_or("");
            Some(
                Regex::new(r"(?m)(?:^|[\s\[])--acp(?:[\s=\],]|$)")
                    .ok()
                    .map(|regex| regex.is_match(stdout))
                    .unwrap_or(false),
            )
        }
    }
}

/// `_resolve_home_dir` (`:93-104`): HOME → expanduser → pwd → tempdir, all injected.
pub fn resolve_home_dir(facts: &AcpClientFacts) -> String {
    let field = &facts.resolve_home_dir;
    let home = field
        .get("home_env")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !home.is_empty() {
        return home.to_string();
    }
    let expanded = field
        .get("expanded_home")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !expanded.is_empty() && expanded != "~" {
        return expanded.to_string();
    }
    if let Some(pwd) = field.get("pwd_dir").and_then(Value::as_str) {
        let pwd = pwd.trim();
        if !pwd.is_empty() {
            return pwd.to_string();
        }
    }
    field
        .get("temp_dir")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `_build_subprocess_env` (`:107-119`): injected base env, HOME assignment, injected policy.
pub fn build_subprocess_env(facts: &AcpClientFacts) -> Value {
    let field = &facts.build_subprocess_env;
    let mut env = field
        .get("base_env")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let home = field
        .get("resolved_home")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(map) = env.as_object_mut() {
        map.insert("HOME".to_string(), Value::String(home));
        if let Some(overrides) = field.get("home_overrides").and_then(Value::as_object) {
            for (key, value) in overrides {
                map.insert(key.clone(), value.clone());
            }
        }
    }
    env
}

/// `_jsonrpc_result` (`:122-123`).
pub fn jsonrpc_result(facts: &AcpClientFacts) -> Value {
    let field = &facts.jsonrpc_result;
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": field.get("message_id").cloned().unwrap_or(Value::Null),
        "result": field.get("result").cloned().unwrap_or(Value::Null),
    })
}

/// `_jsonrpc_error` (`:126-127`).
pub fn jsonrpc_error(facts: &AcpClientFacts) -> Value {
    let field = &facts.jsonrpc_error;
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": field.get("message_id").cloned().unwrap_or(Value::Null),
        "error": {
            "code": field.get("code").cloned().unwrap_or(serde_json::json!(0)),
            "message": field.get("message").and_then(Value::as_str).unwrap_or(""),
        },
    })
}

/// `_never_disabled` (`:130-131`): the default predicate rejects nothing.
pub fn never_disabled(_facts: &AcpClientFacts) -> bool {
    false
}

/// `_enabled_id_list` (`:134-146`) with the injected rejection set.
fn enabled_ids(entries: &Value, key: &str, disabled: &[Value]) -> Vec<String> {
    let list: &[Value] = match entries {
        Value::Array(items) => items.as_slice(),
        _ => &[],
    };
    let mut seen: Vec<String> = Vec::new();
    let mut result: Vec<String> = Vec::new();
    for entry in list {
        let Value::Object(map) = entry else {
            continue;
        };
        let raw = map.get(key).cloned().unwrap_or(Value::Null);
        let value = py_str_or_empty(&raw);
        if value.is_empty() || seen.contains(&value) || disabled.contains(entry) {
            continue;
        }
        seen.push(value.clone());
        result.push(value);
    }
    result
}

/// `_enabled_id_list` (`:134-146`).
pub fn enabled_id_list(facts: &AcpClientFacts) -> Vec<String> {
    let field = &facts.enabled_id_list;
    let entries = field.get("entries").cloned().unwrap_or(Value::Null);
    let key = field.get("key").and_then(Value::as_str).unwrap_or("");
    let disabled = field
        .get("disabled_entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    enabled_ids(&entries, key, &disabled)
}

/// `_model_config_option` (`:149-151`).
fn model_option(session: &Value) -> Option<Value> {
    let options = session.get("configOptions").and_then(Value::as_array)?;
    for option in options {
        if !option.is_object() {
            continue;
        }
        let category = option.get("category").and_then(Value::as_str).unwrap_or("");
        let id = option.get("id").and_then(Value::as_str).unwrap_or("");
        if category == "model" || id == "model" {
            return Some(option.clone());
        }
    }
    None
}

/// `_model_config_option` (`:149-151`).
pub fn model_config_option(facts: &AcpClientFacts) -> Option<Value> {
    model_option(
        facts
            .model_config_option
            .get("session")
            .unwrap_or(&Value::Null),
    )
}

/// `_legacy_session_model_ids` (`:161-162`) over an injected session.
fn legacy_ids(session: &Value, disabled: &[Value]) -> Vec<String> {
    let models = session.get("models").unwrap_or(&Value::Null);
    let entries = models
        .get("availableModels")
        .cloned()
        .unwrap_or(Value::Null);
    enabled_ids(&entries, "modelId", disabled)
}

/// `_session_model_ids` (`:154-158`): v1 config option, else the legacy extension.
pub fn session_model_ids(facts: &AcpClientFacts) -> Vec<String> {
    let field = &facts.session_model_ids;
    let session = field.get("session").unwrap_or(&Value::Null);
    let disabled = field
        .get("disabled_entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    match model_option(session) {
        Some(option) => enabled_ids(
            &option.get("options").cloned().unwrap_or(Value::Null),
            "value",
            &disabled,
        ),
        None => legacy_ids(session, &disabled),
    }
}

/// `_legacy_session_model_ids` (`:161-162`).
pub fn legacy_session_model_ids(facts: &AcpClientFacts) -> Vec<String> {
    let field = &facts.legacy_session_model_ids;
    let session = field.get("session").unwrap_or(&Value::Null);
    let disabled = field
        .get("disabled_entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    legacy_ids(session, &disabled)
}

/// `_model_selection_request` (`:165-184`): `session/set_config_option` vs `session/set_model`, or
/// `None` when the request is blank, the placeholder, or not account-authorized.
pub fn model_selection_request(facts: &AcpClientFacts) -> Option<Value> {
    let field = &facts.model_selection_request;
    let session = field.get("session").unwrap_or(&Value::Null);
    let requested = py_str_or_empty(&field.get("requested_model").cloned().unwrap_or(Value::Null));
    let placeholder = field
        .get("placeholder")
        .and_then(Value::as_str)
        .unwrap_or("");
    let disabled = field
        .get("disabled_entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let session_id = py_str_or_empty(&session.get("sessionId").cloned().unwrap_or(Value::Null));
    if session_id.is_empty() || requested.is_empty() || requested == placeholder {
        return None;
    }
    if let Some(option) = model_option(session) {
        let entries = option.get("options").cloned().unwrap_or(Value::Null);
        if !enabled_ids(&entries, "value", &disabled).contains(&requested) {
            return None;
        }
        let config_id = py_str_or_empty(&option.get("id").cloned().unwrap_or(Value::Null));
        let config_id = if config_id.is_empty() {
            "model".to_string()
        } else {
            config_id
        };
        return Some(serde_json::json!({
            "method": "session/set_config_option",
            "params": {"sessionId": session_id, "configId": config_id, "value": requested},
        }));
    }
    let available = legacy_ids(session, &disabled);
    if !available.is_empty() && !available.contains(&requested) {
        return None;
    }
    Some(serde_json::json!({
        "method": "session/set_model",
        "params": {"sessionId": session_id, "modelId": requested},
    }))
}

/// `_render_message_content` (`:205-216`) over an injected content value.
fn render_message_content_value(content: &Value) -> String {
    match content {
        Value::Null => String::new(),
        Value::Object(map) => {
            if map.contains_key("text") {
                let raw = map.get("text").cloned().unwrap_or(Value::Null);
                return py_str_or_empty(&raw).trim().to_string();
            }
            match map.get("content") {
                Some(Value::String(text)) => text.trim().to_string(),
                _ => py_json_dumps_ascii(content),
            }
        }
        Value::Array(items) => {
            let mut parts: Vec<String> = Vec::new();
            for item in items {
                match item {
                    Value::String(text) => parts.push(text.clone()),
                    Value::Object(map) => {
                        if let Some(Value::String(text)) = map.get("text") {
                            if !text.trim().is_empty() {
                                parts.push(text.trim().to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            parts.join("\n").trim().to_string()
        }
        other => py_str(other).trim().to_string(),
    }
}

/// `_render_message_content` (`:205-216`).
pub fn render_message_content(facts: &AcpClientFacts) -> String {
    render_message_content_value(
        facts
            .render_message_content
            .get("content")
            .unwrap_or(&Value::Null),
    )
}

/// `_format_messages_as_prompt` (`:187-202`) with the bridge section text injected.
pub fn format_messages_as_prompt(facts: &AcpClientFacts) -> String {
    let preamble = [
        "You are being used as the active ACP agent backend for Hermes.",
        "Use ACP capabilities to complete tasks.",
        "IMPORTANT: If you take an action with a tool, you MUST output tool calls using <tool_call>{...}</tool_call> blocks with JSON exactly in OpenAI function-call shape.",
        "If no tool is needed, answer normally.",
    ];
    let field = &facts.format_messages;
    let mut sections: Vec<String> = preamble.iter().map(|text| text.to_string()).collect();
    if let Some(bridge) = field.get("bridge_sections").and_then(Value::as_array) {
        for section in bridge {
            if let Some(text) = section.as_str() {
                sections.push(text.to_string());
            }
        }
    }
    let mut transcript: Vec<String> = Vec::new();
    if let Some(messages) = field.get("messages").and_then(Value::as_array) {
        for message in messages {
            if !message.is_object() {
                continue;
            }
            let mut role = py_str_or_empty(&message.get("role").cloned().unwrap_or(Value::Null));
            if role.is_empty() {
                role = "unknown".to_string();
            }
            let role = role.trim().to_lowercase();
            let rendered = render_message_content_value(
                &message.get("content").cloned().unwrap_or(Value::Null),
            );
            if rendered.is_empty() {
                continue;
            }
            let label = match role.as_str() {
                "system" => "System",
                "user" => "User",
                "assistant" => "Assistant",
                "tool" => "Tool",
                "context" => "Context",
                _ => "Context",
            };
            transcript.push(format!("{}:\n{}", label, rendered));
        }
    }
    if !transcript.is_empty() {
        sections.push(format!(
            "Conversation transcript:\n\n{}",
            transcript.join("\n\n")
        ));
    }
    sections.push("Continue the conversation from the latest user request.".to_string());
    sections
        .iter()
        .filter(|section| !section.trim().is_empty())
        .map(|section| section.trim().to_string())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Separator-aware `Path.relative_to` emulation over already-resolved strings.
fn path_is_within(path: &str, root: &str) -> bool {
    if path == root {
        return true;
    }
    for separator in ['/', '\\'] {
        let mut base = root.to_string();
        while base.ends_with(separator) {
            base.pop();
        }
        if let Some(rest) = path.strip_prefix(base.as_str()) {
            if rest.starts_with(separator) {
                return true;
            }
        }
    }
    false
}

/// Decision core of `_ensure_path_within_cwd` (`:219-230`); shared with the `fs_*` cores.
fn ensure_path_from(fact: &Value) -> Value {
    let nt_error = fact.get("nt_error").and_then(Value::as_str).unwrap_or("");
    if !nt_error.is_empty() {
        return serde_json::json!({"error": nt_error});
    }
    if !fact
        .get("path_is_absolute")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return serde_json::json!({"error": "ACP file-system paths must be absolute."});
    }
    let resolved = fact
        .get("resolved_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let root = fact
        .get("resolved_root")
        .and_then(Value::as_str)
        .unwrap_or("");
    if path_is_within(resolved, root) {
        serde_json::json!({"ok": resolved})
    } else {
        serde_json::json!({"error": format!("Path '{}' is outside the session cwd '{}'.", resolved, root)})
    }
}

/// `_ensure_path_within_cwd` (`:219-230`).
pub fn ensure_path_within_cwd(facts: &AcpClientFacts) -> Value {
    ensure_path_from(&facts.ensure_path)
}

/// `_effective_timeout` (`:233-238`): float/int, else the largest httpx-like component.
pub fn effective_timeout(facts: &AcpClientFacts) -> Value {
    let timeout = facts
        .effective_timeout
        .get("timeout")
        .unwrap_or(&Value::Null);
    let seconds = match timeout {
        Value::Number(_) | Value::Bool(_) => numeric_f64(timeout).unwrap_or(900.0),
        Value::Object(_) => {
            let mut best: Option<f64> = None;
            for key in ["read", "write", "connect", "pool", "timeout"] {
                if let Some(candidate) = timeout.get(key).and_then(numeric_f64) {
                    best = Some(match best {
                        Some(current) if current >= candidate => current,
                        _ => candidate,
                    });
                }
            }
            best.unwrap_or(900.0)
        }
        _ => 900.0,
    };
    Number::from_f64(seconds)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// Python `str.splitlines(keepends=True)` for the line window in `_fs_read_text_file`.
fn splitlines_keepends(text: &str) -> Vec<String> {
    fn boundary(ch: char) -> bool {
        matches!(
            ch,
            '\n' | '\r'
                | '\u{000b}'
                | '\u{000c}'
                | '\u{001c}'
                | '\u{001d}'
                | '\u{001e}'
                | '\u{0085}'
                | '\u{2028}'
                | '\u{2029}'
        )
    }
    let chars: Vec<char> = text.chars().collect();
    let mut result: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if boundary(ch) {
            let mut end = index + 1;
            if ch == '\r' && index + 1 < chars.len() && chars[index + 1] == '\n' {
                end = index + 2;
            }
            result.push(chars[start..end].iter().collect());
            start = end;
            index = end;
        } else {
            index += 1;
        }
    }
    if start < chars.len() {
        result.push(chars[start..].iter().collect());
    }
    result
}

/// `_fs_read_text_file` (`:241-253`): containment / read-block / line-window / redaction decision.
pub fn fs_read_text_file(facts: &AcpClientFacts) -> Value {
    let field = &facts.fs_read;
    if let Some(error) = field.get("path_error").and_then(Value::as_str) {
        if !error.is_empty() {
            return serde_json::json!({"error": error});
        }
    }
    if let Some(error) = field.get("read_block_error").and_then(Value::as_str) {
        if !error.is_empty() {
            return serde_json::json!({"error": error});
        }
    }
    let mut content = field
        .get("file_content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(line) = py_int(&field.get("line").cloned().unwrap_or(Value::Null)) {
        if line > 1 {
            let lines = splitlines_keepends(&content);
            let start = (line - 1) as usize;
            let end = match py_int(&field.get("limit").cloned().unwrap_or(Value::Null)) {
                Some(limit) if limit > 0 => start.saturating_add(limit as usize),
                _ => lines.len(),
            };
            content = if start >= lines.len() {
                String::new()
            } else {
                lines[start..end.min(lines.len())].concat()
            };
        }
    }
    let final_content = if content.is_empty() {
        content
    } else {
        field
            .get("redacted_content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    serde_json::json!({"ok": {"content": final_content}})
}

/// `_fs_write_text_file` (`:256-264`): containment / write-denial / approval decision.
pub fn fs_write_text_file(facts: &AcpClientFacts) -> Value {
    let field = &facts.fs_write;
    if let Some(error) = field.get("path_error").and_then(Value::as_str) {
        if !error.is_empty() {
            return serde_json::json!({"error": error});
        }
    }
    if let Some(error) = field.get("write_denied_error").and_then(Value::as_str) {
        if !error.is_empty() {
            return serde_json::json!({"error": error});
        }
    }
    if field
        .get("approval_required")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let resolved = field
            .get("resolved_path")
            .and_then(Value::as_str)
            .unwrap_or("");
        return serde_json::json!({
            "error": format!(
                "Write denied: '{}' requires interactive approval and cannot be written through the ACP file bridge.",
                resolved
            )
        });
    }
    serde_json::json!({"ok": Value::Null})
}

/// Aggregate of all 17 real helpers over one injected fact row. `Serialize` is derived so a parity
/// test can compare the whole verdict with the recorded Python expectation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AcpClientVerdict {
    pub acp_supported: Option<bool>,
    pub resolve_home_dir: String,
    pub build_subprocess_env: Value,
    pub jsonrpc_result: Value,
    pub jsonrpc_error: Value,
    pub never_disabled: bool,
    pub enabled_id_list: Vec<String>,
    pub model_config_option: Option<Value>,
    pub session_model_ids: Vec<String>,
    pub legacy_session_model_ids: Vec<String>,
    pub model_selection_request: Option<Value>,
    pub format_messages_as_prompt: String,
    pub render_message_content: String,
    pub ensure_path_within_cwd: Value,
    pub effective_timeout: Value,
    pub fs_read_text_file: Value,
    pub fs_write_text_file: Value,
}

impl AcpClientVerdict {
    pub fn from_facts(facts: &AcpClientFacts) -> Self {
        Self {
            acp_supported: acp_supported(facts),
            resolve_home_dir: resolve_home_dir(facts),
            build_subprocess_env: build_subprocess_env(facts),
            jsonrpc_result: jsonrpc_result(facts),
            jsonrpc_error: jsonrpc_error(facts),
            never_disabled: never_disabled(facts),
            enabled_id_list: enabled_id_list(facts),
            model_config_option: model_config_option(facts),
            session_model_ids: session_model_ids(facts),
            legacy_session_model_ids: legacy_session_model_ids(facts),
            model_selection_request: model_selection_request(facts),
            format_messages_as_prompt: format_messages_as_prompt(facts),
            render_message_content: render_message_content(facts),
            ensure_path_within_cwd: ensure_path_within_cwd(facts),
            effective_timeout: effective_timeout(facts),
            fs_read_text_file: fs_read_text_file(facts),
            fs_write_text_file: fs_write_text_file(facts),
        }
    }
}
