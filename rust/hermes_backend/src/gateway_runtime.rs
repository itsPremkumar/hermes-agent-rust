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
//!
//! ## Telegram runtime slice (one real adapter over a fake transport)
//!
//! [`TelegramAdapter`] is a *real* adapter (not a probe-only mirror) wired in front of an
//! injected [`TelegramTransport`] seam: `send_message` / `get_updates`. Production uses
//! [`NoTelegramTransport`], which refuses every call; [`SinkTelegramTransport`] records
//! sends for replay tests. [`Router::with_telegram`] places this adapter first in the
//! table-driven selection for `http` / `telegram` while keeping the 8-adapter contract
//! mirror (and its field-name table) byte-identical. Inbound normalization maps the
//! literal `update.update_id` / `message.chat.id` / `message.text` onto the existing
//! [`NormalizedInbound`] fields with recorded field names, and outbound builds a text
//! payload with the injected chat id. Every delivery re-checks [`is_delivery_allowed`].
//! No socket, credential or live Telegram API is used — this remains PARTIAL.
//!
//! ## Discord runtime slice (a SECOND real adapter over a fake transport)
//!
//! [`DiscordAdapter`] mirrors the Telegram slice for the `websocket` / `discord`
//! contract row, over an injected [`DiscordTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoDiscordTransport`]; [`SinkDiscordTransport`]
//! records sends for replay tests. [`Router::with_discord`] places this adapter in
//! the table-driven selection while keeping the 8-adapter contract mirror and the
//! Telegram path byte-identical. Inbound normalization reads the literal
//! `message.id` / `message.channel_id` / `message.author` / `message.content` and
//! maps the channel id onto [`NormalizedInbound`] through the pinned pure helper
//! `_clean_discord_id`; outbound carries the content plus the injected channel id
//! to the transport. Delivery re-checks [`is_delivery_allowed`]. No real Discord
//! API — still PARTIAL.
//!
//! ## Slack runtime slice (a THIRD real adapter over a fake transport)
//!
//! [`SlackAdapter`] mirrors the Telegram/Discord slices for the `websocket` / `slack`
//! contract row, over an injected [`SlackTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoSlackTransport`]; [`SinkSlackTransport`]
//! records sends for replay tests. [`Router::with_slack`] (and its combined
//! constructors) place this adapter in the table-driven selection while keeping
//! the 8-adapter contract mirror and the Telegram/Discord paths byte-identical.
//! Inbound normalization reads the literal envelope's inner `event.type` /
//! `event.channel` / `event.user` / `event.text` / `event.ts`, maps `event.blocks`
//! onto [`NormalizedInbound`] through the pinned pure helper
//! `_extract_text_from_slack_blocks`; outbound carries the text plus the injected
//! channel id to the transport. Delivery re-checks [`is_delivery_allowed`]. No
//! real Slack WebClient / Socket Mode connection is used — still PARTIAL.
//!
//! ## Matrix runtime slice (a FOURTH real adapter over a fake transport)
//!
//! [`MatrixAdapter`] mirrors the Telegram/Discord/Slack slices for the `http` / `matrix`
//! contract row, over an injected [`MatrixTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoMatrixTransport`]; [`SinkMatrixTransport`]
//! records sends for replay tests. [`Router::with_matrix`] (and its combined
//! constructors) place this adapter in the table-driven selection while keeping
//! the 8-adapter contract mirror and the Telegram/Discord/Slack paths byte-identical.
//! Inbound normalization reads the literal `event_id` / `room_id` / `sender` /
//! `content.msgtype` / `content.body` and maps `content.body` onto
//! [`NormalizedInbound`] through the pinned pure helper
//! `_strip_reply_fallback` (known `!cmd` translation needs a live skill registry and
//! is intentionally out of scope). Outbound carries `msgtype`/`body` plus the
//! injected room id to the transport. Delivery re-checks [`is_delivery_allowed`].
//! No real Matrix/mautrix client is used — still PARTIAL.
//!
//! ## WhatsApp runtime slice (a FIFTH real adapter over a fake transport)
//!
//! [`WhatsAppAdapter`] mirrors the earlier slices for the `http` / `whatsapp`
//! contract row, over an injected [`WhatsAppTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoWhatsAppTransport`]; [`SinkWhatsAppTransport`]
//! records sends for replay tests. [`Router::with_whatsapp`] (and its combined
//! constructors) place this adapter in the table-driven selection while keeping
//! the 8-adapter contract mirror and the Telegram/Discord/Slack/Matrix paths
//! byte-identical. Inbound normalization reads the literal `id` / `from` / `body`
//! / `type` / `chatId`: `from` maps onto [`NormalizedInbound`] through the pinned
//! pure helper `_normalize_whatsapp_id`; outbound builds a `chatId`/`message`/
//! `message_ids` payload with the injected chat id. Delivery re-checks
//! [`is_delivery_allowed`]. No socket, credential or live local Node.js WhatsApp
//! bridge is used — still PARTIAL.
//!
//! ## WeCom runtime slice (a SIXTH real adapter over a fake transport)
//!
//! [`WeComAdapter`] mirrors the earlier slices for the `websocket` / `wecom`
//! contract row, over an injected [`WeComTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoWeComTransport`]; [`SinkWeComTransport`]
//! records sends for replay tests. [`Router::with_wecom`] (and its combined
//! constructors) place this adapter in the table-driven selection while keeping
//! the 8-adapter contract mirror and all earlier paths byte-identical. Inbound
//! normalization reads the literal `msgid` / `from.id` / `chatid` / `msgtype` /
//! `text.content`: `from.id` maps onto [`NormalizedInbound`] through the pinned
//! pure helper `_normalize_entry`; outbound builds a `content`/`markdown`/
//! `msgtype` payload and carries the injected chat id to the transport. Delivery
//! re-checks [`is_delivery_allowed`]. No live WeCom WebSocket / callback client
//! is used — still PARTIAL.
//!
//! ## Feishu runtime slice (a SEVENTH real adapter over a fake transport)
//!
//! [`FeishuAdapter`] mirrors the earlier slices for the `websocket` / `feishu`
//! contract row, over an injected [`FeishuTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoFeishuTransport`]; [`SinkFeishuTransport`]
//! records sends for replay tests. [`Router::with_feishu`] places this adapter in
//! the table-driven selection while keeping the 8-adapter contract mirror and all
//! earlier paths byte-identical. Inbound normalization reads the literal
//! `message_id` / `chat_id` / `sender` / `content_type` / `content` and maps
//! `content` onto [`NormalizedInbound`] through the pinned pure helper
//! `plugins.platforms.feishu.adapter:normalize_feishu_message` (text path only).
//! Outbound folds the pinned `(msg_type, text)` shape into one payload and carries
//! the injected chat id to the transport. Delivery re-checks
//! [`is_delivery_allowed`]. No live lark-oapi client, mention renderer, post/card
//! builder or credential is used — still PARTIAL.
//!
//! ## Relay runtime slice (the EIGHTH and final real adapter over a fake transport)
//!
//! [`RelayAdapter`] mirrors the earlier slices for the `websocket` / `relay`
//! contract row, over an injected [`RelayTransport`] seam: `send_message` /
//! `get_updates`. Production uses [`NoRelayTransport`]; [`SinkRelayTransport`]
//! records sends for replay tests. [`Router::with_relay`] places this adapter in
//! the table-driven selection while keeping the 8-adapter contract mirror and all
//! earlier paths byte-identical. Inbound normalization reads the literal
//! `message_id` / `text` / `message_type` / `source.chat_id` wire fields and maps
//! `text` onto [`NormalizedInbound`] through the pinned pure helper
//! `gateway.relay.ws_transport:_event_from_wire`. Outbound builds the contract's
//! payload-field stand-ins from the text plus the injected recipient/chat id,
//! which is carried to the transport at egress. Delivery re-checks
//! [`is_delivery_allowed`]. No Nous hosted-relay socket, credential or live service
//! is used — still PARTIAL.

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
// Telegram transport seam — the ONE real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for `message.chat.id` normalization.
pub const TELEGRAM_CHAT_ID_HELPER: &str =
    "plugins.platforms.telegram.telegram_ids:normalize_telegram_chat_id";

/// Fake HTTP transport seam for the Telegram adapter. No implementation opens a socket.
pub trait TelegramTransport {
    /// Send one text message to a chat. The production implementation refuses.
    fn send_message(&self, chat_id: &str, text: &str) -> Result<(), GatewayError>;
    /// Long-poll updates. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no Telegram client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTelegramTransport;

impl TelegramTransport for NoTelegramTransport {
    fn send_message(&self, _chat_id: &str, _text: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkTelegramTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkTelegramTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(chat_id, text)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl TelegramTransport for SinkTelegramTransport {
    fn send_message(&self, chat_id: &str, text: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((chat_id.to_string(), text.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of the pinned
/// `plugins.platforms.telegram.telegram_ids:normalize_telegram_chat_id`: numeric values
/// (incl. negative channel ids) become a canonical integer string, anything else
/// (e.g. `@username`) is trimmed and kept verbatim. Never fails.
pub fn normalize_telegram_chat_id(raw: &Value) -> String {
    let text = match raw {
        Value::String(value) => value.trim().to_string(),
        Value::Number(value) => value.to_string(),
        _ => raw.to_string().trim().to_string(),
    };
    match text.parse::<i64>() {
        Ok(number) => number.to_string(),
        Err(_) => text,
    }
}

/// A real adapter implementation: Telegram over an injected transport seam.
pub struct TelegramAdapter {
    transport: Rc<dyn TelegramTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
}

impl std::fmt::Debug for TelegramAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl TelegramAdapter {
    pub fn new(transport: Rc<dyn TelegramTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    fn payload_field(&self, payload: &Value, key: &str) -> Result<String, GatewayError> {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent(format!("telegram payload missing {key}")))
    }
}

impl Adapter for TelegramAdapter {
    fn name(&self) -> &str {
        "telegram"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Http
    }

    /// Normalize a literal Telegram update. `update.update_id` → `message_id`,
    /// `message.chat.id` → `probe_output` through the pinned pure helper, and
    /// `message.text` is validated here and carried as the outbound content.
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let update_id = event
            .get("update_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| GatewayError::InvalidEvent("telegram event missing update_id".into()))?;
        let message = event
            .get("message")
            .ok_or_else(|| GatewayError::InvalidEvent("telegram event missing message".into()))?;
        let chat_raw = message
            .get("chat")
            .and_then(|chat| chat.get("id"))
            .ok_or_else(|| GatewayError::InvalidEvent("telegram message missing chat.id".into()))?;
        if message.get("text").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "telegram message missing text".into(),
            ));
        }
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "telegram")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: TELEGRAM_CHAT_ID_HELPER.to_string(),
            probe_output: normalize_telegram_chat_id(chat_raw),
            message_id: update_id.to_string(),
        })
    }

    /// Pure outbound builder for a text message: the injected chat id lands in the
    /// chat-id key, every other payload field carries the content (contract shape).
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        let mut payload = Map::new();
        for entry in ADAPTER_TABLE
            .iter()
            .filter(|entry| entry.name == "telegram")
        {
            for key in entry.payload_fields {
                let value = if CHAT_ID_KEYS.contains(key) {
                    &message.chat_id
                } else {
                    &message.content
                };
                payload.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let chat_id = self.payload_field(payload, "chat_id")?;
        let text = self.payload_field(payload, "text")?;
        self.transport.send_message(&chat_id, &text)
    }
}

// --------------------------------------------------------------------------- #
// Discord transport seam — the SECOND real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for Discord id normalization.
pub const DISCORD_ID_HELPER: &str = "plugins.platforms.discord.adapter:_clean_discord_id";

/// Fake websocket/REST transport seam for the Discord adapter. No implementation
/// opens a socket or talks to a live Discord gateway.
pub trait DiscordTransport {
    /// Send one text message to a channel. The production implementation refuses.
    fn send_message(&self, channel_id: &str, content: &str) -> Result<(), GatewayError>;
    /// Poll gateway updates. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no Discord client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDiscordTransport;

impl DiscordTransport for NoDiscordTransport {
    fn send_message(&self, _channel_id: &str, _content: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkDiscordTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkDiscordTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(channel_id, content)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl DiscordTransport for SinkDiscordTransport {
    fn send_message(&self, channel_id: &str, content: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((channel_id.to_string(), content.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of `plugins.platforms.discord.adapter:_clean_discord_id`: trim
/// surrounding whitespace, unwrap `<@...>` / `<@!...>` mentions, drop a leading
/// `user:` prefix (case-insensitive), then trim again. Never fails; never panics.
pub fn normalize_discord_id(raw: &Value) -> String {
    let original = match raw {
        Value::String(value) => value.to_string(),
        _ => raw.to_string(),
    };
    let mut id = original.trim().to_string();
    if id.starts_with("<@") && id.ends_with('>') {
        id = id
            .trim_start_matches(['<', '@', '!'])
            .trim_end_matches('>')
            .to_string();
    }
    if id.to_lowercase().starts_with("user:") {
        // Skip five *characters*, matching Python's `entry[5:]` without byte slicing.
        id = id.chars().skip(5).collect();
    }
    id.trim().to_string()
}

/// A real adapter implementation: Discord over an injected transport seam.
pub struct DiscordAdapter {
    transport: Rc<dyn DiscordTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
    /// Channel id injected from the outbound, handed to the transport at egress.
    pending_channel_id: RefCell<String>,
}

impl std::fmt::Debug for DiscordAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscordAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl DiscordAdapter {
    pub fn new(transport: Rc<dyn DiscordTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
            pending_channel_id: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }
}

impl Adapter for DiscordAdapter {
    fn name(&self) -> &str {
        "discord"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Websocket
    }

    /// Normalize a literal Discord MESSAGE_CREATE event. `message.id` → `message_id`,
    /// `message.channel_id` → `probe_output` through the pinned pure helper, while
    /// `message.author` and `message.content` are validated here. Field names come
    /// from the mirrored contract row (no values fabricated).
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let message = event
            .get("message")
            .ok_or_else(|| GatewayError::InvalidEvent("discord event missing message".into()))?;
        let message_id = message
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("discord message missing id".into()))?
            .to_string();
        let channel_raw = message.get("channel_id").ok_or_else(|| {
            GatewayError::InvalidEvent("discord message missing channel_id".into())
        })?;
        if message.get("content").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "discord message missing content".into(),
            ));
        }
        let author = message
            .get("author")
            .ok_or_else(|| GatewayError::InvalidEvent("discord message missing author".into()))?;
        if author.get("id").and_then(Value::as_str).is_none()
            || author.get("username").and_then(Value::as_str).is_none()
        {
            return Err(GatewayError::InvalidEvent(
                "discord author missing id/username".into(),
            ));
        }
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "discord")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: DISCORD_ID_HELPER.to_string(),
            probe_output: normalize_discord_id(channel_raw),
            message_id,
        })
    }

    /// Pure outbound builder: the contract's payload field names decide the shape;
    /// the injected channel id is carried to the transport at `deliver` time (the
    /// Discord contract payload has no chat-id key).
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        *self.pending_channel_id.borrow_mut() = message.chat_id.clone();
        let mut payload = Map::new();
        for entry in ADAPTER_TABLE.iter().filter(|entry| entry.name == "discord") {
            for key in entry.payload_fields {
                let value = if CHAT_ID_KEYS.contains(key) {
                    &message.chat_id
                } else {
                    &message.content
                };
                payload.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent("discord payload missing content".into()))?;
        let channel_id = self.pending_channel_id.borrow().clone();
        self.transport.send_message(&channel_id, &content)
    }
}

// --------------------------------------------------------------------------- #
// Slack transport seam — the THIRD real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for `event.blocks` normalization.
pub const SLACK_TEXT_HELPER: &str =
    "plugins.platforms.slack.adapter:_extract_text_from_slack_blocks";

/// Fake Socket Mode / Web API transport seam for the Slack adapter. No implementation
/// opens a socket or talks to a live Slack workspace.
pub trait SlackTransport {
    /// Send one text message to a channel. The production implementation refuses.
    fn send_message(&self, channel_id: &str, text: &str) -> Result<(), GatewayError>;
    /// Poll events. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no Slack client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSlackTransport;

impl SlackTransport for NoSlackTransport {
    fn send_message(&self, _channel_id: &str, _text: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkSlackTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkSlackTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(channel_id, text)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl SlackTransport for SinkSlackTransport {
    fn send_message(&self, channel_id: &str, text: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((channel_id.to_string(), text.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of `plugins.platforms.slack.adapter:_extract_text_from_slack_blocks`
/// for the recorded literal `rich_text` → `rich_text_section` → `text` blocks. Tables,
/// quotes, lists and code blocks need the live renderer and are intentionally out of
/// scope. Several inline `text` nodes in one section are concatenated; sections become
/// newline-separated lines. Never fails; never panics.
pub fn normalize_slack_text(raw: &Value) -> String {
    let blocks = match raw.as_array() {
        Some(blocks) => blocks,
        None => return String::new(),
    };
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
    parts.join("\n")
}

/// A real adapter implementation: Slack over an injected transport seam.
pub struct SlackAdapter {
    transport: Rc<dyn SlackTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
    /// Channel id injected from the outbound, handed to the transport at egress.
    pending_channel_id: RefCell<String>,
}

impl std::fmt::Debug for SlackAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl SlackAdapter {
    pub fn new(transport: Rc<dyn SlackTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
            pending_channel_id: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    fn payload_field(&self, payload: &Value, key: &str) -> Result<String, GatewayError> {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent(format!("slack payload missing {key}")))
    }
}

impl Adapter for SlackAdapter {
    fn name(&self) -> &str {
        "slack"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Websocket
    }

    /// Normalize a literal Slack event envelope. `event.ts` → `message_id`,
    /// `event.blocks` → `probe_output` through the pinned pure helper, while
    /// `event.type`, `event.channel`, `event.user` and `event.text` are validated
    /// here. Field names come from the mirrored contract row (no values fabricated).
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let message = event
            .get("event")
            .ok_or_else(|| GatewayError::InvalidEvent("slack event missing inner event".into()))?;
        let event_type = message
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("slack event missing type".into()))?;
        if event_type.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "slack event type is empty".into(),
            ));
        }
        let channel = message
            .get("channel")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("slack event missing channel".into()))?;
        if channel.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "slack event channel is empty".into(),
            ));
        }
        let user = message
            .get("user")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("slack event missing user".into()))?;
        if user.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "slack event user is empty".into(),
            ));
        }
        if message.get("text").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "slack event missing text".into(),
            ));
        }
        let blocks = message
            .get("blocks")
            .ok_or_else(|| GatewayError::InvalidEvent("slack event missing blocks".into()))?;
        if !blocks.is_array() {
            return Err(GatewayError::InvalidEvent(
                "slack event blocks is not an array".into(),
            ));
        }
        let message_ts = message
            .get("ts")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("slack event missing ts".into()))?;
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "slack")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: SLACK_TEXT_HELPER.to_string(),
            probe_output: normalize_slack_text(blocks),
            message_id: message_ts.to_string(),
        })
    }

    /// Pure outbound builder: the contract's payload field names decide the shape;
    /// the `channel` field carries the injected chat id and the text fields carry
    /// the content. The channel id is handed to the transport at `deliver` time.
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        *self.pending_channel_id.borrow_mut() = message.chat_id.clone();
        let mut payload = Map::new();
        for entry in ADAPTER_TABLE.iter().filter(|entry| entry.name == "slack") {
            for key in entry.payload_fields {
                let value = if CHAT_ID_KEYS.contains(key) {
                    &message.chat_id
                } else {
                    &message.content
                };
                payload.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let channel_id = self.payload_field(payload, "channel")?;
        let text = self.payload_field(payload, "text")?;
        self.transport.send_message(&channel_id, &text)
    }
}

// --------------------------------------------------------------------------- #
// Matrix transport seam — the FOURTH real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for `content.body` normalization.
pub const MATRIX_FALLBACK_HELPER: &str = "plugins.platforms.matrix.adapter:_strip_reply_fallback";

/// Fake homeserver / Client-Server API transport seam for the Matrix adapter.
/// No implementation opens a socket or talks to a live mautrix client.
pub trait MatrixTransport {
    /// Send one plain-text message to a room. The production implementation refuses.
    fn send_message(&self, room_id: &str, body: &str) -> Result<(), GatewayError>;
    /// Poll room events. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no Matrix client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoMatrixTransport;

impl MatrixTransport for NoMatrixTransport {
    fn send_message(&self, _room_id: &str, _body: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkMatrixTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkMatrixTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(room_id, body)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl MatrixTransport for SinkMatrixTransport {
    fn send_message(&self, room_id: &str, body: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((room_id.to_string(), body.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of `plugins.platforms.matrix.adapter:_strip_reply_fallback`:
/// an inline `> ...` quote fallback block at the start of the body is removed;
/// a body with no fallback (or made only of quote lines) is returned unchanged.
/// Never fails; never panics. Known `!cmd` translation needs a live registry and
/// is deliberately not attempted here.
pub fn strip_matrix_reply_fallback(body: &str) -> String {
    if body.is_empty() || !body.starts_with("> ") {
        return body.to_string();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut past_fallback = false;
    for line in body.split('\n') {
        if !past_fallback {
            if line.starts_with("> ") || line == ">" {
                continue;
            }
            past_fallback = true;
            if line.is_empty() {
                continue;
            }
        }
        kept.push(line);
    }
    if kept.is_empty() {
        body.to_string()
    } else {
        kept.join("\n")
    }
}

/// A real adapter implementation: Matrix over an injected transport seam.
pub struct MatrixAdapter {
    transport: Rc<dyn MatrixTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
    /// Room id injected from the outbound, handed to the transport at egress.
    pending_room_id: RefCell<String>,
}

impl std::fmt::Debug for MatrixAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl MatrixAdapter {
    pub fn new(transport: Rc<dyn MatrixTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
            pending_room_id: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }
}

impl Adapter for MatrixAdapter {
    fn name(&self) -> &str {
        "matrix"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Http
    }

    /// Normalize a literal Matrix room message. `event_id` → `message_id`,
    /// `content.body` → `probe_output` through the pinned pure helper, while
    /// `type`, `room_id`, `sender` and `content.msgtype` are validated here.
    /// Field names come from the mirrored contract row (no values fabricated).
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix event missing type".into()))?;
        if event_type.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "matrix event type is empty".into(),
            ));
        }
        let event_id = event
            .get("event_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix event missing event_id".into()))?;
        let room_id = event
            .get("room_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix event missing room_id".into()))?;
        if room_id.is_empty() {
            return Err(GatewayError::InvalidEvent("matrix room_id is empty".into()));
        }
        let sender = event
            .get("sender")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix event missing sender".into()))?;
        if sender.is_empty() {
            return Err(GatewayError::InvalidEvent("matrix sender is empty".into()));
        }
        let content = event
            .get("content")
            .ok_or_else(|| GatewayError::InvalidEvent("matrix event missing content".into()))?;
        let msgtype = content
            .get("msgtype")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix content missing msgtype".into()))?;
        if msgtype.is_empty() {
            return Err(GatewayError::InvalidEvent("matrix msgtype is empty".into()));
        }
        let body = content
            .get("body")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix content missing body".into()))?;
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "matrix")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: MATRIX_FALLBACK_HELPER.to_string(),
            probe_output: strip_matrix_reply_fallback(body),
            message_id: event_id.to_string(),
        })
    }

    /// Pure outbound builder for the recorded plain-text path: the pinned helper
    /// yields `{"msgtype": "m.text", "body": <content>}`. The room id is injected
    /// from the outbound and handed to the transport at `deliver` time; mention /
    /// HTML metadata needs live adapter objects and is out of scope here.
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        *self.pending_room_id.borrow_mut() = message.chat_id.clone();
        let mut payload = Map::new();
        payload.insert("msgtype".to_string(), Value::String("m.text".to_string()));
        payload.insert("body".to_string(), Value::String(message.content.clone()));
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let body = payload
            .get("body")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent("matrix payload missing body".into()))?;
        let room_id = self.pending_room_id.borrow().clone();
        self.transport.send_message(&room_id, &body)
    }
}

// --------------------------------------------------------------------------- #
// WhatsApp transport seam — the FIFTH real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for `from` id normalization.
pub const WHATSAPP_ID_HELPER: &str =
    "gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id";

/// Fake HTTP transport seam for the WhatsApp adapter. No implementation opens a
/// socket or talks to a live local Node.js WhatsApp bridge.
pub trait WhatsAppTransport {
    /// Send one text message to a chat. The production implementation refuses.
    fn send_message(&self, chat_id: &str, message: &str) -> Result<(), GatewayError>;
    /// Poll bridge events. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no WhatsApp bridge in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoWhatsAppTransport;

impl WhatsAppTransport for NoWhatsAppTransport {
    fn send_message(&self, _chat_id: &str, _message: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkWhatsAppTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkWhatsAppTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(chat_id, message)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl WhatsAppTransport for SinkWhatsAppTransport {
    fn send_message(&self, chat_id: &str, message: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((chat_id.to_string(), message.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of
/// `gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id`:
/// trim surrounding whitespace, then drop every `:<ascii digits>` run that is
/// immediately followed by `@` (device-qualified ids equal their bare form).
/// Never fails; never panics.
pub fn normalize_whatsapp_id(raw: &Value) -> String {
    let original = match raw {
        Value::String(value) => value.clone(),
        _ => raw.to_string(),
    };
    let trimmed = original.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == ':' {
            let mut end = index + 1;
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            if end > index + 1 && end < chars.len() && chars[end] == '@' {
                index = end;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// A real adapter implementation: WhatsApp over an injected transport seam.
pub struct WhatsAppAdapter {
    transport: Rc<dyn WhatsAppTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
}

impl std::fmt::Debug for WhatsAppAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WhatsAppAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl WhatsAppAdapter {
    pub fn new(transport: Rc<dyn WhatsAppTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    fn payload_field(&self, payload: &Value, key: &str) -> Result<String, GatewayError> {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent(format!("whatsapp payload missing {key}")))
    }
}

impl Adapter for WhatsAppAdapter {
    fn name(&self) -> &str {
        "whatsapp"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Http
    }

    /// Normalize a literal WhatsApp bridge message. `id` → `message_id`,
    /// `from` → `probe_output` through the pinned pure helper, while `body`,
    /// `type` and `chatId` are validated here. Field names come from the mirrored
    /// contract row (no values fabricated).
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let message_id = event
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("whatsapp event missing id".into()))?
            .to_string();
        let sender = event
            .get("from")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("whatsapp event missing from".into()))?;
        if event.get("body").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "whatsapp event missing body".into(),
            ));
        }
        if event.get("type").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "whatsapp event missing type".into(),
            ));
        }
        if event.get("chatId").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "whatsapp event missing chatId".into(),
            ));
        }
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "whatsapp")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: WHATSAPP_ID_HELPER.to_string(),
            probe_output: normalize_whatsapp_id(&Value::String(sender.to_string())),
            message_id,
        })
    }

    /// Pure outbound builder: the contract's payload field names decide the shape;
    /// the `chatId` key carries the injected chat id and the text fields carry the
    /// content. The payload is handed to the transport at `deliver` time.
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        let mut payload = Map::new();
        for entry in ADAPTER_TABLE
            .iter()
            .filter(|entry| entry.name == "whatsapp")
        {
            for key in entry.payload_fields {
                let value = if CHAT_ID_KEYS.contains(key) {
                    &message.chat_id
                } else {
                    &message.content
                };
                payload.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let chat_id = self.payload_field(payload, "chatId")?;
        let message = self.payload_field(payload, "message")?;
        self.transport.send_message(&chat_id, &message)
    }
}

// --------------------------------------------------------------------------- #
// WeCom transport seam — the SIXTH real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for `from.id` normalization.
pub const WECOM_ENTRY_HELPER: &str = "plugins.platforms.wecom.adapter:_normalize_entry";

/// Case-insensitive ASCII prefix strip. The prefix is ASCII, so when it matches
/// the first `prefix.len()` bytes are ASCII and the split index is a char boundary.
fn strip_prefix_ignore_ascii_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() >= prefix.len()
        && value.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&value[prefix.len()..])
    } else {
        None
    }
}

/// Fake WebSocket / callback transport seam for the WeCom adapter. No implementation
/// opens a socket or talks to a live WeCom bot.
pub trait WeComTransport {
    /// Send one text message to a chat. The production implementation refuses.
    fn send_message(&self, chat_id: &str, content: &str) -> Result<(), GatewayError>;
    /// Poll events. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no WeCom client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoWeComTransport;

impl WeComTransport for NoWeComTransport {
    fn send_message(&self, _chat_id: &str, _content: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkWeComTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkWeComTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(chat_id, content)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl WeComTransport for SinkWeComTransport {
    fn send_message(&self, chat_id: &str, content: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((chat_id.to_string(), content.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of `plugins.platforms.wecom.adapter:_normalize_entry`:
/// trim, strip a leading `wecom:` (case-insensitive), then strip a leading
/// `user:` / `group:` (case-insensitive) from the result, then trim again. The
/// second prefix is anchored on the untrimmed post-`wecom:` string, matching
/// Python's two `re.sub` calls. Never fails; never panics.
pub fn normalize_wecom_entry(raw: &Value) -> String {
    let original = match raw {
        Value::String(value) => value.clone(),
        _ => raw.to_string(),
    };
    let trimmed = original.trim().to_string();
    let after_wecom = match strip_prefix_ignore_ascii_case(&trimmed, "wecom:") {
        Some(rest) => rest.to_string(),
        None => trimmed.clone(),
    };
    // Python applies ONE `^(user|group):` substitution anchored on the untrimmed
    // post-`wecom:` string, so only one of the two prefixes is removed here.
    let after_user_or_group = match strip_prefix_ignore_ascii_case(&after_wecom, "user:") {
        Some(rest) => rest.to_string(),
        None => match strip_prefix_ignore_ascii_case(&after_wecom, "group:") {
            Some(rest) => rest.to_string(),
            None => after_wecom.clone(),
        },
    };
    after_user_or_group.trim().to_string()
}

/// A real adapter implementation: WeCom over an injected transport seam.
pub struct WeComAdapter {
    transport: Rc<dyn WeComTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
    /// Chat id injected from the outbound, handed to the transport at egress.
    pending_chat_id: RefCell<String>,
}

impl std::fmt::Debug for WeComAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeComAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl WeComAdapter {
    pub fn new(transport: Rc<dyn WeComTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
            pending_chat_id: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }
}

impl Adapter for WeComAdapter {
    fn name(&self) -> &str {
        "wecom"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Websocket
    }

    /// Normalize a literal WeCom message. `msgid` → `message_id`, `from.id` →
    /// `probe_output` through the pinned pure helper, while `chatid`, `msgtype`
    /// and `text.content` are validated here. Field names come from the mirrored
    /// contract row (no values fabricated).
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let message_id = event
            .get("msgid")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("wecom event missing msgid".into()))?
            .to_string();
        let sender = event
            .get("from")
            .and_then(|from| from.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("wecom event missing from.id".into()))?;
        if event.get("chatid").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "wecom event missing chatid".into(),
            ));
        }
        if event.get("msgtype").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "wecom event missing msgtype".into(),
            ));
        }
        let text = event
            .get("text")
            .ok_or_else(|| GatewayError::InvalidEvent("wecom event missing text".into()))?;
        if text.get("content").and_then(Value::as_str).is_none() {
            return Err(GatewayError::InvalidEvent(
                "wecom event missing text.content".into(),
            ));
        }
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "wecom")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: WECOM_ENTRY_HELPER.to_string(),
            probe_output: normalize_wecom_entry(&Value::String(sender.to_string())),
            message_id,
        })
    }

    /// Pure outbound builder: the contract's payload field names decide the shape;
    /// the injected chat id is carried to the transport at `deliver` time (the
    /// WeCom contract payload has no chat-id key).
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        *self.pending_chat_id.borrow_mut() = message.chat_id.clone();
        let mut payload = Map::new();
        for entry in ADAPTER_TABLE.iter().filter(|entry| entry.name == "wecom") {
            for key in entry.payload_fields {
                let value = if CHAT_ID_KEYS.contains(key) {
                    &message.chat_id
                } else {
                    &message.content
                };
                payload.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent("wecom payload missing content".into()))?;
        let chat_id = self.pending_chat_id.borrow().clone();
        self.transport.send_message(&chat_id, &content)
    }
}

// --------------------------------------------------------------------------- #
// Feishu transport seam — the SEVENTH real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for `content` normalization.
pub const FEISHU_NORMALIZER_HELPER: &str =
    "plugins.platforms.feishu.adapter:normalize_feishu_message";

/// Fake websocket transport seam for the Feishu adapter. No implementation opens a
/// socket or talks to a live lark-oapi client. The `msg_type`/`text` pair is the
/// pinned `_build_outbound_payload` result; `chat_id` is injected by the caller.
pub trait FeishuTransport {
    /// Send one message. The production implementation refuses.
    fn send_message(&self, chat_id: &str, msg_type: &str, text: &str) -> Result<(), GatewayError>;
    /// Poll events. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no Feishu client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFeishuTransport;

impl FeishuTransport for NoFeishuTransport {
    fn send_message(
        &self,
        _chat_id: &str,
        _msg_type: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkFeishuTransport {
    sent: RefCell<Vec<(String, String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkFeishuTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(chat_id, msg_type, text)` triple handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String, String)> {
        self.sent.borrow().clone()
    }
}

impl FeishuTransport for SinkFeishuTransport {
    fn send_message(&self, chat_id: &str, msg_type: &str, text: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((chat_id.to_string(), msg_type.to_string(), text.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of the text path of
/// `plugins.platforms.feishu.adapter:normalize_feishu_message`: a JSON object's
/// `text` value (or the raw string when the content is not a JSON object) with
/// Feishu's `@_all` placeholder rewritten to `@all` and the result trimmed. This
/// is byte-exact for the plain-text literal inputs recorded in the fixture;
/// `<at>` mention rendering, post/image/card branches and whitespace collapsing
/// need live adapter objects and are intentionally out of scope. Never fails;
/// never panics.
pub fn normalize_feishu_text_content(raw: &Value) -> String {
    let text = match raw {
        Value::String(value) => value.clone(),
        _ => raw.to_string(),
    };
    let text = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => text,
    };
    text.replace("@_all", "@all").trim().to_string()
}

/// A real adapter implementation: Feishu over an injected transport seam.
pub struct FeishuAdapter {
    transport: Rc<dyn FeishuTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
    /// Chat id injected from the outbound, handed to the transport at egress.
    pending_chat_id: RefCell<String>,
}

impl std::fmt::Debug for FeishuAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeishuAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl FeishuAdapter {
    pub fn new(transport: Rc<dyn FeishuTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
            pending_chat_id: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    fn payload_field(&self, payload: &Value, key: &str) -> Result<String, GatewayError> {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent(format!("feishu payload missing {key}")))
    }
}

impl Adapter for FeishuAdapter {
    fn name(&self) -> &str {
        "feishu"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Websocket
    }

    /// Normalize a literal Feishu message. `message_id` → `message_id`, `content`
    /// → `probe_output` through the pinned pure helper, while `chat_id`, `sender`,
    /// `content_type` and the content's string shape are validated here. Field
    /// names come from the mirrored contract row (no values fabricated). Only the
    /// text path is mirrored; other content types need live adapter objects.
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let message_id = event
            .get("message_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("feishu event missing message_id".into()))?;
        if message_id.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "feishu message_id is empty".into(),
            ));
        }
        let chat_id = event
            .get("chat_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("feishu event missing chat_id".into()))?;
        if chat_id.is_empty() {
            return Err(GatewayError::InvalidEvent("feishu chat_id is empty".into()));
        }
        let sender = event
            .get("sender")
            .ok_or_else(|| GatewayError::InvalidEvent("feishu event missing sender".into()))?;
        if sender.get("id").and_then(Value::as_str).is_none()
            || sender.get("name").and_then(Value::as_str).is_none()
        {
            return Err(GatewayError::InvalidEvent(
                "feishu sender missing id/name".into(),
            ));
        }
        let content_type = event
            .get("content_type")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GatewayError::InvalidEvent("feishu event missing content_type".into())
            })?;
        if content_type.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "feishu content_type is empty".into(),
            ));
        }
        let content = event
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("feishu event missing content".into()))?;
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "feishu")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: FEISHU_NORMALIZER_HELPER.to_string(),
            probe_output: normalize_feishu_text_content(&Value::String(content.to_string())),
            message_id: message_id.to_string(),
        })
    }

    /// Pure outbound builder for the recorded text path: the pinned
    /// `_build_outbound_payload` yields `("text", {"text": content})`, folded here
    /// into `{"msg_type": "text", "text": content}`. The chat id is injected from
    /// the outbound and handed to the transport at `deliver` time (the contract
    /// payload has no chat-id key).
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        *self.pending_chat_id.borrow_mut() = message.chat_id.clone();
        let mut payload = Map::new();
        payload.insert("msg_type".to_string(), Value::String("text".to_string()));
        payload.insert("text".to_string(), Value::String(message.content.clone()));
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let msg_type = self.payload_field(payload, "msg_type")?;
        let text = self.payload_field(payload, "text")?;
        let chat_id = self.pending_chat_id.borrow().clone();
        self.transport.send_message(&chat_id, &msg_type, &text)
    }
}

// --------------------------------------------------------------------------- #
// Relay transport seam — the EIGHTH real adapter in this runtime slice
// --------------------------------------------------------------------------- #

/// Dotted path of the pinned pure helper used for relay wire-event normalization.
pub const RELAY_WIRE_HELPER: &str = "gateway.relay.ws_transport:_event_from_wire";

/// Fake websocket transport seam for the Nous hosted relay adapter. No
/// implementation opens a socket or talks to a live relay service.
pub trait RelayTransport {
    /// Send one text message to a room/recipient. The production implementation refuses.
    fn send_message(&self, chat_id: &str, content: &str) -> Result<(), GatewayError>;
    /// Poll relay events. The production implementation refuses.
    fn get_updates(&self) -> Result<Vec<Value>, GatewayError>;
}

/// Production transport: there is no relay client in this slice — never a fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRelayTransport;

impl RelayTransport for NoRelayTransport {
    fn send_message(&self, _chat_id: &str, _content: &str) -> Result<(), GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Err(GatewayError::NoDeliverySink)
    }
}

/// Replay transport, used by parity tests to observe sends without network I/O.
#[derive(Debug, Default)]
pub struct SinkRelayTransport {
    sent: RefCell<Vec<(String, String)>>,
    updates: RefCell<Vec<Value>>,
}

impl SinkRelayTransport {
    /// Build a replay transport that returns `updates` from `get_updates`.
    pub fn with_updates(updates: Vec<Value>) -> Self {
        Self {
            sent: RefCell::new(Vec::new()),
            updates: RefCell::new(updates),
        }
    }

    /// Every `(chat_id, content)` pair handed to `send_message`, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.borrow().clone()
    }
}

impl RelayTransport for SinkRelayTransport {
    fn send_message(&self, chat_id: &str, content: &str) -> Result<(), GatewayError> {
        self.sent
            .borrow_mut()
            .push((chat_id.to_string(), content.to_string()));
        Ok(())
    }

    fn get_updates(&self) -> Result<Vec<Value>, GatewayError> {
        Ok(self.updates.borrow().clone())
    }
}

/// Pure projection of `gateway.relay.ws_transport:_event_from_wire`'s `text`
/// field for the recorded string literal: a string is carried verbatim (the
/// pinned helper reads `raw.get("text", "")` without trimming), anything else
/// is the empty string. Never fails; never panics.
pub fn normalize_relay_text(raw: &Value) -> String {
    raw.as_str().unwrap_or("").to_string()
}

/// A real adapter implementation: the Nous hosted relay over an injected
/// transport seam.
pub struct RelayAdapter {
    transport: Rc<dyn RelayTransport>,
    profile_scope: String,
    /// Target of the last built outbound, re-checked before every `deliver`.
    pending_target: RefCell<String>,
    /// Recipient/chat id injected from the outbound, handed to the transport at egress.
    pending_chat_id: RefCell<String>,
}

impl std::fmt::Debug for RelayAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayAdapter")
            .field("profile_scope", &self.profile_scope)
            .finish_non_exhaustive()
    }
}

impl RelayAdapter {
    pub fn new(transport: Rc<dyn RelayTransport>, profile_scope: impl Into<String>) -> Self {
        Self {
            transport,
            profile_scope: profile_scope.into(),
            pending_target: RefCell::new(String::new()),
            pending_chat_id: RefCell::new(String::new()),
        }
    }

    /// End-to-end guarded egress: check scope, build the payload, then deliver.
    pub fn dispatch(&self, message: &NormalizedOutbound) -> Result<Value, GatewayError> {
        let payload = self.build_outbound(message);
        self.deliver(&payload)?;
        Ok(payload)
    }

    /// Active profile scope bound at construction (never read from the environment).
    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    fn payload_field(&self, payload: &Value, key: &str) -> Result<String, GatewayError> {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| GatewayError::InvalidEvent(format!("relay payload missing {key}")))
    }
}

impl Adapter for RelayAdapter {
    fn name(&self) -> &str {
        "relay"
    }

    fn transport(&self) -> TransportKind {
        TransportKind::Websocket
    }

    /// Normalize a literal relay wire event. `message_id` → `message_id`, `text`
    /// → `probe_output` through the pinned pure helper, while `message_type` and
    /// `source.chat_id` are validated here. Field names come from the mirrored
    /// contract row (no values fabricated).
    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        let message_id = event
            .get("message_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("relay event missing message_id".into()))?
            .to_string();
        if message_id.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "relay message_id is empty".into(),
            ));
        }
        let text = event
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("relay event missing text".into()))?;
        let message_type = event
            .get("message_type")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("relay event missing message_type".into()))?;
        if message_type.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "relay message_type is empty".into(),
            ));
        }
        let source = event
            .get("source")
            .ok_or_else(|| GatewayError::InvalidEvent("relay event missing source".into()))?;
        let chat_id = source
            .get("chat_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::InvalidEvent("relay source missing chat_id".into()))?;
        if chat_id.is_empty() {
            return Err(GatewayError::InvalidEvent(
                "relay source chat_id is empty".into(),
            ));
        }
        let field_names: Vec<String> = ADAPTER_TABLE
            .iter()
            .find(|entry| entry.name == "relay")
            .map(|entry| {
                entry
                    .message_fields
                    .iter()
                    .map(|field| (*field).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok(NormalizedInbound {
            adapter: self.name().to_string(),
            transport: self.transport().as_str().to_string(),
            field_names,
            probe_helper: RELAY_WIRE_HELPER.to_string(),
            probe_output: normalize_relay_text(&Value::String(text.to_string())),
            message_id,
        })
    }

    /// Pure outbound builder: the contract's payload field names decide the
    /// shape — `chat_id` carries the injected recipient id, every other field
    /// carries the text (deterministic stand-in for the relay `_draft_frame`
    /// fields). The chat id is handed to the transport at `deliver` time.
    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        *self.pending_target.borrow_mut() = message.target_profile.clone();
        *self.pending_chat_id.borrow_mut() = message.chat_id.clone();
        let mut payload = Map::new();
        for entry in ADAPTER_TABLE.iter().filter(|entry| entry.name == "relay") {
            for key in entry.payload_fields {
                let value = if CHAT_ID_KEYS.contains(key) {
                    &message.chat_id
                } else {
                    &message.content
                };
                payload.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        Value::Object(payload)
    }

    /// Re-check the injected profile scope before reaching the transport, so no
    /// delivery path can bypass [`is_delivery_allowed`].
    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        let target = self.pending_target.borrow().clone();
        if !is_delivery_allowed(self.name(), &target, &self.profile_scope) {
            return Err(GatewayError::CrossProfileDelivery {
                adapter: self.name().to_string(),
                target,
                active: self.profile_scope.clone(),
            });
        }
        let chat_id = self.payload_field(payload, "chat_id")?;
        let content = self.payload_field(payload, "content")?;
        self.transport.send_message(&chat_id, &content)
    }
}

/// Which concrete implementation a contract row maps to at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSelection {
    /// The generic contract adapter (probe-only mirror).
    Contract,
    /// The real Telegram adapter over its transport seam.
    Telegram,
    /// The real Discord adapter over its transport seam.
    Discord,
    /// The real Slack adapter over its transport seam.
    Slack,
    /// The real Matrix adapter over its transport seam.
    Matrix,
    /// The real WhatsApp adapter over its transport seam.
    WhatsApp,
    /// The real WeCom adapter over its transport seam.
    WeCom,
    /// The real Feishu adapter over its transport seam.
    Feishu,
    /// The real Relay adapter over its transport seam.
    Relay,
}

/// One row of the table-driven runtime selection. Telegram is first (as in the
/// original slice); Discord and Slack follow for their `websocket` rows, then
/// Matrix for its `http` row, then WhatsApp (`http`), WeCom (`websocket`),
/// Feishu (`websocket`) and Relay (`websocket`). Order here also fixes the order
/// in which real adapters are wired into the router (Relay stays last, so the
/// mirrored 8-row `names()` order is unchanged).
pub struct SelectionEntry {
    pub transport: &'static str,
    pub name: &'static str,
    pub selection: RuntimeSelection,
}

pub static RUNTIME_SELECTION: &[SelectionEntry] = &[
    SelectionEntry {
        transport: "http",
        name: "telegram",
        selection: RuntimeSelection::Telegram,
    },
    SelectionEntry {
        transport: "websocket",
        name: "discord",
        selection: RuntimeSelection::Discord,
    },
    SelectionEntry {
        transport: "websocket",
        name: "slack",
        selection: RuntimeSelection::Slack,
    },
    SelectionEntry {
        transport: "http",
        name: "matrix",
        selection: RuntimeSelection::Matrix,
    },
    SelectionEntry {
        transport: "http",
        name: "whatsapp",
        selection: RuntimeSelection::WhatsApp,
    },
    SelectionEntry {
        transport: "websocket",
        name: "wecom",
        selection: RuntimeSelection::WeCom,
    },
    SelectionEntry {
        transport: "websocket",
        name: "feishu",
        selection: RuntimeSelection::Feishu,
    },
    SelectionEntry {
        transport: "websocket",
        name: "relay",
        selection: RuntimeSelection::Relay,
    },
];

fn select_runtime(entry: &AdapterEntry) -> RuntimeSelection {
    for candidate in RUNTIME_SELECTION {
        if candidate.transport == entry.transport && candidate.name == entry.name {
            return candidate.selection;
        }
    }
    RuntimeSelection::Contract
}

/// The generic contract mirror or one of the eight real transport adapters.
pub enum RuntimeAdapter {
    Contract(ContractAdapter),
    Telegram(TelegramAdapter),
    Discord(DiscordAdapter),
    Slack(SlackAdapter),
    Matrix(MatrixAdapter),
    WhatsApp(WhatsAppAdapter),
    WeCom(WeComAdapter),
    Feishu(FeishuAdapter),
    Relay(RelayAdapter),
}

impl std::fmt::Debug for RuntimeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Contract(adapter) => f.debug_tuple("Contract").field(adapter).finish(),
            Self::Telegram(adapter) => f.debug_tuple("Telegram").field(adapter).finish(),
            Self::Discord(adapter) => f.debug_tuple("Discord").field(adapter).finish(),
            Self::Slack(adapter) => f.debug_tuple("Slack").field(adapter).finish(),
            Self::Matrix(adapter) => f.debug_tuple("Matrix").field(adapter).finish(),
            Self::WhatsApp(adapter) => f.debug_tuple("WhatsApp").field(adapter).finish(),
            Self::WeCom(adapter) => f.debug_tuple("WeCom").field(adapter).finish(),
            Self::Feishu(adapter) => f.debug_tuple("Feishu").field(adapter).finish(),
            Self::Relay(adapter) => f.debug_tuple("Relay").field(adapter).finish(),
        }
    }
}

impl Adapter for RuntimeAdapter {
    fn name(&self) -> &str {
        match self {
            Self::Contract(adapter) => adapter.name(),
            Self::Telegram(adapter) => adapter.name(),
            Self::Discord(adapter) => adapter.name(),
            Self::Slack(adapter) => adapter.name(),
            Self::Matrix(adapter) => adapter.name(),
            Self::WhatsApp(adapter) => adapter.name(),
            Self::WeCom(adapter) => adapter.name(),
            Self::Feishu(adapter) => adapter.name(),
            Self::Relay(adapter) => adapter.name(),
        }
    }

    fn transport(&self) -> TransportKind {
        match self {
            Self::Contract(adapter) => adapter.transport(),
            Self::Telegram(adapter) => adapter.transport(),
            Self::Discord(adapter) => adapter.transport(),
            Self::Slack(adapter) => adapter.transport(),
            Self::Matrix(adapter) => adapter.transport(),
            Self::WhatsApp(adapter) => adapter.transport(),
            Self::WeCom(adapter) => adapter.transport(),
            Self::Feishu(adapter) => adapter.transport(),
            Self::Relay(adapter) => adapter.transport(),
        }
    }

    fn normalize_inbound(&self, event: &Value) -> Result<NormalizedInbound, GatewayError> {
        match self {
            Self::Contract(adapter) => adapter.normalize_inbound(event),
            Self::Telegram(adapter) => adapter.normalize_inbound(event),
            Self::Discord(adapter) => adapter.normalize_inbound(event),
            Self::Slack(adapter) => adapter.normalize_inbound(event),
            Self::Matrix(adapter) => adapter.normalize_inbound(event),
            Self::WhatsApp(adapter) => adapter.normalize_inbound(event),
            Self::WeCom(adapter) => adapter.normalize_inbound(event),
            Self::Feishu(adapter) => adapter.normalize_inbound(event),
            Self::Relay(adapter) => adapter.normalize_inbound(event),
        }
    }

    fn build_outbound(&self, message: &NormalizedOutbound) -> Value {
        match self {
            Self::Contract(adapter) => adapter.build_outbound(message),
            Self::Telegram(adapter) => adapter.build_outbound(message),
            Self::Discord(adapter) => adapter.build_outbound(message),
            Self::Slack(adapter) => adapter.build_outbound(message),
            Self::Matrix(adapter) => adapter.build_outbound(message),
            Self::WhatsApp(adapter) => adapter.build_outbound(message),
            Self::WeCom(adapter) => adapter.build_outbound(message),
            Self::Feishu(adapter) => adapter.build_outbound(message),
            Self::Relay(adapter) => adapter.build_outbound(message),
        }
    }

    fn deliver(&self, payload: &Value) -> Result<(), GatewayError> {
        match self {
            Self::Contract(adapter) => adapter.deliver(payload),
            Self::Telegram(adapter) => adapter.deliver(payload),
            Self::Discord(adapter) => adapter.deliver(payload),
            Self::Slack(adapter) => adapter.deliver(payload),
            Self::Matrix(adapter) => adapter.deliver(payload),
            Self::WhatsApp(adapter) => adapter.deliver(payload),
            Self::WeCom(adapter) => adapter.deliver(payload),
            Self::Feishu(adapter) => adapter.deliver(payload),
            Self::Relay(adapter) => adapter.deliver(payload),
        }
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
    if input.as_array().is_none() {
        return Err(invalid("slack_blocks"));
    }
    Ok(normalize_slack_text(input))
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
/// The projection itself lives in the public [`normalize_feishu_text_content`]
/// helper shared with the real `FeishuAdapter`; only the probe's input-shape error
/// stays here so the recorded contract path is unchanged.
fn probe_feishu_text(input: &Value) -> Result<String, GatewayError> {
    let raw = input.as_str().ok_or_else(|| invalid("feishu_text"))?;
    Ok(normalize_feishu_text_content(&Value::String(
        raw.to_string(),
    )))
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
    adapters: Vec<RuntimeAdapter>,
    profile_scope: String,
}

impl Router {
    pub fn new(profile_scope: impl Into<String>, sink: Rc<dyn DeliverySink>) -> Self {
        let adapters = ADAPTER_TABLE
            .iter()
            .map(|entry| {
                RuntimeAdapter::Contract(ContractAdapter {
                    entry,
                    sink: Rc::clone(&sink),
                })
            })
            .collect();
        Self {
            adapters,
            profile_scope: profile_scope.into(),
        }
    }

    /// Backward-compatible wiring helper: the original four real transports.
    /// Delegates to [`Router::with_all_transports`] with no WhatsApp/WeCom seam.
    fn with_transports(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram: Option<Rc<dyn TelegramTransport>>,
        discord: Option<Rc<dyn DiscordTransport>>,
        slack: Option<Rc<dyn SlackTransport>>,
        matrix: Option<Rc<dyn MatrixTransport>>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            telegram,
            discord,
            slack,
            matrix,
            None,
            None,
        )
    }

    /// Build a router wiring whichever of the original six real transports are
    /// supplied. Delegates to [`Router::with_feishu_and_all_transports`] with no
    /// Feishu seam, so every existing constructor's behaviour is unchanged.
    #[allow(clippy::too_many_arguments)] // six optional transport seams + scope + sink
    fn with_all_transports(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram: Option<Rc<dyn TelegramTransport>>,
        discord: Option<Rc<dyn DiscordTransport>>,
        slack: Option<Rc<dyn SlackTransport>>,
        matrix: Option<Rc<dyn MatrixTransport>>,
        whatsapp: Option<Rc<dyn WhatsAppTransport>>,
        wecom: Option<Rc<dyn WeComTransport>>,
    ) -> Self {
        Self::with_feishu_and_all_transports(
            profile_scope,
            sink,
            telegram,
            discord,
            slack,
            matrix,
            whatsapp,
            wecom,
            None,
        )
    }

    /// Build a router wiring whichever of the first seven real transports are
    /// supplied. Delegates to [`Router::with_relay_and_all_transports`] with no
    /// Relay seam, so every pre-Relay constructor's behaviour is unchanged.
    #[allow(clippy::too_many_arguments)] // seven optional transport seams + scope + sink
    fn with_feishu_and_all_transports(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram: Option<Rc<dyn TelegramTransport>>,
        discord: Option<Rc<dyn DiscordTransport>>,
        slack: Option<Rc<dyn SlackTransport>>,
        matrix: Option<Rc<dyn MatrixTransport>>,
        whatsapp: Option<Rc<dyn WhatsAppTransport>>,
        wecom: Option<Rc<dyn WeComTransport>>,
        feishu: Option<Rc<dyn FeishuTransport>>,
    ) -> Self {
        Self::with_relay_and_all_transports(
            profile_scope,
            sink,
            telegram,
            discord,
            slack,
            matrix,
            whatsapp,
            wecom,
            feishu,
            None,
        )
    }

    /// Build a router wiring whichever real transports are supplied, including
    /// the eighth (Relay). The 8-adapter contract mirror and its field-name table
    /// stay intact: a selected row whose transport is absent falls back to the
    /// generic contract adapter. Selection and wiring order are table-driven via
    /// [`RUNTIME_SELECTION`] (Telegram, Discord, Slack, Matrix, WhatsApp, WeCom,
    /// Feishu, then Relay).
    #[allow(clippy::too_many_arguments)] // eight optional transport seams + scope + sink
    fn with_relay_and_all_transports(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram: Option<Rc<dyn TelegramTransport>>,
        discord: Option<Rc<dyn DiscordTransport>>,
        slack: Option<Rc<dyn SlackTransport>>,
        matrix: Option<Rc<dyn MatrixTransport>>,
        whatsapp: Option<Rc<dyn WhatsAppTransport>>,
        wecom: Option<Rc<dyn WeComTransport>>,
        feishu: Option<Rc<dyn FeishuTransport>>,
        relay: Option<Rc<dyn RelayTransport>>,
    ) -> Self {
        let profile_scope = profile_scope.into();
        let adapters = ADAPTER_TABLE
            .iter()
            .filter(|entry| select_runtime(entry) == RuntimeSelection::Telegram)
            .chain(
                ADAPTER_TABLE
                    .iter()
                    .filter(|entry| select_runtime(entry) == RuntimeSelection::Discord),
            )
            .chain(
                ADAPTER_TABLE
                    .iter()
                    .filter(|entry| select_runtime(entry) == RuntimeSelection::Slack),
            )
            .chain(
                ADAPTER_TABLE
                    .iter()
                    .filter(|entry| select_runtime(entry) == RuntimeSelection::Matrix),
            )
            // New slices are placed here only when a seam is actually wired. With
            // no seam supplied their rows stay in the trailing Contract chain,
            // preserving the exact legacy ordering asserted by the earlier tests.
            .chain(ADAPTER_TABLE.iter().filter(|entry| {
                whatsapp.is_some() && select_runtime(entry) == RuntimeSelection::WhatsApp
            }))
            .chain(ADAPTER_TABLE.iter().filter(|entry| {
                wecom.is_some() && select_runtime(entry) == RuntimeSelection::WeCom
            }))
            .chain(ADAPTER_TABLE.iter().filter(|entry| {
                feishu.is_some() && select_runtime(entry) == RuntimeSelection::Feishu
            }))
            .chain(ADAPTER_TABLE.iter().filter(|entry| {
                relay.is_some() && select_runtime(entry) == RuntimeSelection::Relay
            }))
            .chain(ADAPTER_TABLE.iter().filter(|entry| {
                let selection = select_runtime(entry);
                selection == RuntimeSelection::Contract
                    || (selection == RuntimeSelection::WhatsApp && whatsapp.is_none())
                    || (selection == RuntimeSelection::WeCom && wecom.is_none())
                    || (selection == RuntimeSelection::Feishu && feishu.is_none())
                    || (selection == RuntimeSelection::Relay && relay.is_none())
            }))
            .map(|entry| match select_runtime(entry) {
                RuntimeSelection::Telegram => match &telegram {
                    Some(transport) => RuntimeAdapter::Telegram(TelegramAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::Discord => match &discord {
                    Some(transport) => RuntimeAdapter::Discord(DiscordAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::Slack => match &slack {
                    Some(transport) => RuntimeAdapter::Slack(SlackAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::Matrix => match &matrix {
                    Some(transport) => RuntimeAdapter::Matrix(MatrixAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::WhatsApp => match &whatsapp {
                    Some(transport) => RuntimeAdapter::WhatsApp(WhatsAppAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::WeCom => match &wecom {
                    Some(transport) => RuntimeAdapter::WeCom(WeComAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::Feishu => match &feishu {
                    Some(transport) => RuntimeAdapter::Feishu(FeishuAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::Relay => match &relay {
                    Some(transport) => RuntimeAdapter::Relay(RelayAdapter::new(
                        Rc::clone(transport),
                        profile_scope.clone(),
                    )),
                    None => RuntimeAdapter::Contract(ContractAdapter {
                        entry,
                        sink: Rc::clone(&sink),
                    }),
                },
                RuntimeSelection::Contract => RuntimeAdapter::Contract(ContractAdapter {
                    entry,
                    sink: Rc::clone(&sink),
                }),
            })
            .collect();
        Self {
            adapters,
            profile_scope,
        }
    }

    /// Build a router whose first adapter is the real Telegram adapter over `transport`.
    /// The 8-adapter contract mirror stays intact; the unselected Discord row remains
    /// a generic contract adapter. Selection is table-driven via [`RUNTIME_SELECTION`].
    pub fn with_telegram(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn TelegramTransport>,
    ) -> Self {
        Self::with_transports(profile_scope, sink, Some(transport), None, None, None)
    }

    /// Build a router wiring the real Discord adapter over `transport` for the
    /// `websocket` / `discord` row. The 8-adapter contract mirror stays intact and the
    /// Telegram path is unchanged (its row remains a generic contract adapter here).
    pub fn with_discord(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn DiscordTransport>,
    ) -> Self {
        Self::with_transports(profile_scope, sink, None, Some(transport), None, None)
    }

    /// Wire both real adapters at once (Telegram first, then Discord). Slack and
    /// Matrix stay generic contract adapters here, so behaviour is unchanged.
    pub fn with_telegram_and_discord(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        discord_transport: Rc<dyn DiscordTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            Some(discord_transport),
            None,
            None,
        )
    }

    /// Build a router wiring the real Slack adapter over `transport` for the
    /// `websocket` / `slack` row. The 8-adapter contract mirror stays intact and the
    /// Telegram/Discord paths are unchanged (their rows remain generic contract
    /// adapters here).
    pub fn with_slack(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn SlackTransport>,
    ) -> Self {
        Self::with_transports(profile_scope, sink, None, None, Some(transport), None)
    }

    /// Wire Telegram and Slack together (Telegram first, then Slack).
    pub fn with_telegram_and_slack(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        slack_transport: Rc<dyn SlackTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            None,
            Some(slack_transport),
            None,
        )
    }

    /// Wire Discord and Slack together (Discord first, then Slack).
    pub fn with_discord_and_slack(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        discord_transport: Rc<dyn DiscordTransport>,
        slack_transport: Rc<dyn SlackTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            None,
            Some(discord_transport),
            Some(slack_transport),
            None,
        )
    }

    /// Wire all three original real adapters at once (Telegram, Discord, then Slack).
    /// Matrix stays a generic contract adapter here, so behaviour is unchanged.
    pub fn with_telegram_discord_and_slack(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        discord_transport: Rc<dyn DiscordTransport>,
        slack_transport: Rc<dyn SlackTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            Some(discord_transport),
            Some(slack_transport),
            None,
        )
    }

    /// Build a router wiring the real Matrix adapter over `transport` for the
    /// `http` / `matrix` row. The 8-adapter contract mirror stays intact and the
    /// Telegram/Discord/Slack paths are unchanged (their rows remain generic
    /// contract adapters here).
    pub fn with_matrix(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn MatrixTransport>,
    ) -> Self {
        Self::with_transports(profile_scope, sink, None, None, None, Some(transport))
    }

    /// Wire Telegram and Matrix together (Telegram first, then Matrix).
    pub fn with_telegram_and_matrix(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        matrix_transport: Rc<dyn MatrixTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            None,
            None,
            Some(matrix_transport),
        )
    }

    /// Wire Discord and Matrix together (Discord first, then Matrix).
    pub fn with_discord_and_matrix(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        discord_transport: Rc<dyn DiscordTransport>,
        matrix_transport: Rc<dyn MatrixTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            None,
            Some(discord_transport),
            None,
            Some(matrix_transport),
        )
    }

    /// Wire Slack and Matrix together (Slack first, then Matrix).
    pub fn with_slack_and_matrix(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        slack_transport: Rc<dyn SlackTransport>,
        matrix_transport: Rc<dyn MatrixTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            None,
            None,
            Some(slack_transport),
            Some(matrix_transport),
        )
    }

    /// Wire all four real adapters at once (Telegram, Discord, Slack, then Matrix).
    pub fn with_telegram_discord_slack_and_matrix(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        discord_transport: Rc<dyn DiscordTransport>,
        slack_transport: Rc<dyn SlackTransport>,
        matrix_transport: Rc<dyn MatrixTransport>,
    ) -> Self {
        Self::with_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            Some(discord_transport),
            Some(slack_transport),
            Some(matrix_transport),
        )
    }

    /// Build a router wiring the real WhatsApp adapter over `transport` for the
    /// `http` / `whatsapp` row. The 8-adapter contract mirror stays intact and all
    /// earlier paths are unchanged (their rows remain generic contract adapters here).
    pub fn with_whatsapp(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn WhatsAppTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            None,
            Some(transport),
            None,
        )
    }

    /// Build a router wiring the real WeCom adapter over `transport` for the
    /// `websocket` / `wecom` row. Earlier paths are unchanged here.
    pub fn with_wecom(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            None,
            None,
            Some(transport),
        )
    }

    /// Build a router wiring the real Feishu adapter over `transport` for the
    /// `websocket` / `feishu` row. The 8-adapter contract mirror stays intact and
    /// all six earlier paths are unchanged (their rows remain generic contract
    /// adapters here). No socket, credential or live Feishu SDK is used.
    pub fn with_feishu(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn FeishuTransport>,
    ) -> Self {
        Self::with_feishu_and_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(transport),
        )
    }

    /// Build a router wiring the real Relay adapter over `transport` for the
    /// `websocket` / `relay` row. The 8-adapter contract mirror stays intact and
    /// all seven earlier paths are unchanged (their rows remain generic contract
    /// adapters here). No hosted-relay socket, credential or live service is used.
    pub fn with_relay(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        transport: Rc<dyn RelayTransport>,
    ) -> Self {
        Self::with_relay_and_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(transport),
        )
    }

    /// Wire WhatsApp and WeCom together, in that order.
    pub fn with_whatsapp_and_wecom(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        whatsapp_transport: Rc<dyn WhatsAppTransport>,
        wecom_transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            None,
            Some(whatsapp_transport),
            Some(wecom_transport),
        )
    }

    /// Wire Telegram and WhatsApp together.
    pub fn with_telegram_and_whatsapp(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        whatsapp_transport: Rc<dyn WhatsAppTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            None,
            None,
            None,
            Some(whatsapp_transport),
            None,
        )
    }

    /// Wire Discord and WhatsApp together.
    pub fn with_discord_and_whatsapp(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        discord_transport: Rc<dyn DiscordTransport>,
        whatsapp_transport: Rc<dyn WhatsAppTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            Some(discord_transport),
            None,
            None,
            Some(whatsapp_transport),
            None,
        )
    }

    /// Wire Slack and WhatsApp together.
    pub fn with_slack_and_whatsapp(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        slack_transport: Rc<dyn SlackTransport>,
        whatsapp_transport: Rc<dyn WhatsAppTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            Some(slack_transport),
            None,
            Some(whatsapp_transport),
            None,
        )
    }

    /// Wire Matrix and WhatsApp together.
    pub fn with_matrix_and_whatsapp(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        matrix_transport: Rc<dyn MatrixTransport>,
        whatsapp_transport: Rc<dyn WhatsAppTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            Some(matrix_transport),
            Some(whatsapp_transport),
            None,
        )
    }

    /// Wire Telegram and WeCom together.
    pub fn with_telegram_and_wecom(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        wecom_transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            None,
            None,
            None,
            None,
            Some(wecom_transport),
        )
    }

    /// Wire Discord and WeCom together.
    pub fn with_discord_and_wecom(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        discord_transport: Rc<dyn DiscordTransport>,
        wecom_transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            Some(discord_transport),
            None,
            None,
            None,
            Some(wecom_transport),
        )
    }

    /// Wire Slack and WeCom together.
    pub fn with_slack_and_wecom(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        slack_transport: Rc<dyn SlackTransport>,
        wecom_transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            Some(slack_transport),
            None,
            None,
            Some(wecom_transport),
        )
    }

    /// Wire Matrix and WeCom together.
    pub fn with_matrix_and_wecom(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        matrix_transport: Rc<dyn MatrixTransport>,
        wecom_transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            None,
            None,
            None,
            Some(matrix_transport),
            None,
            Some(wecom_transport),
        )
    }

    /// Wire all six original real adapters at once (Telegram, Discord, Slack,
    /// Matrix, WhatsApp, then WeCom), in [`RUNTIME_SELECTION`] order. Feishu is
    /// deliberately not included here — use [`Router::with_feishu`] — so this
    /// constructor's wiring is unchanged.
    #[allow(clippy::too_many_arguments)] // six transport seams + scope + sink
    pub fn with_all_real_adapters(
        profile_scope: impl Into<String>,
        sink: Rc<dyn DeliverySink>,
        telegram_transport: Rc<dyn TelegramTransport>,
        discord_transport: Rc<dyn DiscordTransport>,
        slack_transport: Rc<dyn SlackTransport>,
        matrix_transport: Rc<dyn MatrixTransport>,
        whatsapp_transport: Rc<dyn WhatsAppTransport>,
        wecom_transport: Rc<dyn WeComTransport>,
    ) -> Self {
        Self::with_all_transports(
            profile_scope,
            sink,
            Some(telegram_transport),
            Some(discord_transport),
            Some(slack_transport),
            Some(matrix_transport),
            Some(whatsapp_transport),
            Some(wecom_transport),
        )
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

    pub fn adapter(&self, name: &str) -> Result<&RuntimeAdapter, GatewayError> {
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

    /// Guarded end-to-end egress through the router: scope check + payload build +
    /// delivery in one call. With any `Router::with_*` real-transport constructor
    /// this reaches the wired transport seam; no network I/O is performed.
    pub fn dispatch_outbound(
        &self,
        adapter: &str,
        message: &NormalizedOutbound,
    ) -> Result<Value, GatewayError> {
        let payload = self.route_outbound(adapter, message)?;
        self.deliver(adapter, &payload)?;
        Ok(payload)
    }
}
