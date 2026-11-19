//! F4-MCP contract gate: the MCP client tool surface, protocol method names,
//! server-config surface and registry-scope semantics must match the pinned
//! Python (`migration/gen_mcp_catalog.py`) exactly.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::mcp_catalog::{
    COST_CONFIG_KEYS, EVENTS_RPC_METHODS, HANDSHAKE_PROTOCOL_VERSION, JSONRPC_METHOD_NOT_FOUND,
    LATEST_PROTOCOL_VERSION, MCP_CONTENT_TYPES, PROBE_INITIALIZE_BODY, PROTOCOL_MODES, RPC_METHODS,
    SERVER_CONFIG_KEYS, SERVER_NOTIFICATION_METHODS, SESSION_METHODS, STATIC_MCP_TOOLSETS,
    ServerKey, TOOLS_FILTER_KEYS, TRANSPORT_KINDS, UTILITY_TOOL_SPECS, is_http_config,
    is_known_rpc_method, is_server_config_key, matches_name_filter, normalize_trust,
    prefixed_tool_name, registry_scope, resolve_server_key, rpc_method, server_enabled, server_key,
    server_visible_in_scope, transport_kind, utility_schema, utility_spec,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/mcp_catalog.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_mcp_catalog.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn str_list(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_str().unwrap_or(""))
        .collect()
}

/// Fixture-encoded connection key: a bare name string or a `[scope, name]`
/// pair (`tools.mcp_tool_scope.ServerKey`).
fn decode_key(value: &Value) -> ServerKey {
    match value.as_str() {
        Some(name) => server_key(name, None),
        None => server_key(
            value[1].as_str().unwrap_or(""),
            Some(value[0].as_str().unwrap_or("")),
        ),
    }
}

fn encode_key(key: &ServerKey) -> Value {
    match key {
        ServerKey::Bare(name) => json!(name),
        ServerKey::Scoped(scope, name) => json!([scope, name]),
    }
}

#[test]
fn protocol_constants_match_python() {
    let data = fixture();
    let protocol = &data["protocol"];
    assert_eq!(
        LATEST_PROTOCOL_VERSION,
        protocol["latest_protocol_version"].as_str().unwrap_or("")
    );
    assert_eq!(
        HANDSHAKE_PROTOCOL_VERSION,
        protocol["handshake_version"].as_str().unwrap_or("")
    );
    assert_eq!(
        JSONRPC_METHOD_NOT_FOUND,
        protocol["jsonrpc_method_not_found"].as_i64().unwrap_or(0) as i32
    );
    assert_eq!(
        PROBE_INITIALIZE_BODY,
        protocol["probe_initialize_body"].as_str().unwrap_or("")
    );
}

#[test]
fn rpc_methods_match_python() {
    let data = fixture();
    let methods = data["protocol"]["methods"].as_array().expect("array");
    assert_eq!(RPC_METHODS.len(), methods.len(), "method count drifted");
    for (actual, expected) in RPC_METHODS.iter().zip(methods.iter()) {
        assert_eq!(actual.0, expected["method"].as_str().unwrap_or(""));
        assert_eq!(actual.1, expected["kind"].as_str().unwrap_or(""));
        assert_eq!(actual.2, expected["sdk_type"].as_str().unwrap_or(""));
        assert_eq!(
            actual.3,
            expected["emitted_by_sdk"].as_bool().unwrap_or(false)
        );
    }
    let notifications = str_list(&data["protocol"]["server_notification_methods"]);
    assert_eq!(SERVER_NOTIFICATION_METHODS, notifications.as_slice());
    let sessions = str_list(&data["protocol"]["session_methods"]);
    assert_eq!(SESSION_METHODS, sessions.as_slice());
    let events = str_list(&data["protocol"]["events_rpc_methods"]);
    assert_eq!(EVENTS_RPC_METHODS, events.as_slice());
    assert!(is_known_rpc_method("tools/list"));
    assert!(rpc_method("no.such.method").is_none());
}

#[test]
fn transports_match_python() {
    let data = fixture();
    let transports = &data["transports"];
    let kinds = str_list(&transports["kinds"]);
    assert_eq!(TRANSPORT_KINDS, kinds.as_slice(), "transport kinds drifted");
    let content_types = str_list(&transports["content_types"]);
    assert_eq!(
        MCP_CONTENT_TYPES,
        content_types.as_slice(),
        "content types drifted"
    );
    for case in transports["is_http_cases"].as_array().expect("array") {
        assert_eq!(
            is_http_config(&case["config"]),
            case["expected"].as_bool().unwrap_or(false),
            "case={case}"
        );
    }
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
}

#[test]
fn config_surface_matches_python() {
    let data = fixture();
    let config = &data["config"];
    let keys = str_list(&config["server_keys"]);
    assert_eq!(
        SERVER_CONFIG_KEYS,
        keys.as_slice(),
        "server config keys drifted"
    );
    let filter_keys = str_list(&config["tools_filter_keys"]);
    assert_eq!(
        TOOLS_FILTER_KEYS,
        filter_keys.as_slice(),
        "tools filter keys drifted"
    );
    let cost_keys = str_list(&config["cost_keys"]);
    assert_eq!(COST_CONFIG_KEYS, cost_keys.as_slice(), "cost keys drifted");
    let modes = str_list(&config["protocol_mode_values"]);
    assert_eq!(
        PROTOCOL_MODES,
        modes.as_slice(),
        "protocol mode values drifted"
    );
    for case in config["enabled_cases"].as_array().expect("array") {
        assert_eq!(
            server_enabled(&case["config"]),
            case["expected"].as_bool().unwrap_or(false),
            "case={case}"
        );
    }
    for case in config["trust_cases"].as_array().expect("array") {
        assert_eq!(
            normalize_trust(case["value"].as_str()),
            case["expected"].as_str().unwrap_or(""),
            "case={case}"
        );
    }
    assert!(is_server_config_key("trust"));
    assert!(!is_server_config_key("not_a_real_key"));
}

#[test]
fn tool_schemas_match_python() {
    let data = fixture();
    let tools = &data["tools"];
    assert_eq!(tools["tool_name_prefix"].as_str().unwrap_or(""), "mcp__");
    for case in tools["name_cases"].as_array().expect("array") {
        assert_eq!(
            prefixed_tool_name(
                case["server"].as_str().unwrap_or(""),
                case["tool"].as_str().unwrap_or("")
            ),
            case["expected"].as_str().unwrap_or(""),
            "case={case}"
        );
    }
    let handler_keys: Vec<&str> = UTILITY_TOOL_SPECS.iter().map(|(key, _, _)| *key).collect();
    assert_eq!(
        handler_keys.as_slice(),
        str_list(&tools["utility_handler_keys"]).as_slice(),
        "utility handler keys drifted"
    );
    for expected in tools["utility_schemas"].as_array().expect("array") {
        let schema = utility_schema(expected["handler_key"].as_str().unwrap_or(""), "demo");
        let schema = schema.expect("spec exists");
        assert_eq!(
            schema, expected["schema"],
            "key={}",
            expected["handler_key"]
        );
    }
    assert!(utility_spec("no_such_key").is_none());
    for case in tools["filter_cases"].as_array().expect("array") {
        let patterns = str_list(&case["patterns"]);
        assert_eq!(
            matches_name_filter(case["tool_name"].as_str().unwrap_or(""), &patterns),
            case["expected"].as_bool().unwrap_or(false),
            "case={case}"
        );
    }
}

#[test]
fn scope_semantics_match_python() {
    let data = fixture();
    let scope = &data["scope"];

    for case in scope["registry_scope_cases"].as_array().expect("array") {
        assert_eq!(
            registry_scope(
                case["session_scope"].as_str(),
                case["serves_routed_profile"].as_bool().unwrap_or(false),
                case["current_scope"].as_str(),
            ),
            case["expected"].as_str().map(str::to_string),
            "case={case}"
        );
    }

    for case in scope["server_key_cases"].as_array().expect("array") {
        let key = server_key(case["name"].as_str().unwrap_or(""), case["scope"].as_str());
        assert_eq!(encode_key(&key), case["expected"], "case={case}");
    }

    for case in scope["key_accessor_cases"].as_array().expect("array") {
        let key = decode_key(&case["key"]);
        assert_eq!(key.key_name(), case["name"].as_str().unwrap_or(""));
        assert_eq!(key.key_scope(), case["scope"].as_str(), "case={case}");
    }

    for case in scope["server_visible_cases"].as_array().expect("array") {
        let adopted = str_list(&case["adopted"]);
        assert_eq!(
            server_visible_in_scope(case["owner"].as_str(), &adopted, case["scope"].as_str()),
            case["expected"].as_bool().unwrap_or(false),
            "case={case}"
        );
    }

    for case in scope["key_visible_cases"].as_array().expect("array") {
        let adopted = str_list(&case["adopted"]);
        let key = decode_key(&case["key"]);
        assert_eq!(
            server_visible_in_scope(key.key_scope(), &adopted, case["scope"].as_str()),
            case["expected"].as_bool().unwrap_or(false),
            "case={case}"
        );
    }

    for case in scope["resolve_server_key_cases"].as_array().expect("array") {
        let connected: Vec<ServerKey> = case["servers"]
            .as_array()
            .expect("array")
            .iter()
            .map(decode_key)
            .collect();
        let lazy: Vec<ServerKey> = case["lazy"]
            .as_array()
            .expect("array")
            .iter()
            .map(decode_key)
            .collect();
        let adopted: Vec<(ServerKey, Vec<String>)> = case["tool_scopes"]
            .as_array()
            .expect("array")
            .iter()
            .map(|entry| {
                (
                    decode_key(&entry["key"]),
                    str_list(&entry["scopes"])
                        .into_iter()
                        .map(str::to_string)
                        .collect(),
                )
            })
            .collect();
        let resolved = resolve_server_key(
            case["name"].as_str().unwrap_or(""),
            case["scope"].as_str(),
            &connected,
            &lazy,
            &adopted,
        );
        assert_eq!(encode_key(&resolved), case["expected"], "case={case}");
    }
}

#[test]
fn toolset_surface_matches_python() {
    let data = fixture();
    let surface = &data["toolset_surface"];
    assert_eq!(
        STATIC_MCP_TOOLSETS,
        str_list(&surface["static_mcp_toolsets"]).as_slice(),
        "static toolsets grew an mcp entry"
    );
    assert_eq!(
        surface["toolset_alias_template"].as_str().unwrap_or(""),
        "mcp-{name}"
    );
    assert!(
        surface["alias_registration_in_source"]
            .as_bool()
            .unwrap_or(false)
    );
}
