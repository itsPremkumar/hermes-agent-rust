//! Pure `auth_type` dispatch / route decisions for the auxiliary client registry (F4).
//!
//! Side-effect-free port of the decision layer in
//! `agent/auxiliary_client_registry.py`. Every external read is injected through
//! [`AuxRegistryFacts`]: whether a client builder returned a client, the probe
//! state, the OAuth credential outcome, the SDK import result, the trust booleans
//! and the two debug-once sets. There is no SDK/client construction, credential
//! lookup, logger, config, environment, clock, filesystem, network or LLM call
//! here.
//!
//! # What is ported (with source citations)
//!
//! * [`REGISTRY_AUTHTYPE_ARMS`] / [`registry_arm_for`] — the real module-level
//!   `REGISTRY_AUTHTYPE_ARMS` table (`:127-134`): five `auth_type` keys mapped to
//!   their arm helpers. No other auth type reaches this branch.
//! * [`build_and_route`] — the shared decision of `_resolve_vertex_arm`
//!   (`:25-28`) and `_resolve_bedrock_arm` (`:31-34`): `_route_client` is called
//!   only when the injected builder produced a client, otherwise the arm returns
//!   `(None, None)`. Bedrock's `raw_codex=req.raw_codex` forwarding (`:33`) is
//!   reported as an injected boolean fact.
//! * [`log_once`] — `_log_once_debug` (`:37-40`): the first occurrence of a key
//!   logs and is added to the `seen` set; later ones are silent. The set is
//!   cloned, never mutated, and returned sorted so set iteration order cannot
//!   affect the verdict.
//! * [`normalized_base_url`] — the inline `str(value or "").strip().rstrip("/")`
//!   coercion at `:69` (probe state) and `:100` (runtime credentials).
//! * [`probe_credentials_ready`] — the probe gate at `:70`:
//!   `bool(state.get("access_token")) and bool(base_url)`.
//! * [`model_candidate`] — the fallback chain at `:74-76` / `:105-107`:
//!   `req.model or _get_aux_model_for_provider(provider) or "MiniMax-M3"`.
//!   The normalization itself lives in another module and is not duplicated.
//! * [`credentials_complete`] — the runtime-credential gate at `:101`:
//!   `callable(token_provider) and base_url`.
//! * [`aux_client_registry_verdict`] — the composed crate-facing verdict over
//!   one injected fact bundle, including the `AuthError` / unexpected-exception
//!   fall-throughs (`:81-98`) and the `build_anthropic_client` `ImportError`
//!   guard (`:108-112`).
//!
//! PARTIAL by design: the real arms late-import and call SDK builders, OAuth
//! resolvers, client routing, model normalization and loggers. Those side
//! effects are NOT ported; their observed results are injected facts. The
//! `oauth_device_code` / `oauth_external` arms only delegate to
//! `auxiliary_plugin_oauth.resolve_plugin_oauth_client` (`:119-121`), so their
//! verdict is `Delegate` with no further decision. Fixture parity lives in
//! `tests/aux_client_registry_parity.rs`.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

/// The five `auth_type` keys of `REGISTRY_AUTHTYPE_ARMS` (`:127-134`), with the
/// exact fixture spelling of each key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryArm {
    Vertex,
    AwsSdk,
    OauthMinimax,
    OauthDeviceCode,
    OauthExternal,
}

/// The module-level dispatch table (`:127-134`). Auth types absent from this
/// table never reach the registry branch and resolve to no arm.
pub const REGISTRY_AUTHTYPE_ARMS: [(&str, RegistryArm); 5] = [
    ("vertex", RegistryArm::Vertex),
    ("aws_sdk", RegistryArm::AwsSdk),
    ("oauth_minimax", RegistryArm::OauthMinimax),
    ("oauth_device_code", RegistryArm::OauthDeviceCode),
    ("oauth_external", RegistryArm::OauthExternal),
];

/// Dict lookup into the real `REGISTRY_AUTHTYPE_ARMS` table.
pub fn registry_arm_for(auth_type: &str) -> Option<RegistryArm> {
    REGISTRY_AUTHTYPE_ARMS
        .iter()
        .find(|(key, _)| *key == auth_type)
        .map(|(_, arm)| *arm)
}

/// Outcome of one registry arm. `Delegate` is the plugin-OAuth arm, which hands
/// the request to `resolve_plugin_oauth_client` (`:119-121`) and has no local
/// client decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmOutcome {
    Route,
    #[default]
    Absent,
    Delegate,
}

/// The injected result of `resolve_minimax_oauth_runtime_credentials`
/// (`:79-98`): a credential dict, an `AuthError`, or any other exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MinimaxCredentialsOutcome {
    #[default]
    Resolved,
    AuthError,
    Unexpected,
}

/// `_build_vertex_client` / `_build_bedrock_client` + route decision of
/// `_resolve_vertex_arm` (`:27-28`) and `_resolve_bedrock_arm` (`:33-34`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteDecision {
    pub route: bool,
    pub final_model: String,
}

/// The `if client is not None` decision of both build-and-route arms.
/// `_route_client`'s own result is outside this module; its success is folded
/// into the injected `client_built` fact.
pub fn build_and_route(client_built: bool, final_model: &str) -> RouteDecision {
    RouteDecision {
        route: client_built,
        final_model: final_model.to_string(),
    }
}

/// Decision core of `_log_once_debug` (`:37-40`): whether the key logs now, and
/// the set as it would stand afterwards (sorted; no mutation of the input).
pub fn log_once(seen: &BTreeSet<String>, key: &str) -> (bool, Vec<String>) {
    let will_log = !seen.contains(key);
    let mut after = seen.clone();
    if will_log {
        after.insert(key.to_string());
    }
    (will_log, after.into_iter().collect())
}

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`,
/// `null` are falsy).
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

/// Python `str(value)` for the scalar shapes these inline expressions coerce.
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

/// The inline `str(value or "").strip().rstrip("/")` at `:69` and `:100`.
pub fn normalized_base_url(value: Option<&Value>) -> String {
    py_str_or_empty(value)
        .trim()
        .trim_end_matches('/')
        .to_string()
}

/// The probe gate at `:70`: `bool(state.get("access_token")) and bool(base_url)`.
/// `access_token` is the already-extracted state field, injected as a JSON value.
pub fn probe_credentials_ready(access_token: Option<&Value>, base_url: &str) -> bool {
    access_token.is_some_and(py_truthy) && !base_url.is_empty()
}

/// The `req.model or default or "MiniMax-M3"` chain at `:74-76` / `:105-107`.
/// Python's raw chosen value is stringified (the real `_normalize_resolved_model`
/// lives in `agent.auxiliary_client` and is intentionally not duplicated).
pub fn model_candidate(request_model: Option<&Value>, provider_default: Option<&Value>) -> String {
    match (request_model, provider_default) {
        (Some(value), _) if py_truthy(value) => py_str(value),
        (_, Some(value)) if py_truthy(value) => py_str(value),
        _ => "MiniMax-M3".to_string(),
    }
}

/// The runtime-credential gate at `:101`: `callable(token_provider) and base_url`.
pub fn credentials_complete(token_provider_callable: bool, base_url: &str) -> bool {
    token_provider_callable && !base_url.is_empty()
}

fn sorted_strings(value: Option<&Value>, key: &str) -> BTreeSet<String> {
    value
        .and_then(Value::as_object)
        .and_then(|fields| fields.get(key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Every external fact the decision layer reads. Nothing is derived from
/// process state, the environment, an SDK, a credential store or a logger.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuxRegistryFacts {
    /// The provider's registered `auth_type`; unknown values have no arm.
    pub auth_type: String,
    /// `req.provider`, used for the default-model lookup and normalization.
    pub provider: String,
    /// `req.model` (Python may pass `None` or `""`; both are falsy).
    pub request_model: Value,
    /// `req.raw_codex`, forwarded to `_build_bedrock_client` (`:33`).
    pub raw_codex: bool,
    /// Whether the vertex/bedrock builder returned a non-`None` client.
    pub client_built: bool,
    /// The `final_model` returned by that builder.
    pub built_final_model: String,
    /// Injected `_aux_probe_active()` result (`:67`).
    pub probe_active: bool,
    /// Injected `get_provider_auth_state("minimax-oauth").access_token` (`:70`).
    pub probe_access_token: Value,
    /// Injected `get_provider_auth_state("minimax-oauth").inference_base_url` (`:69`).
    pub probe_base_url: Value,
    /// Injected `_get_aux_model_for_provider(provider)` result (`:75`/`:106`).
    pub provider_default_model: Value,
    /// Injected shape of `resolve_minimax_oauth_runtime_credentials` (`:79-98`).
    pub credentials_outcome: MinimaxCredentialsOutcome,
    /// Injected `credentials["base_url"]` (`:100`).
    pub credentials_base_url: Value,
    /// Injected `callable(credentials["api_key"])` (`:101`).
    pub token_provider_callable: bool,
    /// Injected outcome of `build_anthropic_client` (`:108-112`): `false` is the
    /// `ImportError` branch that returns `(None, None)`.
    pub sdk_import_ok: bool,
    /// Injected `anthropic_route_is_oauth(base_url, token_provider)` (`:115`).
    pub is_oauth: bool,
    /// Initial `_LOGGED_MINIMAX_ABSENT_KEYS`, normalized to a sorted set.
    pub seen_absent: BTreeSet<String>,
    /// Initial `_LOGGED_MINIMAX_UNEXPECTED_KEYS`, normalized to a sorted set.
    pub seen_unexpected: BTreeSet<String>,
    /// Key passed to the standalone `_log_once_debug` probe.
    pub log_key: String,
}

impl AuxRegistryFacts {
    /// Build the facts from a compact JSON fixture object. Missing or
    /// wrong-typed fields fall back to Python's falsy/empty defaults; no
    /// `unwrap`/`expect` sits on a production path.
    pub fn from_value(value: &Value) -> Self {
        let credentials_outcome = match value
            .get("credentials_outcome")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "auth_error" => MinimaxCredentialsOutcome::AuthError,
            "unexpected" => MinimaxCredentialsOutcome::Unexpected,
            _ => MinimaxCredentialsOutcome::Resolved,
        };
        Self {
            auth_type: value
                .get("auth_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            provider: value
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            request_model: value.get("request_model").cloned().unwrap_or(Value::Null),
            raw_codex: value
                .get("raw_codex")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            client_built: value
                .get("client_built")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            built_final_model: value
                .get("built_final_model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            probe_active: value
                .get("probe_active")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            probe_access_token: value
                .get("probe_access_token")
                .cloned()
                .unwrap_or(Value::Null),
            probe_base_url: value.get("probe_base_url").cloned().unwrap_or(Value::Null),
            provider_default_model: value
                .get("provider_default_model")
                .cloned()
                .unwrap_or(Value::Null),
            credentials_outcome,
            credentials_base_url: value
                .get("credentials_base_url")
                .cloned()
                .unwrap_or(Value::Null),
            token_provider_callable: value
                .get("token_provider_callable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            sdk_import_ok: value
                .get("sdk_import_ok")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_oauth: value
                .get("is_oauth")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            seen_absent: sorted_strings(Some(value), "seen_absent"),
            seen_unexpected: sorted_strings(Some(value), "seen_unexpected"),
            log_key: value
                .get("log_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }
    }
}

/// Full verdict of one auxiliary-registry dispatch over [`AuxRegistryFacts`].
/// The field names mirror the fixture's `expected` keys, so
/// `serde_json::to_value(&verdict)` is directly comparable with Python.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AuxRegistryVerdict {
    /// `REGISTRY_AUTHTYPE_ARMS.get(auth_type)` (`None` for an unknown type).
    pub arm: Option<RegistryArm>,
    /// Route / absent / delegate outcome of the selected arm.
    pub outcome: ArmOutcome,
    /// Decision path actually taken (vertex, bedrock, minimax_*, plugin_oauth,
    /// none).
    pub route_kind: String,
    /// `final_model` handed to `_route_client`, empty when no route happened.
    pub route_model: String,
    /// Normalized MiniMax base URL, empty for non-MiniMax arms.
    pub base_url: String,
    /// `req.model or default or "MiniMax-M3"`, empty for non-MiniMax arms.
    pub model_candidate: String,
    /// The probe gate at `:70`.
    pub probe_ready: bool,
    /// The runtime credential gate at `:101`.
    pub credentials_complete: bool,
    /// Standalone `_log_once_debug` decision for `log_key` over `seen_absent`.
    pub log_once: bool,
    /// Sorted `seen` set after that standalone `_log_once_debug` call.
    pub log_once_seen_after: Vec<String>,
    /// Whether the unexpected-exception arm logs its warning once (`:93-97`).
    pub unexpected_warn: bool,
    /// Whether `build_anthropic_client` succeeded (`:108-112`).
    pub sdk_client_built: bool,
    /// Echoed `anthropic_route_is_oauth` fact (`:115`).
    pub is_oauth: bool,
    /// `raw_codex` forwarded into `_build_bedrock_client` (`:33`).
    pub raw_codex_forwarded: bool,
}

fn compose_minimax(facts: &AuxRegistryFacts, verdict: &mut AuxRegistryVerdict) {
    let raw_base = if facts.probe_active {
        &facts.probe_base_url
    } else {
        &facts.credentials_base_url
    };
    verdict.base_url = normalized_base_url(Some(raw_base));

    if facts.probe_active {
        verdict.probe_ready =
            probe_credentials_ready(Some(&facts.probe_access_token), &verdict.base_url);
        if verdict.probe_ready {
            verdict.model_candidate = model_candidate(
                Some(&facts.request_model),
                Some(&facts.provider_default_model),
            );
            verdict.outcome = ArmOutcome::Route;
            verdict.route_kind = "minimax_probe_stub".to_string();
            verdict.route_model = verdict.model_candidate.clone();
        } else {
            verdict.route_kind = "minimax_probe_absent".to_string();
        }
        return;
    }

    match facts.credentials_outcome {
        MinimaxCredentialsOutcome::AuthError => {
            verdict.route_kind = "minimax_auth_error".to_string();
        }
        MinimaxCredentialsOutcome::Unexpected => {
            verdict.route_kind = "minimax_unexpected".to_string();
            verdict.unexpected_warn = !facts.seen_unexpected.contains("minimax-oauth");
        }
        MinimaxCredentialsOutcome::Resolved => {
            verdict.credentials_complete =
                credentials_complete(facts.token_provider_callable, &verdict.base_url);
            if !verdict.credentials_complete {
                verdict.route_kind = "minimax_incomplete".to_string();
                return;
            }
            verdict.sdk_client_built = facts.sdk_import_ok;
            if !verdict.sdk_client_built {
                verdict.route_kind = "minimax_import_error".to_string();
                return;
            }
            verdict.model_candidate = model_candidate(
                Some(&facts.request_model),
                Some(&facts.provider_default_model),
            );
            verdict.outcome = ArmOutcome::Route;
            verdict.route_kind = "minimax_anthropic".to_string();
            verdict.route_model = verdict.model_candidate.clone();
        }
    }
}

/// Resolve the registered arm and report every decision it made over the
/// injected facts.
pub fn aux_client_registry_verdict(facts: &AuxRegistryFacts) -> AuxRegistryVerdict {
    let arm = registry_arm_for(&facts.auth_type);
    let (log_once, log_once_seen_after) = log_once(&facts.seen_absent, &facts.log_key);
    let mut verdict = AuxRegistryVerdict {
        arm,
        is_oauth: facts.is_oauth,
        log_once,
        log_once_seen_after,
        ..Default::default()
    };

    match arm {
        None => verdict.route_kind = "none".to_string(),
        Some(RegistryArm::Vertex) => {
            let decision = build_and_route(facts.client_built, &facts.built_final_model);
            verdict.route_kind = "vertex".to_string();
            if decision.route {
                verdict.outcome = ArmOutcome::Route;
                verdict.route_model = decision.final_model;
            }
        }
        Some(RegistryArm::AwsSdk) => {
            let decision = build_and_route(facts.client_built, &facts.built_final_model);
            verdict.route_kind = "bedrock".to_string();
            verdict.raw_codex_forwarded = facts.raw_codex;
            if decision.route {
                verdict.outcome = ArmOutcome::Route;
                verdict.route_model = decision.final_model;
            }
        }
        Some(RegistryArm::OauthDeviceCode) | Some(RegistryArm::OauthExternal) => {
            verdict.outcome = ArmOutcome::Delegate;
            verdict.route_kind = "plugin_oauth".to_string();
        }
        Some(RegistryArm::OauthMinimax) => compose_minimax(facts, &mut verdict),
    }

    verdict
}
