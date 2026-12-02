// Live, fail-closed QQBOT platform adapter transport shell for the Rust native
// gateway. This is the Rust counterpart of `plugins/platforms/qqbot/adapter.py`
// at the ingress/egress boundary only. It is NOT a WebSocket client, an OAuth
// engine, a REST client or a delivery mechanism.
//
// Shape of the shell:
// - Every admission decision is delegated to the pure core in
//   `gateway_qqbot.rs` (`QQFacts::from_value` + `gateway_qqbot::decide`, one call
//   per verdict kind). This module reads no environment, socket, clock,
//   filesystem or secret store; all facts are injected by the host as a
//   `serde_json::Value` (either a QQ WS event `{"op":..,"t":..,"d":{..}}` or an
//   already normalized flat fact bundle with the `rt_/az_/id_/..` keys).
// - The impure edge is exactly ONE seam: `QqbotTransport`. The adapter only
//   ever calls send_message / send_media / resolve_guild / validate_intent on a
//   transport injected at construction. There is no default client and no fake
//   success: with no transport every operation that would touch the wire
//   refuses closed.
// - All config is injected through `QqbotConfig` (bot id, app id, guild/channel/
//   group/user allowlists, bound profile, caps, message types and WS intents).
//   Nothing here resolves a profile from process globals; the host binds the
//   owning profile scope before constructing.
// - Authoritative config REPLACES the corresponding fields of the injected
//   facts before `decide` runs: a forged `*_known`, `profile_bound`,
//   `transport_profile`, allowlist or bot stamp in a raw event cannot widen
//   admission. An unbound profile, an unknown channel/guild, an unknown user, a
//   wrong-bot stamp, a disabled intent and a missing transport all fail closed.
// - No emitted error or refusal carries a raw event, message body, channel,
//   guild, user, app id or secret marker: errors are a closed vocabulary of
//   static sentences and raw identifiers are consumed only inside comparisons.
//   The `secret_marker` field of an injected fact bundle is never copied.
//
// HOST WIRING (done by the parent, not here):
// * declare `pub mod live_qqbot_adapter;` in `src/lib.rs`;
// * construct a `QqbotAdapter` with a real `QqbotTransport` whose methods own
//   the QQ Bot gateway/REST client, its token and its message-seq counter;
// * normalize each SDK callback (`C2C_MESSAGE_CREATE`, `GROUP_AT_MESSAGE_CREATE`,
//   `GUILD_MESSAGE_CREATE`, `GUILD_AT_MESSAGE_CREATE`, `DIRECT_MESSAGE_CREATE`,
//   plus READY/RESUMED/heartbeat/interaction side events) as a `Value` and call
//   `handle_event` from the owning profile's bound activity scope;
// * drive admitted `InboundEvent`s into the turn and call `dispatch` for egress.
//
// E2E seam: this build cannot run cargo, so the parent compiles and wires. Until
// then the module is inert: no frame, socket or HTTP request is produced by any
// code path outside an explicit host call.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_qqbot::{self, GatewayVerdict, QQFacts};

// Adapter identity. Labels only, not live client declarations.
pub const ADAPTER_NAME: &str = "qqbot";
pub const TRANSPORT_LABEL: &str = "gateway+rest";
// Bounded number of outbound text chunks per dispatch.
pub const DEFAULT_MAX_CHUNKS: usize = 8;
// Maximum admitted allowlist entries; anything past this is ignored.
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;

// QQ Bot WS intent bits (the sum is `gateway_qqbot::QQ_INTENTS`).
pub const INTENT_C2C_GROUP: i64 = 1 << 25;
pub const INTENT_GUILD: i64 = 1 << 30;
pub const INTENT_DIRECT: i64 = 1 << 12;
pub const INTENT_INTERACTION: i64 = 1 << 26;

// --------------------------------------------------------------------------- //
// Closed error vocabulary (never carries a raw event, identifier or secret)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QqbotError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    UnauthorizedGuild,
    UnauthorizedChannel,
    UnauthorizedUser,
    WrongBot,
    IntentDisabled,
    MalformedEvent,
    PayloadTooLarge,
    UnsupportedMedia,
    Declined,
    SendFailed,
}

impl QqbotError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::UnauthorizedGuild => "unauthorized_guild",
            Self::UnauthorizedChannel => "unauthorized_channel",
            Self::UnauthorizedUser => "unauthorized_user",
            Self::WrongBot => "wrong_bot",
            Self::IntentDisabled => "intent_disabled",
            Self::MalformedEvent => "malformed_event",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnsupportedMedia => "unsupported_media",
            Self::Declined => "declined",
            Self::SendFailed => "send_failed",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: QQ Bot transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: QQ Bot bot identity is not configured",
            Self::UnauthorizedGuild => "refused: guild is not allowlisted",
            Self::UnauthorizedChannel => "refused: channel is not allowlisted",
            Self::UnauthorizedUser => "refused: sender is not authorized",
            Self::WrongBot => "refused: delivery bot differs from the receiving bot",
            Self::IntentDisabled => "refused: event is not enabled by the identified intents",
            Self::MalformedEvent => "refused: QQ Bot event is malformed",
            Self::PayloadTooLarge => "refused: payload exceeds the configured cap",
            Self::UnsupportedMedia => "refused: media is not supported on this chat type",
            Self::Declined => "refused: event declined by admission policy",
            Self::SendFailed => "refused: QQ Bot transport rejected the operation",
        }
    }
}

impl std::fmt::Display for QqbotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for QqbotError {}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected client. No implementation opens a socket.
// --------------------------------------------------------------------------- //

pub trait QqbotTransport {
    // POST one already-shaped text/markdown body to the core-resolved REST path.
    fn send_message(&self, path: &str, body: &Value) -> Result<(), QqbotError>;
    // POST a RichMedia body (msg_type=7) to the core-resolved REST path.
    fn send_media(&self, path: &str, body: &Value) -> Result<(), QqbotError>;
    // Resolve/validate the owning guild for a channel. Ok(None) means unknown.
    fn resolve_guild(&self, guild_id: &str, channel_id: &str)
    -> Result<Option<String>, QqbotError>;
    // Live confirmation that the identified WS intents enable this event type.
    fn validate_intent(&self, event: &str) -> bool;
}

// --------------------------------------------------------------------------- //
// Explicit injected config, caps and bounds
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QqbotCaps {
    pub max_message_length: usize,
    pub dedup_window_seconds: i64,
    pub dedup_max_size: i64,
    pub max_chunks: usize,
}

impl QqbotCaps {
    // Bounded defaults mirror the pinned Python adapter / pure core constants.
    pub fn bounded() -> Self {
        Self {
            max_message_length: gateway_qqbot::QQ_MAX_MESSAGE_LENGTH as usize,
            dedup_window_seconds: gateway_qqbot::QQ_DEDUP_WINDOW_SECONDS,
            dedup_max_size: gateway_qqbot::QQ_DEDUP_MAX_SIZE,
            max_chunks: DEFAULT_MAX_CHUNKS,
        }
    }
}

impl Default for QqbotCaps {
    fn default() -> Self {
        Self::bounded()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QqbotMsgTypes {
    pub text: i64,
    pub markdown: i64,
    pub media: i64,
    pub input_notify: i64,
}

impl QqbotMsgTypes {
    pub fn bounded() -> Self {
        Self {
            text: gateway_qqbot::QQ_MSG_TYPE_TEXT,
            markdown: gateway_qqbot::QQ_MSG_TYPE_MARKDOWN,
            media: gateway_qqbot::QQ_MSG_TYPE_MEDIA,
            input_notify: gateway_qqbot::QQ_MSG_TYPE_INPUT_NOTIFY,
        }
    }
}

impl Default for QqbotMsgTypes {
    fn default() -> Self {
        Self::bounded()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QqbotConfig {
    pub bot_id: String,
    pub app_id: String,
    pub profile: String,
    pub allowed_guilds: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub allowed_groups: Vec<String>,
    pub allowed_users: Vec<String>,
    // Explicit operator opt-in. Empty allowlists admit nobody by default.
    pub allow_all_users: bool,
    pub route_enabled: bool,
    pub intents: i64,
    pub caps: QqbotCaps,
    pub msg_types: QqbotMsgTypes,
}

impl QqbotConfig {
    pub fn new(
        bot_id: impl Into<String>,
        app_id: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        Self {
            bot_id: bot_id.into(),
            app_id: app_id.into(),
            profile: profile.into(),
            allowed_guilds: Vec::new(),
            allowed_channels: Vec::new(),
            allowed_groups: Vec::new(),
            allowed_users: Vec::new(),
            allow_all_users: false,
            route_enabled: true,
            intents: gateway_qqbot::QQ_INTENTS,
            caps: QqbotCaps::bounded(),
            msg_types: QqbotMsgTypes::bounded(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Pure helpers: string reads, allowlists, event/scene and intent derivation
// --------------------------------------------------------------------------- //

fn string(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn bool_at(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn int_at(raw: &Value, key: &str) -> i64 {
    raw.get(key)
        .and_then(Value::as_i64)
        .or_else(|| raw.get(key).and_then(Value::as_u64).map(|n| n as i64))
        .unwrap_or(0)
}

fn first_text(raw: &Value, keys: &[&str]) -> String {
    for key in keys {
        let value = string(raw, key);
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

fn object_at<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw.get(key).filter(|value| value.is_object())
}

fn contains_allow(list: &[String], candidate: &str) -> bool {
    let needle = candidate.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    list.iter().take(MAX_ALLOWLIST_ENTRIES).any(|entry| {
        let cleaned = entry.trim().to_ascii_lowercase();
        cleaned == "*" || cleaned == needle
    })
}

fn coerce_allow(raw: &[String]) -> Vec<String> {
    let mut values: Vec<String> = raw
        .iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

fn flat_facts_present(raw: &Value) -> bool {
    raw.get("rt_event").is_some()
        || raw.get("id_chat_id").is_some()
        || raw.get("az_scope").is_some()
}

fn scene_for_event(event: &str) -> String {
    match event {
        "C2C_MESSAGE_CREATE" => String::from("c2c"),
        "GROUP_AT_MESSAGE_CREATE" => String::from("group"),
        "GUILD_MESSAGE_CREATE" | "GUILD_AT_MESSAGE_CREATE" | "DIRECT_MESSAGE_CREATE" => {
            String::from("guild")
        }
        _ => String::from("unknown"),
    }
}

fn intent_for_event(event: &str) -> i64 {
    match event {
        "C2C_MESSAGE_CREATE" | "GROUP_AT_MESSAGE_CREATE" => INTENT_C2C_GROUP,
        "GUILD_MESSAGE_CREATE" | "GUILD_AT_MESSAGE_CREATE" => INTENT_GUILD,
        "DIRECT_MESSAGE_CREATE" => INTENT_DIRECT,
        "INTERACTION_CREATE" => INTENT_INTERACTION,
        _ => 0,
    }
}

fn is_inbound_event(event: &str) -> bool {
    gateway_qqbot::QQ_INBOUND_EVENTS.contains(&event)
}

// Mirror of the pure core's `command_decision` slash-name extraction. The
// admitted (already mention-stripped) text is the only value this reads.
fn command_name(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return String::new();
    }
    let rest = &trimmed[1..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    rest[..end].to_string()
}

// --------------------------------------------------------------------------- //
// One normalized view of an injected event. No value is read from the process.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
struct EventView {
    op: i64,
    event_type: String,
    scene: String,
    message_id: String,
    chat_id: String,
    chat_type: String,
    user_id: String,
    user_name: String,
    guild_id: String,
    channel_id: String,
    content: String,
    author_is_bot: bool,
    has_slash: bool,
    at_bot_prefix: bool,
    has_session: bool,
    duplicate: bool,
    last_msg_id: String,
    seq: i64,
    reply_to: String,
    quoted: bool,
    quote_text: bool,
    quote_images: i64,
    has_elements: bool,
    me_kind: String,
    me_has_source: bool,
    me_is_url: bool,
    me_file_type: i64,
    me_first_media_type: String,
    me_image_count: i64,
}

impl EventView {
    fn from_value(raw: &Value) -> Self {
        let flat = flat_facts_present(raw);
        let d = if flat {
            raw
        } else {
            object_at(raw, "d").unwrap_or(raw)
        };
        let author = object_at(d, "author").cloned().unwrap_or_else(|| json!({}));
        let event_type = if flat {
            string(raw, "rt_event")
        } else {
            first_text(raw, &["t", "event", "event_type"])
        };
        let scene = if flat {
            let derived = string(raw, "rt_scene");
            if derived.is_empty() {
                scene_for_event(&event_type)
            } else {
                derived
            }
        } else {
            scene_for_event(&event_type)
        };
        let chat_type = if flat {
            string(raw, "id_chat_type")
        } else {
            scene.clone()
        };
        let chat_id = if flat {
            string(raw, "id_chat_id")
        } else if chat_type == "group" {
            first_text(d, &["group_openid", "chat_id"])
        } else if chat_type == "guild" {
            first_text(d, &["channel_id", "guild_id", "chat_id"])
        } else {
            first_text(&author, &["user_openid", "id"])
        };
        let user_id = if flat {
            string(raw, "id_user_id")
        } else if chat_type == "group" {
            first_text(&author, &["member_openid", "user_openid", "id"])
        } else {
            first_text(&author, &["user_openid", "id"])
        };
        let content = if flat {
            string(raw, "cm_content")
        } else {
            first_text(d, &["content", "text"])
        };
        let mut me_kind = if flat {
            string(raw, "me_kind")
        } else {
            String::new()
        };
        let mut me_has_source = if flat {
            bool_at(raw, "me_has_source")
        } else {
            false
        };
        let mut me_is_url = if flat {
            bool_at(raw, "me_is_url")
        } else {
            false
        };
        let mut me_file_type = if flat { int_at(raw, "me_file_type") } else { 0 };
        let mut me_first_media_type = if flat {
            string(raw, "me_first_media_type")
        } else {
            String::new()
        };
        let mut me_image_count = if flat {
            int_at(raw, "me_image_count")
        } else {
            0
        };
        if me_kind.is_empty() {
            let attachments = d
                .get("attachments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let first = attachments.first().cloned().unwrap_or_else(|| json!({}));
            me_first_media_type = first_text(&first, &["content_type", "mime_type"]);
            let low = me_first_media_type.to_ascii_lowercase();
            me_has_source = !first_text(&first, &["url", "file_info"]).is_empty();
            me_is_url = {
                let url = string(&first, "url").to_ascii_lowercase();
                url.starts_with("http://") || url.starts_with("https://")
            };
            if attachments.is_empty() {
                me_kind = String::from("text");
            } else if low.contains("voice") || low.contains("audio") || low.contains("silk") {
                me_kind = String::from("voice");
                me_file_type = gateway_qqbot::QQ_MEDIA_TYPE_VOICE;
            } else if low.contains("image") || low.contains("photo") {
                me_kind = String::from("image");
                me_file_type = gateway_qqbot::QQ_MEDIA_TYPE_IMAGE;
            } else {
                me_kind = String::from("file");
                me_file_type = if low.contains("video") {
                    gateway_qqbot::QQ_MEDIA_TYPE_VIDEO
                } else {
                    gateway_qqbot::QQ_MEDIA_TYPE_FILE
                };
            }
            me_image_count = attachments
                .iter()
                .filter(|item| {
                    let value = string(item, "content_type").to_ascii_lowercase();
                    value.contains("image") || value.contains("photo")
                })
                .count() as i64;
        }
        Self {
            op: if flat {
                int_at(raw, "rt_op")
            } else {
                int_at(raw, "op")
            },
            event_type,
            scene: scene.clone(),
            message_id: if flat {
                string(raw, "rt_msg_id")
            } else {
                first_text(d, &["id", "msg_id"])
            },
            chat_id,
            chat_type: if chat_type.is_empty() {
                String::from("c2c")
            } else {
                chat_type
            },
            user_id,
            user_name: if flat {
                string(raw, "id_user_name")
            } else {
                let member = object_at(d, "member").cloned().unwrap_or_else(|| json!({}));
                let nick = first_text(&member, &["nick"]);
                if nick.is_empty() {
                    first_text(&author, &["username"])
                } else {
                    nick
                }
            },
            guild_id: first_text(d, &["guild_id"]),
            channel_id: first_text(d, &["channel_id"]),
            content: content.clone(),
            author_is_bot: if flat {
                bool_at(raw, "rt_sender_is_bot") || bool_at(raw, "az_is_bot")
            } else {
                bool_at(&author, "bot")
            },
            has_slash: if flat {
                bool_at(raw, "cm_has_slash")
            } else {
                string(d, "content").trim_start().starts_with('/')
            },
            at_bot_prefix: if flat {
                bool_at(raw, "cm_at_bot_prefix")
            } else {
                (scene == "group" || scene == "guild") && content.trim_start().starts_with('@')
            },
            has_session: bool_at(raw, "rt_has_session") || bool_at(raw, "has_session"),
            duplicate: bool_at(raw, "du_is_duplicate") || bool_at(raw, "id_is_duplicate"),
            last_msg_id: string(raw, "du_last_msg_id"),
            seq: int_at(raw, "du_seq"),
            reply_to: first_text(raw, &["rp_reply_to", "message_reference_id"]),
            quoted: bool_at(raw, "rp_quote"),
            quote_text: bool_at(raw, "rp_quote_text"),
            quote_images: int_at(raw, "rp_quote_images"),
            has_elements: bool_at(raw, "rp_has_elements"),
            me_kind,
            me_has_source,
            me_is_url,
            me_file_type,
            me_first_media_type,
            me_image_count,
        }
    }
}

// Map a closed reason from the pure core onto the adapter's closed vocabulary.
// Benign drops become `Ignored` upstream; policy/security drops become a static
// refusal. The reason string itself is never emitted.
fn reason_to_error(reason: &str) -> QqbotError {
    match reason {
        "self_filter" | "dedup" | "bot_source" => QqbotError::Declined,
        "malformed" | "missing_ids" | "missing_message_id" | "blank_principal"
        | "no_dispatch_type" | "unhandled_dispatch" | "unknown_op" | "no_message_id" => {
            QqbotError::MalformedEvent
        }
        "unbound_profile" | "parked_profile" | "profile_mismatch" => QqbotError::UnboundProfile,
        "unknown_channel" | "group_not_allowed" | "unknown_chat_type" | "missing_target" => {
            QqbotError::UnauthorizedChannel
        }
        "wrong_bot_intake" | "wrong_bot_delivery" => QqbotError::WrongBot,
        "sender_not_allowed" | "dm_not_admitted" | "dm_not_opted_in" | "group_policy"
        | "dm_policy" | "route_disabled" => QqbotError::UnauthorizedUser,
        "guild_media_unsupported" => QqbotError::UnsupportedMedia,
        "not_connected" => QqbotError::NoTransport,
        _ => QqbotError::Declined,
    }
}

fn is_benign_reason(reason: &str) -> bool {
    matches!(reason, "self_filter" | "dedup")
}

// --------------------------------------------------------------------------- //
// Ingress types
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMedia {
    pub kind: String,
    pub channel: String,
    pub detected_type: String,
    pub message_type: String,
    pub capped_len: i64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundEvent {
    pub dedupe_key: String,
    pub session_key: String,
    pub chat_id: String,
    pub chat_type: String,
    pub user_id: String,
    pub user_name: String,
    pub message_id: String,
    pub event_type: String,
    pub scene: String,
    pub profile: String,
    pub bot_id: String,
    pub text: String,
    pub command: String,
    pub format: String,
    pub media: Option<InboundMedia>,
}

// Public enum: boxing Admitted would change its payload type for downstream
// callers, so keep the value inline and waive the size lint instead.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admitted(InboundEvent),
    Ignored,
    Refused(QqbotError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, IngressVerdict::Admitted(_))
    }

    pub fn refusal(&self) -> Option<QqbotError> {
        match self {
            IngressVerdict::Admitted(_) | IngressVerdict::Ignored => None,
            IngressVerdict::Refused(error) => Some(*error),
        }
    }
}

// --------------------------------------------------------------------------- //
// Outbound types
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundKind {
    Text,
    Markdown,
    Media,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target_id: String,
    pub chat_type: String,
    pub guild_id: String,
    pub profile: String,
    pub bot_id: String,
    pub kind: OutboundKind,
    pub text: String,
    pub media_file_info: String,
    pub media_kind: String,
    pub reply_to: String,
    pub message_id: String,
}

impl OutboundMessage {
    pub fn text(
        chat_type: impl Into<String>,
        target_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            chat_type: chat_type.into(),
            target_id: target_id.into(),
            guild_id: String::new(),
            profile: String::new(),
            bot_id: String::new(),
            kind: OutboundKind::Text,
            text: text.into(),
            media_file_info: String::new(),
            media_kind: String::new(),
            reply_to: String::new(),
            message_id: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundVerdict {
    Admitted,
    RefusedUnboundProfile,
    RefusedForeignProfile,
    RefusedNoTransport,
    RefusedNotConfigured,
    RefusedUnauthorizedGuild,
    RefusedUnauthorizedChannel,
    RefusedWrongBot,
    RefusedIntentDisabled,
    RefusedUnsupportedMedia,
    RefusedPayloadTooLarge,
    RefusedMalformed,
    Declined,
    SendFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    pub verdict: OutboundVerdict,
    pub sent: usize,
    pub truncated: bool,
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct QqbotAdapter {
    config: QqbotConfig,
    transport: Option<Rc<dyn QqbotTransport>>,
}

impl std::fmt::Debug for QqbotAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QqbotAdapter")
            .field("profile", &self.config.profile.trim())
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl QqbotAdapter {
    // No transport: every action that would touch the wire refuses closed.
    pub fn new(config: QqbotConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: QqbotConfig, transport: Rc<dyn QqbotTransport>) -> Self {
        Self {
            config,
            transport: Some(transport),
        }
    }

    pub fn profile(&self) -> &str {
        self.config.profile.trim()
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    fn channel_known(&self, view: &EventView) -> bool {
        match view.scene.as_str() {
            "group" => {
                contains_allow(&self.config.allowed_groups, &view.chat_id)
                    || contains_allow(&self.config.allowed_channels, &view.chat_id)
            }
            "guild" => {
                contains_allow(&self.config.allowed_guilds, &view.guild_id)
                    || contains_allow(&self.config.allowed_channels, &view.channel_id)
            }
            _ => {
                self.config.allow_all_users
                    || contains_allow(&self.config.allowed_users, &view.chat_id)
            }
        }
    }

    fn user_allowed(&self, view: &EventView) -> bool {
        if view.user_id.trim().is_empty() {
            return false;
        }
        if self.config.allow_all_users {
            return true;
        }
        if self.config.allowed_users.is_empty() {
            return false;
        }
        contains_allow(&self.config.allowed_users, &view.user_id)
    }

    fn stamp_matches(&self, raw: &Value) -> bool {
        let bot_stamp = first_text(raw, &["bot_id", "app_id"]);
        if !bot_stamp.is_empty()
            && !bot_stamp.eq_ignore_ascii_case(self.config.bot_id.trim())
            && !bot_stamp.eq_ignore_ascii_case(self.config.app_id.trim())
        {
            return false;
        }
        let app_stamp = string(raw, "app_id");
        app_stamp.is_empty()
            || self.config.app_id.trim().is_empty()
            || app_stamp.eq_ignore_ascii_case(self.config.app_id.trim())
    }

    // Build the full flat fact bundle. Security-relevant fields are derived
    // ONLY from injected config plus the normalized event view; a raw event can
    // never widen its own admission. `secret_marker` is never copied.
    fn shape_facts(&self, raw: &Value, view: &EventView) -> QQFacts {
        let scope = if view.scene == "group" || view.scene == "guild" {
            "group"
        } else {
            "dm"
        };
        let channel_known = self.channel_known(view);
        let user_ok = self.user_allowed(view);
        let mut entries: Vec<String> = Vec::new();
        if scope == "group" {
            for entry in &self.config.allowed_groups {
                entries.push(entry.trim().to_ascii_lowercase());
            }
            for entry in &self.config.allowed_channels {
                entries.push(entry.trim().to_ascii_lowercase());
            }
            for entry in &self.config.allowed_guilds {
                entries.push(entry.trim().to_ascii_lowercase());
            }
        } else {
            entries.extend(coerce_allow(&self.config.allowed_users));
            if self.config.allow_all_users {
                entries.push(String::from("*"));
            }
        }
        let caption_len = view.content.chars().count() as i64;
        let facts = json!({
            "secret_marker": "",
            "rt_op": view.op,
            "rt_event": view.event_type.clone(),
            "rt_msg_id": view.message_id.clone(),
            "rt_dedup": bool_at(raw, "rt_dedup"),
            "rt_profile_bound": true,
            "rt_route_enabled": self.config.route_enabled,
            "rt_sender_is_bot": view.author_is_bot,
            "rt_handler_known": is_inbound_event(&view.event_type)
                || matches!(view.event_type.as_str(), "READY" | "RESUMED" | "INTERACTION_CREATE"),
            "rt_scene": view.scene.clone(),
            "rt_has_session": view.has_session,

            "az_scope": scope,
            "az_policy": "allowlist",
            "az_principal": view.user_id.clone(),
            "az_chat_id": view.chat_id.clone(),
            "az_entries": entries,
            "az_opted_in": channel_known && user_ok,
            "az_is_bot": view.author_is_bot,
            "az_channel_known": channel_known,

            "id_chat_id": view.chat_id.clone(),
            "id_chat_type": view.chat_type.clone(),
            "id_user_id": view.user_id.clone(),
            "id_user_name": view.user_name.clone(),
            "id_message_id": view.message_id.clone(),
            "id_namespace": self.config.profile.trim(),
            "id_session_key": "",
            "id_is_duplicate": view.duplicate,

            "cm_content": view.content.clone(),
            "cm_scene": view.scene.clone(),
            "cm_has_slash": view.has_slash,
            "cm_command_id": "",
            "cm_markdown_support": self.config.msg_types.markdown != 0,
            "cm_at_bot_prefix": view.at_bot_prefix,

            "me_kind": view.me_kind.clone(),
            "me_chat_type": view.chat_type.clone(),
            "me_has_source": view.me_has_source,
            "me_is_url": view.me_is_url,
            "me_file_type": view.me_file_type,
            "me_caption_len": caption_len,
            "me_cap": self.config.caps.max_message_length as i64,
            "me_has_text": !view.content.trim().is_empty(),
            "me_first_media_type": view.me_first_media_type.clone(),
            "me_image_count": view.me_image_count,

            "du_msg_id": view.message_id.clone(),
            "du_is_duplicate": view.duplicate,
            "du_last_msg_id": view.last_msg_id.clone(),
            "du_seq": view.seq,
            "du_window_seconds": self.config.caps.dedup_window_seconds,
            "du_max_size": self.config.caps.dedup_max_size,

            "rp_quote": view.quoted,
            "rp_quote_text": view.quote_text,
            "rp_quote_images": view.quote_images,
            "rp_reply_to": view.reply_to.clone(),
            "rp_last_msg_id": "",
            "rp_msg_id": view.message_id.clone(),
            "rp_has_elements": view.has_elements,

            "dl_chat_id": view.chat_id.clone(),
            "dl_chat_type": view.chat_type.clone(),
            "dl_markdown": self.config.msg_types.markdown != 0,
            "dl_reply_to": view.reply_to.clone(),
            "dl_chars": caption_len,
            "dl_cap": self.config.caps.max_message_length as i64,
            "dl_is_media": false,
            "dl_media_kind": "",
            "dl_keyboard_ok": false,
            "dl_connected": true,

            "rf_profile_served": true,
            "rf_profile_bound": true,
            "rf_parked": false,
            "rf_scope": scope,
            "rf_channel_known": channel_known,
            "rf_dm_intake_allowed": scope == "dm" && channel_known && user_ok,
            "rf_group_allowed": scope == "group" && channel_known && user_ok,
            "rf_intake_owner": true,
            "rf_delivery_owner": true,
            "rf_msg_id": view.message_id.clone(),
            "rf_ws_mode": true
        });
        QQFacts::from_value(&facts)
    }

    // Normalize one WS callback (already shaped as a `Value`) into an admission
    // verdict. Admission happens BEFORE any side effect and every guard is
    // closed. A transport that cannot confirm a guild or an intent refuses.
    pub fn handle_event(&self, raw: &Value) -> IngressVerdict {
        if self.config.profile.trim().is_empty() {
            return IngressVerdict::Refused(QqbotError::UnboundProfile);
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return IngressVerdict::Refused(QqbotError::NoTransport),
        };
        if self.config.bot_id.trim().is_empty() {
            return IngressVerdict::Refused(QqbotError::NotConfigured);
        }
        if !raw.is_object() {
            return IngressVerdict::Refused(QqbotError::MalformedEvent);
        }
        if !self.stamp_matches(raw) {
            return IngressVerdict::Refused(QqbotError::WrongBot);
        }

        let view = EventView::from_value(raw);
        if is_inbound_event(&view.event_type) {
            let bit = intent_for_event(&view.event_type);
            if bit != 0 && self.config.intents & bit == 0 {
                return IngressVerdict::Refused(QqbotError::IntentDisabled);
            }
            if !transport.validate_intent(&view.event_type) {
                return IngressVerdict::Refused(QqbotError::IntentDisabled);
            }
        }
        if view.scene == "guild" && is_inbound_event(&view.event_type) {
            if !self.channel_known(&view) {
                return IngressVerdict::Refused(QqbotError::UnauthorizedChannel);
            }
            match transport.resolve_guild(&view.guild_id, &view.channel_id) {
                Ok(Some(_)) => {}
                Ok(None) => return IngressVerdict::Refused(QqbotError::UnauthorizedChannel),
                Err(_) => return IngressVerdict::Refused(QqbotError::SendFailed),
            }
        }
        if is_inbound_event(&view.event_type) && !self.user_allowed(&view) {
            return IngressVerdict::Refused(QqbotError::UnauthorizedUser);
        }

        let facts = self.shape_facts(raw, &view);
        let routing = match gateway_qqbot::decide(&facts, "routing") {
            Some(GatewayVerdict::Routing(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        if routing.decision != "dispatch" {
            if is_benign_reason(&routing.reason) {
                return IngressVerdict::Ignored;
            }
            if routing.reason == "profile_mismatch" {
                return IngressVerdict::Refused(QqbotError::UnboundProfile);
            }
            return IngressVerdict::Ignored;
        }

        let refusal = match gateway_qqbot::decide(&facts, "refusal") {
            Some(GatewayVerdict::Refusal(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        if !refusal.allowed {
            return IngressVerdict::Refused(reason_to_error(&refusal.refusal));
        }
        let authorization = match gateway_qqbot::decide(&facts, "authorization") {
            Some(GatewayVerdict::Authorization(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        if !authorization.admitted {
            return IngressVerdict::Refused(reason_to_error(&authorization.refusal));
        }
        let identity = match gateway_qqbot::decide(&facts, "identity") {
            Some(GatewayVerdict::Identity(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        let dedupe = match gateway_qqbot::decide(&facts, "dedupe") {
            Some(GatewayVerdict::Dedupe(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        if dedupe.duplicate || !dedupe.claim {
            return IngressVerdict::Ignored;
        }
        let command = match gateway_qqbot::decide(&facts, "command") {
            Some(GatewayVerdict::Command(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        let media = match gateway_qqbot::decide(&facts, "media") {
            Some(GatewayVerdict::Media(verdict)) => verdict,
            _ => return IngressVerdict::Refused(QqbotError::MalformedEvent),
        };
        let inbound_media = if media.eligible && media.message_type == "media" {
            Some(InboundMedia {
                kind: media.requested,
                channel: media.channel,
                detected_type: media.detected_type,
                message_type: media.message_type,
                capped_len: media.capped_len,
                truncated: media.truncated,
            })
        } else {
            None
        };

        IngressVerdict::Admitted(InboundEvent {
            dedupe_key: identity.dedupe_key,
            session_key: identity.session_chat_id,
            chat_id: identity.chat_id,
            chat_type: identity.chat_type,
            user_id: identity.user_id,
            user_name: view.user_name,
            message_id: view.message_id,
            event_type: view.event_type,
            scene: view.scene,
            profile: self.config.profile.trim().to_string(),
            bot_id: self.config.bot_id.trim().to_string(),
            text: command.normalized_text.clone(),
            command: if command.message_type == "command" {
                command_name(&command.normalized_text)
            } else {
                String::new()
            },
            format: command.format,
            media: inbound_media,
        })
    }

    // Build the pure delivery verdict for one outbound message. Only `delivery`
    // is consumed; egress gates are enforced by this adapter before any send.
    fn delivery_of(&self, message: &OutboundMessage) -> Option<gateway_qqbot::DeliveryVerdict> {
        let facts = json!({
            "dl_chat_id": message.target_id.clone(),
            "dl_chat_type": message.chat_type.clone(),
            "dl_markdown": message.kind == OutboundKind::Markdown,
            "dl_reply_to": message.reply_to.clone(),
            "dl_chars": message.text.chars().count() as i64,
            "dl_cap": self.config.caps.max_message_length as i64,
            "dl_is_media": message.kind == OutboundKind::Media,
            "dl_media_kind": message.media_kind.clone(),
            "dl_keyboard_ok": false,
            "dl_connected": self.transport.is_some()
        });
        match gateway_qqbot::decide(&QQFacts::from_value(&facts), "delivery") {
            Some(GatewayVerdict::Delivery(verdict)) => Some(verdict),
            _ => None,
        }
    }

    // Guarded egress. Every check runs before any transport method is called.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        let refused = |verdict| DispatchResult {
            verdict,
            sent: 0,
            truncated: false,
        };
        if self.config.profile.trim().is_empty() || message.profile.trim().is_empty() {
            return refused(OutboundVerdict::RefusedUnboundProfile);
        }
        if !message
            .profile
            .trim()
            .eq_ignore_ascii_case(self.config.profile.trim())
        {
            return refused(OutboundVerdict::RefusedForeignProfile);
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return refused(OutboundVerdict::RefusedNoTransport),
        };
        if self.config.bot_id.trim().is_empty() {
            return refused(OutboundVerdict::RefusedNotConfigured);
        }
        if !message.bot_id.trim().is_empty()
            && !message
                .bot_id
                .trim()
                .eq_ignore_ascii_case(self.config.bot_id.trim())
        {
            return refused(OutboundVerdict::RefusedWrongBot);
        }
        let target = message.target_id.trim();
        if target.is_empty() {
            return refused(OutboundVerdict::RefusedMalformed);
        }
        match message.chat_type.as_str() {
            "c2c" => {
                if !self.config.allow_all_users
                    && !contains_allow(&self.config.allowed_users, target)
                {
                    return refused(OutboundVerdict::RefusedUnauthorizedChannel);
                }
            }
            "group" => {
                if !contains_allow(&self.config.allowed_groups, target) {
                    return refused(OutboundVerdict::RefusedUnauthorizedChannel);
                }
            }
            "guild" => {
                if !contains_allow(&self.config.allowed_channels, target)
                    && !contains_allow(&self.config.allowed_guilds, target)
                {
                    return refused(OutboundVerdict::RefusedUnauthorizedChannel);
                }
                if !message.guild_id.trim().is_empty()
                    && !contains_allow(&self.config.allowed_guilds, &message.guild_id)
                    && !contains_allow(&self.config.allowed_channels, &message.guild_id)
                {
                    return refused(OutboundVerdict::RefusedUnauthorizedGuild);
                }
                match transport.resolve_guild(message.guild_id.trim(), target) {
                    Ok(Some(_)) => {}
                    Ok(None) => return refused(OutboundVerdict::RefusedUnauthorizedGuild),
                    Err(_) => return refused(OutboundVerdict::SendFailed),
                }
            }
            _ => return refused(OutboundVerdict::RefusedMalformed),
        }
        if message.kind == OutboundKind::Media {
            if message.chat_type == "guild" {
                return refused(OutboundVerdict::RefusedUnsupportedMedia);
            }
            if message.media_file_info.trim().is_empty() {
                return refused(OutboundVerdict::RefusedMalformed);
            }
        }

        let delivery = match self.delivery_of(message) {
            Some(delivery) => delivery,
            None => return refused(OutboundVerdict::RefusedMalformed),
        };
        if delivery.reason != "resolved" {
            let verdict = match delivery.reason.as_str() {
                "not_connected" => OutboundVerdict::RefusedNoTransport,
                "unknown_chat_type" | "missing_target" => {
                    OutboundVerdict::RefusedUnauthorizedChannel
                }
                _ => OutboundVerdict::Declined,
            };
            return refused(verdict);
        }

        let hard_ceiling = (self.config.caps.max_message_length as i64)
            .saturating_mul(self.config.caps.max_chunks as i64);
        if message.text.chars().count() as i64 > hard_ceiling
            || self.config.caps.max_message_length == 0
        {
            return refused(OutboundVerdict::RefusedPayloadTooLarge);
        }

        let path = delivery.path.clone();
        let reply = if delivery.reply_key == "msg_id" {
            message.reply_to.trim()
        } else {
            ""
        };
        if message.kind == OutboundKind::Media {
            let caption: String = message
                .text
                .chars()
                .take(self.config.caps.max_message_length)
                .collect();
            let truncated = message.text.chars().count() > caption.chars().count();
            let mut body = json!({
                "msg_type": delivery.msg_type,
                "media": {"file_info": message.media_file_info.trim()}
            });
            if !caption.is_empty() {
                body["content"] = json!(caption);
            }
            if !reply.is_empty() {
                body["msg_id"] = json!(reply);
            }
            return match transport.send_media(&path, &body) {
                Ok(()) => DispatchResult {
                    verdict: OutboundVerdict::Admitted,
                    sent: 1,
                    truncated,
                },
                Err(_) => refused(OutboundVerdict::SendFailed),
            };
        }

        let chars: Vec<char> = message.text.chars().collect();
        if chars.is_empty() {
            return refused(OutboundVerdict::RefusedMalformed);
        }
        if delivery.chunks as usize > self.config.caps.max_chunks {
            return refused(OutboundVerdict::RefusedPayloadTooLarge);
        }
        let cap = self.config.caps.max_message_length.max(1);
        let bodies: Vec<Value> = chars
            .chunks(cap)
            .enumerate()
            .map(|(index, part)| {
                let chunk: String = part.iter().copied().collect();
                let mut body = if delivery.body_key == "markdown" {
                    json!({"markdown": {"content": chunk}, "msg_type": delivery.msg_type})
                } else {
                    json!({"content": chunk, "msg_type": delivery.msg_type})
                };
                if index == 0 && !reply.is_empty() {
                    body["msg_id"] = json!(reply);
                }
                body
            })
            .collect();
        let mut sent = 0usize;
        for body in &bodies {
            if transport.send_message(&path, body).is_err() {
                return DispatchResult {
                    verdict: OutboundVerdict::SendFailed,
                    sent,
                    truncated: bodies.len() > 1,
                };
            }
            sent += 1;
        }
        DispatchResult {
            verdict: OutboundVerdict::Admitted,
            sent,
            truncated: bodies.len() > 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::cell::RefCell;

    #[derive(Debug)]
    struct FakeTransport {
        messages: RefCell<Vec<(String, Value)>>,
        media: RefCell<Vec<(String, Value)>>,
        resolved: RefCell<Vec<(String, String)>>,
        intent_ok: Cell<bool>,
    }

    impl Default for FakeTransport {
        fn default() -> Self {
            Self {
                messages: RefCell::new(Vec::new()),
                media: RefCell::new(Vec::new()),
                resolved: RefCell::new(Vec::new()),
                intent_ok: Cell::new(true),
            }
        }
    }

    impl FakeTransport {
        fn messages(&self) -> Vec<(String, Value)> {
            self.messages.borrow().clone()
        }

        fn media(&self) -> Vec<(String, Value)> {
            self.media.borrow().clone()
        }

        fn resolved(&self) -> Vec<(String, String)> {
            self.resolved.borrow().clone()
        }
    }

    impl QqbotTransport for FakeTransport {
        fn send_message(&self, path: &str, body: &Value) -> Result<(), QqbotError> {
            self.messages
                .borrow_mut()
                .push((path.to_string(), body.clone()));
            Ok(())
        }

        fn send_media(&self, path: &str, body: &Value) -> Result<(), QqbotError> {
            self.media
                .borrow_mut()
                .push((path.to_string(), body.clone()));
            Ok(())
        }

        fn resolve_guild(
            &self,
            guild_id: &str,
            channel_id: &str,
        ) -> Result<Option<String>, QqbotError> {
            self.resolved
                .borrow_mut()
                .push((guild_id.to_string(), channel_id.to_string()));
            if guild_id == "unknown-guild" {
                Ok(None)
            } else {
                Ok(Some(format!("{guild_id}:{channel_id}")))
            }
        }

        fn validate_intent(&self, _event: &str) -> bool {
            self.intent_ok.get()
        }
    }

    fn config() -> QqbotConfig {
        let mut config = QqbotConfig::new("bot-1", "app-1", "default");
        config.allowed_users = vec!["u1".into()];
        config.allowed_groups = vec!["g-1".into()];
        config.allowed_guilds = vec!["gd-1".into()];
        config.allowed_channels = vec!["ch-1".into()];
        config
    }

    fn adapter() -> (QqbotAdapter, Rc<FakeTransport>) {
        let fake = Rc::new(FakeTransport::default());
        let adapter = QqbotAdapter::with_transport(config(), fake.clone());
        (adapter, fake)
    }

    fn event(kind: &str) -> Value {
        json!({
            "op": 0,
            "t": kind,
            "bot_id": "bot-1",
            "d": {
                "id": "msg-001",
                "content": "hello",
                "author": {
                    "user_openid": "u1", "member_openid": "u1", "id": "u1", "bot": false
                },
                "group_openid": "g-1",
                "guild_id": "gd-1",
                "channel_id": "ch-1"
            }
        })
    }

    fn outbound(kind: OutboundKind) -> OutboundMessage {
        let mut message = OutboundMessage::text("c2c", "u1", "hello");
        message.profile = "default".into();
        message.bot_id = "bot-1".into();
        message.kind = kind;
        message
    }

    #[test]
    fn c2c_message_admitted_with_c2c_identity() {
        let (adapter, _fake) = adapter();
        let inbound = match adapter.handle_event(&event("C2C_MESSAGE_CREATE")) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted c2c message, got {other:?}"),
        };
        assert_eq!(inbound.chat_type, "c2c");
        assert_eq!(inbound.chat_id, "u1");
        assert_eq!(inbound.user_id, "u1");
        assert_eq!(inbound.text, "hello");
        assert_eq!(inbound.dedupe_key, "msg-001");
        assert_eq!(inbound.session_key, "agent:default:qqbot:c2c:u1");
        assert_eq!(inbound.command, "");
        assert!(inbound.media.is_none());
    }

    #[test]
    fn group_at_bot_mention_is_stripped() {
        let (adapter, _fake) = adapter();
        let mut raw = event("GROUP_AT_MESSAGE_CREATE");
        raw["d"]["content"] = json!("@Hermes deploy now");
        let inbound = match adapter.handle_event(&raw) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted group message, got {other:?}"),
        };
        assert_eq!(inbound.chat_type, "group");
        assert_eq!(inbound.chat_id, "g-1");
        assert_eq!(inbound.text, "deploy now");
        assert_eq!(inbound.session_key, "agent:default:qqbot:group:g-1:u1");
    }

    #[test]
    fn guild_message_is_resolved_through_the_transport() {
        let (adapter, fake) = adapter();
        let mut raw = event("GUILD_AT_MESSAGE_CREATE");
        raw["d"]["content"] = json!("ship it");
        let inbound = match adapter.handle_event(&raw) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted guild message, got {other:?}"),
        };
        assert_eq!(inbound.chat_type, "guild");
        assert_eq!(inbound.chat_id, "ch-1");
        assert_eq!(inbound.text, "ship it");
        assert_eq!(
            fake.resolved(),
            vec![("gd-1".to_string(), "ch-1".to_string())]
        );
    }

    #[test]
    fn media_event_admitted_with_media_verdict() {
        let (adapter, _fake) = adapter();
        let mut raw = event("C2C_MESSAGE_CREATE");
        raw["d"]["content"] = json!("look");
        raw["d"]["attachments"] = json!([{
            "content_type": "image/png",
            "url": "https://example.test/pic.png"
        }]);
        let inbound = match adapter.handle_event(&raw) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted media message, got {other:?}"),
        };
        let media = inbound.media.expect("media verdict");
        assert_eq!(media.kind, "image");
        assert_eq!(media.channel, "url_fetch");
        assert_eq!(media.message_type, "media");
        assert_eq!(media.detected_type, "photo");
    }

    #[test]
    fn unauthorized_user_channel_and_guild_refuse_closed() {
        let (adapter, _fake) = adapter();
        let mut raw = event("C2C_MESSAGE_CREATE");
        raw["d"]["author"]["user_openid"] = json!("mallory");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(QqbotError::UnauthorizedUser)
        );

        let mut raw = event("GROUP_AT_MESSAGE_CREATE");
        raw["d"]["group_openid"] = json!("g-2");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(QqbotError::UnauthorizedChannel)
        );

        let mut raw = event("GUILD_MESSAGE_CREATE");
        raw["d"]["channel_id"] = json!("ch-2");
        // `channel_known` passes via the allowed guild, so admission falls through to the
        // group allowlist: `ch-2` is not a known target and `group_not_allowed` is a
        // channel refusal, not a sender refusal.
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(QqbotError::UnauthorizedChannel)
        );

        let mut raw = event("GUILD_MESSAGE_CREATE");
        raw["d"]["guild_id"] = json!("unknown-guild");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(QqbotError::UnauthorizedChannel)
        );
    }

    #[test]
    fn wrong_bot_stamp_refuses_closed() {
        let (adapter, _fake) = adapter();
        let mut raw = event("C2C_MESSAGE_CREATE");
        raw["bot_id"] = json!("other-bot");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(QqbotError::WrongBot)
        );
    }

    #[test]
    fn no_transport_refuses_closed() {
        let adapter = QqbotAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_event(&event("C2C_MESSAGE_CREATE")),
            IngressVerdict::Refused(QqbotError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&outbound(OutboundKind::Text)).verdict,
            OutboundVerdict::RefusedNoTransport
        );
    }

    #[test]
    fn unbound_profile_and_disabled_intent_refuse_closed() {
        let fake = Rc::new(FakeTransport::default());
        let unbound =
            QqbotAdapter::with_transport(QqbotConfig::new("bot-1", "app-1", "  "), fake.clone());
        assert_eq!(
            unbound.handle_event(&event("C2C_MESSAGE_CREATE")),
            IngressVerdict::Refused(QqbotError::UnboundProfile)
        );

        let mut disabled = config();
        disabled.intents = 0;
        let adapter = QqbotAdapter::with_transport(disabled, fake);
        assert_eq!(
            adapter.handle_event(&event("C2C_MESSAGE_CREATE")),
            IngressVerdict::Refused(QqbotError::IntentDisabled)
        );
    }

    #[test]
    fn dispatch_routes_c2c_group_and_guild_paths() {
        let (adapter, fake) = adapter();
        assert_eq!(
            adapter.dispatch(&outbound(OutboundKind::Text)),
            DispatchResult {
                verdict: OutboundVerdict::Admitted,
                sent: 1,
                truncated: false,
            }
        );
        let messages = fake.messages();
        assert_eq!(messages[0].0, "/v2/users/u1/messages");
        assert_eq!(messages[0].1["content"], json!("hello"));
        assert_eq!(
            messages[0].1["msg_type"],
            json!(gateway_qqbot::QQ_MSG_TYPE_TEXT)
        );

        let mut group = outbound(OutboundKind::Markdown);
        group.chat_type = "group".into();
        group.target_id = "g-1".into();
        assert_eq!(adapter.dispatch(&group).verdict, OutboundVerdict::Admitted);
        let messages = fake.messages();
        assert_eq!(messages[1].0, "/v2/groups/g-1/messages");
        assert_eq!(messages[1].1["markdown"]["content"], json!("hello"));
        assert_eq!(
            messages[1].1["msg_type"],
            json!(gateway_qqbot::QQ_MSG_TYPE_MARKDOWN)
        );

        let mut guild = outbound(OutboundKind::Text);
        guild.chat_type = "guild".into();
        guild.target_id = "ch-1".into();
        guild.guild_id = "gd-1".into();
        assert_eq!(adapter.dispatch(&guild).verdict, OutboundVerdict::Admitted);
        let messages = fake.messages();
        assert_eq!(messages[2].0, "/channels/ch-1/messages");
    }

    #[test]
    fn dispatch_media_and_guild_media_gap() {
        let (adapter, fake) = adapter();
        let mut message = outbound(OutboundKind::Media);
        message.media_file_info = "file-info-xyz".into();
        message.media_kind = "image".into();
        assert_eq!(
            adapter.dispatch(&message).verdict,
            OutboundVerdict::Admitted
        );
        let media = fake.media();
        assert_eq!(media[0].0, "/v2/users/u1/messages");
        assert_eq!(
            media[0].1["msg_type"],
            json!(gateway_qqbot::QQ_MSG_TYPE_MEDIA)
        );
        assert_eq!(media[0].1["media"]["file_info"], json!("file-info-xyz"));

        let mut guild = message;
        guild.chat_type = "guild".into();
        guild.target_id = "ch-1".into();
        guild.guild_id = "gd-1".into();
        assert_eq!(
            adapter.dispatch(&guild).verdict,
            OutboundVerdict::RefusedUnsupportedMedia
        );
    }

    #[test]
    fn dispatch_guards_refuse_foreign_bot_and_unauthorized_target() {
        let (adapter, _fake) = adapter();
        let mut foreign = outbound(OutboundKind::Text);
        foreign.profile = "other".into();
        assert_eq!(
            adapter.dispatch(&foreign).verdict,
            OutboundVerdict::RefusedForeignProfile
        );

        let mut wrong_bot = outbound(OutboundKind::Text);
        wrong_bot.bot_id = "other-bot".into();
        assert_eq!(
            adapter.dispatch(&wrong_bot).verdict,
            OutboundVerdict::RefusedWrongBot
        );

        let mut unknown = outbound(OutboundKind::Text);
        unknown.target_id = "u2".into();
        assert_eq!(
            adapter.dispatch(&unknown).verdict,
            OutboundVerdict::RefusedUnauthorizedChannel
        );
    }

    #[test]
    fn errors_never_echo_raw_values() {
        let (adapter, _fake) = adapter();
        let mut raw = event("C2C_MESSAGE_CREATE");
        raw["d"]["content"] = json!("s3cr3t-token-value");
        raw["secret_marker"] = json!("s3cr3t-marker");
        raw["d"]["author"]["user_openid"] = json!("mallory");
        let verdict = adapter.handle_event(&raw);
        let IngressVerdict::Refused(error) = &verdict else {
            panic!("expected a refusal, got {verdict:?}");
        };
        assert!(!error.message().contains("s3cr3t"));
        assert!(!format!("{verdict:?}").contains("s3cr3t"));

        let mut foreign = outbound(OutboundKind::Text);
        foreign.profile = "other".into();
        foreign.text = "s3cr3t-token-value".into();
        let result = adapter.dispatch(&foreign);
        assert_eq!(result.verdict, OutboundVerdict::RefusedForeignProfile);
        assert!(!format!("{result:?}").contains("s3cr3t"));
    }
}
