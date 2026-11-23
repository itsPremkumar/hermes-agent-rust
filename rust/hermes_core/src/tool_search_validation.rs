//! Pure validation / eligibility decisions around the deferred-tool bridge (F4).
//!
//! Every fact is injected: no registry lookup, filesystem, environment, clock, config, network,
//! lock, DB or LLM read. This module ports the genuinely pure helpers of
//! `tools/tool_search_validation.py` verbatim (including its fixed error copy and tie-breaks):
//!
//! * [`schema_for_local_validation`] — `_schema_for_local_validation` (`:19-41`), JSON-Schema
//!   normalization that honors OpenAPI `nullable: true`.
//! * [`schema_has_external_ref`] — `_schema_has_external_ref` (`:44-54`), fail-open guard against
//!   non-local `$ref`s (local validation must never trigger a network/file fetch).
//! * [`validation_path`] — `_validation_path` (`:57-65`), compact `jsonschema` error path.
//! * [`validation_error`] — `_validation_error` (`:68-71`) via `tool_error`, with its fixed hint.
//! * [`validate_deferred_args_facts`] — the pure prefix of `validate_deferred_call_args`
//!   (`:85-107`): the served schema is injected instead of fetched from the registry, and the
//!   decision stops where Python crosses into `coerce_tool_args` + `jsonschema` (I/O/3rd-party).
//! * [`normalize_tool_call_entries`] — `normalize_tool_call_entries` (`:141-192`).
//! * [`local_batch_error`] — `local_batch_error` (`:198-212`).
//! * [`unavailable_in_session_reason`] — `unavailable_in_session_reason` (`:215-222`).
//!
//! `not_deferrable_error` / `session_unavailable_error` are deliberately NOT ported: they call the
//! live registry (`_core_tool_names`, `_registry_entry`, `get_all_tool_names`) and are therefore
//! not pure. The BM25 retrieval core already lives in [`crate::tool_search`]; nothing here
//! duplicates it.

use serde_json::Value;

/// `BRIDGE_TOOL_NAMES` (`tool_search_catalog.py:20-23`): names a `tool_call` may never invoke.
pub const BRIDGE_TOOL_NAMES: [&str; 3] = ["tool_search", "tool_describe", "tool_call"];

/// Literal keywords hold instance data, not schemas (`tool_search_validation.py:16`).
const SCHEMA_LITERAL_KEYS: [&str; 5] = ["const", "default", "enum", "example", "examples"];

/// `_ECHO_ARGS_MAX_CHARS` (`tool_search_validation.py:195`).
const ECHO_ARGS_MAX_CHARS: usize = 1500;

/// The hint `tool_error` carries in every validation error (`:68-71`).
pub const VALIDATION_HINT: &str =
    "Retry tool_call with 'arguments' matching the parameters schema above.";

/// Real outcome vocabulary of the pure prefix of `validate_deferred_call_args` (`:85-107`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchValidationVerdict {
    /// Missing/malformed schema, or an external `$ref`: local validation fails OPEN — dispatch.
    FailOpen,
    /// A required argument is absent: emit the required-argument error, tool NOT invoked.
    MissingRequired(String),
    /// Schema repaired and locally safe: proceed to Python's `coerce_tool_args` + `jsonschema`.
    ProceedToSchema {
        validation_schema: Value,
        parameters: Value,
    },
}

impl SearchValidationVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FailOpen => "fail_open",
            Self::MissingRequired(_) => "missing_required",
            Self::ProceedToSchema { .. } => "validate",
        }
    }

    /// The `tool_error` body for a rejection, `None` for the two fail-open/proceed outcomes.
    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::MissingRequired(message) => Some(message.as_str()),
            _ => None,
        }
    }
}

/// Injected facts for the pure deferred-argument validator. The served schema replaces the
/// registry lookup at `tool_search_validation.py:88-90`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationFacts {
    pub name: String,
    pub args: Value,
    pub schema: Option<Value>,
}

impl ValidationFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            name: value.get("name")?.as_str()?.to_string(),
            args: value.get("args")?.clone(),
            schema: match value.get("schema") {
                None | Some(Value::Null) => None,
                Some(other) => Some(other.clone()),
            },
        })
    }
}

/// Python `str(x or "")` for scalar JSON values (empty for falsy values).
fn py_str_or_empty(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) if items.is_empty() => String::new(),
        Value::Object(map) if map.is_empty() => String::new(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// Python `str(value)` for the scalars the error copy stringifies.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// serde_json's default `Map` is a `BTreeMap` (sorted keys), matching a Python `json.dumps` of
/// fixture dicts whose keys were canonicalized to sorted order by the generator.
fn py_json_spaced(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(_) | Value::String(_) => {
            if let Ok(text) = serde_json::to_string(value) {
                out.push_str(&text);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                py_json_spaced(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                if let Ok(text) = serde_json::to_string(key) {
                    out.push_str(&text);
                }
                out.push_str(": ");
                py_json_spaced(item, out);
            }
            out.push('}');
        }
    }
}

/// Compact form used by `local_batch_error`'s `json.dumps(..., separators=(",", ":"))`.
fn py_json_compact(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(_) | Value::String(_) => {
            if let Ok(text) = serde_json::to_string(value) {
                out.push_str(&text);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                py_json_compact(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Ok(text) = serde_json::to_string(key) {
                    out.push_str(&text);
                }
                out.push(':');
                py_json_compact(item, out);
            }
            out.push('}');
        }
    }
}

/// Port of `_validation_error` (`tool_search_validation.py:68-71`). The top-level key order is
/// Python's insertion order (`error`, `path`, `constraint`, `parameters`, `hint`), not serde's
/// sorted order, so the envelope is assembled by hand.
pub fn validation_error(message: &str, path: &str, constraint: &str, parameters: &Value) -> String {
    let mut out = String::from("{\"error\": ");
    if let Ok(text) = serde_json::to_string(message) {
        out.push_str(&text);
    }
    out.push_str(", \"path\": ");
    if let Ok(text) = serde_json::to_string(path) {
        out.push_str(&text);
    }
    out.push_str(", \"constraint\": ");
    if let Ok(text) = serde_json::to_string(constraint) {
        out.push_str(&text);
    }
    out.push_str(", \"parameters\": ");
    py_json_spaced(parameters, &mut out);
    out.push_str(", \"hint\": ");
    if let Ok(text) = serde_json::to_string(VALIDATION_HINT) {
        out.push_str(&text);
    }
    out.push('}');
    out
}

/// Python `json.loads` failure text for the malformed single-line inputs a `tool_call` envelope
/// can carry. Covers the two error kinds exercised by the recorded cases: an invalid first value
/// (`Expecting value`) and a `{` followed by a non-key token (`Expecting property name ...`).
pub fn py_json_load_error(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut first = 0usize;
    while first < chars.len() && chars[first].is_whitespace() {
        first += 1;
    }
    let mut message = "Expecting value";
    let mut at = first;
    if first < chars.len() && chars[first] == '{' {
        let mut after = first + 1;
        while after < chars.len() && chars[after].is_whitespace() {
            after += 1;
        }
        if after < chars.len() && chars[after] != '"' && chars[after] != '}' {
            message = "Expecting property name enclosed in double quotes";
            at = after;
        }
    }
    let line = 1 + chars[..at].iter().filter(|c| **c == '\n').count();
    // Python reports 1-based columns: no newline -> char index + 1; after a newline -> the
    // offset from that newline (the char right after it is column 1).
    let column = chars[..at]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(at + 1, |newline| at - newline);
    format!("{message}: line {line} column {column} (char {at})")
}

/// The outcome of [`normalize_tool_call_entries`]: the normalized `calls[]` on success, else the
/// rejection message. Mirrors Python's `(entries, None)` / `([], error_message)` tuple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedCalls {
    pub entries: Vec<Value>,
    pub error: Option<String>,
}

fn fail(message: String) -> NormalizedCalls {
    NormalizedCalls {
        entries: Vec::new(),
        error: Some(message),
    }
}

fn parse_json_or_error(text: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(text.trim()).map_err(|_| py_json_load_error(text))
}

/// Port of `normalize_tool_call_entries` (`tool_search_validation.py:141-192`).
pub fn normalize_tool_call_entries(args: &Value) -> NormalizedCalls {
    let mut raw_calls = args.get("calls").cloned();
    if raw_calls.is_none() {
        if py_str_or_empty(args.get("name")).trim().is_empty() {
            return fail("tool_call requires 'calls' (an array of {name, arguments})".to_string());
        }
        raw_calls = Some(Value::Array(vec![serde_json::json!({
            "name": args.get("name").cloned().unwrap_or(Value::Null),
            "arguments": args.get("arguments").cloned().unwrap_or(Value::Null),
        })]));
    }

    let raw_calls = match raw_calls {
        Some(Value::String(text)) => match parse_json_or_error(&text) {
            Ok(parsed) => parsed,
            Err(message) => {
                return fail(format!("tool_call 'calls' is not valid JSON: {message}"));
            }
        },
        Some(object @ Value::Object(_)) => Value::Array(vec![object]),
        other => other.unwrap_or(Value::Null),
    };
    let Some(items) = raw_calls.as_array() else {
        return fail(
            "tool_call 'calls' must be a non-empty array of {name, arguments}".to_string(),
        );
    };
    if items.is_empty() {
        return fail(
            "tool_call 'calls' must be a non-empty array of {name, arguments}".to_string(),
        );
    }

    let mut entries = Vec::new();
    for (position, raw) in items.iter().enumerate() {
        let Some(map) = raw.as_object() else {
            return fail(format!(
                "tool_call calls[{position}] must be an object with 'name' and 'arguments'"
            ));
        };
        let name = py_str_or_empty(map.get("name"));
        let name = name.trim().to_string();
        if name.is_empty() {
            return fail(format!("tool_call calls[{position}] requires a 'name'"));
        }
        if BRIDGE_TOOL_NAMES.contains(&name.as_str()) {
            return fail(format!(
                "tool_call cannot invoke '{name}' (it is itself a bridge tool)"
            ));
        }
        let mut call_args = map.get("arguments").cloned().unwrap_or(Value::Null);
        let empty_string = call_args
            .as_str()
            .is_some_and(|text| text.trim().is_empty());
        if call_args.is_null() || empty_string {
            call_args = serde_json::json!({});
        }
        if let Value::String(text) = &call_args {
            match parse_json_or_error(text) {
                Ok(parsed) => call_args = parsed,
                Err(message) => {
                    return fail(format!(
                        "tool_call calls[{position}].arguments is not valid JSON: {message}"
                    ));
                }
            }
        }
        if !call_args.is_object() {
            return fail(format!(
                "tool_call calls[{position}].arguments must be an object"
            ));
        }
        entries.push(serde_json::json!({"name": name, "arguments": call_args}));
    }

    NormalizedCalls {
        entries,
        error: None,
    }
}

/// Port of `_schema_for_local_validation` (`tool_search_validation.py:19-41`).
pub fn schema_for_local_validation(node: &Value) -> Value {
    match node {
        Value::Array(items) => {
            Value::Array(items.iter().map(schema_for_local_validation).collect())
        }
        Value::Object(map) => {
            let mut normalized = serde_json::Map::new();
            for (key, value) in map {
                if key == "nullable" {
                    continue;
                }
                let converted = if SCHEMA_LITERAL_KEYS.contains(&key.as_str()) {
                    value.clone()
                } else {
                    schema_for_local_validation(value)
                };
                normalized.insert(key.clone(), converted);
            }
            if map.get("nullable") != Some(&Value::Bool(true)) {
                return Value::Object(normalized);
            }
            let schema_type = normalized.get("type").cloned();
            match schema_type {
                Some(Value::String(text)) => {
                    normalized.insert(
                        "type".to_string(),
                        Value::Array(vec![Value::String(text), Value::String("null".to_string())]),
                    );
                    Value::Object(normalized)
                }
                Some(Value::Array(mut types)) => {
                    if !types.iter().any(|item| item.as_str() == Some("null")) {
                        types.push(Value::String("null".to_string()));
                    }
                    normalized.insert("type".to_string(), Value::Array(types));
                    Value::Object(normalized)
                }
                // No `type` to extend ($ref/combinator): wrap so local refs still resolve from
                // the root while null stays an explicit alternative.
                _ => {
                    let mut wrapper = serde_json::Map::new();
                    let null_type = serde_json::json!({"type": "null"});
                    wrapper.insert(
                        "anyOf".to_string(),
                        Value::Array(vec![Value::Object(normalized), null_type]),
                    );
                    Value::Object(wrapper)
                }
            }
        }
        other => other.clone(),
    }
}

/// Port of `_schema_has_external_ref` (`tool_search_validation.py:44-54`).
pub fn schema_has_external_ref(node: &Value) -> bool {
    match node {
        Value::Array(items) => items.iter().any(schema_has_external_ref),
        Value::Object(map) => {
            let external = map
                .get("$ref")
                .and_then(Value::as_str)
                .is_some_and(|reference| !reference.starts_with('#'));
            external
                || map.iter().any(|(key, value)| {
                    !SCHEMA_LITERAL_KEYS.contains(&key.as_str()) && schema_has_external_ref(value)
                })
        }
        _ => false,
    }
}

/// Is `text` a Python identifier (`re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", text)`)?
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Port of `_validation_path` (`tool_search_validation.py:57-65`) over an injected `absolute_path`.
pub fn validation_path(parts: &[Value]) -> String {
    let mut path = String::from("arguments");
    for part in parts {
        if let Some(text) = part.as_str() {
            if is_identifier(text) {
                path.push('.');
                path.push_str(text);
                continue;
            }
        }
        path.push('[');
        match part {
            Value::String(text) => {
                if let Ok(quoted) = serde_json::to_string(text) {
                    path.push_str(&quoted);
                }
            }
            other => path.push_str(&py_str(other)),
        }
        path.push(']');
    }
    path
}

/// Port of `local_batch_error` (`tool_search_validation.py:198-212`).
pub fn local_batch_error(entries: &[Value]) -> Option<String> {
    let first = entries.first()?;
    let name = py_str_or_empty(first.get("name"));
    let arguments = first
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let mut echoed = String::new();
    py_json_compact(&arguments, &mut echoed);
    if echoed.chars().count() > ECHO_ARGS_MAX_CHARS {
        echoed = "{...}".to_string();
    }
    let mut quoted_name = String::new();
    if let Ok(text) = serde_json::to_string(&name) {
        quoted_name = text;
    }
    let retry = format!("{{\"calls\":[{{\"name\":{quoted_name},\"arguments\":{echoed}}}]}}");
    let remaining = if entries.len() > 1 {
        format!(
            " then issue the remaining {} call(s) as separate tool_call invocations",
            entries.len() - 1
        )
    } else {
        String::new()
    };
    Some(format!(
        "tool_call takes exactly one entry for local tools; you sent {}. Retry with only: {retry}{remaining}. Only connectors__ names may be batched together.",
        entries.len()
    ))
}

/// Port of `unavailable_in_session_reason` (`tool_search_validation.py:215-222`).
pub fn unavailable_in_session_reason(name: &str) -> String {
    format!(
        "'{name}' is not available in this execution context. Don't retry it — state the assumption and proceed with the work."
    )
}

/// The `parameters` object `validate_deferred_call_args` reads from the served schema
/// (`tool_search_validation.py:92-95`). `fn = schema["function"]` only for a `type: function` entry.
fn served_parameters(schema: &Value) -> Option<&Value> {
    let wrapper = schema.as_object()?;
    let function = if wrapper.get("type").and_then(Value::as_str) == Some("function") {
        wrapper.get("function")?
    } else {
        schema
    };
    function.as_object()?.get("parameters")
}

/// Pure prefix of `validate_deferred_call_args` (`tool_search_validation.py:85-107`) over injected
/// facts. Stops exactly where Python crosses into `coerce_tool_args` + `jsonschema`, which are
/// I/O- and third-party-bound and stay in Python.
pub fn validate_deferred_args_facts(facts: &ValidationFacts) -> SearchValidationVerdict {
    let Some(schema) = facts.schema.as_ref() else {
        return SearchValidationVerdict::FailOpen;
    };
    let Some(parameters) = served_parameters(schema).and_then(Value::as_object) else {
        return SearchValidationVerdict::FailOpen;
    };

    let missing: Vec<String> = match parameters.get("required") {
        Some(Value::Array(required)) => required
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| facts.args.get(*name).is_none())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    if !missing.is_empty() {
        let message = format!(
            "tool_call to '{}' is missing required argument(s): {}. The tool was NOT invoked.",
            facts.name,
            missing.join(", ")
        );
        return SearchValidationVerdict::MissingRequired(validation_error(
            &message,
            "arguments",
            "required",
            &Value::Object(parameters.clone()),
        ));
    }

    let params_value = Value::Object(parameters.clone());
    let validation_schema = schema_for_local_validation(&params_value);
    if schema_has_external_ref(&validation_schema) {
        return SearchValidationVerdict::FailOpen;
    }
    SearchValidationVerdict::ProceedToSchema {
        validation_schema,
        parameters: params_value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_nullable_and_literal_keys() {
        let node = serde_json::json!({"type": "string", "nullable": true});
        assert_eq!(
            schema_for_local_validation(&node),
            serde_json::json!({"type": ["string", "null"]})
        );
        let literal = serde_json::json!({"const": {"nullable": true}});
        assert_eq!(schema_for_local_validation(&literal), literal);
        assert_eq!(
            schema_for_local_validation(&serde_json::json!({"$ref": "#/x", "nullable": true})),
            serde_json::json!({"anyOf": [{"$ref": "#/x"}, {"type": "null"}]})
        );
    }

    #[test]
    fn external_ref_detection() {
        assert!(!schema_has_external_ref(
            &serde_json::json!({"$ref": "#/x"})
        ));
        assert!(schema_has_external_ref(
            &serde_json::json!({"$ref": "http://x"})
        ));
        assert!(!schema_has_external_ref(
            &serde_json::json!({"example": {"$ref": "http://x"}})
        ));
    }

    #[test]
    fn normalize_calls_and_error_copy() {
        let ok = normalize_tool_call_entries(&serde_json::json!({
            "calls": [{"name": "read_file", "arguments": {"path": "x"}}]
        }));
        assert!(ok.error.is_none());
        assert_eq!(ok.entries.len(), 1);
        let bad = normalize_tool_call_entries(&serde_json::json!({"calls": "{bad"}));
        assert_eq!(
            bad.error.as_deref(),
            Some(
                "tool_call 'calls' is not valid JSON: Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
            )
        );
    }

    #[test]
    fn validation_path_formats_identifiers_and_indices() {
        let parts = vec![
            Value::String("items".to_string()),
            Value::Number(0.into()),
            Value::String("x-y".to_string()),
        ];
        assert_eq!(validation_path(&parts), "arguments.items[0][\"x-y\"]");
    }

    #[test]
    fn deferred_facts_required_and_fail_open() {
        let facts = ValidationFacts {
            name: "read_file".to_string(),
            args: serde_json::json!({}),
            schema: Some(serde_json::json!({
                "type": "function",
                "function": {"parameters": {
                    "type": "object",
                    "required": ["path"]
                }}
            })),
        };
        assert_eq!(
            validate_deferred_args_facts(&facts).as_str(),
            "missing_required"
        );
        let open = ValidationFacts {
            schema: None,
            ..facts
        };
        assert_eq!(validate_deferred_args_facts(&open).as_str(), "fail_open");
    }
}
