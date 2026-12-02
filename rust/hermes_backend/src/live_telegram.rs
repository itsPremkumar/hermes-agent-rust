// Live, fail-closed TELEGRAM platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the platform whose Python adapter lives at
// `plugins/platforms/telegram/adapter.py`. It is a shell, not a client:
//
// - Every decision is delegated to the byte-verified pure core in `gateway_telegram.rs`
//   (`TelegramFacts::from_value` + `decide`, 79 fixtures). This module adds no decision
//   rule of its own; it only maps a raw Bot API update object into the injected facts
//   shape, executes the verdict, and carries the verdict's fields back to the host.
// - The impure edge is exactly ONE seam: `TelegramTransport`. The adapter only ever
//   calls `send_message` / `answer_callback` / `send_media` on a transport the host
//   injected at construction. There is no default client, no HTTP, no socket and no
//   fake success: with no transport, every operation refuses closed.
// - All config is injected through `TelegramConfig` / `TelegramCaps` (bot id, username,
//   profile, allowlists, scope flags, reach caps). Nothing here derives a home, reads an
//   env var, reads a clock, resolves a profile from process globals, or opens a file.
//   The host binds the owning profile scope before constructing the adapter.
// - Per-update host state that is not present in a Bot API update (dedup claim/receipt,
//   a stamped bot id for the wrong-bot seam) is injected by the caller under the
//   reserved `_hermes` object. Absent state always fails closed (fresh, unstamped).
//
// No emitted error or refusal carries a raw update, text, caption, chat id, username,
// token or config value: errors are a closed vocabulary of static sentences. User text
// travels only inside an admitted `AdmittedIngress`, which is a routing payload, not a
// log or an error. This module logs nothing.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_telegram;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `TelegramAdapter` with a real `TelegramTransport` (Bot API client) from the owning
// profile's bound activity scope. Until then this module is inert: no branch constructs
// it, no transport implementation exists in this crate, and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_telegram::{self, TelegramFacts};

// Maximum accepted length of a callback query id (Bot API ids are short opaque strings).
pub const MAX_CALLBACK_ID_BYTES: usize = 64;
// Maximum accepted length of an opaque media file id or a send chat id.
pub const MAX_FILE_ID_BYTES: usize = 512;
pub const MAX_TARGET_BYTES: usize = 256;
// Synthetic user id stamped on egress facts; it is a constant, never caller text.
const DISPATCH_SENDER: &str = "dispatch";

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    WrongBot,
    CrossProfile,
    MalformedUpdate,
    UnknownChat,
    UnservedProfile,
    UnauthorizedSender,
    Duplicate,
    MediaIneligible,
    WrongBotAddress,
    AuthzDenied,
    TransportFailed,
    Refused,
}

impl TelegramError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::CrossProfile => "cross_profile",
            Self::MalformedUpdate => "malformed_update",
            Self::UnknownChat => "unknown_chat",
            Self::UnservedProfile => "unserved_profile",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::Duplicate => "duplicate",
            Self::MediaIneligible => "media_ineligible",
            Self::WrongBotAddress => "wrong_bot_address",
            Self::AuthzDenied => "authz_denied",
            Self::TransportFailed => "transport_failed",
            Self::Refused => "refused",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: Telegram transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: Telegram bot identity is not configured",
            Self::WrongBot => "refused: bot identity mismatch",
            Self::CrossProfile => "refused: cross-profile delivery refused",
            Self::MalformedUpdate => "refused: Telegram update is malformed",
            Self::UnknownChat => "refused: chat is not known",
            Self::UnservedProfile => "refused: profile is not served",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::Duplicate => "refused: update is a duplicate",
            Self::MediaIneligible => "refused: media is ineligible",
            Self::WrongBotAddress => "refused: command is addressed to another bot",
            Self::AuthzDenied => "refused: authorization denied",
            Self::TransportFailed => "refused: Telegram transport rejected the operation",
            Self::Refused => "refused: Telegram update denied by policy",
        }
    }
}

impl std::fmt::Display for TelegramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for TelegramError {}

// Map a closed reason string from the pure core to a closed error variant. The mapping
// is total; an unrecognised reason degrades to `Refused`, never to caller text.
fn error_for_reason(reason: &str) -> TelegramError {
    match reason {
        "unbound_secondary" | "unscoped_profile" => TelegramError::UnboundProfile,
        "unknown_chat" => TelegramError::UnknownChat,
        "unserved_profile" => TelegramError::UnservedProfile,
        "no_delivery_adapter" => TelegramError::NoTransport,
        "wrong_bot" | "no_wrong_bot_delivery" => TelegramError::WrongBot,
        "wrong_bot_address" => TelegramError::WrongBotAddress,
        "missing_sender" | "bots_disabled" | "bot_not_mentioned" => {
            TelegramError::UnauthorizedSender
        }
        "authz_denied" => TelegramError::AuthzDenied,
        "duplicate" => TelegramError::Duplicate,
        "media_ineligible" => TelegramError::MediaIneligible,
        "malformed"
        | "missing_chat"
        | "missing_callback_id"
        | "missing_inline_id"
        | "missing_ids"
        | "unknown_event" => TelegramError::MalformedUpdate,
        _ => TelegramError::Refused,
    }
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected Bot API client. No implementation here has I/O.
// --------------------------------------------------------------------------- //

// One already-validated text send. Fields are the pure core's outbound verdict; the
// transport owns chat/target resolution to the Bot API method and any HTTP framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSend {
    pub chat_id: String,
    pub thread_id: String,
    pub text: String,
    // Empty means plain text (no `parse_mode` parameter on the wire).
    pub parse_mode: String,
    pub reply_to_message_id: String,
    pub disable_notification: bool,
}

// Opaque media reference. `file_id` is a host token: it is forwarded to the transport
// and never copied into an error, a verdict or a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSend {
    pub chat_id: String,
    pub thread_id: String,
    // One of `gateway_telegram::MEDIA_KINDS`.
    pub kind: String,
    pub file_id: String,
    pub caption: String,
    pub parse_mode: String,
}

pub trait TelegramTransport {
    fn send_message(&self, send: &MessageSend) -> Result<(), TelegramError>;
    fn answer_callback(&self, callback_id: &str) -> Result<(), TelegramError>;
    fn send_media(&self, send: &MediaSend) -> Result<(), TelegramError>;
}

// --------------------------------------------------------------------------- //
// Explicit configuration. No env, clock, home or process-global reads anywhere.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelegramCaps {
    pub max_doc_bytes: i64,
    pub menu_max: i64,
    pub dedup_ttl_ms: i64,
    pub dedup_cap: i64,
}

impl Default for TelegramCaps {
    fn default() -> Self {
        Self {
            max_doc_bytes: gateway_telegram::DEFAULT_MAX_DOC_BYTES,
            menu_max: gateway_telegram::DEFAULT_MENU_MAX_COMMANDS,
            dedup_ttl_ms: gateway_telegram::DEFAULT_DEDUP_TTL_MS,
            dedup_cap: gateway_telegram::DEFAULT_SEEN_CAP,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramConfig {
    pub bot_id: String,
    pub bot_username: String,
    // Bound profile; doubles as the transport profile in the injected auth facts.
    pub profile: String,
    pub caps: TelegramCaps,

    // Chat allowlist. `chats_configured = false` means no chat is known -> refuse all.
    pub chats_configured: bool,
    pub allowed_chats: Vec<String>,
    pub allow_from: Vec<String>,
    pub group_allow_from: Vec<String>,
    pub allow_from_present: bool,
    pub group_allow_from_present: bool,
    pub env_allowed_users: Vec<String>,
    pub env_allow_all_users: bool,
    pub env_configured: bool,
    pub unauthorized_dm_behavior: String,
    pub auth_check_decision: Option<bool>,
    pub allow_bots: String,

    // Multiplex scope facts, all injected. Defaults are single-profile and bound.
    pub multiplex_active: bool,
    pub scope_bound: bool,
    pub profile_bound: bool,
    pub is_secondary: bool,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub delivery_profile: String,

    // Registered command menu entries (name, description).
    pub command_entries: Vec<(String, String)>,
}

impl TelegramConfig {
    pub fn new(
        bot_id: impl Into<String>,
        bot_username: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        let profile = profile.into();
        let served_profiles = if profile.trim().is_empty() {
            Vec::new()
        } else {
            vec![profile.clone()]
        };
        Self {
            bot_id: bot_id.into(),
            bot_username: bot_username.into(),
            profile,
            caps: TelegramCaps::default(),
            chats_configured: false,
            allowed_chats: Vec::new(),
            allow_from: Vec::new(),
            group_allow_from: Vec::new(),
            allow_from_present: false,
            group_allow_from_present: false,
            env_allowed_users: Vec::new(),
            env_allow_all_users: false,
            env_configured: false,
            unauthorized_dm_behavior: gateway_telegram::DEFAULT_UNAUTHORIZED_DM.to_string(),
            auth_check_decision: None,
            allow_bots: "none".to_string(),
            multiplex_active: false,
            scope_bound: true,
            profile_bound: true,
            is_secondary: false,
            route_profile: String::new(),
            served_profiles,
            delivery_profile: String::new(),
            command_entries: Vec::new(),
        }
    }
}

// Egress message. `profile` must equal the adapter's bound profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub text: String,
    pub thread_id: String,
    pub profile: String,
    pub reply_to: String,
    pub reply_mode: String,
    pub chunk_index: i64,
    pub markdown_requested: bool,
    pub entity_parse_ok: bool,
    pub html_template: bool,
    pub notifications_mode: String,
    pub notify: bool,
    pub is_approval_prompt: bool,
}

impl OutboundMessage {
    pub fn new(
        target: impl Into<String>,
        text: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        Self {
            target: target.into(),
            text: text.into(),
            thread_id: String::new(),
            profile: profile.into(),
            reply_to: String::new(),
            reply_mode: "first".to_string(),
            chunk_index: 0,
            markdown_requested: false,
            entity_parse_ok: false,
            html_template: false,
            notifications_mode: "important".to_string(),
            notify: false,
            is_approval_prompt: false,
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts handed back to the host
// --------------------------------------------------------------------------- //

// Routing payload for an admitted update. This is where the host reads the chat id,
// thread id, text, command, eligible media, reply anchor, callback id and target profile.
// It carries no secret, token or personal field beyond the message content itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedIngress {
    pub kind: String,
    pub chat_id: String,
    pub thread_id: String,
    pub text: String,
    pub command: String,
    pub media: Vec<String>,
    pub reply_anchor: String,
    pub callback_id: String,
    pub query_id: String,
    pub profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(AdmittedIngress),
    // Admitted, but the canonical identity routes the turn to a served profile other
    // than the receiving bot's bound profile.
    Route(AdmittedIngress),
    Ignored,
    Refused(TelegramError),
}

impl IngressVerdict {
    pub fn is_admitted(self) -> bool {
        matches!(self, Self::Admit(_) | Self::Route(_))
    }

    pub fn refusal(self) -> Option<TelegramError> {
        match self {
            Self::Refused(error) => Some(error),
            _ => None,
        }
    }

    pub fn ingress(self) -> Option<AdmittedIngress> {
        match self {
            Self::Admit(ingress) | Self::Route(ingress) => Some(ingress),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    Refused(TelegramError),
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

    pub fn refusal(&self) -> Option<TelegramError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: TelegramError) -> DispatchResult {
    DispatchResult {
        verdict: DispatchVerdict::Refused(error),
        sent: 0,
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

fn int_field(v: Option<&Value>, key: &str) -> Option<i64> {
    v.and_then(|obj| obj.get(key)).and_then(Value::as_i64)
}

// Telegram ids arrive as JSON numbers; a string form is accepted for hosts that carry
// `@username` targets. Anything else is an absent id.
fn id_field(v: Option<&Value>, key: &str) -> String {
    match v.and_then(|obj| obj.get(key)) {
        Some(Value::Number(number)) => number.as_i64().map(|id| id.to_string()).unwrap_or_default(),
        Some(Value::String(text)) => text.trim().to_string(),
        _ => String::new(),
    }
}

fn host_field<'a>(update: &'a Value, key: &str) -> Option<&'a Value> {
    update.get("_hermes").and_then(|host| host.get(key))
}

fn host_bool(update: &Value, key: &str, default: bool) -> bool {
    host_field(update, key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn host_i64(update: &Value, key: &str, default: i64) -> i64 {
    host_field(update, key)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

fn host_i64_opt(update: &Value, key: &str) -> Option<i64> {
    host_field(update, key).and_then(Value::as_i64)
}

fn host_str(update: &Value, key: &str) -> String {
    host_field(update, key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn host_strings(update: &Value, key: &str) -> Vec<String> {
    host_field(update, key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn normalized_chat_type(raw: &str, is_forum: bool) -> String {
    let trimmed = raw.trim();
    let lowered = if trimmed.is_empty() {
        "dm".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    };
    match lowered.as_str() {
        "private" => "dm".to_string(),
        "supergroup" => {
            if is_forum {
                "forum".to_string()
            } else {
                "group".to_string()
            }
        }
        "group" | "forum" | "channel" => lowered,
        _ => "dm".to_string(),
    }
}

fn contains_ci(list: &[String], needle: &str) -> bool {
    let wanted = needle.trim().to_ascii_lowercase();
    !wanted.is_empty()
        && list
            .iter()
            .any(|entry| entry.trim().to_ascii_lowercase() == wanted)
}

// Chat ids are numeric in Bot API updates; compare their canonical string form.
fn chat_known(config: &TelegramConfig, chat_id: &str) -> bool {
    config.chats_configured
        && !chat_id.is_empty()
        && config
            .allowed_chats
            .iter()
            .any(|entry| entry.trim() == chat_id)
}

fn is_service_message(message: &serde_json::Map<String, Value>) -> bool {
    const KEYS: &[&str] = &[
        "new_chat_members",
        "left_chat_member",
        "new_chat_title",
        "new_chat_photo",
        "delete_chat_photo",
        "group_chat_created",
        "supergroup_chat_created",
        "channel_chat_created",
        "migrate_to_chat_id",
        "migrate_from_chat_id",
        "pinned_message",
        "message_auto_delete_timer_changed",
    ];
    KEYS.iter().any(|key| message.contains_key(*key))
}

fn kind_of(update: &Value) -> String {
    for key in [
        "message",
        "edited_message",
        "channel_post",
        "callback_query",
        "inline_query",
        "my_chat_member",
        "chat_member",
        "message_reaction",
    ] {
        if let Some(object) = update.get(key).and_then(Value::as_object) {
            if key == "message" && is_service_message(object) {
                return "service_message".to_string();
            }
            return key.to_string();
        }
    }
    "unknown".to_string()
}

fn message_object<'a>(update: &'a Value, kind: &str) -> Option<&'a Value> {
    match kind {
        "callback_query" => update.get("callback_query")?.get("message"),
        "inline_query" => None,
        "service_message" => update.get("message"),
        _ => update.get(kind),
    }
}

fn sender_object<'a>(update: &'a Value, kind: &str) -> Option<&'a Value> {
    let outer = match kind {
        "callback_query" => update.get("callback_query"),
        "inline_query" => update.get("inline_query"),
        "service_message" => update.get("message"),
        _ => update.get(kind),
    }?;
    outer
        .get("from")
        .or_else(|| outer.get("user"))
        .or_else(|| outer.get("actor_chat"))
        .or_else(|| outer.get("sender_chat"))
}

fn member_action(update: &Value, kind: &str) -> String {
    let Some(object) = update.get(kind) else {
        return String::new();
    };
    let member = object
        .get("new_chat_member")
        .or_else(|| object.get("old_chat_member"));
    member
        .and_then(|entry| entry.get("status"))
        .and_then(Value::as_str)
        .or_else(|| {
            member
                .and_then(|entry| entry.get("member"))
                .and_then(|entry| entry.get("status"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_string()
}

fn text_of(update: &Value, kind: &str, message: Option<&Value>) -> String {
    match kind {
        "callback_query" => str_field(update.get("callback_query"), "data"),
        "inline_query" => str_field(update.get("inline_query"), "query"),
        _ => {
            let Some(message) = message else {
                return String::new();
            };
            let text = str_field(Some(message), "text");
            if text.is_empty() {
                str_field(Some(message), "caption")
            } else {
                text
            }
        }
    }
}

// ASCII-only handles: the same alphabet as `telegram_ids.py::_TELEGRAM_USERNAME_RE`.
fn collect_handles(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut handles: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'@' {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len()
                && end - start < 32
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
            {
                end += 1;
            }
            if end > start {
                handles.push(text[start..end].to_ascii_lowercase());
                index = end;
                continue;
            }
        }
        index += 1;
    }
    handles
}

fn leading_handles(text: &str) -> Vec<String> {
    let Some(first) = text.split_whitespace().next() else {
        return Vec::new();
    };
    let Some(handle) = first.strip_prefix('@') else {
        return Vec::new();
    };
    if handle.is_empty() || handle.len() > 32 {
        return Vec::new();
    }
    if handle
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        vec![handle.to_ascii_lowercase()]
    } else {
        Vec::new()
    }
}

fn foreign_target(text: &str, own_username: &str) -> String {
    let own = own_username.trim().to_ascii_lowercase();
    for token in text.split_whitespace() {
        let Some(at) = token.rfind('@') else {
            continue;
        };
        if at == 0 {
            continue;
        }
        let handle = &token[at + 1..];
        if !handle.is_empty() && handle != own {
            return handle.to_ascii_lowercase();
        }
    }
    String::new()
}

fn extract_media(message: Option<&Value>) -> (String, i64, bool, bool) {
    let Some(message) = message else {
        return (String::new(), 0, false, false);
    };
    let caption_present = message.get("caption").is_some();
    for kind in gateway_telegram::MEDIA_KINDS {
        let Some(value) = message.get(*kind) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let mut file_size = int_field(Some(value), "file_size").unwrap_or(0);
        let has_file = if *kind == "photo" {
            match value.as_array().and_then(|items| items.last()) {
                Some(last) => {
                    file_size = int_field(Some(last), "file_size").unwrap_or(0);
                    !str_field(Some(last), "file_id").is_empty()
                }
                None => false,
            }
        } else {
            !str_field(Some(value), "file_id").is_empty()
        };
        return ((*kind).to_string(), file_size, has_file, caption_present);
    }
    (String::new(), 0, false, caption_present)
}

// `internal_origin` distinguishes the adapter's own synthesized outbound dispatch from an
// inbound human sender; see `gateway_telegram::AuthFacts::internal_origin`.
#[allow(clippy::too_many_arguments)]
fn auth_value(
    config: &TelegramConfig,
    user_id: String,
    chat_type: String,
    is_bot: bool,
    mentioned_bot: bool,
    chat_known: bool,
    transport_present: bool,
    internal_origin: bool,
) -> Value {
    json!({
        "user_id": user_id,
        "chat_type": chat_type,
        "allow_from": config.allow_from,
        "group_allow_from": config.group_allow_from,
        "allow_from_present": config.allow_from_present,
        "group_allow_from_present": config.group_allow_from_present,
        "env_allowed_users": config.env_allowed_users,
        "env_allow_all_users": config.env_allow_all_users,
        "env_configured": config.env_configured,
        "unauthorized_dm_behavior": config.unauthorized_dm_behavior,
        "auth_check_decision": config.auth_check_decision,
        "is_bot": is_bot,
        "allow_bots": config.allow_bots,
        "mentioned_bot": mentioned_bot,
        "multiplex_active": config.multiplex_active,
        "scope_bound": config.scope_bound,
        "profile_bound": config.profile_bound,
        "is_secondary": config.is_secondary,
        "transport_profile": config.profile,
        "route_profile": config.route_profile,
        "served_profiles": config.served_profiles,
        "delivery_profile": config.delivery_profile,
        "delivery_adapter_present": transport_present,
        "chat_known": chat_known,
        "internal_origin": internal_origin,
    })
}

fn default_media_value(max_bytes: i64) -> Value {
    json!({
        "kind": "", "file_size": 0, "max_bytes": max_bytes,
        "has_file": false, "caption_present": false,
    })
}

fn default_dedup_value(key: &str, caps: TelegramCaps) -> Value {
    json!({
        "key": key, "seen": false, "pending": false, "seen_at_ms": null,
        "now_ms": 0, "ttl_ms": caps.dedup_ttl_ms, "order": [], "cap": caps.dedup_cap,
        "accepted": false, "completed": false, "failed": false,
    })
}

// Build the exact nested shape `TelegramFacts::from_value` consumes. Returns the
// callback and inline ids alongside the facts because `decide` does not carry them.
fn facts_for_update(
    update: &Value,
    config: &TelegramConfig,
    bot_id: &str,
    transport_present: bool,
    update_id: i64,
) -> (Value, String, String) {
    let kind = kind_of(update);
    let message = message_object(update, &kind);
    let sender = sender_object(update, &kind);
    let chat = message.and_then(|msg| msg.get("chat"));

    let chat_id_raw = id_field(chat, "id");
    let user_id = id_field(sender, "id");
    let is_bot = bool_field(sender, "is_bot");
    let raw_chat_type = str_field(chat, "type");
    let is_forum = bool_field(chat, "is_forum");
    let chat_type = normalized_chat_type(&raw_chat_type, is_forum);
    let thread_id_raw = int_field(message, "message_thread_id");
    let is_topic_message = bool_field(message, "is_topic_message");
    let reply_to_raw = int_field(
        message.and_then(|msg| msg.get("reply_to_message")),
        "message_id",
    )
    .map(|id| id.to_string())
    .unwrap_or_default();
    let message_id = int_field(message, "message_id")
        .map(|id| id.to_string())
        .unwrap_or_default();

    let text = text_of(update, &kind, message);
    let handles = collect_handles(&text);
    let leading = leading_handles(&text);
    let foreign = foreign_target(&text, &config.bot_username);
    let mentioned_bot = contains_ci(&handles, &config.bot_username);
    let known = chat_known(config, &chat_id_raw);

    let callback_id = str_field(update.get("callback_query"), "id");
    let query_id = str_field(update.get("inline_query"), "id");
    let has_message = matches!(
        kind.as_str(),
        "message" | "edited_message" | "channel_post" | "callback_query" | "message_reaction"
    ) && message.is_some();

    let event = json!({
        "kind": kind,
        "update_id": update_id,
        "bot_id": bot_id,
        "has_message": has_message,
        "has_sender": sender.is_some(),
        "sender_id_present": !user_id.is_empty(),
        "chat_id_present": !chat_id_raw.is_empty(),
        "callback_id_present": !callback_id.is_empty(),
        "inline_id_present": !query_id.is_empty(),
        "chat_member_action": member_action(update, &kind),
        "is_service": false,
        "seen": host_bool(update, "seen", false),
        "pending": host_bool(update, "pending", false),
        "failed": host_bool(update, "failed", false),
    });

    let entries: Vec<Value> = config
        .command_entries
        .iter()
        .map(|(name, description)| json!({"name": name, "description": description}))
        .collect();
    let command = json!({
        "raw_text": text,
        "bot_username": config.bot_username,
        "leading_handles": leading,
        "mentioned_usernames": handles,
        "foreign_command_target": foreign,
        "entries": entries,
        "menu_max": config.caps.menu_max,
    });

    let auth = auth_value(
        config,
        user_id,
        chat_type,
        is_bot,
        mentioned_bot,
        known,
        transport_present,
        false,
    );

    let identity = json!({
        "raw_chat_type": raw_chat_type,
        "is_forum": is_forum,
        "thread_id_raw": thread_id_raw,
        "is_topic_message": is_topic_message,
        "reply_to_raw": reply_to_raw,
        "chat_id_raw": chat_id_raw,
        "message_id": message_id,
        "internal": host_bool(update, "internal", false),
    });

    let (media_kind, file_size, has_file, caption_present) = extract_media(message);
    let media = json!({
        "kind": media_kind,
        "file_size": file_size,
        "max_bytes": config.caps.max_doc_bytes,
        "has_file": has_file,
        "caption_present": caption_present,
    });

    let dedup = json!({
        "key": format!("{bot_id}:{update_id}"),
        "seen": host_bool(update, "seen", false),
        "pending": host_bool(update, "pending", false),
        "seen_at_ms": host_i64_opt(update, "seen_at_ms"),
        "now_ms": host_i64(update, "now_ms", 0),
        "ttl_ms": config.caps.dedup_ttl_ms,
        "order": host_strings(update, "order"),
        "cap": config.caps.dedup_cap,
        "accepted": host_bool(update, "accepted", true),
        "completed": host_bool(update, "completed", false),
        "failed": host_bool(update, "failed", false),
    });

    // Ingress does not decide parse mode or a send target: leave outbound neutral.
    let outbound = json!({
        "target_ref": "", "content": "", "thread_id": "", "reply_mode": "off",
        "chunk_index": 0, "reply_to": "", "markdown_requested": false,
        "entity_parse_ok": false, "html_template": false, "notifications_mode": "",
        "notify": false, "is_approval_prompt": false,
    });

    let facts = json!({
        "event": event,
        "command": command,
        "auth": auth,
        "identity": identity,
        "media": media,
        "dedup": dedup,
        "outbound": outbound,
    });
    (facts, callback_id, query_id)
}

fn admitted_from(
    verdict: &gateway_telegram::TelegramVerdict,
    callback_id: String,
    query_id: String,
) -> AdmittedIngress {
    let command = if verdict.command.effective_type == "command" {
        verdict.command.name.clone()
    } else {
        String::new()
    };
    let media = if verdict.media.eligible {
        vec![verdict.media.kind.clone()]
    } else {
        Vec::new()
    };
    AdmittedIngress {
        kind: verdict.routing.kind.clone(),
        chat_id: verdict.identity.chat_id.clone(),
        thread_id: verdict.identity.thread_id.clone(),
        text: verdict.command.text.clone(),
        command,
        media,
        reply_anchor: verdict.identity.reply_anchor.clone(),
        callback_id,
        query_id,
        profile: verdict.auth.delivery_profile.clone(),
    }
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct TelegramAdapter {
    config: TelegramConfig,
    transport: Option<Rc<dyn TelegramTransport>>,
}

impl std::fmt::Debug for TelegramAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl TelegramAdapter {
    // No transport: every operation that would touch the Bot API refuses closed.
    pub fn new(config: TelegramConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: TelegramConfig, transport: Rc<dyn TelegramTransport>) -> Self {
        Self {
            config,
            transport: Some(transport),
        }
    }

    pub fn profile(&self) -> &str {
        &self.config.profile
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    fn bound(&self) -> Result<(), TelegramError> {
        if self.config.profile.trim().is_empty() {
            Err(TelegramError::UnboundProfile)
        } else {
            Ok(())
        }
    }

    fn transport(&self) -> Result<&Rc<dyn TelegramTransport>, TelegramError> {
        self.transport.as_ref().ok_or(TelegramError::NoTransport)
    }

    // Map a raw Bot API update object into the pure core, then execute the verdict.
    // All non-update facts come from the injected config; per-update host state comes
    // from the reserved `_hermes` object. No value is echoed into an error.
    pub fn handle_update(&self, update: &Value) -> IngressVerdict {
        if self.bound().is_err() {
            return IngressVerdict::Refused(TelegramError::UnboundProfile);
        }
        if self.transport.is_none() {
            return IngressVerdict::Refused(TelegramError::NoTransport);
        }
        if !update.is_object() {
            return IngressVerdict::Refused(TelegramError::MalformedUpdate);
        }

        if self.config.bot_id.trim().is_empty() {
            return IngressVerdict::Refused(TelegramError::NotConfigured);
        }
        let injected_bot = host_str(update, "bot_id");
        let bot_id = if injected_bot.is_empty() {
            self.config.bot_id.clone()
        } else {
            injected_bot
        };
        if bot_id != self.config.bot_id {
            return IngressVerdict::Refused(TelegramError::WrongBot);
        }

        let update_id = int_field(Some(update), "update_id").unwrap_or(0);
        if update_id <= 0 {
            return IngressVerdict::Refused(TelegramError::MalformedUpdate);
        }

        let (facts, callback_id, query_id) =
            facts_for_update(update, &self.config, &bot_id, true, update_id);
        let parsed = TelegramFacts::from_value(&facts);
        let verdict = gateway_telegram::decide(&parsed);

        if !verdict.no_wrong_bot_delivery {
            return IngressVerdict::Refused(TelegramError::WrongBot);
        }
        match verdict.decision.as_str() {
            "ignore" => IngressVerdict::Ignored,
            "accept" if verdict.auth.admitted => {
                let ingress = admitted_from(&verdict, callback_id, query_id);
                if !self.config.route_profile.is_empty()
                    && self.config.route_profile != self.config.profile
                {
                    IngressVerdict::Route(ingress)
                } else {
                    IngressVerdict::Admit(ingress)
                }
            }
            "refuse" => IngressVerdict::Refused(error_for_reason(&verdict.reason)),
            _ => IngressVerdict::Refused(TelegramError::Refused),
        }
    }

    // Pure egress facts: an admitted base plus the caller's outbound payload. The
    // base is hard-coded (never derived from caller text), so only the outbound
    // verdict can vary with the message.
    fn dispatch_facts(&self, message: &OutboundMessage) -> Value {
        let config = &self.config;
        let auth = auth_value(
            config,
            DISPATCH_SENDER.to_string(),
            "dm".to_string(),
            false,
            false,
            true,
            true,
            true,
        );
        json!({
            "event": {
                "kind": "message", "update_id": 1, "bot_id": config.bot_id,
                "has_message": true, "has_sender": true, "sender_id_present": true,
                "chat_id_present": true, "callback_id_present": false,
                "inline_id_present": false, "chat_member_action": "",
                "is_service": false, "seen": false, "pending": false, "failed": false,
            },
            "command": {
                "raw_text": "", "bot_username": config.bot_username,
                "leading_handles": [], "mentioned_usernames": [],
                "foreign_command_target": "", "entries": [], "menu_max": config.caps.menu_max,
            },
            "auth": auth,
            "identity": {
                "raw_chat_type": "private", "is_forum": false, "thread_id_raw": null,
                "is_topic_message": false, "reply_to_raw": "", "chat_id_raw": message.target,
                "message_id": "", "internal": false,
            },
            "media": default_media_value(config.caps.max_doc_bytes),
            "dedup": default_dedup_value(&format!("{}:dispatch", config.bot_id), config.caps),
            "outbound": {
                "target_ref": message.target,
                "content": message.text,
                "thread_id": message.thread_id,
                "reply_mode": message.reply_mode,
                "chunk_index": message.chunk_index,
                "reply_to": message.reply_to,
                "markdown_requested": message.markdown_requested,
                "entity_parse_ok": message.entity_parse_ok,
                "html_template": message.html_template,
                "notifications_mode": message.notifications_mode,
                "notify": message.notify,
                "is_approval_prompt": message.is_approval_prompt,
            },
        })
    }

    // Admit through the pure core FIRST; only then touch the injected transport. The
    // wire parameters are read from the core's outbound verdict, never from raw input.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        if self.transport.is_none() {
            return refused(TelegramError::NoTransport);
        }
        if message.profile != self.config.profile {
            return refused(TelegramError::CrossProfile);
        }
        if message.target.trim().is_empty() || message.target.len() > MAX_TARGET_BYTES {
            return refused(TelegramError::MalformedUpdate);
        }
        if message.text.is_empty() {
            return refused(TelegramError::MalformedUpdate);
        }

        let facts = self.dispatch_facts(message);
        let parsed = TelegramFacts::from_value(&facts);
        let verdict = gateway_telegram::decide(&parsed);
        if verdict.decision != "accept" || !verdict.auth.admitted {
            return refused(error_for_reason(&verdict.reason));
        }
        if !verdict.no_wrong_bot_delivery {
            return refused(TelegramError::WrongBot);
        }

        let outbound = &verdict.outbound;
        let send = MessageSend {
            chat_id: outbound.chat_id.clone(),
            thread_id: outbound.thread_id.clone(),
            text: message.text.clone(),
            parse_mode: outbound.parse_mode.clone(),
            reply_to_message_id: outbound.reply_to_message_id.clone(),
            disable_notification: outbound.disable_notification,
        };
        match self
            .transport()
            .expect("transport checked above")
            .send_message(&send)
        {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(TelegramError::TransportFailed),
        }
    }

    // Acknowledge an admitted callback query. The id is validated before the call;
    // no data, text or chat id is forwarded through this door.
    pub fn answer_callback(&self, callback_id: &str) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };
        let id = callback_id.trim();
        if id.is_empty() || id.len() > MAX_CALLBACK_ID_BYTES {
            return refused(TelegramError::MalformedUpdate);
        }
        match transport.answer_callback(id) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(TelegramError::TransportFailed),
        }
    }

    // Media send door. Kind is checked against the pinned core list; the opaque file
    // id is forwarded to the transport only and never copied into a verdict or error.
    pub fn dispatch_media(&self, media: &MediaSend) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };
        if !gateway_telegram::MEDIA_KINDS.contains(&media.kind.as_str()) {
            return refused(TelegramError::MediaIneligible);
        }
        if media.chat_id.trim().is_empty()
            || media.chat_id.len() > MAX_TARGET_BYTES
            || media.file_id.trim().is_empty()
            || media.file_id.len() > MAX_FILE_ID_BYTES
        {
            return refused(TelegramError::MalformedUpdate);
        }
        match transport.send_media(media) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(TelegramError::TransportFailed),
        }
    }
}

// --------------------------------------------------------------------------- //
// Tests: a recording fake transport; no socket, clock, env or file is touched
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug, Default)]
    struct RecordingTransport {
        messages: RefCell<Vec<MessageSend>>,
        callbacks: RefCell<Vec<String>>,
        media: RefCell<Vec<MediaSend>>,
        fail: bool,
    }

    impl RecordingTransport {
        fn new() -> Self {
            Self::default()
        }

        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::default()
            }
        }

        fn messages(&self) -> Vec<MessageSend> {
            self.messages.borrow().clone()
        }

        fn callbacks(&self) -> Vec<String> {
            self.callbacks.borrow().clone()
        }

        fn media(&self) -> Vec<MediaSend> {
            self.media.borrow().clone()
        }
    }

    impl TelegramTransport for RecordingTransport {
        fn send_message(&self, send: &MessageSend) -> Result<(), TelegramError> {
            if self.fail {
                return Err(TelegramError::TransportFailed);
            }
            self.messages.borrow_mut().push(send.clone());
            Ok(())
        }

        fn answer_callback(&self, callback_id: &str) -> Result<(), TelegramError> {
            if self.fail {
                return Err(TelegramError::TransportFailed);
            }
            self.callbacks.borrow_mut().push(callback_id.to_string());
            Ok(())
        }

        fn send_media(&self, send: &MediaSend) -> Result<(), TelegramError> {
            if self.fail {
                return Err(TelegramError::TransportFailed);
            }
            self.media.borrow_mut().push(send.clone());
            Ok(())
        }
    }

    fn config() -> TelegramConfig {
        let mut config = TelegramConfig::new("bot1", "hermes_bot", "default");
        config.chats_configured = true;
        config.allowed_chats = vec!["12345".to_string()];
        // Deliberately does NOT list `DISPATCH_SENDER`: the adapter's own outbound dispatch
        // must clear the sender allowlist on its `internal_origin`, exactly as Python never
        // applies `allow_from` to an outbound send.
        config.allow_from = vec!["42".to_string()];
        config.allow_from_present = true;
        config.command_entries = vec![("confirm".to_string(), "Confirm".to_string())];
        config
    }

    fn adapter() -> (TelegramAdapter, Rc<RecordingTransport>) {
        let transport = Rc::new(RecordingTransport::new());
        let adapter = TelegramAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn message_update(text: &str) -> Value {
        json!({
            "update_id": 7,
            "message": {
                "message_id": 101,
                "from": {"id": 42, "is_bot": false, "username": "alice"},
                "chat": {"id": 12345, "type": "private"},
                "text": text,
            },
        })
    }

    #[test]
    fn message_is_admitted_with_routing_payload() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_update(&message_update("hello there"));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.kind, "message");
        assert_eq!(ingress.chat_id, "12345");
        assert_eq!(ingress.thread_id, "");
        assert_eq!(ingress.text, "hello there");
        assert_eq!(ingress.command, "");
        assert!(ingress.media.is_empty());
        assert_eq!(ingress.reply_anchor, "101");
        assert_eq!(ingress.profile, "default");
        assert!(transport.messages().is_empty());
        assert!(transport.callbacks().is_empty());
    }

    #[test]
    fn command_and_forum_thread_are_carried() {
        let mut config = config();
        config.allowed_chats = vec!["-100123".to_string()];
        let transport = Rc::new(RecordingTransport::new());
        let adapter = TelegramAdapter::with_transport(config, transport);
        let verdict = adapter.handle_update(&json!({
            "update_id": 8,
            "message": {
                "message_id": 202,
                "from": {"id": 42, "is_bot": false},
                "chat": {"id": -100123, "type": "supergroup", "is_forum": true},
                "message_thread_id": 777,
                "is_topic_message": true,
                "text": "/confirm@hermes_bot now",
            },
        }));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.chat_id, "-100123");
        assert_eq!(ingress.thread_id, "777");
        assert_eq!(ingress.command, "confirm");
        assert_eq!(ingress.reply_anchor, "");
    }

    #[test]
    fn callback_query_is_admitted_and_answered() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_update(&json!({
            "update_id": 9,
            "callback_query": {
                "id": "cb-1",
                "from": {"id": 42, "is_bot": false},
                "data": "/confirm",
                "message": {
                    "message_id": 303,
                    "from": {"id": 42, "is_bot": false},
                    "chat": {"id": 12345, "type": "private"},
                },
            },
        }));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.kind, "callback_query");
        assert_eq!(ingress.callback_id, "cb-1");
        assert_eq!(ingress.text, "/confirm");
        assert!(adapter.answer_callback(&ingress.callback_id).is_sent());
        assert_eq!(transport.callbacks(), vec!["cb-1".to_string()]);
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn unknown_chat_is_refused() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_update(&json!({
            "update_id": 10,
            "message": {
                "message_id": 1,
                "from": {"id": 42, "is_bot": false},
                "chat": {"id": 99999, "type": "private"},
                "text": "hello",
            },
        }));
        assert_eq!(verdict, IngressVerdict::Refused(TelegramError::UnknownChat));
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn unbound_profile_is_refused() {
        let transport = Rc::new(RecordingTransport::new());
        let adapter = TelegramAdapter::with_transport(
            TelegramConfig::new("bot1", "hermes_bot", "  "),
            transport.clone(),
        );
        assert_eq!(
            adapter.handle_update(&message_update("hello")),
            IngressVerdict::Refused(TelegramError::UnboundProfile)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("12345", "answer", "  ")),
            refused(TelegramError::UnboundProfile)
        );
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn wrong_bot_is_refused_from_both_seams() {
        let transport = Rc::new(RecordingTransport::new());
        let adapter = TelegramAdapter::with_transport(config(), transport.clone());

        let mut stamped = message_update("hello");
        stamped["_hermes"] = json!({"bot_id": "other_bot"});
        assert_eq!(
            adapter.handle_update(&stamped),
            IngressVerdict::Refused(TelegramError::WrongBot)
        );

        let mut config = config();
        config.delivery_profile = "satellite".to_string();
        let other = TelegramAdapter::with_transport(config, transport.clone());
        assert_eq!(
            other.handle_update(&message_update("hello")),
            IngressVerdict::Refused(TelegramError::WrongBot)
        );
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn media_eligibility_is_enforced_and_send_is_gated() {
        let (adapter, transport) = adapter();
        let mut eligible = message_update("");
        eligible["message"]["photo"] =
            json!([{"file_id": "small", "file_size": 10}, {"file_id": "big", "file_size": 1024}]);
        eligible["message"].as_object_mut().unwrap().remove("text");
        match adapter.handle_update(&eligible) {
            IngressVerdict::Admit(ingress) => assert_eq!(ingress.media, vec!["photo".to_string()]),
            other => panic!("expected eligible media, got {other:?}"),
        }

        let mut oversized = message_update("");
        oversized["message"]["document"] = json!({"file_id": "huge", "file_size": 21_000_000});
        oversized["message"].as_object_mut().unwrap().remove("text");
        assert_eq!(
            adapter.handle_update(&oversized),
            IngressVerdict::Refused(TelegramError::MediaIneligible)
        );

        let media = MediaSend {
            chat_id: "12345".to_string(),
            thread_id: String::new(),
            kind: "photo".to_string(),
            file_id: "opaque-file-token".to_string(),
            caption: String::new(),
            parse_mode: String::new(),
        };
        assert!(adapter.dispatch_media(&media).is_sent());
        assert_eq!(transport.media(), vec![media.clone()]);

        let mut bad_kind = media;
        bad_kind.kind = "executable".to_string();
        assert_eq!(
            adapter.dispatch_media(&bad_kind),
            refused(TelegramError::MediaIneligible)
        );
        assert_eq!(transport.media().len(), 1);
    }

    #[test]
    fn dedupe_state_passes_through_and_refuses_duplicates() {
        let (adapter, transport) = adapter();
        let mut seen = message_update("hello");
        seen["_hermes"] = json!({"seen": true});
        assert_eq!(
            adapter.handle_update(&seen),
            IngressVerdict::Refused(TelegramError::Duplicate)
        );
        let mut pending = message_update("hello");
        pending["_hermes"] = json!({"pending": true});
        assert_eq!(
            adapter.handle_update(&pending),
            IngressVerdict::Refused(TelegramError::Duplicate)
        );
        assert!(transport.messages().is_empty());
        assert!(transport.callbacks().is_empty());
    }

    #[test]
    fn no_transport_refuses_all_wire_operations() {
        let adapter = TelegramAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_update(&message_update("hello")),
            IngressVerdict::Refused(TelegramError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("12345", "answer", "default")),
            refused(TelegramError::NoTransport)
        );
        assert_eq!(
            adapter.answer_callback("cb-1"),
            refused(TelegramError::NoTransport)
        );
        let media = MediaSend {
            chat_id: "12345".to_string(),
            thread_id: String::new(),
            kind: "photo".to_string(),
            file_id: "file".to_string(),
            caption: String::new(),
            parse_mode: String::new(),
        };
        assert_eq!(
            adapter.dispatch_media(&media),
            refused(TelegramError::NoTransport)
        );
    }

    #[test]
    fn dispatch_uses_verdict_parse_mode_and_target() {
        let (adapter, transport) = adapter();
        let mut message = OutboundMessage::new("-100123:777", "answer", "default");
        message.markdown_requested = true;
        message.entity_parse_ok = true;
        message.reply_to = "55".to_string();
        assert!(adapter.dispatch(&message).is_sent());
        let sends = transport.messages();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].chat_id, "-100123");
        assert_eq!(sends[0].thread_id, "777");
        assert_eq!(sends[0].parse_mode, "MarkdownV2");
        assert_eq!(sends[0].reply_to_message_id, "55");
        assert!(sends[0].disable_notification);

        let mut fallback = message;
        fallback.entity_parse_ok = false;
        assert!(adapter.dispatch(&fallback).is_sent());
        assert_eq!(transport.messages()[1].parse_mode, "");
    }

    #[test]
    fn dispatch_rejects_foreign_profile_and_transport_failure_is_closed() {
        let transport = Rc::new(RecordingTransport::new());
        let adapter = TelegramAdapter::with_transport(config(), transport.clone());
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("12345", "answer", "other")),
            refused(TelegramError::CrossProfile)
        );
        assert!(transport.messages().is_empty());

        let failing = Rc::new(RecordingTransport::failing());
        let failing_adapter = TelegramAdapter::with_transport(config(), failing);
        assert_eq!(
            failing_adapter.dispatch(&OutboundMessage::new("12345", "answer", "default")),
            refused(TelegramError::TransportFailed)
        );
    }

    #[test]
    fn route_verdict_carries_a_served_target_profile() {
        let mut served_config = config();
        served_config.route_profile = "satellite".to_string();
        served_config.served_profiles = vec!["default".to_string(), "satellite".to_string()];
        let adapter =
            TelegramAdapter::with_transport(served_config, Rc::new(RecordingTransport::new()));
        match adapter.handle_update(&message_update("hello")) {
            IngressVerdict::Route(ingress) => assert_eq!(ingress.profile, "default"),
            other => panic!("expected route, got {other:?}"),
        }

        let mut unserved_config = config();
        unserved_config.route_profile = "satellite".to_string();
        let unserved =
            TelegramAdapter::with_transport(unserved_config, Rc::new(RecordingTransport::new()));
        assert_eq!(
            unserved.handle_update(&message_update("hello")),
            IngressVerdict::Refused(TelegramError::UnservedProfile)
        );
    }

    #[test]
    fn service_update_is_ignored() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_update(&json!({"update_id": 11, "message": {
            "message_id": 1, "from": {"id": 42}, "chat": {"id": 12345},
            "new_chat_members": [{"id": 99}]
        }}));
        assert_eq!(verdict, IngressVerdict::Ignored);
        assert!(transport.messages().is_empty());
        assert!(transport.callbacks().is_empty());
    }

    #[test]
    fn unrecognised_update_is_refused() {
        let (adapter, _) = adapter();
        assert_eq!(
            adapter.handle_update(&json!({"update_id": 12, "poll": {"id": "p"}})),
            IngressVerdict::Refused(TelegramError::MalformedUpdate)
        );
    }

    #[test]
    fn errors_never_echo_secrets_or_payloads() {
        let secret = "sk-very-secret-token-value";
        let transport = Rc::new(RecordingTransport::new());
        let adapter = TelegramAdapter::with_transport(config(), transport);

        let mut stamped = message_update(secret);
        stamped["_hermes"] = json!({"bot_id": secret});
        let verdict = adapter.handle_update(&stamped);
        let error = match &verdict {
            IngressVerdict::Refused(error) => *error,
            other => panic!("expected refusal, got {other:?}"),
        };
        assert!(!error.message().contains(secret));
        assert!(!format!("{verdict:?}").contains(secret));
        assert!(!error.to_string().contains(secret));

        let dispatch = adapter.dispatch(&OutboundMessage::new(secret, secret, "other"));
        assert_eq!(dispatch, refused(TelegramError::CrossProfile));
        assert!(!format!("{dispatch:?}").contains(secret));

        let media = MediaSend {
            chat_id: "12345".to_string(),
            thread_id: String::new(),
            kind: secret.to_string(),
            file_id: secret.to_string(),
            caption: secret.to_string(),
            parse_mode: String::new(),
        };
        assert_eq!(
            adapter.dispatch_media(&media),
            refused(TelegramError::MediaIneligible)
        );

        let failing = Rc::new(RecordingTransport::failing());
        let failing_adapter = TelegramAdapter::with_transport(config(), failing);
        let failed = failing_adapter.dispatch(&OutboundMessage::new("12345", secret, "default"));
        assert_eq!(failed, refused(TelegramError::TransportFailed));
        assert!(!format!("{failed:?}").contains(secret));
    }
}
