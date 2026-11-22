//! Pure device-code / token-exchange decisions (F3 device-flow extension).
//!
//! A side-effect-free extension of [`crate::auth_flow`] that models the *decision*
//! half of the Nous / Codex device-code login: interpret one token-endpoint poll,
//! grow the `slow_down` interval, shape the canonical token-exchange body and decide
//! whether a stored token needs a refresh. Every external fact (the wall clock, the
//! expiry, the JSON response, a stored scope set) is caller-supplied — there are no
//! env reads, no `SystemTime` calls and no network in this module.
//!
//! [`DeviceTokenEndpoint`] is the only seam; [`NoDeviceTokenEndpoint`] fails closed
//! (no token can ever be minted) and [`SinkDeviceTokenEndpoint`] replays pre-recorded
//! responses. Fixture parity lives in `tests/device_flow_parity.rs`, recorded by
//! `migration/gen_device_flow_fixtures.py`.
//!
//! Python owners: `hermes_cli/auth_device_flow.py` (`_request_device_code`,
//! `_poll_for_token`, `_poll_device_token_generic`), `hermes_cli/auth_nous.py`
//! (`_scope_values`, `_refresh_access_token`), `hermes_cli/auth_codex.py`
//! (`_codex_request_device_code`, `_codex_exchange_authorization_code`),
//! `tools/mcp_oauth_device.py` / `plugins/platforms/photon/auth.py` (`slow_down` +5s),
//! `hermes_cli/auth_constants.py` (grant type, scope, interval cap).
//!
//! Out of scope (still Python until an auth-transport wave): real HTTP polling with
//! sleeps/cancellation, token storage/rotation and the Policy deadline/HTTP retry
//! loop. Only the pure decisions above are ported.

#![forbid(unsafe_code)]

use std::cell::Cell;

use serde_json::{Value, json};

use crate::auth_flow::{DEVICE_CODE_GRANT_TYPE, refresh_needed};

/// `hermes_cli.auth_constants.NOUS_INFERENCE_INVOKE_SCOPE` — the scope an access
/// token must carry before it can be used for Nous inference.
pub const INFERENCE_INVOKE_SCOPE: &str = "inference:invoke";

/// `hermes_cli.auth_constants.DEVICE_AUTH_POLL_INTERVAL_CAP_SECONDS` (1s) in ms.
/// `_poll_for_token` clamps the requested interval with `max(1, min(interval, cap))`.
pub const POLL_INTERVAL_CAP_MS: i64 = 1_000;

/// RFC 8628 §3.5 / `tools/mcp_oauth_device.py:198` / `photon/auth.py:361`:
/// every `slow_down` grows the poll interval by five seconds.
pub const SLOW_DOWN_STEP_MS: i64 = 5_000;

/// `hermes_cli.auth_device_flow._poll_device_token_generic:401` caps the poll
/// interval at 30s; the +5s step is bounded by the same ceiling.
pub const SLOW_DOWN_INTERVAL_CAP_MS: i64 = 30_000;

/// Injected facts for a device-code login. The five decision fields (code, user
/// code, verification URI, expiry and interval) come from the device-code response;
/// `token_url` / `client_id` are the two extra injected facts the exchange body and
/// its endpoint need. Nothing here reads env, clock, filesystem or network.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCodeState {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at_ms: i64,
    pub interval_ms: i64,
    pub token_url: String,
    pub client_id: String,
}

/// Raw injected facts from the device-code endpoint, before expiry/interval
/// derivation. Grouping them keeps [`device_code_state_from_facts`] within the
/// clippy argument budget without losing any documented Python field.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCodeFacts<'a> {
    pub started_at_ms: i64,
    pub device_code: &'a str,
    pub user_code: &'a str,
    pub verification_uri: &'a str,
    pub token_url: &'a str,
    pub client_id: &'a str,
    pub expires_in_secs: i64,
    pub interval_secs: i64,
}

/// Build [`DeviceCodeState`] from the raw device-code response facts, mirroring
/// `_request_device_code` + `_poll_for_token`'s interval clamp. `started_at_ms`
/// replaces `time.monotonic()`, so construction stays pure.
pub fn device_code_state_from_facts(facts: &DeviceCodeFacts<'_>) -> DeviceCodeState {
    let interval = facts.interval_secs.max(1).saturating_mul(1_000);
    DeviceCodeState {
        device_code: facts.device_code.to_string(),
        user_code: facts.user_code.to_string(),
        verification_uri: facts.verification_uri.to_string(),
        expires_at_ms: facts
            .started_at_ms
            .saturating_add(facts.expires_in_secs.saturating_mul(1_000)),
        interval_ms: interval.min(POLL_INTERVAL_CAP_MS),
        token_url: facts.token_url.to_string(),
        client_id: facts.client_id.to_string(),
    }
}

/// The decision for one token-endpoint poll. `slow_down` is a `Pending` decision:
/// the caller grows the wait with [`slow_down_interval`] and polls again.
#[derive(Debug, Clone, PartialEq)]
pub enum PollDecision {
    Pending,
    Denied {
        error: String,
    },
    Expired,
    Success {
        access_token: String,
        refresh_token: Option<String>,
        expires_at_ms: Option<i64>,
    },
}

/// Pure interpreter for one token response body, mirroring
/// `_poll_device_token_generic` / `_codex_poll_authorization_code` / photon's
/// `poll_for_token`. The deadline is checked *first* (Python's
/// `while time.monotonic() < deadline` never polls past expiry). A JSON body with
/// `access_token` succeeds; RFC 8628 error codes classify the rest. An unknown
/// error, or a success-shaped body without a usable `access_token`, fails closed
/// as `Denied` because Python's `on_error` / `validate_success` raise there.
pub fn classify_poll(response: &Value, now_ms: i64, state: &DeviceCodeState) -> PollDecision {
    if now_ms >= state.expires_at_ms {
        return PollDecision::Expired;
    }
    let error = response.get("error").and_then(Value::as_str).unwrap_or("");
    match error {
        "authorization_pending" | "slow_down" => PollDecision::Pending,
        "expired_token" | "device_code_timeout" => PollDecision::Expired,
        "access_denied" => PollDecision::Denied {
            error: "access_denied".to_string(),
        },
        "" => {
            let Some(access_token) = response.get("access_token").and_then(Value::as_str) else {
                return PollDecision::Denied {
                    error: "missing_access_token".to_string(),
                };
            };
            if access_token.is_empty() {
                return PollDecision::Denied {
                    error: "missing_access_token".to_string(),
                };
            }
            PollDecision::Success {
                access_token: access_token.to_string(),
                refresh_token: response
                    .get("refresh_token")
                    .and_then(Value::as_str)
                    .filter(|token| !token.is_empty())
                    .map(str::to_string),
                expires_at_ms: response
                    .get("expires_in")
                    .and_then(Value::as_i64)
                    .filter(|secs| *secs > 0)
                    .map(|secs| now_ms.saturating_add(secs.saturating_mul(1_000))),
            }
        }
        other => PollDecision::Denied {
            error: other.to_string(),
        },
    }
}

/// `min(current + 5s, 30s)` — the RFC 8628 §3.5 `slow_down` step with
/// `_poll_device_token_generic`'s ceiling, saturating at both ends.
pub fn slow_down_interval(current_ms: i64) -> i64 {
    current_ms
        .max(0)
        .saturating_add(SLOW_DOWN_STEP_MS)
        .min(SLOW_DOWN_INTERVAL_CAP_MS)
}

/// Whether a stored Nous token must be refreshed. `refresh_needed` is the
/// `auth_flow` port of `hermes_cli.auth._is_expiring`; the added scope guard is
/// `hermes_cli.auth_nous._nous_invoke_jwt_status`'s
/// `NOUS_INFERENCE_INVOKE_SCOPE not in scopes` check. A token lacking the invoke
/// scope is never usable, regardless of its expiry.
pub fn refresh_decision(
    expires_at_ms: Option<i64>,
    now_ms: i64,
    skew_ms: i64,
    injected_scopes: &[&str],
) -> bool {
    if !injected_scopes.contains(&INFERENCE_INVOKE_SCOPE) {
        return true;
    }
    refresh_needed(expires_at_ms, now_ms, skew_ms)
}

/// A token-endpoint request: URL plus the canonical form body. Kept as an ordered
/// JSON object so replay matches Python's `dict` insertion order.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceTokenRequest {
    pub url: String,
    pub body: Value,
}

/// An injected token-endpoint result. `status == 0` with a null body is the
/// fail-closed sentinel of an exhausted sink or [`NoDeviceTokenEndpoint`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceTokenResponse {
    pub status: u16,
    pub body: Value,
}

/// The single external-fact seam. Implementations never perform real I/O here.
pub trait DeviceTokenEndpoint {
    fn post(&self, request: &DeviceTokenRequest) -> DeviceTokenResponse;
}

/// Fail-closed default: no HTTP, so no token can ever be minted.
pub struct NoDeviceTokenEndpoint;

impl DeviceTokenEndpoint for NoDeviceTokenEndpoint {
    fn post(&self, _request: &DeviceTokenRequest) -> DeviceTokenResponse {
        DeviceTokenResponse {
            status: 0,
            body: Value::Null,
        }
    }
}

/// Replays a queue of pre-recorded responses (one per `post`). Once exhausted it
/// fails closed just like [`NoDeviceTokenEndpoint`].
pub struct SinkDeviceTokenEndpoint {
    responses: Vec<DeviceTokenResponse>,
    next: Cell<usize>,
}

impl SinkDeviceTokenEndpoint {
    pub fn new(responses: Vec<DeviceTokenResponse>) -> Self {
        Self {
            responses,
            next: Cell::new(0),
        }
    }

    pub fn once(response: DeviceTokenResponse) -> Self {
        Self::new(vec![response])
    }
}

impl DeviceTokenEndpoint for SinkDeviceTokenEndpoint {
    fn post(&self, _request: &DeviceTokenRequest) -> DeviceTokenResponse {
        let index = self.next.get();
        self.next.set(index.saturating_add(1));
        self.responses
            .get(index)
            .cloned()
            .unwrap_or(DeviceTokenResponse {
                status: 0,
                body: Value::Null,
            })
    }
}

/// `_poll_for_token`'s POST body, with the device code injected explicitly so the
/// function stays pure (no read of a global or of the endpoint).
pub fn build_exchange_request(state: &DeviceCodeState, injected_code: &str) -> DeviceTokenRequest {
    DeviceTokenRequest {
        url: state.token_url.clone(),
        body: json!({
            "grant_type": DEVICE_CODE_GRANT_TYPE,
            "client_id": state.client_id,
            "device_code": injected_code,
        }),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn slow_down_step_is_bounded() {
        assert_eq!(slow_down_interval(0), 5_000);
        assert_eq!(slow_down_interval(25_000), 30_000);
        assert_eq!(slow_down_interval(60_000), 30_000);
    }

    #[test]
    fn unknown_and_empty_success_fail_closed() {
        let state = device_code_state_from_facts(&DeviceCodeFacts {
            started_at_ms: 0,
            device_code: "dev",
            user_code: "USER",
            verification_uri: "https://example.test/device",
            token_url: "https://example.test/token",
            client_id: "cid",
            expires_in_secs: 60,
            interval_secs: 5,
        });
        assert_eq!(
            classify_poll(&json!({"error": "server_error"}), 1_000, &state),
            PollDecision::Denied {
                error: "server_error".to_string()
            }
        );
        assert_eq!(
            classify_poll(&json!({"access_token": ""}), 1_000, &state),
            PollDecision::Denied {
                error: "missing_access_token".to_string()
            }
        );
    }

    #[test]
    fn fail_closed_and_replay_sink() {
        let request = DeviceTokenRequest {
            url: "https://example.test/token".to_string(),
            body: json!({}),
        };
        assert_eq!(
            NoDeviceTokenEndpoint.post(&request),
            DeviceTokenResponse {
                status: 0,
                body: Value::Null
            }
        );
        let sink = SinkDeviceTokenEndpoint::once(DeviceTokenResponse {
            status: 200,
            body: json!({"access_token": "tok"}),
        });
        assert_eq!(sink.post(&request).status, 200);
        assert_eq!(sink.post(&request).status, 0);
    }
}
