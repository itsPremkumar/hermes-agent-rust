//! Pure auth-flow state machines (F3-Auth).
//!
//! A side-effect-free port of the *shape* of Hermes' device-code / PKCE login
//! flows and their credential-selection rules. Every external fact (the HTTP
//! response, the wall clock, an expiry timestamp, a stored credential) is a
//! caller-supplied value: there are no env reads, no filesystem reads, no
//! `SystemTime` calls and no network in this module. The `TokenEndpoint` trait
//! is the single injection seam — [`NoTokenEndpoint`] fails closed (no token is
//! ever minted) and [`SinkTokenEndpoint`] replays pre-recorded responses.
//!
//! Python owners: `providers/base.py` (`auth_type` taxonomy),
//! `hermes_cli/auth_device_flow.py` (PKCE verifier/challenge, device-token body,
//! poll outcomes), `hermes_cli/auth_codex_browser.py` (authorize URL + exchange
//! body), `hermes_cli/auth_error_copy.py` (`is_device_code_expired`), and
//! `hermes_cli/auth.py::resolve_provider` / `_is_expiring` (credential rung
//! order and refresh skew). Fixture parity lives in `tests/auth_flow_parity.rs`.

#![forbid(unsafe_code)]

use std::cell::Cell;

use serde_json::{Value, json};

use crate::auth::sha256_digest;

/// `providers/base.py::ProviderProfile.auth_type` taxonomy. `plugin-defined`
/// is the Python wire spelling for [`AuthMode::PluginDefined`]; `vertex` is the
/// explicit GCP Vertex identity (Python's `external_process` is intentionally
/// out of this pure flow set and fails closed in [`AuthMode::parse`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    ApiKey,
    OAuthDeviceCode,
    OAuthExternal,
    AwsSdk,
    Vertex,
    PluginDefined,
}

impl AuthMode {
    /// Parse an `auth_type` string; unrecognized values fail closed (`None`).
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value.unwrap_or("").trim().to_lowercase().as_str() {
            "api_key" => Some(Self::ApiKey),
            "oauth_device_code" => Some(Self::OAuthDeviceCode),
            "oauth_external" => Some(Self::OAuthExternal),
            "aws_sdk" => Some(Self::AwsSdk),
            "vertex" => Some(Self::Vertex),
            "plugin-defined" | "plugin_defined" => Some(Self::PluginDefined),
            _ => None,
        }
    }

    /// Canonical Python wire spelling (round-trips through [`Self::parse`]).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::OAuthDeviceCode => "oauth_device_code",
            Self::OAuthExternal => "oauth_external",
            Self::AwsSdk => "aws_sdk",
            Self::Vertex => "vertex",
            Self::PluginDefined => "plugin-defined",
        }
    }
}

/// `hermes_cli.auth_constants.DEVICE_CODE_GRANT_TYPE` (RFC 8628 §3.4).
pub const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A token-endpoint request: the URL plus the form fields, kept as an ordered
/// JSON object so byte-exact replay matches Python's `dict` insertion order.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenRequest {
    pub url: String,
    pub body: Value,
}

/// An injected HTTP result. `status == 0` with a null body is the fail-closed
/// sentinel produced by [`NoTokenEndpoint`] and by an exhausted sink.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenResponse {
    pub status: u16,
    pub body: Value,
}

/// The only external-fact seam. Implementations never perform real I/O here.
pub trait TokenEndpoint {
    fn post(&self, request: &TokenRequest) -> TokenResponse;
}

/// Fail-closed default: no HTTP, so no token can ever be minted.
pub struct NoTokenEndpoint;

impl TokenEndpoint for NoTokenEndpoint {
    fn post(&self, _request: &TokenRequest) -> TokenResponse {
        TokenResponse {
            status: 0,
            body: Value::Null,
        }
    }
}

/// Replays a queue of pre-recorded responses (one per `post`). Once exhausted
/// it fails closed just like [`NoTokenEndpoint`].
pub struct SinkTokenEndpoint {
    responses: Vec<TokenResponse>,
    next: Cell<usize>,
}

impl SinkTokenEndpoint {
    pub fn new(responses: Vec<TokenResponse>) -> Self {
        Self {
            responses,
            next: Cell::new(0),
        }
    }

    pub fn once(response: TokenResponse) -> Self {
        Self::new(vec![response])
    }
}

impl TokenEndpoint for SinkTokenEndpoint {
    fn post(&self, _request: &TokenRequest) -> TokenResponse {
        let index = self.next.get();
        self.next.set(index.saturating_add(1));
        self.responses.get(index).cloned().unwrap_or(TokenResponse {
            status: 0,
            body: Value::Null,
        })
    }
}

/// `urllib.parse.quote_plus` for the unreserved set plus a `+` for spaces.
fn quote_plus(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(*byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `urllib.parse.urlencode` with insertion-order-preserving pairs.
fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Pure `f"{base}?{urlencode(params)}"`, matching
/// `hermes_cli/auth_codex_browser._codex_browser_authorize_url`.
pub fn build_authorize_url(base: &str, params: &[(&str, &str)]) -> String {
    let base = base.trim_end_matches('?');
    if params.is_empty() {
        return base.to_string();
    }
    format!("{base}?{}", form_encode(params))
}

/// Base64url without padding: `base64.urlsafe_b64encode(...).rstrip(b"=")`.
fn base64url(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((data.len() * 4).div_ceil(3));
    let mut index = 0;
    while index + 3 <= data.len() {
        let n = (u32::from(data[index]) << 16)
            | (u32::from(data[index + 1]) << 8)
            | u32::from(data[index + 2]);
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        out.push(ALPHABET[(n & 63) as usize] as char);
        index += 3;
    }
    match data.len() - index {
        1 => {
            let n = u32::from(data[index]) << 16;
            out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
            out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        }
        2 => {
            let n = (u32::from(data[index]) << 16) | (u32::from(data[index + 1]) << 8);
            out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
            out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
            out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        }
        _ => {}
    }
    out
}

/// `hermes_cli.auth_device_flow._pkce_code_challenge`: `BASE64URL(SHA-256(verifier))`.
pub fn pkce_challenge(verifier: &str) -> String {
    base64url(&sha256_digest(verifier.as_bytes()))
}

/// Outcome of interpreting one token-endpoint response. Pure: no state, no I/O.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenOutcome {
    Success {
        access_token: String,
        refresh_token: Option<String>,
        expires_in: Option<i64>,
    },
    Pending,
    SlowDown,
    Denied {
        error: String,
    },
    Expired,
    Invalid,
}

/// Shared response interpreter. A 200 with a truthy `access_token` succeeds;
/// otherwise RFC 8628 error codes classify the poll (mirrors
/// `hermes_cli/auth_device_flow._poll_device_token_generic`).
pub fn parse_token_response(response: &TokenResponse) -> TokenOutcome {
    if response.status != 200 {
        let error = response
            .body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("");
        return match error {
            "authorization_pending" => TokenOutcome::Pending,
            "slow_down" => TokenOutcome::SlowDown,
            "expired_token" | "device_code_timeout" => TokenOutcome::Expired,
            "access_denied" => TokenOutcome::Denied {
                error: error.to_string(),
            },
            _ => TokenOutcome::Invalid,
        };
    }
    let Some(access_token) = response.body.get("access_token").and_then(Value::as_str) else {
        return TokenOutcome::Invalid;
    };
    if access_token.is_empty() {
        return TokenOutcome::Invalid;
    }
    TokenOutcome::Success {
        access_token: access_token.to_string(),
        refresh_token: response
            .body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string),
        expires_in: response
            .body
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|secs| *secs > 0),
    }
}

/// `hermes_cli.auth._is_expiring` with the clock and expiry injected (ms).
/// A missing expiry always needs a refresh, matching Python's
/// `expires_epoch is None or expires_epoch <= now + skew`.
pub fn refresh_needed(expires_at_ms: Option<i64>, now_ms: i64, skew_ms: i64) -> bool {
    match expires_at_ms {
        None => true,
        Some(expires) => i128::from(expires) <= i128::from(now_ms) + i128::from(skew_ms),
    }
}

/// `hermes_cli.auth_error_copy.is_device_code_expired` on injected attributes.
pub fn is_device_code_expired(code: Option<&str>, oauth_error_code: Option<&str>) -> bool {
    matches!(code, Some("device_code_timeout" | "timeout"))
        || oauth_error_code == Some("expired_token")
}

/// Rungs of `hermes_cli.auth.resolve_provider` / the API-key resolver: an env
/// key outranks an `auth.json` grant, which outranks a runtime-minted value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CredentialSource {
    Env = 0,
    AuthJson = 1,
    Runtime = 2,
}

impl CredentialSource {
    pub fn parse(value: &str) -> Option<Self> {
        match value
            .trim()
            .to_lowercase()
            .replace(&['-', ' '][..], "_")
            .as_str()
        {
            "env" => Some(Self::Env),
            "auth_json" => Some(Self::AuthJson),
            "runtime" => Some(Self::Runtime),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CredentialEntry<'a> {
    pub source: CredentialSource,
    pub value: &'a str,
}

/// First usable value by rung (ties keep the first entry). No env/fs reads.
pub fn credential_precedence<'a>(entries: &[CredentialEntry<'a>]) -> Option<CredentialEntry<'a>> {
    entries
        .iter()
        .filter(|entry| !entry.value.trim().is_empty())
        .min_by_key(|entry| entry.source)
        .cloned()
}

/// Injected facts for a device-code login. `now_ms` / `started_at_ms` replace
/// `time.monotonic()`; the endpoint (not this struct) supplies HTTP responses.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCodeFlow {
    pub client_id: String,
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub token_url: String,
    pub started_at_ms: i64,
    pub now_ms: i64,
    pub expires_in_secs: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeviceCodeState {
    Polling {
        polls: u32,
    },
    Approved {
        access_token: String,
        refresh_token: Option<String>,
        expires_at_ms: Option<i64>,
    },
    Denied {
        message: String,
    },
    Expired,
    Failed,
}

impl DeviceCodeFlow {
    /// The device flow's "authorize" step is the complete verification URI.
    pub fn build_authorize_url(&self) -> String {
        if self.verification_uri_complete.is_empty() {
            self.verification_uri.clone()
        } else {
            self.verification_uri_complete.clone()
        }
    }

    /// `hermes_cli/auth_device_flow._poll_for_token`'s POST body.
    pub fn build_token_request(&self) -> TokenRequest {
        TokenRequest {
            url: self.token_url.clone(),
            body: json!({
                "grant_type": DEVICE_CODE_GRANT_TYPE,
                "client_id": self.client_id,
                "device_code": self.device_code,
            }),
        }
    }

    pub fn parse_token_response(&self, response: &TokenResponse) -> TokenOutcome {
        parse_token_response(response)
    }

    /// One pure step. Terminal states are stable; an expired deadline short-
    /// circuits before the endpoint is consulted (fail closed).
    pub fn next_step(
        &self,
        state: &DeviceCodeState,
        endpoint: &dyn TokenEndpoint,
    ) -> DeviceCodeState {
        let polls = match state {
            DeviceCodeState::Polling { polls } => *polls,
            DeviceCodeState::Approved { .. }
            | DeviceCodeState::Denied { .. }
            | DeviceCodeState::Expired
            | DeviceCodeState::Failed => return state.clone(),
        };
        let deadline = i128::from(self.started_at_ms) + i128::from(self.expires_in_secs) * 1000;
        if self.expires_in_secs <= 0 || i128::from(self.now_ms) >= deadline {
            return DeviceCodeState::Expired;
        }
        let response = endpoint.post(&self.build_token_request());
        match self.parse_token_response(&response) {
            TokenOutcome::Success {
                access_token,
                refresh_token,
                expires_in,
            } => DeviceCodeState::Approved {
                access_token,
                refresh_token,
                expires_at_ms: expires_in
                    .map(|secs| self.now_ms.saturating_add(secs.saturating_mul(1000))),
            },
            TokenOutcome::Pending | TokenOutcome::SlowDown => DeviceCodeState::Polling {
                polls: polls.saturating_add(1),
            },
            TokenOutcome::Expired => DeviceCodeState::Expired,
            TokenOutcome::Denied { error } => DeviceCodeState::Denied { message: error },
            TokenOutcome::Invalid => DeviceCodeState::Failed,
        }
    }
}

/// Injected facts for an authorization-code + PKCE login.
#[derive(Debug, Clone, PartialEq)]
pub struct PkceFlow {
    pub client_id: String,
    pub authorize_base_url: String,
    pub token_url: String,
    pub redirect_uri: String,
    pub scope: String,
    pub state: String,
    pub code_challenge: String,
    pub code_verifier: String,
    pub authorization_code: String,
    pub received_state: String,
    pub received_at_ms: i64,
    /// Anthropic's exchange also carries `state`; Codex's does not.
    pub include_state: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PkceState {
    AwaitingCode,
    Exchanged {
        access_token: String,
        refresh_token: Option<String>,
        expires_at_ms: Option<i64>,
    },
    Failed,
}

impl PkceFlow {
    /// `hermes_cli/auth_codex_browser._codex_browser_authorize_url` (order matters).
    pub fn build_authorize_url(&self) -> String {
        build_authorize_url(
            &self.authorize_base_url,
            &[
                ("response_type", "code"),
                ("client_id", &self.client_id),
                ("redirect_uri", &self.redirect_uri),
                ("scope", &self.scope),
                ("code_challenge", &self.code_challenge),
                ("code_challenge_method", "S256"),
                ("id_token_add_organizations", "true"),
                ("state", &self.state),
            ],
        )
    }

    /// `_codex_browser_exchange_code` body, with the Anthropic `state` extension.
    pub fn build_token_request(&self) -> TokenRequest {
        let mut body = json!({
            "grant_type": "authorization_code",
            "code": self.authorization_code,
            "redirect_uri": self.redirect_uri,
            "client_id": self.client_id,
            "code_verifier": self.code_verifier,
        });
        if self.include_state {
            if let Some(map) = body.as_object_mut() {
                let _ = map.insert(
                    "state".to_string(),
                    Value::String(self.received_state.clone()),
                );
            }
        }
        TokenRequest {
            url: self.token_url.clone(),
            body,
        }
    }

    /// RFC 6749 §10.12 CSRF guard: a missing or mismatched state fails closed.
    pub fn csrf_valid(&self) -> bool {
        !self.state.is_empty() && self.state == self.received_state
    }

    pub fn parse_token_response(&self, response: &TokenResponse) -> TokenOutcome {
        parse_token_response(response)
    }

    /// One pure step from `AwaitingCode` to `Exchanged` / `Failed`.
    pub fn next_step(&self, state: &PkceState, endpoint: &dyn TokenEndpoint) -> PkceState {
        match state {
            PkceState::Exchanged { .. } | PkceState::Failed => state.clone(),
            PkceState::AwaitingCode => {
                if !self.csrf_valid() || self.authorization_code.is_empty() {
                    return PkceState::Failed;
                }
                let response = endpoint.post(&self.build_token_request());
                match self.parse_token_response(&response) {
                    TokenOutcome::Success {
                        access_token,
                        refresh_token,
                        expires_in,
                    } => PkceState::Exchanged {
                        access_token,
                        refresh_token,
                        expires_at_ms: expires_in.map(|secs| {
                            self.received_at_ms
                                .saturating_add(secs.saturating_mul(1000))
                        }),
                    },
                    _ => PkceState::Failed,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_python_and_is_stable() {
        assert_eq!(
            pkce_challenge("abc"),
            "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0"
        );
        assert_eq!(pkce_challenge("abc"), pkce_challenge("abc"));
    }

    #[test]
    fn token_shapes_and_precedence_are_pure() {
        assert!(AuthMode::parse(Some(" plugin-defined ")) == Some(AuthMode::PluginDefined));
        assert_eq!(AuthMode::parse(Some("external_process")), None);
        assert!(refresh_needed(None, 0, 0));
        assert!(!refresh_needed(Some(10_000), 0, 0));
        assert!(refresh_needed(Some(10_000), 0, 10_000));
        assert!(is_device_code_expired(Some("timeout"), None));
        assert!(!is_device_code_expired(None, Some("access_denied")));
    }

    #[test]
    fn fail_closed_sink_and_state_transitions() {
        let mut flow = DeviceCodeFlow {
            client_id: "cid".into(),
            device_code: "dev".into(),
            user_code: "USER".into(),
            verification_uri: "https://example.test/device".into(),
            verification_uri_complete: "https://example.test/device?code=USER".into(),
            token_url: "https://example.test/token".into(),
            started_at_ms: 0,
            now_ms: 1_000,
            expires_in_secs: 60,
        };
        let pending: TokenResponse = TokenResponse {
            status: 400,
            body: json!({"error": "authorization_pending"}),
        };
        let success: TokenResponse = TokenResponse {
            status: 200,
            body: json!({"access_token": "tok", "refresh_token": "r", "expires_in": 60}),
        };
        let sink = SinkTokenEndpoint::new(vec![pending, success]);
        let state = DeviceCodeState::Polling { polls: 0 };
        let state = flow.next_step(&state, &sink);
        assert_eq!(state, DeviceCodeState::Polling { polls: 1 });
        let state = flow.next_step(&state, &sink);
        assert!(matches!(state, DeviceCodeState::Approved { .. }));
        // Exhausted sink fails closed; terminal states never call it again.
        assert_eq!(flow.next_step(&state, &sink), state);

        // NoTokenEndpoint never mints a token.
        flow.now_ms = 0;
        assert_eq!(
            flow.next_step(&DeviceCodeState::Polling { polls: 0 }, &NoTokenEndpoint),
            DeviceCodeState::Failed
        );
        // A closed deadline short-circuits to Expired without touching the sink.
        flow.now_ms = 60_000;
        assert_eq!(
            flow.next_step(&DeviceCodeState::Polling { polls: 0 }, &sink),
            DeviceCodeState::Expired
        );
    }

    #[test]
    fn pkce_csrf_guard_and_exchange() {
        let flow = PkceFlow {
            client_id: "cid".into(),
            authorize_base_url: "https://example.test/authorize".into(),
            token_url: "https://example.test/token".into(),
            redirect_uri: "http://127.0.0.1:1455/callback".into(),
            scope: "openid profile".into(),
            state: "expected".into(),
            code_challenge: pkce_challenge("verifier"),
            code_verifier: "verifier".into(),
            authorization_code: "code".into(),
            received_state: "wrong".into(),
            received_at_ms: 1_000,
            include_state: false,
        };
        let ok: TokenResponse = TokenResponse {
            status: 200,
            body: json!({"access_token": "tok"}),
        };
        assert_eq!(
            flow.next_step(
                &PkceState::AwaitingCode,
                &SinkTokenEndpoint::once(ok.clone())
            ),
            PkceState::Failed
        );
        let mut good = flow.clone();
        good.received_state = "expected".into();
        assert!(matches!(
            good.next_step(&PkceState::AwaitingCode, &SinkTokenEndpoint::once(ok)),
            PkceState::Exchanged { .. }
        ));
    }
}
