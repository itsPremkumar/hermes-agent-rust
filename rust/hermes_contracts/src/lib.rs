//! Canonical, language-neutral wire contracts for Hermes.
//!
//! A single source of truth for the JSON shapes shared by the agent, tools,
//! TUI/Desktop RPC and ACP. Generated TypeScript must be validated against
//! these golden shapes (never hand-edited).

#![forbid(unsafe_code)]
#![deny(warnings)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod acp;
pub mod backend_catalogs;
pub mod billing_links;
pub mod catalog_query;
pub mod cli_catalog;
pub mod config_diagnostics;
pub mod config_issues;
pub mod config_keys;
pub mod config_value_checks;
pub mod dashboard_routes;
pub mod gateway_adapters;
pub mod mcp_catalog;
pub mod rpc_dispatch;
pub mod rpc_methods;
pub mod tool_schemas;

pub use billing_links::{
    LinkFacts, LinkVerdict, base_url_host_matches, build_billing_block, is_nous_inference_route,
    resolve_provider_link,
};
pub use config_diagnostics::{
    DiagnosticVerdict, DiagnosticsFacts, config_check_diagnostics, validate_platform_toolsets,
    validate_voice,
};
pub use config_issues::{
    IssueFacts, IssueVerdict, format_auth_hint, format_config_warnings, require_fields,
    validate_custom_providers, validate_entry_list, validate_fallback_model, validate_structure,
};
pub use config_value_checks::{
    ValueCheckFacts, ValueCheckVerdict, cfg_get, container_slots, looks_structured_value,
    shlex_quote, validate_quoted_containers, validate_timezone,
};

/// OpenAI-style function tool definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl ToolSpec {
    pub fn new(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            kind: "function".to_string(),
            function: FunctionSpec {
                name: name.to_string(),
                description: description.to_string(),
                parameters,
            },
        }
    }
}

/// Chat message envelope shared by transports and persistence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// JSON-RPC 2.0 request (TUI/Desktop/ACP).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// JSON-RPC 2.0 response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn fail(id: Value, code: i32, message: &str) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.to_string(),
                data: None,
            }),
        }
    }
}

/// Session usage wire model — mirror of `tui_gateway/contracts/common.py::Usage`.
/// Field order and explicit-null serialization match Pydantic's dump (the
/// F1.5 golden-fixture test pins this byte-for-byte).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PlanGauge {
    pub id: String,
    pub label: String,
    pub used_bp: i64,
    #[serde(default)]
    pub resets_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub input: i64,
    #[serde(default)]
    pub output: i64,
    #[serde(default)]
    pub reasoning: i64,
    #[serde(default)]
    pub prompt: i64,
    #[serde(default)]
    pub completion: i64,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub calls: i64,
    #[serde(default)]
    pub compressions: Option<i64>,
    #[serde(default)]
    pub context_used: Option<i64>,
    #[serde(default)]
    pub context_max: Option<i64>,
    #[serde(default)]
    pub context_percent: Option<i64>,
    #[serde(default)]
    pub context_source: Option<String>,
    #[serde(default)]
    pub context_estimated: Option<bool>,
    #[serde(default)]
    pub cache_hit_pct: Option<i64>,
    #[serde(default)]
    pub cache_read: Option<i64>,
    #[serde(default)]
    pub cache_write: Option<i64>,
    #[serde(default)]
    pub avg_latency_s: Option<f64>,
    #[serde(default)]
    pub avg_tps: Option<f64>,
    #[serde(default)]
    pub active_subagents: Option<i64>,
    #[serde(default)]
    pub dev_credits_spent_micros: Option<i64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub cost_status: Option<String>,
    #[serde(default)]
    pub plan_gauge: Option<PlanGauge>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_spec_golden_shape() {
        let spec = ToolSpec::new("echo", "Echo text", json!({"type": "object"}));
        let value = serde_json::to_value(&spec).expect("serializable");
        assert_eq!(
            value,
            json!({
                "type": "function",
                "function": {
                    "name": "echo",
                    "description": "Echo text",
                    "parameters": {"type": "object"}
                }
            })
        );
    }

    #[test]
    fn rpc_response_golden_roundtrip() {
        let response = RpcResponse::ok(json!(1), json!({"ok": true}));
        let text = serde_json::to_string(&response).expect("serializable");
        let parsed: RpcResponse = serde_json::from_str(&text).expect("parseable");
        assert_eq!(parsed, response);
    }

    #[test]
    fn rpc_error_shape() {
        let response = RpcResponse::fail(json!("x"), -32601, "method not found");
        let value = serde_json::to_value(&response).expect("serializable");
        assert_eq!(value["error"]["code"], -32601);
        assert!(value.get("result").is_none());
    }
}
