//! F7 gateway runtime **skeleton**: a pure routing/delivery state machine, not a live
//! network gateway.
//!
//! This is the Rust port of the *shape* of the first-party gateway's ingress/egress path:
//! an injected-adapter registry, deterministic normalization probes recorded from the
//! pinned Python pure helpers, a table-driven router (no `if name ==` ladder), and a
//! profile-multiplex delivery guard. Every external fact is injected: the adapter sink,
//! the active profile scope and the inbound events. Nothing opens a socket, reads an
//! env var, loads a credential or starts a client.
//!
//! The adapter registry is a local mirror of the 8-adapter contract catalog in
//! `hermes_contracts::gateway_adapters` (itself generated from the pinned Python source).
//! It lives here rather than importing that crate because `hermes_contracts` is only a
//! dev-dependency of this crate; `rust/hermes_backend/tests/gateway_runtime_parity.rs`
//! asserts the two tables are byte-identical so the mirror cannot drift.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * No live adapters, transports, credentials or network I/O. The production sink
//!   [`FailClosedSink`] refuses every delivery with [`GatewayError::NoDeliverySink`];
//!   [`RecordingSink`] is the fake sink used by parity tests only.
//! * Normalization is a *probe of the pinned pure helpers* on literal inputs, not a
//!   re-implementation of a full adapter handler. Known-command translation (Matrix
//!   `!cmd`), Feishu mention rendering and Slack table/quote blocks need live objects
//!   or registries and are intentionally out of scope for this slice.
//! * Profile isolation is fail-closed: no adapter is exempt from cross-profile refusal.

use std::cell::RefCell;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// --------------------------------------------------------------------------- #
// Typed errors
// --------------------------------------------------------------------------- #

/// The message returned by the production (fail-closed) delivery sink.
pub const NO_DELIVERY_SINK_MESSAGE: &str = "no adapter delivery sink configured";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayError {
    UnknownAdapter(String),
    InvalidEvent(String),
    CrossProfileDelivery {
        adapter: String,
        target: String,
        active: String,
    },
    /// Production answer in this slice: nothing is wired behind the sink.
    NoDeliverySink,
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayError::UnknownAdapter(name) => write!(f, "unknown adapter: {name}"),
            GatewayError::InvalidEvent(message) => {
                write!(f, "invalid inbound event: {message}")
            }
            GatewayError::CrossProfileDelivery {
                adapter,
                target,
                active,
            } => write!(
                f,
                "cross-profile delivery refused for {adapter}: target={target} active={active}"
            ),
            GatewayError::NoDeliverySink => write!(f, "{NO_DELIVERY_SINK_MESSAGE}"),
        }
    }
}

impl std::error::Error for GatewayError {}

// --------------------------------------------------------------------------- #
// Wire shapes
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransportKind {
    Http,
    Websocket,
    Unknown,
}

impl TransportKind {
    pub fn from_label(value: &str) -> Self {
        match value {
            "http" => TransportKind::Http,
            "websocket" => TransportKind::Websocket,
            _ => TransportKind::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TransportKind::Http => "http",
            TransportKind::Websocket => "websocket",
            TransportKind::Unknown => "unknown",
        }
    }
}

/// Result of normalizing one inbound event through its recorded pure-helper probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedInbound {
    pub adapter: String,
    pub transport: String,
    /// Normalized message field NAMES from the contract mirror (no values fabricated).
    pub field_names: Vec<String>,
    /// Dotted path of the pinned pure helper whose output is recorded.
    pub probe_helper: String,
    /// Deterministic output of that helper for the literal input in the fixture.
    pub probe_output: String,
    pub message_id: String,
}

/// One outbound message. `target_profile` is checked against the router's injected scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedOutbound {
    pub adapter: String,
    pub chat_id: String,
    pub content: String,
    pub target_profile: String,
}

// --------------------------------------------------------------------------- #
// Injected delivery sinks
// --------------------------------------------------------------------------- #

/// Where an adapter's built payload goes. Production wiring fails closed.
pub trait DeliverySink {
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError>;
}

/// Production sink: there is no real transport in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct FailClosedSink;

impl DeliverySink for FailClosedSink {
    fn deliver(&self, _payload: &Value) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay sink, used by parity tests to observe a delivered payload without I/O.
#[derive(Debug, Default)]
pub struct RecordingSink {
    delivered: RefCell<Vec<Value>>,
}

impl RecordingSink {
    pub fn delivered(&self) -> Vec<Value> {
        self.delivered.borrow().clone()
    }
}

impl DeliverySink for RecordingSink {
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        self.delivered.borrow_mut().push(payload.clone());
        Ok(())
    }
}

// --------------------------------------------------------------------------- #
// Adapter contract
// --------------------------------------------------------------------------- #

pub trait Adapter {
    fn name(&self) -> &str;
    fn transport(&self) -> TransportKind;
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError>;
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value;
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError>;
}

/// One row of the mirrored 8-adapter contract catalog.
#[derive(Debug, Clone, Copy)]
pub struct AdapterEntry {
    pub name: &'static str,
    pub transport: &'static str,
    pub message_fields: &'static [&'static str],
    pub payload_fields: &'static [&'static str],
}

/// Mirror of `hermes_contracts::gateway_adapters::ADAPTERS` (name, transport, inbound
/// message fields, outbound payload fields). The parity test checks equality.
pub static ADAPTER_TABLE: &[AdapterEntry] = &[
    AdapterEntry {
        name: "discord",
        transport: "websocket",
        message_fields: &[
            "auto_skill",
            "channel_context",
            "channel_prompt",
            "media_text_inlined",
            "media_types",
            "media_urls",
            "message_id",
            "message_type",
            "raw_message",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
            "timestamp",
        ],
        payload_fields: &["content", "message_ids", "reference"],
    },
    AdapterEntry {
        name: "slack",
        transport: "websocket",
        message_fields: &[
            "auto_skill",
            "channel_context",
            "channel_prompt",
            "media_text_inlined",
            "media_types",
            "media_urls",
            "message_id",
            "message_type",
            "raw_message",
            "reply_expected",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
        ],
        payload_fields: &["channel", "mrkdwn", "text"],
    },
    AdapterEntry {
        name: "telegram",
        transport: "http",
        message_fields: &[
            "auto_skill",
            "channel_prompt",
            "edit_revision",
            "message_id",
            "message_type",
            "platform_update_id",
            "raw_message",
            "reply_expected",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
            "timestamp",
            "user_id",
            "user_name",
        ],
        payload_fields: &["chat_id", "outcome", "parse_mode", "text"],
    },
    AdapterEntry {
        name: "matrix",
        transport: "http",
        message_fields: &[
            "message_id",
            "raw_message",
            "reply_to_author_id",
            "reply_to_author_name",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
            "user_id",
            "user_name",
        ],
        payload_fields: &["body", "msgtype", "user_ids"],
    },
    AdapterEntry {
        name: "feishu",
        transport: "websocket",
        message_fields: &[
            "image_keys",
            "media_refs",
            "mentions",
            "metadata",
            "preferred_message_type",
            "raw_type",
            "relation_kind",
            "text_content",
        ],
        payload_fields: &["text"],
    },
    AdapterEntry {
        name: "whatsapp",
        transport: "http",
        message_fields: &[
            "media_text_inlined",
            "media_types",
            "media_urls",
            "message_id",
            "message_type",
            "metadata",
            "raw_message",
            "reply_expected",
            "reply_to_author_id",
            "reply_to_is_own_message",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
        ],
        payload_fields: &["chatId", "message", "message_ids"],
    },
    AdapterEntry {
        name: "wecom",
        transport: "websocket",
        message_fields: &[
            "media_types",
            "media_urls",
            "message_id",
            "message_type",
            "raw_message",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
            "timestamp",
        ],
        payload_fields: &["content", "markdown", "msgtype"],
    },
    AdapterEntry {
        name: "relay",
        transport: "websocket",
        message_fields: &[
            "_admitted_before_drain",
            "_gateway_accepted",
            "_notification_reply_muted",
            "allow_gateway_control",
            "auto_skill",
            "channel_context",
            "channel_prompt",
            "edit_revision",
            "inherit_channel_pin",
            "internal",
            "ledger_message_id",
            "media_filenames",
            "media_text_inlined",
            "media_types",
            "media_urls",
            "message_id",
            "message_type",
            "metadata",
            "platform_update_id",
            "prompt_response",
            "raw_message",
            "reply_anchor_override",
            "reply_expected",
            "reply_to_author_id",
            "reply_to_author_name",
            "reply_to_is_own_message",
            "reply_to_message_id",
            "reply_to_text",
            "source",
            "text",
            "timestamp",
            "user_id",
            "user_name",
        ],
        payload_fields: &["chat_id", "content", "draft_id", "final", "metadata", "op"],
    },
];

/// Payload keys that carry the chat/channel id rather than the message content.
const CHAT_ID_KEYS: &[&str] = &["chat_id", "chatId", "channel", "room_id"];

/// One adapter built from a contract row plus an injected sink.
pub struct ContractAdapter {
    entry: &'static AdapterEntry,
    sink: Rc<dyn DeliverySink>,
}

impl std::fmt::Debug for ContractAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContractAdapter")
            .field("name", &self.entry.name)
            .finish_non_exhaustive()
    }
}

impl Adapter for ContractAdapter {
    fn name(&self) -> &str {
        self.entry.name
    }

    fn transport(&self) -> TransportKind {
        TransportKind::from_label(self.entry.transport)
    }

    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let probe = event
            .get("_probe")
            .ok_or_else(|| GatewayError::InvalidEvent("missing _probe".to_string()))?;
        let helper = probe
            .get("helper")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind = probe
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("missing _probe.kind".to_string()))?;
        let input = probe
            .get("input")
            .ok_or_else(|| GatewayError::InvalidEvent("missing _probe.input".to_string()))?;
        let message_id = probe
            .get("message_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(NormalizedInbound {
            adapter: self.entry.name.to_string(),
            transport: self.entry.transport.to_string(),
            field_names: self
                .entry
                .message_fields
                .iter()
                .map(|field| (*field).to_string())
                .collect(),
            probe_helper: helper,
            probe_output: apply_probe(kind, input)?,
            message_id,
        })
    }

    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        let mut payload = Map::new();
        for key in self.entry.payload_fields {
            let value = if CHAT_ID_KEYS.contains(key) {
                &message.chat_id
            } else {
                &message.content
            };
            payload.insert((*key).to_string(), Value::String(value.clone()));
        }
        Value::Object(payload)
    }

    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        self.sink.deliver(payload)
    }
}

// --------------------------------------------------------------------------- #
// Pure-helper probes (table-driven; each function mirrors one pinned Python helper)
// --------------------------------------------------------------------------- #

type ProbeFn = fn(&Value) -> Result<String, GatewayError>;

static PROBES: &[(&str, ProbeFn)] = &[
    ("identity", probe_identity),
    ("slack_blocks", probe_slack_blocks),
    ("telegram_chat_type", probe_telegram_chat_type),
    ("matrix_bang", probe_matrix_bang),
    ("feishu_text", probe_feishu_text),
    ("whatsapp_id", probe_whatsapp_id),
    ("wecom_entry", probe_wecom_entry),
    ("relay_text", probe_relay_text),
];

fn apply_probe(kind: &str, input: &Value) -> Result<String, GatewayError> {
    for (name, probe) in PROBES {
        if *name == kind {
            return probe(input);
        }
    }
    Err(GatewayError::InvalidEvent(format!(
        "unknown probe kind: {kind}"
    )))
}

fn invalid(what: &str) -> GatewayError {
    GatewayError::InvalidEvent(format!("{what} probe needs a different shape"))
}

fn probe_identity(input: &Value) -> Result<String, GatewayError> {
    input
        .as_str()
        .map(|text| text.trim().to_string())
        .ok_or_else(|| invalid("identity"))
}

/// Minimal projection of `plugins.platforms.slack.adapter::_extract_text_from_slack_blocks`
/// for the recorded rich_text → rich_text_section → text literal. Tables, quotes and
/// code blocks need the live renderer and are intentionally out of scope.
fn probe_slack_blocks(input: &Value) -> Result<String, GatewayError> {
    let blocks = input.as_array().ok_or_else(|| invalid("slack_blocks"))?;
    let mut parts: Vec<String> = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("rich_text") {
            continue;
        }
        let mut lines: Vec<String> = Vec::new();
        if let Some(elements) = block.get("elements").and_then(Value::as_array) {
            for element in elements {
                if element.get("type").and_then(Value::as_str) != Some("rich_text_section") {
                    continue;
                }
                let mut text = String::new();
                if let Some(inline) = element.get("elements").and_then(Value::as_array) {
                    for node in inline {
                        if node.get("type").and_then(Value::as_str) == Some("text") {
                            if let Some(leaf) = node.get("text").and_then(Value::as_str) {
                                text.push_str(leaf);
                            }
                        }
                    }
                }
                if !text.trim().is_empty() {
                    lines.push(text.trim().to_string());
                }
            }
        }
        if !lines.is_empty() {
            parts.push(lines.join("\n"));
        }
    }
    Ok(parts.join("\n"))
}

/// `plugins.platforms.telegram.adapter:TelegramAdapter._normalize_chat_type`.
fn probe_telegram_chat_type(input: &Value) -> Result<String, GatewayError> {
    let raw = input.get("chat_type").and_then(Value::as_str).unwrap_or("");
    let is_forum = input
        .get("is_forum")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let normalized = raw.trim().to_lowercase();
    let out = match normalized.as_str() {
        "" | "private" => "dm",
        "supergroup" if is_forum => "forum",
        "supergroup" => "group",
        other => other,
    };
    Ok(out.to_string())
}

/// `plugins.platforms.matrix.adapter:_normalize_matrix_bang_command`.
///
/// Known-command translation needs the live gateway/skill registry; the recorded literal
/// is an unknown token, which Python deliberately leaves unchanged.
fn probe_matrix_bang(input: &Value) -> Result<String, GatewayError> {
    input
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| invalid("matrix_bang"))
}

/// `plugins.platforms.feishu.adapter:normalize_feishu_message` (text payload only).
fn probe_feishu_text(input: &Value) -> Result<String, GatewayError> {
    let raw = input.as_str().ok_or_else(|| invalid("feishu_text"))?;
    let text = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => map
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => raw.to_string(),
    };
    Ok(text.replace("@_all", "@all").trim().to_string())
}

/// `gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id`.
fn probe_whatsapp_id(input: &Value) -> Result<String, GatewayError> {
    let raw = input.as_str().ok_or_else(|| invalid("whatsapp_id"))?;
    let value = raw.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    let out = if let Some(at) = value.find('@') {
        let (left, right) = value.split_at(at);
        let base = match left.rsplit_once(':') {
            Some((prefix, suffix))
                if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) =>
            {
                prefix
            }
            _ => left,
        };
        format!("{base}{right}")
    } else {
        value.to_string()
    };
    Ok(out)
}

/// `plugins.platforms.wecom.adapter:_normalize_entry`.
fn probe_wecom_entry(input: &Value) -> Result<String, GatewayError> {
    let raw = input.as_str().ok_or_else(|| invalid("wecom_entry"))?;
    let mut value = raw.trim().to_string();
    for prefix in ["wecom:", "user:", "group:"] {
        let matches = value
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix));
        if matches {
            value = value[prefix.len()..].trim().to_string();
        }
    }
    Ok(value)
}

/// `gateway.relay.ws_transport:_event_from_wire` (the event's `text` field).
fn probe_relay_text(input: &Value) -> Result<String, GatewayError> {
    input
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.trim().to_string())
        .ok_or_else(|| invalid("relay_text"))
}

// --------------------------------------------------------------------------- #
// Profile-multiplex safety + router
// --------------------------------------------------------------------------- #

/// Default policy: a delivery is allowed only inside the same non-empty profile.
/// No adapter is exempt — cross-profile delivery is refused unless a caller opts in
/// explicitly with a different, audited policy. Never reads `os.environ`.
pub fn is_delivery_allowed(_adapter: &str, target_profile: &str, active_profile: &str) -> bool {
    if target_profile.is_empty() || active_profile.is_empty() {
        return false;
    }
    target_profile == active_profile
}

/// Table-driven registry over the mirrored contract catalog. The active profile scope is
/// injected at construction and is the only scope consulted by outbound routing.
pub struct Router {
    adapters: Vec<ContractAdapter>,
    profile_scope: String,
}

impl Router {
    pub fn new(profile_scope: impl Into<String>, sink: Rc<dyn DeliverySink>) -> Self {
        let adapters = ADAPTER_TABLE
            .iter()
            .map(|entry| ContractAdapter {
                entry,
                sink: Rc::clone(&sink),
            })
            .collect();
        Self {
            adapters,
            profile_scope: profile_scope.into(),
        }
    }

    /// Production router: no transport wired, so every delivery fails closed.
    pub fn production(profile_scope: impl Into<String>) -> Self {
        Self::new(profile_scope, Rc::new(FailClosedSink))
    }

    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.adapters.iter().map(|adapter| adapter.name())
    }

    pub fn adapter(&self, name: &str) -> Result<&ContractAdapter, GatewayError> {
        self.adapters
            .iter()
            .find(|adapter| adapter.name() == name)
            .ok_or_else(|| GatewayError::UnknownAdapter(name.to_string()))
    }

    pub fn route_inbound(
        &self,
        adapter: &str,
        event: &Value,
    ) -> Result<NormalizedInbound, GatewayError> {
        self.adapter(adapter)?.normalize_inbound(event)
    }

    /// Build an outbound payload, but only when the target matches the injected scope.
    pub fn route_outbound(
        &self,
        adapter: &str,
        message: &NormalizedOutbound,
    ) -> Result<Value, GatewayError> {
        let adapter_ref = self.adapter(adapter)?;
        if !self.delivery_allowed(adapter, &message.target_profile) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: adapter.to_string(),
                target: message.target_profile.clone(),
                active: self.profile_scope.clone(),
            });
        }
        Ok(adapter_ref.build_outbound(message))
    }

    pub fn delivery_allowed(&self, adapter: &str, target_profile: &str) -> bool {
        is_delivery_allowed(adapter, target_profile, &self.profile_scope)
    }

    pub fn deliver(&self, adapter: &str, payload: &Value) -> Result<(), GatewayError> {
        self.adapter(adapter)?.deliver(payload)
    }
}
