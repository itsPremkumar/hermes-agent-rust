//! MCP client contract mirror — F4-MCP.
//!
//! Static mirror of the MCP client tool surface the pinned Python exposes
//! (`tools/mcp_tool.py` + the `tools.mcp_tool_*` family and its toolset
//! registration), pinned byte-for-byte by
//! `migration/fixtures/mcp_catalog.json` (recorded hermetically by
//! `migration/gen_mcp_catalog.py`) and replayed in
//! `tests/mcp_catalog_parity.rs`. Scope semantics are the pure projections of
//! `_mcp_registry_scope` / `_server_visible_in_scope` /
//! `tools.mcp_tool_scope` with the registry facts injected — the Rust never
//! reads session, profile or registry state.
//!
//! Deliberately NOT mirrored (SDK-dependent runtime behavior stays
//! Python-only, never faked): real MCP server connections, OAuth/keepalive/
//! reconnect state machines, the schema cache, native tool schemas (dynamic
//! per-server data) and the SHA-256 hash-suffix clamp of
//! `mcp_prefixed_tool_name` — [`prefixed_tool_name`] implements the natural
//! (<= 64 char) path only; the clamped form is recorded under
//! `tools.name_clamping_python_only` in the fixture.

use serde_json::{Map, Value};

/// `tools.mcp_tool_schema.MCP_TOOL_NAME_PREFIX`.
pub const TOOL_NAME_PREFIX: &str = "mcp__";

/// JSON-RPC 2.0 "method not found" (`tools.mcp_tool._JSONRPC_METHOD_NOT_FOUND`).
pub const JSONRPC_METHOD_NOT_FOUND: i32 = -32601;

/// `mcp.types.LATEST_PROTOCOL_VERSION` of the pinned SDK (post-probe runtime
/// value; the module-level fallback in `tools/mcp_tool.py` is the same string
/// once `_ensure_mcp_sdk()` has bound the SDK value).
pub const LATEST_PROTOCOL_VERSION: &str = "2026-07-28";

/// `tools.mcp_tool.LATEST_HANDSHAKE_VERSION` post-probe: the newest revision
/// the pinned SDK's `ClientSession.initialize()` speaks. The content-type
/// preflight probe still offers the wire-oldest `2025-03-26` envelope (see
/// [`PROBE_INITIALIZE_BODY`]).
pub const HANDSHAKE_PROTOCOL_VERSION: &str = "2025-11-25";

/// The literal `initialize` body of the Streamable-HTTP content-type preflight
/// POST (`tools.mcp_tool_transport._PROBE_INITIALIZE_BODY`, byte-exact).
pub const PROBE_INITIALIZE_BODY: &str = "{\"jsonrpc\":\"2.0\",\"id\":\"_probe\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{},\"clientInfo\":{\"name\":\"hermes-probe\",\"version\":\"0.1\"}}}";

/// JSON-RPC request/notification the client sends toward servers: `(method,
/// kind, sdk_type, emitted_by_sdk)` — the `emitted_by_sdk` flag records that
/// the pinned SDK's request class default for the method literal matched, so
/// an SDK bump that renames a wire method fails the parity gate.
pub type RpcMethodDef<'a> = (&'a str, &'a str, &'a str, bool);

/// Every request/notification class the client constructs, in fixture order.
pub static RPC_METHODS: &[RpcMethodDef<'static>] = &[
    ("initialize", "request", "InitializeRequest", true),
    ("server/discover", "request", "DiscoverRequest", true),
    ("ping", "request", "PingRequest", true),
    ("tools/list", "request", "ListToolsRequest", true),
    ("tools/call", "request", "CallToolRequest", true),
    ("resources/list", "request", "ListResourcesRequest", true),
    ("resources/read", "request", "ReadResourceRequest", true),
    ("resources/subscribe", "request", "SubscribeRequest", true),
    (
        "resources/unsubscribe",
        "request",
        "UnsubscribeRequest",
        true,
    ),
    ("prompts/list", "request", "ListPromptsRequest", true),
    ("prompts/get", "request", "GetPromptRequest", true),
    (
        "notifications/initialized",
        "notification",
        "InitializedNotification",
        true,
    ),
];

/// Server→client notifications the pinned SDK's `ServerNotification` union
/// delivers to the message handler (sorted, as recorded).
pub static SERVER_NOTIFICATION_METHODS: &[&str] = &[
    "notifications/cancelled",
    "notifications/elicitation/complete",
    "notifications/message",
    "notifications/progress",
    "notifications/prompts/list_changed",
    "notifications/resources/list_changed",
    "notifications/resources/updated",
    "notifications/subscriptions/acknowledged",
    "notifications/tools/list_changed",
];

/// `ClientSession` methods the client drives (sorted, as recorded).
pub static SESSION_METHODS: &[&str] = &[
    "adopt",
    "call_tool",
    "discover",
    "get_prompt",
    "initialize",
    "list_prompts",
    "list_resources",
    "list_tools",
    "read_resource",
    "send_notification",
    "send_ping",
    "send_request",
];

/// The events bridge's custom RPC methods
/// (`tools/mcp_tool_events.py::_send` literals, sorted).
pub static EVENTS_RPC_METHODS: &[&str] = &["events/list", "events/subscribe", "events/unsubscribe"];

/// MCP transport kinds in selection order (`stdio` from `command`,
/// `streamable_http` by default for `url` entries, `sse` pinned via
/// `transport: sse` or the latched Streamable-HTTP fallback).
pub static TRANSPORT_KINDS: &[&str] = &["stdio", "streamable_http", "sse"];

/// Content types a real Streamable-HTTP endpoint may return on the initial
/// POST/GET (`MCPServerTask._MCP_CONTENT_TYPES`).
pub static MCP_CONTENT_TYPES: &[&str] = &["application/json", "text/event-stream"];

/// Per-server config keys read across the `tools.mcp_tool_*` family
/// (source-scanned; `include`/`exclude` are `tools.<sub>` keys and
/// `tool_costs`/`spend_limit`/`cost_unit` the cost surface). Sorted.
pub static SERVER_CONFIG_KEYS: &[&str] = &[
    "allowed_models",
    "args",
    "auth",
    "client_cert",
    "client_key",
    "command",
    "connect_timeout",
    "cost_unit",
    "cwd",
    "disabled",
    "elicitation",
    "enabled",
    "env",
    "events",
    "exclude",
    "expose_client_tools",
    "headers",
    "identity_header",
    "include",
    "keepalive_interval",
    "lazy",
    "lifecycle",
    "log_level",
    "max_rpm",
    "max_tokens_cap",
    "max_tool_rounds",
    "model",
    "oauth",
    "protocol",
    "sampling",
    "skip_preflight",
    "spend_limit",
    "ssl_verify",
    "strict_redirect_headers",
    "timeout",
    "tool_costs",
    "tools",
    "transport",
    "trust",
    "url",
];

/// `tools.<...>` filter/selection sub-keys
/// (`mcp_tool_registration._make_tool_filter` + `_select_utility_schemas`).
pub static TOOLS_FILTER_KEYS: &[&str] = &["include", "exclude", "resources", "prompts"];

/// `tools.mcp_tool_costs.CONFIG_KEYS`.
pub static COST_CONFIG_KEYS: &[&str] = &["tool_costs", "spend_limit", "cost_unit"];

/// `mcp_servers.<name>.protocol` mode values accepted by
/// `_negotiate_session` (source-scanned, sorted).
pub static PROTOCOL_MODES: &[&str] = &[
    "2026-07-28",
    "auto",
    "handshake",
    "legacy",
    "modern",
    "stateless",
];

/// Trust tiers (`tools.mcp_tool._TRUST_FULL` / `_TRUST_UNTRUSTED`).
pub static TRUST_LEVELS: &[&str] = &["full", "untrusted"];

/// No static MCP toolset exists in `toolsets.TOOLSETS` (empty list as
/// recorded): MCP tools register at runtime under the `mcp-<server>` toolset
/// with a bare-name alias, so a server named like a built-in toolset still
/// surfaces. The recorded template lives in `toolset_surface` of the fixture.
pub static STATIC_MCP_TOOLSETS: &[&str] = &[];

/// One generated utility tool spec: `(handler_key, description template,
/// parameters JSON)`. Schemas are FROZEN wire bytes — the parameters JSON is
/// the exact serialization `_build_utility_schemas` emits, and the registry
/// schema dict is `{name, description, parameters}` in that key order.
pub type UtilitySpec<'a> = (&'a str, &'a str, &'a str);

/// `tools.mcp_tool_schema._UTILITY_TOOL_SPECS`, in declaration order.
pub static UTILITY_TOOL_SPECS: &[UtilitySpec<'static>] = &[
    (
        "list_resources",
        "List available resources from MCP server '{server}'",
        "{\"type\":\"object\",\"properties\":{}}",
    ),
    (
        "read_resource",
        "Read a resource by URI from MCP server '{server}'",
        "{\"type\":\"object\",\"properties\":{\"uri\":{\"type\":\"string\",\"description\":\"URI of the resource to read\"}},\"required\":[\"uri\"]}",
    ),
    (
        "list_prompts",
        "List available prompts from MCP server '{server}'",
        "{\"type\":\"object\",\"properties\":{}}",
    ),
    (
        "get_prompt",
        "Get a prompt by name from MCP server '{server}'",
        "{\"type\":\"object\",\"properties\":{\"name\":{\"type\":\"string\",\"description\":\"Name of the prompt to retrieve\"},\"arguments\":{\"type\":\"object\",\"description\":\"Optional arguments to pass to the prompt\",\"properties\":{},\"additionalProperties\":true}},\"required\":[\"name\"]}",
    ),
    (
        "list_event_types",
        "List the event types MCP server '{server}' can notify about, and your active subscriptions to them",
        "{\"type\":\"object\",\"properties\":{}}",
    ),
    (
        "subscribe_event",
        "Subscribe to an event from MCP server '{server}': each occurrence starts a new agent run with your instructions and delivers its result to the chosen target",
        "{\"type\":\"object\",\"properties\":{\"name\":{\"type\":\"string\",\"description\":\"Event type name from list_event_types\"},\"arguments\":{\"type\":\"object\",\"description\":\"Subscription arguments matching the event's inputSchema\",\"properties\":{},\"additionalProperties\":true},\"instructions\":{\"type\":\"string\",\"description\":\"What to do each time the event arrives (up to 2000 characters)\"},\"deliver\":{\"type\":\"string\",\"description\":\"Where each run's result goes: log, telegram, discord, slack, ...\"},\"deliver_chat_id\":{\"type\":\"string\",\"description\":\"Optional chat id on the deliver platform\"}},\"required\":[\"name\"]}",
    ),
    (
        "unsubscribe_event",
        "Cancel a subscription to an event from MCP server '{server}'",
        "{\"type\":\"object\",\"properties\":{\"name\":{\"type\":\"string\",\"description\":\"Event type name\"},\"arguments\":{\"type\":\"object\",\"description\":\"The same arguments the subscription was made with\",\"properties\":{},\"additionalProperties\":true}},\"required\":[\"name\"]}",
    ),
];

// ---------------------------------------------------------------------------
// Fallible query helpers over the static tables (no allocation on miss).
// ---------------------------------------------------------------------------

/// The RPC method table row for a JSON-RPC method name, or `None`.
pub fn rpc_method(method: &str) -> Option<(&'static str, &'static str, &'static str)> {
    RPC_METHODS
        .iter()
        .find(|(name, _, _, _)| *name == method)
        .map(|(name, kind, sdk_type, _)| (*name, *kind, *sdk_type))
}

/// True when the client sends this JSON-RPC method toward servers.
pub fn is_known_rpc_method(method: &str) -> bool {
    rpc_method(method).is_some()
}

/// The utility tool spec row for a handler key, or `None`.
pub fn utility_spec(handler_key: &str) -> Option<&'static UtilitySpec<'static>> {
    UTILITY_TOOL_SPECS
        .iter()
        .find(|(key, _, _)| *key == handler_key)
}

/// The utility-tool registry schema for `(handler_key, server_name)`:
/// `{"name": mcp__<server>__<key>, "description": template.format(server),
/// "parameters": <frozen JSON>}`. `None` for an unknown handler key.
pub fn utility_schema(handler_key: &str, server_name: &str) -> Option<Value> {
    let (key, description, parameters) = *utility_spec(handler_key)?;
    let mut object = Map::new();
    object.insert(
        "name".to_string(),
        Value::String(prefixed_tool_name(server_name, key)),
    );
    object.insert(
        "description".to_string(),
        Value::String(description.replace("{server}", server_name)),
    );
    object.insert(
        "parameters".to_string(),
        serde_json::from_str(parameters).ok()?,
    );
    Some(Value::Object(object))
}

/// True when `mcp_servers.<name>` may carry *key*.
pub fn is_server_config_key(key: &str) -> bool {
    SERVER_CONFIG_KEYS.contains(&key)
}

/// The transport a server config selects: `transport: sse` pins SSE on a `url`
/// entry, every other `url` entry is Streamable HTTP, everything else is stdio
/// (which needs `command`). `None` when the config names neither route (the
/// Python spawn then fails on the missing `command`).
pub fn transport_kind(config: &Value) -> Option<&'static str> {
    let object = config.as_object()?;
    if object.contains_key("url") {
        return Some(match object.get("transport").and_then(Value::as_str) {
            Some("sse") => "sse",
            _ => "streamable_http",
        });
    }
    if object.contains_key("command") {
        return Some("stdio");
    }
    None
}

/// `mcp_tool_health._is_http`: the URL in the config owns the route (a
/// `command` beside it is ignored with a warning in Python).
pub fn is_http_config(config: &Value) -> bool {
    config
        .as_object()
        .is_some_and(|object| object.contains_key("url"))
}

/// `tools.mcp_tool_common._parse_boolish`: bool/number as-is, the word table
/// for strings, everything else (including `null` and unparseable strings) the
/// default.
fn parse_boolish(value: Option<&Value>, default: bool) -> bool {
    const TRUE_WORDS: [&str; 4] = ["true", "1", "yes", "on"];
    const FALSE_WORDS: [&str; 4] = ["false", "0", "no", "off"];
    let Some(value) = value else {
        return default;
    };
    match value {
        Value::Null => default,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(default),
        Value::String(s) => {
            let lowered = s.trim().to_lowercase();
            if TRUE_WORDS.contains(&lowered.as_str()) {
                true
            } else if FALSE_WORDS.contains(&lowered.as_str()) {
                false
            } else {
                default
            }
        }
        _ => default,
    }
}

/// `tools.mcp_tool_common.mcp_server_enabled` — the ONE reader of `enabled`:
/// absent/null/unparseable is on, and the legacy `disabled: true` wins.
pub fn server_enabled(config: &Value) -> bool {
    parse_boolish(config.get("enabled"), true) && !parse_boolish(config.get("disabled"), false)
}

/// `tools.mcp_tool_registration._normalize_server_trust`: `None` is the compat
/// default `full`; an unrecognized value (a typo must never disable the gate)
/// fails closed to `untrusted`.
pub fn normalize_trust(value: Option<&str>) -> &'static str {
    match value {
        None => "full",
        Some(text) => match text.trim().to_lowercase().as_str() {
            "full" => "full",
            "untrusted" => "untrusted",
            _ => "untrusted",
        },
    }
}

/// `tools.mcp_tool_schema.mcp_prefixed_tool_name`: `mcp__<server>__<tool>`
/// with every char outside `[A-Za-z0-9_]` replaced by `_`. The >64-char
/// SHA-256 hash-suffix clamp is Python-only (see the module docstring).
pub fn prefixed_tool_name(server_name: &str, tool_name: &str) -> String {
    format!(
        "{}{}__{}",
        TOOL_NAME_PREFIX,
        sanitize_name_component(server_name),
        sanitize_name_component(tool_name)
    )
}

/// `tools.mcp_tool_schema.sanitize_mcp_name_component`.
fn sanitize_name_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `tools.mcp_tool_schema.matches_name_filter`: exact names literally, then
/// `*`/`?`/`[` entries as case-sensitive globs (fnmatchcase semantics).
pub fn matches_name_filter(tool_name: &str, patterns: &[&str]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    if patterns.contains(&tool_name) {
        return true;
    }
    patterns
        .iter()
        .any(|pattern| has_glob_meta(pattern) && fnmatchcase(tool_name, pattern))
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?') || pattern.contains('[')
}

/// `fnmatch.fnmatchcase` (case-sensitive, full match) for the `*`, `?` and
/// `[...]` forms the filter accepts; an unterminated `[` is a literal `[`.
fn fnmatchcase(name: &str, pattern: &str) -> bool {
    fn inner(pattern: &[u8], text: &[u8]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }
        match pattern[0] {
            b'*' => (0..=text.len()).any(|skip| inner(&pattern[1..], &text[skip..])),
            b'?' => !text.is_empty() && inner(&pattern[1..], &text[1..]),
            b'[' => {
                let mut idx = 1;
                let negate = idx < pattern.len() && pattern[idx] == b'!';
                if negate {
                    idx += 1;
                }
                let mut hit = false;
                let mut first = true;
                let mut closed = false;
                while idx < pattern.len() {
                    let c = pattern[idx];
                    if c == b']' && !first {
                        closed = true;
                        break;
                    }
                    first = false;
                    if idx + 2 < pattern.len()
                        && pattern[idx + 1] == b'-'
                        && pattern[idx + 2] != b']'
                    {
                        if let Some(&tc) = text.first() {
                            hit |= tc >= pattern[idx] && tc <= pattern[idx + 2];
                        }
                        idx += 3;
                    } else {
                        hit |= text.first() == Some(&c);
                        idx += 1;
                    }
                }
                if !closed {
                    // fnmatch treats a lone `[` literally.
                    return !text.is_empty() && text[0] == b'[' && inner(&pattern[1..], &text[1..]);
                }
                if text.is_empty() {
                    return false;
                }
                if hit == negate {
                    return false;
                }
                inner(&pattern[idx + 1..], &text[1..])
            }
            c => !text.is_empty() && text[0] == c && inner(&pattern[1..], &text[1..]),
        }
    }
    inner(pattern.as_bytes(), name.as_bytes())
}

// ---------------------------------------------------------------------------
// Registry-scope semantics (`tools.mcp_tool` + `tools.mcp_tool_scope`),
// pure projections with the registry facts injected.
// ---------------------------------------------------------------------------

/// Connection-ledger key (`tools.mcp_tool_scope.ServerKey`): the bare server
/// name outside a multiplexer, `(owner_scope, name)` under one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerKey {
    Bare(String),
    Scoped(String, String),
}

impl ServerKey {
    /// `_key_name`: the raw server name (the generated registry name is lossy
    /// and must never be re-parsed from it).
    pub fn key_name(&self) -> &str {
        match self {
            ServerKey::Bare(name) => name,
            ServerKey::Scoped(_, name) => name,
        }
    }

    /// `_key_scope`: the owning registry scope, `None` for a bare key.
    pub fn key_scope(&self) -> Option<&str> {
        match self {
            ServerKey::Bare(_) => None,
            ServerKey::Scoped(scope, _) => Some(scope),
        }
    }
}

/// `_server_key(name, scope)`: a `None` scope (no multiplexer) keeps the bare
/// name.
pub fn server_key(name: &str, scope: Option<&str>) -> ServerKey {
    match scope {
        None => ServerKey::Bare(name.to_string()),
        Some(scope) => ServerKey::Scoped(scope.to_string(), name.to_string()),
    }
}

/// `_mcp_registry_scope`: the session's own tool scope when one is bound, else
/// a profile overlay when this process serves profiles, else `None`.
/// `session_scope` mirrors `current_session_tool_scope()`,
/// `serves_routed_profile` the secret-scope check, and
/// `current_registry_scope` the registry's `current_scope_key()`.
pub fn registry_scope(
    session_scope: Option<&str>,
    serves_routed_profile: bool,
    current_registry_scope: Option<&str>,
) -> Option<String> {
    if let Some(session_scope) = session_scope {
        return Some(session_scope.to_string());
    }
    if !serves_routed_profile {
        return None;
    }
    current_registry_scope.map(str::to_string)
}

/// `_server_visible_in_scope` / `_key_visible_in_scope` with the ledger facts
/// injected: `None` scope sees everything; a scoped caller sees a connection
/// it owns (`owner` — from the explicit owner map for
/// `_server_visible_in_scope`, from the key itself for `_key_visible_in_scope`)
/// or one it adopted into (`adopted_scopes`).
pub fn server_visible_in_scope(
    owner: Option<&str>,
    adopted_scopes: &[&str],
    scope: Option<&str>,
) -> bool {
    let Some(scope) = scope else {
        return true;
    };
    owner == Some(scope) || adopted_scopes.contains(&scope)
}

/// `_resolve_server_key`: the connection key a call to *name* from *scope*
/// must use — its own key when connected or lazily registered, else a shared
/// connection it adopted, else its own (not yet existing) key.
pub fn resolve_server_key(
    name: &str,
    scope: Option<&str>,
    connected: &[ServerKey],
    lazy_registered: &[ServerKey],
    adopted_scopes: &[(ServerKey, Vec<String>)],
) -> ServerKey {
    let own = server_key(name, scope);
    if scope.is_none() || connected.contains(&own) || lazy_registered.contains(&own) {
        return own;
    }
    for (key, scopes) in adopted_scopes {
        if scopes.iter().any(|s| Some(s.as_str()) == scope)
            && key.key_name() == name
            && connected.contains(key)
        {
            return key.clone();
        }
    }
    own
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn utility_schema_shapes() {
        let schema = utility_schema("read_resource", "demo").expect("spec exists");
        assert_eq!(schema["name"], "mcp__demo__read_resource");
        assert!(utility_schema("no_such_key", "demo").is_none());
        assert_eq!(UTILITY_TOOL_SPECS.len(), 7);
    }

    #[test]
    fn transport_and_config_helpers() {
        assert_eq!(
            transport_kind(&json!({"url": "https://x/mcp", "transport": "sse"})),
            Some("sse")
        );
        assert_eq!(
            transport_kind(&json!({"url": "https://x/mcp"})),
            Some("streamable_http")
        );
        assert_eq!(transport_kind(&json!({"command": "npx x"})), Some("stdio"));
        assert_eq!(transport_kind(&json!({})), None);
        assert!(is_http_config(&json!({"url": "https://x/mcp"})));
        assert!(!is_http_config(&json!({"command": "npx x"})));
        assert!(server_enabled(&json!({})));
        assert!(!server_enabled(&json!({"disabled": true})));
        assert_eq!(normalize_trust(Some("FULL")), "full");
        assert_eq!(normalize_trust(Some("typo")), "untrusted");
    }

    #[test]
    fn naming_and_filters() {
        assert_eq!(
            prefixed_tool_name("my server", "get-weather"),
            "mcp__my_server__get_weather"
        );
        assert!(matches_name_filter("web_search", &["web_*"]));
        assert!(!matches_name_filter("web_search", &["WEB_*"]));
        assert!(!matches_name_filter("web_search", &[]));
        assert!(matches_name_filter("read-file", &["read?file"]));
        assert!(is_known_rpc_method("tools/list"));
        assert!(!is_known_rpc_method("tools/nope"));
    }

    #[test]
    fn scope_projection() {
        assert_eq!(
            registry_scope(Some("s1"), false, Some("p")),
            Some("s1".to_string())
        );
        assert_eq!(registry_scope(None, false, Some("p")), None);
        assert_eq!(registry_scope(None, true, Some("p")), Some("p".to_string()));
        let scoped = server_key("github", Some("profile-a"));
        assert_eq!(scoped.key_name(), "github");
        assert_eq!(scoped.key_scope(), Some("profile-a"));
        let bare = server_key("github", None);
        assert_eq!(bare.key_scope(), None);
    }
}
