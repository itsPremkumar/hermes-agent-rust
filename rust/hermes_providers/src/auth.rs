//! Pure auth/credential predicates and normalizers (F3-Auth pure subset).
//!
//! Deterministic, side-effect-free helpers ported from
//! `agent/anthropic_credentials.py` and `hermes_cli/auth.py`: token-shape and
//! route classification, secret placeholder detection, key-prefix tables, the
//! Actual loopback base-URL handling, failure wording, and the path/expiry
//! derivations whose impure inputs (env, home, `now`) are injected by the
//! caller. Every function names its Python owner; fixture parity lives in
//! `tests/auth_parity.rs` (recorded by `migration/gen_auth_pure_fixtures.py`).
//!
//! Out of scope by design: device-code login, PKCE HTTP, keychain reads,
//! credential-file I/O and token refresh. Those stay in Python until the F3
//! auth-transport wave.
//!
//! Platform note: `claude_code_credentials_path` / `spent_rotation_sidecar_path`
//! mirror `pathlib`/`ntpath` rendering, whose separators are recorded on
//! Windows (the fixture platform); POSIX pathlib renders `/` instead.

#![forbid(unsafe_code)]

use std::path::Path;

use serde_json::Value;

/// `auth_constants.CODEX_RATE_LIMITED_CODE` — upstream 429/quota, not a credential problem.
pub const CODEX_RATE_LIMITED_CODE: &str = "codex_rate_limited";

/// `auth_constants.DEFAULT_ACTUAL_BASE_URL` — the empty/blank base URL default.
const DEFAULT_ACTUAL_BASE_URL: &str = "https://api.actual.inc/v1";

/// `anthropic_credentials._is_oauth_token`: Anthropic OAuth/setup tokens vs Console API-key
/// families (`sk-ant-api*`, `sk-ant-usr*`, `sk-ant-svc*`, `sk-ant-admin*`). Unknown `sk-ant-*`
/// prefixes classify as OAuth so prefixes Anthropic ships later keep working.
pub fn is_oauth_token(key: &str) -> bool {
    const API_KEY_FAMILIES: [&str; 4] = ["sk-ant-api", "sk-ant-usr", "sk-ant-svc", "sk-ant-admin"];
    if key.is_empty() || API_KEY_FAMILIES.iter().any(|p| key.starts_with(p)) {
        return false;
    }
    ["sk-ant-", "eyJ", "cc-"].iter().any(|p| key.starts_with(p))
}

/// A credential argument for [`anthropic_route_is_oauth`], mirroring the Python
/// static-string-or-callable token source: `Text(None)` is a non-string (never OAuth),
/// `FailedSource` is a callable whose materialization raised (mint failure classifies
/// as non-OAuth; a successful callable is indistinguishable from `Text(Some(..))`).
#[derive(Debug, PartialEq)]
pub enum AnthropicCredential<'a> {
    Text(Option<&'a str>),
    FailedSource,
}

/// `anthropic_credentials.is_native_anthropic_host`: exactly `api.anthropic.com`, or blank
/// (the native default). Mirrors `utils.urls.base_url_hostname`, which propagates
/// `urllib.parse`'s ValueError — represented as [`InvalidBaseUrl`] here.
pub fn is_native_anthropic_host(base_url: Option<&str>) -> Result<bool, InvalidBaseUrl> {
    let text = base_url.unwrap_or("").trim();
    if text.is_empty() {
        return Ok(true);
    }
    Ok(base_url_hostname(text)? == "api.anthropic.com")
}

/// `anthropic_credentials.anthropic_route_is_oauth` (#114967): the Claude Code OAuth identity
/// rides only on the `anthropic` provider or a native `api.anthropic.com` host.
pub fn anthropic_route_is_oauth(
    base_url: Option<&str>,
    credential: AnthropicCredential,
    provider: Option<&str>,
) -> Result<bool, InvalidBaseUrl> {
    let provider_matches = provider.unwrap_or("").trim().to_lowercase() == "anthropic";
    if !(is_native_anthropic_host(base_url)? || provider_matches) {
        return Ok(false);
    }
    match credential {
        AnthropicCredential::Text(Some(token)) => Ok(is_oauth_token(token)),
        // Non-string credentials (None, a failed mint) never classify as OAuth.
        _ => Ok(false),
    }
}

/// `anthropic_credentials._fingerprint` + `credential_persistence.fingerprint_secret_value`:
/// non-reversible `sha256:<16 hex>` digest of the stripped value (`None` for blank).
pub fn fingerprint(secret: Option<&str>) -> Option<String> {
    let value = secret.unwrap_or("").trim();
    if value.is_empty() {
        return None;
    }
    Some(format!("sha256:{}", &sha256_hex(value.as_bytes())[..16]))
}

/// `anthropic_credentials._spent_rotation_sidecar_path`: the fingerprint sidecar that lives
/// next to a shared singleton credential file. `None` mirrors Python's ValueError for a
/// path with no name ("", a root, a drive root).
pub fn spent_rotation_sidecar_path(source_path: &str) -> Option<String> {
    // pathlib drops trailing separators during parsing before naming the final component.
    let trimmed = source_path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || is_drive_root(trimmed) {
        return None;
    }
    let name_start = trimmed.rfind(['/', '\\']).map_or(0, |i| i + 1);
    Some(format!(
        "{}{}.hermes-spent-rotations.json",
        &trimmed[..name_start],
        &trimmed[name_start..]
    ))
}

/// `anthropic_credentials.spent_rotation_source_path` with the singleton getters injected:
/// only pool sources that borrow a cross-process singleton map to its file.
pub fn spent_rotation_source_path(
    source: Option<&str>,
    claude_code_path: &str,
    hermes_pkce_path: &str,
) -> Option<String> {
    match source? {
        "claude_code" => Some(claude_code_path.to_string()),
        "hermes_pkce" => Some(hermes_pkce_path.to_string()),
        _ => None,
    }
}

/// `anthropic_credentials._claude_oauth_record`'s normalised credential dict. The token
/// fields stay raw [`Value`]s because Python passes them through verbatim (`expiresAt: null`
/// stays null, a truthy non-string `accessToken` still counts).
#[derive(Debug, PartialEq)]
pub struct ClaudeOauthRecord {
    pub access_token: Value,
    pub refresh_token: Value,
    pub expires_at: Value,
    pub source: String,
}

/// `anthropic_credentials._claude_oauth_record`: normalise a `{"claudeAiOauth": {...}}`
/// payload; `None` unless a truthy `accessToken` is present. Python raises AttributeError
/// for non-dict `data`, but every call site checks or normalizes the payload first, so a
/// non-object normalizes to `None` here.
pub fn claude_oauth_record(data: &Value, source: &str) -> Option<ClaudeOauthRecord> {
    let oauth_data = data.get("claudeAiOauth")?;
    let access_token = if oauth_data.is_object() {
        oauth_data
            .get("accessToken")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()))
    } else {
        Value::String(String::new())
    };
    if !python_truthy(&access_token) {
        return None;
    }
    Some(ClaudeOauthRecord {
        access_token,
        refresh_token: oauth_data
            .get("refreshToken")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new())),
        expires_at: oauth_data
            .get("expiresAt")
            .cloned()
            .unwrap_or_else(|| Value::from(0)),
        source: source.to_string(),
    })
}

/// `anthropic_credentials.claude_code_credentials_path` with `CLAUDE_CONFIG_DIR` and the
/// user home injected. Honours the Claude CLI's env override (blank = unset) and its
/// `~` expansion; joined with the platform separator like `pathlib` (see module note).
pub fn claude_code_credentials_path(claude_config_dir: Option<&str>, home: &str) -> String {
    let override_dir = claude_config_dir.unwrap_or("").trim();
    let root = if override_dir.is_empty() {
        Path::new(home).join(".claude")
    } else {
        Path::new(&expand_user(override_dir, home)).to_path_buf()
    };
    root.join(".credentials.json")
        .to_string_lossy()
        .into_owned()
}

/// Python error surface of `is_claude_code_token_valid` on malformed credentials.
#[derive(Debug, PartialEq)]
pub enum CredentialShapeError {
    /// The credential was not a JSON object (Python: AttributeError on `.get`).
    NotAnObject,
    /// A truthy `expiresAt` was not numeric (Python: TypeError on subtraction).
    ExpiryNotNumeric,
}

/// `anthropic_credentials.is_claude_code_token_valid` with `now` injected: a non-expired
/// access token (60s buffer), or a truthy `accessToken` when `expiresAt` is absent/falsy
/// (a managed key).
pub fn claude_code_token_valid(creds: &Value, now_ms: i64) -> Result<bool, CredentialShapeError> {
    let Some(obj) = creds.as_object() else {
        return Err(CredentialShapeError::NotAnObject);
    };
    let expires_at = obj
        .get("expiresAt")
        .cloned()
        .unwrap_or_else(|| Value::from(0));
    if python_truthy(&expires_at) {
        // Python: int(now) < expiresAt - 60_000 (i128 keeps the subtraction panic-free).
        return match numeric(&expires_at) {
            Some(Numeric::Int(v)) => Ok(i128::from(now_ms) < i128::from(v) - 60_000),
            Some(Numeric::Float(f)) => Ok((now_ms as f64) < f - 60_000.0),
            None => Err(CredentialShapeError::ExpiryNotNumeric),
        };
    }
    // bool(creds.get("accessToken")) — no default: a missing key means falsy.
    Ok(obj.get("accessToken").map(python_truthy).unwrap_or(false))
}

/// `anthropic_credentials.AnthropicOAuthError` (status + OAuth `error` code) vs any other
/// exception type raised while refreshing.
#[derive(Debug, PartialEq)]
pub enum AnthropicRefreshError<'a> {
    Oauth { status: i64, code: &'a str },
    Other,
}

/// `anthropic_credentials.is_terminal_anthropic_refresh_error`: retrying the same refresh
/// token cannot succeed (dead grant; RFC 6749 §5.2 codes + the provider's reuse detection).
pub fn is_terminal_anthropic_refresh_error(error: &AnthropicRefreshError) -> bool {
    match error {
        AnthropicRefreshError::Oauth { status, code } => {
            matches!(*status, 400 | 401)
                && matches!(
                    *code,
                    "invalid_grant" | "invalid_token" | "refresh_token_reused"
                )
        }
        AnthropicRefreshError::Other => false,
    }
}

/// `hermes_cli/auth.py::is_actual_local_base_url`: Actual's loopback local API endpoint.
/// The urlparse ValueError path (malformed bracketed host) reads as False, like the
/// Python try/except.
pub fn is_actual_local_base_url(base_url: Option<&str>) -> bool {
    let host = match url_hostname_and_path(base_url.unwrap_or("")) {
        Ok((host, _)) => host,
        Err(InvalidBaseUrl) => return false,
    };
    matches!(
        host.trim_end_matches('.'),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    )
}

/// `hermes_cli/auth.py::normalize_actual_base_url`: Actual's OpenAI-compatible base URL
/// (hosted `api.actual.inc` or the loopback local server); both expose a `/v1` surface.
pub fn normalize_actual_base_url(base_url: Option<&str>) -> String {
    let url = base_url
        .unwrap_or("")
        .trim()
        .trim_end_matches('/')
        .to_string();
    if url.is_empty() {
        return DEFAULT_ACTUAL_BASE_URL.to_string();
    }
    let (host, path) = match url_hostname_and_path(&url) {
        Ok(parts) => parts,
        // Python: except -> return the stripped url untouched.
        Err(InvalidBaseUrl) => return url,
    };
    let host = host.trim_end_matches('.');
    let path = path.trim_end_matches('/');
    // Python checks `path in {"", "/"}` after rstrip('/'), so only "" can match.
    if path.is_empty() && (host == "api.actual.inc" || is_actual_local_base_url(Some(&url))) {
        format!("{url}/v1")
    } else {
        url
    }
}

/// `auth._PLACEHOLDER_SECRET_VALUES` — values that always read as "not configured".
const PLACEHOLDER_SECRET_VALUES: [&str; 12] = [
    "*",
    "**",
    "***",
    "changeme",
    "your_api_key",
    "your_api_key_here",
    "your-api-key",
    "placeholder",
    "example",
    "dummy",
    "null",
    "none",
];

/// `auth._is_placeholder_shape`: the placeholder shapes this repo ships in `.env.example`
/// and the docs (`sk-xxxx`, `ghp_xxx`, `hf_xxx`, `your_*_here`, bare x-runs).
pub fn is_placeholder_shape(value: &str) -> bool {
    let lowered = value.to_lowercase();
    if lowered.starts_with("your_") && lowered.ends_with("_here") {
        return true;
    }
    for prefix in ["sk-", "ghp_", "hf_"] {
        if let Some(tail) = lowered.strip_prefix(prefix) {
            if !tail.is_empty() && tail.chars().all(|c| c == 'x') {
                return true;
            }
        }
    }
    let stripped: String = lowered
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .collect();
    !stripped.is_empty() && stripped.chars().all(|c| c == 'x')
}

/// `auth.has_usable_secret`: a configured secret that looks usable, not empty/placeholder.
/// Non-string values (None here) are never usable, matching the Python `isinstance` guard.
pub fn has_usable_secret(value: Option<&str>) -> bool {
    has_usable_secret_with(value, 4)
}

/// `auth.has_usable_secret` with its `min_length` keyword injected.
pub fn has_usable_secret_with(value: Option<&str>, min_length: usize) -> bool {
    let Some(cleaned) = value.map(str::trim) else {
        return false;
    };
    // Python len() counts characters, not bytes.
    cleaned.chars().count() >= min_length
        && !PLACEHOLDER_SECRET_VALUES.contains(&cleaned.to_lowercase().as_str())
        && !is_placeholder_shape(cleaned)
}

/// `auth.KNOWN_PROVIDER_KEY_PREFIXES` — only listed providers get prefix validation;
/// everyone else is fail-open. Keeps an obviously malformed key from shadowing a valid
/// credential-pool entry (#93593).
pub const KNOWN_PROVIDER_KEY_PREFIXES: &[(&str, &[&str])] = &[("openrouter", &["sk-or-"])];

/// `auth._matches_key_prefix`: whether *val* starts with one of the provider's declared
/// key prefixes (False when the provider declares none).
pub fn matches_key_prefix(provider_id: &str, val: &str) -> bool {
    KNOWN_PROVIDER_KEY_PREFIXES
        .iter()
        .find(|(id, _)| *id == provider_id)
        .map(|(_, prefixes)| *prefixes)
        .unwrap_or(&[])
        .iter()
        .any(|p| val.starts_with(*p))
}

/// `auth.looks_like_openrouter_key`: only a value shaped like an OpenRouter key may be
/// read as one (OPENAI_API_KEY is a legacy home; a real OpenAI key must never be
/// auto-routed to openrouter.ai).
pub fn looks_like_openrouter_key(value: Option<&str>) -> bool {
    matches_key_prefix("openrouter", value.unwrap_or("").trim())
}

/// `auth._model_level_key_env` with config injected: `model.key_env` (or the legacy
/// `model.api_key_env`) when config.yaml's main model targets *provider_id*, else `""`.
/// The provider comparison lowercases the config value but NOT the requested id.
pub fn model_level_key_env(provider_id: &str, model_cfg: Option<&Value>) -> String {
    let Some(cfg) = model_cfg.filter(|v| v.is_object()) else {
        return String::new();
    };
    let provider = python_str_or_empty(cfg.get("provider"));
    if provider.trim().to_lowercase() != provider_id {
        return String::new();
    }
    let chosen = if python_truthy_or_blank(cfg.get("key_env")) {
        cfg["key_env"].clone()
    } else if python_truthy_or_blank(cfg.get("api_key_env")) {
        cfg["api_key_env"].clone()
    } else {
        Value::String(String::new())
    };
    python_str(&chosen).trim().to_string()
}

/// The fields of `auth_constants.AuthError` this wording decision reads.
#[derive(Debug, PartialEq)]
pub struct AuthErrorShape<'a> {
    /// `isinstance(error, AuthError)` — any other exception type carries False here.
    pub is_auth_error: bool,
    pub relogin_required: bool,
    pub code: Option<&'a str>,
}

/// `auth.is_rate_limited_auth_error`: upstream rate-limiting / quota — transient, and
/// re-authenticating cannot fix it, so callers say "retry later", not `hermes auth`.
pub fn is_rate_limited_auth_error(error: &AuthErrorShape) -> bool {
    error.is_auth_error && !error.relogin_required && error.code == Some(CODEX_RATE_LIMITED_CODE)
}

/// `auth.primary_failure_wording`: `(log_phrase, user_phrase)` for a primary-provider
/// failure that triggers the fallback chain. A 429/quota AuthError leaves the credentials
/// valid, so it reads as quota at every surface (#117482).
pub fn primary_failure_wording(error: &AuthErrorShape) -> (&'static str, &'static str) {
    if is_rate_limited_auth_error(error) {
        ("rate-limited (429)", "Primary provider quota exhausted")
    } else {
        ("auth failed", "Primary auth failed")
    }
}

/// `urllib.parse` ValueError surface (malformed bracketed host etc.).
#[derive(Debug, PartialEq)]
pub struct InvalidBaseUrl;

/// A `str(value)` equivalent for the JSON values that can reach [`model_level_key_env`].
/// Strings pass through, Python booleans stringify as `True`/`False`; arrays/objects fall
/// back to their JSON form (Python's repr differs and is not exercised by the fixtures).
fn python_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => other.to_string(),
    }
}

/// `str(x or "")` for a JSON value: falsy values collapse to `""`.
fn python_str_or_empty(value: Option<&Value>) -> String {
    match value.filter(|v| python_truthy(v)) {
        Some(v) => python_str(v),
        None => String::new(),
    }
}

/// `python_truthy_or_blank`: whether `cfg.get(key) or ""` selects the key's value.
fn python_truthy_or_blank(value: Option<&Value>) -> bool {
    value.is_some_and(python_truthy)
}

/// Python truthiness for a JSON value (0/0.0/""/[]/{} are falsy).
fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Numeric reading of a JSON value under Python semantics (bool is an int subclass).
enum Numeric {
    Int(i64),
    Float(f64),
}

fn numeric(value: &Value) -> Option<Numeric> {
    match value {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Numeric::Int(i))
            } else {
                n.as_f64().map(Numeric::Float)
            }
        }
        Value::Bool(b) => Some(Numeric::Int(i64::from(*b))),
        _ => None,
    }
}

/// `ntpath.expanduser` for the `~` shapes the port supports (blank stays blank; `~user`
/// is ignored on Windows like the Python fallback).
fn expand_user(path: &str, home: &str) -> String {
    if path == "~" {
        return home.to_string();
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return Path::new(home).join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

/// Whether the trimmed path is a drive root (`C:`), which pathlib gives no name.
fn is_drive_root(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(c), Some(':'), None) if c.is_ascii_alphabetic()
    )
}

/// `utils.urls.base_url_hostname` with `urlparse` ValueError propagation.
fn base_url_hostname(base_url: &str) -> Result<String, InvalidBaseUrl> {
    let raw = base_url.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let to_parse = if raw.contains("://") {
        raw
    } else {
        // _parse_base_url tolerates a bare host[:port][/path] via the // prefix.
        return Ok(url_hostname_and_path(&format!("//{raw}"))?.0);
    };
    Ok(url_hostname_and_path(to_parse)?.0)
}

/// Python 3.14 `urllib.parse.urlsplit(url)` reduced to `(hostname, path)` for the shapes
/// the fixtures cover, with its ValueError surface as [`InvalidBaseUrl`]. Mirrors
/// `_urlsplit` (lstrip WHATWG C0-or-space, drop \t\r\n, scheme detection, netloc split,
/// bracketed-host validation) and the `.hostname` property (lowercase everything before
/// a `%` zone id, which stays verbatim).
fn url_hostname_and_path(url: &str) -> Result<(String, String), InvalidBaseUrl> {
    let stripped: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(*c, '\t' | '\r' | '\n'))
        .collect();

    // Scheme detection: the first ':' splits a scheme when the head is scheme_chars.
    let mut rest: &str = stripped.as_str();
    if let Some(i) = stripped.find(':') {
        if i > 0
            && stripped
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && stripped[..i].chars().all(is_scheme_char)
        {
            rest = &stripped[i + 1..];
        }
    }

    let (netloc, after_netloc) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            (&after[..end], &after[end..])
        }
        None => ("", rest),
    };

    if netloc.contains('[') != netloc.contains(']') {
        return Err(InvalidBaseUrl);
    }
    if netloc.contains('[') && netloc.contains(']') {
        check_bracketed_netloc(netloc)?;
    }

    Ok((hostname_of(netloc), path_of(after_netloc)))
}

/// `.hostname` property: userinfo and port stripped, lowercased except a `%` zone id.
fn hostname_of(netloc: &str) -> String {
    let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let raw_host = match hostinfo.find('[') {
        Some(open) => {
            let bracketed = &hostinfo[open + 1..];
            match bracketed.find(']') {
                Some(close) => &bracketed[..close],
                None => bracketed,
            }
        }
        None => match hostinfo.find(':') {
            Some(colon) => &hostinfo[..colon],
            None => hostinfo,
        },
    };
    match raw_host.split_once('%') {
        Some((addr, zone)) => format!("{}%{}", addr.to_lowercase(), zone),
        None => raw_host.to_lowercase(),
    }
}

/// `.path` property: the post-netloc remainder minus fragment and query.
fn path_of(after_netloc: &str) -> String {
    let no_fragment = match after_netloc.split_once('#') {
        Some((path, _)) => path,
        None => after_netloc,
    };
    match no_fragment.split_once('?') {
        Some((path, _)) => path.to_string(),
        None => no_fragment.to_string(),
    }
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// `urllib.parse._check_bracketed_netloc`: no data around the bracket, then the host
/// must be a literal IPv6 (or IPvFuture) address.
fn check_bracketed_netloc(netloc: &str) -> Result<(), InvalidBaseUrl> {
    let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    match hostinfo.find('[') {
        Some(0) => {
            let bracketed = &hostinfo[1..];
            let (hostname, port) = match bracketed.find(']') {
                Some(close) => (&bracketed[..close], &bracketed[close + 1..]),
                None => (bracketed, ""),
            };
            if !port.is_empty() && !port.starts_with(':') {
                return Err(InvalidBaseUrl);
            }
            check_bracketed_host(hostname)
        }
        Some(_) => Err(InvalidBaseUrl), // no data is allowed before a bracket
        None => {
            let hostname = match hostinfo.find(':') {
                Some(colon) => &hostinfo[..colon],
                None => hostinfo,
            };
            check_bracketed_host(hostname)
        }
    }
}

/// `urllib.parse._check_bracketed_host`: IPvFuture (`v<digits>.<suffix>`) or a literal
/// IPv6 address; an IPv4 address or anything unparseable raises.
fn check_bracketed_host(hostname: &str) -> Result<(), InvalidBaseUrl> {
    match hostname.chars().next() {
        Some('v' | 'V') if is_ipvfuture(hostname) => Ok(()),
        Some('v' | 'V') => Err(InvalidBaseUrl),
        _ => match classify_ip_address(hostname) {
            Some(IpKind::Ipv6) => Ok(()),
            // IPv4-in-brackets and anything unparseable both raise in Python.
            _ => Err(InvalidBaseUrl),
        },
    }
}

fn is_ipvfuture(hostname: &str) -> bool {
    let rest = &hostname[1..];
    match rest.find('.') {
        Some(dot) if dot >= 1 => {
            rest[..dot].chars().all(|c| c.is_ascii_hexdigit())
                && !rest[dot + 1..].is_empty()
                && !rest[dot + 1..].contains('\n')
        }
        _ => false,
    }
}

enum IpKind {
    Ipv4,
    Ipv6,
}

/// `ipaddress.ip_address` classification for the string forms the port supports.
fn classify_ip_address(value: &str) -> Option<IpKind> {
    if is_ipv4(value) {
        return Some(IpKind::Ipv4);
    }
    if is_ipv6(value) {
        return Some(IpKind::Ipv6);
    }
    None
}

/// `ipaddress.IPv4Address` dotted-quad parsing (strict: no leading zeros, 0-255).
fn is_ipv4(value: &str) -> bool {
    let octets: Vec<&str> = value.split('.').collect();
    octets.len() == 4 && octets.iter().all(|o| parse_octet(o).is_some())
}

fn parse_octet(octet: &str) -> Option<u32> {
    if octet.is_empty() || octet.len() > 3 || !octet.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if octet.len() > 1 && octet.starts_with('0') {
        return None; // leading zeros rejected as strictly as inet_pton (bpo-36384)
    }
    let parsed: u32 = octet.parse().ok()?;
    (parsed <= 255).then_some(parsed)
}

/// `ipaddress.IPv6Address._ip_int_from_string` as a validity check: optional RFC 4007
/// scope, at most one `::` run, 1-4 hex-digit hextets, optional IPv4 tail.
fn is_ipv6(value: &str) -> bool {
    // _split_scope_id: an address without '%' has no scope; a present scope must be
    // non-empty and contain no further '%'.
    let scope_ok = match value.split_once('%') {
        Some((_, scope)) => !scope.is_empty() && !scope.contains('%'),
        None => true,
    };
    if !scope_ok {
        return false;
    }
    let addr = match value.split_once('%') {
        Some((addr, _)) => addr,
        None => value,
    };
    if addr.is_empty() || addr.len() > 45 || addr.contains('/') {
        return false;
    }
    // split(':', maxsplit=9): beyond nine parts the remainder stays glued to the last.
    let mut parts: Vec<String> = Vec::new();
    let mut rest = addr;
    loop {
        if parts.len() == 9 {
            parts.push(rest.to_string());
            break;
        }
        match rest.find(':') {
            Some(i) => {
                parts.push(rest[..i].to_string());
                rest = &rest[i + 1..];
            }
            None => {
                parts.push(rest.to_string());
                break;
            }
        }
    }
    if parts.len() < 3 {
        return false;
    }
    let last = parts.pop().unwrap_or_default();
    if last.contains('.') {
        let Some(octets) = ipv4_octets(&last) else {
            return false;
        };
        // '%x' of the two 16-bit halves, exactly like the Python conversion.
        parts.push(format!("{:x}", (octets[0] << 8) | octets[1]));
        parts.push(format!("{:x}", (octets[2] << 8) | octets[3]));
    } else {
        parts.push(last);
    }
    if parts.len() > 9 {
        return false;
    }
    let mut skip_index: Option<usize> = None;
    for (i, part) in parts
        .iter()
        .enumerate()
        .take(parts.len().saturating_sub(1))
        .skip(1)
    {
        if part.is_empty() {
            if skip_index.is_some() {
                return false; // at most one '::'
            }
            skip_index = Some(i);
        }
    }
    let (parts_hi, parts_lo) = match skip_index {
        Some(sk) => {
            let mut hi = sk;
            let mut lo = parts.len() - sk - 1;
            if parts[0].is_empty() {
                hi -= 1;
                if hi != 0 {
                    return false; // leading ':' only permitted as part of '::'
                }
            }
            if parts[parts.len() - 1].is_empty() {
                lo -= 1;
                if lo != 0 {
                    return false; // trailing ':' only permitted as part of '::'
                }
            }
            let Some(parts_skipped) = 8usize.checked_sub(hi + lo) else {
                return false;
            };
            if parts_skipped < 1 {
                return false;
            }
            (hi, lo)
        }
        None => {
            if parts.len() != 8 || parts[0].is_empty() || parts[parts.len() - 1].is_empty() {
                return false;
            }
            (parts.len(), 0)
        }
    };
    parts[..parts_hi]
        .iter()
        .chain(parts[parts.len() - parts_lo..].iter())
        .all(|p| is_hextet(p))
}

fn is_hextet(part: &str) -> bool {
    !part.is_empty() && part.len() <= 4 && part.chars().all(|c| c.is_ascii_hexdigit())
}

fn ipv4_octets(value: &str) -> Option<[u32; 4]> {
    let octets: Vec<&str> = value.split('.').collect();
    if octets.len() != 4 {
        return None;
    }
    let parsed: Vec<u32> = octets
        .iter()
        .map(|o| parse_octet(o))
        .collect::<Option<_>>()?;
    Some([parsed[0], parsed[1], parsed[2], parsed[3]])
}

/// SHA-256 (FIPS 180-4) digest bytes, shared with `auth_flow` for PKCE S256 challenges.
/// Hand-rolled to keep the crate dependency-free; the fixture replay pins it byte-equal.
pub(crate) fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for (i, &wi) in w.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut bytes = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    bytes
}

/// SHA-256 hex for [`fingerprint`], matching `hashlib.sha256(...).hexdigest()`.
fn sha256_hex(data: &[u8]) -> String {
    sha256_digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn token_shapes_and_fingerprints() {
        assert!(is_oauth_token("sk-ant-oat01-abc"));
        assert!(!is_oauth_token("sk-ant-api03-abc"));
        assert_eq!(
            fingerprint(Some("0")).as_deref(),
            Some("sha256:5feceb66ffc86f38")
        );
        assert_eq!(fingerprint(Some("  ")), None);
        assert_eq!(fingerprint(None), None);
    }

    #[test]
    fn actual_urls_and_secrets() {
        assert!(is_actual_local_base_url(Some("http://[::1]:8080/v1")));
        assert!(!is_actual_local_base_url(Some("localhost:8080")));
        assert_eq!(
            normalize_actual_base_url(Some("https://api.actual.inc/")),
            "https://api.actual.inc/v1"
        );
        assert!(has_usable_secret(Some("sk-1234")));
        assert!(!has_usable_secret(Some("sk-xxxx")));
        assert!(has_usable_secret(Some("héllo")));
    }

    #[test]
    fn expiry_and_refresh_errors() {
        let creds = json!({"accessToken": "tok", "expiresAt": 1_700_000_060_000i64});
        assert_eq!(
            claude_code_token_valid(&creds, 1_700_000_000_000),
            Ok(false)
        );
        let oauth = AnthropicRefreshError::Oauth {
            status: 400,
            code: "invalid_grant",
        };
        assert!(is_terminal_anthropic_refresh_error(&oauth));
        assert!(!is_terminal_anthropic_refresh_error(
            &AnthropicRefreshError::Other
        ));
    }
}
