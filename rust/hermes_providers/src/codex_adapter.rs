//! Codex Responses adapter — the DISTINCT pure decisions of
//! `agent/codex_responses_adapter.py` that the generic wire codec in
//! [`crate::codex`] does not implement.
//!
//! `codex.rs` owns the generic Responses codec (message/tool conversion,
//! response normalization). This module owns the adapter's provenance and
//! normalization *decisions*: issuer-kind classification, reasoning-family and
//! model-stamp matching, route flags, Harmony neutralization, log flattening,
//! response-error formatting, the first-rung provenance strip and the small
//! request-preflight normalizers. Every input is an injected fact — no network,
//! clock, env, config, plugin registry or filesystem read. Where the Python
//! helper consults a registry (`responses_endpoint_quirks` ->
//! `providers.profile_for_host`), the already-resolved quirks are supplied in
//! [`AdapterFacts`] instead; the decision itself is still the Python source of
//! truth. Byte-parity is enforced by `tests/codex_adapter_parity.rs` against
//! `migration/fixtures/codex_adapter.json`.
//!
//! Deliberately out of scope (would need a crypto dep, a Unicode database or a
//! runtime registry probe, and are already documented as PARTIAL in the F3
//! codec ledger): SHA-1/SHA-256 id synthesis, SVG rasterization / inline MIME
//! probing, the web-search registry probe, `strip_slash_enum`, native
//! compaction and token estimation. The Python `repr` fallback for a non-string
//! error object is approximated with JSON rendering; recorded cases use
//! `code`/`message` objects.

use serde_json::{Map, Value, json};

use crate::py_json_dumps;

const OPENAI_ALL_TURNS_FAMILIES: [&str; 4] = ["gpt-5.4", "gpt-5.5", "gpt-5.6", "gpt-6"];
const CODEX_CONTEXT_VARIANT_SUFFIX: &str = "-900k";
const CODEX_900K_SNAPSHOT_BASES: [&str; 5] = [
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-6-sol",
    "gpt-6-luna",
];
const CODEX_900K_ELIGIBLE_BASES: [&str; 9] = [
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.4",
    "gpt-daybreak-blue-latest",
    "gpt-6-astra",
    "gpt-6.1-sol",
];
const RESPONSES_BUILTIN_TOOL_TYPES: [&str; 7] = [
    "web_search",
    "web_search_preview",
    "file_search",
    "code_interpreter",
    "image_generation",
    "computer_use_preview",
    "local_shell",
];
const HARMONY_TOKEN_NAMES: [&str; 7] = [
    "start",
    "end",
    "channel",
    "message",
    "constrain",
    "return",
    "call",
];
const TEXT_PART_TYPES: [&str; 3] = ["text", "input_text", "output_text"];
const IMAGE_PART_TYPES: [&str; 2] = ["image_url", "input_image"];
const HARMONY_KEY_ERROR: &str = "Reserved Harmony tokens in a JSON object key cannot be neutralized without changing its contract.";

/// The five-outcome vocabulary of `_classify_responses_issuer`: the endpoint
/// that minted a `reasoning.encrypted_content` blob. Blobs are sealed to their
/// issuer, so replay drops foreign ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterVerdict {
    /// `xai_responses` (the XAI Responses route).
    XaiResponses,
    /// The claiming profile's persisted `responses_issuer_kind`.
    EndpointIssuer(String),
    /// `codex_backend` (the ChatGPT Codex route).
    CodexBackend,
    /// `other` (no base URL to stamp).
    Other,
    /// `other:<canonical-url>` (a named endpoint).
    OtherHost(String),
}

impl AdapterVerdict {
    /// The exact string Python returns for this verdict.
    pub fn wire(&self) -> String {
        match self {
            Self::XaiResponses => "xai_responses".to_string(),
            Self::EndpointIssuer(kind) => kind.clone(),
            Self::CodexBackend => "codex_backend".to_string(),
            Self::Other => "other".to_string(),
            Self::OtherHost(url) => format!("other:{url}"),
        }
    }
}

/// All injected facts the adapter's decisions need. `hostname`/`url_lower`
/// mirror the agent's precomputed `_base_url_hostname` / `_base_url_lower`;
/// when empty they are derived from `base_url`. `endpoint_issuer_kind` and
/// `replay_item_ids` are the already-resolved endpoint quirks (the Python
/// registry read is NOT performed here).
#[derive(Debug, Clone)]
pub struct AdapterFacts {
    pub provider: Option<String>,
    pub base_url: String,
    pub hostname: String,
    pub url_lower: String,
    pub endpoint_issuer_kind: String,
    pub replay_item_ids: bool,
}

impl Default for AdapterFacts {
    fn default() -> Self {
        Self {
            provider: None,
            base_url: String::new(),
            hostname: String::new(),
            url_lower: String::new(),
            endpoint_issuer_kind: String::new(),
            replay_item_ids: true,
        }
    }
}

/// The pure host flags of `classify_responses_route` (the endpoint quirks stay
/// in [`AdapterFacts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteFlags {
    pub is_codex_backend: bool,
    pub is_xai_responses: bool,
}

// ---------------------------------------------------------------------------
// Total JSON helpers (Python semantics on malformed input).
// ---------------------------------------------------------------------------

fn as_object(v: &Value) -> Option<&Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn field<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    as_object(v).and_then(|m| m.get(name))
}

fn nonblank(v: Option<&Value>) -> Option<&str> {
    let s = match v {
        Some(Value::String(s)) => s,
        _ => return None,
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn nonempty_str(v: Option<&Value>) -> Option<&str> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// Python `str(value)` for the scalar shapes that reach these helpers; objects
/// and arrays fall back to the JSON rendering (documented PARTIAL).
fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => py_json_dumps(other),
    }
}

/// Python `repr(value)` for the error-message interpolations.
fn py_repr(v: Option<&Value>) -> String {
    match v {
        None => "None".to_string(),
        Some(Value::String(s)) => format!("'{s}'"),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        Some(Value::Null) => "None".to_string(),
        Some(other) => py_str(other),
    }
}

fn py_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

/// Python `_str_or_empty`: `""` for None, `str(value)` otherwise.
fn str_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(other) => py_str(other),
    }
}

fn as_list(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn lower_trim(v: Option<&Value>) -> Option<String> {
    nonblank(v).map(|s| s.to_ascii_lowercase())
}

// ---------------------------------------------------------------------------
// Endpoint / issuer classification.
// ---------------------------------------------------------------------------

/// `hermes_cli.route_identity.normalize_route_base_url`: canonicalize only
/// proven-equivalent URL components. Inputs outside the simple urlsplit shape
/// (control characters, no scheme/host, invalid ports) pass through verbatim,
/// exactly as Python's early returns do.
pub fn normalize_route_base_url(base_url: Option<&str>) -> String {
    let raw = base_url.unwrap_or("");
    if raw.is_empty() {
        return String::new();
    }
    if raw.chars().any(|c| (c as u32) <= 0x20) {
        return raw.to_string();
    }
    let had_query_delimiter = raw
        .split_once('#')
        .map_or(raw.contains('?'), |(before, _)| before.contains('?'));

    let (scheme, after_scheme) = match raw.find(':') {
        Some(colon) if valid_scheme(&raw[..colon]) => {
            (raw[..colon].to_ascii_lowercase(), &raw[colon + 1..])
        }
        _ => (String::new(), raw),
    };
    if scheme.is_empty() || !after_scheme.starts_with("//") {
        return raw.to_string();
    }
    let authority = &after_scheme[2..];
    let auth_end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let netloc = &authority[..auth_end];
    let remainder = &authority[auth_end..];
    let path_end = remainder.find(['?', '#']).unwrap_or(remainder.len());
    let mut path = &remainder[..path_end];
    let query = remainder[path_end..]
        .strip_prefix('?')
        .map(|q| q.split('#').next().unwrap_or(""))
        .unwrap_or("");

    let Some((host_raw, port)) = split_authority(netloc) else {
        return raw.to_string();
    };
    let host_lower = host_raw.to_ascii_lowercase();
    let host = match host_lower.split_once('%') {
        Some((address, zone)) => format!("{}%{zone}", address.to_ascii_lowercase()),
        None => host_lower,
    };
    let route_host = netloc.rsplit('@').next().unwrap_or(netloc);
    let mut assembled = if route_host.starts_with('[') || host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    if let Some(port) = port {
        if !matches!((scheme.as_str(), port), ("http", 80) | ("https", 443)) {
            assembled.push_str(&format!(":{port}"));
        }
    }
    if let Some((userinfo, _)) = netloc.rsplit_once('@') {
        assembled = format!("{userinfo}@{assembled}");
    }
    if path.ends_with('/') && !had_query_delimiter {
        path = &path[..path.len() - 1];
    }
    let mut normalized = format!("{scheme}://{assembled}{path}");
    if !query.is_empty() {
        normalized.push('?');
        normalized.push_str(query);
    }
    if had_query_delimiter && query.is_empty() {
        normalized.push('?');
    }
    normalized
}

fn valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `(hostname without brackets, explicit port)` from a urlsplit authority.
fn split_authority(netloc: &str) -> Option<(String, Option<u16>)> {
    let hostinfo = netloc.rsplit('@').next().unwrap_or(netloc);
    let (host, port) = if let Some(after_open) = hostinfo.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = &after_open[..close];
        let rest = &after_open[close + 1..];
        let port = match rest.strip_prefix(':') {
            Some(p) => Some(parse_port(p)?),
            None if rest.is_empty() => None,
            None => return None,
        };
        (host.to_string(), port)
    } else if let Some((host, port)) = hostinfo.rsplit_once(':') {
        (host.to_string(), Some(parse_port(port)?))
    } else {
        (hostinfo.to_string(), None)
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port))
}

fn parse_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u16>().ok()
}

/// Python `_classify_responses_issuer` with all four resolution facts injected.
pub fn classify_responses_issuer(
    is_xai_responses: bool,
    is_codex_backend: bool,
    base_url: Option<&str>,
    endpoint_issuer_kind: &str,
) -> AdapterVerdict {
    if is_xai_responses {
        return AdapterVerdict::XaiResponses;
    }
    if !endpoint_issuer_kind.is_empty() {
        return AdapterVerdict::EndpointIssuer(endpoint_issuer_kind.to_string());
    }
    if is_codex_backend {
        return AdapterVerdict::CodexBackend;
    }
    match base_url {
        None => AdapterVerdict::Other,
        Some(url) => {
            if url.is_empty() {
                AdapterVerdict::Other
            } else {
                AdapterVerdict::OtherHost(normalize_route_base_url(Some(url.trim())))
            }
        }
    }
}

/// Python `_canonical_issuer_kind`: a persisted `other:<url>` stamp is
/// re-classified so a trailing slash or host case from before canonicalization
/// still replays on the same endpoint. `None` maps to `None`.
pub fn canonical_issuer_kind(kind: Option<&str>) -> Option<AdapterVerdict> {
    let kind = kind?;
    match kind.strip_prefix("other:") {
        Some(url) => Some(classify_responses_issuer(false, false, Some(url), "")),
        None => Some(AdapterVerdict::EndpointIssuer(kind.to_string())),
    }
}

/// Python `openai_reasoning_family`: the `_OPENAI_ALL_TURNS_FAMILIES` entry a
/// model belongs to, or `None`.
pub fn openai_reasoning_family(model: Option<&str>) -> Option<&'static str> {
    let name = model.unwrap_or("").trim().to_ascii_lowercase();
    OPENAI_ALL_TURNS_FAMILIES.iter().copied().find(|family| {
        name == *family
            || name.starts_with(&format!("{family}-"))
            || name.starts_with(&format!("{family}."))
    })
}

/// Python `_is_openai_api_issuer`: an `other:<url>` issuer on api.openai.com.
pub fn is_openai_api_issuer(issuer_kind: Option<&str>) -> bool {
    issuer_kind
        .and_then(|kind| kind.strip_prefix("other:"))
        .is_some_and(|url| crate::codex::base_url_hostname(url) == "api.openai.com")
}

/// Python `_model_can_read_blob`: exact model everywhere; a sibling variant of
/// the same family is accepted only on api.openai.com.
pub fn model_can_read_blob(
    issuer_kind: Option<&str>,
    item_model: Option<&str>,
    current_model: Option<&str>,
) -> bool {
    match (current_model, item_model) {
        (None, _) | (_, None) => true,
        (Some(current), Some(item)) if item == current => true,
        (Some(current), Some(item)) => {
            openai_reasoning_family(Some(current)).is_some_and(|family| {
                Some(family) == openai_reasoning_family(Some(item))
                    && is_openai_api_issuer(issuer_kind)
            })
        }
    }
}

fn is_codex_900k_base(model: &str) -> bool {
    let slug = model.trim().to_ascii_lowercase();
    let slug = slug.rsplit('/').next().unwrap_or("");
    if slug.is_empty() || slug.ends_with(CODEX_CONTEXT_VARIANT_SUFFIX) {
        return false;
    }
    if CODEX_900K_ELIGIBLE_BASES.contains(&slug) {
        return true;
    }
    CODEX_900K_SNAPSHOT_BASES.iter().any(|base| {
        slug.strip_prefix(&format!("{base}-"))
            .is_some_and(is_date_suffix)
    })
}

fn is_date_suffix(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

/// Python `_wire_model_identity`: strip a VALID `-900k` context-variant suffix
/// (vendor prefix preserved), trim, `None` for an empty model. Ineligible
/// aliases are returned unchanged so they fail honestly at the API.
pub fn wire_model_identity(model: Option<&str>) -> Option<String> {
    let raw = model.unwrap_or("").trim();
    if raw.is_empty() {
        return None;
    }
    let slug = raw.to_ascii_lowercase();
    let slug = slug.rsplit('/').next().unwrap_or("");
    if let Some(base) = slug.strip_suffix(CODEX_CONTEXT_VARIANT_SUFFIX) {
        if is_codex_900k_base(base) {
            return Some(raw[..raw.len() - CODEX_CONTEXT_VARIANT_SUFFIX.len()].to_string());
        }
    }
    Some(raw.to_string())
}

/// Python `classify_responses_route` with the endpoint quirks injected in
/// `facts`. Host checks are exact-host-or-subdomain, never substrings.
pub fn classify_responses_route(facts: &AdapterFacts) -> RouteFlags {
    let hostname = if facts.hostname.is_empty() {
        crate::codex::base_url_hostname(&facts.base_url)
    } else {
        facts.hostname.to_ascii_lowercase()
    };
    let lower = if facts.url_lower.is_empty() {
        facts.base_url.to_ascii_lowercase()
    } else {
        facts.url_lower.to_ascii_lowercase()
    };
    let host_is = |domain: &str| hostname == domain || hostname.ends_with(&format!(".{domain}"));
    let provider = facts.provider.as_deref();
    let is_codex_backend = provider == Some("openai-codex")
        || (host_is("chatgpt.com") && lower.contains("/backend-api/codex"));
    let is_xai_responses = matches!(provider, Some("xai" | "xai-oauth")) || hostname == "api.x.ai";
    RouteFlags {
        is_codex_backend,
        is_xai_responses,
    }
}

/// Python `drops_replay_item_ids`: True when the endpoint binds replayed
/// message-item ids to a connection.
pub fn drops_replay_item_ids(facts: &AdapterFacts) -> bool {
    !facts.replay_item_ids
}

/// The issuer a route would stamp onto captured reasoning items.
pub fn issuer_for_route(facts: &AdapterFacts, route: &RouteFlags) -> AdapterVerdict {
    classify_responses_issuer(
        route.is_xai_responses,
        route.is_codex_backend,
        Some(&facts.base_url),
        &facts.endpoint_issuer_kind,
    )
}

// ---------------------------------------------------------------------------
// Harmony neutralization + log flattening.
// ---------------------------------------------------------------------------

/// The Unicode "Cf" code points that matter to Harmony source rewriting. This
/// covers the ASCII path plus the common format controls (incl. U+200B, the
/// one the Python fixtures exercise); exotic Python-version-specific Cf code
/// points are the documented PARTIAL.
fn is_format_char(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x061C | 0x06DD | 0x070F | 0x08E2
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F
        | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
        | 0x1BCA0..=0x1BCA3 | 0xE0001 | 0xE0020..=0xE007F
    )
}

fn harmony_token_at(chars: &[char], idx: usize) -> Option<(usize, &'static str)> {
    if chars.get(idx) != Some(&'<') || chars.get(idx + 1) != Some(&'|') {
        return None;
    }
    for name in HARMONY_TOKEN_NAMES {
        let end = idx + 2 + name.len();
        if chars
            .get(idx + 2..end)
            .is_some_and(|slice| slice.iter().collect::<String>() == name)
            && chars.get(end) == Some(&'|')
            && chars.get(end + 1) == Some(&'>')
        {
            return Some((end + 2, name));
        }
    }
    None
}

/// Python `_neutralize_harmony_tokens`: replace reserved `<|...|>` control
/// tokens with fullwidth bars so the Codex backend does not reject them. The
/// backend strips Unicode format controls before its check, so matching runs
/// on the visible text and the rewrite is mapped back onto the original spans.
pub fn neutralize_harmony_tokens(text: &str) -> String {
    if text.is_empty() || !text.contains('<') || !text.contains('|') {
        return text.to_string();
    }
    let original: Vec<char> = text.chars().collect();
    let positions: Vec<usize> = original
        .iter()
        .enumerate()
        .filter(|(_, c)| !is_format_char(**c))
        .map(|(i, _)| i)
        .collect();
    let visible: Vec<char> = positions.iter().map(|i| original[*i]).collect();

    let mut out = String::new();
    let mut cursor = 0usize;
    let mut idx = 0usize;
    while idx < visible.len() {
        if let Some((vend, name)) = harmony_token_at(&visible, idx) {
            let start = positions[idx];
            let end = positions[vend - 1] + 1;
            if start >= cursor {
                out.extend(original[cursor..start].iter());
                out.push_str(&format!("<｜{name}｜>"));
                cursor = end;
            }
            idx = vend;
        } else {
            idx += 1;
        }
    }
    out.extend(original[cursor..].iter());
    out
}

/// Python `_neutralize_harmony_structure`: recurse over JSON-like values; a
/// reserved token in an object *key* is rejected rather than renamed (renaming
/// could desync a tool schema from the executor contract).
pub fn neutralize_harmony_structure(value: &Value) -> Result<Value, String> {
    match value {
        Value::String(s) => Ok(Value::String(neutralize_harmony_tokens(s))),
        Value::Array(items) => items
            .iter()
            .map(neutralize_harmony_structure)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(m) => {
            for key in m.keys() {
                if neutralize_harmony_tokens(key) != *key {
                    return Err(HARMONY_KEY_ERROR.to_string());
                }
            }
            let mut out = Map::new();
            for (key, item) in m {
                out.insert(key.clone(), neutralize_harmony_structure(item)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

/// Python `_iter_content_parts` + `_summarize_user_message_for_log`: flatten
/// chat content to plain text for logs (text joined with `sep`, images counted
/// as a marker).
pub fn summarize_user_message_for_log(content: Option<&Value>, sep: &str) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if !content.is_array() {
        return py_str(content);
    }
    let mut texts: Vec<&str> = Vec::new();
    let mut images = 0usize;
    for part in as_list(Some(content)) {
        if let Some(s) = nonempty_str(Some(part)) {
            if !s.is_empty() {
                texts.push(s);
            }
            continue;
        }
        let Some(m) = as_object(part) else { continue };
        let ptype = lower_trim(m.get("type")).unwrap_or_default();
        if TEXT_PART_TYPES.contains(&ptype.as_str()) {
            if let Some(text) = nonempty_str(m.get("text")) {
                texts.push(text);
            }
        } else if IMAGE_PART_TYPES.contains(&ptype.as_str()) {
            images += 1;
        }
    }
    let note = if images == 0 {
        String::new()
    } else {
        let noun = if images == 1 { "image" } else { "images" };
        format!("[{images} {noun}]")
    };
    let body = texts.join(sep).trim().to_string();
    [note, body]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Python `_format_responses_error` over the JSON value shapes that reach it.
pub fn format_responses_error(error_obj: Option<&Value>, response_status: &str) -> String {
    let field_text = |name: &str| -> String {
        let value = error_obj.and_then(|e| field(e, name));
        match value {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(v) if py_truthy(Some(v)) => py_str(v).trim().to_string(),
            _ => String::new(),
        }
    };
    let code = field_text("code");
    let message = field_text("message");
    if !code.is_empty() && !message.is_empty() {
        return format!("{code}: {message}");
    }
    if !message.is_empty() {
        return message;
    }
    if !code.is_empty() {
        return code;
    }
    if py_truthy(error_obj) {
        py_str(error_obj.unwrap_or(&Value::Null))
    } else {
        format!("Responses API returned status '{response_status}'")
    }
}

// ---------------------------------------------------------------------------
// Provenance strip + request preflight.
// ---------------------------------------------------------------------------

fn canonical_wire(kind: Option<&Value>) -> Option<String> {
    canonical_issuer_kind(kind.and_then(Value::as_str)).map(|verdict| verdict.wire())
}

fn unverified_but_sent(
    item: &Value,
    issuer_kind: Option<&str>,
    issuer_model: Option<&str>,
) -> bool {
    let Some(m) = as_object(item) else {
        return false;
    };
    if m.get("type").and_then(Value::as_str) == Some("compaction") {
        return false;
    }
    let kind = canonical_wire(m.get("_issuer_kind"));
    let model = m.get("_issuer_model").and_then(Value::as_str);
    if kind.as_deref() == issuer_kind && model == issuer_model {
        return false;
    }
    (kind.is_none() || kind.as_deref() == issuer_kind)
        && model_can_read_blob(issuer_kind, model, issuer_model)
}

/// Python `strip_unverified_reasoning_items`: drop reasoning items replayed
/// without an exact issuer+model stamp. Consumes its own precondition (a
/// second call removes nothing); rebinds the filtered list, never mutates a
/// shared one. Returns the number of items removed.
pub fn strip_unverified_reasoning_items(
    messages: &mut Value,
    issuer_kind: Option<&str>,
    issuer_model: Option<&str>,
) -> usize {
    let Some(rows) = messages.as_array_mut() else {
        return 0;
    };
    let mut removed = 0usize;
    for msg in rows.iter_mut() {
        let Some(m) = as_object(msg) else { continue };
        if m.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(items) = m.get("codex_reasoning_items").and_then(Value::as_array) else {
            continue;
        };
        if items.is_empty() {
            continue;
        }
        let kept: Vec<Value> = items
            .iter()
            .filter(|item| !unverified_but_sent(item, issuer_kind, issuer_model))
            .cloned()
            .collect();
        removed += items.len() - kept.len();
        if let Value::Object(map) = msg {
            if kept.is_empty() {
                map.remove("codex_reasoning_items");
            } else {
                map.insert("codex_reasoning_items".to_string(), Value::Array(kept));
            }
        }
    }
    removed
}

/// Python `agent.message_sanitization.coerce_tool_name` with a caller-supplied
/// fallback, as used by the Responses preflight helpers.
pub fn coerce_tool_name(name: Option<&Value>, fallback: &str) -> String {
    let Some(raw) = name.and_then(Value::as_str) else {
        return fallback.to_string();
    };
    let valid = !raw.is_empty()
        && raw.chars().count() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        return raw.to_string();
    }
    let mapped: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let collapsed: String = mapped
        .chars()
        .fold((String::new(), false), |(mut out, prev_us), c| {
            if c == '_' {
                if !prev_us {
                    out.push('_');
                }
                (out, true)
            } else {
                out.push(c);
                (out, false)
            }
        })
        .0;
    let coerced: String = collapsed.trim_matches('_').chars().take(64).collect();
    if coerced.is_empty() {
        fallback.to_string()
    } else {
        coerced
    }
}

/// Python `_coerce_arguments`.
pub fn coerce_arguments(arguments: Option<&Value>) -> String {
    let rendered = match arguments {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(v @ Value::Object(_)) => py_json_dumps(v),
        Some(v) => py_str(v),
    };
    let trimmed = rendered.trim();
    if trimmed.is_empty() {
        "{}".to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_text(text: String, sanitize_harmony_tokens: bool) -> String {
    if sanitize_harmony_tokens {
        neutralize_harmony_tokens(&text)
    } else {
        text
    }
}

/// Python `_preflight_tool`: validate and normalize a Responses tool schema.
pub fn preflight_tool(tool: &Value, idx: usize) -> Result<Value, String> {
    let Some(m) = as_object(tool) else {
        return Err(format!("Codex Responses tools[{idx}] must be an object."));
    };
    let tool_type = m.get("type").and_then(Value::as_str);
    if tool_type.is_some_and(|t| RESPONSES_BUILTIN_TOOL_TYPES.contains(&t)) {
        return Ok(tool.clone());
    }
    if tool_type != Some("function") {
        return Err(format!(
            "Codex Responses tools[{idx}] has unsupported type {}.",
            py_repr(m.get("type"))
        ));
    }
    let Some(name) = nonblank(m.get("name")) else {
        return Err(format!(
            "Codex Responses tools[{idx}] is missing a valid name."
        ));
    };
    if !m.get("parameters").is_some_and(|p| as_object(p).is_some()) {
        return Err(format!(
            "Codex Responses tools[{idx}] is missing valid parameters."
        ));
    }
    Ok(json!({
        "type": "function",
        "name": name,
        "description": str_or_empty(m.get("description")),
        "strict": py_truthy(m.get("strict")),
        "parameters": m.get("parameters").cloned().unwrap_or(Value::Null),
    }))
}

/// Python `_preflight_function_call` with the sanitizer injected as a flag.
pub fn preflight_function_call(
    item: &Value,
    idx: usize,
    sanitize_harmony_tokens: bool,
) -> Result<Value, String> {
    let Some(m) = as_object(item) else {
        return Err(format!("Codex Responses input[{idx}] must be an object."));
    };
    let Some(call_id) = nonblank(m.get("call_id")) else {
        return Err(format!(
            "Codex Responses input[{idx}] function_call is missing call_id."
        ));
    };
    let Some(name) = nonblank(m.get("name")) else {
        return Err(format!(
            "Codex Responses input[{idx}] function_call is missing name."
        ));
    };
    let arguments = sanitize_text(
        coerce_arguments(m.get("arguments")),
        sanitize_harmony_tokens,
    );
    Ok(json!({
        "type": "function_call",
        "call_id": call_id,
        "name": coerce_tool_name(Some(&Value::String(name.to_string())), "fn"),
        "arguments": arguments,
    }))
}

/// Python `_preflight_function_call_output` with the sanitizer injected as a
/// flag. Inline-image probing/rasterization is out of scope; a plain
/// `input_image` part is forwarded faithfully.
pub fn preflight_function_call_output(
    item: &Value,
    idx: usize,
    sanitize_harmony_tokens: bool,
) -> Result<Value, String> {
    let Some(m) = as_object(item) else {
        return Err(format!("Codex Responses input[{idx}] must be an object."));
    };
    let Some(call_id) = nonblank(m.get("call_id")) else {
        return Err(format!(
            "Codex Responses input[{idx}] function_call_output is missing call_id."
        ));
    };
    let null_output = Value::Null;
    let output = m.get("output").unwrap_or(&null_output);
    let output_value = if output.is_array() {
        let mut cleaned: Vec<Value> = Vec::new();
        for part in as_list(Some(output)) {
            let Some(pm) = as_object(part) else { continue };
            let ptype = pm.get("type").and_then(Value::as_str);
            match ptype {
                Some("input_text") => {
                    if let Some(text) = nonempty_str(pm.get("text")) {
                        cleaned.push(json!({
                            "type": "input_text",
                            "text": sanitize_text(text.to_string(), sanitize_harmony_tokens),
                        }));
                    }
                }
                Some("input_image") => {
                    if let Some(url) = nonempty_str(pm.get("image_url")) {
                        let mut image = Map::new();
                        image.insert("type".to_string(), Value::String("input_image".to_string()));
                        image.insert("image_url".to_string(), Value::String(url.to_string()));
                        if let Some(detail) = nonblank(pm.get("detail")) {
                            image.insert("detail".to_string(), Value::String(detail.to_string()));
                        }
                        cleaned.push(Value::Object(image));
                    }
                }
                _ => {}
            }
        }
        if cleaned.is_empty() {
            Value::String(String::new())
        } else {
            Value::Array(cleaned)
        }
    } else {
        Value::String(sanitize_text(
            str_or_empty(Some(output)),
            sanitize_harmony_tokens,
        ))
    };
    Ok(json!({
        "type": "function_call_output",
        "call_id": call_id,
        "output": output_value,
    }))
}
