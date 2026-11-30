//! Live browser / CDP control behind an injected transport.
//!
//! This module is the executable half of [`crate::gateway_browser`]. The pure core owns every
//! allow/deny verdict (`cdp_target`, `url_safety`, `cdp_call`); this module only maps a closed set of
//! actions to CDP methods, assembles the facts the core consumes from the action parameters, obeys
//! the verdicts, and forwards admitted calls to a host-supplied [`BrowserTransport`].
//!
//! It never opens a socket, resolves a name, reads config/env/a clock, binds a profile scope or
//! writes to `~/.hermes`. The host owns WebSocket framing, endpoint discovery, target routing and
//! the bridge from this synchronous seam to its own async runtime.
//!
//! Fail-closed properties:
//! * [`BrowserRunner::default`] has **no transport** and refuses every action.
//! * Unknown actions, missing required parameters, stale/mismatched facts and zero result budget
//!   refuse before the transport is called.
//! * Results are serialized, URL-userinfo-redacted and deterministically bounded by an injected
//!   character cap; oversized payloads are truncated, never returned whole.
//! * Errors are a closed enum with static messages, so transport errors, URLs and credentials can
//!   never be echoed into tool output or logs.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gateway_browser::{BrowserSafetyFacts, BrowserSafetyVerdict, decide};

/// Result budget used when a caller does not inject one.
pub const DEFAULT_MAX_RESULT_CHARS: usize = 32_000;
/// Appended only when the serialized result exceeds the injected cap.
pub const TRUNCATION_MARKER: &str = "...[truncated]";
/// The complete action surface this runner recognises. Anything else is refused.
pub const SUPPORTED_ACTIONS: [&str; 6] = [
    "navigate",
    "click",
    "type",
    "screenshot",
    "extract",
    "evaluate",
];

// --------------------------------------------------------------------------- #
// Closed error vocabulary
// --------------------------------------------------------------------------- #

/// Every failure this module can report. There is deliberately no free-form detail slot: a host
/// transport error, a URL or a credential can never leak through this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserError {
    NoTransport,
    UnknownAction,
    MissingParam,
    MissingCapability,
    InvalidEndpoint,
    UnverifiedTargets,
    PrivatePage,
    OutOfScopeUrl,
    MetadataEndpoint,
    BlockedCall,
    TargetNotAllowed,
    ResultTooLarge,
    TransportFailed,
}

impl BrowserError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_browser_transport",
            Self::UnknownAction => "unknown_browser_action",
            Self::MissingParam => "missing_browser_param",
            Self::MissingCapability => "missing_browser_capability",
            Self::InvalidEndpoint => "invalid_cdp_endpoint",
            Self::UnverifiedTargets => "cdp_targets_unverified",
            Self::PrivatePage => "private_browser_page",
            Self::OutOfScopeUrl => "url_out_of_scope",
            Self::MetadataEndpoint => "metadata_endpoint",
            Self::BlockedCall => "cdp_call_blocked",
            Self::TargetNotAllowed => "browser_target_not_allowed",
            Self::ResultTooLarge => "browser_result_over_budget",
            Self::TransportFailed => "browser_transport_failed",
        }
    }
}

impl fmt::Display for BrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::error::Error for BrowserError {}

// --------------------------------------------------------------------------- #
// Injected transport and action/result shapes
// --------------------------------------------------------------------------- #

/// The only side-effecting seam. The host implements CDP-over-WebSocket behind this trait; this
/// module never dials an endpoint itself. An error is reported as a closed code, never as the
/// host's exception text.
pub trait BrowserTransport: Send + Sync {
    fn call(&self, method: &str, params: Value) -> Result<Value, BrowserError>;
}

/// One closed verb plus its CDP parameters. `params` must be a JSON object; action-specific fields
/// are the CDP ones (`url`, `expression`, `text`, `x`, `y`, ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserAction {
    pub action: String,
    #[serde(default)]
    pub params: Value,
}

impl BrowserAction {
    pub fn new(action: impl Into<String>, params: Value) -> Self {
        Self {
            action: action.into(),
            params,
        }
    }

    pub fn navigate(url: impl Into<String>) -> Self {
        Self::new("navigate", json!({ "url": url.into() }))
    }

    pub fn evaluate(expression: impl Into<String>) -> Self {
        Self::new(
            "evaluate",
            json!({ "expression": expression.into(), "returnByValue": true }),
        )
    }
}

/// A bounded, redacted result. `output` is the canonical serialized payload; parse it as JSON when
/// `truncated` is false. When truncated it is a deterministic prefix plus [`TRUNCATION_MARKER`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserResult {
    pub action: String,
    pub method: String,
    pub output: String,
    pub truncated: bool,
}

impl BrowserResult {
    pub fn as_value(&self) -> Value {
        json!({
            "action": self.action,
            "method": self.method,
            "output": self.output,
            "truncated": self.truncated,
        })
    }
}

// --------------------------------------------------------------------------- #
// Pure helpers (no network, no environment, deterministic)
// --------------------------------------------------------------------------- #

/// `(method, needs_url_safety)` for a supported verb. All verbs are page-scoped, so every one of
/// them also needs a verified CDP page target.
fn action_plan(action: &str) -> Option<(&'static str, bool)> {
    match action {
        "navigate" => Some(("Page.navigate", true)),
        "click" => Some(("Input.dispatchMouseEvent", false)),
        "type" => Some(("Input.insertText", false)),
        "screenshot" => Some(("Page.captureScreenshot", false)),
        "extract" => Some(("Runtime.evaluate", false)),
        "evaluate" => Some(("Runtime.evaluate", false)),
        _ => None,
    }
}

/// CDP method a verb maps to, or `None` for an unknown verb.
pub fn method_for_action(action: &str) -> Option<&'static str> {
    action_plan(action).map(|(method, _)| method)
}

fn authority_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len()
        && !matches!(
            bytes[index],
            b'/' | b'?' | b'#' | b'\\' | b' ' | b'\t' | b'\r' | b'\n' | b'\"' | b'\'' | b'<' | b'>'
        )
    {
        index += 1;
    }
    index
}

/// True when any `scheme://` authority in the text carries userinfo. Used as a fact derivation for
/// the shared URL policy; the verdict itself still comes from `url_safety_decision`.
pub fn url_has_userinfo(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index + 2 < bytes.len() {
        if bytes[index] == b':' && bytes[index + 1] == b'/' && bytes[index + 2] == b'/' {
            let start = index + 3;
            let end = authority_end(bytes, start);
            if bytes[start..end].contains(&b'@') {
                return true;
            }
            index = end;
        } else {
            index += 1;
        }
    }
    false
}

/// Replace the userinfo segment of every `scheme://` URL with a fixed marker. Applied to transport
/// output before it is bounded, so credentials embedded by a page never reach model context.
pub fn redact_userinfo(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index + 2 < bytes.len() {
        if bytes[index] == b':' && bytes[index + 1] == b'/' && bytes[index + 2] == b'/' {
            out.extend_from_slice(&bytes[index..index + 3]);
            let start = index + 3;
            let end = authority_end(bytes, start);
            let authority = &bytes[start..end];
            if let Some(position) = authority.iter().rposition(|byte| *byte == b'@') {
                out.extend_from_slice(b"[redacted]@");
                out.extend_from_slice(&authority[position + 1..]);
            } else {
                out.extend_from_slice(authority);
            }
            index = end;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    out.extend_from_slice(&bytes[index..]);
    String::from_utf8_lossy(&out).into_owned()
}

/// Serialize, redact and deterministically cap a transport payload. Returns `(output, truncated)`.
/// A zero cap yields an empty string and `truncated == true`; callers refuse it before dialing.
pub fn bound_output(raw: &Value, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), true);
    }
    let serialized = serde_json::to_string(raw).unwrap_or_else(|_| "null".to_owned());
    let text = redact_userinfo(&serialized);
    if text.chars().count() <= max_chars {
        return (text, false);
    }
    let marker_len = TRUNCATION_MARKER.chars().count();
    if max_chars <= marker_len {
        let marker: String = TRUNCATION_MARKER.chars().take(max_chars).collect();
        return (marker, true);
    }
    let kept: String = text.chars().take(max_chars - marker_len).collect();
    (format!("{kept}{TRUNCATION_MARKER}"), true)
}

fn url_refusal_error(refusal: &str) -> BrowserError {
    match refusal {
        "metadata_endpoint" => BrowserError::MetadataEndpoint,
        _ => BrowserError::OutOfScopeUrl,
    }
}

fn target_refusal_error(refusal: &str) -> BrowserError {
    match refusal {
        "invalid_endpoint" => BrowserError::InvalidEndpoint,
        "targets_unverified" => BrowserError::UnverifiedTargets,
        "private_page" | "internal_page" => BrowserError::PrivatePage,
        "unknown_target" | "not_a_page" => BrowserError::TargetNotAllowed,
        _ => BrowserError::TargetNotAllowed,
    }
}

fn call_refusal_error(refusal: &str) -> BrowserError {
    match refusal {
        "invalid_endpoint" | "endpoint_invalid" => BrowserError::InvalidEndpoint,
        "targets_unverified" => BrowserError::UnverifiedTargets,
        "private_page" => BrowserError::PrivatePage,
        "metadata_endpoint" => BrowserError::MetadataEndpoint,
        "method_required" => BrowserError::MissingParam,
        _ => BrowserError::BlockedCall,
    }
}

// --------------------------------------------------------------------------- #
// Runner
// --------------------------------------------------------------------------- #

/// Live browser runner. Construction performs no I/O; the transport and the result cap are the
/// only configuration.
#[derive(Clone)]
pub struct BrowserRunner {
    transport: Option<Arc<dyn BrowserTransport>>,
    max_result_chars: usize,
}

/// Explicitly fail-closed: no transport, so no action can be admitted.
impl Default for BrowserRunner {
    fn default() -> Self {
        Self {
            transport: None,
            max_result_chars: DEFAULT_MAX_RESULT_CHARS,
        }
    }
}

impl BrowserRunner {
    pub fn new(transport: Arc<dyn BrowserTransport>, max_result_chars: usize) -> Self {
        Self {
            transport: Some(transport),
            max_result_chars,
        }
    }

    pub fn with_transport(transport: Arc<dyn BrowserTransport>) -> Self {
        Self::new(transport, DEFAULT_MAX_RESULT_CHARS)
    }

    pub fn without_transport(max_result_chars: usize) -> Self {
        Self {
            transport: None,
            max_result_chars,
        }
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    pub fn max_result_chars(&self) -> usize {
        self.max_result_chars
    }

    /// Decide, then (only if admitted) call. All verdicts are obtained through `gateway_browser::decide`.
    pub fn execute(
        &self,
        action: &BrowserAction,
        facts: &BrowserSafetyFacts,
    ) -> Result<BrowserResult, BrowserError> {
        let Some(transport) = self.transport.as_ref() else {
            return Err(BrowserError::NoTransport);
        };
        if self.max_result_chars == 0 {
            return Err(BrowserError::ResultTooLarge);
        }
        let Some((method, needs_url_safety)) = action_plan(&action.action) else {
            return Err(BrowserError::UnknownAction);
        };
        let Value::Object(_) = &action.params else {
            return Err(BrowserError::MissingParam);
        };
        let mut params = action.params.clone();
        if !facts.cc_method.is_empty() && facts.cc_method != method {
            return Err(BrowserError::BlockedCall);
        }
        let mut effective = facts.clone();
        effective.cc_method = method.to_owned();

        if needs_url_safety {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if url.is_empty() {
                return Err(BrowserError::MissingParam);
            }
            if !effective.us_url.is_empty() && effective.us_url.trim() != url {
                return Err(BrowserError::OutOfScopeUrl);
            }
            effective.us_url = url.clone();
            if url_has_userinfo(&url) {
                effective.us_secret = true;
            }
            if effective.cc_urls.is_empty() {
                effective.cc_urls = vec![url.clone()];
            }
            if effective.cc_probe_urls.is_empty() {
                effective.cc_probe_urls = vec![url];
            }
        }

        // Every supported verb is page-scoped: a missing verified page is a missing capability,
        // never an implicit browser-level call.
        if effective.ct_target_id.is_empty() {
            return Err(BrowserError::MissingCapability);
        }

        if method == "Runtime.evaluate" {
            let map = params.as_object_mut().expect("object params checked above");
            if action.action == "extract"
                && map
                    .get("expression")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
            {
                map.insert(
                    "expression".to_owned(),
                    Value::String("document.body.innerText".to_owned()),
                );
            }
            if map
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                return Err(BrowserError::MissingParam);
            }
            if !map.contains_key("returnByValue") {
                map.insert("returnByValue".to_owned(), Value::Bool(true));
            }
        }

        if needs_url_safety {
            match decide(&effective, "url_safety") {
                Some(BrowserSafetyVerdict::UrlSafety(verdict)) if verdict.allowed => {}
                Some(BrowserSafetyVerdict::UrlSafety(verdict)) => {
                    return Err(url_refusal_error(&verdict.refusal));
                }
                _ => return Err(BrowserError::MissingCapability),
            }
        }
        match decide(&effective, "cdp_target") {
            Some(BrowserSafetyVerdict::CdpTarget(verdict)) if verdict.page_allowlisted => {}
            Some(BrowserSafetyVerdict::CdpTarget(verdict)) => {
                return Err(target_refusal_error(&verdict.refusal));
            }
            _ => return Err(BrowserError::MissingCapability),
        }
        match decide(&effective, "cdp_call") {
            Some(BrowserSafetyVerdict::CdpCall(verdict)) if verdict.allowed => {}
            Some(BrowserSafetyVerdict::CdpCall(verdict)) => {
                return Err(call_refusal_error(&verdict.refusal));
            }
            _ => return Err(BrowserError::MissingCapability),
        }

        let raw = transport
            .call(method, params)
            .map_err(|_| BrowserError::TransportFailed)?;
        let (output, truncated) = bound_output(&raw, self.max_result_chars);
        Ok(BrowserResult {
            action: action.action.clone(),
            method: method.to_owned(),
            output,
            truncated,
        })
    }
}

// --------------------------------------------------------------------------- #
// Tests: a recording fake transport, no sockets and no real browser
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct RecordingTransport {
        calls: Mutex<Vec<(String, Value)>>,
        response: Value,
        fail: bool,
    }

    impl RecordingTransport {
        fn new(response: Value) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                response,
                fail: false,
            }
        }

        fn failing() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                response: Value::Null,
                fail: true,
            }
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl BrowserTransport for RecordingTransport {
        fn call(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
            self.calls
                .lock()
                .expect("lock")
                .push((method.to_owned(), params));
            if self.fail {
                Err(BrowserError::TransportFailed)
            } else {
                Ok(self.response.clone())
            }
        }
    }

    fn facts(overrides: Value) -> BrowserSafetyFacts {
        let mut raw = json!({
            "endpoint": "ws://127.0.0.1:9222/devtools/browser/id",
            "ct_verified": true,
            "ct_targets": [{"target_id": "t-1", "type": "page", "url": "https://example.com/"}],
            "ct_target_id": "t-1",
            "us_url": "https://example.com/",
            "us_scheme": "https",
            "us_host": "example.com",
            "us_dns_ok": true,
            "cc_method": "Page.navigate",
            "cc_endpoint_valid": true,
            "cc_guard_active": true,
        })
        .as_object()
        .expect("object")
        .clone();
        for (key, value) in overrides.as_object().expect("object") {
            raw.insert(key.clone(), value.clone());
        }
        BrowserSafetyFacts::from_value(&Value::Object(raw))
    }

    #[test]
    fn admitted_action_is_routed_once() {
        let transport = Arc::new(RecordingTransport::new(json!({"ok": true})));
        let runner = BrowserRunner::new(transport.clone(), 1_000);
        let result = runner
            .execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({})),
            )
            .expect("admitted");
        let calls = transport.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "Page.navigate");
        assert_eq!(result.method, "Page.navigate");
        assert_eq!(result.action, "navigate");
        assert!(result.output.contains("\"ok\":true"));
        assert!(!result.truncated);
    }

    #[test]
    fn evaluate_and_extract_map_to_runtime_evaluate() {
        let transport = Arc::new(RecordingTransport::new(json!({"value": "title"})));
        let runner = BrowserRunner::new(transport.clone(), 1_000);
        let eval_facts = facts(json!({"cc_method": "Runtime.evaluate"}));
        let result = runner
            .execute(&BrowserAction::evaluate("document.title"), &eval_facts)
            .expect("admitted");
        assert_eq!(result.method, "Runtime.evaluate");
        let extract = BrowserAction::new("extract", json!({}));
        runner
            .execute(&extract, &eval_facts)
            .expect("extract defaults to body text");
        let calls = transport.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[1].1.get("expression").and_then(Value::as_str),
            Some("document.body.innerText")
        );
        assert_eq!(
            calls[1].1.get("returnByValue").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn refused_action_never_dials() {
        let transport = Arc::new(RecordingTransport::new(json!({"ok": true})));
        let runner = BrowserRunner::new(transport.clone(), 1_000);
        let unverified = facts(json!({"ct_verified": false}));
        let error = runner
            .execute(
                &BrowserAction::navigate("https://example.com/"),
                &unverified,
            )
            .expect_err("unverified targets refuse");
        assert_eq!(error, BrowserError::UnverifiedTargets);
        assert!(transport.calls().is_empty());
    }

    #[test]
    fn cap_and_truncation_are_deterministic() {
        let blob = "x".repeat(400);
        let transport = Arc::new(RecordingTransport::new(json!({"blob": blob})));
        let runner = BrowserRunner::new(transport.clone(), 64);
        let result = runner
            .execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({})),
            )
            .expect("admitted");
        assert!(result.truncated);
        assert!(result.output.chars().count() <= 64);
        assert!(result.output.ends_with(TRUNCATION_MARKER));
        assert_eq!(transport.calls().len(), 1);
        assert!(!bound_output(&json!({"a": 1}), 1_000).1);

        let zero = BrowserRunner::new(transport.clone(), 0);
        assert_eq!(
            zero.execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({}))
            ),
            Err(BrowserError::ResultTooLarge)
        );
        assert_eq!(transport.calls().len(), 1);
    }

    #[test]
    fn credentials_are_redacted_and_secret_urls_refuse() {
        let transport = Arc::new(RecordingTransport::new(
            json!({"url": "https://alice:s3cr3t@example.com/path"}),
        ));
        let runner = BrowserRunner::new(transport.clone(), 1_000);
        let result = runner
            .execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({})),
            )
            .expect("admitted");
        assert!(!result.output.contains("s3cr3t"));
        assert!(!result.output.contains("alice:"));
        assert!(result.output.contains("[redacted]@example.com/path"));

        let error = runner
            .execute(
                &BrowserAction::navigate("https://alice:s3cr3t@example.com/"),
                &facts(json!({})),
            )
            .expect_err("userinfo URL refuses");
        assert_eq!(error, BrowserError::OutOfScopeUrl);
        assert_eq!(transport.calls().len(), 1);
        assert_eq!(
            redact_userinfo("https://u:p@example.com/a@b"),
            "https://[redacted]@example.com/a@b"
        );
        assert!(url_has_userinfo("wss://u:p@example.com/socket"));
    }

    #[test]
    fn no_transport_refuses_without_a_call() {
        let runner = BrowserRunner::default();
        assert!(!runner.has_transport());
        assert_eq!(runner.max_result_chars(), DEFAULT_MAX_RESULT_CHARS);
        assert_eq!(
            runner.execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({}))
            ),
            Err(BrowserError::NoTransport)
        );
    }

    #[test]
    fn unknown_action_and_missing_capability_refuse() {
        let transport = Arc::new(RecordingTransport::new(json!({})));
        let runner = BrowserRunner::new(transport.clone(), 1_000);
        assert_eq!(
            runner.execute(
                &BrowserAction::new("download", json!({})),
                &facts(json!({}))
            ),
            Err(BrowserError::UnknownAction)
        );
        assert_eq!(
            runner.execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({"ct_target_id": ""}))
            ),
            Err(BrowserError::MissingCapability)
        );
        assert!(transport.calls().is_empty());
    }

    #[test]
    fn out_of_scope_url_and_transport_failure_are_closed() {
        let transport = Arc::new(RecordingTransport::new(json!({})));
        let runner = BrowserRunner::new(transport.clone(), 1_000);
        let private = facts(json!({"us_ips_private": ["10.0.0.9"]}));
        assert_eq!(
            runner.execute(&BrowserAction::navigate("https://example.com/"), &private),
            Err(BrowserError::OutOfScopeUrl)
        );
        assert!(transport.calls().is_empty());

        let failing = Arc::new(RecordingTransport::failing());
        let runner = BrowserRunner::new(failing.clone(), 1_000);
        assert_eq!(
            runner.execute(
                &BrowserAction::navigate("https://example.com/"),
                &facts(json!({}))
            ),
            Err(BrowserError::TransportFailed)
        );
        assert_eq!(failing.calls().len(), 1);
    }

    #[test]
    fn method_table_is_closed() {
        for action in SUPPORTED_ACTIONS {
            assert!(method_for_action(action).is_some());
        }
        assert_eq!(method_for_action("install_extension"), None);
        assert_eq!(BrowserError::NoTransport.as_str(), "no_browser_transport");
    }
}
