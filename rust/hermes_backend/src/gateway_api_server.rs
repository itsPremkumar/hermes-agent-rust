// F3-API: pure decision core for the OPENAI-COMPATIBLE API SERVER.
//
// Rust port of the deterministic decisions pinned in
// `migration/fixtures/gateway_api_server.json` (generator:
// `migration/gen_gateway_api_server_fixtures.py`, which reads the real Python
// sources through `ast` and mirrors them). Sources:
// `gateway/platforms/api_server.py` (static route table + /p/<profile> mirrors,
// auth gate, profile-prefix resolution, request validation, usage payloads,
// model-route parsing/conflict, provider::model split, session ids),
// `gateway/platforms/api_server_openai_routes.py` (finish_reason, response
// status, chat/responses parsing, SSE-vs-JSON selection, tool round trip),
// `gateway/platforms/api_server_profile_prefix.py` (prefix ladder + 404 body),
// `gateway/relay/ws_transport.py` (profile stamped on inbound frames) and
// `gateway/AGENTS.md` (profile-scope invariants).
//
// Purity contract: no env, filesystem, clock, config, catalog, store, socket,
// network, thread or secret read. Every observation arrives through
// `ApiServerFacts`; credentials are opaque presence/match facts and no verdict
// field carries a key, token or API key value. Determinism: the route table is
// a fixed const, cases are evaluated in injected order, tool items keep event
// order, dedup is by call id, and the vocabularies are source-pinned.
//
// Reuse, not duplication: the provider SSE/error codecs, usage normalization,
// Relay operation names and model-id normalization live in `hermes_providers`
// (`sse`, `usage_ledger`, `relay`, `profile_helpers`, `endpoint_resolve`). The
// generator's freshness asserts read those codecs but their behavior stays
// host-side; this module only decides which wire shape to emit.
//
// PARTIAL - what stays Python-owned: aiohttp serving/middleware, the real
// Bearer comparison, idempotency caches, stores, uuid/time ids, agent turns,
// provider codecs and the per-activity profile scope. Those produce the
// injected facts; this module only decides.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// Source-pinned defaults and vocabularies (see the generator's ast asserts).
pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: i64 = 8642;
pub const MAX_REQUEST_BYTES: i64 = 10_000_000;
pub const CHAT_COMPLETIONS_SSE_KEEPALIVE_SECONDS: f64 = 10.0;
pub const MAX_NORMALIZED_TEXT_LENGTH: usize = 65_536;
pub const MAX_CONTENT_LIST_SIZE: usize = 1_000;
pub const TRUE_BOOL_STRINGS: [&str; 4] = ["1", "true", "yes", "on"];
pub const FALSE_BOOL_STRINGS: [&str; 4] = ["0", "false", "no", "off"];
pub const TEXT_PART_TYPES: [&str; 3] = ["text", "input_text", "output_text"];
pub const IMAGE_PART_TYPES: [&str; 2] = ["image_url", "input_image"];
pub const FILE_PART_TYPES: [&str; 2] = ["file", "input_file"];
pub const USAGE_TOKEN_KEYS: [&str; 3] = ["input_tokens", "output_tokens", "total_tokens"];
pub const DEFAULT_PROFILE_HANDLE: &str = "hermes";
pub const UNKNOWN_PROFILE_ERROR: &str = "Unknown or unconfigured profile";
pub const UNKNOWN_PROFILE_CODE: &str = "profile_unknown";
pub const RELAY_UNAUTHORIZED_CLOSE_CODE: i64 = 4401;
pub const RESPONSES_FINGERPRINT_KEYS: [&str; 9] = [
    "input",
    "instructions",
    "previous_response_id",
    "conversation",
    "conversation_history",
    "model",
    "provider",
    "model_options",
    "tools",
];
pub const CHAT_FINGERPRINT_KEYS: [&str; 8] = [
    "model",
    "provider",
    "model_options",
    "messages",
    "tools",
    "tool_choice",
    "stream",
    "hermes_notification_category",
];

// The static (method, path, handler-name) rows of `_http_route_table`. The
// `/p/<profile>/` mirrors are registered mechanically from these rows and are
// resolved by stripping the prefix in `resolve_route`, never by a second table.
pub const ROUTES: [(&str, &str, &str); 31] = [
    ("GET", "/health", "health"),
    ("GET", "/health/detailed", "health_detailed"),
    ("GET", "/v1/health", "health"),
    ("GET", "/v1/models", "models"),
    ("GET", "/api/model/options", "model_options"),
    ("GET", "/v1/capabilities", "capabilities"),
    ("GET", "/v1/skills", "skills"),
    ("GET", "/v1/toolsets", "toolsets"),
    ("GET", "/api/sessions", "list_sessions"),
    ("POST", "/api/sessions", "create_session"),
    ("GET", "/api/sessions/{session_id}", "get_session"),
    ("PATCH", "/api/sessions/{session_id}", "patch_session"),
    ("DELETE", "/api/sessions/{session_id}", "delete_session"),
    (
        "GET",
        "/api/sessions/{session_id}/messages",
        "session_messages",
    ),
    ("POST", "/api/sessions/{session_id}/fork", "fork_session"),
    ("POST", "/api/sessions/{session_id}/chat", "session_chat"),
    (
        "POST",
        "/api/sessions/{session_id}/chat/stream",
        "session_chat_stream",
    ),
    (
        "POST",
        "/api/sessions/{session_id}/model",
        "session_model_lock",
    ),
    ("POST", "/v1/chat/completions", "chat_completions"),
    ("POST", "/v1/responses", "responses"),
    ("GET", "/v1/responses/{response_id}", "get_response"),
    ("DELETE", "/v1/responses/{response_id}", "delete_response"),
    (
        "POST",
        "/api/platforms/{platform}/events",
        "platform_event_callback",
    ),
    ("GET", "/api/jobs", "list_jobs"),
    ("POST", "/api/jobs", "create_job"),
    ("GET", "/api/jobs/{job_id}", "get_job"),
    ("PATCH", "/api/jobs/{job_id}", "update_job"),
    ("DELETE", "/api/jobs/{job_id}", "delete_job"),
    ("POST", "/api/jobs/{job_id}/pause", "pause_job"),
    ("POST", "/api/jobs/{job_id}/resume", "resume_job"),
    ("POST", "/api/jobs/{job_id}/run", "run_job"),
];

// ---------------------------------------------------------------------------
// injected facts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct RequestFacts {
    pub method: String,
    pub path: String,
    pub multiplex_profiles: bool,
    pub served_profiles: Vec<String>,
    pub prefix_matches_home: bool,
    pub default_matches_home: bool,
    pub handle_is_free: bool,
    pub prefix_names_launch: bool,
    pub origin: String,
    pub cors_origins: Vec<String>,
    pub content_length: Value,
    pub response_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct AuthFacts {
    pub expected_key_present: bool,
    pub bearer_match: bool,
    pub platform_verifier_ok: bool,
    pub platform_verifier_code: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ModelRouteFact {
    pub alias: String,
    pub model: String,
    pub provider: String,
    pub api_key: String,
    pub base_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ModelFacts {
    pub body_model: String,
    pub body_provider: String,
    pub virtual_model: String,
    pub allow_bare_model: bool,
    pub model_routes: Vec<ModelRouteFact>,
    pub session_override_present: bool,
    pub session_model: String,
    pub confirmed_runtime_lock: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ChatMessageFact {
    pub role: String,
    pub content: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ChatFacts {
    pub messages: Value,
    pub stream_raw: Value,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ResponsesFacts {
    pub input_raw: Value,
    pub instructions: String,
    pub conversation: String,
    pub previous_response_id: String,
    pub store_raw: Value,
    pub stream_raw: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct UsageFact {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ResultFacts {
    pub is_dict: bool,
    pub completed: bool,
    pub interrupted: bool,
    pub partial: bool,
    pub failed: bool,
    pub error: String,
    pub turn_exit_reason: String,
    pub final_response: String,
    pub presentation_muted: bool,
    pub agent_error_set: bool,
    pub record_found: bool,
    pub usage: UsageFact,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ToolEventFact {
    pub tag: String,
    pub tool_call_id: String,
    pub name: String,
    pub status: String,
    pub text: String,
    pub arguments: Value,
    pub result: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ToolFunctionFact {
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ToolCallFact {
    pub id: String,
    pub function: ToolFunctionFact,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ToolMessageFact {
    pub role: String,
    pub content: Value,
    pub reasoning: Value,
    pub tool_call_id: String,
    pub tool_calls: Vec<ToolCallFact>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ToolFacts {
    pub tool_progress_events: bool,
    pub id_seed: String,
    pub events: Vec<ToolEventFact>,
    pub result_messages: Vec<ToolMessageFact>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ApiServerFacts {
    pub request: RequestFacts,
    pub auth: AuthFacts,
    pub model: ModelFacts,
    pub chat: ChatFacts,
    pub responses: ResponsesFacts,
    pub result: ResultFacts,
    pub tool: ToolFacts,
}

// ---------------------------------------------------------------------------
// typed verdicts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RouteVerdict {
    pub name: String,
    pub tail: String,
    pub profile: String,
    pub profile_decision: String,
    pub method_ok: bool,
    pub path_exists: bool,
    pub auth_surface: String,
    pub cors_allowed: bool,
    pub body_error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ErrorEnvelope {
    pub status: i64,
    pub message: String,
    #[serde(rename = "type")]
    pub error_type: String,
    pub code: String,
    pub param: String,
    pub shape: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AuthVerdict {
    pub gate: String,
    pub status: i64,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModelVerdict {
    pub requested_provider: String,
    pub requested_model: String,
    pub route_name: String,
    pub route_model: String,
    pub route_provider: String,
    pub wire_provider: String,
    pub wire_model: String,
    pub route_source: String,
    pub conflict: String,
    pub split_provider: String,
    pub split_model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ChatVerdict {
    pub error_status: i64,
    pub error_code: String,
    pub error_param: String,
    pub error_message: String,
    pub stream: bool,
    pub transport: String,
    pub system_prompt: String,
    pub user_message: Value,
    pub history: Vec<ChatMessageFact>,
    pub visible_tools: Vec<String>,
    pub namespaced_session: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ResponsesVerdict {
    pub error_status: i64,
    pub error_code: String,
    pub error_message: String,
    pub stream: bool,
    pub transport: String,
    pub store: bool,
    pub input_messages: Vec<ChatMessageFact>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChatUsageVerdict {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ResponsesUsageVerdict {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HermesExtras {
    pub completed: bool,
    pub partial: bool,
    pub failed: bool,
    pub error: String,
    pub error_code: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ResultVerdict {
    pub completed: bool,
    pub partial: bool,
    pub failed: bool,
    pub error: String,
    pub budget_exhausted: bool,
    pub finish_reason: String,
    pub response_status: String,
    pub chat_usage: ChatUsageVerdict,
    pub responses_usage: ResponsesUsageVerdict,
    pub hermes: HermesExtras,
    pub hard_fail: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ToolItem {
    pub kind: String,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    pub output: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DropFact {
    pub event: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ToolsVerdict {
    pub started: Vec<String>,
    pub progress_frames: Vec<String>,
    pub orphans_dropped: i64,
    pub dropped: Vec<DropFact>,
    pub output_items: Vec<ToolItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ApiServerVerdict {
    pub gate: String,
    pub status: i64,
    pub route: RouteVerdict,
    pub error: ErrorEnvelope,
    pub auth: AuthVerdict,
    pub model: ModelVerdict,
    pub chat: ChatVerdict,
    pub responses: ResponsesVerdict,
    pub result: ResultVerdict,
    pub tools: ToolsVerdict,
}

// ---------------------------------------------------------------------------
// pure helpers
// ---------------------------------------------------------------------------

fn coerce_bool(raw: &Value, default: bool) -> bool {
    match raw {
        Value::Bool(value) => *value,
        Value::Null => default,
        Value::String(text) => {
            let normalized = text.trim().to_lowercase();
            if TRUE_BOOL_STRINGS.contains(&normalized.as_str()) {
                true
            } else if FALSE_BOOL_STRINGS.contains(&normalized.as_str()) {
                false
            } else {
                default
            }
        }
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(default),
        _ => default,
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

// Python's `!r` for the error message that echoes an unsupported part type.
fn py_repr(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{}'", text),
        other => py_str(other),
    }
}

fn cap_text(text: &str) -> String {
    if text.chars().count() <= MAX_NORMALIZED_TEXT_LENGTH {
        return text.to_string();
    }
    text.chars().take(MAX_NORMALIZED_TEXT_LENGTH).collect()
}

fn normalize_chat_content(content: &Value, depth: usize) -> String {
    if depth > 10 || content.is_null() {
        return String::new();
    }
    if let Some(text) = content.as_str() {
        return cap_text(text);
    }
    if let Some(items) = content.as_array() {
        let mut parts: Vec<String> = Vec::new();
        let mut total = 0usize;
        for item in items.iter().take(MAX_CONTENT_LIST_SIZE) {
            let mut part = String::new();
            match item {
                Value::String(text) => part = text.clone(),
                Value::Object(map) => {
                    let kind = map
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_lowercase();
                    if TEXT_PART_TYPES.contains(&kind.as_str()) {
                        if let Some(text) = map.get("text") {
                            if !text.is_null() {
                                part = py_str(text);
                            }
                        }
                    }
                }
                Value::Array(_) => part = normalize_chat_content(item, depth + 1),
                _ => {}
            }
            if !part.is_empty() {
                part = cap_text(&part);
                total += part.chars().count();
                parts.push(part);
            }
            if total >= MAX_NORMALIZED_TEXT_LENGTH {
                break;
            }
        }
        return cap_text(&parts.join("\n"));
    }
    cap_text(&py_str(content))
}

// Ok(normalized content) or Err((code, message)); mirrors the ValueError codes.
fn normalize_multimodal_content(content: &Value) -> Result<Value, (String, String)> {
    if content.is_null() {
        return Ok(Value::String(String::new()));
    }
    if let Some(text) = content.as_str() {
        return Ok(Value::String(cap_text(text)));
    }
    let items = match content.as_array() {
        Some(items) => items,
        None => return Ok(Value::String(normalize_chat_content(content, 0))),
    };
    let mut normalized: Vec<Value> = Vec::new();
    for part in items.iter().take(MAX_CONTENT_LIST_SIZE) {
        if let Some(text) = part.as_str() {
            if !text.is_empty() {
                let mut map = Map::new();
                map.insert("type".to_string(), Value::String("text".to_string()));
                map.insert("text".to_string(), Value::String(cap_text(text)));
                normalized.push(Value::Object(map));
            }
            continue;
        }
        let map = match part.as_object() {
            Some(map) => map,
            None => continue,
        };
        let part_type = map
            .get("type")
            .map(py_str)
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if TEXT_PART_TYPES.contains(&part_type.as_str()) {
            if let Some(text) = map.get("text") {
                if !text.is_null() && !py_str(text).is_empty() {
                    let mut out = Map::new();
                    out.insert("type".to_string(), Value::String("text".to_string()));
                    out.insert("text".to_string(), Value::String(cap_text(&py_str(text))));
                    normalized.push(Value::Object(out));
                }
            }
        } else if IMAGE_PART_TYPES.contains(&part_type.as_str()) {
            normalized.push(normalize_image_part(part)?);
        } else if FILE_PART_TYPES.contains(&part_type.as_str()) {
            return Err((
                "unsupported_content_type".to_string(),
                "Inline image inputs are supported, but uploaded files and document inputs are not supported on this endpoint.".to_string(),
            ));
        } else {
            let fallback = Value::Null;
            return Err((
                "unsupported_content_type".to_string(),
                format!(
                    "Unsupported content part type {}. Only text and image_url/input_image parts are supported.",
                    py_repr(map.get("type").unwrap_or(&fallback))
                ),
            ));
        }
    }
    if normalized.is_empty() {
        return Ok(Value::String(String::new()));
    }
    if normalized
        .iter()
        .all(|part| part.get("type").and_then(Value::as_str) == Some("text"))
    {
        let joined = normalized
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(Value::String(joined));
    }
    Ok(Value::Array(normalized))
}

fn normalize_image_part(part: &Value) -> Result<Value, (String, String)> {
    let map = part.as_object().expect("object part");
    let mut detail = map.get("detail").cloned();
    let mut url_value = map.get("image_url").cloned().unwrap_or(Value::Null);
    if let Some(image_ref) = url_value.as_object() {
        let nested_url = image_ref.get("url").cloned().unwrap_or(Value::Null);
        if let Some(found) = image_ref.get("detail") {
            detail = Some(found.clone());
        }
        url_value = nested_url;
    }
    let url = match url_value.as_str() {
        Some(text) if !text.trim().is_empty() => text.trim().to_string(),
        _ => {
            return Err((
                "invalid_image_url".to_string(),
                "Image parts must include a non-empty image URL.".to_string(),
            ));
        }
    };
    let lowered = url.to_lowercase();
    if lowered.starts_with("data:") {
        if !lowered.starts_with("data:image/") || !url.contains(',') {
            return Err((
                "unsupported_content_type".to_string(),
                "Only image data URLs are supported. Non-image data payloads are not supported."
                    .to_string(),
            ));
        }
    } else if !lowered.starts_with("http://") && !lowered.starts_with("https://") {
        return Err((
            "invalid_image_url".to_string(),
            "Image inputs must use http(s) URLs or data:image/... URLs.".to_string(),
        ));
    }
    let mut image_ref = Map::new();
    image_ref.insert("url".to_string(), Value::String(url));
    if let Some(raw_detail) = detail {
        if !raw_detail.is_null() {
            let text = py_str(&raw_detail);
            if text.trim().is_empty() {
                return Err((
                    "invalid_content_part".to_string(),
                    "Image detail must be a non-empty string when provided.".to_string(),
                ));
            }
            image_ref.insert("detail".to_string(), Value::String(text.trim().to_string()));
        }
    }
    let mut image_part = Map::new();
    image_part.insert("type".to_string(), Value::String("image_url".to_string()));
    image_part.insert("image_url".to_string(), Value::Object(image_ref));
    Ok(Value::Object(image_part))
}

fn content_has_visible_payload(content: &Value) -> bool {
    if let Some(text) = content.as_str() {
        return !text.trim().is_empty();
    }
    if let Some(items) = content.as_array() {
        for part in items {
            if let Some(map) = part.as_object() {
                let ptype = map
                    .get("type")
                    .map(py_str)
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                let fallback = Value::String(String::new());
                let text_value = py_str(map.get("text").unwrap_or(&fallback));
                if IMAGE_PART_TYPES.contains(&ptype.as_str())
                    || (TEXT_PART_TYPES.contains(&ptype.as_str()) && !text_value.trim().is_empty())
                {
                    return true;
                }
            }
        }
    }
    false
}

fn envelope(
    status: i64,
    message: &str,
    error_type: &str,
    code: &str,
    param: &str,
    shape: &str,
) -> ErrorEnvelope {
    ErrorEnvelope {
        status,
        message: message.to_string(),
        error_type: error_type.to_string(),
        code: code.to_string(),
        param: param.to_string(),
        shape: shape.to_string(),
    }
}

fn invalid_request(message: &str, param: &str) -> ErrorEnvelope {
    envelope(400, message, "invalid_request_error", "", param, "bare")
}

fn error_response(message: &str, status: i64, code: &str) -> ErrorEnvelope {
    envelope(status, message, "invalid_request_error", code, "", "openai")
}

fn multimodal_error(code: &str, message: &str, param: &str) -> ErrorEnvelope {
    envelope(400, message, "invalid_request_error", code, param, "openai")
}

fn path_matches(path: &str, template: &str) -> bool {
    let left: Vec<&str> = path.split('/').filter(|seg| !seg.is_empty()).collect();
    let right: Vec<&str> = template.split('/').filter(|seg| !seg.is_empty()).collect();
    if left.len() != right.len() {
        return false;
    }
    right.iter().zip(left.iter()).all(|(candidate, actual)| {
        (candidate.starts_with('{') && candidate.ends_with('}')) || candidate == actual
    })
}

fn match_route(method: &str, path: &str) -> (String, bool) {
    let mut exists = false;
    for (row_method, row_path, handler) in ROUTES.iter() {
        if path_matches(path, row_path) {
            exists = true;
            if *row_method == method {
                return ((*handler).to_string(), true);
            }
        }
    }
    (String::new(), exists)
}

fn clean_runtime_id(raw: &str, max_len: usize) -> String {
    if raw.chars().count() > max_len || raw.chars().any(|ch| ch == '\r' || ch == '\n' || ch == '\0')
    {
        return String::new();
    }
    raw.trim().to_string()
}

fn valid_provider_prefix(value: &str) -> bool {
    let len = value.chars().count();
    if !(2..=64).contains(&len) {
        return false;
    }
    value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-')
}

fn split_provider_prefixed_model(raw: &str) -> (String, String) {
    let text = clean_runtime_id(raw, 200);
    if let Some(index) = text.find("::") {
        let provider = &text[..index];
        let remainder = &text[index + 2..];
        if valid_provider_prefix(provider) && !remainder.trim().is_empty() {
            return (provider.to_string(), remainder.trim().to_string());
        }
    }
    (String::new(), text)
}

// ---------------------------------------------------------------------------
// the decisions
// ---------------------------------------------------------------------------

pub fn resolve_route(facts: &ApiServerFacts) -> RouteVerdict {
    let req = &facts.request;
    let raw = req.path.as_str();
    let mut prefix = String::new();
    let mut tail = raw.to_string();
    if raw.starts_with("/p/") {
        let segments: Vec<&str> = raw.split('/').collect();
        if segments.len() >= 3 && !segments[2].is_empty() {
            prefix = segments[2].trim().to_lowercase();
            tail = if segments.len() > 3 {
                format!("/{}", segments[3..].join("/"))
            } else {
                String::new()
            };
        }
    }

    let (profile, profile_decision) = if prefix.is_empty() {
        (String::new(), "default".to_string())
    } else {
        let alias = prefix == DEFAULT_PROFILE_HANDLE;
        if !req.multiplex_profiles {
            let served = req.prefix_matches_home
                || (alias && req.default_matches_home && req.handle_is_free);
            if served {
                (String::new(), "default".to_string())
            } else {
                (String::new(), "rejected".to_string())
            }
        } else if req
            .served_profiles
            .iter()
            .any(|name| name.as_str() == prefix)
        {
            (prefix.clone(), "named".to_string())
        } else if alias
            && req
                .served_profiles
                .iter()
                .any(|name| name.as_str() == "default")
            && req.handle_is_free
        {
            ("default".to_string(), "default".to_string())
        } else {
            (String::new(), "rejected".to_string())
        }
    };

    let (name, path_exists) = match_route(&req.method, &tail);
    let auth_surface = if name == "health" || name == "health_detailed" {
        "public"
    } else if name == "platform_event_callback" {
        "platform_verifier"
    } else {
        "api_key"
    };
    let cors_allowed = req.origin.is_empty()
        || req.cors_origins.iter().any(|item| item == "*")
        || req.cors_origins.iter().any(|item| item == &req.origin);

    let mut body_error = String::new();
    if !req.content_length.is_null() {
        match &req.content_length {
            Value::Bool(_) => body_error = "invalid_content_length".to_string(),
            Value::Number(number) => {
                let length = number.as_i64().unwrap_or(i64::MAX);
                if length > MAX_REQUEST_BYTES {
                    body_error = "too_large".to_string();
                } else if length < 0 {
                    body_error = "invalid_content_length".to_string();
                }
            }
            Value::String(text) => match text.trim().parse::<i64>() {
                Ok(length) if length >= 0 => {
                    if length > MAX_REQUEST_BYTES {
                        body_error = "too_large".to_string();
                    }
                }
                _ => body_error = "invalid_content_length".to_string(),
            },
            _ => body_error = "invalid_content_length".to_string(),
        }
    }

    let method_ok = !name.is_empty();
    RouteVerdict {
        name,
        tail,
        profile,
        profile_decision,
        method_ok,
        path_exists,
        auth_surface: auth_surface.to_string(),
        cors_allowed,
        body_error,
    }
}

pub fn auth_gate(facts: &ApiServerFacts, route: &RouteVerdict) -> AuthVerdict {
    let auth = &facts.auth;
    if route.auth_surface == "platform_verifier" {
        if auth.platform_verifier_ok {
            return AuthVerdict {
                gate: "allowed".to_string(),
                status: 0,
                code: String::new(),
                message: String::new(),
            };
        }
        let code = if auth.platform_verifier_code.trim().is_empty() {
            "invalid_platform_event_authorization".to_string()
        } else {
            auth.platform_verifier_code.trim().to_string()
        };
        return AuthVerdict {
            gate: "refused".to_string(),
            status: 401,
            code,
            message: "Invalid platform event authorization".to_string(),
        };
    }
    if !auth.expected_key_present {
        if route.profile_decision == "named" {
            return AuthVerdict {
                gate: "refused".to_string(),
                status: 401,
                code: "gateway_auth_failed".to_string(),
                message: "Invalid gateway API key (API_SERVER_KEY)".to_string(),
            };
        }
        return AuthVerdict {
            gate: "allowed".to_string(),
            status: 0,
            code: String::new(),
            message: String::new(),
        };
    }
    if auth.bearer_match {
        return AuthVerdict {
            gate: "allowed".to_string(),
            status: 0,
            code: String::new(),
            message: String::new(),
        };
    }
    AuthVerdict {
        gate: "refused".to_string(),
        status: 401,
        code: "gateway_auth_failed".to_string(),
        message: "Invalid gateway API key (API_SERVER_KEY)".to_string(),
    }
}

pub fn translate_model(facts: &ApiServerFacts) -> ModelVerdict {
    let model = &facts.model;
    let body_model = model.body_model.trim();
    let body_provider = model.body_provider.trim();
    let virtual_model_name = model.virtual_model.trim();
    let requested_provider = body_provider.to_string();
    let requested_model = if !body_model.is_empty()
        && body_model != virtual_model_name
        && (!body_provider.is_empty() || model.allow_bare_model)
    {
        body_model.to_string()
    } else {
        String::new()
    };
    let alias_key = if body_model.is_empty() {
        virtual_model_name
    } else {
        body_model
    };
    let route = model
        .model_routes
        .iter()
        .find(|entry| entry.alias.trim() == alias_key);

    let mut conflict = String::new();
    if !requested_provider.is_empty() && route.is_some() && !model.session_override_present {
        if let Some(entry) = route {
            let route_provider = entry.provider.trim();
            let route_alias = if requested_model.is_empty() {
                "requested model".to_string()
            } else {
                requested_model.clone()
            };
            if !route_provider.is_empty() && requested_provider != route_provider {
                conflict = format!(
                    "Model route '{}' is pinned to provider '{}'. Remove 'provider' or use '{}'.",
                    route_alias, route_provider, route_provider
                );
            } else if route_provider.is_empty()
                && (!entry.api_key.trim().is_empty() || !entry.base_url.trim().is_empty())
            {
                conflict = format!(
                    "Model route '{}' pins route credentials/base_url. Do not combine it with an explicit 'provider'.",
                    route_alias
                );
            }
        }
    }

    let (wire_provider, wire_model) =
        if model.confirmed_runtime_lock || model.session_override_present {
            (String::new(), String::new())
        } else if let Some(entry) = route {
            let provider = if entry.provider.trim().is_empty() {
                requested_provider.clone()
            } else {
                entry.provider.trim().to_string()
            };
            (provider, entry.model.trim().to_string())
        } else if !requested_model.is_empty() || !requested_provider.is_empty() {
            (requested_provider.clone(), requested_model.clone())
        } else {
            (String::new(), String::new())
        };
    let wire_model = if !virtual_model_name.is_empty() && wire_model == virtual_model_name {
        String::new()
    } else {
        wire_model
    };

    let route_source = if route.is_some() {
        "model_routes"
    } else if !requested_model.is_empty() || !requested_provider.is_empty() {
        "raw_request"
    } else {
        "global"
    };
    let (split_provider, split_model) = split_provider_prefixed_model(body_model);

    ModelVerdict {
        requested_provider,
        requested_model,
        route_name: if route.is_some() {
            alias_key.to_string()
        } else {
            String::new()
        },
        route_model: route
            .map(|entry| entry.model.trim().to_string())
            .unwrap_or_default(),
        route_provider: route
            .map(|entry| entry.provider.trim().to_string())
            .unwrap_or_default(),
        wire_provider,
        wire_model,
        route_source: route_source.to_string(),
        conflict,
        split_provider,
        split_model,
    }
}

pub fn validate_chat(facts: &ApiServerFacts, route: &RouteVerdict) -> ChatVerdict {
    let chat = &facts.chat;
    let stream = coerce_bool(&chat.stream_raw, false);
    let mut verdict = ChatVerdict {
        error_status: 0,
        error_code: String::new(),
        error_param: String::new(),
        error_message: String::new(),
        stream,
        transport: if stream {
            "sse".to_string()
        } else {
            "json".to_string()
        },
        system_prompt: String::new(),
        user_message: Value::String(String::new()),
        history: Vec::new(),
        visible_tools: chat
            .tools
            .iter()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty() && !name.starts_with('_'))
            .collect(),
        namespaced_session: route.profile_decision == "named"
            && route.profile != "default"
            && !route.profile.is_empty()
            && !facts.request.prefix_names_launch,
    };
    let messages = match chat.messages.as_array() {
        Some(items) if !items.is_empty() => items,
        _ => {
            let err = invalid_request("Missing or invalid 'messages' field", "");
            verdict.error_status = err.status;
            verdict.error_code = err.code;
            verdict.error_param = err.param;
            verdict.error_message = err.message;
            return verdict;
        }
    };

    let mut system_parts: Vec<String> = Vec::new();
    let mut conversation: Vec<ChatMessageFact> = Vec::new();
    for (index, item) in messages.iter().enumerate() {
        let map = match item.as_object() {
            Some(map) => map,
            None => continue,
        };
        let role = map.get("role").map(py_str).unwrap_or_default();
        let content = map.get("content").cloned().unwrap_or(Value::Null);
        if role == "system" {
            system_parts.push(normalize_chat_content(&content, 0));
        } else if role == "user" || role == "assistant" {
            match normalize_multimodal_content(&content) {
                Ok(normalized) => conversation.push(ChatMessageFact {
                    role: role.clone(),
                    content: normalized,
                }),
                Err((code, message_text)) => {
                    let err = multimodal_error(
                        &code,
                        &message_text,
                        &format!("messages[{index}].content"),
                    );
                    verdict.error_status = err.status;
                    verdict.error_code = err.code;
                    verdict.error_param = err.param;
                    verdict.error_message = err.message;
                    return verdict;
                }
            }
        }
    }
    verdict.system_prompt = system_parts.join("\n");
    verdict.user_message = conversation
        .last()
        .map(|message| message.content.clone())
        .unwrap_or_else(|| Value::String(String::new()));
    verdict.history = if conversation.is_empty() {
        Vec::new()
    } else {
        conversation[..conversation.len() - 1].to_vec()
    };
    if !content_has_visible_payload(&verdict.user_message) {
        let err = invalid_request("No user message found in messages", "");
        verdict.error_status = err.status;
        verdict.error_code = err.code;
        verdict.error_param = err.param;
        verdict.error_message = err.message;
    }
    verdict
}

pub fn validate_responses(facts: &ApiServerFacts) -> ResponsesVerdict {
    let responses = &facts.responses;
    let stream = coerce_bool(&responses.stream_raw, false);
    let mut verdict = ResponsesVerdict {
        error_status: 0,
        error_code: String::new(),
        error_message: String::new(),
        stream,
        transport: if stream {
            "sse".to_string()
        } else {
            "json".to_string()
        },
        store: coerce_bool(&responses.store_raw, true),
        input_messages: Vec::new(),
    };
    if responses.input_raw.is_null() {
        let err = error_response("Missing 'input' field", 400, "");
        verdict.error_status = err.status;
        verdict.error_message = err.message;
        return verdict;
    }
    if let Some(text) = responses.input_raw.as_str() {
        verdict.input_messages.push(ChatMessageFact {
            role: "user".to_string(),
            content: Value::String(text.to_string()),
        });
    } else if let Some(items) = responses.input_raw.as_array() {
        for (index, item) in items.iter().enumerate() {
            if let Some(text) = item.as_str() {
                verdict.input_messages.push(ChatMessageFact {
                    role: "user".to_string(),
                    content: Value::String(text.to_string()),
                });
            } else if let Some(map) = item.as_object() {
                if map.get("type").and_then(Value::as_str) == Some("reasoning") {
                    continue;
                }
                let raw_content = map.get("content").cloned().unwrap_or(Value::Null);
                match normalize_multimodal_content(&raw_content) {
                    Ok(content) => {
                        let role = map
                            .get("role")
                            .map(py_str)
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        verdict.input_messages.push(ChatMessageFact {
                            role: if role.is_empty() {
                                "user".to_string()
                            } else {
                                role
                            },
                            content,
                        });
                    }
                    Err((code, message_text)) => {
                        let err = multimodal_error(
                            &code,
                            &message_text,
                            &format!("input[{index}].content"),
                        );
                        verdict.error_status = err.status;
                        verdict.error_code = err.code;
                        verdict.error_message = err.message;
                        return verdict;
                    }
                }
            } else {
                let err = error_response("'input' must be a string or array", 400, "");
                verdict.error_status = err.status;
                verdict.error_message = err.message;
                return verdict;
            }
        }
    } else {
        let err = error_response("'input' must be a string or array", 400, "");
        verdict.error_status = err.status;
        verdict.error_message = err.message;
        return verdict;
    }
    if !responses.conversation.trim().is_empty()
        && !responses.previous_response_id.trim().is_empty()
    {
        let err = error_response(
            "Cannot use both 'conversation' and 'previous_response_id'",
            400,
            "",
        );
        verdict.error_status = err.status;
        verdict.error_message = err.message;
    }
    verdict
}

fn result_flags(result: &ResultFacts) -> (bool, bool, bool, String) {
    if !result.is_dict {
        return (true, false, false, String::new());
    }
    (
        result.completed && !result.interrupted,
        result.partial,
        result.failed,
        result.error.clone(),
    )
}

pub fn finish_reason(
    completed: bool,
    partial: bool,
    failed: bool,
    err_msg: &str,
    agent_error_set: bool,
    budget_exhausted: bool,
) -> String {
    if partial && !err_msg.is_empty() && err_msg.to_lowercase().contains("truncat") {
        return "length".to_string();
    }
    if agent_error_set || failed || (!completed && !err_msg.is_empty()) {
        return "error".to_string();
    }
    if budget_exhausted {
        return "length".to_string();
    }
    if !completed {
        "cancelled".to_string()
    } else {
        "stop".to_string()
    }
}

pub fn project_result(facts: &ApiServerFacts) -> ResultVerdict {
    let result = &facts.result;
    let (completed, partial, failed, err_msg) = result_flags(result);
    let reason = result.turn_exit_reason.trim();
    let budget =
        reason.starts_with("budget_exhausted") || reason.starts_with("max_iterations_reached(");
    let fr = finish_reason(
        completed,
        partial,
        failed,
        &err_msg,
        result.agent_error_set,
        budget,
    );
    let error_code = if budget && fr == "length" {
        "iteration_budget_exhausted"
    } else if fr == "length" {
        "output_truncated"
    } else {
        "agent_error"
    };
    let usage = &result.usage;
    let response_status = if result.is_dict && result.interrupted {
        "cancelled"
    } else if failed || !err_msg.is_empty() {
        "failed"
    } else if !completed {
        "incomplete"
    } else {
        "completed"
    };

    ResultVerdict {
        completed,
        partial,
        failed,
        error: err_msg.clone(),
        budget_exhausted: budget,
        finish_reason: fr.clone(),
        response_status: response_status.to_string(),
        chat_usage: ChatUsageVerdict {
            prompt_tokens: usage.input_tokens,
            completion_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
        },
        responses_usage: ResponsesUsageVerdict {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
        },
        hermes: HermesExtras {
            completed,
            partial,
            failed,
            error: err_msg,
            error_code: error_code.to_string(),
        },
        hard_fail: result.final_response.trim().is_empty() && (failed || partial),
    }
}

pub fn roundtrip_tools(facts: &ApiServerFacts, route: &RouteVerdict) -> ToolsVerdict {
    let tool = &facts.tool;
    let lane = if route.name == "chat_completions" {
        "chat"
    } else {
        "responses"
    };
    let mut pending: Vec<(String, String, Value)> = Vec::new();
    let mut started: Vec<String> = Vec::new();
    let mut progress: Vec<String> = Vec::new();
    let mut dropped: Vec<DropFact> = Vec::new();
    let mut items: Vec<ToolItem> = Vec::new();
    let mut reasoning_parts: Vec<String> = Vec::new();
    let mut counter = 0i64;

    fn close_reasoning(parts: &mut Vec<String>, items: &mut Vec<ToolItem>) {
        if !parts.is_empty() {
            items.push(ToolItem {
                kind: "reasoning".to_string(),
                call_id: String::new(),
                name: String::new(),
                arguments: Value::Null,
                output: Value::String(parts.join("\n")),
            });
            parts.clear();
        }
    }

    for (index, event) in tool.events.iter().enumerate() {
        let tag = event.tag.trim();
        let mut call_id = event.tool_call_id.trim().to_string();
        let name = event.name.trim().to_string();
        if tag == "__tool_started__" {
            close_reasoning(&mut reasoning_parts, &mut items);
            counter += 1;
            if call_id.is_empty() {
                call_id = format!("call_{}_{}", tool.id_seed.trim(), counter);
            }
            if lane == "chat" && name.starts_with('_') {
                dropped.push(DropFact {
                    event: index as i64,
                    reason: "underscore_tool".to_string(),
                });
                continue;
            }
            pending.push((call_id.clone(), name.clone(), event.arguments.clone()));
            started.push(call_id.clone());
            items.push(ToolItem {
                kind: "function_call".to_string(),
                call_id,
                name,
                arguments: event.arguments.clone(),
                output: Value::Null,
            });
        } else if tag == "__tool_completed__" {
            close_reasoning(&mut reasoning_parts, &mut items);
            let found = if call_id.is_empty() {
                None
            } else {
                pending.iter().position(|entry| entry.0 == call_id)
            };
            match found {
                Some(position) => {
                    let entry = pending.remove(position);
                    items.push(ToolItem {
                        kind: "function_call_output".to_string(),
                        call_id,
                        name: entry.1,
                        arguments: entry.2,
                        output: event.result.clone(),
                    });
                }
                None => {
                    dropped.push(DropFact {
                        event: index as i64,
                        reason: "orphan_completion".to_string(),
                    });
                }
            }
        } else if tag == "__tool_progress__" {
            close_reasoning(&mut reasoning_parts, &mut items);
            if lane != "chat" || !tool.tool_progress_events {
                dropped.push(DropFact {
                    event: index as i64,
                    reason: "progress_opted_out".to_string(),
                });
            } else if name.starts_with('_') {
                dropped.push(DropFact {
                    event: index as i64,
                    reason: "underscore_tool".to_string(),
                });
            } else if event.status.trim() == "completed" && !started.iter().any(|id| id == &call_id)
            {
                dropped.push(DropFact {
                    event: index as i64,
                    reason: "unstarted_completion".to_string(),
                });
            } else {
                progress.push(call_id);
            }
        } else if tag == "__reasoning__" {
            let text = event.text.trim();
            if !text.is_empty() {
                reasoning_parts.push(text.to_string());
            }
        } else if tag == "__status__" || tag == "__approval__" {
            continue;
        } else {
            close_reasoning(&mut reasoning_parts, &mut items);
        }
    }
    close_reasoning(&mut reasoning_parts, &mut items);

    for message in tool.result_messages.iter() {
        let role = message.role.as_str();
        if let Some(text) = message.reasoning.as_str() {
            if role == "assistant" && !text.trim().is_empty() {
                items.push(ToolItem {
                    kind: "reasoning".to_string(),
                    call_id: String::new(),
                    name: String::new(),
                    arguments: Value::Null,
                    output: Value::String(text.to_string()),
                });
            }
        }
        if role == "assistant" && !message.tool_calls.is_empty() {
            for call in message.tool_calls.iter() {
                items.push(ToolItem {
                    kind: "function_call".to_string(),
                    call_id: call.id.trim().to_string(),
                    name: call.function.name.trim().to_string(),
                    arguments: call.function.arguments.clone(),
                    output: Value::Null,
                });
            }
        } else if role == "tool" {
            items.push(ToolItem {
                kind: "function_call_output".to_string(),
                call_id: message.tool_call_id.trim().to_string(),
                name: String::new(),
                arguments: Value::Null,
                output: message.content.clone(),
            });
        }
    }
    let final_output = if facts.result.final_response.trim().is_empty() {
        facts.result.error.trim().to_string()
    } else {
        facts.result.final_response.trim().to_string()
    };
    items.push(ToolItem {
        kind: "message".to_string(),
        call_id: String::new(),
        name: String::new(),
        arguments: Value::Null,
        output: Value::String(final_output),
    });

    ToolsVerdict {
        started,
        progress_frames: progress,
        orphans_dropped: dropped
            .iter()
            .filter(|drop| drop.reason == "orphan_completion")
            .count() as i64,
        dropped,
        output_items: items,
    }
}

pub fn decide(facts: &ApiServerFacts) -> ApiServerVerdict {
    let route = resolve_route(facts);
    let auth = auth_gate(facts, &route);
    let model = translate_model(facts);
    let chat = validate_chat(facts, &route);
    let responses = validate_responses(facts);
    let result = project_result(facts);
    let tools = roundtrip_tools(facts, &route);

    let mut err = envelope(0, "", "", "", "", "openai");
    if route.profile_decision == "rejected" {
        let path_lower = facts.request.path.to_lowercase();
        if path_lower.starts_with("/p/hermes/") && !facts.request.handle_is_free {
            err = envelope(
                404,
                "Profile 'hermes' exists on this host but this gateway does not serve it",
                "invalid_request_error",
                "profile_not_served",
                "",
                "openai",
            );
        } else {
            err = envelope(
                404,
                UNKNOWN_PROFILE_ERROR,
                "invalid_request_error",
                UNKNOWN_PROFILE_CODE,
                "",
                "profile_unknown",
            );
        }
    } else if !route.method_ok {
        err = envelope(
            if route.path_exists { 405 } else { 404 },
            "",
            "",
            "",
            "",
            "openai",
        );
    } else if !route.cors_allowed {
        err = envelope(403, "", "", "", "", "openai");
    } else if route.body_error == "too_large" {
        err = error_response("Request body too large.", 413, "body_too_large");
    } else if route.body_error == "invalid_content_length" {
        err = error_response(
            "Invalid Content-Length header.",
            400,
            "invalid_content_length",
        );
    } else if auth.gate == "refused" {
        err = envelope(
            auth.status,
            &auth.message,
            "gateway_auth_error",
            &auth.code,
            "",
            "openai",
        );
    } else if route.name == "chat_completions" {
        if chat.error_status != 0 {
            let shape = if chat.error_code.is_empty() {
                "bare"
            } else {
                "openai"
            };
            err = envelope(
                chat.error_status,
                &chat.error_message,
                "invalid_request_error",
                &chat.error_code,
                &chat.error_param,
                shape,
            );
        } else if !model.conflict.is_empty() {
            err = error_response(&model.conflict, 400, "");
        } else if result.hard_fail {
            let message = if facts.result.presentation_muted {
                String::new()
            } else if result.error.is_empty() {
                "Agent run did not produce a response.".to_string()
            } else {
                result.error.clone()
            };
            err = envelope(
                502,
                &message,
                "server_error",
                "agent_incomplete",
                "",
                "openai",
            );
        }
    } else if route.name == "responses"
        || route.name == "get_response"
        || route.name == "delete_response"
    {
        if responses.error_status != 0 {
            err = envelope(
                responses.error_status,
                &responses.error_message,
                "invalid_request_error",
                &responses.error_code,
                "",
                "openai",
            );
        } else if (route.name == "get_response" || route.name == "delete_response")
            && !facts.result.record_found
        {
            err = error_response(
                &format!("Response not found: {}", facts.request.response_id.trim()),
                404,
                "",
            );
        }
    } else if !model.conflict.is_empty() {
        err = error_response(&model.conflict, 400, "");
    }

    ApiServerVerdict {
        gate: if err.status == 0 {
            "admitted".to_string()
        } else {
            "refused".to_string()
        },
        status: err.status,
        route,
        error: err,
        auth,
        model,
        chat,
        responses,
        result,
        tools,
    }
}
