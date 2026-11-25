//! Pure Anthropic credential/auth decision cores (F3).
//!
//! Source of truth: `agent/anthropic_credentials.py` — all 47 real `def`s were
//! enumerated; the genuinely pure ones (and the pure cores of a few
//! side-effectful ones) are ported here over injected facts. This module does
//! no env/secret read, filesystem I/O, subprocess, keychain access, HTTP call,
//! clock read or LLM call: every impure input lives in [`AnthropicCredFacts`].
//! Byte-parity fixtures live in `migration/fixtures/anthropic_credentials.json`
//! (recorded by `migration/gen_anthropic_credentials_fixtures.py`).
//!
//! # Classification of the 47 Python defs (honest PARTIAL ledger)
//!
//! Already ported in [`crate::auth`] (NOT duplicated here): `_is_oauth_token`
//! (`auth::is_oauth_token`), `is_native_anthropic_host`,
//! `anthropic_route_is_oauth`, `_fingerprint` (`auth::fingerprint`),
//! `_spent_rotation_sidecar_path`, `spent_rotation_source_path`,
//! `_claude_oauth_record`, `claude_code_credentials_path`,
//! `is_claude_code_token_valid`, `is_terminal_anthropic_refresh_error`.
//!
//! Ported here as real pure decision cores:
//!   * `_decode_keychain_attr`             → [`decode_keychain_attr`]
//!   * `_keychain_mirror_command`          → [`keychain_mirror_command`]
//!   * `_merge_keychain_credential_payload`→ [`merge_keychain_credential_payload`]
//!   * `_oauth_token_state`                → [`oauth_token_state`] (clock injected)
//!   * `_oauth_http_error`                 → [`oauth_http_error`] (body injected)
//!   * `AnthropicOAuthError.relogin_required` → part of [`OAuthErrorState`]
//!   * `read_claude_code_credentials`      → [`select_claude_code_credentials`]
//!   * `_write_claude_code_credentials`    → [`merge_credentials_payload`]
//!   * `_prefer_refreshable_claude_code_token` → [`prefer_refreshable_token`]
//!   * `_available_anthropic_token`        → [`available_token`]
//!   * `native_anthropic_fallback_token`   → [`native_fallback_token`]
//!   * `_resolve_claude_code_token_from_credentials` → [`resolve_claude_code_token_decision`]
//!
//! Side-effect-only — NOT ported (they own real I/O/state and are not pure):
//! `_getenv`, `_first_env`, `_load_json_if_exists`, `_atomic_write_private_json`,
//! `_commit_private_json`, `_read_spent_rotation_sidecar`,
//! `_append_spent_rotation_sidecar`, `mark_rotation_consumed_uncommitted`,
//! `is_rotation_consumed_uncommitted`, `_find_claude_code_keychain_item`,
//! `_read_claude_code_keychain_payload`, `_read_claude_code_credentials_from_keychain`,
//! `_read_claude_code_credentials_from_file`, `_post_oauth_token`,
//! `refresh_anthropic_oauth_pure`, `_refresh_oauth_token`,
//! `_mirror_claude_code_credentials_to_keychain`, `_resolve_anthropic_pool_token`,
//! `resolve_anthropic_token`, `run_oauth_setup_token`, `_get_hermes_oauth_file`,
//! `_root_hermes_oauth_file`, `_generate_pkce` (random),
//! `run_hermes_oauth_login_pure` (interactive PKCE),
//! `read_hermes_oauth_credentials`, `_write_hermes_oauth_credentials`.
//!
//! Two tiny sidecar payload cores ([`spent_fingerprints_from`],
//! [`spent_rotation_payload`]) are lifted by inspection from the two
//! side-effectful sidecar helpers; they are unit-tested here but NOT part of the
//! fixture replay because the Python originals cannot be called without a file.
//!
//! # PARTIAL gaps (documented, not fabricated)
//!
//! * `bytes.fromhex` accepts embedded ASCII whitespace and Python `int()` is
//!   unbounded; the Rust ports handle whitespace and saturate at `i64` bounds.
//! * `py_compact_json` mirrors `json.dumps(..., separators=(",", ":"),
//!   ensure_ascii=True)` for the JSON shapes the fixtures use (objects/arrays of
//!   strings, numbers, bools, null). Python's `str()` repr of arrays/objects is
//!   not reproduced; no fixture feeds one to the error-code fields.
//! * The Python clock is `int(time.time() * 1000)`; Rust takes integer
//!   milliseconds directly, so a fractional-millisecond clock is not modelled.
//! * Non-numeric `expiresAt` / `expires_in` and non-string OAuth `error` fields
//!   default rather than raise; every recorded case uses the supported shapes.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{Value, json};

/// `anthropic_credentials._OAUTH_CLIENT_ID` — pinned public client id.
pub const OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// `anthropic_credentials._CLAUDE_CODE_KEYCHAIN_SERVICE`.
pub const CLAUDE_CODE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
/// `anthropic_credentials._OAUTH_GRANT_DEAD_CODES` (RFC 6749 §5.2 + reuse detection).
pub const OAUTH_GRANT_DEAD_CODES: [&str; 3] =
    ["invalid_grant", "invalid_token", "refresh_token_reused"];
/// `anthropic_credentials._SPENT_ROTATION_MAX_TRACKED`.
pub const SPENT_ROTATION_MAX_TRACKED: usize = 64;

/// `_oauth_token_state` output. Fields stay raw [`Value`]s because Python
/// `dict.get` returns its default only for a *missing* key: an explicit JSON
/// `null` stays null (see the `token-state-null-refresh` fixture case).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OAuthTokenState {
    pub access_token: Value,
    pub refresh_token: Value,
    pub expires_at_ms: i64,
}

/// `_oauth_http_error` + `AnthropicOAuthError.relogin_required` output.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OAuthErrorState {
    pub status: i64,
    pub code: String,
    pub description: String,
    pub message: String,
    pub relogin_required: bool,
    /// `is_terminal_anthropic_refresh_error`: dead grant *and* the exception
    /// really is an `AnthropicOAuthError` (the `error_is_oauth` injected fact).
    pub terminal: bool,
}

/// Every injected fact the ported cores need. Missing/null values take the
/// Python default (keyword default, `""`, `0`, `{}`, `None` or `false`) so
/// `from_value(&json!({}))` evaluates to the same defaults as Python.
#[derive(Debug, Clone, PartialEq)]
pub struct AnthropicCredFacts {
    pub now_ms: i64,

    // `_decode_keychain_attr` — already-parsed regex group values.
    pub kc_attr_hex: Option<String>,
    pub kc_attr_text: Option<String>,

    // `_keychain_mirror_command`.
    pub mirror_account: String,
    pub mirror_payload: Value,

    // `_merge_keychain_credential_payload` + `_write_claude_code_credentials`.
    pub keychain_existing: Value,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub creds_file_existing: Value,
    pub scopes: Option<Vec<String>>,

    // `_oauth_token_state`.
    pub token_result: Value,
    pub fallback_refresh_token: String,

    // `_oauth_http_error` / `is_terminal_anthropic_refresh_error`.
    pub error_status: i64,
    pub error_body: String,
    pub error_what: String,
    pub error_is_oauth: bool,

    // `read_claude_code_credentials` selection core.
    pub adopt_external_logins: bool,
    pub kc_creds: Option<Value>,
    pub file_creds: Option<Value>,
    pub kc_valid: bool,
    pub file_valid: bool,

    // `_prefer_refreshable_claude_code_token`.
    pub env_token: String,
    pub creds_has_refresh: bool,
    pub cc_resolved_token: Option<String>,

    // `_available_anthropic_token`.
    pub pool_token: Option<String>,
    pub token_model: Option<String>,
    pub token_blocked: bool,

    // `native_anthropic_fallback_token` (host match injected).
    pub native_base_url: Option<String>,
    pub native_azure_host: bool,
    pub native_resolved_token: Option<String>,

    // `_resolve_claude_code_token_from_credentials`.
    pub cc_spent: bool,
    pub cc_access_token: Option<String>,
    pub cc_refreshed: Option<String>,
}

impl AnthropicCredFacts {
    /// Parse a recorded fact object. Every optional fact falls back to the
    /// Python default; no `unwrap`/`expect` is used on this path.
    pub fn from_value(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let text_or = |key: &str| text(key).unwrap_or_default();
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let number = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        let object = |key: &str| {
            value
                .get(key)
                .filter(|value| value.is_object())
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
        };
        let opt_object = |key: &str| value.get(key).filter(|value| value.is_object()).cloned();
        let strings = |key: &str| -> Option<Vec<String>> {
            value.get(key).and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
        };
        Self {
            now_ms: number("now_ms"),
            kc_attr_hex: text("kc_attr_hex"),
            kc_attr_text: text("kc_attr_text"),
            mirror_account: text_or("mirror_account"),
            mirror_payload: object("mirror_payload"),
            keychain_existing: object("keychain_existing"),
            access_token: text_or("access_token"),
            refresh_token: text_or("refresh_token"),
            expires_at_ms: number("expires_at_ms"),
            creds_file_existing: object("creds_file_existing"),
            scopes: strings("scopes"),
            token_result: object("token_result"),
            fallback_refresh_token: text_or("fallback_refresh_token"),
            error_status: number("error_status"),
            error_body: text_or("error_body"),
            error_what: text_or("error_what"),
            error_is_oauth: flag_or_true(value, "error_is_oauth"),
            adopt_external_logins: flag_or_true(value, "adopt_external_logins"),
            kc_creds: opt_object("kc_creds"),
            file_creds: opt_object("file_creds"),
            kc_valid: flag("kc_valid"),
            file_valid: flag("file_valid"),
            env_token: text_or("env_token"),
            creds_has_refresh: flag("creds_has_refresh"),
            cc_resolved_token: text("cc_resolved_token"),
            pool_token: text("pool_token"),
            token_model: text("token_model"),
            token_blocked: flag("token_blocked"),
            native_base_url: text("native_base_url"),
            native_azure_host: flag("native_azure_host"),
            native_resolved_token: text("native_resolved_token"),
            cc_spent: flag("cc_spent"),
            cc_access_token: text("cc_access_token"),
            cc_refreshed: text("cc_refreshed"),
        }
    }
}

/// Booleans whose Python default is `True` (the generator always records them,
/// but an omitted fact must still behave like the Python default).
fn flag_or_true(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(true)
}

/// All twelve outputs over one injected fact bundle, used for byte-parity replay.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnthropicCredVerdict {
    pub keychain_attr: String,
    pub mirror_argv: Vec<String>,
    pub mirror_stdin: String,
    pub keychain_merge: Value,
    pub token_state: OAuthTokenState,
    pub oauth_error: OAuthErrorState,
    pub selected_credential: Option<Value>,
    pub creds_file_merge: Value,
    pub preferred_token: Option<String>,
    pub available_token: Option<String>,
    pub fallback_token: String,
    pub resolved_cc_token: Option<String>,
}

// ── `_decode_keychain_attr` ────────────────────────────────────────────────────

/// Literal port of `_decode_keychain_attr` over the two named groups of
/// `_KEYCHAIN_ATTR`: a hex group is `bytes.fromhex(...).decode("utf-8")`
/// (`""` on a hex/UTF-8 error), otherwise the quoted text group is returned.
/// A missing match (`None`) is `""`.
pub fn decode_keychain_attr(hex_group: Option<&str>, text_group: Option<&str>) -> String {
    // Fixtures store the whole regex match: strip the `0x` prefix / quotes so
    // the inputs behave like the named groups Python passes to the helper.
    let hex_group = hex_group.map(|hex| hex.strip_prefix("0x").unwrap_or(hex));
    let text_group = text_group.and_then(|text| {
        text.strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
    });
    if let Some(hex) = hex_group.filter(|h| !h.is_empty()) {
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        let mut pending: Option<u8> = None;
        for byte in hex.bytes() {
            if byte.is_ascii_whitespace() {
                continue;
            }
            let Some(nibble) = (byte as char).to_digit(16) else {
                return String::new();
            };
            match pending {
                None => pending = Some(nibble as u8),
                Some(high) => {
                    bytes.push((high << 4) | nibble as u8);
                    pending = None;
                }
            }
        }
        if pending.is_some() {
            return String::new();
        }
        return String::from_utf8(bytes).unwrap_or_default();
    }
    text_group.unwrap_or("").to_string()
}

// ── `_keychain_mirror_command` ─────────────────────────────────────────────────

/// `json.dumps(payload, separators=(",", ":"), ensure_ascii=True)` for the
/// JSON shapes used here. `serde_json` already emits compact JSON; converting
/// non-ASCII to `\uXXXX` (with surrogate pairs) reproduces Python's ASCII-only
/// output byte-for-byte.
fn py_compact_json(payload: &Value) -> String {
    ensure_ascii(&payload.to_string())
}

fn ensure_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let code = ch as u32;
            if code <= 0xFFFF {
                out.push_str(&format!("\\u{code:04x}"));
            } else {
                let v = code - 0x10000;
                let high = 0xD800 + (v >> 10);
                let low = 0xDC00 + (v & 0x3FF);
                out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
            }
        }
    }
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Port of `_keychain_mirror_command`: the secret payload never sits on argv —
/// it is hex-encoded on the `security -i` stdin line with `-X`.
pub fn keychain_mirror_command(account: &str, payload: &Value) -> Vec<String> {
    vec![
        "security".to_string(),
        "-i".to_string(),
        format!(
            "add-generic-password -U -a {} -s {} -X {}\n",
            quoted(account),
            quoted(CLAUDE_CODE_KEYCHAIN_SERVICE),
            hex_encode(py_compact_json(payload).as_bytes())
        ),
    ]
}

/// Split [`keychain_mirror_command`] into the argv and stdin halves recorded
/// by the fixture. Splitting is infallible (the helper always returns 2 items).
pub fn mirror_parts(account: &str, payload: &Value) -> (Vec<String>, String) {
    let mut parts = keychain_mirror_command(account, payload);
    let stdin = parts.pop().unwrap_or_default();
    (parts, stdin)
}

// ── `_oauth_token_state` ───────────────────────────────────────────────────────

/// Port of `_oauth_token_state` with the clock injected as integer
/// milliseconds. Missing keys take Python's `dict.get` defaults; explicit JSON
/// `null` is preserved.
pub fn oauth_token_state(
    result: &Value,
    fallback_refresh_token: &str,
    now_ms: i64,
) -> OAuthTokenState {
    let access_token = result
        .get("access_token")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let refresh_token = result
        .get("refresh_token")
        .cloned()
        .unwrap_or_else(|| Value::String(fallback_refresh_token.to_string()));
    let expires_in = result
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    OAuthTokenState {
        access_token,
        refresh_token,
        expires_at_ms: now_ms.saturating_add(expires_in.saturating_mul(1000)),
    }
}

// ── `_oauth_http_error` / `relogin_required` ───────────────────────────────────

/// Python `str()` for the scalar error fields of an OAuth body.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        // Python's repr of containers is deliberately not synthesised.
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

fn body_field(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .filter(|value| !value.is_null())
        .map(py_str)
        .unwrap_or_default()
}

/// `_oauth_http_error` over an injected status/body plus the two error
/// predicates (`AnthropicOAuthError.relogin_required` and
/// `is_terminal_anthropic_refresh_error`) with the exception type injected.
pub fn oauth_http_error(status: i64, body: &str, what: &str, is_oauth: bool) -> OAuthErrorState {
    let (code, description) =
        match serde_json::from_str::<Value>(if body.is_empty() { "{}" } else { body }) {
            Ok(payload) if payload.is_object() => (
                body_field(&payload, "error"),
                body_field(&payload, "error_description"),
            ),
            _ => (String::new(), String::new()),
        };
    let relogin_required =
        matches!(status, 400 | 401) && OAUTH_GRANT_DEAD_CODES.contains(&code.as_str());
    let detail = if description.is_empty() {
        String::new()
    } else {
        format!(" ({description})")
    };
    let code_display = if code.is_empty() {
        "error"
    } else {
        code.as_str()
    };
    let message = format!("Anthropic token {what} failed: HTTP {status} {code_display}{detail}");
    OAuthErrorState {
        status,
        code,
        description,
        message,
        relogin_required,
        terminal: is_oauth && relogin_required,
    }
}

// ── `read_claude_code_credentials` selection core ─────────────────────────────

fn expires_of(creds: &Value) -> i64 {
    creds
        .get("expiresAt")
        .filter(|value| !value.is_null())
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// Port of `read_claude_code_credentials` after both readers and the validity
/// predicate have run: the adopt flag, the two credential dicts and the two
/// validity verdicts are all injected.
pub fn select_claude_code_credentials(
    adopt_external_logins: bool,
    kc_creds: Option<&Value>,
    file_creds: Option<&Value>,
    kc_valid: bool,
    file_valid: bool,
) -> Option<Value> {
    if !adopt_external_logins {
        return None;
    }
    // Python's `kc_creds or file_creds` treats an empty dict as absent.
    fn present(creds: Option<&Value>) -> Option<&Value> {
        creds.filter(|value| {
            !value.is_null() && !value.as_object().is_some_and(|map| map.is_empty())
        })
    }
    match (present(kc_creds), present(file_creds)) {
        (None, None) => None,
        (Some(kc), None) => Some(kc.clone()),
        (None, Some(file)) => Some(file.clone()),
        (Some(kc), Some(file)) => {
            if kc_valid != file_valid {
                if kc_valid {
                    Some(kc.clone())
                } else {
                    Some(file.clone())
                }
            } else if expires_of(kc) >= expires_of(file) {
                Some(kc.clone())
            } else {
                Some(file.clone())
            }
        }
    }
}

// ── `_merge_keychain_credential_payload` / `_write_claude_code_credentials` ────

/// Literal port of `_merge_keychain_credential_payload`: rotate the
/// `claudeAiOauth` token triple while preserving the surrounding metadata.
pub fn merge_keychain_credential_payload(
    existing: &Value,
    access_token: &str,
    refresh_token: &str,
    expires_at_ms: i64,
) -> Value {
    let mut merged = existing.clone();
    let mut oauth = existing
        .get("claudeAiOauth")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    oauth["accessToken"] = Value::String(access_token.to_string());
    oauth["refreshToken"] = Value::String(refresh_token.to_string());
    oauth["expiresAt"] = Value::from(expires_at_ms);
    merged["claudeAiOauth"] = oauth;
    merged
}

/// Port of the pure payload/scope merge inside `_write_claude_code_credentials`
/// (the atomic private write and keychain mirror are the caller's job).
pub fn merge_credentials_payload(
    existing: &Value,
    access_token: &str,
    refresh_token: &str,
    expires_at_ms: i64,
    scopes: Option<&[String]>,
) -> Value {
    let mut result = existing.clone();
    let mut oauth = json!({
        "accessToken": access_token,
        "refreshToken": refresh_token,
        "expiresAt": expires_at_ms,
    });
    match scopes {
        Some(scopes) => {
            oauth["scopes"] = Value::Array(scopes.iter().cloned().map(Value::String).collect())
        }
        None => {
            if let Some(previous) = existing
                .get("claudeAiOauth")
                .and_then(|entry| entry.get("scopes"))
            {
                oauth["scopes"] = previous.clone();
            }
        }
    }
    result["claudeAiOauth"] = oauth;
    result
}

// ── resolution decision cores ──────────────────────────────────────────────────

/// Port of `_prefer_refreshable_claude_code_token` with the file resolver's
/// result injected. `creds_has_refresh` is `bool(creds.get("refreshToken"))`.
pub fn prefer_refreshable_token(
    env_token: &str,
    creds_has_refresh: bool,
    resolved: Option<&str>,
) -> Option<String> {
    if env_token.is_empty() || !crate::auth::is_oauth_token(env_token) || !creds_has_refresh {
        return None;
    }
    match resolved {
        Some(token) if token != env_token => Some(token.to_string()),
        _ => None,
    }
}

/// Port of `_available_anthropic_token` with the pool cooldown lookup injected.
/// An empty token or model short-circuits (diagnostics keep the token); a
/// blocked token resolves to `None` only on a model-aware call.
pub fn available_token(token: Option<&str>, model: Option<&str>, blocked: bool) -> Option<String> {
    match (token, model) {
        (Some(token), Some(model)) if !token.is_empty() && !model.is_empty() => {
            if blocked {
                None
            } else {
                Some(token.to_string())
            }
        }
        (token, _) => token.filter(|value| !value.is_empty()).map(str::to_string),
    }
}

/// Port of `native_anthropic_fallback_token` with `base_url_host_matches(...,
/// "azure.com")` and the token resolver injected. Azure Foundry rejects Claude
/// Code OAuth tokens, so it must fall back to its own key (never a borrowed one).
pub fn native_fallback_token(azure_host: bool, resolved: Option<&str>) -> String {
    if azure_host {
        String::new()
    } else {
        resolved.unwrap_or("").to_string()
    }
}

/// Port of `_resolve_claude_code_token_from_credentials` after the spent-file,
/// validity and refresh checks have been injected: a spent-but-uncommitted
/// token is refused, a valid one is used as-is, otherwise the refreshed token
/// is returned (`refreshed or None`).
pub fn resolve_claude_code_token_decision(
    spent: bool,
    valid: bool,
    access_token: Option<&str>,
    refreshed: Option<&str>,
) -> Option<String> {
    if spent {
        return None;
    }
    if valid {
        return access_token.map(str::to_string);
    }
    refreshed
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

// ── sidecar pure cores (lifted by inspection, unit-tested only) ────────────────

/// The set-extraction step of `_read_spent_rotation_sidecar`, returned sorted
/// for determinism (Python builds a `set`).
pub fn spent_fingerprints_from(raw: &Value) -> Vec<String> {
    let Some(list) = raw.get("fingerprints").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut unique: Vec<String> = list
        .iter()
        .filter_map(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();
    unique.sort();
    unique.dedup();
    unique
}

/// The merge/truncate step of `_append_spent_rotation_sidecar`:
/// `sorted(merged)[-_SPENT_ROTATION_MAX_TRACKED * 4:]`.
pub fn spent_rotation_payload(existing: &[String], new_fingerprints: &[String]) -> Vec<String> {
    let mut merged = spent_fingerprints_from(&json!({"fingerprints": existing}));
    for fingerprint in new_fingerprints {
        if !fingerprint.is_empty() && !merged.iter().any(|value| value == fingerprint) {
            merged.push(fingerprint.clone());
        }
    }
    merged.sort();
    merged.dedup();
    let keep = SPENT_ROTATION_MAX_TRACKED.saturating_mul(4);
    if merged.len() > keep {
        merged.drain(..merged.len() - keep);
    }
    merged
}

// ── full replay verdict ────────────────────────────────────────────────────────

/// Evaluate every ported decision over one injected fact bundle.
pub fn evaluate(facts: &AnthropicCredFacts) -> AnthropicCredVerdict {
    let (mirror_argv, mirror_stdin) = mirror_parts(&facts.mirror_account, &facts.mirror_payload);
    AnthropicCredVerdict {
        keychain_attr: decode_keychain_attr(
            facts.kc_attr_hex.as_deref(),
            facts.kc_attr_text.as_deref(),
        ),
        mirror_argv,
        mirror_stdin,
        keychain_merge: merge_keychain_credential_payload(
            &facts.keychain_existing,
            &facts.access_token,
            &facts.refresh_token,
            facts.expires_at_ms,
        ),
        token_state: oauth_token_state(
            &facts.token_result,
            &facts.fallback_refresh_token,
            facts.now_ms,
        ),
        oauth_error: oauth_http_error(
            facts.error_status,
            &facts.error_body,
            &facts.error_what,
            facts.error_is_oauth,
        ),
        selected_credential: select_claude_code_credentials(
            facts.adopt_external_logins,
            facts.kc_creds.as_ref(),
            facts.file_creds.as_ref(),
            facts.kc_valid,
            facts.file_valid,
        ),
        creds_file_merge: merge_credentials_payload(
            &facts.creds_file_existing,
            &facts.access_token,
            &facts.refresh_token,
            facts.expires_at_ms,
            facts.scopes.as_deref(),
        ),
        preferred_token: prefer_refreshable_token(
            &facts.env_token,
            facts.creds_has_refresh,
            facts.cc_resolved_token.as_deref(),
        ),
        available_token: available_token(
            facts.pool_token.as_deref(),
            facts.token_model.as_deref(),
            facts.token_blocked,
        ),
        fallback_token: native_fallback_token(
            facts.native_azure_host,
            facts.native_resolved_token.as_deref(),
        ),
        resolved_cc_token: resolve_claude_code_token_decision(
            facts.cc_spent,
            facts.kc_valid,
            facts.cc_access_token.as_deref(),
            facts.cc_refreshed.as_deref(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_value_defaults_match_python_optional_arguments() {
        let facts = AnthropicCredFacts::from_value(&Value::Null);
        // Both truthy-default flags keep Python's default when omitted.
        assert!(facts.adopt_external_logins);
        assert!(facts.error_is_oauth);
        assert_eq!(facts.now_ms, 0);
        assert!(facts.kc_attr_hex.is_none());
        assert!(facts.scopes.is_none());
        assert!(
            facts
                .token_result
                .as_object()
                .is_some_and(|map| map.is_empty())
        );
        let verdict = evaluate(&facts);
        assert_eq!(verdict.keychain_attr, "");
        assert_eq!(verdict.token_state.expires_at_ms, 3_600_000);
        assert!(!verdict.oauth_error.relogin_required);
        assert!(verdict.selected_credential.is_none());
        assert_eq!(verdict.fallback_token, "");
    }

    #[test]
    fn keychain_constants_and_command_shape() {
        assert_eq!(CLAUDE_CODE_KEYCHAIN_SERVICE, "Claude Code-credentials");
        assert_eq!(OAUTH_CLIENT_ID, "9d1c250a-e61b-44d9-88ed-5944d1962f5e");
        let (argv, stdin) = mirror_parts("acct", &json!({"k": "v"}));
        assert_eq!(argv, vec!["security".to_string(), "-i".to_string()]);
        assert!(
            stdin.starts_with(
                "add-generic-password -U -a \"acct\" -s \"Claude Code-credentials\" -X "
            )
        );
        assert!(stdin.ends_with('\n'));
    }

    #[test]
    fn dead_grant_predicate_and_token_fallback() {
        let error = oauth_http_error(400, r#"{"error":"invalid_grant"}"#, "refresh", true);
        assert!(error.relogin_required);
        assert!(error.terminal);
        let error = oauth_http_error(400, r#"{"error":"invalid_grant"}"#, "refresh", false);
        assert!(!error.terminal);
        let state = oauth_token_state(
            &json!({"access_token": "PLACEHOLDER"}),
            "PLACEHOLDER-FALLBACK",
            1000,
        );
        assert_eq!(
            state.refresh_token,
            Value::String("PLACEHOLDER-FALLBACK".into())
        );
        assert_eq!(state.expires_at_ms, 3_601_000);
    }

    #[test]
    fn sidecar_cores_sort_dedup_and_truncate() {
        assert_eq!(
            spent_fingerprints_from(&json!({"fingerprints": ["b", "a", "", 3]})),
            vec!["a".to_string(), "b".to_string()]
        );
        let many: Vec<String> = (0..300).map(|i| format!("fp-{i:03}")).collect();
        let payload = spent_rotation_payload(&many, &["fp-299".to_string(), "new".to_string()]);
        assert_eq!(payload.len(), SPENT_ROTATION_MAX_TRACKED * 4);
        assert!(payload.contains(&"new".to_string()));
    }
}
