//! Pure Microsoft Entra ID (Azure AI Foundry) credential/scope decisions (F3).
//!
//! Ports the *pure decision cores* of `agent/azure_identity_adapter.py` over
//! injected facts. That module is deliberately side-effectful — it lazily
//! imports `azure.identity`, walks the credential chain, reads the profile
//! secret scope and process env, checks the `HERMES_HOME` override, probes a
//! token on a daemon thread and builds an `httpx.Client`. None of that is
//! reproduced here. Every impure input is supplied as a fact, and what remains
//! is the deterministic resolution the adapter performs before a token exists:
//!
//! * `EntraIdentityConfig.from_dict` / `__post_init__` / `to_dict` and
//!   `_resolve_config` — scope precedence and browser-exclusion flag
//!   ([`config_from_dict`], [`resolve_config`]).
//! * `_scoped_credential` — client-secret / workload-identity / managed-identity /
//!   ambient-default-chain selection, including the multiplex ambient-chain
//!   refusal ([`select_credential`]); `build_credential`'s route
//!   ([`credential_route`]).
//! * `_ENV_SOURCE_CHECKS` (surfaced by `describe_active_credential`) — env-driven
//!   credential source labels in chain order ([`env_sources`]).
//! * `_install_failure`, `has_azure_identity_credentials`,
//!   `describe_active_credential` — install / probe / doctor classification
//!   ([`install_failure`], [`has_credentials`], [`describe_credential`]).
//! * `is_token_provider`, `materialize_bearer_for_http`, `_strip_auth_headers`
//!   and the `_inject_auth` closure — consumer-side bearer decisions
//!   ([`is_token_provider`], [`materialize_bearer`], [`strip_auth_headers`],
//!   [`inject_auth_headers`]).
//!
//! Side-effect-only defs are intentionally *not* ported and are documented at
//! the sites that model them: `has_azure_identity_installed` / `_require_azure_identity`
//! → [`InstallFacts`]; `reset_credential_cache` / `_default_chain_credential` /
//! `build_token_provider` → injected route/token facts; `_probe_token` / `_probe`
//! → [`ProbeFacts`]; `_env` / `_scoped_env` → [`EnvFacts`] maps;
//! `build_bearer_http_client` → [`HeaderFacts`] + [`inject_auth_headers`].
//!
//! No JWT is minted and no secret, env, clock, filesystem or network is read.
//! Fixture placeholders are never usable credentials. Parity is recorded by
//! `migration/gen_azure_identity_adapter_fixtures.py` and replayed in
//! `tests/azure_identity_adapter_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

/// `SCOPE_AI_AZURE_DEFAULT` — Microsoft-documented Foundry inference scope.
pub const SCOPE_AI_AZURE_DEFAULT: &str = "https://ai.azure.com/.default";

/// `_AMBIENT_CHAIN_REFUSAL` — raised when a multiplexed profile has no own
/// credential and would otherwise borrow the launch profile's ambient chain.
pub const AMBIENT_CHAIN_REFUSAL: &str = "Entra ID auth is refused for this profile: it sets no AZURE_* credential of its own, and under multiplexed profiles the ambient DefaultAzureCredential chain (process env, az CLI caches, host managed identity) mints the LAUNCH profile's identity, which would be sent to this profile's base_url. Set AZURE_TENANT_ID + AZURE_CLIENT_ID + AZURE_CLIENT_SECRET or AZURE_FEDERATED_TOKEN_FILE in this profile's own config; AZURE_CLIENT_ID alone selects the host's user-assigned managed identity.";

/// The timeout hint emitted by `describe_active_credential`.
const TIMEOUT_HINT: &str = "DefaultAzureCredential can be slow when the token service is unreachable or when az login state is stale. Try `az login` or set AZURE_CLIENT_ID / AZURE_TENANT_ID / AZURE_CLIENT_SECRET.";

/// `_AUTH_HEADERS` — every auth header the bearer hook strips before injecting.
const AUTH_HEADERS: [&str; 6] = [
    "Authorization",
    "authorization",
    "Api-Key",
    "api-key",
    "X-Api-Key",
    "x-api-key",
];

const ENV_WORKLOAD: &str = "WorkloadIdentityCredential (AZURE_FEDERATED_TOKEN_FILE)";
const ENV_CLIENT_SECRET: &str = "EnvironmentCredential (client secret)";
const ENV_MANAGED: &str = "ManagedIdentityCredential (IDENTITY_ENDPOINT)";

// ---------------------------------------------------------------------------
// Python scalar semantics (no panics on malformed/falsy JSON facts).
// ---------------------------------------------------------------------------

/// Python truthiness of a JSON value (`if value:`).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python `str(value or "")` for the scalar shapes the source manipulates.
/// Containers are outside the recorded shape and map to `""`.
fn py_or_str(value: &Value) -> String {
    if !py_truthy(value) {
        return String::new();
    }
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// `str(value or "").strip()` — the normalization in `__post_init__`,
/// `from_dict` and `_resolve_config`.
fn str_strip(value: &Value) -> String {
    py_or_str(value).trim().to_string()
}

/// `(mapping.get(name) or "").strip()` — the `_env` / `_scoped_env` reads.
fn env_str(mapping: &Value, name: &str) -> String {
    mapping.get(name).map(str_strip).unwrap_or_default()
}

fn scope_or_default(value: String) -> String {
    if value.is_empty() {
        SCOPE_AI_AZURE_DEFAULT.to_string()
    } else {
        value
    }
}

fn bool_field(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn opt_str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn value_field(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Injected facts (all impure seams of the Python module).
// ---------------------------------------------------------------------------

/// Facts for `EntraIdentityConfig.from_dict` / `_resolve_config`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigFacts {
    /// Dict passed to `from_dict` (`data or {}` on the Python side).
    data: Value,
    /// `default_scope` kwarg of `from_dict`.
    default_scope: Value,
    /// Whether a config object was supplied to `_resolve_config`.
    present: bool,
    /// `config.scope` of that object (already normalized by `__post_init__`).
    config_scope: Value,
    /// `config.exclude_interactive_browser` of that object.
    config_exclude: bool,
    /// Positional `scope` kwarg of `_resolve_config`.
    scope_kwarg: Value,
    /// `exclude_interactive_browser` override of `_resolve_config`.
    exclude_override: bool,
}

impl Default for ConfigFacts {
    fn default() -> Self {
        Self {
            data: Value::Null,
            default_scope: Value::Null,
            present: false,
            config_scope: Value::Null,
            config_exclude: true,
            scope_kwarg: Value::Null,
            exclude_override: true,
        }
    }
}

impl ConfigFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            data: value_field(value, "data"),
            default_scope: value_field(value, "default_scope"),
            present: bool_field(value, "present", false),
            config_scope: value_field(value, "config_scope"),
            config_exclude: bool_field(value, "config_exclude", true),
            scope_kwarg: value_field(value, "scope_kwarg"),
            exclude_override: bool_field(value, "exclude_override", true),
        }
    }
}

/// Profile secret-scope values read by `_scoped_credential` (raw; stripped here).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialFacts {
    tenant: String,
    client: String,
    secret: String,
    federated: String,
    /// `is_multiplex_active()` outcome.
    multiplex: bool,
}

impl CredentialFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            tenant: str_field(value, "tenant"),
            client: str_field(value, "client"),
            secret: str_field(value, "secret"),
            federated: str_field(value, "federated"),
            multiplex: bool_field(value, "multiplex", false),
        }
    }
}

/// Injected result of `has_azure_identity_installed` / lazy install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFacts {
    installed: bool,
    allow_install: bool,
    install_succeeds: bool,
    error: String,
    /// The resolved `_LAZY_INSTALL_HINT` string (computed by `pm` in Python).
    hint: String,
}

impl Default for InstallFacts {
    fn default() -> Self {
        Self {
            installed: true,
            allow_install: true,
            install_succeeds: true,
            error: String::new(),
            hint: "Run: hermes pm install azure-identity".to_string(),
        }
    }
}

impl InstallFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            installed: bool_field(value, "installed", true),
            allow_install: bool_field(value, "allow_install", true),
            install_succeeds: bool_field(value, "install_succeeds", true),
            error: str_field(value, "error"),
            hint: if value.get("hint").and_then(Value::as_str).is_some() {
                str_field(value, "hint")
            } else {
                Self::default().hint
            },
        }
    }
}

/// Injected `_probe_token` outcome. `token: None` models "no token at all";
/// `Some("")` models a token object whose `.token` field is empty.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeFacts {
    timed_out: bool,
    error: Option<String>,
    token: Option<String>,
    expires_on: Value,
}

impl Default for ProbeFacts {
    fn default() -> Self {
        Self {
            timed_out: false,
            error: None,
            token: Some("fake-jwt-not-real".to_string()),
            expires_on: json!(1_767_225_600_u64),
        }
    }
}

impl ProbeFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        let token = match value.get("token") {
            None => Self::default().token,
            Some(Value::Null) => None,
            Some(other) => Some(str_strip(other)),
        };
        Self {
            timed_out: bool_field(value, "timed_out", false),
            error: opt_str_field(value, "error"),
            token,
            expires_on: value_field(value, "expires_on"),
        }
    }
}

/// Injected `_env` / `_scoped_env` reads. `scoped` stands in for the profile
/// secret scope, `process` for the process environment.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvFacts {
    scoped: Value,
    process: Value,
    timeout_seconds: f64,
}

impl Default for EnvFacts {
    fn default() -> Self {
        Self {
            scoped: Map::new().into(),
            process: Map::new().into(),
            timeout_seconds: 10.0,
        }
    }
}

impl EnvFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            scoped: value_field(value, "scoped"),
            process: value_field(value, "process"),
            timeout_seconds: value
                .get("timeout_seconds")
                .and_then(Value::as_f64)
                .unwrap_or(10.0),
        }
    }
}

/// The value passed to `is_token_provider` / `materialize_bearer_for_http` and
/// the result the injected zero-arg provider returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenFacts {
    /// `"callable"` models a zero-arg provider; `"string"` a static key;
    /// anything else a non-callable, non-string value.
    value_kind: String,
    string_value: String,
    /// `"ok"` / `"empty"` / `"nonstring"` provider result.
    provider_kind: String,
    provider_token: String,
}

impl Default for TokenFacts {
    fn default() -> Self {
        Self {
            value_kind: "callable".to_string(),
            string_value: "static-key-placeholder".to_string(),
            provider_kind: "ok".to_string(),
            provider_token: "fake-jwt-not-real".to_string(),
        }
    }
}

impl TokenFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        let defaults = Self::default();
        let pick = |key: &str, fallback: &str| {
            let raw = str_field(value, key);
            if raw.is_empty() {
                fallback.to_string()
            } else {
                raw
            }
        };
        Self {
            value_kind: pick("value_kind", &defaults.value_kind),
            string_value: pick("string_value", &defaults.string_value),
            provider_kind: pick("provider_kind", &defaults.provider_kind),
            provider_token: pick("provider_token", &defaults.provider_token),
        }
    }
}

/// Header map for `_strip_auth_headers` / `_inject_auth`, plus the injected
/// `sends_as_api_key(token)` decision.
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderFacts {
    headers: Value,
    sends_as_api_key: bool,
}

impl Default for HeaderFacts {
    fn default() -> Self {
        Self {
            headers: json!({
                "Authorization": "Bearer stale",
                "authorization": "Bearer stale",
                "Api-Key": "stale",
                "api-key": "stale",
                "X-Api-Key": "stale",
                "x-api-key": "stale",
                "Accept": "application/json",
            }),
            sends_as_api_key: false,
        }
    }
}

impl HeaderFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            headers: value_field(value, "headers"),
            sends_as_api_key: bool_field(value, "sends_as_api_key", false),
        }
    }
}

/// All injected facts for one Entra decision bundle.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AzureIdentityFacts {
    config: ConfigFacts,
    credential: CredentialFacts,
    /// `get_hermes_home_override() is not None` from `build_credential`.
    home_override: bool,
    install: InstallFacts,
    probe: ProbeFacts,
    env: EnvFacts,
    token: TokenFacts,
    headers: HeaderFacts,
}

impl AzureIdentityFacts {
    /// Build facts from the `facts` object of one fixture case. Missing
    /// sub-objects take their Python-default shape.
    pub fn from_facts(facts: &Value) -> Self {
        Self {
            config: ConfigFacts::from_value(facts.get("config")),
            credential: CredentialFacts::from_value(facts.get("credential")),
            home_override: bool_field(facts, "home_override", false),
            install: InstallFacts::from_value(facts.get("install")),
            probe: ProbeFacts::from_value(facts.get("probe")),
            env: EnvFacts::from_value(facts.get("env")),
            token: TokenFacts::from_value(facts.get("token")),
            headers: HeaderFacts::from_value(facts.get("headers")),
        }
    }
}

// ---------------------------------------------------------------------------
// Pure decisions.
// ---------------------------------------------------------------------------

/// `EntraIdentityConfig.from_dict` → `__post_init__` → `to_dict`:
/// `str(data.get("scope") or "").strip() or default_scope or SCOPE` with a
/// second normalization pass in `__post_init__`, and
/// `bool(data.get("exclude_interactive_browser", True))`.
pub fn config_from_dict(facts: &ConfigFacts) -> Value {
    let first = str_strip(facts.data.get("scope").unwrap_or(&Value::Null));
    let scope = if first.is_empty() {
        scope_or_default(str_strip(&facts.default_scope))
    } else {
        first
    };
    let exclude = facts
        .data
        .get("exclude_interactive_browser")
        .map(py_truthy)
        .unwrap_or(true);
    json!({"scope": scope, "exclude_interactive_browser": exclude})
}

/// `_resolve_config`: a supplied config object wins; otherwise
/// `scope` > default scope, with `exclude_interactive_browser` from the
/// overrides. Both paths pass through `__post_init__`.
pub fn resolve_config(facts: &ConfigFacts) -> Value {
    let (raw_scope, exclude) = if facts.present {
        (&facts.config_scope, facts.config_exclude)
    } else {
        (&facts.scope_kwarg, facts.exclude_override)
    };
    json!({
        "scope": scope_or_default(str_strip(raw_scope)),
        "exclude_interactive_browser": exclude,
    })
}

/// `_scoped_credential` as a decision: which credential the profile's secret
/// scope selects, and the identifying arguments it would be constructed with.
/// The returned `arg` is the injected placeholder from the fixture, never a
/// secret read from the host. `exclude_browser_false` records the
/// `DefaultAzureCredential` kwarg branch (`exclude_interactive_browser=False`).
pub fn select_credential(facts: &AzureIdentityFacts, resolved: &Value) -> Value {
    let exclude_browser_false = resolved
        .get("exclude_interactive_browser")
        .and_then(Value::as_bool)
        .map(|excluded| !excluded)
        .unwrap_or(false);
    let tenant = facts.credential.tenant.trim();
    let client = facts.credential.client.trim();
    let secret = facts.credential.secret.trim();
    let federated = facts.credential.federated.trim();

    // Only `DefaultAzureCredential` receives the browser-exclusion kwarg; the
    // explicit client-secret / workload-identity / managed-identity constructors
    // never do (the Python recording fake hardcodes `false` for them).
    if !tenant.is_empty() && !client.is_empty() && !secret.is_empty() {
        json!({
            "kind": "client_secret",
            "tenant": tenant,
            "client": client,
            "arg": secret,
            "exclude_browser_false": false,
        })
    } else if !tenant.is_empty() && !client.is_empty() && !federated.is_empty() {
        json!({
            "kind": "workload_identity",
            "tenant": tenant,
            "client": client,
            "arg": federated,
            "exclude_browser_false": false,
        })
    } else if !client.is_empty() && tenant.is_empty() && secret.is_empty() && federated.is_empty() {
        json!({
            "kind": "managed_identity",
            "tenant": "",
            "client": client,
            "arg": client,
            "exclude_browser_false": false,
        })
    } else if facts.credential.multiplex {
        json!({"kind": "refused", "error": AMBIENT_CHAIN_REFUSAL})
    } else {
        json!({
            "kind": "default_chain",
            "tenant": "",
            "client": "",
            "arg": "",
            "exclude_browser_false": exclude_browser_false,
        })
    }
}

/// `build_credential`'s route: the process-wide cached default chain when no
/// `HERMES_HOME` override is present, else the per-profile scoped chain.
pub fn credential_route(facts: &AzureIdentityFacts) -> &'static str {
    if facts.home_override {
        "scoped"
    } else {
        "default_chain"
    }
}

/// `_ENV_SOURCE_CHECKS` labels present in chain order, from the already-read
/// scoped/process env strings. Order is a fixed tuple in the Python source
/// (not set-derived); no sorting is applied.
pub fn env_sources(facts: &EnvFacts) -> Vec<String> {
    let mut out = Vec::new();
    if !env_str(&facts.scoped, "AZURE_FEDERATED_TOKEN_FILE").is_empty() {
        out.push(ENV_WORKLOAD.to_string());
    }
    if !env_str(&facts.scoped, "AZURE_CLIENT_ID").is_empty()
        && !env_str(&facts.scoped, "AZURE_CLIENT_SECRET").is_empty()
        && !env_str(&facts.scoped, "AZURE_TENANT_ID").is_empty()
    {
        out.push(ENV_CLIENT_SECRET.to_string());
    }
    if !env_str(&facts.process, "IDENTITY_ENDPOINT").is_empty()
        || !env_str(&facts.process, "MSI_ENDPOINT").is_empty()
    {
        out.push(ENV_MANAGED.to_string());
    }
    out
}

/// `_install_failure`: `None` when importable (or lazy install succeeded),
/// else the `{"error", "hint"}` diagnostic. The `exc` branch is recorded as a
/// boolean because an exception object is not a stable wire value.
pub fn install_failure(facts: &InstallFacts) -> Value {
    if facts.installed {
        return Value::Null;
    }
    if !facts.allow_install {
        return json!({
            "error": "azure-identity not installed",
            "hint": facts.hint,
            "has_exc": false,
        });
    }
    if facts.install_succeeds {
        return Value::Null;
    }
    let error = if facts.error.is_empty() {
        "azure-identity not installed"
    } else {
        facts.error.as_str()
    };
    json!({"error": error, "hint": facts.hint, "has_exc": true})
}

/// `has_azure_identity_credentials`: install failure, probe timeout, probe
/// error and an empty token all fail closed; never throws.
pub fn has_credentials(failure: &Value, probe: &ProbeFacts) -> bool {
    if !failure.is_null() || probe.timed_out || probe.error.is_some() {
        return false;
    }
    probe
        .token
        .as_deref()
        .is_some_and(|token| !token.is_empty())
}

/// `describe_active_credential`: the doctor/preflight snapshot assembled from
/// injected facts, without probing the token service itself.
pub fn describe_credential(
    facts: &AzureIdentityFacts,
    failure: &Value,
    resolved: &Value,
    sources: &[String],
) -> Value {
    let mut info = Map::new();
    info.insert("ok".to_string(), Value::Bool(false));
    if !failure.is_null() {
        info.insert("error".to_string(), value_field(failure, "error"));
        info.insert("hint".to_string(), value_field(failure, "hint"));
        return Value::Object(info);
    }
    info.insert("scope".to_string(), value_field(resolved, "scope"));
    let tenant = env_str(&facts.env.scoped, "AZURE_TENANT_ID");
    if !tenant.is_empty() {
        info.insert("tenant_id_env".to_string(), Value::String(tenant));
    }
    info.insert(
        "env_sources".to_string(),
        Value::Array(sources.iter().cloned().map(Value::String).collect()),
    );
    if facts.probe.timed_out {
        info.insert(
            "error".to_string(),
            Value::String(format!(
                "Token probe timed out after {:.0}s",
                facts.env.timeout_seconds
            )),
        );
        info.insert("hint".to_string(), Value::String(TIMEOUT_HINT.to_string()));
        return Value::Object(info);
    }
    if let Some(error) = &facts.probe.error {
        info.insert("error".to_string(), Value::String(error.clone()));
        return Value::Object(info);
    }
    if facts.probe.token.is_none() {
        info.insert(
            "error".to_string(),
            Value::String("credential chain exhausted".to_string()),
        );
        return Value::Object(info);
    }
    info.insert("ok".to_string(), Value::Bool(true));
    info.insert("expires_on".to_string(), facts.probe.expires_on.clone());
    Value::Object(info)
}

/// `is_token_provider`: a callable Entra provider, not a string API key. A
/// callable is modeled by `value_kind == "callable"`.
pub fn is_token_provider(facts: &TokenFacts) -> bool {
    facts.value_kind == "callable"
}

/// The injected zero-arg provider's outcome, shared by
/// `materialize_bearer_for_http` (callable branch) and the httpx request hook.
fn provider_bearer(facts: &TokenFacts) -> Value {
    if facts.provider_kind == "ok" && !facts.provider_token.is_empty() {
        json!({"ok": facts.provider_token})
    } else {
        json!({"error": "token provider returned empty value"})
    }
}

/// `materialize_bearer_for_http` as a decision over the injected provider
/// result: `{"ok": token}` or `{"error": ValueError text}`.
pub fn materialize_bearer(facts: &TokenFacts) -> Value {
    if is_token_provider(facts) {
        return provider_bearer(facts);
    }
    if facts.value_kind == "string" && !facts.string_value.is_empty() {
        return json!({"ok": facts.string_value});
    }
    json!({"error": "no usable api_key / token provider"})
}

/// `_strip_auth_headers`: pop every `_AUTH_HEADERS` variant from the map.
pub fn strip_auth_headers(headers: &Value) -> Value {
    let mut map = match headers {
        Value::Object(existing) => existing.clone(),
        _ => Map::new(),
    };
    for name in AUTH_HEADERS {
        map.remove(name);
    }
    Value::Object(map)
}

/// The `_inject_auth` closure of `build_bearer_http_client`: strip pre-set
/// auth headers, then set `Authorization: Bearer …` (or `x-api-key` when the
/// injected `sends_as_api_key` predicate is true). A failed mint only strips,
/// so a clean 401 reaches the caller instead of a stale sentinel.
pub fn inject_auth_headers(facts: &AzureIdentityFacts, bearer: &Value) -> Value {
    let mut headers = match strip_auth_headers(&facts.headers.headers) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if let Some(token) = bearer.get("ok").and_then(Value::as_str) {
        if facts.headers.sends_as_api_key {
            headers.insert("x-api-key".to_string(), Value::String(token.to_string()));
        } else {
            headers.insert(
                "Authorization".to_string(),
                Value::String(format!("Bearer {token}")),
            );
        }
    }
    Value::Object(headers)
}

/// Combined outcomes of the ported helpers. `Serialize` is derived so the
/// parity replay can compare the struct directly against the recorded JSON.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AzureIdentityVerdict {
    pub config_from_dict: Value,
    pub resolved_config: Value,
    pub credential: Value,
    pub credential_route: String,
    pub env_sources: Vec<String>,
    pub install_failure: Value,
    pub has_credentials: bool,
    pub describe: Value,
    pub is_token_provider: bool,
    pub bearer: Value,
    pub stripped_headers: Value,
    pub injected_headers: Value,
}

/// Evaluate every ported decision against one injected fact bundle.
pub fn evaluate(facts: &AzureIdentityFacts) -> AzureIdentityVerdict {
    let from_dict = config_from_dict(&facts.config);
    let resolved = resolve_config(&facts.config);
    let credential = select_credential(facts, &resolved);
    let sources = env_sources(&facts.env);
    let failure = install_failure(&facts.install);
    let bearer = materialize_bearer(&facts.token);
    AzureIdentityVerdict {
        config_from_dict: from_dict,
        resolved_config: resolved.clone(),
        credential,
        credential_route: credential_route(facts).to_string(),
        env_sources: sources.clone(),
        has_credentials: has_credentials(&failure, &facts.probe),
        describe: describe_credential(facts, &failure, &resolved, &sources),
        is_token_provider: is_token_provider(&facts.token),
        bearer: bearer.clone(),
        stripped_headers: strip_auth_headers(&facts.headers.headers),
        injected_headers: inject_auth_headers(facts, &provider_bearer(&facts.token)),
        install_failure: failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_facts_take_the_ambient_chain() {
        let verdict = evaluate(&AzureIdentityFacts::default());
        assert_eq!(verdict.config_from_dict["scope"], SCOPE_AI_AZURE_DEFAULT);
        assert_eq!(verdict.credential["kind"], "default_chain");
        assert_eq!(verdict.credential_route, "default_chain");
        assert!(verdict.has_credentials);
        assert_eq!(verdict.bearer["ok"], "fake-jwt-not-real");
    }

    #[test]
    fn managed_identity_wins_before_multiplex_refusal() {
        let mut facts = AzureIdentityFacts::default();
        facts.credential.client = "CLIENT-PLACEHOLDER".to_string();
        facts.credential.multiplex = true;
        assert_eq!(evaluate(&facts).credential["kind"], "managed_identity");
    }

    #[test]
    fn tenant_and_client_without_secret_refuse_under_multiplex() {
        let mut facts = AzureIdentityFacts::default();
        facts.credential.tenant = "TENANT-PLACEHOLDER".to_string();
        facts.credential.client = "CLIENT-PLACEHOLDER".to_string();
        facts.credential.multiplex = true;
        assert_eq!(evaluate(&facts).credential["kind"], "refused");
    }

    #[test]
    fn auth_headers_are_stripped_case_sensitively() {
        let stripped = strip_auth_headers(&json!({
            "Authorization": "x", "authorization": "x", "Api-Key": "x",
            "api-key": "x", "X-Api-Key": "x", "x-api-key": "x", "Accept": "y",
        }));
        assert_eq!(stripped, json!({"Accept": "y"}));
    }
}
