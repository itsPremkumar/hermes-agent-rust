//! Pure API-request lifecycle-hook decisions (F4 / Loop-A).
//!
//! Port of the CPU-bound decision layer of `agent/api_request_hooks.py`: sensitive-key redaction,
//! depth/string/sequence-capped JSON coercion, the two-pass payload size reduction, the request and
//! response hook payload builders, the usage-summary envelope and the `api_request_error` dispatch
//! gate. Every read is injected as a literal fact — no environment, clock, filesystem, network,
//! LLM, plugin dispatch, real secret or agent state. Source citations are in each doc comment and
//! in `migration/gen_api_request_hooks_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`is_sensitive_hook_key`] — the real static helper `_is_sensitive_hook_key`
//!   (`agent/api_request_hooks.py:59-64`): case-fold, `-` → `_`, the five-key set and the
//!   `_api_key` suffix rule.
//! * [`hook_jsonable`] — the real classmethod `_hook_jsonable` (`:66-115`), including the
//!   depth-limit string, string truncation marker, bytes marker, dict/sequence item caps and the
//!   `_truncated_items` tail marker. Conversion products (pydantic `model_dump`, dataclass `asdict`,
//!   `__dict__`) are injected as [`JsonInput`] variants; the recursion is verbatim.
//! * [`clamp_payload_limit`] — the real `_hook_payload_max_chars` (`:51-57`): `max(1000, int(raw))`
//!   with a `50000` fallback; the `os.getenv` read is injected as the raw string.
//! * [`sanitize_payload`] — the real `_sanitize_hook_payload` (`:117-132`): full caps, then reduced
//!   caps (`max_string=1000`, `max_sequence=50`), then the `_truncated` preview envelope.
//! * [`request_payload`] — the real `_api_request_payload_for_hook` (`:134-140`): drop `timeout` /
//!   `http_client`, wrap as `{"method": "POST", "body": ...}` and sanitize.
//! * [`usage_summary`] / [`response_payload`] — the real `_usage_summary_for_api_request_hook`
//!   (`:35-49`) envelope and `_api_response_payload_for_hook` (`:142-161`) assembly. The canonical
//!   token buckets produced by `agent/usage_pricing.py::normalize_usage` are injected, not re-ported.
//! * [`error_hook_verdict`] / [`HookVerdict`] — the pure gate + kwargs slice of
//!   `_invoke_api_request_error_hook` (`:163-198`). `has_hook("api_request_error")` is injected;
//!   `time.time()` becomes an injected `ended_at`; the `invoke_hook` call is not performed.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! The Rust names are the crate's API: `hook_jsonable`, `sanitize_payload`, `request_payload`,
//! `response_payload` and `usage_summary` are the real named Python methods' bodies re-expressed
//! over injected facts (the generator executes those real methods). Only `error_hook_verdict` has
//! no Python counterpart — it is the side-effect-free gate/payload slice of the real
//! `_invoke_api_request_error_hook`. Not ported: `invoke_hook` / `hermes_cli.lifecycle` (side
//! effect), the
//! `with suppress(Exception)` lazy import (represented by `lookup_ok`), real pydantic/dataclass
//! introspection (conversion results are injected), arbitrary non-ASCII JSON escaping differences
//! and float `repr` edge cases. Fixture object keys are kept in sorted order so Python's
//! insertion-order `json.dumps(..., ensure_ascii=False)` and this module's sorted-key dump agree.
//!
//! Main-loop-only gating is an explicit fact: `agent/AGENTS.md` § Auxiliary states that aux calls
//! report through `pre_auxiliary_call` / `post_auxiliary_call`, so `pre/post_api_request` — and the
//! sibling `api_request_error` event — MUST NOT fire for them. An aux call therefore yields
//! `Skip(AuxCall)` even when a subscriber is registered.

use serde::Serialize;
use serde_json::{Map, Value};

const DEFAULT_PAYLOAD_MAX: i64 = 50_000;
const MIN_PAYLOAD_MAX: i64 = 1_000;
const SENSITIVE_HOOK_KEYS: [&str; 5] = [
    "api_key",
    "authorization",
    "proxy_authorization",
    "cookie",
    "set_cookie",
];

/// Why the real `api_request_error` gate did not dispatch (`:170-175`, plus the aux invariant).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookSkipReason {
    /// The lazy `hermes_cli.lifecycle` import / `has_hook` lookup raised (suppressed at `:171`).
    LookupFailed,
    /// Auxiliary calls never fire turn-scoped API-request events (`agent/AGENTS.md` § Auxiliary).
    AuxCall,
    /// `lifecycle.has_hook("api_request_error")` was false (`:173-174`).
    NoSubscriber,
}

/// The observable decision of the `api_request_error` gate, serialized as the fixture expects.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum HookVerdict {
    Skip { reason: HookSkipReason },
    Invoke { event: String, payload: Value },
}

/// A JSON-safe coercion input. The tagged variants stand in for values `_hook_jsonable` meets but
/// a pure Rust function cannot obtain without side effects: bytes, SDK models, dataclasses,
/// ordinary objects with a public `__dict__`, and `str()`-only objects.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonInput {
    Null,
    Bool(bool),
    Number(Value),
    Str(String),
    Bytes(usize),
    Object(Vec<(String, JsonInput)>),
    Array(Vec<JsonInput>),
    /// The result of `_model_dump` / `asdict` (`:103-109`), injected with its Python type name.
    Converted {
        type_name: String,
        value: Box<JsonInput>,
    },
    /// An object whose public `vars()` entries are injected (`:110-114`).
    Instance {
        type_name: String,
        fields: Vec<(String, JsonInput)>,
    },
    /// An object represented only by `str(value)[:max_string]` (`:115`).
    Unknown {
        type_name: String,
        repr: String,
    },
}

impl JsonInput {
    /// Parse the tagged wire form emitted by the pinned Python generator.
    pub fn from_value(node: &Value) -> Option<Self> {
        let kind = node.get("kind")?.as_str()?;
        match kind {
            "null" => Some(Self::Null),
            "bool" => Some(Self::Bool(node.get("value")?.as_bool()?)),
            "int" | "float" => {
                let number = node.get("value")?;
                if number.is_number() {
                    Some(Self::Number(number.clone()))
                } else {
                    None
                }
            }
            "string" => Some(Self::Str(node.get("value")?.as_str()?.to_string())),
            "bytes" => Some(Self::Bytes(
                usize::try_from(node.get("len")?.as_u64()?).ok()?,
            )),
            "object" => Some(Self::Object(input_pairs(node, "items")?)),
            "array" => Some(Self::Array(
                node.get("items")?
                    .as_array()?
                    .iter()
                    .map(Self::from_value)
                    .collect::<Option<Vec<_>>>()?,
            )),
            "converted" => Some(Self::Converted {
                type_name: node.get("type")?.as_str()?.to_string(),
                value: Box::new(Self::from_value(node.get("value")?)?),
            }),
            "instance" => Some(Self::Instance {
                type_name: node.get("type")?.as_str()?.to_string(),
                fields: input_pairs(node, "fields")?,
            }),
            "unknown" => Some(Self::Unknown {
                type_name: node.get("type")?.as_str()?.to_string(),
                repr: node.get("repr")?.as_str()?.to_string(),
            }),
            _ => None,
        }
    }

    /// Lift a plain JSON value (already JSON-safe) into the coercion model.
    pub fn from_plain(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Number(number) => Self::Number(Value::Number(number.clone())),
            Value::String(text) => Self::Str(text.clone()),
            Value::Array(items) => Self::Array(items.iter().map(Self::from_plain).collect()),
            Value::Object(entries) => Self::Object(
                entries
                    .iter()
                    .map(|(key, item)| (key.clone(), Self::from_plain(item)))
                    .collect(),
            ),
        }
    }

    /// `type(value).__name__` for the depth-limit string (`:72`) and the truncation envelope
    /// (`:131`). Conversion type names are injected by the generator.
    pub fn type_name(&self) -> &str {
        match self {
            Self::Null => "NoneType",
            Self::Bool(_) => "bool",
            Self::Number(number) if number.is_f64() => "float",
            Self::Number(_) => "int",
            Self::Str(_) => "str",
            Self::Bytes(_) => "bytes",
            Self::Object(_) => "dict",
            Self::Array(_) => "list",
            Self::Converted { type_name, .. }
            | Self::Instance { type_name, .. }
            | Self::Unknown { type_name, .. } => type_name,
        }
    }
}

fn input_pairs(node: &Value, key: &str) -> Option<Vec<(String, JsonInput)>> {
    node.get(key)?
        .as_array()?
        .iter()
        .map(|pair| {
            let pair = pair.as_array()?;
            let name = pair.first()?.as_str()?.to_string();
            let item = JsonInput::from_value(pair.get(1)?)?;
            Some((name, item))
        })
        .collect()
}

/// Canonical token buckets produced by `normalize_usage` (injected). The two derived keys are the
/// real `prompt_tokens` / `total_tokens` assignments at `api_request_hooks.py:47-48`.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageSummaryFacts {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub request_count: i64,
    pub cache_write_by_ttl: Vec<(String, i64)>,
}

impl UsageSummaryFacts {
    fn from_value(node: &Value) -> Option<Self> {
        // Python's `_usage_summary_for_api_request_hook` returns None for a
        // missing/falsy `response.usage`; a null node must not become zeros.
        if !node.is_object() {
            return None;
        }
        let int_field = |key: &str| node.get(key).and_then(Value::as_i64).unwrap_or(0);
        let ttl = node
            .get("cache_write_by_ttl")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|pair| {
                        let pair = pair.as_array()?;
                        Some((pair.first()?.as_str()?.to_string(), pair.get(1)?.as_i64()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            input_tokens: int_field("input_tokens"),
            output_tokens: int_field("output_tokens"),
            cache_read_tokens: int_field("cache_read_tokens"),
            cache_write_tokens: int_field("cache_write_tokens"),
            reasoning_tokens: int_field("reasoning_tokens"),
            request_count: int_field("request_count"),
            cache_write_by_ttl: ttl,
        })
    }
}

/// The response/assistant-message reads of `_api_response_payload_for_hook` (`:150-158`), injected.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseFacts {
    pub model: Option<String>,
    pub upstream_provider: Option<String>,
    pub finish_reason: Option<String>,
    pub role: String,
    pub content: Value,
    pub tool_calls: JsonInput,
}

impl ResponseFacts {
    fn from_value(node: &Value) -> Option<Self> {
        let optional = |key: &str| node.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            model: optional("model"),
            upstream_provider: optional("upstream_provider"),
            finish_reason: optional("finish_reason"),
            role: optional("role").unwrap_or_else(|| "assistant".to_string()),
            content: node.get("content").cloned().unwrap_or(Value::Null),
            tool_calls: node
                .get("tool_calls")
                .and_then(JsonInput::from_value)
                .unwrap_or(JsonInput::Array(Vec::new())),
        })
    }
}

/// Every read of the error-hook gate and its kwargs (`:163-198`), injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorHookFacts {
    pub lookup_ok: bool,
    pub registered: bool,
    pub is_aux_call: bool,
    pub task_id: String,
    pub turn_id: String,
    pub api_request_id: String,
    /// `self.session_id or ""` (`:181`).
    pub session_id: Option<String>,
    /// `self.platform or ""` (`:182`).
    pub platform: Option<String>,
    pub model: String,
    pub provider: String,
    pub base_url: String,
    pub api_mode: String,
    pub api_call_count: i64,
    pub started_at: f64,
    pub ended_at: f64,
    pub status_code: Option<i64>,
    pub retry_count: Option<i64>,
    pub max_retries: Option<i64>,
    pub retryable: Option<bool>,
    pub reason: Option<String>,
    pub error_type: String,
    pub error_message: String,
}

impl ErrorHookFacts {
    fn from_value(node: &Value) -> Option<Self> {
        let text = |key: &str| {
            node.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let optional = |key: &str| node.get(key).and_then(Value::as_str).map(str::to_string);
        let flag = |key: &str| node.get(key).and_then(Value::as_bool).unwrap_or(false);
        let number = |key: &str| node.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        Some(Self {
            lookup_ok: node
                .get("lookup_ok")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            registered: flag("registered"),
            is_aux_call: flag("is_aux_call"),
            task_id: text("task_id"),
            turn_id: text("turn_id"),
            api_request_id: text("api_request_id"),
            session_id: optional("session_id"),
            platform: optional("platform"),
            model: text("model"),
            provider: text("provider"),
            base_url: text("base_url"),
            api_mode: text("api_mode"),
            api_call_count: node
                .get("api_call_count")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            started_at: number("started_at"),
            ended_at: number("ended_at"),
            status_code: node.get("status_code").and_then(Value::as_i64),
            retry_count: node.get("retry_count").and_then(Value::as_i64),
            max_retries: node.get("max_retries").and_then(Value::as_i64),
            retryable: node.get("retryable").and_then(Value::as_bool),
            reason: optional("reason"),
            error_type: text("error_type"),
            error_message: text("error_message"),
        })
    }
}

/// All reads made by the hook decision layer, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct HookFacts {
    /// `os.getenv("HERMES_PLUGIN_PAYLOAD_MAX_CHARS", "50000")` (`:53`), injected as raw text.
    pub raw_limit: String,
    /// Key passed to `_is_sensitive_hook_key` (`:60`).
    pub key: String,
    /// Value passed to `_hook_jsonable` / `_sanitize_hook_payload`.
    pub jsonable: JsonInput,
    /// Explicit coercion caps (generator-only, default `8 / 8000 / 200`).
    pub max_depth: usize,
    pub max_string: usize,
    pub max_sequence: usize,
    /// Canonical usage buckets for the `post_api_request` envelope.
    pub usage: Option<UsageSummaryFacts>,
    /// `api_kwargs` as ordered pairs; values are already JSON-safe.
    pub api_kwargs: Vec<(String, Value)>,
    /// Response / assistant-message reads for the `post_api_request` payload.
    pub response: Option<ResponseFacts>,
    /// Gate + kwargs for the `api_request_error` event.
    pub hook: Option<ErrorHookFacts>,
}

impl HookFacts {
    /// Parse one recorded fixture case's `facts` object; malformed fields fall back to defaults.
    pub fn from_value(node: &Value) -> Option<Self> {
        let text = |key: &str| {
            node.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let usize_field = |key: &str, default: usize| {
            node.get(key)
                .and_then(Value::as_u64)
                .and_then(|number| usize::try_from(number).ok())
                .unwrap_or(default)
        };
        Some(Self {
            raw_limit: node
                .get("raw_limit")
                .and_then(Value::as_str)
                .unwrap_or("50000")
                .to_string(),
            key: text("key"),
            jsonable: node
                .get("jsonable")
                .and_then(JsonInput::from_value)
                .unwrap_or(JsonInput::Null),
            max_depth: usize_field("max_depth", 8),
            max_string: usize_field("max_string", 8_000),
            max_sequence: usize_field("max_sequence", 200),
            usage: node.get("usage").and_then(UsageSummaryFacts::from_value),
            api_kwargs: json_pairs(node, "api_kwargs"),
            response: node.get("response").and_then(ResponseFacts::from_value),
            hook: node.get("hook").and_then(ErrorHookFacts::from_value),
        })
    }

    /// The injected `_hook_payload_max_chars()` answer for this case.
    pub fn payload_max_chars(&self) -> i64 {
        clamp_payload_limit(&self.raw_limit)
    }
}

fn json_pairs(node: &Value, key: &str) -> Vec<(String, Value)> {
    node.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|pair| {
                    let pair = pair.as_array()?;
                    let name = pair.first()?.as_str()?.to_string();
                    let item = pair.get(1)?.clone();
                    Some((name, item))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The real `_hook_payload_max_chars` clamp (`:51-57`) with the env read injected. Python's
/// `int()` accepts surrounding whitespace and a leading `+`; non-numeric text falls back to
/// `50000`. Underscore-separated digits and arbitrary-precision integers are out of scope.
pub fn clamp_payload_limit(raw: &str) -> i64 {
    match raw.trim().parse::<i64>() {
        Ok(parsed) => parsed.max(MIN_PAYLOAD_MAX),
        Err(_) => DEFAULT_PAYLOAD_MAX,
    }
}

/// The real `_is_sensitive_hook_key` (`:59-64`). A non-string key is impossible in this Rust API
/// because every dict key is already a `String` at injection time.
pub fn is_sensitive_hook_key(key: &str) -> bool {
    let lowered = key.to_lowercase().replace('-', "_");
    SENSITIVE_HOOK_KEYS.contains(&lowered.as_str()) || lowered.ends_with("_api_key")
}

fn truncate_string(value: &str, max_string: usize) -> String {
    let length = value.chars().count();
    if length > max_string {
        let head: String = value.chars().take(max_string).collect();
        format!("{head}...[truncated {} chars]", length - max_string)
    } else {
        value.to_string()
    }
}

/// The real `_hook_jsonable` (`:66-115`), including its branch order: the depth guard runs before
/// every type check, conversion products recurse at `depth + 1`, and dict/sequence caps append an
/// explicit `_truncated_items` marker instead of dropping silently.
pub fn hook_jsonable(
    input: &JsonInput,
    depth: usize,
    max_depth: usize,
    max_string: usize,
    max_sequence: usize,
) -> Value {
    if depth > max_depth {
        return Value::String(format!("<{} depth limit>", input.type_name()));
    }
    match input {
        JsonInput::Null => Value::Null,
        JsonInput::Bool(flag) => Value::Bool(*flag),
        JsonInput::Number(number) => number.clone(),
        JsonInput::Str(text) => Value::String(truncate_string(text, max_string)),
        JsonInput::Bytes(length) => Value::String(format!("<{length} bytes>")),
        JsonInput::Object(items) => {
            let mut out = Map::new();
            for (index, (key, item)) in items.iter().enumerate() {
                if index >= max_sequence {
                    out.insert(
                        "_truncated_items".to_string(),
                        Value::from((items.len() - max_sequence) as u64),
                    );
                    break;
                }
                let value = if is_sensitive_hook_key(key) {
                    Value::String("<redacted>".to_string())
                } else {
                    hook_jsonable(item, depth + 1, max_depth, max_string, max_sequence)
                };
                out.insert(key.clone(), value);
            }
            Value::Object(out)
        }
        JsonInput::Array(items) => {
            let mut out: Vec<Value> = items
                .iter()
                .take(max_sequence)
                .map(|item| hook_jsonable(item, depth + 1, max_depth, max_string, max_sequence))
                .collect();
            if items.len() > max_sequence {
                let mut marker = Map::new();
                marker.insert(
                    "_truncated_items".to_string(),
                    Value::from((items.len() - max_sequence) as u64),
                );
                out.push(Value::Object(marker));
            }
            Value::Array(out)
        }
        JsonInput::Converted { value, .. } => {
            hook_jsonable(value, depth + 1, max_depth, max_string, max_sequence)
        }
        JsonInput::Instance { fields, .. } => {
            let mut converted = Vec::new();
            for (key, item) in fields {
                if !key.starts_with('_') {
                    converted.push((key.clone(), item.clone()));
                }
            }
            hook_jsonable(
                &JsonInput::Object(converted),
                depth + 1,
                max_depth,
                max_string,
                max_sequence,
            )
        }
        JsonInput::Unknown { repr, .. } => Value::String(truncate_string(repr, max_string)),
    }
}

fn dump_string(value: &str, out: &mut String) {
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
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn dump_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                out.push_str(&integer.to_string());
            } else if let Some(unsigned) = number.as_u64() {
                out.push_str(&unsigned.to_string());
            } else if let Some(float) = number.as_f64() {
                let mut text = float.to_string();
                if !text.contains('.') && !text.contains('e') && !text.contains('E') {
                    text.push_str(".0");
                }
                out.push_str(&text);
            }
        }
        Value::String(text) => dump_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_value(item, out);
            }
            out.push(']');
        }
        Value::Object(entries) => {
            // Fixture objects keep keys in sorted order, so Python's insertion-order dump and this
            // sorted dump agree. See the PARTIAL note in the module docs.
            let mut sorted: Vec<_> = entries.iter().collect();
            sorted.sort_by_key(|(left, _)| *left);
            out.push('{');
            for (index, (key, item)) in sorted.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_string(key, out);
                out.push_str(": ");
                dump_value(item, out);
            }
            out.push('}');
        }
    }
}

/// The `json.dumps(payload, ensure_ascii=False, default=str)` subset used by the size cap (`:125`),
/// with Python's default `", "` / `": "` separators.
pub fn py_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    dump_value(value, &mut out);
    out
}

/// The real `_sanitize_hook_payload` (`:117-132`): two cap passes, then the truncated preview.
pub fn sanitize_payload(input: &JsonInput, limit: i64) -> Value {
    let limit = usize::try_from(limit).unwrap_or(0);
    let mut encoded = String::new();
    for (max_string, max_sequence) in [(8_000usize, 200usize), (1_000usize, 50usize)] {
        let payload = hook_jsonable(input, 0, 8, max_string, max_sequence);
        encoded = py_json_dumps(&payload);
        if encoded.chars().count() <= limit {
            return payload;
        }
    }
    let preview: String = encoded.chars().take(limit).collect();
    let mut out = Map::new();
    out.insert("_truncated".to_string(), Value::Bool(true));
    out.insert(
        "original_type".to_string(),
        Value::String(input.type_name().to_string()),
    );
    out.insert("preview".to_string(), Value::String(preview));
    Value::Object(out)
}

fn optional_string(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map(|text| Value::String(text.clone()))
        .unwrap_or(Value::Null)
}

fn optional_number(value: Option<i64>) -> Value {
    value.map(Value::from).unwrap_or(Value::Null)
}

/// The real `_api_request_payload_for_hook` (`:134-140`) plus its sanitizer.
pub fn request_payload(api_kwargs: &[(String, Value)], limit: i64) -> Value {
    let body = api_kwargs
        .iter()
        .filter(|(key, _)| key != "timeout" && key != "http_client")
        .map(|(key, item)| (key.clone(), JsonInput::from_plain(item)))
        .collect();
    let payload = JsonInput::Object(vec![
        ("method".to_string(), JsonInput::Str("POST".to_string())),
        ("body".to_string(), JsonInput::Object(body)),
    ]);
    sanitize_payload(&payload, limit)
}

/// The real `_usage_summary_for_api_request_hook` (`:35-49`) envelope over injected buckets.
pub fn usage_summary(usage: Option<&UsageSummaryFacts>) -> Value {
    let Some(usage) = usage else {
        return Value::Null;
    };
    let mut out = Map::new();
    out.insert("input_tokens".to_string(), Value::from(usage.input_tokens));
    out.insert(
        "output_tokens".to_string(),
        Value::from(usage.output_tokens),
    );
    out.insert(
        "cache_read_tokens".to_string(),
        Value::from(usage.cache_read_tokens),
    );
    out.insert(
        "cache_write_tokens".to_string(),
        Value::from(usage.cache_write_tokens),
    );
    out.insert(
        "reasoning_tokens".to_string(),
        Value::from(usage.reasoning_tokens),
    );
    out.insert(
        "request_count".to_string(),
        Value::from(usage.request_count),
    );
    out.insert(
        "cache_write_by_ttl".to_string(),
        Value::Array(
            usage
                .cache_write_by_ttl
                .iter()
                .map(|(tier, count)| {
                    Value::Array(vec![Value::String(tier.clone()), Value::from(*count)])
                })
                .collect(),
        ),
    );
    let prompt_tokens = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
    out.insert("prompt_tokens".to_string(), Value::from(prompt_tokens));
    out.insert(
        "total_tokens".to_string(),
        Value::from(prompt_tokens + usage.output_tokens),
    );
    Value::Object(out)
}

/// The real `_api_response_payload_for_hook` (`:142-161`) envelope plus its sanitizer.
pub fn response_payload(
    response: &ResponseFacts,
    usage: Option<&UsageSummaryFacts>,
    limit: i64,
) -> Value {
    let tool_calls = match &response.tool_calls {
        JsonInput::Null => JsonInput::Array(Vec::new()),
        JsonInput::Array(items) if items.is_empty() => JsonInput::Array(Vec::new()),
        other => other.clone(),
    };
    let assistant = JsonInput::Object(vec![
        ("role".to_string(), JsonInput::Str(response.role.clone())),
        (
            "content".to_string(),
            JsonInput::from_plain(&response.content),
        ),
        ("tool_calls".to_string(), tool_calls),
    ]);
    let payload = JsonInput::Object(vec![
        (
            "model".to_string(),
            JsonInput::from_plain(&optional_string(&response.model)),
        ),
        (
            "upstream_provider".to_string(),
            JsonInput::from_plain(&optional_string(&response.upstream_provider)),
        ),
        (
            "finish_reason".to_string(),
            JsonInput::from_plain(&optional_string(&response.finish_reason)),
        ),
        ("assistant_message".to_string(), assistant),
        (
            "usage".to_string(),
            JsonInput::from_plain(&usage_summary(usage)),
        ),
    ]);
    sanitize_payload(&payload, limit)
}

/// The pure gate + kwargs of `_invoke_api_request_error_hook` (`:163-198`). The aux gate is the
/// `agent/AGENTS.md` § Auxiliary invariant; no hook is dispatched and no clock is read here.
pub fn error_hook_verdict(facts: &HookFacts) -> HookVerdict {
    let Some(hook) = &facts.hook else {
        return HookVerdict::Skip {
            reason: HookSkipReason::NoSubscriber,
        };
    };
    if !hook.lookup_ok {
        return HookVerdict::Skip {
            reason: HookSkipReason::LookupFailed,
        };
    }
    if hook.is_aux_call {
        return HookVerdict::Skip {
            reason: HookSkipReason::AuxCall,
        };
    }
    if !hook.registered {
        return HookVerdict::Skip {
            reason: HookSkipReason::NoSubscriber,
        };
    }

    let mut error = Map::new();
    error.insert("type".to_string(), Value::String(hook.error_type.clone()));
    error.insert(
        "message".to_string(),
        Value::String(hook.error_message.clone()),
    );

    let duration = hook.ended_at - hook.started_at;
    let mut payload = Map::new();
    payload.insert("task_id".to_string(), Value::String(hook.task_id.clone()));
    payload.insert("turn_id".to_string(), Value::String(hook.turn_id.clone()));
    payload.insert(
        "api_request_id".to_string(),
        Value::String(hook.api_request_id.clone()),
    );
    payload.insert(
        "session_id".to_string(),
        Value::String(hook.session_id.clone().unwrap_or_default()),
    );
    payload.insert(
        "platform".to_string(),
        Value::String(hook.platform.clone().unwrap_or_default()),
    );
    payload.insert("model".to_string(), Value::String(hook.model.clone()));
    payload.insert("provider".to_string(), Value::String(hook.provider.clone()));
    payload.insert("base_url".to_string(), Value::String(hook.base_url.clone()));
    payload.insert("api_mode".to_string(), Value::String(hook.api_mode.clone()));
    payload.insert(
        "api_call_count".to_string(),
        Value::from(hook.api_call_count),
    );
    payload.insert(
        "api_duration".to_string(),
        serde_json::Number::from_f64(duration)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    payload.insert(
        "started_at".to_string(),
        serde_json::Number::from_f64(hook.started_at)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    payload.insert(
        "ended_at".to_string(),
        serde_json::Number::from_f64(hook.ended_at)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    payload.insert("status_code".to_string(), optional_number(hook.status_code));
    payload.insert("retry_count".to_string(), optional_number(hook.retry_count));
    payload.insert("max_retries".to_string(), optional_number(hook.max_retries));
    payload.insert(
        "retryable".to_string(),
        hook.retryable.map(Value::Bool).unwrap_or(Value::Null),
    );
    payload.insert("reason".to_string(), optional_string(&hook.reason));
    payload.insert("error".to_string(), Value::Object(error));
    payload.insert(
        "request".to_string(),
        request_payload(&facts.api_kwargs, facts.payload_max_chars()),
    );

    HookVerdict::Invoke {
        event: "api_request_error".to_string(),
        payload: Value::Object(payload),
    }
}
