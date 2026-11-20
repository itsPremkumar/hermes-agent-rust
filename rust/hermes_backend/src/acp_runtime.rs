//! F6-ACP runtime **skeleton**: pure JSON-RPC method dispatch over the mirrored
//! ACP wire contract (`hermes_contracts::acp`). This is the Rust port of the
//! *dispatch shape* of the `acp_adapter` server, not a live ACP server.
//!
//! Every runtime value is injected through [`AcpSession`]: session id, agent
//! version, edit modes, model identity and slash commands. Nothing opens a
//! stdio stream, reads the environment/clock/filesystem, loads credentials or
//! starts a client. `hermes_contracts` is only a dev-dependency here, so the
//! small set of wire constants and result builders below is a local mirror;
//! `rust/hermes_backend/tests/acp_runtime_parity.rs` replays every case against
//! a fixture generated from the pinned Python result models and cross-checks
//! the 22-method table against the contract mirror.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * No stdio server, no transport, no live session state. `dispatch_acp` only
//!   produces response frames; the caller owns framing and delivery.
//! * Methods whose result needs a live agent turn, DB history or a client
//!   callback (`session/prompt` is a recorded skeleton only, `session/close`
//!   resolves to the inherited protocol stub, all client-side requests) are
//!   reported as typed [`AcpDispatchError::NotImplemented`] with the exact
//!   JSON-RPC `-32601` error frame the pinned connection emits.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

// --------------------------------------------------------------------------- #
// Wire constants (local mirror; hermes_contracts is a dev-dependency only)
// --------------------------------------------------------------------------- #

/// The JSON-RPC version string the pinned `acp` connection stamps on every frame.
pub const ACP_JSONRPC_VERSION: &str = "2.0";
/// `RequestError.method_not_found` code in the pinned `acp` package.
pub const ACP_METHOD_NOT_FOUND: i64 = -32601;
/// `RequestError.method_not_found` message in the pinned `acp` package.
pub const ACP_METHOD_NOT_FOUND_MESSAGE: &str = "Method not found";
/// `server._LIST_SESSIONS_PAGE_SIZE`.
pub const ACP_LIST_SESSIONS_PAGE_SIZE: usize = 50;
/// `acp.PROTOCOL_VERSION` in the pinned package.
pub const ACP_PROTOCOL_VERSION: i64 = 1;

const AGENT_NAME: &str = "hermes-agent";
const AUTH_METHOD_ID: &str = "hermes-setup";
const AUTH_METHOD_NAME: &str = "Configure Hermes provider";
const AUTH_METHOD_TYPE: &str = "terminal";
const AUTH_SETUP_ARG: &str = "--setup";
const AUTH_METHOD_DESCRIPTION: &str = "Open Hermes' interactive model/provider setup in a terminal. Use this when Hermes has not \
     been configured on this machine yet.";
const AVAILABLE_COMMANDS_UPDATE: &str = "available_commands_update";
const END_TURN: &str = "end_turn";

// --------------------------------------------------------------------------- #
// JSON-RPC wire types
// --------------------------------------------------------------------------- #

/// One inbound JSON-RPC request frame of the ACP wire contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// The JSON-RPC `error` object exactly as the pinned connection builds it.
///
/// `RequestError.to_error_obj()` always includes `data` (possibly `null`), so
/// this field is never skipped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpErrorObject {
    pub code: i64,
    pub message: String,
    pub data: Value,
}

impl AcpErrorObject {
    /// The pinned `RequestError.method_not_found(method)` object.
    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: ACP_METHOD_NOT_FOUND,
            message: ACP_METHOD_NOT_FOUND_MESSAGE.to_string(),
            data: json!({ "method": method }),
        }
    }
}

/// One outbound JSON-RPC response frame. Field order (`jsonrpc`, `id`,
/// `result`/`error`) matches the pinned `connection._run_request` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AcpErrorObject>,
}

impl AcpResponse {
    fn success(id: &Value, result: Value) -> Self {
        Self {
            jsonrpc: ACP_JSONRPC_VERSION.to_string(),
            id: id.clone(),
            result: Some(result),
            error: None,
        }
    }

    fn failure(id: &Value, error: AcpErrorObject) -> Self {
        Self {
            jsonrpc: ACP_JSONRPC_VERSION.to_string(),
            id: id.clone(),
            result: None,
            error: Some(error),
        }
    }
}

/// Typed classification of a dispatch that could not produce a state-free result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpDispatchError {
    NotImplemented(String),
}

/// The outcome of one dispatch: a ready-to-frame response plus its typed error
/// classification (absent on success).
#[derive(Debug, Clone, PartialEq)]
pub struct AcpDispatchOutcome {
    pub response: AcpResponse,
    pub error: Option<AcpDispatchError>,
}

impl AcpDispatchOutcome {
    pub fn is_not_implemented(&self) -> bool {
        matches!(self.error, Some(AcpDispatchError::NotImplemented(_)))
    }
}

// --------------------------------------------------------------------------- #
// Injected session facts (no fs/env/clock)
// --------------------------------------------------------------------------- #

/// One edit-mode row from `acp_adapter.modes.MODES`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpMode {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One advertised slash command from `SlashCommandsMixin._COMMANDS`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpCommand {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// One `ListSessionsResponse.sessions` row (`acp.schema.SessionInfo`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionInfo {
    pub cwd: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Every runtime fact `dispatch_acp` consults. The caller injects all of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpSession {
    pub session_id: String,
    pub agent_version: String,
    pub provider: String,
    pub current_model: String,
    pub current_mode_id: String,
    pub modes: Vec<AcpMode>,
    pub available_commands: Vec<AcpCommand>,
    pub sessions: Vec<AcpSessionInfo>,
}

impl AcpSession {
    /// `acp_adapter.model_catalog.encode_model_choice` for the injected identity.
    fn model_choice(&self) -> String {
        format!(
            "{}:{}",
            self.provider.trim().to_lowercase(),
            self.current_model.trim()
        )
    }

    /// The fallback/current model picker (`SessionModelState`).
    fn model_state(&self) -> Value {
        let choice = self.model_choice();
        json!({
            "availableModels": [{ "modelId": choice, "name": self.current_model }],
            "currentModelId": choice
        })
    }

    /// The edit-approval mode picker (`SessionModeState`).
    fn mode_state(&self) -> Value {
        let available: Vec<Value> = self
            .modes
            .iter()
            .map(|mode| {
                let mut row = Map::new();
                if let Some(description) = &mode.description {
                    row.insert("description".into(), Value::String(description.clone()));
                }
                row.insert("id".into(), Value::String(mode.id.clone()));
                row.insert("name".into(), Value::String(mode.name.clone()));
                Value::Object(row)
            })
            .collect();
        json!({
            "availableModes": available,
            "currentModeId": self.current_mode_id
        })
    }

    fn initialize_result(&self) -> Value {
        json!({
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true },
                "sessionCapabilities": { "fork": {}, "list": {}, "resume": {} }
            },
            "agentInfo": { "name": AGENT_NAME, "version": self.agent_version },
            "authMethods": [{
                "args": [AUTH_SETUP_ARG],
                "description": AUTH_METHOD_DESCRIPTION,
                "id": AUTH_METHOD_ID,
                "name": AUTH_METHOD_NAME,
                "type": AUTH_METHOD_TYPE
            }],
            "protocolVersion": ACP_PROTOCOL_VERSION
        })
    }

    fn new_session_result(&self) -> Value {
        json!({
            "models": self.model_state(),
            "modes": self.mode_state(),
            "sessionId": self.session_id
        })
    }

    /// `LoadSessionResponse` / `ResumeSessionResponse` share models + modes.
    fn loaded_session_result(&self) -> Value {
        json!({
            "models": self.model_state(),
            "modes": self.mode_state()
        })
    }

    fn fork_result(&self) -> Value {
        json!({
            "models": self.model_state(),
            "modes": self.mode_state(),
            "sessionId": self.session_id
        })
    }

    fn list_result(&self, params: Option<&Value>) -> Value {
        let cursor = params
            .and_then(|value| value.get("cursor"))
            .and_then(Value::as_str);
        let mut rows: Vec<&AcpSessionInfo> = self.sessions.iter().collect();
        if let Some(cursor) = cursor {
            if let Some(index) = rows.iter().position(|row| row.session_id == cursor) {
                rows = rows[index + 1..].to_vec();
            } else {
                rows.clear();
            }
        }
        let has_more = rows.len() > ACP_LIST_SESSIONS_PAGE_SIZE;
        rows.truncate(ACP_LIST_SESSIONS_PAGE_SIZE);
        let sessions: Vec<Value> = rows
            .iter()
            .map(|row| {
                let mut object = Map::new();
                object.insert("cwd".into(), Value::String(row.cwd.clone()));
                object.insert("sessionId".into(), Value::String(row.session_id.clone()));
                if let Some(title) = &row.title {
                    object.insert("title".into(), Value::String(title.clone()));
                }
                if let Some(updated_at) = &row.updated_at {
                    object.insert("updatedAt".into(), Value::String(updated_at.clone()));
                }
                Value::Object(object)
            })
            .collect();
        let mut out = Map::new();
        out.insert("sessions".into(), Value::Array(sessions));
        if has_more {
            if let Some(last) = rows.last() {
                out.insert("nextCursor".into(), Value::String(last.session_id.clone()));
            }
        }
        Value::Object(out)
    }

    fn prompt_result(&self) -> Value {
        json!({
            "stopReason": END_TURN,
            "usage": { "inputTokens": 0, "outputTokens": 0, "totalTokens": 0 }
        })
    }

    /// The `available_commands_update` notification built from injected commands.
    pub fn available_commands_update(&self) -> Value {
        let commands: Vec<Value> = self
            .available_commands
            .iter()
            .map(|command| {
                let mut row = Map::new();
                row.insert(
                    "description".into(),
                    Value::String(command.description.clone()),
                );
                if let Some(hint) = &command.hint {
                    row.insert("input".into(), json!({ "hint": hint }));
                }
                row.insert("name".into(), Value::String(command.name.clone()));
                Value::Object(row)
            })
            .collect();
        json!({
            "availableCommands": commands,
            "sessionUpdate": AVAILABLE_COMMANDS_UPDATE
        })
    }
}

// --------------------------------------------------------------------------- #
// Table-driven dispatch over the 22 mirrored ACP methods
// --------------------------------------------------------------------------- #

type Handler = fn(&AcpSession, &AcpRequest) -> Option<Value>;

fn unsupported(_session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    None
}

fn initialize(session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(session.initialize_result())
}

fn authenticate(_session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(json!({}))
}

fn new_session(session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(session.new_session_result())
}

fn load_session(session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(session.loaded_session_result())
}

fn resume_session(session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(session.loaded_session_result())
}

fn fork_session(session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(session.fork_result())
}

fn list_sessions(session: &AcpSession, request: &AcpRequest) -> Option<Value> {
    Some(session.list_result(request.params.as_ref()))
}

fn set_session_mode(_session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(json!({}))
}

fn set_session_model(_session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(json!({}))
}

fn set_config_option(_session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(json!({ "configOptions": [] }))
}

fn prompt(session: &AcpSession, _request: &AcpRequest) -> Option<Value> {
    Some(session.prompt_result())
}

/// All 22 methods of the pinned ACP surface, in the contract mirror's order.
/// A `None` result means "no state-free response in this slice" and becomes a
/// typed NotImplemented frame.
static METHODS: &[(&str, Handler)] = &[
    ("authenticate", authenticate),
    ("initialize", initialize),
    ("session/cancel", unsupported),
    ("session/close", unsupported),
    ("session/fork", fork_session),
    ("session/list", list_sessions),
    ("session/load", load_session),
    ("session/new", new_session),
    ("session/prompt", prompt),
    ("session/resume", resume_session),
    ("session/set_config_option", set_config_option),
    ("session/set_mode", set_session_mode),
    ("session/set_model", set_session_model),
    ("fs/read_text_file", unsupported),
    ("fs/write_text_file", unsupported),
    ("session/request_permission", unsupported),
    ("session/update", unsupported),
    ("terminal/create", unsupported),
    ("terminal/kill", unsupported),
    ("terminal/output", unsupported),
    ("terminal/release", unsupported),
    ("terminal/wait_for_exit", unsupported),
];

/// Every wire method the dispatch table knows, in contract order.
pub fn acp_method_names() -> impl Iterator<Item = &'static str> {
    METHODS.iter().map(|(name, _)| *name)
}

/// Dispatch one inbound request against injected session facts. This is pure:
/// no I/O, no global state, and the same input always yields the same frame.
pub fn dispatch_acp(session: &AcpSession, request: &AcpRequest) -> AcpDispatchOutcome {
    let handler = METHODS
        .iter()
        .find(|(name, _)| *name == request.method)
        .map(|(_, handler)| *handler);
    match handler.and_then(|handler| handler(session, request)) {
        Some(result) => AcpDispatchOutcome {
            response: AcpResponse::success(&request.id, result),
            error: None,
        },
        None => {
            let method = request.method.clone();
            AcpDispatchOutcome {
                response: AcpResponse::failure(
                    &request.id,
                    AcpErrorObject::method_not_found(&method),
                ),
                error: Some(AcpDispatchError::NotImplemented(method)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> AcpSession {
        serde_json::from_value(json!({
            "session_id": "s1",
            "agent_version": "9.9.9",
            "provider": "openai",
            "current_model": "gpt-test",
            "current_mode_id": "default",
            "modes": [{ "id": "default", "name": "Default", "description": "Ask before edits." }],
            "available_commands": [{ "name": "help", "description": "List commands" }],
            "sessions": [{ "cwd": "/w", "sessionId": "s1" }]
        }))
        .unwrap_or_else(|error| panic!("fixture session: {error}"))
    }

    fn request(method: &str) -> AcpRequest {
        AcpRequest {
            jsonrpc: ACP_JSONRPC_VERSION.to_string(),
            id: json!(1),
            method: method.to_string(),
            params: Some(json!({})),
        }
    }

    #[test]
    fn table_covers_every_contract_method() {
        assert_eq!(acp_method_names().count(), 22);
        assert_eq!(
            acp_method_names().collect::<Vec<_>>(),
            hermes_contracts::acp::ACP_METHODS
                .iter()
                .map(|method| method.0)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn unsupported_methods_are_typed_not_implemented() {
        for method in ["ping", "session/close", "terminal/create"] {
            let outcome = dispatch_acp(&session(), &request(method));
            assert!(outcome.is_not_implemented(), "{method}");
            assert_eq!(
                outcome.error,
                Some(AcpDispatchError::NotImplemented(method.to_string()))
            );
            assert_eq!(
                outcome.response.error,
                Some(AcpErrorObject::method_not_found(method))
            );
        }
    }

    #[test]
    fn injected_facts_drive_the_result() {
        let outcome = dispatch_acp(&session(), &request("session/new"));
        let result = outcome.response.result.unwrap_or_default();
        assert_eq!(result["sessionId"], "s1");
        assert_eq!(result["models"]["currentModelId"], "openai:gpt-test");
        assert_eq!(result["modes"]["currentModeId"], "default");
    }
}
