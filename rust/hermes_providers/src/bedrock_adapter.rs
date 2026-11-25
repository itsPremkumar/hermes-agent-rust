//! Pure AWS Bedrock *adapter* decisions over injected facts (F3).
//!
//! Source of truth: `agent/bedrock_adapter.py`. This module ports the genuinely
//! pure decision cores that the already-ported wire codec
//! [`crate::bedrock`] does NOT implement: Mantle/OpenAI model-id and endpoint
//! routing, AWS auth/region/guardrail-config decisions from an injected env and
//! config, tool/prompt-cache capability gates, the cachePoint and
//! redacted-reasoning self-heal strip decisions, exception predicates, and
//! discovery/reasoning helpers.
//!
//! Every input is supplied by the embedder in [`BedrockAdapterFacts`]: no
//! env, config file, clock, filesystem, network, boto3 client, SDK or credential
//! is read here. Impure leaves of the Python helpers are injected as literal
//! booleans/strings (`iam_role_available`, `configured_region`,
//! `client_error_code`, `profile_resolved_model`, `stale_exception_type` /
//! `stale_traceback_modules`). `from_value` applies the SAME defaults as the
//! Python optional arguments (`None` -> null/absent, `""` for strings,
//! `false` for flags, `{}`/`[]` for containers). Set-derived outputs are
//! normalized to sorted order; list-derived ones keep Python order.
//!
//! Byte-parity fixtures live in `migration/fixtures/bedrock_adapter.json`,
//! recorded by `migration/gen_bedrock_adapter_fixtures.py` and replayed by
//! `rust/hermes_providers/tests/bedrock_adapter_parity.rs`.
//!
//! # PARTIAL — honestly not ported
//!
//! * Side-effect-only helpers: boto3 client creation/caching (`_require_boto3`,
//!   `_new_client`, `_cached_client`, `reset_client_cache`,
//!   `invalidate_runtime_client`), SigV4 signing (`BedrockOpenAISigV4Auth`,
//!   `build_bedrock_openai_http_client`), the HTTP-client installation in
//!   `configure_bedrock_openai_client_kwargs` (only its auth decision is a fact),
//!   agent rebinding (`bind_bedrock_runtime`), live discovery/probe
//!   (`discover_bedrock_models`, `probe_bedrock_context_length`,
//!   `_resolve_inference_profile_model_id`), and process-global rejection
//!   bookkeeping (`note_cache_point_rejection`, `reset_cache_point_rejections`).
//!   Their decisions are taken from injected facts; the I/O/state is not faked.
//! * `resolve_bedrock_region` / `bedrock_openai_base_url` take their botocore
//!   fallback via injected facts, never a real `~/.aws` read.
//! * `is_streaming_access_denied_error` covers the injected `ClientError` code
//!   branch and the message branch; real `botocore` exception identity is a fact.
//! * `is_stale_connection_error` receives the exception class name and traceback
//!   frame modules as facts; no real exception object or `walk_tb` is inspected.
//! * `_claude_converse_reasoning` is omitted: it delegates to `_thinking_kwargs`
//!   already ported in [`crate::anthropic_adapter`]; only the independent Nova
//!   reasoning builder is ported here.
//! * The static context-length table (`BEDROCK_CONTEXT_LENGTHS`,
//!   `bedrock_static_context_length`, `get_bedrock_context_length`) stays in the
//!   model-metadata surface (`hermes_providers::model_meta`) and is not
//!   duplicated here.
//! * Python's `str.lower()`/`str.strip()` are Unicode; the matchers here use
//!   Rust's `to_lowercase`/`trim`, identical for every recorded fixture.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// `_BEDROCK_OPENAI_PROFILE_PREFIXES`: geo/global profiles (the India `in`
/// prefix is OpenAI-only and included here).
const OPENAI_PROFILE_PREFIXES: &[&str] = &[
    "global", "us", "eu", "apac", "ap", "au", "jp", "ca", "sa", "me", "af", "in",
];
/// `_BEDROCK_PROFILE_PREFIXES`: the subset that may prefix an Anthropic Claude id.
const ANTHROPIC_PROFILE_PREFIXES: &[&str] = &[
    "global", "us", "eu", "apac", "ap", "au", "jp", "ca", "sa", "me", "af",
];
/// `BEDROCK_OPENAI_RESPONSES_MODEL_IDS`.
const OPENAI_MODEL_IDS: &[&str] = &[
    "openai.gpt-6-astra",
    "openai.gpt-6.1-sol",
    "openai.gpt-6.1-terra",
    "openai.gpt-6-sol",
    "openai.gpt-6-luna",
    "openai.gpt-5.5",
    "openai.gpt-5.6-sol",
    "openai.gpt-5.6-terra",
    "openai.gpt-5.6-luna",
    "openai.gpt-5.4",
];
const NON_TOOL_CALLING_PATTERNS: &[&str] = &[
    "deepseek.r1",
    "deepseek-r1",
    "stability.",
    "cohere.embed",
    "amazon.titan-embed",
];
const CACHE_POINT_PATTERNS: &[&str] = &["anthropic.claude", "amazon.nova"];
/// `_AWS_AUTH_ENV_CHAIN`: first group whose vars are all set names the source.
const AUTH_ENV_CHAIN: &[&[&str]] = &[
    &["AWS_BEARER_TOKEN_BEDROCK"],
    &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"],
    &["AWS_PROFILE"],
    &["AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"],
    &["AWS_WEB_IDENTITY_TOKEN_FILE"],
];
const STALE_LIB_MODULE_PREFIXES: &[&str] = &["urllib3.", "botocore.", "boto3."];
const STALE_EXCEPTION_TYPES: &[&str] = &[
    "ConnectionError",
    "HTTPClientError",
    "ProtocolError",
    "NewConnectionError",
];
const NOVA_EFFORT: &[(&str, &str)] = &[("minimal", "low"), ("low", "low"), ("medium", "medium")];

// --- Total JSON helpers (no panics on malformed input) -----------------------

fn as_object(v: &Value) -> Option<&Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    as_object(v).and_then(|m| m.get(key))
}

fn str_of(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        _ => None,
    }
}

fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// Python `str()` of a JSON value (config/guardrail values may be non-strings).
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Injected env values are read with `env.get(key, "").strip()`.
fn env_text(env: &Value, key: &str) -> String {
    str_of(obj_get(env, key).unwrap_or(&Value::Null))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Every fact the adapter decisions need, supplied by the embedding host.
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockAdapterFacts {
    pub model_id: String,
    pub region: String,
    pub base_url: String,
    pub env: Value,
    pub iam_role_available: bool,
    pub configured_region: Option<String>,
    pub runtime_region: String,
    pub config: Value,
    pub error_text: String,
    pub kwargs: Value,
    pub placement: String,
    pub rejected_placements: Vec<String>,
    pub profile_resolved_model: Option<String>,
    pub is_client_error: bool,
    pub client_error_code: String,
    pub stale_exception_type: String,
    pub stale_traceback_modules: Vec<String>,
    pub openai_model_ids: Vec<String>,
    pub reasoning_config: Value,
    pub max_tokens: Option<i64>,
    pub arn: String,
    pub model_name: String,
    pub provider: String,
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
}

impl Default for BedrockAdapterFacts {
    fn default() -> Self {
        Self {
            model_id: String::new(),
            region: String::new(),
            base_url: String::new(),
            env: json!({}),
            iam_role_available: false,
            configured_region: None,
            runtime_region: String::new(),
            config: json!({}),
            error_text: String::new(),
            kwargs: json!({}),
            placement: String::new(),
            rejected_placements: Vec::new(),
            profile_resolved_model: None,
            is_client_error: false,
            client_error_code: String::new(),
            stale_exception_type: String::new(),
            stale_traceback_modules: Vec::new(),
            openai_model_ids: Vec::new(),
            reasoning_config: json!({}),
            max_tokens: None,
            arn: String::new(),
            model_name: String::new(),
            provider: String::new(),
            input_modalities: Vec::new(),
            output_modalities: Vec::new(),
        }
    }
}

impl BedrockAdapterFacts {
    /// Parse injected facts from a JSON fixture object. Optional strings/numbers
    /// default to `None`, flags to `false`, and object/array facts to empty
    /// containers -- matching the Python helpers' optional-argument defaults.
    /// No production `unwrap`/`expect` on malformed input.
    pub fn from_value(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let object = |key: &str| {
            value
                .get(key)
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}))
        };
        let strings = |key: &str| -> Vec<String> {
            match value.get(key).and_then(Value::as_array) {
                Some(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                None => Vec::new(),
            }
        };
        Self {
            model_id: text("model_id").unwrap_or_default(),
            region: text("region").unwrap_or_default(),
            base_url: text("base_url").unwrap_or_default(),
            env: object("env"),
            iam_role_available: flag("iam_role_available"),
            configured_region: text("configured_region"),
            runtime_region: text("runtime_region").unwrap_or_default(),
            config: object("config"),
            error_text: text("error_text").unwrap_or_default(),
            kwargs: object("kwargs"),
            placement: text("placement").unwrap_or_default(),
            rejected_placements: strings("rejected_placements"),
            profile_resolved_model: text("profile_resolved_model"),
            is_client_error: flag("is_client_error"),
            client_error_code: text("client_error_code").unwrap_or_default(),
            stale_exception_type: text("stale_exception_type").unwrap_or_default(),
            stale_traceback_modules: strings("stale_traceback_modules"),
            openai_model_ids: strings("openai_model_ids"),
            reasoning_config: object("reasoning_config"),
            max_tokens: value.get("max_tokens").and_then(Value::as_i64),
            arn: text("arn").unwrap_or_default(),
            model_name: text("model_name").unwrap_or_default(),
            provider: text("provider").unwrap_or_default(),
            input_modalities: strings("input_modalities"),
            output_modalities: strings("output_modalities"),
        }
    }
}

/// All 32 adapter outputs over one injected fact bundle, used for byte-parity replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BedrockAdapterVerdict {
    pub parsed_openai_model: Value,
    pub is_openai_bedrock_model: bool,
    pub uses_mantle: bool,
    pub merged_openai_model_ids: Vec<String>,
    pub is_anthropic_bedrock_model: bool,
    pub mantle_region: Option<String>,
    pub mantle_path: String,
    pub is_bedrock_openai_base_url: bool,
    pub openai_base_url: String,
    pub runtime_url_region: String,
    pub aws_auth_source: Option<String>,
    pub has_aws_credentials: bool,
    pub bearer_token: String,
    pub resolved_region: String,
    pub guardrail_config: Value,
    pub guardrail_headers: Value,
    pub supports_tool_use: bool,
    pub supports_prompt_cache: bool,
    pub cache_point_allowed: bool,
    pub cache_point_placement: Option<String>,
    pub strip_cache_points_result: Value,
    pub cache_points_stripped: bool,
    pub strip_redacted_result: Value,
    pub redacted_stripped: bool,
    pub cache_point_retry: Option<Value>,
    pub redacted_retry: Option<Value>,
    pub streaming_access_denied: bool,
    pub stale_connection_error: bool,
    pub provider_from_arn: String,
    pub model_entry: Value,
    pub nova_fields: Value,
    pub nova_inference: Value,
}

// --- Mantle / OpenAI model-id and endpoint decisions -------------------------

/// `parse_bedrock_openai_model_id`: `(bare_id, profile_prefix)` or `None`.
pub fn parse_bedrock_openai_model_id(model_id: &str) -> Option<(String, String)> {
    let normalized = model_id.trim().to_lowercase();
    let (bare, prefix) = match normalized.split_once('.') {
        Some((prefix, rest))
            if OPENAI_PROFILE_PREFIXES.contains(&prefix) && rest.starts_with("openai.") =>
        {
            (rest.to_string(), prefix.to_string())
        }
        _ => (normalized, String::new()),
    };
    if OPENAI_MODEL_IDS.contains(&bare.as_str()) {
        Some((bare, prefix))
    } else {
        None
    }
}

/// `merge_bedrock_openai_model_ids`: append Mantle-only models not already seen
/// (case-insensitive membership, preserving input and catalog order).
pub fn merge_openai_model_ids(model_ids: &[String]) -> Vec<String> {
    let mut merged = model_ids.to_vec();
    let seen: HashSet<String> = merged.iter().map(|m| m.to_lowercase()).collect();
    for id in OPENAI_MODEL_IDS {
        if !seen.contains(&id.to_lowercase()) {
            merged.push((*id).to_string());
        }
    }
    merged
}

/// `is_anthropic_bedrock_model`: Claude on Bedrock with an optional geo prefix.
pub fn is_anthropic_bedrock_model(model_id: &str) -> bool {
    let lowered = model_id.to_lowercase();
    let rest = match lowered.split_once('.') {
        Some((prefix, rest)) if ANTHROPIC_PROFILE_PREFIXES.contains(&prefix) => rest,
        _ => lowered.as_str(),
    };
    rest.starts_with("anthropic.claude")
}

/// Minimal `urlparse` projection: lowercased hostname (without port/userinfo)
/// and path (without query/fragment, trailing `/` stripped, lowercased).
struct UrlParts {
    host: String,
    path: String,
}

fn url_parts(base_url: &str) -> UrlParts {
    let trimmed = base_url.trim();
    let rest = match trimmed.find("://") {
        Some(idx) => &trimmed[idx + 3..],
        None => trimmed,
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = match host_port.rsplit_once(':') {
        Some((host, _port)) if !host.contains(']') => host.to_lowercase(),
        _ => host_port.to_lowercase(),
    };
    let path_start = rest.find('/').unwrap_or(rest.len());
    let tail = if path_start < rest.len() {
        &rest[path_start..]
    } else {
        ""
    };
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path = tail[..path_end].trim_end_matches('/').to_lowercase();
    UrlParts { host, path }
}

/// Region captured from a `bedrock-mantle.<region>.api.aws` hostname.
fn mantle_host_region(host: &str) -> Option<String> {
    let region = host
        .strip_prefix("bedrock-mantle.")?
        .strip_suffix(".api.aws")?;
    if !region.is_empty()
        && region
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        Some(region.to_string())
    } else {
        None
    }
}

/// `_mantle_url_parts`: `(region or None, normalized path)`.
pub fn mantle_url_parts(base_url: &str) -> (Option<String>, String) {
    let parts = url_parts(base_url);
    (mantle_host_region(&parts.host), parts.path)
}

/// `bedrock_openai_region_from_base_url`.
pub fn openai_region_from_base_url(base_url: &str) -> Option<String> {
    mantle_url_parts(base_url).0
}

/// `is_bedrock_openai_base_url`: Mantle host with bare / `/openai` / `/openai/v1` path.
pub fn is_bedrock_openai_base_url(base_url: &str) -> bool {
    let (region, path) = mantle_url_parts(base_url);
    region.is_some() && matches!(path.as_str(), "" | "/openai" | "/openai/v1")
}

/// `bedrock_openai_base_url` with the runtime-region fallback injected as a fact.
pub fn openai_base_url(facts: &BedrockAdapterFacts) -> String {
    let explicit = facts.region.trim();
    let resolved = if explicit.is_empty() {
        facts.runtime_region.trim()
    } else {
        explicit
    };
    format!("https://bedrock-mantle.{resolved}.api.aws/openai/v1")
}

/// `bedrock_region_from_runtime_url` (default `us-east-1`).
pub fn runtime_url_region(base_url: &str) -> String {
    const NEEDLE: &str = "bedrock-runtime.";
    if let Some(idx) = base_url.find(NEEDLE) {
        let rest = &base_url[idx + NEEDLE.len()..];
        if let Some(end) = rest.find('.') {
            let region = &rest[..end];
            if !region.is_empty()
                && region
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return region.to_string();
            }
        }
    }
    "us-east-1".to_string()
}

// --- AWS auth / region / guardrail config decisions --------------------------

/// `resolve_aws_auth_env_var` over the injected env; the boto3 chain fallback
/// is the injected `iam_role_available` fact.
pub fn aws_auth_source(facts: &BedrockAdapterFacts) -> Option<String> {
    for group in AUTH_ENV_CHAIN {
        if group
            .iter()
            .all(|key| !env_text(&facts.env, key).is_empty())
        {
            return Some((*group[0]).to_string());
        }
    }
    if facts.iam_role_available {
        Some("iam-role".to_string())
    } else {
        None
    }
}

/// `resolve_bedrock_bearer_token` over the injected env.
pub fn bearer_token(facts: &BedrockAdapterFacts) -> String {
    env_text(&facts.env, "AWS_BEARER_TOKEN_BEDROCK")
}

/// `resolve_bedrock_region` with the botocore configured region injected.
pub fn resolved_region(facts: &BedrockAdapterFacts) -> String {
    let explicit = env_text(&facts.env, "AWS_REGION");
    let explicit = if explicit.is_empty() {
        env_text(&facts.env, "AWS_DEFAULT_REGION")
    } else {
        explicit
    };
    if !explicit.is_empty() {
        explicit
    } else {
        facts
            .configured_region
            .clone()
            .unwrap_or_else(|| "us-east-1".to_string())
    }
}

/// `bedrock_guardrail_config` from the injected config (Converse `guardrailConfig`).
pub fn guardrail_config(config: &Value) -> Value {
    let guardrail = obj_get(
        obj_get(config, "bedrock").unwrap_or(&Value::Null),
        "guardrail",
    )
    .unwrap_or(&Value::Null);
    let identifier = obj_get(guardrail, "guardrail_identifier");
    let version = obj_get(guardrail, "guardrail_version");
    if !identifier.is_some_and(py_truthy) || !version.is_some_and(py_truthy) {
        return Value::Null;
    }
    let mut out = Map::new();
    out.insert(
        "guardrailIdentifier".to_string(),
        identifier.cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "guardrailVersion".to_string(),
        version.cloned().unwrap_or(Value::Null),
    );
    for (src, dst) in [
        ("stream_processing_mode", "streamProcessingMode"),
        ("trace", "trace"),
    ] {
        if let Some(value) = obj_get(guardrail, src).filter(|value| py_truthy(value)) {
            out.insert(dst.to_string(), value.clone());
        }
    }
    Value::Object(out)
}

/// `bedrock_guardrail_headers`: the InvokeModel/Messages-wire header form.
pub fn guardrail_headers(config: &Value) -> Value {
    let gr = guardrail_config(config);
    if gr.is_null() {
        return json!({});
    }
    let mut headers = Map::new();
    headers.insert(
        "X-Amzn-Bedrock-GuardrailIdentifier".to_string(),
        Value::String(py_str(
            obj_get(&gr, "guardrailIdentifier").unwrap_or(&Value::Null),
        )),
    );
    headers.insert(
        "X-Amzn-Bedrock-GuardrailVersion".to_string(),
        Value::String(py_str(
            obj_get(&gr, "guardrailVersion").unwrap_or(&Value::Null),
        )),
    );
    let trace = py_str(obj_get(&gr, "trace").unwrap_or(&Value::Null)).to_lowercase();
    if matches!(trace.as_str(), "enabled" | "enabled_full" | "true") {
        headers.insert("X-Amzn-Bedrock-Trace".to_string(), json!("ENABLED"));
    }
    Value::Object(headers)
}

// --- Capability gates --------------------------------------------------------

/// `_model_supports_tool_use`: false for denylisted models; unknown models OK.
pub fn model_supports_tool_use(model_id: &str) -> bool {
    let lower = model_id.to_lowercase();
    !NON_TOOL_CALLING_PATTERNS.iter().any(|p| lower.contains(p))
}

/// `_model_supports_prompt_cache`: allowlisted families only; an ARN is resolved
/// to its wrapped model via the injected `profile_resolved_model` fact.
pub fn model_supports_prompt_cache(facts: &BedrockAdapterFacts) -> bool {
    let mut model = facts.model_id.clone();
    if model.contains(":application-inference-profile/") {
        model = facts.profile_resolved_model.clone().unwrap_or(model);
    }
    let lower = model.to_lowercase();
    CACHE_POINT_PATTERNS.iter().any(|p| lower.contains(p))
}

/// `cache_point_allowed` against the injected per-model rejection set.
pub fn cache_point_allowed(facts: &BedrockAdapterFacts) -> bool {
    !facts
        .rejected_placements
        .iter()
        .any(|placement| placement == &facts.placement)
}

// --- cachePoint / redacted-reasoning self-heal decisions ---------------------

/// `#/<json pointer>` path captured by the cachePoint rejection regex.
fn pointer_path(msg: &str) -> String {
    let Some(idx) = msg.find("#/") else {
        return String::new();
    };
    let mut out = String::new();
    for c in msg[idx + 2..].chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '[' | ']' | '-') {
            out.push(c);
        } else {
            break;
        }
    }
    out
}

/// `cache_point_rejection_placement`: Converse section named by the error, or
/// None when the error is not a cachePoint refusal (defaults to `tools` when
/// unlocalisable).
pub fn cache_point_placement(msg: &str) -> Option<String> {
    let lowered = msg.to_lowercase();
    if !lowered.contains("cachepoint")
        || !(lowered.contains("not permitted") || lowered.contains("extraneous"))
    {
        return None;
    }
    let path = pointer_path(msg).to_lowercase();
    if path.contains("toolconfig") || path.contains("tools") {
        return Some("tools".to_string());
    }
    for placement in ["system", "messages"] {
        if path.contains(placement) {
            return Some(placement.to_string());
        }
    }
    Some("tools".to_string())
}

/// `_without_cache_points`: blocks minus single-key `cachePoint` entries; None
/// means nothing was removed.
fn without_cache_points(blocks: &Value) -> Option<Value> {
    let items = blocks.as_array()?;
    let cleaned: Vec<Value> = items
        .iter()
        .filter(|block| {
            !as_object(block).is_some_and(|m| m.len() == 1 && m.contains_key("cachePoint"))
        })
        .cloned()
        .collect();
    if cleaned.len() == items.len() {
        None
    } else {
        Some(Value::Array(cleaned))
    }
}

/// `strip_cache_points`: returns the (possibly copied) kwargs and whether a
/// marker was actually removed (Python signals this by object identity).
pub fn strip_cache_points(kwargs: &Value, placement: &str) -> (Value, bool) {
    let Some(source) = as_object(kwargs) else {
        return (kwargs.clone(), false);
    };
    match placement {
        "messages" => {
            let Some(messages) = source.get("messages").and_then(Value::as_array) else {
                return (kwargs.clone(), false);
            };
            let cleaned: Vec<Option<Value>> = messages
                .iter()
                .map(|msg| {
                    let content = as_object(msg)
                        .and_then(|m| m.get("content"))
                        .unwrap_or(&Value::Null);
                    without_cache_points(content)
                })
                .collect();
            if cleaned.iter().all(Option::is_none) {
                return (kwargs.clone(), false);
            }
            let rebuilt: Vec<Value> = messages
                .iter()
                .zip(cleaned.iter())
                .map(|(msg, content)| match content {
                    None => msg.clone(),
                    Some(content) => {
                        let mut m = as_object(msg).cloned().unwrap_or_else(Map::new);
                        m.insert("content".to_string(), content.clone());
                        Value::Object(m)
                    }
                })
                .collect();
            let mut out = source.clone();
            out.insert("messages".to_string(), Value::Array(rebuilt));
            (Value::Object(out), true)
        }
        "system" => {
            let system = source.get("system").unwrap_or(&Value::Null);
            let Some(cleaned) = without_cache_points(system) else {
                return (kwargs.clone(), false);
            };
            let mut out = source.clone();
            out.insert("system".to_string(), cleaned);
            (Value::Object(out), true)
        }
        "tools" => {
            let tool_config = source.get("toolConfig").unwrap_or(&Value::Null);
            let tools = as_object(tool_config)
                .and_then(|m| m.get("tools"))
                .unwrap_or(&Value::Null);
            let Some(cleaned) = without_cache_points(tools) else {
                return (kwargs.clone(), false);
            };
            let mut out = source.clone();
            let mut tc = as_object(tool_config).cloned().unwrap_or_else(Map::new);
            tc.insert("tools".to_string(), cleaned);
            out.insert("toolConfig".to_string(), Value::Object(tc));
            (Value::Object(out), true)
        }
        _ => (kwargs.clone(), false),
    }
}

/// `recover_from_cache_point_rejection`: retry kwargs or None (no retry).
pub fn cache_point_retry(facts: &BedrockAdapterFacts) -> Option<Value> {
    let placement = cache_point_placement(&facts.error_text)?;
    let (retry, changed) = strip_cache_points(&facts.kwargs, &placement);
    if changed { Some(retry) } else { None }
}

/// `_without_redacted_reasoning`: blocks minus `reasoningContent` entries that
/// carry `redactedContent`; pure `reasoningText` blocks are kept.
fn without_redacted_reasoning(blocks: &Value) -> Option<Value> {
    let items = blocks.as_array()?;
    let cleaned: Vec<Value> = items
        .iter()
        .filter(|block| {
            !as_object(block)
                .and_then(|m| m.get("reasoningContent"))
                .and_then(as_object)
                .is_some_and(|rc| rc.contains_key("redactedContent"))
        })
        .cloned()
        .collect();
    if cleaned.len() == items.len() {
        None
    } else {
        Some(Value::Array(cleaned))
    }
}

/// `strip_redacted_reasoning`: retry kwargs and whether anything was stripped;
/// messages left with empty content are dropped.
pub fn strip_redacted_reasoning(kwargs: &Value) -> (Value, bool) {
    let Some(messages) = as_object(kwargs)
        .and_then(|m| m.get("messages"))
        .and_then(Value::as_array)
        .cloned()
    else {
        return (kwargs.clone(), false);
    };
    let cleaned: Vec<Option<Value>> = messages
        .iter()
        .map(|msg| {
            let content = as_object(msg)
                .and_then(|m| m.get("content"))
                .unwrap_or(&Value::Null);
            without_redacted_reasoning(content)
        })
        .collect();
    if cleaned.iter().all(Option::is_none) {
        return (kwargs.clone(), false);
    }
    let mut rebuilt = Vec::new();
    for (msg, content) in messages.iter().zip(cleaned.iter()) {
        match content {
            None => rebuilt.push(msg.clone()),
            Some(content) => {
                if content.as_array().is_some_and(Vec::is_empty) {
                    continue;
                }
                let mut m = as_object(msg).cloned().unwrap_or_else(Map::new);
                m.insert("content".to_string(), content.clone());
                rebuilt.push(Value::Object(m));
            }
        }
    }
    let mut out = as_object(kwargs).cloned().unwrap_or_else(Map::new);
    out.insert("messages".to_string(), Value::Array(rebuilt));
    (Value::Object(out), true)
}

/// `ValidationException.*(?:redacted|encrypt)` with IGNORECASE | DOTALL.
fn is_redacted_rejection(msg: &str) -> bool {
    const PREFIX: &str = "validationexception";
    let lowered = msg.to_lowercase();
    match lowered.find(PREFIX) {
        Some(idx) => {
            let rest = &lowered[idx + PREFIX.len()..];
            rest.contains("redacted") || rest.contains("encrypt")
        }
        None => false,
    }
}

/// `recover_from_redacted_reasoning_rejection`: retry kwargs or None.
pub fn redacted_retry(facts: &BedrockAdapterFacts) -> Option<Value> {
    if !is_redacted_rejection(&facts.error_text) {
        return None;
    }
    let (retry, changed) = strip_redacted_reasoning(&facts.kwargs);
    if changed { Some(retry) } else { None }
}

// --- Exception predicates ---------------------------------------------------

/// `is_streaming_access_denied_error` over the injected message/ClientError facts.
pub fn streaming_access_denied(facts: &BedrockAdapterFacts) -> bool {
    let lower = facts.error_text.to_lowercase();
    if !lower.contains("invokemodelwithresponsestream") {
        return false;
    }
    if facts.is_client_error {
        return matches!(
            facts.client_error_code.as_str(),
            "AccessDeniedException" | "UnauthorizedException"
        );
    }
    lower.contains("not authorized") || lower.contains("accessdenied")
}

/// `is_stale_connection_error` over the injected exception class/traceback facts.
pub fn stale_connection_error(facts: &BedrockAdapterFacts) -> bool {
    if STALE_EXCEPTION_TYPES.contains(&facts.stale_exception_type.as_str()) {
        return true;
    }
    facts.stale_exception_type == "AssertionError"
        && facts.stale_traceback_modules.iter().any(|module| {
            STALE_LIB_MODULE_PREFIXES
                .iter()
                .any(|prefix| module.starts_with(prefix))
        })
}

// --- Discovery / reasoning helpers ------------------------------------------

/// `_extract_provider_from_arn`: the vendor segment after `foundation-model/`.
pub fn provider_from_arn(arn: &str) -> String {
    const NEEDLE: &str = "foundation-model/";
    match arn.find(NEEDLE) {
        Some(idx) => {
            let rest = &arn[idx + NEEDLE.len()..];
            let end = rest.find('.').unwrap_or(rest.len());
            rest[..end].to_string()
        }
        None => String::new(),
    }
}

/// `_model_entry`: the normalized discovery row.
pub fn model_entry(facts: &BedrockAdapterFacts) -> Value {
    let name = if facts.model_name.trim().is_empty() {
        facts.model_id.clone()
    } else {
        facts.model_name.trim().to_string()
    };
    json!({
        "id": facts.model_id,
        "name": name,
        "provider": facts.provider,
        "input_modalities": facts.input_modalities,
        "output_modalities": facts.output_modalities,
        "streaming": true,
    })
}

/// `_nova_converse_reasoning`: `additionalModelRequestFields` plus inference
/// overrides (Nova 2 `reasoningConfig`). Claude's builder lives in
/// `anthropic_adapter.rs` and is deliberately not duplicated here.
pub fn nova_reasoning(config: &Value, _max_tokens: Option<i64>) -> (Value, Value) {
    if obj_get(config, "enabled") == Some(&Value::Bool(false)) {
        return (json!({}), json!({}));
    }
    let effort_input = str_of(obj_get(config, "effort").unwrap_or(&Value::Null))
        .unwrap_or("medium")
        .to_lowercase();
    let effort = NOVA_EFFORT
        .iter()
        .find(|(key, _)| *key == effort_input)
        .map(|(_, value)| *value)
        .unwrap_or("high");
    let fields = json!({
        "reasoningConfig": {"type": "enabled", "maxReasoningEffort": effort},
    });
    let inference = if effort == "high" {
        json!({"temperature": null, "topP": null, "maxTokens": null})
    } else {
        json!({})
    };
    (fields, inference)
}

/// Evaluate all 32 outputs over one injected fact bundle.
pub fn evaluate(facts: &BedrockAdapterFacts) -> BedrockAdapterVerdict {
    let parsed = parse_bedrock_openai_model_id(&facts.model_id);
    let parsed_wire = match &parsed {
        Some((bare_id, prefix)) => json!({"bare_id": bare_id, "prefix": prefix}),
        None => Value::Null,
    };
    let auth_source = aws_auth_source(facts);
    let (strip_cache, cache_points_stripped) = strip_cache_points(&facts.kwargs, &facts.placement);
    let (strip_redacted, redacted_stripped) = strip_redacted_reasoning(&facts.kwargs);
    let (nova_fields, nova_inference) = nova_reasoning(&facts.reasoning_config, facts.max_tokens);
    let (mantle_region, mantle_path) = mantle_url_parts(&facts.base_url);
    BedrockAdapterVerdict {
        parsed_openai_model: parsed_wire,
        is_openai_bedrock_model: parsed.is_some(),
        uses_mantle: parsed.as_ref().is_some_and(|(_, prefix)| prefix.is_empty()),
        merged_openai_model_ids: merge_openai_model_ids(&facts.openai_model_ids),
        is_anthropic_bedrock_model: is_anthropic_bedrock_model(&facts.model_id),
        mantle_region,
        mantle_path,
        is_bedrock_openai_base_url: is_bedrock_openai_base_url(&facts.base_url),
        openai_base_url: openai_base_url(facts),
        runtime_url_region: runtime_url_region(&facts.base_url),
        aws_auth_source: auth_source.clone(),
        has_aws_credentials: auth_source.is_some(),
        bearer_token: bearer_token(facts),
        resolved_region: resolved_region(facts),
        guardrail_config: guardrail_config(&facts.config),
        guardrail_headers: guardrail_headers(&facts.config),
        supports_tool_use: model_supports_tool_use(&facts.model_id),
        supports_prompt_cache: model_supports_prompt_cache(facts),
        cache_point_allowed: cache_point_allowed(facts),
        cache_point_placement: cache_point_placement(&facts.error_text),
        strip_cache_points_result: strip_cache,
        cache_points_stripped,
        strip_redacted_result: strip_redacted,
        redacted_stripped,
        cache_point_retry: cache_point_retry(facts),
        redacted_retry: redacted_retry(facts),
        streaming_access_denied: streaming_access_denied(facts),
        stale_connection_error: stale_connection_error(facts),
        provider_from_arn: provider_from_arn(&facts.arn),
        model_entry: model_entry(facts),
        nova_fields,
        nova_inference,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_value_defaults_match_python() {
        let facts = BedrockAdapterFacts::from_value(&Value::Null);
        assert_eq!(facts, BedrockAdapterFacts::default());
        assert!(facts.env.is_object() && facts.env.as_object().is_some_and(Map::is_empty));
        assert!(facts.config.is_object());
        assert!(facts.kwargs.is_object());
        assert!(facts.reasoning_config.is_object());
        assert!(facts.configured_region.is_none());
        assert!(facts.max_tokens.is_none());
        assert!(!facts.iam_role_available);
    }

    #[test]
    fn model_id_and_cache_gates_are_stable() {
        assert_eq!(
            parse_bedrock_openai_model_id("us.openai.gpt-5.4"),
            Some(("openai.gpt-5.4".to_string(), "us".to_string()))
        );
        assert_eq!(parse_bedrock_openai_model_id("anthropic.claude-3"), None);
        assert!(is_anthropic_bedrock_model("us.anthropic.claude-3"));
        assert!(!is_anthropic_bedrock_model("openai.gpt-5.4"));
        assert!(!model_supports_tool_use("stability.sd3"));
        assert!(model_supports_tool_use("anthropic.claude-3"));
    }

    #[test]
    fn url_and_rejection_helpers_are_stable() {
        assert_eq!(
            mantle_url_parts("https://bedrock-mantle.us-east-1.api.aws/openai/v1/"),
            (Some("us-east-1".to_string()), "/openai/v1".to_string())
        );
        assert_eq!(
            runtime_url_region("https://bedrock-runtime.ap-south-1.amazonaws.com"),
            "ap-south-1"
        );
        assert_eq!(runtime_url_region("https://example.com"), "us-east-1");
        assert_eq!(
            cache_point_placement("#/toolConfig/tools/0: extraneous key [cachePoint]"),
            Some("tools".to_string())
        );
        assert_eq!(cache_point_placement("unrelated"), None);
        assert_eq!(
            provider_from_arn("arn:aws:bedrock:us-east-1:1:foundation-model/anthropic.claude-v2"),
            "anthropic"
        );
    }
}
