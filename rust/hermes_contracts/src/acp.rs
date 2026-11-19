//! ACP (Agent Client Protocol) wire contract mirror for the `acp_adapter`
//! server, recorded from the pinned Python (`acp_adapter/server.py` + the
//! pinned `agent-client-protocol` package) by
//! `migration/gen_acp_contract_fixtures.py`.
//!
//! Contract ONLY: the JSON-RPC method table, the wire field names and
//! optionality of the mirrored schema models, and the deterministic
//! response/notification skeletons Hermes builds. No server, no transports,
//! no session state. Runtime values (session ids, agent version, live model
//! inventories) are sentinels listed in the fixture's `meta.gaps`.
//!
//! Byte-exactness is gated twice: `tests/acp_contract_parity.rs` replays every
//! recorded skeleton section against the fixture, and
//! `migration/test_acp_contract_parity.py` re-collects the fixture from the
//! pinned Python so an upgrade cannot drift it silently.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `acp.PROTOCOL_VERSION` in the pinned `agent-client-protocol` package.
pub const PROTOCOL_VERSION: i64 = 1;

/// Pinned package version (`importlib.metadata.version("agent-client-protocol")`).
pub const ACP_PACKAGE_VERSION: &str = "0.9.0";

/// Schema ref stamped into the pinned package's `acp/meta.py`.
pub const ACP_SCHEMA_REF: &str = "refs/tags/v0.11.2";

/// `acp_adapter.auth.TERMINAL_SETUP_AUTH_METHOD_ID`.
pub const TERMINAL_SETUP_AUTH_METHOD_ID: &str = "hermes-setup";

/// Fixed `session/list` page cap (`server._LIST_SESSIONS_PAGE_SIZE`).
pub const LIST_SESSIONS_PAGE_SIZE: i64 = 50;

/// Default edit mode (`acp_adapter.modes.DEFAULT_MODE`).
pub const DEFAULT_MODE_ID: &str = "default";

// Sentinel values for runtime-dependent fields (fixture `meta.gaps`).
pub const SESSION_ID_SENTINEL: &str = "<acp-session-id>";
pub const AGENT_VERSION_SENTINEL: &str = "<hermes-version>";
pub const PROVIDER_SENTINEL: &str = "<provider>";
pub const CURRENT_MODEL_SENTINEL: &str = "<current-model>";
pub const TEXT_SENTINEL: &str = "<text>";

/// `PromptResponse.stopReason` literals defined by the pinned protocol.
pub const STOP_REASONS: &[&str] = &[
    "end_turn",
    "max_tokens",
    "max_turn_requests",
    "refusal",
    "cancelled",
];

/// stopReason literals `acp_adapter/server.py` constructs.
pub const HERMES_STOP_REASONS: &[&str] = &["cancelled", "end_turn", "refusal"];

/// `Usage` kwargs Hermes passes in `_finish_turn` (order as constructed).
pub const HERMES_USAGE_FIELDS: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "total_tokens",
    "thought_tokens",
    "cached_read_tokens",
];

/// Keys `_session_response_fields` spreads into new/load/resume responses.
pub const SESSION_RESPONSE_FIELDS: &[&str] = &["models", "modes", "field_meta"];

// ── method table ─────────────────────────────────────────────────────────────
//
// Wire method records in fixture order: the pinned acp defines 13 agent-side
// and 9 client-side methods; acp_adapter serves 12 agent-side (`session/close`
// resolves to the inherited protocol stub only) and invokes 2 client-side.

/// One JSON-RPC method of the pinned ACP surface.
pub type AcpMethodDef<'a> = (
    &'a str, // wire method name, e.g. "session/new"
    &'a str, // side: "agent" (client -> agent) | "client" (agent -> client)
    &'a str, // kind: "request" | "notification"
    bool, // unstable-protocol flag in the pinned acp (Hermes runs with use_unstable_protocol=true)
    bool, // served by acp_adapter (agent) / invoked by acp_adapter (client)
    &'a str, // handler / emission path ("" when not served)
);

pub static ACP_METHODS: &[AcpMethodDef<'static>] = &[
    (
        "authenticate",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.authenticate",
    ),
    (
        "initialize",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.initialize",
    ),
    (
        "session/cancel",
        "agent",
        "notification",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.cancel",
    ),
    ("session/close", "agent", "request", true, false, ""),
    (
        "session/fork",
        "agent",
        "request",
        true,
        true,
        "acp_adapter.server.HermesACPAgent.fork_session",
    ),
    (
        "session/list",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.list_sessions",
    ),
    (
        "session/load",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.load_session",
    ),
    (
        "session/new",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.new_session",
    ),
    (
        "session/prompt",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.prompt",
    ),
    (
        "session/resume",
        "agent",
        "request",
        true,
        true,
        "acp_adapter.server.HermesACPAgent.resume_session",
    ),
    (
        "session/set_config_option",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.set_config_option",
    ),
    (
        "session/set_mode",
        "agent",
        "request",
        false,
        true,
        "acp_adapter.server.HermesACPAgent.set_session_mode",
    ),
    (
        "session/set_model",
        "agent",
        "request",
        true,
        true,
        "acp_adapter.server.HermesACPAgent.set_session_model",
    ),
    ("fs/read_text_file", "client", "request", false, false, ""),
    ("fs/write_text_file", "client", "request", false, false, ""),
    (
        "session/request_permission",
        "client",
        "request",
        false,
        true,
        "acp.Client.request_permission",
    ),
    (
        "session/update",
        "client",
        "notification",
        false,
        true,
        "acp.Client.session_update",
    ),
    ("terminal/create", "client", "request", false, false, ""),
    ("terminal/kill", "client", "request", false, false, ""),
    ("terminal/output", "client", "request", false, false, ""),
    ("terminal/release", "client", "request", false, false, ""),
    (
        "terminal/wait_for_exit",
        "client",
        "request",
        false,
        false,
        "",
    ),
];

/// The pinned protocol version as a query helper.
pub fn acp_protocol_version() -> i64 {
    PROTOCOL_VERSION
}

/// True when the wire method is part of the pinned ACP surface (either side).
pub fn is_known_acp_method(name: &str) -> bool {
    ACP_METHODS.iter().any(|method| method.0 == name)
}

/// Look up one wire method record.
pub fn acp_method(name: &str) -> Option<AcpMethodDef<'static>> {
    ACP_METHODS.iter().find(|method| method.0 == name).copied()
}

/// `"request"` or `"notification"` for one wire method.
pub fn acp_method_kind(name: &str) -> Option<&'static str> {
    acp_method(name).map(|method| method.2)
}

/// Whether acp_adapter serves (agent side) or invokes (client side) a method.
pub fn acp_method_served_by_hermes(name: &str) -> Option<bool> {
    acp_method(name).map(|method| method.4)
}

// ── modes ────────────────────────────────────────────────────────────────────
//
// `acp_adapter.modes.MODES`: mode id -> (edit approval policy, name, description).

pub type ModeDef = (
    &'static str, // mode id
    &'static str, // edit approval policy
    &'static str, // display name
    &'static str, // description
);

pub static MODES: &[ModeDef] = &[
    ("default", "ask", "Default", "Ask before edits."),
    (
        "accept_edits",
        "workspace_session",
        "Accept Edits",
        "Auto-allow workspace and temp-dir edits; still asks for sensitive paths.",
    ),
    (
        "dont_ask",
        "session",
        "Don't Ask",
        "Auto-allow file edits for this session except sensitive paths.",
    ),
];

/// Look up one edit mode by id.
pub fn mode(id: &str) -> Option<ModeDef> {
    MODES.iter().find(|m| m.0 == id).copied()
}

// ── schema field mirror ──────────────────────────────────────────────────────
//
// Field names/optionality of every mirrored pinned schema model, in Pydantic
// declaration order: (python field name, wire name, required). The type
// strings live in the fixture only (column `type`); the Rust mirror encodes
// them in the wire structs below.

/// One mirrored schema field: (python name, wire name, required).
pub type SchemaFieldDef = (&'static str, &'static str, bool);

static SCHEMA_FIELDS: &[(&str, &[SchemaFieldDef])] = &[
    (
        "InitializeResponse",
        &[
            ("field_meta", "_meta", false),
            ("agent_capabilities", "agentCapabilities", false),
            ("agent_info", "agentInfo", false),
            ("auth_methods", "authMethods", false),
            ("protocol_version", "protocolVersion", true),
        ],
    ),
    (
        "AgentCapabilities",
        &[
            ("field_meta", "_meta", false),
            ("load_session", "loadSession", false),
            ("mcp_capabilities", "mcpCapabilities", false),
            ("prompt_capabilities", "promptCapabilities", false),
            ("session_capabilities", "sessionCapabilities", false),
        ],
    ),
    (
        "PromptCapabilities",
        &[
            ("field_meta", "_meta", false),
            ("audio", "audio", false),
            ("embedded_context", "embeddedContext", false),
            ("image", "image", false),
        ],
    ),
    (
        "SessionCapabilities",
        &[
            ("field_meta", "_meta", false),
            ("close", "close", false),
            ("fork", "fork", false),
            ("list", "list", false),
            ("resume", "resume", false),
        ],
    ),
    ("SessionForkCapabilities", &[("field_meta", "_meta", false)]),
    ("SessionListCapabilities", &[("field_meta", "_meta", false)]),
    (
        "SessionResumeCapabilities",
        &[("field_meta", "_meta", false)],
    ),
    (
        "Implementation",
        &[
            ("field_meta", "_meta", false),
            ("name", "name", true),
            ("title", "title", false),
            ("version", "version", true),
        ],
    ),
    (
        "TerminalAuthMethod",
        &[
            ("field_meta", "_meta", false),
            ("args", "args", false),
            ("description", "description", false),
            ("env", "env", false),
            ("id", "id", true),
            ("name", "name", true),
            ("type", "type", true),
        ],
    ),
    (
        "AuthMethodAgent",
        &[
            ("field_meta", "_meta", false),
            ("description", "description", false),
            ("id", "id", true),
            ("name", "name", true),
        ],
    ),
    ("AuthenticateResponse", &[("field_meta", "_meta", false)]),
    (
        "NewSessionResponse",
        &[
            ("field_meta", "_meta", false),
            ("config_options", "configOptions", false),
            ("models", "models", false),
            ("modes", "modes", false),
            ("session_id", "sessionId", true),
        ],
    ),
    (
        "LoadSessionResponse",
        &[
            ("field_meta", "_meta", false),
            ("config_options", "configOptions", false),
            ("models", "models", false),
            ("modes", "modes", false),
        ],
    ),
    (
        "ResumeSessionResponse",
        &[
            ("field_meta", "_meta", false),
            ("config_options", "configOptions", false),
            ("models", "models", false),
            ("modes", "modes", false),
        ],
    ),
    (
        "ForkSessionResponse",
        &[
            ("field_meta", "_meta", false),
            ("config_options", "configOptions", false),
            ("models", "models", false),
            ("modes", "modes", false),
            ("session_id", "sessionId", true),
        ],
    ),
    (
        "ListSessionsResponse",
        &[
            ("field_meta", "_meta", false),
            ("next_cursor", "nextCursor", false),
            ("sessions", "sessions", true),
        ],
    ),
    (
        "SessionInfo",
        &[
            ("field_meta", "_meta", false),
            ("cwd", "cwd", true),
            ("session_id", "sessionId", true),
            ("title", "title", false),
            ("updated_at", "updatedAt", false),
        ],
    ),
    (
        "PromptResponse",
        &[
            ("field_meta", "_meta", false),
            ("stop_reason", "stopReason", true),
            ("usage", "usage", false),
            ("user_message_id", "userMessageId", false),
        ],
    ),
    (
        "Usage",
        &[
            ("cached_read_tokens", "cachedReadTokens", false),
            ("cached_write_tokens", "cachedWriteTokens", false),
            ("input_tokens", "inputTokens", true),
            ("output_tokens", "outputTokens", true),
            ("thought_tokens", "thoughtTokens", false),
            ("total_tokens", "totalTokens", true),
        ],
    ),
    (
        "UsageUpdate",
        &[
            ("field_meta", "_meta", false),
            ("cost", "cost", false),
            ("size", "size", true),
            ("used", "used", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "SessionModeState",
        &[
            ("field_meta", "_meta", false),
            ("available_modes", "availableModes", true),
            ("current_mode_id", "currentModeId", true),
        ],
    ),
    (
        "SessionMode",
        &[
            ("field_meta", "_meta", false),
            ("description", "description", false),
            ("id", "id", true),
            ("name", "name", true),
        ],
    ),
    (
        "SessionModelState",
        &[
            ("field_meta", "_meta", false),
            ("available_models", "availableModels", true),
            ("current_model_id", "currentModelId", true),
        ],
    ),
    (
        "ModelInfo",
        &[
            ("field_meta", "_meta", false),
            ("description", "description", false),
            ("model_id", "modelId", true),
            ("name", "name", true),
        ],
    ),
    ("SetSessionModeResponse", &[("field_meta", "_meta", false)]),
    ("SetSessionModelResponse", &[("field_meta", "_meta", false)]),
    (
        "SetSessionConfigOptionResponse",
        &[
            ("field_meta", "_meta", false),
            ("config_options", "configOptions", true),
        ],
    ),
    (
        "AvailableCommandsUpdate",
        &[
            ("field_meta", "_meta", false),
            ("available_commands", "availableCommands", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "AvailableCommand",
        &[
            ("field_meta", "_meta", false),
            ("description", "description", true),
            ("input", "input", false),
            ("name", "name", true),
        ],
    ),
    (
        "UnstructuredCommandInput",
        &[("field_meta", "_meta", false), ("hint", "hint", true)],
    ),
    (
        "TextContentBlock",
        &[
            ("field_meta", "_meta", false),
            ("annotations", "annotations", false),
            ("text", "text", true),
            ("type", "type", true),
        ],
    ),
    (
        "UserMessageChunk",
        &[
            ("field_meta", "_meta", false),
            ("content", "content", true),
            ("message_id", "messageId", false),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "AgentMessageChunk",
        &[
            ("field_meta", "_meta", false),
            ("content", "content", true),
            ("message_id", "messageId", false),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "AgentThoughtChunk",
        &[
            ("field_meta", "_meta", false),
            ("content", "content", true),
            ("message_id", "messageId", false),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "ToolCallStart",
        &[
            ("field_meta", "_meta", false),
            ("content", "content", false),
            ("kind", "kind", false),
            ("locations", "locations", false),
            ("raw_input", "rawInput", false),
            ("raw_output", "rawOutput", false),
            ("status", "status", false),
            ("title", "title", true),
            ("tool_call_id", "toolCallId", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "ToolCallProgress",
        &[
            ("field_meta", "_meta", false),
            ("content", "content", false),
            ("kind", "kind", false),
            ("locations", "locations", false),
            ("raw_input", "rawInput", false),
            ("raw_output", "rawOutput", false),
            ("status", "status", false),
            ("title", "title", false),
            ("tool_call_id", "toolCallId", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "AgentPlanUpdate",
        &[
            ("field_meta", "_meta", false),
            ("entries", "entries", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "CurrentModeUpdate",
        &[
            ("field_meta", "_meta", false),
            ("current_mode_id", "currentModeId", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "ConfigOptionUpdate",
        &[
            ("field_meta", "_meta", false),
            ("config_options", "configOptions", true),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "SessionInfoUpdate",
        &[
            ("field_meta", "_meta", false),
            ("title", "title", false),
            ("updated_at", "updatedAt", false),
            ("session_update", "sessionUpdate", true),
        ],
    ),
    (
        "SessionNotification",
        &[
            ("field_meta", "_meta", false),
            ("session_id", "sessionId", true),
            ("update", "update", true),
        ],
    ),
    (
        "PlanEntry",
        &[
            ("field_meta", "_meta", false),
            ("content", "content", true),
            ("priority", "priority", true),
            ("status", "status", true),
        ],
    ),
    (
        "ToolCallLocation",
        &[
            ("field_meta", "_meta", false),
            ("line", "line", false),
            ("path", "path", true),
        ],
    ),
];

/// Field mirror for one pinned schema model, in Pydantic declaration order.
pub fn schema_fields(model: &str) -> Option<&'static [SchemaFieldDef]> {
    SCHEMA_FIELDS
        .iter()
        .find(|(name, _)| *name == model)
        .map(|(_, fields)| *fields)
}

/// Every mirrored schema model name.
pub fn schema_models() -> impl Iterator<Item = &'static str> {
    SCHEMA_FIELDS.iter().map(|(name, _)| *name)
}

// ── session/update variants ──────────────────────────────────────────────────
//
// The `sessionUpdate` discriminators of the pinned SessionNotification union,
// with the acp_adapter files whose source emits each variant.

pub type UpdateVariantDef = (
    &'static str,            // sessionUpdate tag
    &'static str,            // pinned schema class
    bool,                    // emitted by acp_adapter
    &'static [&'static str], // emitting files (acp_adapter/…)
);

pub static UPDATE_VARIANTS: &[UpdateVariantDef] = &[
    (
        "user_message_chunk",
        "UserMessageChunk",
        true,
        &["acp_adapter/server.py"],
    ),
    (
        "agent_message_chunk",
        "AgentMessageChunk",
        true,
        &[
            "acp_adapter/events.py",
            "acp_adapter/gateway_commands.py",
            "acp_adapter/gateway_reply.py",
            "acp_adapter/gateway_server.py",
            "acp_adapter/server.py",
        ],
    ),
    (
        "agent_thought_chunk",
        "AgentThoughtChunk",
        true,
        &[
            "acp_adapter/events.py",
            "acp_adapter/gateway_reply.py",
            "acp_adapter/server.py",
        ],
    ),
    (
        "tool_call",
        "ToolCallStart",
        true,
        &[
            "acp_adapter/events.py",
            "acp_adapter/gateway_reply.py",
            "acp_adapter/permissions.py",
            "acp_adapter/server.py",
            "acp_adapter/tools.py",
        ],
    ),
    (
        "tool_call_update",
        "ToolCallProgress",
        true,
        &[
            "acp_adapter/edit_approval.py",
            "acp_adapter/elicitation.py",
            "acp_adapter/events.py",
            "acp_adapter/gateway_reply.py",
            "acp_adapter/gateway_server.py",
            "acp_adapter/permissions.py",
            "acp_adapter/server.py",
            "acp_adapter/tools.py",
        ],
    ),
    ("plan", "AgentPlanUpdate", true, &["acp_adapter/events.py"]),
    (
        "available_commands_update",
        "AvailableCommandsUpdate",
        true,
        &[
            "acp_adapter/commands.py",
            "acp_adapter/gateway_session_meta.py",
        ],
    ),
    (
        "current_mode_update",
        "CurrentModeUpdate",
        true,
        &["acp_adapter/gateway_server.py"],
    ),
    (
        "config_option_update",
        "ConfigOptionUpdate",
        true,
        &["acp_adapter/gateway_server.py"],
    ),
    (
        "session_info_update",
        "SessionInfoUpdate",
        true,
        &[
            "acp_adapter/gateway_session_meta.py",
            "acp_adapter/server.py",
        ],
    ),
    (
        "usage_update",
        "UsageUpdate",
        true,
        &[
            "acp_adapter/gateway_session_meta.py",
            "acp_adapter/server.py",
        ],
    ),
];

/// Look up one session/update variant by tag.
pub fn update_variant(tag: &str) -> Option<UpdateVariantDef> {
    UPDATE_VARIANTS
        .iter()
        .find(|variant| variant.0 == tag)
        .copied()
}

// ── wire mirrors ─────────────────────────────────────────────────────────────
//
// Typed mirrors of the pinned Pydantic models Hermes exercises. Field order
// matches the pinned dump order; `_meta` is omitted (Hermes never sets it on
// these responses). Structs whose full pinned shape Hermes never constructs
// (config option rows, tool-call content) stay opaque `serde_json::Value`.

/// `acp.schema.Implementation` — agent/client identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Implementation {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

/// `acp.schema.PromptCapabilities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PromptCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_context: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<bool>,
}

/// `acp.schema.McpCapabilities` — never set by Hermes (stays default-dropped).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sse: Option<bool>,
}

/// Empty capability marker for `session/close` (never set by Hermes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionCloseCapabilities {}

/// Empty capability marker for `session/fork`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionForkCapabilities {}

/// Empty capability marker for `session/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionListCapabilities {}

/// Empty capability marker for `session/resume`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionResumeCapabilities {}

/// `acp.schema.SessionCapabilities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close: Option<SessionCloseCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<SessionForkCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<SessionListCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<SessionResumeCapabilities>,
}

/// `acp.schema.AgentCapabilities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_session: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_capabilities: Option<McpCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_capabilities: Option<PromptCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_capabilities: Option<SessionCapabilities>,
}

/// `acp.schema.TerminalAuthMethod` — the always-advertised terminal setup entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalAuthMethod {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// `acp.schema.AuthMethodAgent` — the conditional provider-credentials entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthMethodAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub id: String,
    pub name: String,
}

/// Auth-method union: terminal entries carry `type`, provider entries do not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AuthMethod {
    Terminal(TerminalAuthMethod),
    Agent(AuthMethodAgent),
}

/// `acp.schema.InitializeResponse` as Hermes builds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_capabilities: Option<AgentCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_info: Option<Implementation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_methods: Option<Vec<AuthMethod>>,
    pub protocol_version: i64,
}

/// `acp.schema.SessionMode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub id: String,
    pub name: String,
}

/// `acp.schema.SessionModeState` — the edit-approval policy picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModeState {
    pub available_modes: Vec<SessionMode>,
    pub current_mode_id: String,
}

/// `acp.schema.ModelInfo` — `modelId` is the `provider:model` choice encoding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub model_id: String,
    pub name: String,
}

/// `acp.schema.SessionModelState` — the model picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModelState {
    pub available_models: Vec<ModelInfo>,
    pub current_model_id: String,
}

/// `acp.schema.NewSessionResponse` (config option rows stay opaque: Hermes
/// sends none).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<SessionModelState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<SessionModeState>,
    pub session_id: String,
}

/// `acp.schema.Usage` — context-window usage attached to `PromptResponse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_write_tokens: Option<i64>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_tokens: Option<i64>,
    pub total_tokens: i64,
}

/// `acp.schema.PromptResponse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResponse {
    pub stop_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_message_id: Option<String>,
}

/// `acp.schema.UsageUpdate` — Zed's context indicator (cost stays opaque).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Value>,
    pub size: i64,
    pub used: i64,
    pub session_update: String,
}

/// `acp.schema.AuthenticateResponse` — an empty result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthenticateResponse {}

/// `acp.schema.SetSessionModeResponse` — an empty result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetSessionModeResponse {}

/// `acp.schema.SetSessionModelResponse` — an empty result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetSessionModelResponse {}

/// `acp.schema.SetSessionConfigOptionResponse` — Hermes returns no rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionConfigOptionResponse {
    pub config_options: Vec<Value>,
}

/// `acp.schema.UnstructuredCommandInput`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnstructuredCommandInput {
    pub hint: String,
}

/// `acp.schema.AvailableCommand` (input is always unstructured from Hermes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvailableCommand {
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<UnstructuredCommandInput>,
    pub name: String,
}

/// `acp.schema.AvailableCommandsUpdate` — the slash-command advertisement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableCommandsUpdate {
    pub available_commands: Vec<AvailableCommand>,
    pub session_update: String,
}

/// `acp.schema.TextContentBlock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextContentBlock {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
    pub text: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// Content blocks Hermes puts in message chunks (text only in the mirrored
/// surface; the pinned union is recorded in the fixture's schema_fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ContentBlock {
    Text(TextContentBlock),
}

/// `sessionUpdate` discriminant of the three message-chunk variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageChunkTag {
    UserMessageChunk,
    AgentMessageChunk,
    AgentThoughtChunk,
}

/// The pinned message-chunk update shapes (`UserMessageChunk`,
/// `AgentMessageChunk`, `AgentThoughtChunk` — identical fields apart from the
/// discriminant).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageChunk {
    pub content: ContentBlock,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub session_update: MessageChunkTag,
}

/// The pinned `SessionNotification.update` union members Hermes's chunk and
/// advertisement paths exercise; the remaining variants are recorded in
/// `UPDATE_VARIANTS` / the fixture's schema_fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SessionUpdate {
    Message(MessageChunk),
    AvailableCommands(AvailableCommandsUpdate),
    Usage(UsageUpdate),
}

/// `acp.schema.SessionNotification` — the `session/update` params envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotification {
    pub session_id: String,
    pub update: SessionUpdate,
}

// ── advertised slash commands ────────────────────────────────────────────────
//
// `acp_adapter.commands.SlashCommandsMixin._COMMANDS`: (name, advertised
// description, optional input hint).

pub type CommandDef = (&'static str, &'static str, Option<&'static str>);

pub static AVAILABLE_COMMANDS: &[CommandDef] = &[
    ("help", "List available commands", None),
    (
        "model",
        "Show current model and provider, or switch models",
        Some("model name to switch to"),
    ),
    ("tools", "List available tools with descriptions", None),
    ("context", "Show conversation message counts by role", None),
    ("reset", "Clear conversation history", None),
    ("compress", "Compress conversation context", None),
    (
        "steer",
        "Inject guidance into the currently running agent turn",
        Some("guidance for the active turn"),
    ),
    (
        "queue",
        "Queue a prompt to run after the current turn finishes",
        Some("prompt to run next"),
    ),
    ("version", "Show Hermes version", None),
];

/// Look up one advertised slash command by name.
pub fn available_command(name: &str) -> Option<CommandDef> {
    AVAILABLE_COMMANDS.iter().find(|cmd| cmd.0 == name).copied()
}

// ── skeletons ────────────────────────────────────────────────────────────────
//
// The deterministic wire shapes `acp_adapter/server.py` builds, replayed
// byte-for-byte against the fixture by the parity test. Mirror serialization
// cannot fail (string keys, JSON-native values only); a collapsed failure
// would surface as the parity test's Null mismatch, never a panic.

/// Serialize a mirror struct to its wire Value. Mirrors hold only string keys
/// and JSON-native values, so this is infallible by construction.
fn wire_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// The always-advertised terminal setup auth method (`build_auth_methods` on
/// a machine with no resolved provider credentials).
pub fn terminal_setup_auth_method_skeleton() -> Value {
    wire_value(&TerminalAuthMethod {
        args: Some(vec!["--setup".to_string()]),
        description: Some(
            "Open Hermes' interactive model/provider setup in a terminal. Use this when Hermes has \
             not been configured on this machine yet."
                .to_string(),
        ),
        env: None,
        id: TERMINAL_SETUP_AUTH_METHOD_ID.to_string(),
        name: "Configure Hermes provider".to_string(),
        kind: "terminal".to_string(),
    })
}

/// The `initialize` response exactly as `HermesACPAgent.initialize` builds it.
pub fn initialize_response_skeleton() -> Value {
    wire_value(&InitializeResponse {
        agent_capabilities: Some(AgentCapabilities {
            load_session: Some(true),
            mcp_capabilities: None,
            prompt_capabilities: Some(PromptCapabilities {
                audio: None,
                embedded_context: None,
                image: Some(true),
            }),
            session_capabilities: Some(SessionCapabilities {
                close: None,
                fork: Some(SessionForkCapabilities {}),
                list: Some(SessionListCapabilities {}),
                resume: Some(SessionResumeCapabilities {}),
            }),
        }),
        agent_info: Some(Implementation {
            name: "hermes-agent".to_string(),
            title: None,
            version: AGENT_VERSION_SENTINEL.to_string(),
        }),
        auth_methods: Some(vec![AuthMethod::Terminal(TerminalAuthMethod {
            args: Some(vec!["--setup".to_string()]),
            description: Some(
                "Open Hermes' interactive model/provider setup in a terminal. Use this when \
                 Hermes has not been configured on this machine yet."
                    .to_string(),
            ),
            env: None,
            id: TERMINAL_SETUP_AUTH_METHOD_ID.to_string(),
            name: "Configure Hermes provider".to_string(),
            kind: "terminal".to_string(),
        })]),
        protocol_version: PROTOCOL_VERSION,
    })
}

/// The edit-approval mode picker `_session_modes` builds.
pub fn session_mode_state_skeleton() -> Value {
    wire_value(&SessionModeState {
        available_modes: MODES
            .iter()
            .map(|(id, _policy, name, description)| SessionMode {
                description: Some(description.to_string()),
                id: id.to_string(),
                name: name.to_string(),
            })
            .collect(),
        current_mode_id: DEFAULT_MODE_ID.to_string(),
    })
}

/// The fallback/current-row model picker encoding (`encode_model_choice`).
pub fn session_model_state_skeleton() -> Value {
    let choice = format!("{PROVIDER_SENTINEL}:{CURRENT_MODEL_SENTINEL}");
    wire_value(&SessionModelState {
        available_models: vec![ModelInfo {
            description: None,
            model_id: choice.clone(),
            name: CURRENT_MODEL_SENTINEL.to_string(),
        }],
        current_model_id: choice,
    })
}

/// The `session/new` response skeleton `_session_response_fields` fills.
pub fn new_session_response_skeleton() -> Value {
    wire_value(&NewSessionResponse {
        config_options: None,
        models: Some(SessionModelState {
            available_models: vec![ModelInfo {
                description: None,
                model_id: format!("{PROVIDER_SENTINEL}:{CURRENT_MODEL_SENTINEL}"),
                name: CURRENT_MODEL_SENTINEL.to_string(),
            }],
            current_model_id: format!("{PROVIDER_SENTINEL}:{CURRENT_MODEL_SENTINEL}"),
        }),
        modes: Some(SessionModeState {
            available_modes: MODES
                .iter()
                .map(|(id, _policy, name, description)| SessionMode {
                    description: Some(description.to_string()),
                    id: id.to_string(),
                    name: name.to_string(),
                })
                .collect(),
            current_mode_id: DEFAULT_MODE_ID.to_string(),
        }),
        session_id: SESSION_ID_SENTINEL.to_string(),
    })
}

/// The zero-token `Usage` skeleton Hermes attaches when the turn reports
/// token counts.
pub fn usage_skeleton() -> Value {
    wire_value(&Usage {
        cached_read_tokens: None,
        cached_write_tokens: None,
        input_tokens: 0,
        output_tokens: 0,
        thought_tokens: None,
        total_tokens: 0,
    })
}

/// The `session/prompt` response skeleton (`stop_reason: end_turn` + usage).
pub fn prompt_response_skeleton() -> Value {
    wire_value(&PromptResponse {
        stop_reason: "end_turn".to_string(),
        usage: Some(Usage {
            cached_read_tokens: None,
            cached_write_tokens: None,
            input_tokens: 0,
            output_tokens: 0,
            thought_tokens: None,
            total_tokens: 0,
        }),
        user_message_id: None,
    })
}

/// The `usage_update` notification `_build_usage_update` emits.
pub fn usage_update_skeleton() -> Value {
    wire_value(&UsageUpdate {
        cost: None,
        size: 0,
        used: 0,
        session_update: "usage_update".to_string(),
    })
}

/// The `authenticate` success result (an empty object).
pub fn authenticate_response_skeleton() -> Value {
    wire_value(&AuthenticateResponse {})
}

/// The `session/set_mode` result (an empty object).
pub fn set_session_mode_response_skeleton() -> Value {
    wire_value(&SetSessionModeResponse {})
}

/// The `session/set_model` result (an empty object).
pub fn set_session_model_response_skeleton() -> Value {
    wire_value(&SetSessionModelResponse {})
}

/// The `session/set_config_option` result (Hermes advertises no rows).
pub fn set_session_config_option_response_skeleton() -> Value {
    wire_value(&SetSessionConfigOptionResponse {
        config_options: vec![],
    })
}

/// One `session/update` notification as `_finish_turn` emits the final text.
pub fn session_update_notification_skeleton() -> Value {
    wire_value(&SessionNotification {
        session_id: SESSION_ID_SENTINEL.to_string(),
        update: SessionUpdate::Message(MessageChunk {
            content: ContentBlock::Text(TextContentBlock {
                annotations: None,
                text: TEXT_SENTINEL.to_string(),
                kind: "text".to_string(),
            }),
            message_id: None,
            session_update: MessageChunkTag::AgentMessageChunk,
        }),
    })
}

/// The `available_commands_update` notification advertising the slash commands.
pub fn available_commands_update_skeleton() -> Value {
    wire_value(&AvailableCommandsUpdate {
        available_commands: AVAILABLE_COMMANDS
            .iter()
            .map(|(name, description, hint)| AvailableCommand {
                description: description.to_string(),
                input: hint.map(|hint| UnstructuredCommandInput {
                    hint: hint.to_string(),
                }),
                name: name.to_string(),
            })
            .collect(),
        session_update: "available_commands_update".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_table_lookups() {
        assert!(is_known_acp_method("session/new"));
        assert!(is_known_acp_method("session/update"));
        assert!(!is_known_acp_method("session/nope"));
        assert_eq!(acp_method_kind("session/cancel"), Some("notification"));
        assert_eq!(acp_method_kind("session/new"), Some("request"));
        assert_eq!(acp_method_kind("session/nope"), None);
        assert_eq!(acp_method_served_by_hermes("session/close"), Some(false));
        assert_eq!(acp_method_served_by_hermes("session/prompt"), Some(true));
        assert_eq!(acp_method_served_by_hermes("terminal/create"), Some(false));
        assert_eq!(ACP_METHODS.len(), 22);
    }

    #[test]
    fn mode_and_schema_lookups() {
        let accept_edits = mode("accept_edits").expect("accept_edits exists");
        assert_eq!(accept_edits.1, "workspace_session");
        assert!(mode("no-such-mode").is_none());

        let usage = schema_fields("Usage").expect("Usage mirrored");
        assert_eq!(usage.len(), 6);
        assert_eq!(usage[2], ("input_tokens", "inputTokens", true));
        assert!(schema_fields("NoSuchModel").is_none());
        assert_eq!(schema_models().count(), SCHEMA_FIELDS.len());
    }

    #[test]
    fn skeleton_shapes() {
        assert_eq!(authenticate_response_skeleton().to_string(), "{}");
        assert_eq!(
            set_session_config_option_response_skeleton().to_string(),
            r#"{"configOptions":[]}"#
        );
        let notification = session_update_notification_skeleton();
        assert_eq!(
            notification["update"]["sessionUpdate"],
            "agent_message_chunk"
        );
        assert_eq!(notification["update"]["content"]["type"], "text");
    }
}
