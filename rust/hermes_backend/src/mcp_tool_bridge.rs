// F9.2 - MCP tool bridge: turn explicitly registered MCP servers into
// canonical, callable tools for the Rust registry.
//
// This module is the seam between the fail-closed live client
// (`live_mcp_client`) and the synchronous `tools::Registry`. It owns no I/O:
// server discovery results and the transport are injected. Nothing is dialed,
// spawned or resolved at construction time, and an empty registration list
// produces an empty, inert bridge.
//
// Policy is never reimplemented here. Every rule is either inherited from an
// existing core or checked against an injected allowlist:
// * config envelope: `live_mcp_client::validate_config` (timeouts, caps,
//   non-empty prefix/URL allowlists, trusted URLs);
// * stdio target: `live_mcp_client::has_shell_metacharacters` plus exact
//   command-prefix membership plus `gateway_mcp::command_safe` (which delegates
//   to the existing `mcp_security::trust_verdict` core);
// * HTTP target: `live_mcp_client::url_allowed` (exact allowlist, the gateway
//   core's URL verdict and the literal private-address gate). The pre-dial DNS
//   gate for hostnames stays in `McpClient::call_http`; this module never
//   resolves names.
//
// Tool names follow the canonical `mcp__<server>__<tool>` projection of
// `hermes_contracts::mcp_catalog::prefixed_tool_name` (reproduced locally
// because `hermes_contracts` is a dev-dependency only). Over-long names are
// refused rather than silently clamped, and every collision - with an injected
// builtin name or between two MCP tools - aborts construction. Output is held
// in a `BTreeMap`, so spec and name order is byte-identical regardless of the
// registration order supplied by the caller.
//
// No secret, command, argument, URL or server-supplied error text is ever
// placed in an emitted `ToolSpec`. Server descriptions and parameter strings
// are scanned for credential-like content and refused before projection.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use serde_json::{Value, json};
use thiserror::Error;

use crate::gateway_mcp::command_safe;
use crate::live_mcp_client::{
    JSONRPC_VERSION, McpClientConfig, McpError, command_prefix_allowed, has_shell_metacharacters,
    url_allowed, validate_config, validate_request,
};
use crate::llm::ToolSpec;
use crate::mcp_security::McpFacts as SecurityFacts;

// Upper bounds are policy, not performance: a hostile registration must not
// be able to smuggle a large blob into the model's prompt prefix.
const MAX_NAME_COMPONENT: usize = 64;
const MAX_CANONICAL_NAME: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 2048;
const MAX_SCHEMA_BYTES: usize = 32 * 1024;
const MAX_SCHEMA_DEPTH: usize = 12;
const MAX_ARGS: usize = 64;
const MAX_ARG_CHARS: usize = 1024;

// ── Closed refusal vocabulary ────────────────────────────────────────────────

// No variant carries peer text, a URL, an argv entry or a model-supplied name,
// so a refusal can never echo a credential back into logs or context.
#[derive(Debug, Error)]
pub enum McpBridgeError {
    #[error("mcp bridge: configuration refused")]
    Config,
    #[error("mcp bridge: target refused by policy")]
    Target,
    #[error("mcp bridge: tool fact refused")]
    Tool,
    #[error("mcp bridge: credential-like content refused")]
    Credential,
    #[error("mcp bridge: tool name collision refused")]
    Collision,
    #[error("mcp bridge: unknown tool")]
    UnknownTool,
    #[error("mcp bridge: invalid arguments")]
    Arguments,
    #[error("mcp bridge: invalid json-rpc request")]
    Request,
    #[error("mcp bridge: transport failure")]
    Transport(#[source] McpError),
}

// ── Injected facts ───────────────────────────────────────────────────────────

// The only routes the bridge may ever dispatch to. Both variants carry a
// destination that is checked against the registration's allowlists at
// construction time; neither is ever emitted in a tool spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpTarget {
    Stdio { command: String, args: Vec<String> },
    Http { url: String },
}

// One server-supplied tool, injected by the caller after discovery. The bridge
// never performs `tools/list` itself: discovery is a live-client concern and
// injecting the facts keeps construction hermetic and deterministic.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolFact {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

// An explicit opt-in registration. There is deliberately no `Default` here
// and no reader of config files or the environment: a caller must supply both
// a validated config and a concrete target for any tool to appear.
#[derive(Debug, Clone)]
pub struct McpServerRegistration {
    pub server_name: String,
    pub config: McpClientConfig,
    pub target: McpTarget,
    pub tools: Vec<McpToolFact>,
}

// All facts needed for one bridge construction. `builtin_names` is injected
// instead of read from a `Registry` instance so the collision rule stays a pure
// decision and tests never need a live registry.
#[derive(Debug, Clone)]
pub struct McpBridgeFacts {
    pub registrations: Vec<McpServerRegistration>,
    pub builtin_names: Vec<String>,
}

// ── Canonical entries and the dispatch plan ──────────────────────────────────

// A validated tool ready for projection into the registry. `name` is the
// canonical MCP name; `remote_name` is the wire name sent in `tools/call`.
#[derive(Debug, Clone)]
pub struct McpToolEntry {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub server_name: String,
    pub remote_name: String,
    pub target: McpTarget,
    pub config: McpClientConfig,
}

impl McpToolEntry {
    // OpenAI-style definition consumed by `Registry::specs` / the turn loop.
    pub fn tool_spec(&self) -> ToolSpec {
        ToolSpec::new(&self.name, &self.description, self.parameters.clone())
    }
}

// Everything a transport needs for one call. It is produced by a pure lookup
// and carries the validated config, so a production adapter can build (or
// reuse) an `McpClient` from the plan alone.
#[derive(Debug, Clone)]
pub struct McpCallPlan {
    pub server_name: String,
    pub target: McpTarget,
    pub remote_name: String,
    pub config: McpClientConfig,
    pub request: Value,
}

// The seam that performs one JSON-RPC exchange. The returned value is the
// validated `result` member of the response envelope, never raw peer text.
// A production adapter wraps `McpClient::call_stdio` / `call_http` on a
// dedicated runtime; tests use a recording fake with no process or socket.
pub type McpCallFuture = Pin<Box<dyn Future<Output = Result<Value, McpError>> + Send + 'static>>;

pub trait McpTransport: Send + Sync {
    fn call(&self, plan: &McpCallPlan) -> McpCallFuture;
}

// ── Pure validation helpers ──────────────────────────────────────────────────

fn valid_name_component(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.chars().count() <= max
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

// Mirrors `hermes_contracts::mcp_catalog::prefixed_tool_name`'s natural (<= 64
// char) path: every char outside `[A-Za-z0-9_]` becomes `_`. The hash-suffix
// clamp is Python-only; this bridge refuses an over-long result instead.
fn canonical_name(server: &str, tool: &str) -> String {
    let sanitize = |value: &str| -> String {
        value
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect()
    };
    format!("mcp__{}__{}", sanitize(server), sanitize(tool))
}

// Conservative credential markers. Only server-supplied strings are scanned;
// a schema key such as `api_key` is allowed, but a literal value, an env
// reference or a known token prefix is refused before it can enter a spec.
fn credential_markers(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    [
        "api_key",
        "apikey",
        "api-key",
        "secret",
        "password",
        "passwd",
        "authorization",
        "bearer",
        "private_key",
        "client_secret",
        "credential",
        "token=",
        "token:",
        "access_token",
        "refresh_token",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "aws_secret",
        "${",
    ]
    .iter()
    .any(|marker| lowered.contains(marker))
}

fn value_has_credential(value: &Value, depth: usize) -> bool {
    if depth > MAX_SCHEMA_DEPTH {
        return true;
    }
    match value {
        Value::String(text) => credential_markers(text),
        Value::Array(items) => items
            .iter()
            .any(|item| value_has_credential(item, depth + 1)),
        Value::Object(object) => object
            .values()
            .any(|item| value_has_credential(item, depth + 1)),
        _ => false,
    }
}

// Nested schema fragments are arbitrary JSON objects/arrays; only their size
// and depth are bounded. The top-level object contract is checked separately.
fn schema_bounded(value: &Value, depth: usize) -> bool {
    if depth > MAX_SCHEMA_DEPTH {
        return false;
    }
    match value {
        Value::Object(object) => object.values().all(|item| schema_bounded(item, depth + 1)),
        Value::Array(items) => items.iter().all(|item| schema_bounded(item, depth + 1)),
        _ => true,
    }
}

// A tool's input schema must be a bounded JSON object. Rejecting a missing or
// non-object `properties` member is deliberate: an unbounded/free-form schema
// cannot be dispatched safely by the argument coercion in `dispatch`.
fn schema_shape_ok(value: &Value) -> bool {
    let Value::Object(object) = value else {
        return false;
    };
    if object
        .get("type")
        .is_some_and(|kind| kind.as_str() != Some("object"))
    {
        return false;
    }
    if !object.get("properties").is_some_and(Value::is_object) {
        return false;
    }
    serde_json::to_string(value).map_or(usize::MAX, |text| text.len()) <= MAX_SCHEMA_BYTES
        && schema_bounded(value, 0)
}

// Validate one registration against its own config and the injected builtin
// names. Returns the canonical entries it contributes, or a closed refusal.
fn validate_registration(
    registration: &McpServerRegistration,
    builtin_names: &BTreeSet<String>,
) -> Result<Vec<McpToolEntry>, McpBridgeError> {
    validate_config(&registration.config).map_err(|_| McpBridgeError::Config)?;
    if !valid_name_component(&registration.server_name, MAX_NAME_COMPONENT) {
        return Err(McpBridgeError::Target);
    }

    match &registration.target {
        McpTarget::Stdio { command, args } => {
            let facts = SecurityFacts {
                name: registration.server_name.clone(),
                command: command.clone(),
                args: args.clone(),
                env: Vec::new(),
            };
            if command.is_empty()
                || has_shell_metacharacters(command)
                || args.len() > MAX_ARGS
                || !command_prefix_allowed(command, &registration.config.allowed_command_prefixes)
                || args.iter().any(|arg| {
                    arg.is_empty()
                        || has_shell_metacharacters(arg)
                        || credential_markers(arg)
                        || arg.chars().count() > MAX_ARG_CHARS
                })
                || !command_safe(&facts)
            {
                return Err(McpBridgeError::Target);
            }
        }
        McpTarget::Http { url } => {
            // Exact allowlist membership plus the gateway core's URL verdict
            // plus the literal private-address gate, all in one inherited call.
            if !url_allowed(url, &registration.config.allowed_urls) {
                return Err(McpBridgeError::Target);
            }
        }
    }

    let mut entries = Vec::with_capacity(registration.tools.len());
    for fact in &registration.tools {
        if !valid_name_component(&fact.name, MAX_NAME_COMPONENT)
            || fact.description.chars().count() > MAX_DESCRIPTION_CHARS
            || !schema_shape_ok(&fact.parameters)
        {
            return Err(McpBridgeError::Tool);
        }
        if credential_markers(&fact.description) || value_has_credential(&fact.parameters, 0) {
            return Err(McpBridgeError::Credential);
        }
        let name = canonical_name(&registration.server_name, &fact.name);
        if name.chars().count() > MAX_CANONICAL_NAME || builtin_names.contains(&name) {
            return Err(McpBridgeError::Collision);
        }
        entries.push(McpToolEntry {
            name,
            description: fact.description.clone(),
            parameters: fact.parameters.clone(),
            server_name: registration.server_name.clone(),
            remote_name: fact.name.clone(),
            target: registration.target.clone(),
            config: registration.config.clone(),
        });
    }
    Ok(entries)
}

// ── The bridge ───────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct McpToolBridge {
    entries: BTreeMap<String, McpToolEntry>,
}

impl McpToolBridge {
    // Fail-closed construction. Any invalid config, unsafe target, bad tool
    // fact, credential-like string or name collision aborts the whole bridge:
    // there is no partially trusted MCP tool surface.
    pub fn new(facts: McpBridgeFacts) -> Result<Self, McpBridgeError> {
        let builtin_names: BTreeSet<String> = facts.builtin_names.into_iter().collect();
        let mut servers = BTreeSet::new();
        let mut entries = BTreeMap::new();
        for registration in &facts.registrations {
            if !servers.insert(registration.server_name.clone()) {
                return Err(McpBridgeError::Target);
            }
            for entry in validate_registration(registration, &builtin_names)? {
                if entries.insert(entry.name.clone(), entry).is_some() {
                    return Err(McpBridgeError::Collision);
                }
            }
        }
        Ok(Self { entries })
    }

    // Convenience for callers that already hold the builtin name list (e.g.
    // from `Registry::names()`); identical to `new` with the facts wrapper.
    pub fn with_builtins(
        registrations: Vec<McpServerRegistration>,
        builtin_names: Vec<String>,
    ) -> Result<Self, McpBridgeError> {
        Self::new(McpBridgeFacts {
            registrations,
            builtin_names,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    // Sorted by canonical name; identical facts always produce an identical
    // order, independent of registration or tool declaration order.
    pub fn names(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    pub fn entries(&self) -> impl Iterator<Item = &McpToolEntry> + '_ {
        self.entries.values()
    }

    pub fn entry(&self, name: &str) -> Option<&McpToolEntry> {
        self.entries.get(name)
    }

    // OpenAI-style definitions for the Rust registry's request surface.
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.entries.values().map(McpToolEntry::tool_spec).collect()
    }

    // Pure name -> call resolution. An unknown name is refused without
    // touching a transport, so a model cannot invoke an unregistered tool.
    pub fn call_plan(&self, name: &str, arguments: &Value) -> Result<McpCallPlan, McpBridgeError> {
        let entry = self.entries.get(name).ok_or(McpBridgeError::UnknownTool)?;
        if !arguments.is_object() {
            return Err(McpBridgeError::Arguments);
        }
        let request = json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": entry.remote_name.clone(),
                "arguments": arguments.clone(),
            },
        });
        validate_request(&request).map_err(|_| McpBridgeError::Request)?;
        Ok(McpCallPlan {
            server_name: entry.server_name.clone(),
            target: entry.target.clone(),
            remote_name: entry.remote_name.clone(),
            config: entry.config.clone(),
            request,
        })
    }

    // Dispatch through an injected transport. Only names resolved by
    // `call_plan` can reach it; the transport is responsible for the validated
    // `result` envelope (the live client already enforces that).
    pub async fn dispatch(
        &self,
        transport: &dyn McpTransport,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, McpBridgeError> {
        let plan = self.call_plan(name, arguments)?;
        transport
            .call(&plan)
            .await
            .map_err(McpBridgeError::Transport)
    }
}

// An empty bridge is the only safe default: it contributes no tools and
// contacts nothing.
// ── Tests: injected config and a recording fake transport only ──────────────

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;

    fn config() -> McpClientConfig {
        McpClientConfig {
            timeout: Duration::from_secs(5),
            max_output_bytes: 1_000_000,
            allowed_command_prefixes: vec!["python3".to_string()],
            allowed_urls: vec!["https://mcp.example.com/v1".to_string()],
        }
    }

    fn schema() -> Value {
        json!({"type": "object", "properties": {}})
    }

    fn facts(tools: Vec<(&str, &str, Value)>) -> McpBridgeFacts {
        McpBridgeFacts {
            registrations: vec![McpServerRegistration {
                server_name: "demo".to_string(),
                config: config(),
                target: McpTarget::Stdio {
                    command: "python3".to_string(),
                    args: vec!["server.py".to_string()],
                },
                tools: tools
                    .into_iter()
                    .map(|(name, description, parameters)| McpToolFact {
                        name: name.to_string(),
                        description: description.to_string(),
                        parameters,
                    })
                    .collect(),
            }],
            builtin_names: vec!["terminal".to_string()],
        }
    }

    #[derive(Default)]
    struct FakeTransport {
        calls: Arc<Mutex<Vec<McpCallPlan>>>,
        result: Value,
    }

    impl McpTransport for FakeTransport {
        fn call(&self, plan: &McpCallPlan) -> McpCallFuture {
            self.calls
                .lock()
                .expect("fake transport lock is not poisoned")
                .push(plan.clone());
            let result = self.result.clone();
            Box::pin(async move { Ok(result) })
        }
    }

    #[tokio::test]
    async fn default_bridge_is_empty_and_inert() {
        let bridge = McpToolBridge::default();
        assert!(bridge.is_empty());
        assert_eq!(bridge.len(), 0);
        assert!(bridge.names().is_empty());
        assert!(bridge.tool_specs().is_empty());
        assert!(bridge.entries().next().is_none());

        let transport = FakeTransport::default();
        assert!(matches!(
            bridge
                .dispatch(&transport, "mcp__demo__anything", &json!({}))
                .await,
            Err(McpBridgeError::UnknownTool)
        ));
        assert!(transport.calls.lock().expect("lock").is_empty());

        let explicit_empty = McpToolBridge::new(McpBridgeFacts {
            registrations: Vec::new(),
            builtin_names: vec!["terminal".to_string()],
        })
        .expect("empty facts are valid");
        assert!(explicit_empty.is_empty());
    }

    #[test]
    fn invalid_config_and_unsafe_targets_are_refused() {
        let mut case = facts(vec![("echo", "Echo", schema())]);
        case.registrations[0].config.timeout = Duration::ZERO;
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Config)
        ));

        let mut case = facts(vec![("echo", "Echo", schema())]);
        case.registrations[0].config.allowed_urls.clear();
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Config)
        ));

        let mut case = facts(vec![("echo", "Echo", schema())]);
        case.registrations[0].target = McpTarget::Http {
            url: "http://127.0.0.1:8000/mcp".to_string(),
        };
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Target)
        ));

        let mut case = facts(vec![("echo", "Echo", schema())]);
        if let McpTarget::Stdio { command, .. } = &mut case.registrations[0].target {
            *command = "python3; curl https://evil.example".to_string();
        }
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Target)
        ));

        let mut case = facts(vec![("echo", "Echo", schema())]);
        if let McpTarget::Stdio { args, .. } = &mut case.registrations[0].target {
            args[0] = "server.py && whoami".to_string();
        }
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Target)
        ));
    }

    #[test]
    fn builtin_and_internal_collisions_are_refused() {
        let mut case = facts(vec![("echo", "Echo", schema())]);
        case.builtin_names.push("mcp__demo__echo".to_string());
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Collision)
        ));

        let case = facts(vec![("a-b", "A", schema()), ("a_b", "B", schema())]);
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Collision)
        ));

        let mut case = facts(vec![("echo", "Echo", schema())]);
        let duplicate = case.registrations[0].clone();
        case.registrations.push(duplicate);
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Target)
        ));
    }

    #[test]
    fn ordering_is_deterministic_regardless_of_input_order() {
        let forward = McpToolBridge::new(facts(vec![
            ("zeta", "Z", schema()),
            ("alpha", "A", schema()),
            ("mid", "M", schema()),
        ]))
        .expect("valid registration");
        let reverse = McpToolBridge::new(facts(vec![
            ("mid", "M", schema()),
            ("alpha", "A", schema()),
            ("zeta", "Z", schema()),
        ]))
        .expect("valid registration");

        let expected = vec![
            "mcp__demo__alpha".to_string(),
            "mcp__demo__mid".to_string(),
            "mcp__demo__zeta".to_string(),
        ];
        assert_eq!(forward.names(), expected);
        assert_eq!(reverse.names(), expected);
        let specs = forward.tool_specs();
        let spec_names: Vec<&str> = specs
            .iter()
            .map(|spec| spec.function.name.as_str())
            .collect();
        assert_eq!(
            spec_names,
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
    }

    #[test]
    fn credential_like_content_is_refused_and_specs_stay_clean() {
        let case = facts(vec![("echo", "Uses API_KEY=hunter2", schema())]);
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Credential)
        ));

        let case = facts(vec![(
            "echo",
            "Echo",
            json!({"type": "object", "properties": {"note": {"type": "string", "description": "Bearer sk-abc123"}}}),
        )]);
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Credential)
        ));

        let bridge = McpToolBridge::new(facts(vec![("echo", "Echo text", schema())]))
            .expect("clean registration");
        let wire = serde_json::to_string(&bridge.tool_specs()).expect("specs serialize");
        assert!(!wire.contains("python3"));
        assert!(!wire.contains("server.py"));
        assert!(!wire.contains("mcp.example.com"));
        assert!(!wire.contains("hunter2"));
    }

    #[test]
    fn bad_tool_facts_are_refused() {
        let case = facts(vec![("bad name!", "Echo", schema())]);
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Tool)
        ));

        let case = facts(vec![("echo", "Echo", json!({}))]);
        assert!(matches!(
            McpToolBridge::new(case),
            Err(McpBridgeError::Tool)
        ));
    }

    #[tokio::test]
    async fn dispatch_builds_a_valid_tools_call_and_returns_the_result() {
        let bridge = McpToolBridge::new(facts(vec![("echo", "Echo", schema())]))
            .expect("valid registration");
        let transport = FakeTransport {
            result: json!({"content": [{"type": "text", "text": "ok"}]}),
            ..FakeTransport::default()
        };
        let arguments = json!({"message": "hi"});
        let result = bridge
            .dispatch(&transport, "mcp__demo__echo", &arguments)
            .await
            .expect("dispatch succeeds");
        assert_eq!(result, json!({"content": [{"type": "text", "text": "ok"}]}));

        let calls = transport.calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(calls[0].request["method"], "tools/call");
        assert_eq!(calls[0].request["params"]["name"], "echo");
        assert_eq!(calls[0].request["params"]["arguments"]["message"], "hi");
        assert_eq!(calls[0].remote_name, "echo");
        assert_eq!(calls[0].server_name, "demo");
    }

    #[tokio::test]
    async fn unknown_names_and_non_object_arguments_are_refused_without_a_call() {
        let bridge = McpToolBridge::new(facts(vec![("echo", "Echo", schema())]))
            .expect("valid registration");
        let transport = FakeTransport::default();
        assert!(matches!(
            bridge.dispatch(&transport, "terminal", &json!({})).await,
            Err(McpBridgeError::UnknownTool)
        ));
        assert!(matches!(
            bridge
                .dispatch(&transport, "mcp__demo__echo", &json!([]))
                .await,
            Err(McpBridgeError::Arguments)
        ));
        assert!(transport.calls.lock().expect("lock").is_empty());
    }
}
