//! Pure structured-output route / parse decisions for auxiliary requests (F4).
//!
//! Side-effect-free port of the decision layer in
//! `agent/auxiliary_structured_output.py`. Every external read is injected
//! through [`StructuredOutputFacts`]: the provider/base-url/model, the already
//! resolved provider-profile format list, the process-level rejection memo, and
//! the three request dicts the helpers operate on. There is no provider
//! registry import, `_infer_provider_from_url` call, `_REJECTED_ROUTES` write,
//! logging, config, environment, clock, network or LLM call here.
//!
//! # What is ported (with source citations)
//!
//! * [`route_key`] — `_route_key` (`:42-45`): the lowercased `netloc` of
//!   `base_url` when present (a small `urllib.parse.urlparse().netloc`
//!   equivalent), else the stripped/lowercased provider name.
//! * [`response_format_type`] — `_response_format_type` (`:48-53`): the
//!   `extra_body.response_format.type` when that is a dict, falling back to the
//!   top-level `response_format.type`; a null/`None` extra-body field falls
//!   through to the top level exactly as Python's `is None` check does.
//! * [`is_capability_rejection`] — `is_capability_rejection` (`:71-77`):
//!   `"invalid schema"` wins over the ten `_CAPABILITY_REJECTION_MARKERS`.
//! * [`remember_rejection`] — the decision core of
//!   `remember_structured_output_rejection` (`:80-87`): the `(route, model,
//!   type)` triple that *would* be added to `_REJECTED_ROUTES` when the format
//!   type is truthy and the error names the capability. The global memo itself
//!   is injected via `facts.rejected_routes`; nothing is mutated here.
//! * [`without_unsupported_response_format`] — the decision of
//!   `without_unsupported_response_format` (`:90-111`): the resulting
//!   `extra_body`, dropping `response_format` when its type is in the injected
//!   profile list or the injected memo. `_profile_unsupported_formats` (`:56-68`)
//!   is impure (it late-imports the provider registry and, for a `custom` route,
//!   `_infer_provider_from_url`), so its *result* is injected as
//!   `facts.profile_unsupported_formats`; the log line (`:106-110`) is dropped.
//! * [`without_structured_output_format`] — `_without_structured_output_format`
//!   (`:114-127`): a copy of the kwargs without a non-null top-level
//!   `response_format` and without `extra_body.response_format` (dropping
//!   `extra_body` itself when nothing remains); `None` (Python) becomes
//!   `changed == false`.
//! * [`structured_output_verdict`] — the composed crate-facing verdict of all
//!   the above over one injected fact bundle.
//!
//! PARTIAL by design: only the pure decision surface is ported. The provider
//! profile lookup, the `custom`-route URL→provider inference, the process memo
//! write and the logger are outside this crate; their observed values are
//! injected facts. Fixture parity lives in `tests/aux_structured_output_parity.rs`.

use serde::Serialize;
use serde_json::{Map, Value};

/// `_CAPABILITY_REJECTION_MARKERS` (`:35-39`), verbatim and lowercased.
const CAPABILITY_REJECTION_MARKERS: &[&str] = &[
    "unavailable",
    "does not support",
    "doesn't support",
    "not supported",
    "unsupported parameter",
    "unsupported_parameter",
    "unknown parameter",
    "unrecognized request argument",
    "unrecognized parameter",
    "extra inputs are not permitted",
];

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`,
/// `null` are falsy). Used only for the `or ""` coercions in the helpers.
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

/// Python `str(value)` for the scalar shapes the helpers coerce.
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

/// Python `str(value or "")` — falsy values (including `None`) become `""`.
fn py_str_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if py_truthy(value) => py_str(value),
        _ => String::new(),
    }
}

/// Every external fact the decision layer reads. Nothing is derived from
/// process state, the environment, a provider registry or a global memo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StructuredOutputFacts {
    /// Provider name (`Optional[str]`); used only when `base_url` has no `netloc`.
    pub provider: Option<String>,
    /// Base URL whose `netloc` becomes the route key when present.
    pub base_url: Option<String>,
    /// Model id; `remember_rejection` records it in the memo triple.
    pub model: Option<String>,
    /// Auxiliary task name. Accepted for signature parity with
    /// `without_unsupported_response_format`; its log line is intentionally
    /// dropped, so this fact has no effect on the verdict.
    pub task: Option<String>,
    /// Already-stringified rejection text (Python's `str(error or "")`).
    pub error: String,
    /// Injected result of `_profile_unsupported_formats` (`:56-68`).
    pub profile_unsupported_formats: Vec<String>,
    /// Injected `_REJECTED_ROUTES` triples `(route, model, type)`, sorted.
    pub rejected_routes: Vec<[String; 3]>,
    /// The `extra_body` dict passed to `without_unsupported_response_format`.
    pub extra_body: Value,
    /// The `rejected_kwargs` dict passed to `remember_structured_output_rejection`
    /// (and read by `_response_format_type`).
    pub rejected_kwargs: Value,
    /// The `kwargs` dict passed to `_without_structured_output_format`.
    pub kwargs: Value,
}

impl StructuredOutputFacts {
    /// Build the facts from a compact JSON fixture object. Missing or
    /// wrong-typed fields fall back to Python's falsy/empty defaults; no
    /// `unwrap`/`expect` on a production path. Set-derived memo rows are sorted
    /// so the recorded ordering is deterministic.
    pub fn from_value(value: &Value) -> Self {
        let profile_unsupported_formats = value
            .get("profile_unsupported_formats")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut rejected_routes: Vec<[String; 3]> = value
            .get("rejected_routes")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let cells = row.as_array()?;
                        let [route, model, format] = cells.as_slice() else {
                            return None;
                        };
                        Some([
                            route.as_str()?.to_string(),
                            model.as_str()?.to_string(),
                            format.as_str()?.to_string(),
                        ])
                    })
                    .collect()
            })
            .unwrap_or_default();
        rejected_routes.sort();

        Self {
            provider: value
                .get("provider")
                .and_then(Value::as_str)
                .map(str::to_string),
            base_url: value
                .get("base_url")
                .and_then(Value::as_str)
                .map(str::to_string),
            model: value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string),
            task: value
                .get("task")
                .and_then(Value::as_str)
                .map(str::to_string),
            error: value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            profile_unsupported_formats,
            rejected_routes,
            extra_body: value
                .get("extra_body")
                .filter(|entry| entry.is_object())
                .cloned()
                .unwrap_or_else(empty_object),
            rejected_kwargs: value
                .get("rejected_kwargs")
                .filter(|entry| entry.is_object())
                .cloned()
                .unwrap_or_else(empty_object),
            kwargs: value
                .get("kwargs")
                .filter(|entry| entry.is_object())
                .cloned()
                .unwrap_or_else(empty_object),
        }
    }
}

/// Full verdict of one structured-output decision over [`StructuredOutputFacts`].
/// The field names are the fixture's `expected` keys, so `serde_json::to_value`
/// of this struct is directly comparable to the recorded Python outcome.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct StructuredOutputVerdict {
    /// `_route_key(provider, base_url)`.
    pub route_key: String,
    /// `_response_format_type(rejected_kwargs)`.
    pub response_format_type: Option<String>,
    /// `is_capability_rejection(error)`.
    pub capability_rejection: bool,
    /// Triple `remember_structured_output_rejection` would add, or `None`.
    pub remember_triple: Option<[String; 3]>,
    /// Whether `without_unsupported_response_format` removed the field.
    pub drop_response_format: bool,
    /// The `extra_body` returned by `without_unsupported_response_format`.
    pub output: Value,
    /// The kwargs returned by `_without_structured_output_format`; `None` is
    /// Python's `None` (nothing was removed).
    pub stripped_kwargs: Option<Value>,
}

fn is_scheme_prefix(prefix: &str) -> bool {
    let mut chars = prefix.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {
            chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        _ => false,
    }
}

/// The authority of `urllib.parse.urlparse(url).netloc`: only a leading `//`
/// after an optional valid scheme introduces a netloc; it ends at the first
/// `/`, `?` or `#`. No default-port, DNS or credential handling is done —
/// userinfo is kept verbatim, exactly as `urlparse(...).netloc` does.
fn url_netloc(url: &str) -> String {
    let rest = match url.find(':') {
        Some(idx) if is_scheme_prefix(&url[..idx]) => &url[idx + 1..],
        _ => url,
    };
    let Some(authority) = rest.strip_prefix("//") else {
        return String::new();
    };
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    authority[..end].to_string()
}

/// Literal port of `_route_key` (`:42-45`).
pub fn route_key(provider: Option<&str>, base_url: Option<&str>) -> String {
    let netloc = url_netloc(base_url.unwrap_or(""));
    if !netloc.is_empty() {
        return netloc.to_lowercase();
    }
    provider.unwrap_or("").trim().to_lowercase()
}

/// Literal port of `_response_format_type` (`:48-53`). A `None`/null
/// `extra_body.response_format` falls through to the top-level field.
pub fn response_format_type(request_kwargs: &Value) -> Option<String> {
    let mut response_format = request_kwargs
        .get("extra_body")
        .and_then(Value::as_object)
        .and_then(|body| body.get("response_format"))
        .filter(|value| !value.is_null());
    if response_format.is_none() {
        response_format = request_kwargs
            .get("response_format")
            .filter(|value| !value.is_null());
    }
    response_format
        .and_then(Value::as_object)
        .and_then(|format| format.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Literal port of `is_capability_rejection` (`:71-77`).
pub fn is_capability_rejection(error: &str) -> bool {
    let lowered = error.to_lowercase();
    if lowered.contains("invalid schema") {
        return false;
    }
    CAPABILITY_REJECTION_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Decision core of `remember_structured_output_rejection` (`:80-87`): the
/// `(route, model, type)` triple to memoize, or `None` when nothing would be
/// written. The `_REJECTED_ROUTES` set itself is injected, never mutated here.
pub fn remember_rejection(facts: &StructuredOutputFacts) -> Option<[String; 3]> {
    let format_type = response_format_type(&facts.rejected_kwargs)?;
    if format_type.is_empty() || !is_capability_rejection(&facts.error) {
        return None;
    }
    Some([
        route_key(facts.provider.as_deref(), facts.base_url.as_deref()),
        py_str_or_empty(facts.rejected_kwargs.get("model")),
        format_type,
    ])
}

/// Decision of `without_unsupported_response_format` (`:90-111`): the
/// `extra_body` after dropping a known-unsupported `response_format`. The
/// profile list and the rejection memo are injected facts.
pub fn without_unsupported_response_format(facts: &StructuredOutputFacts) -> Value {
    let format_type = facts
        .extra_body
        .get("response_format")
        .and_then(Value::as_object)
        .and_then(|format| format.get("type"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let Some(format) = format_type else {
        return facts.extra_body.clone();
    };
    let route = route_key(facts.provider.as_deref(), facts.base_url.as_deref());
    let model = facts.model.as_deref().unwrap_or("");
    let known_unsupported = facts
        .profile_unsupported_formats
        .iter()
        .any(|item| item == format)
        || facts
            .rejected_routes
            .iter()
            .any(|[r, m, t]| r == &route && m == model && t == format);
    if !known_unsupported {
        return facts.extra_body.clone();
    }
    let mut output = facts.extra_body.clone();
    if let Value::Object(fields) = &mut output {
        fields.remove("response_format");
    }
    output
}

/// Literal port of `_without_structured_output_format` (`:114-127`).
pub fn without_structured_output_format(facts: &StructuredOutputFacts) -> Option<Value> {
    let mut retry = facts.kwargs.clone();
    let mut changed = false;
    if let Value::Object(fields) = &mut retry {
        changed = fields
            .remove("response_format")
            .is_some_and(|value| !value.is_null());
    }
    let mut drop_extra_body = false;
    if let Some(fields) = retry.as_object_mut() {
        if let Some(Value::Object(extra)) = fields.get_mut("extra_body") {
            if extra.remove("response_format").is_some() {
                changed = true;
                drop_extra_body = extra.is_empty();
            }
        }
    }
    if drop_extra_body {
        if let Value::Object(fields) = &mut retry {
            fields.remove("extra_body");
        }
    }
    if changed { Some(retry) } else { None }
}

/// Compose the full structured-output verdict over one injected fact bundle.
pub fn structured_output_verdict(facts: &StructuredOutputFacts) -> StructuredOutputVerdict {
    let output = without_unsupported_response_format(facts);
    StructuredOutputVerdict {
        route_key: route_key(facts.provider.as_deref(), facts.base_url.as_deref()),
        response_format_type: response_format_type(&facts.rejected_kwargs),
        capability_rejection: is_capability_rejection(&facts.error),
        remember_triple: remember_rejection(facts),
        drop_response_format: output != facts.extra_body,
        output,
        stripped_kwargs: without_structured_output_format(facts),
    }
}
