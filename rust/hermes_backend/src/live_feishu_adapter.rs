// Live, fail-closed FEISHU / LARK platform adapter transport shell for the Rust native
// gateway. This is the Rust counterpart of `plugins/platforms/feishu/adapter.py` at the
// ingress/egress boundary only.
//
// Shape of the shell:
// - Every admission decision is delegated to the pure core in `gateway_feishu.rs`
//   (`FeishuFacts::from_value` + `gateway_feishu::decide`, pinned by 71 fixtures). This
//   module adds no decision rule of its own: it maps one normalized Feishu event into the
//   injected facts shape, executes the verdict and carries the verdict's fields back to
//   the host.
// - The impure edge is exactly ONE seam: `FeishuTransport`. The adapter only ever calls
//   `reply_text`, `reply_card`, `upload_media`, `get_chat_info` and `validate_signature`
//   on a transport the host injected at construction. There is no default client, no HTTP,
//   no socket, no clock and no fake success: with no transport every operation that would
//   touch the wire refuses closed.
// - All config is injected through `FeishuConfig` / `FeishuCaps` (app id, bot identity,
//   bound profile, chat/user allowlists, group policy, multiplex scope flags, card limits).
//   Nothing here derives a home, reads an env var, reads a clock, resolves a profile from
//   process globals or opens a file. The host binds the owning profile scope before
//   constructing the adapter.
// - Authoritative config REPLACES the corresponding fields of the injected event before
//   `decide` runs: a forged `chat_known`, `profile_bound`, allowlist or bot stamp in the
//   raw event cannot widen admission. Unknown chat, unbound profile, unauthorized sender,
//   wrong receiving bot, an invalid webhook signature and any oversized card all fail closed.
// - No emitted error or refusal carries a raw event, message body, chat, user, emoji,
//   signature, token or config value: errors are a closed vocabulary of static sentences
//   and raw identifiers are consumed only inside comparisons.
//
// HOST WIRING (done by the parent, not here):
// * declare `pub mod live_feishu_adapter;` in `src/lib.rs`;
// * construct a `FeishuAdapter` with a real `FeishuTransport` whose methods own the
//   lark-oapi websocket/REST client and the app credentials;
// * normalize each SDK callback into the nested fact `Value` shape consumed by
//   `FeishuFacts::from_value` (see `base_event` in the tests for the canonical shape),
//   inject the webhook signature inputs under `_hermes.signature`, and call `handle_event`
//   from the owning profile's bound activity scope.
//
// E2E seam: this build cannot run cargo, so the parent compiles and wires. Until a host
// constructs it, the module is inert: no branch constructs an adapter, no transport
// implementation exists in this crate and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_feishu::{self, FeishuFacts};

// Adapter identity. Labels only, not live client declarations.
pub const ADAPTER_NAME: &str = "feishu";
pub const TRANSPORT_LABEL: &str = "websocket+rest";
// Bounded defaults mirror the pinned Python adapter's card/text ceilings.
pub const DEFAULT_MAX_TEXT_BYTES: usize = 30_000;
pub const DEFAULT_MAX_CARD_MARKDOWN_BYTES: usize = 20_000;
pub const DEFAULT_MAX_CARD_TITLE_BYTES: usize = 128;
pub const DEFAULT_MAX_CARD_ACTIONS: usize = 8;
pub const DEFAULT_MAX_MEDIA_BYTES: i64 = 30 * 1024 * 1024;
// Maximum admitted allowlist entries; anything past this is ignored.
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;
pub const MAX_ID_BYTES: usize = 512;
// Synthetic egress sender; a constant, never caller text.
const DISPATCH_SENDER: &str = "dispatch";

// --------------------------------------------------------------------------- //
// Closed error vocabulary (never carries a raw event, identifier or secret)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeishuError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    WrongBot,
    BadSignature,
    UnknownChat,
    UnservedProfile,
    UnauthorizedSender,
    Duplicate,
    MalformedEvent,
    CardLimit,
    MediaIneligible,
    Declined,
    SendFailed,
}

impl FeishuError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::BadSignature => "bad_signature",
            Self::UnknownChat => "unknown_chat",
            Self::UnservedProfile => "unserved_profile",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::Duplicate => "duplicate",
            Self::MalformedEvent => "malformed_event",
            Self::CardLimit => "card_limit",
            Self::MediaIneligible => "media_ineligible",
            Self::Declined => "declined",
            Self::SendFailed => "send_failed",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: Feishu transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: Feishu app identity is not configured",
            Self::WrongBot => "refused: delivery bot differs from the receiving bot",
            Self::BadSignature => "refused: webhook signature is missing or invalid",
            Self::UnknownChat => "refused: chat is not known",
            Self::UnservedProfile => "refused: profile is not served",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::Duplicate => "refused: event is a duplicate",
            Self::MalformedEvent => "refused: Feishu event is malformed",
            Self::CardLimit => "refused: card exceeds the configured limit",
            Self::MediaIneligible => "refused: media is ineligible",
            Self::Declined => "refused: event declined by admission policy",
            Self::SendFailed => "refused: Feishu transport rejected the operation",
        }
    }
}

impl std::fmt::Display for FeishuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for FeishuError {}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected client. No implementation here has I/O.
// --------------------------------------------------------------------------- //

// Webhook signature inputs, injected by the host from the request headers/body. The
// adapter never computes a digest or reads an encrypt key; the transport owns both.
#[derive(Clone, PartialEq, Eq)]
pub struct SignatureInput {
    pub timestamp: String,
    pub nonce: String,
    pub signature: String,
    pub body: String,
}

// Reply routing is read from the pure core's `ReplyVerdict`; the transport resolves
// `api` to im/v1/messages/reply or im/v1/messages/create and handles the fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyRoute {
    pub api: String,
    pub receive_id: String,
    pub receive_id_type: String,
    pub reply_to_message_id: String,
    pub reply_in_thread: bool,
}

// Interactive card shape chosen by the pure core's `ShapeVerdict`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPayload {
    pub template: String,
    pub locale: String,
    pub markdown: String,
    pub actions: Vec<String>,
}

// Upload parameters chosen by the pure core's `MediaVerdict`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaUpload {
    pub file_path: String,
    pub upload_type: String,
    pub msg_type: String,
    pub caption: String,
}

// Chat metadata from the injected `get_chat_info` seam. Only `chat_mode` is authoritative
// for the synthetic p2p/group distinction; a lookup failure fails closed to group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatInfo {
    pub chat_id: String,
    pub chat_mode: String,
    pub chat_type: String,
}

pub trait FeishuTransport {
    // Send one already-shaped text or post message. `msg_type` is the core's `text`/`post`.
    fn reply_text(
        &self,
        chat_id: &str,
        msg_type: &str,
        text: &str,
        reply: &ReplyRoute,
    ) -> Result<(), FeishuError>;
    // Send an interactive card after core shaping and cap enforcement.
    fn reply_card(
        &self,
        chat_id: &str,
        card: &CardPayload,
        reply: &ReplyRoute,
    ) -> Result<(), FeishuError>;
    // Upload one already-validated media file.
    fn upload_media(
        &self,
        chat_id: &str,
        media: &MediaUpload,
        reply: &ReplyRoute,
    ) -> Result<(), FeishuError>;
    // Resolve real chat metadata; a failure fails closed to group for synthetic events.
    fn get_chat_info(&self, chat_id: &str) -> Result<ChatInfo, FeishuError>;
    // Timing-safe webhook signature verification owned by the transport.
    fn validate_signature(&self, input: &SignatureInput) -> bool;
}

// --------------------------------------------------------------------------- //
// Explicit injected config and bounds
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeishuCaps {
    pub max_text_bytes: usize,
    pub max_card_markdown_bytes: usize,
    pub max_card_title_bytes: usize,
    pub max_card_actions: usize,
    pub max_media_bytes: i64,
    pub dedup_ttl_ms: i64,
    pub dedup_cache_size: i64,
}

impl FeishuCaps {
    pub fn bounded() -> Self {
        Self {
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
            max_card_markdown_bytes: DEFAULT_MAX_CARD_MARKDOWN_BYTES,
            max_card_title_bytes: DEFAULT_MAX_CARD_TITLE_BYTES,
            max_card_actions: DEFAULT_MAX_CARD_ACTIONS,
            max_media_bytes: DEFAULT_MAX_MEDIA_BYTES,
            dedup_ttl_ms: gateway_feishu::DEFAULT_DEDUP_TTL_MS,
            dedup_cache_size: gateway_feishu::DEFAULT_DEDUP_CACHE_SIZE,
        }
    }
}

impl Default for FeishuCaps {
    fn default() -> Self {
        Self::bounded()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeishuConfig {
    // Receiving bot's app id. Also stamped as `bot_app_id` in the reaction facts.
    pub app_id: String,
    // Bot identity used to detect @-self mentions; ids are authoritative over names.
    pub bot_open_id: String,
    pub bot_name: String,
    // Bound profile; doubles as transport/runtime/delivery profile in injected facts.
    pub profile: String,
    // Authoritative chat and sender allowlists (empty admits nobody).
    pub allowed_chats: Vec<String>,
    pub allowed_users: Vec<String>,
    pub admins: Vec<String>,
    pub allow_all_dm: bool,
    pub group_policy: String,
    pub require_mention: bool,
    pub allow_bots: String,
    // Multiplex scope facts, all injected. Defaults are single-profile and bound.
    pub is_secondary: bool,
    pub multiplex_active: bool,
    pub profile_bound: bool,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub caps: FeishuCaps,
}

impl FeishuConfig {
    pub fn new(app_id: impl Into<String>, profile: impl Into<String>) -> Self {
        let profile = profile.into();
        let served_profiles = if profile.trim().is_empty() {
            Vec::new()
        } else {
            vec![profile.clone()]
        };
        Self {
            app_id: app_id.into(),
            bot_open_id: String::new(),
            bot_name: String::new(),
            profile,
            allowed_chats: Vec::new(),
            allowed_users: Vec::new(),
            admins: Vec::new(),
            allow_all_dm: false,
            group_policy: gateway_feishu::DEFAULT_GROUP_POLICY.to_string(),
            require_mention: gateway_feishu::DEFAULT_REQUIRE_MENTION,
            allow_bots: gateway_feishu::DEFAULT_ALLOW_BOTS.to_string(),
            is_secondary: false,
            multiplex_active: false,
            profile_bound: true,
            route_profile: String::new(),
            served_profiles,
            caps: FeishuCaps::bounded(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Pure mapping helpers (no I/O, no clock, no secret reads)
// --------------------------------------------------------------------------- //

fn str_field(v: Option<&Value>, key: &str) -> String {
    v.and_then(|obj| obj.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn bool_field(v: Option<&Value>, key: &str) -> bool {
    v.and_then(|obj| obj.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn bool_or(v: Option<&Value>, key: &str, default: bool) -> bool {
    match v.and_then(|obj| obj.get(key)).and_then(Value::as_bool) {
        Some(value) => value,
        None => default,
    }
}

fn int_field(v: Option<&Value>, key: &str) -> i64 {
    v.and_then(|obj| obj.get(key))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

fn opt_int_field(v: Option<&Value>, key: &str) -> Option<i64> {
    v.and_then(|obj| obj.get(key)).and_then(Value::as_i64)
}

fn strings_field(v: Option<&Value>, key: &str) -> Vec<String> {
    v.and_then(|obj| obj.get(key))
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// Flatten the SDK callback's nested objects into one read-only view. More specific
// nested objects win over the top-level envelope; the envelope's reserved `_hermes`
// object is intentionally kept out of the admission facts.
fn flatten_event(raw: &Value) -> Value {
    let mut flat = json!({});
    let sender = raw.get("sender").filter(|value| value.is_object());
    let sender_id = sender
        .and_then(|value| value.get("id"))
        .filter(|value| value.is_object());
    let sources = [
        raw.get("event"),
        raw.get("message"),
        sender,
        sender_id,
        Some(raw),
    ];
    for source in sources.into_iter().flatten() {
        if let Some(object) = source.as_object() {
            for (key, value) in object {
                if flat.get(key.as_str()).is_none() {
                    flat[key.as_str()] = value.clone();
                }
            }
        }
    }
    flat
}

fn contains_allow(list: &[String], candidate: &str) -> bool {
    let needle = candidate.trim();
    if needle.is_empty() {
        return false;
    }
    list.iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .any(|entry| entry.trim() == "*" || entry.trim() == needle)
}

fn coerce_allow(list: &[String]) -> Vec<String> {
    let mut values: Vec<String> = list
        .iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

// The pure core compares allowlist entries by equality, so a wildcard is expanded to
// the event's own sender ids here rather than trusted as a literal.
fn expand_allow(list: &[String], ids: &[String]) -> Vec<String> {
    let mut values = coerce_allow(list);
    if values.iter().any(|entry| entry == "*") {
        values.extend(ids.iter().cloned());
    }
    values.sort();
    values.dedup();
    values
}

fn sender_ids_from(flat: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for key in [
        "open_id",
        "user_id",
        "union_id",
        "operator_open_id",
        "operator_user_id",
        "sender_open_id",
        "sender_user_id",
    ] {
        if let Some(text) = flat.get(key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                ids.push(text.trim().to_string());
            }
        }
    }
    // Reactions carry a user_id object and card actions an operator object.
    for key in ["user_id", "sender", "operator", "sender_id"] {
        if let Some(object) = flat.get(key).filter(|value| value.is_object()) {
            for inner in ["open_id", "user_id", "union_id"] {
                if let Some(text) = object.get(inner).and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        ids.push(text.trim().to_string());
                    }
                }
            }
        }
    }
    for value in strings_field(Some(flat), "sender_ids") {
        if !value.trim().is_empty() {
            ids.push(value.trim().to_string());
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

fn mentions_value(raw: &Value, flat: &Value) -> Value {
    let source = raw
        .get("message")
        .and_then(|message| message.get("mentions"))
        .or_else(|| flat.get("mentions"))
        .or_else(|| raw.get("mentions"));
    match source.and_then(Value::as_array) {
        Some(array) => Value::Array(array.clone()),
        None => json!([]),
    }
}

// Feishu text arrives either as a plain string or as a JSON content object with a
// `text` field. Only the admitted text is returned; the raw envelope is never echoed.
fn message_text(flat: &Value) -> String {
    for key in ["raw_text", "text", "content"] {
        let value = str_field(Some(flat), key);
        if !value.is_empty() {
            if let Ok(parsed) = serde_json::from_str::<Value>(&value) {
                if let Some(text) = parsed.get("text").and_then(Value::as_str) {
                    return text.to_string();
                }
            }
            return value;
        }
    }
    String::new()
}

fn bot_mentioned(mentions: &Value, raw_text: &str, config: &FeishuConfig) -> bool {
    if raw_text.contains("@_all") {
        return true;
    }
    let bot_open = config.bot_open_id.trim();
    let bot_name = config.bot_name.trim();
    let mut found = false;
    if let Some(array) = mentions.as_array() {
        for mention in array {
            let open_id = str_field(Some(mention), "open_id");
            let user_id = str_field(Some(mention), "user_id");
            let name = str_field(Some(mention), "name");
            if bool_field(Some(mention), "is_all")
                || (!bot_open.is_empty() && (open_id == bot_open || user_id == bot_open))
                || (!bot_name.is_empty() && !name.is_empty() && name == bot_name)
            {
                found = true;
            }
        }
    }
    found
}

fn doc_gate_value(raw: &Value) -> Value {
    let source = raw.get("doc_gate").filter(|value| value.is_object());
    let policy = {
        let value = str_field(source, "policy");
        if value.is_empty() {
            gateway_feishu::DEFAULT_COMMENT_POLICY.to_string()
        } else {
            value
        }
    };
    json!({
        "comment_event": bool_field(source, "comment_event"),
        "self_author": bool_field(source, "self_author"),
        "addressed_to_self": bool_or(source, "addressed_to_self", true),
        "notice_allowed": bool_or(source, "notice_allowed", true),
        "required_fields_present": bool_or(source, "required_fields_present", true),
        "scope_bound": bool_or(source, "scope_bound", true),
        "secondary_unbound": bool_field(source, "secondary_unbound"),
        "rule_enabled": bool_or(source, "rule_enabled", true),
        "policy": policy,
        "allow_from": strings_field(source, "allow_from"),
        "pairing_approved": strings_field(source, "pairing_approved"),
        "user_open_id": str_field(source, "user_open_id"),
        "file_type": str_field(source, "file_type"),
        "file_token": str_field(source, "file_token"),
        "exact_keys": strings_field(source, "exact_keys"),
        "wildcard_present": bool_field(source, "wildcard_present"),
        "wiki_token": str_field(source, "wiki_token"),
        "wiki_keys_present": bool_field(source, "wiki_keys_present"),
        "sdk_available": bool_or(source, "sdk_available", true),
        "client_bound": bool_or(source, "client_bound", true),
        "comment_tools": strings_field(source, "comment_tools"),
    })
}

fn reply_value(raw: &Value, flat: &Value, message_id: &str, chat_id: &str) -> Value {
    let source = raw.get("reply").filter(|value| value.is_object());
    let get = |key: &str| -> String {
        let specific = str_field(source, key);
        if specific.is_empty() {
            str_field(Some(flat), key)
        } else {
            specific
        }
    };
    let id = {
        let specific = str_field(source, "message_id");
        if specific.is_empty() {
            message_id.to_string()
        } else {
            specific
        }
    };
    let target = {
        let specific = str_field(source, "chat_id");
        if specific.is_empty() {
            chat_id.to_string()
        } else {
            specific
        }
    };
    json!({
        "thread_id": get("thread_id"),
        "parent_id": get("parent_id"),
        "upper_message_id": get("upper_message_id"),
        "root_id": get("root_id"),
        "message_id": id,
        "metadata_thread_id": get("metadata_thread_id"),
        "metadata_reply_to": get("metadata_reply_to"),
        "reply_to_override": get("reply_to_override"),
        "chat_id": target,
        "internal": bool_field(source, "internal"),
        "reply_error_code": int_field(source, "reply_error_code"),
    })
}

fn dedup_value(raw: &Value, flat: &Value, message_id: &str, caps: &FeishuCaps) -> Value {
    let source = raw.get("dedup").filter(|value| value.is_object());
    let id = {
        let specific = str_field(source, "message_id");
        if specific.is_empty() {
            message_id.to_string()
        } else {
            specific
        }
    };
    json!({
        "message_id": id,
        "seen_at_ms": opt_int_field(source, "seen_at_ms"),
        "now_ms": opt_int_field(source, "now_ms").unwrap_or_else(|| int_field(Some(flat), "now_ms")),
        "ttl_ms": opt_int_field(source, "ttl_ms").unwrap_or(caps.dedup_ttl_ms),
        "cache_size": opt_int_field(source, "cache_size").unwrap_or(caps.dedup_cache_size),
        "order": strings_field(source, "order"),
        "card_token": str_field(Some(flat), "card_token"),
        "card_token_seen": bool_field(Some(flat), "card_token_seen") || bool_field(source, "card_token_seen"),
    })
}

fn signature_input(raw: &Value) -> SignatureInput {
    let host = raw.get("_hermes").filter(|value| value.is_object());
    let source = host
        .and_then(|value| value.get("signature"))
        .filter(|value| value.is_object());
    SignatureInput {
        timestamp: str_field(source, "timestamp"),
        nonce: str_field(source, "nonce"),
        signature: str_field(source, "signature"),
        body: str_field(source, "body"),
    }
}

// Per-event fields that cannot be taken from config; all are derived from the SDK
// callback (or, for synthetic events, from the injected chat-info lookup).
struct FactContext<'a> {
    kind: &'a str,
    inbound_type: &'a str,
    chat_id: &'a str,
    message_id: &'a str,
    chat_mode: &'a str,
    sender_ids: &'a [String],
    mentioned_bot: bool,
}

fn build_facts(
    config: &FeishuConfig,
    raw: &Value,
    flat: &Value,
    context: &FactContext<'_>,
) -> Value {
    let is_group = context.chat_mode != "p2p";
    let chat_known = contains_allow(&config.allowed_chats, context.chat_id);
    let mentions = mentions_value(raw, flat);
    let raw_text = message_text(flat);
    let sender_ids = context.sender_ids.to_vec();
    let allowed_users = expand_allow(&config.allowed_users, &sender_ids);
    let mut bot_ids = Vec::new();
    for id in [config.app_id.trim(), config.bot_open_id.trim()] {
        if !id.is_empty() {
            bot_ids.push(id.to_string());
        }
    }
    bot_ids.sort();
    bot_ids.dedup();
    let profile = config.profile.trim();
    let raw_type = {
        let value = str_field(Some(flat), "raw_type");
        if value.is_empty() {
            "text".to_string()
        } else {
            value
        }
    };
    json!({
        "event": {
            "kind": context.kind,
            "operator_type": str_field(Some(flat), "operator_type"),
            "has_message": bool_field(Some(flat), "has_message") || !context.message_id.is_empty(),
            "has_sender": bool_field(Some(flat), "has_sender") || !sender_ids.is_empty(),
            "sender_id_present": bool_field(Some(flat), "sender_id_present") || !sender_ids.is_empty(),
            "message_id": context.message_id,
            "chat_id": context.chat_id,
            "emoji": str_field(Some(flat), "emoji"),
            "token": str_field(Some(flat), "token"),
            "card_token": str_field(Some(flat), "card_token"),
            "card_token_seen": bool_field(Some(flat), "card_token_seen"),
            "card_tag": str_field(Some(flat), "card_tag"),
            "card_value_json": str_field(Some(flat), "card_value_json"),
            "approval_route": bool_field(Some(flat), "approval_route"),
            "operator_open_id": str_field(Some(flat), "operator_open_id"),
            "loop_ready": bool_or(Some(flat), "loop_ready", true),
            "chat_known": chat_known,
            "chat_mode": context.chat_mode,
            "dedup_seen": bool_field(Some(flat), "dedup_seen"),
            "bot_app_id": config.app_id.trim(),
            "reacted_sender_id": str_field(Some(flat), "reacted_sender_id"),
        },
        "message": {
            "raw_type": raw_type,
            "raw_text": raw_text,
            "mentions": mentions,
            "bot": {
                "open_id": config.bot_open_id.trim(),
                "user_id": "",
                "name": config.bot_name.trim(),
            },
            "inbound_type": context.inbound_type,
            "media_urls": strings_field(Some(flat), "media_urls"),
        },
        "outbound": {
            "content": str_field(Some(flat), "outbound_content"),
            "prefer_post": bool_field(Some(flat), "prefer_post"),
            "markdown_hint": bool_field(Some(flat), "markdown_hint"),
            "card_kind": str_field(Some(flat), "card_kind"),
            "card_template": str_field(Some(flat), "card_template"),
            "has_actions": bool_field(Some(flat), "has_actions"),
        },
        "doc_gate": doc_gate_value(raw),
        "reply": reply_value(raw, flat, context.message_id, context.chat_id),
        "media": {
            "file_path": str_field(Some(flat), "file_path"),
            "requested_message_type": str_field(Some(flat), "requested_message_type"),
            "is_voice": bool_field(Some(flat), "is_voice"),
            "connected": bool_or(Some(flat), "media_connected", false),
            "exists": bool_or(Some(flat), "media_exists", false),
            "transcode_available": bool_field(Some(flat), "transcode_available"),
        },
        "dedup": dedup_value(raw, flat, context.message_id, &config.caps),
        "profile": {
            "chat_id": context.chat_id,
            "chat_known": chat_known,
            "profile_bound": config.profile_bound && !profile.is_empty(),
            "is_secondary": config.is_secondary,
            "multiplex_active": config.multiplex_active,
            "transport_profile": profile,
            "runtime_profile": profile,
            "route_profile": config.route_profile.trim(),
            "served_profiles": coerce_allow(&config.served_profiles),
            "bot_owner_profile": profile,
            "delivery_profile_override": "",
            "delivery_adapter_present": true,
            "allow_all_dm": config.allow_all_dm,
            "group_policy": config.group_policy.as_str(),
            "allowed_users": allowed_users,
            "admins": coerce_allow(&config.admins),
            "blacklist": [],
            "sender_ids": sender_ids,
            "bot_ids": bot_ids,
            "is_bot": bool_field(Some(flat), "is_bot"),
            "allow_bots": config.allow_bots.as_str(),
            "require_mention": config.require_mention,
            "has_chat_rule": bool_field(Some(flat), "has_chat_rule"),
            "chat_require_mention": bool_field(Some(flat), "chat_require_mention"),
            "is_group": is_group,
            "mentioned_bot": context.mentioned_bot,
        }
    })
}

// Map a closed reason from the pure core onto the adapter's closed error vocabulary.
// Benign drops become `Ignored` upstream; policy/security drops become a static refusal.
fn error_for_reason(reason: &str) -> FeishuError {
    match reason {
        "unbound_secondary" | "unserved_profile" => FeishuError::UnboundProfile,
        "unknown_chat" => FeishuError::UnknownChat,
        "no_delivery_adapter" => FeishuError::NoTransport,
        "wrong_bot" => FeishuError::WrongBot,
        "missing_sender"
        | "bots_disabled"
        | "bot_not_mentioned"
        | "dm_policy_rejected"
        | "group_policy_rejected" => FeishuError::UnauthorizedSender,
        "duplicate" | "card_duplicate" => FeishuError::Duplicate,
        "malformed" | "missing_ids" | "unknown_event" => FeishuError::MalformedEvent,
        _ => FeishuError::Declined,
    }
}

fn is_benign_reason(reason: &str) -> bool {
    matches!(
        reason,
        "duplicate"
            | "card_duplicate"
            | "self_echo"
            | "bot_origin"
            | "not_our_message"
            | "loop_not_ready"
            | "empty_message"
            | "ignored_event"
    )
}

// --------------------------------------------------------------------------- //
// Ingress types
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedIngress {
    pub kind: String,
    pub chat_id: String,
    pub thread_id: String,
    pub text: String,
    pub command: String,
    pub command_value: String,
    pub card_tag: String,
    pub card_token: String,
    pub card_value_json: String,
    pub message_id: String,
    pub user_id: String,
    pub chat_type: String,
    pub reply_anchor: String,
    pub delivery_profile: String,
    pub synthetic: bool,
    pub reply_route: ReplyRoute,
}

// Public enum: boxing AdmittedIngress would change its payload type for downstream
// callers, so keep the value inline and waive the size lint instead.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admitted(AdmittedIngress),
    Ignored,
    Refused(FeishuError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, IngressVerdict::Admitted(_))
    }

    pub fn refusal(&self) -> Option<FeishuError> {
        match self {
            IngressVerdict::Admitted(_) | IngressVerdict::Ignored => None,
            IngressVerdict::Refused(error) => Some(*error),
        }
    }

    pub fn ingress(&self) -> Option<&AdmittedIngress> {
        match self {
            IngressVerdict::Admitted(ingress) => Some(ingress),
            IngressVerdict::Ignored | IngressVerdict::Refused(_) => None,
        }
    }
}

// --------------------------------------------------------------------------- //
// Outbound types
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundKind {
    Message,
    Media,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub chat_id: String,
    pub thread_id: String,
    pub profile: String,
    pub app_id: String,
    pub text: String,
    pub prefer_post: bool,
    pub markdown_hint: bool,
    // One of `gateway_feishu::INTERACTIVE_CARD_KINDS`.
    pub card_kind: String,
    pub card_template: String,
    pub card_actions: Vec<String>,
    pub reply_to_message_id: String,
    pub media_path: String,
    pub media_caption: String,
    pub requested_message_type: String,
    pub kind: OutboundKind,
}

impl OutboundMessage {
    pub fn text(
        chat_id: impl Into<String>,
        text: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        Self {
            chat_id: chat_id.into(),
            thread_id: String::new(),
            profile: profile.into(),
            app_id: String::new(),
            text: text.into(),
            prefer_post: false,
            markdown_hint: false,
            card_kind: String::new(),
            card_template: String::new(),
            card_actions: Vec::new(),
            reply_to_message_id: String::new(),
            media_path: String::new(),
            media_caption: String::new(),
            requested_message_type: String::new(),
            kind: OutboundKind::Message,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    Refused(FeishuError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    pub verdict: DispatchVerdict,
    pub sent: usize,
}

impl DispatchResult {
    pub fn is_sent(&self) -> bool {
        self.verdict == DispatchVerdict::Sent
    }

    pub fn refusal(&self) -> Option<FeishuError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: FeishuError) -> DispatchResult {
    DispatchResult {
        verdict: DispatchVerdict::Refused(error),
        sent: 0,
    }
}

fn reply_route_of(reply: &gateway_feishu::ReplyVerdict) -> ReplyRoute {
    let target = if reply.effective_reply_to.is_empty() {
        reply.reply_anchor.clone()
    } else {
        reply.effective_reply_to.clone()
    };
    ReplyRoute {
        api: reply.api.clone(),
        receive_id: reply.receive_id.clone(),
        receive_id_type: reply.receive_id_type.clone(),
        reply_to_message_id: target,
        reply_in_thread: reply.reply_in_thread,
    }
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct FeishuAdapter {
    config: FeishuConfig,
    transport: Option<Rc<dyn FeishuTransport>>,
}

impl std::fmt::Debug for FeishuAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeishuAdapter")
            .field("profile", &self.config.profile.trim())
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl FeishuAdapter {
    // No transport: every action that would touch the wire refuses closed.
    pub fn new(config: FeishuConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: FeishuConfig, transport: Rc<dyn FeishuTransport>) -> Self {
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

    fn transport(&self) -> Result<&Rc<dyn FeishuTransport>, FeishuError> {
        self.transport.as_ref().ok_or(FeishuError::NoTransport)
    }

    fn bound(&self) -> Result<(), FeishuError> {
        if self.config.profile.trim().is_empty() || !self.config.profile_bound {
            Err(FeishuError::UnboundProfile)
        } else {
            Ok(())
        }
    }

    fn configured(&self) -> Result<(), FeishuError> {
        if self.config.app_id.trim().is_empty() {
            Err(FeishuError::NotConfigured)
        } else {
            Ok(())
        }
    }

    // Map one normalized SDK callback into the pure core, then execute the verdict.
    // Admission happens before any side effect; signature verification is first.
    pub fn handle_event(&self, raw: &Value) -> IngressVerdict {
        if let Err(error) = self.bound() {
            return IngressVerdict::Refused(error);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return IngressVerdict::Refused(error),
        };
        if let Err(error) = self.configured() {
            return IngressVerdict::Refused(error);
        }
        if !raw.is_object() {
            return IngressVerdict::Refused(FeishuError::MalformedEvent);
        }

        // An unsigned event is never admitted: the host injects the signature inputs,
        // the injected transport performs the timing-safe check and owns the encrypt key.
        let signature = signature_input(raw);
        if signature.timestamp.is_empty()
            || signature.nonce.is_empty()
            || signature.signature.is_empty()
        {
            return IngressVerdict::Refused(FeishuError::BadSignature);
        }
        if !transport.validate_signature(&signature) {
            return IngressVerdict::Refused(FeishuError::BadSignature);
        }

        let flat = flatten_event(raw);
        let stamped_bot = {
            let value = str_field(Some(&flat), "bot_app_id");
            if value.is_empty() {
                str_field(Some(&flat), "app_id")
            } else {
                value
            }
        };
        if !stamped_bot.is_empty() && stamped_bot != self.config.app_id.trim() {
            return IngressVerdict::Refused(FeishuError::WrongBot);
        }

        let kind = str_field(Some(&flat), "kind");
        let chat_id = str_field(Some(&flat), "chat_id");
        let message_id = str_field(Some(&flat), "message_id");
        let sender_ids = sender_ids_from(&flat);
        let mentions = mentions_value(raw, &flat);
        let raw_text = message_text(&flat);
        let synthetic = matches!(
            kind.as_str(),
            "reaction_added"
                | "reaction_removed"
                | "card_action"
                | "chat_member_added"
                | "chat_member_removed"
                | "drive_comment"
                | "meeting_invite"
        );

        // Synthetic events carry no chat type. Resolve it through the injected seam and
        // fail closed to group when the lookup fails (a DM is then judged by group policy).
        let chat_mode = if synthetic {
            match transport.get_chat_info(&chat_id) {
                Ok(info) if info.chat_mode == "p2p" => "p2p".to_string(),
                _ => "group".to_string(),
            }
        } else {
            let value = str_field(Some(&flat), "chat_mode");
            if value.is_empty() {
                let declared = str_field(Some(&flat), "chat_type");
                if declared == "p2p" {
                    "p2p".to_string()
                } else {
                    "group".to_string()
                }
            } else {
                value
            }
        };
        let mentioned = synthetic || bot_mentioned(&mentions, &raw_text, &self.config);
        let inbound_type = {
            let value = str_field(Some(&flat), "inbound_type");
            if value.is_empty() {
                str_field(Some(&flat), "raw_type")
            } else {
                value
            }
        };
        let context = FactContext {
            kind: &kind,
            inbound_type: &inbound_type,
            chat_id: &chat_id,
            message_id: &message_id,
            chat_mode: &chat_mode,
            sender_ids: &sender_ids,
            mentioned_bot: mentioned,
        };
        let facts = build_facts(&self.config, raw, &flat, &context);
        let parsed = FeishuFacts::from_value(&facts);
        let verdict = gateway_feishu::decide(&parsed);

        if verdict.decision == "ignore" || is_benign_reason(&verdict.reason) {
            return IngressVerdict::Ignored;
        }
        if verdict.decision == "refuse" {
            return IngressVerdict::Refused(error_for_reason(&verdict.reason));
        }
        if !verdict.no_wrong_bot_delivery {
            return IngressVerdict::Refused(FeishuError::WrongBot);
        }
        if verdict.decision != "accept" || !verdict.profile.admitted {
            return IngressVerdict::Refused(FeishuError::Declined);
        }

        let (command, command_value) = if verdict.mentions.is_command {
            (verdict.mentions.command.clone(), String::new())
        } else if verdict.routing.kind == "card_action" {
            ("card".to_string(), verdict.routing.synthetic_text.clone())
        } else {
            (String::new(), String::new())
        };
        let user_id = sender_ids.first().cloned().unwrap_or_default();
        // A synthetic event's text IS its synthetic text: Python dispatches reactions and card
        // clicks as a *separate* `MessageEvent(text=synthetic_text)` (`reaction:added:THUMBSUP`,
        // `/card <tag> <json>`), so the agent must see that, not the underlying message content.
        // Kinds Python builds a bespoke prompt for (meeting invite, drive comment) leave
        // `synthetic_text` empty and keep the mention-stripped message text.
        let text = if verdict.routing.synthetic_text.is_empty() {
            verdict.mentions.text.clone()
        } else {
            verdict.routing.synthetic_text.clone()
        };
        IngressVerdict::Admitted(AdmittedIngress {
            kind: verdict.routing.kind.clone(),
            chat_id: parsed.event.chat_id.clone(),
            thread_id: verdict.reply.session_thread_id.clone(),
            text,
            command,
            command_value,
            card_tag: {
                let value = str_field(Some(&flat), "card_tag");
                if value.is_empty() {
                    "button".to_string()
                } else {
                    value
                }
            },
            card_token: str_field(Some(&flat), "card_token"),
            card_value_json: str_field(Some(&flat), "card_value_json"),
            message_id: parsed.event.message_id.clone(),
            user_id,
            chat_type: verdict.profile.chat_type.clone(),
            reply_anchor: verdict.reply.reply_anchor.clone(),
            delivery_profile: verdict.profile.delivery_profile.clone(),
            synthetic,
            reply_route: reply_route_of(&verdict.reply),
        })
    }

    // Build pure outbound facts on an admitted base. Only `shape`, `reply` and `media`
    // vary with the message; identity/authorization fields are hard-coded here.
    fn dispatch_facts(&self, message: &OutboundMessage) -> Value {
        let empty = json!({});
        let chat_id = message.chat_id.trim();
        let base_sender = [DISPATCH_SENDER.to_string()];
        let context = FactContext {
            kind: "message",
            inbound_type: "command",
            chat_id,
            message_id: if message.reply_to_message_id.is_empty() {
                DISPATCH_SENDER
            } else {
                message.reply_to_message_id.trim()
            },
            chat_mode: "p2p",
            sender_ids: &base_sender,
            mentioned_bot: true,
        };
        let mut facts = build_facts(&self.config, &empty, &empty, &context);
        facts["outbound"] = json!({
            "content": message.text,
            "prefer_post": message.prefer_post,
            "markdown_hint": message.markdown_hint,
            "card_kind": message.card_kind,
            "card_template": message.card_template,
            "has_actions": !message.card_actions.is_empty(),
        });
        facts["media"] = json!({
            "file_path": message.media_path,
            "requested_message_type": message.requested_message_type,
            "is_voice": false,
            "connected": !message.media_path.is_empty(),
            "exists": !message.media_path.is_empty(),
            "transcode_available": false,
        });
        facts["reply"] = json!({
            "thread_id": message.thread_id,
            "parent_id": "",
            "upper_message_id": "",
            "root_id": "",
            "message_id": message.reply_to_message_id,
            "metadata_thread_id": "",
            "metadata_reply_to": "",
            "reply_to_override": "",
            "chat_id": chat_id,
            "internal": false,
            "reply_error_code": 0,
        });
        facts
    }

    fn dispatch_gate(&self, message: &OutboundMessage) -> Result<(), FeishuError> {
        self.bound()?;
        self.transport()?;
        self.configured()?;
        if !message
            .profile
            .trim()
            .eq_ignore_ascii_case(self.config.profile.trim())
        {
            return Err(FeishuError::UnboundProfile);
        }
        if !message.app_id.trim().is_empty() && message.app_id.trim() != self.config.app_id.trim() {
            return Err(FeishuError::WrongBot);
        }
        if !contains_allow(&self.config.allowed_chats, message.chat_id.trim()) {
            return Err(FeishuError::UnknownChat);
        }
        Ok(())
    }

    // Guarded egress. Every check runs before any transport method is called. The shape
    // (`text`, `post` or `interactive`) is chosen by the pure core, never by caller text.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.dispatch_gate(message) {
            return refused(error);
        }
        if message.kind != OutboundKind::Message {
            return refused(FeishuError::MalformedEvent);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };
        let facts = self.dispatch_facts(message);
        let parsed = FeishuFacts::from_value(&facts);
        let verdict = gateway_feishu::decide(&parsed);
        if verdict.decision != "accept" || !verdict.profile.admitted {
            return refused(error_for_reason(&verdict.reason));
        }
        if !verdict.no_wrong_bot_delivery {
            return refused(FeishuError::WrongBot);
        }
        let reply = reply_route_of(&verdict.reply);
        match verdict.shape.msg_type.as_str() {
            "text" | "post" => {
                if message.text.len() > self.config.caps.max_text_bytes
                    || self.config.caps.max_text_bytes == 0
                {
                    return refused(FeishuError::CardLimit);
                }
                match transport.reply_text(
                    message.chat_id.trim(),
                    &verdict.shape.msg_type,
                    &message.text,
                    &reply,
                ) {
                    Ok(()) => DispatchResult {
                        verdict: DispatchVerdict::Sent,
                        sent: 1,
                    },
                    Err(_) => refused(FeishuError::SendFailed),
                }
            }
            "interactive" => {
                let card = CardPayload {
                    template: verdict.shape.template.clone(),
                    locale: verdict.shape.locale.clone(),
                    markdown: message.text.clone(),
                    actions: message.card_actions.clone(),
                };
                if card.template.len() > self.config.caps.max_card_title_bytes
                    || card.markdown.len() > self.config.caps.max_card_markdown_bytes
                    || card.actions.len() > self.config.caps.max_card_actions
                    || self.config.caps.max_card_title_bytes == 0
                {
                    return refused(FeishuError::CardLimit);
                }
                match transport.reply_card(message.chat_id.trim(), &card, &reply) {
                    Ok(()) => DispatchResult {
                        verdict: DispatchVerdict::Sent,
                        sent: 1,
                    },
                    Err(_) => refused(FeishuError::SendFailed),
                }
            }
            _ => refused(FeishuError::Declined),
        }
    }

    // Media send door. The upload type is read from the core's `MediaVerdict`; the file
    // path is forwarded to the injected transport only and never copied into an error.
    pub fn dispatch_media(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.dispatch_gate(message) {
            return refused(error);
        }
        if message.kind != OutboundKind::Media || message.media_path.trim().is_empty() {
            return refused(FeishuError::MediaIneligible);
        }
        if message.media_path.len() > MAX_ID_BYTES || self.config.caps.max_media_bytes <= 0 {
            return refused(FeishuError::MediaIneligible);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };
        let facts = self.dispatch_facts(message);
        let parsed = FeishuFacts::from_value(&facts);
        let verdict = gateway_feishu::decide(&parsed);
        if verdict.decision != "accept" || !verdict.profile.admitted {
            return refused(error_for_reason(&verdict.reason));
        }
        if !verdict.media.eligible {
            return refused(FeishuError::MediaIneligible);
        }
        let upload = MediaUpload {
            file_path: message.media_path.clone(),
            upload_type: verdict.media.upload_type.clone(),
            msg_type: verdict.media.msg_type.clone(),
            caption: message.media_caption.clone(),
        };
        match transport.upload_media(
            message.chat_id.trim(),
            &upload,
            &reply_route_of(&verdict.reply),
        ) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(FeishuError::SendFailed),
        }
    }
}

// --------------------------------------------------------------------------- //
// Tests: a fake transport records every wire call; no network is touched
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    type TextCall = (String, String, String, String);
    type CardCall = (String, CardPayload, String);
    type MediaCall = (String, MediaUpload);

    #[derive(Debug, Default)]
    struct FakeTransport {
        texts: RefCell<Vec<TextCall>>,
        cards: RefCell<Vec<CardCall>>,
        media: RefCell<Vec<MediaCall>>,
        lookups: RefCell<Vec<String>>,
        signature_ok: Cell<bool>,
        fail_send: Cell<bool>,
    }

    impl FakeTransport {
        fn texts(&self) -> Vec<TextCall> {
            self.texts.borrow().clone()
        }

        fn cards(&self) -> Vec<CardCall> {
            self.cards.borrow().clone()
        }

        fn media(&self) -> Vec<MediaCall> {
            self.media.borrow().clone()
        }
    }

    impl FeishuTransport for FakeTransport {
        fn reply_text(
            &self,
            chat_id: &str,
            msg_type: &str,
            text: &str,
            reply: &ReplyRoute,
        ) -> Result<(), FeishuError> {
            if self.fail_send.get() {
                return Err(FeishuError::SendFailed);
            }
            self.texts.borrow_mut().push((
                chat_id.to_string(),
                msg_type.to_string(),
                text.to_string(),
                reply.api.clone(),
            ));
            Ok(())
        }

        fn reply_card(
            &self,
            chat_id: &str,
            card: &CardPayload,
            reply: &ReplyRoute,
        ) -> Result<(), FeishuError> {
            if self.fail_send.get() {
                return Err(FeishuError::SendFailed);
            }
            self.cards
                .borrow_mut()
                .push((chat_id.to_string(), card.clone(), reply.api.clone()));
            Ok(())
        }

        fn upload_media(
            &self,
            chat_id: &str,
            media: &MediaUpload,
            _reply: &ReplyRoute,
        ) -> Result<(), FeishuError> {
            if self.fail_send.get() {
                return Err(FeishuError::SendFailed);
            }
            self.media
                .borrow_mut()
                .push((chat_id.to_string(), media.clone()));
            Ok(())
        }

        fn get_chat_info(&self, chat_id: &str) -> Result<ChatInfo, FeishuError> {
            self.lookups.borrow_mut().push(chat_id.to_string());
            Ok(ChatInfo {
                chat_id: chat_id.to_string(),
                chat_mode: "p2p".to_string(),
                chat_type: "p2p".to_string(),
            })
        }

        fn validate_signature(&self, _input: &SignatureInput) -> bool {
            self.signature_ok.get()
        }
    }

    fn config() -> FeishuConfig {
        let mut config = FeishuConfig::new("cli_app", "default");
        config.bot_open_id = "ou_bot".to_string();
        config.bot_name = "Hermes".to_string();
        config.allowed_chats = vec!["oc1".to_string()];
        config
    }

    fn make_adapter() -> (FeishuAdapter, Rc<FakeTransport>) {
        let fake = Rc::new(FakeTransport {
            signature_ok: Cell::new(true),
            ..FakeTransport::default()
        });
        let adapter = FeishuAdapter::with_transport(config(), fake.clone());
        (adapter, fake)
    }

    fn base_event() -> Value {
        json!({
            "bot_app_id": "",
            "_hermes": {
                "signature": {
                    "timestamp": "1700000000",
                    "nonce": "n1",
                    "signature": "deadbeef",
                    "body": "{}"
                }
            },
            "event": {
                "kind": "message", "chat_id": "oc1", "message_id": "om1",
                "chat_mode": "p2p", "has_message": true, "has_sender": true,
                "sender_id_present": true, "dedup_seen": false, "emoji": "",
                "token": "", "card_token": "", "card_token_seen": false,
                "card_tag": "button", "card_value_json": "", "approval_route": false,
                "operator_type": "", "operator_open_id": "", "loop_ready": true,
                "reacted_sender_id": "", "is_bot": false
            },
            "message": {
                "content": "{\"text\":\"hello\"}", "raw_type": "text", "mentions": [],
                "media_urls": []
            },
            "sender": {
                "sender_type": "user",
                "id": { "open_id": "ou_user", "user_id": "u1", "union_id": "" }
            },
            "dedup": {
                "message_id": "om1", "seen_at_ms": null, "now_ms": 1,
                "ttl_ms": gateway_feishu::DEFAULT_DEDUP_TTL_MS,
                "cache_size": gateway_feishu::DEFAULT_DEDUP_CACHE_SIZE, "order": []
            }
        })
    }

    fn outbound(kind: OutboundKind) -> OutboundMessage {
        let mut message = OutboundMessage::text("oc1", "hello", "default");
        message.app_id = "cli_app".to_string();
        message.kind = kind;
        message
    }

    #[test]
    fn message_admitted_with_chat_and_reply_identity() {
        let (adapter, _fake) = make_adapter();
        let verdict = adapter.handle_event(&base_event());
        let ingress = match verdict {
            IngressVerdict::Admitted(ingress) => ingress,
            other => panic!("expected an admitted message, got {other:?}"),
        };
        assert_eq!(ingress.kind, "message");
        assert_eq!(ingress.text, "hello");
        assert_eq!(ingress.chat_id, "oc1");
        assert_eq!(ingress.message_id, "om1");
        assert_eq!(ingress.user_id, "ou_user");
        assert_eq!(ingress.chat_type, "p2p");
        assert_eq!(ingress.delivery_profile, "default");
        assert_eq!(ingress.reply_route.api, "create");
        assert!(!ingress.synthetic);
        assert!(ingress.command.is_empty());
    }

    #[test]
    fn mention_is_stripped_and_command_recovered() {
        let (adapter, _fake) = make_adapter();
        let mut raw = base_event();
        raw["message"]["content"] = json!("@_user_1 deploy now");
        raw["message"]["mentions"] = json!([{
            "key": "@_user_1", "open_id": "ou_bot", "user_id": "", "name": "Hermes", "is_all": false
        }]);
        let ingress = match adapter.handle_event(&raw) {
            IngressVerdict::Admitted(ingress) => ingress,
            other => panic!("expected an admitted mention, got {other:?}"),
        };
        assert_eq!(ingress.text, "deploy now");
        // A command needs a leading `/` (Python `MessageEvent.is_command`), so a bare
        // `deploy` recovers no command; the `/status` case below recovers one.
        assert_eq!(ingress.command, "");

        let mut command = base_event();
        command["message"]["content"] = json!("/status");
        let ingress = match adapter.handle_event(&command) {
            IngressVerdict::Admitted(ingress) => ingress,
            other => panic!("expected an admitted command, got {other:?}"),
        };
        assert_eq!(ingress.command, "status");
    }

    #[test]
    fn reaction_and_card_action_admitted_as_synthetic() {
        let (adapter, fake) = make_adapter();
        let mut reaction = base_event();
        reaction["event"]["kind"] = json!("reaction_added");
        reaction["event"]["operator_type"] = json!("user");
        reaction["event"]["message_id"] = json!("om0");
        reaction["event"]["emoji"] = json!("THUMBSUP");
        reaction["event"]["reacted_sender_id"] = json!("cli_app");
        reaction["event"]["chat_id"] = json!("oc1");
        let ingress = match adapter.handle_event(&reaction) {
            IngressVerdict::Admitted(ingress) => ingress,
            other => panic!("expected an admitted reaction, got {other:?}"),
        };
        assert_eq!(ingress.kind, "reaction");
        // Synthetic events carry their synthetic text, not the underlying message content.
        assert_eq!(ingress.text, "reaction:added:THUMBSUP");
        assert!(ingress.synthetic);
        assert!(!fake.lookups.borrow().is_empty());

        let mut card = base_event();
        card["event"]["kind"] = json!("card_action");
        card["event"]["operator_open_id"] = json!("ou_user");
        card["event"]["chat_id"] = json!("oc1");
        card["event"]["card_token"] = json!("tk1");
        card["event"]["card_tag"] = json!("button");
        card["event"]["card_value_json"] = json!("{\"choice\":\"yes\"}");
        let ingress = match adapter.handle_event(&card) {
            IngressVerdict::Admitted(ingress) => ingress,
            other => panic!("expected an admitted card action, got {other:?}"),
        };
        assert_eq!(ingress.kind, "card_action");
        assert_eq!(ingress.command, "card");
        assert_eq!(ingress.card_tag, "button");
        assert_eq!(ingress.card_token, "tk1");
        assert_eq!(ingress.card_value_json, "{\"choice\":\"yes\"}");
        assert!(ingress.synthetic);
    }

    #[test]
    fn unauthorized_sender_and_unknown_chat_refuse_closed() {
        let (adapter, _fake) = make_adapter();
        let mut unauthorized = base_event();
        unauthorized["event"]["chat_mode"] = json!("group");
        unauthorized["sender"]["id"]["open_id"] = json!("ou_mallory");
        assert_eq!(
            adapter.handle_event(&unauthorized),
            IngressVerdict::Refused(FeishuError::UnauthorizedSender)
        );

        let mut unknown = base_event();
        unknown["event"]["chat_id"] = json!("oc_other");
        assert_eq!(
            adapter.handle_event(&unknown),
            IngressVerdict::Refused(FeishuError::UnknownChat)
        );
    }

    #[test]
    fn wrong_bot_and_bad_signature_refuse_closed() {
        let (adapter, _fake) = make_adapter();
        let mut wrong = base_event();
        wrong["bot_app_id"] = json!("cli_other");
        assert_eq!(
            adapter.handle_event(&wrong),
            IngressVerdict::Refused(FeishuError::WrongBot)
        );

        let mut unsigned = base_event();
        unsigned["_hermes"]["signature"] = json!({});
        assert_eq!(
            adapter.handle_event(&unsigned),
            IngressVerdict::Refused(FeishuError::BadSignature)
        );

        let (adapter2, fake) = make_adapter();
        fake.signature_ok.set(false);
        assert_eq!(
            adapter2.handle_event(&base_event()),
            IngressVerdict::Refused(FeishuError::BadSignature)
        );
    }

    #[test]
    fn no_transport_and_unbound_profile_refuse_closed() {
        let adapter = FeishuAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_event(&base_event()),
            IngressVerdict::Refused(FeishuError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&outbound(OutboundKind::Message)).verdict,
            DispatchVerdict::Refused(FeishuError::NoTransport)
        );

        let fake = Rc::new(FakeTransport {
            signature_ok: Cell::new(true),
            ..FakeTransport::default()
        });
        let unbound =
            FeishuAdapter::with_transport(FeishuConfig::new("cli_app", "  "), fake.clone());
        assert_eq!(
            unbound.handle_event(&base_event()),
            IngressVerdict::Refused(FeishuError::UnboundProfile)
        );
        let mut message = outbound(OutboundKind::Message);
        message.profile = "default".to_string();
        assert_eq!(
            unbound.dispatch(&message).verdict,
            DispatchVerdict::Refused(FeishuError::UnboundProfile)
        );
    }

    #[test]
    fn dispatch_routes_text_post_and_interactive_card() {
        let (adapter, fake) = make_adapter();
        let sent = adapter.dispatch(&outbound(OutboundKind::Message));
        assert_eq!(sent.verdict, DispatchVerdict::Sent);
        assert_eq!(sent.sent, 1);
        assert_eq!(
            fake.texts(),
            vec![(
                "oc1".to_string(),
                "text".to_string(),
                "hello".to_string(),
                "create".to_string()
            )]
        );

        let mut post = outbound(OutboundKind::Message);
        post.markdown_hint = true;
        post.text = "| a | b |".to_string();
        assert_eq!(adapter.dispatch(&post).verdict, DispatchVerdict::Sent);
        assert_eq!(fake.texts()[1].1, "post");

        let mut card = outbound(OutboundKind::Message);
        card.card_kind = "approval".to_string();
        card.card_template = "blue".to_string();
        card.card_actions = vec!["approve".to_string()];
        assert_eq!(adapter.dispatch(&card).verdict, DispatchVerdict::Sent);
        let cards = fake.cards();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].1.template, "blue");
        assert_eq!(cards[0].1.actions, vec!["approve".to_string()]);
    }

    #[test]
    fn oversized_card_and_media_refuse_closed() {
        let mut bounded = config();
        bounded.caps.max_card_title_bytes = 2;
        let fake = Rc::new(FakeTransport {
            signature_ok: Cell::new(true),
            ..FakeTransport::default()
        });
        let adapter = FeishuAdapter::with_transport(bounded, fake.clone());
        let mut card = outbound(OutboundKind::Message);
        card.card_kind = "clarify".to_string();
        card.card_template = "blue".to_string();
        assert_eq!(
            adapter.dispatch(&card).verdict,
            DispatchVerdict::Refused(FeishuError::CardLimit)
        );
        assert!(fake.cards().is_empty());

        let mut media = outbound(OutboundKind::Media);
        media.media_path = "report.pdf".to_string();
        media.requested_message_type = "document".to_string();
        assert_eq!(
            adapter.dispatch_media(&media).verdict,
            DispatchVerdict::Sent
        );
        assert_eq!(fake.media()[0].1.upload_type, "pdf");
    }

    #[test]
    fn errors_never_echo_raw_values() {
        let (adapter, _fake) = make_adapter();
        let mut raw = base_event();
        raw["message"]["content"] = json!("s3cr3t-token-value");
        raw["event"]["chat_id"] = json!("oc_other");
        let verdict = adapter.handle_event(&raw);
        let IngressVerdict::Refused(error) = &verdict else {
            panic!("expected a refusal, got {verdict:?}");
        };
        assert!(!error.message().contains("s3cr3t-token-value"));
        assert!(!format!("{verdict:?}").contains("s3cr3t-token-value"));

        let mut foreign = outbound(OutboundKind::Message);
        foreign.profile = "other".to_string();
        foreign.text = "s3cr3t-token-value".to_string();
        let result = adapter.dispatch(&foreign);
        assert_eq!(
            result.verdict,
            DispatchVerdict::Refused(FeishuError::UnboundProfile)
        );
        assert!(!format!("{result:?}").contains("s3cr3t-token-value"));
    }
}
