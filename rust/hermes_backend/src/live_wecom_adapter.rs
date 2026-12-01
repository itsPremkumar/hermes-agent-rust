// Live, fail-closed WECOM platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the WeCom platform whose Python adapters live at
// `plugins/platforms/wecom/callback_adapter.py` (self-built callback apps) and
// `plugins/platforms/wecom/adapter.py` (AI-bot WebSocket). It is a shell, not a client:
//
// - Every decision is delegated to the byte-verified pure core in `gateway_wecom_whatsapp.rs`
//   (`GatewayFacts` + `decide`, 86 fixtures, WeCom part). This module adds no decision rule of
//   its own; it maps a raw WeCom callback into the injected-facts shape, executes the core's
//   verdicts (signature, routing, refusal, authorization, mention, media, identity) and carries
//   the verdict fields back to the host.
// - The impure edge is exactly ONE seam: `WecomTransport`. The adapter only ever calls
//   `validate_signature` / `resolve_corp_user` / `send_text` / `send_media` on a transport the
//   host injected at construction. There is no default client, no HTTP, no socket, no crypto
//   engine and no fake success: with no transport, every operation refuses closed.
// - Signature verification and decryption are INJECTED: `validate_signature` is a transport
//   call and the decrypt result arrives under the reserved `_hermes` object of the callback.
//   This module never reads a key, token or secret, never derives a home, never reads an env
//   var or a clock, and never resolves a profile from process globals. The host binds the
//   owning profile scope before constructing the adapter.
// - Per-callback host state that is not present in a WeCom callback (signature params, decrypt
//   result, reply req_id, member dedup, stamped agent id, byte counts) is injected under the
//   reserved `_hermes` object. Absent state always fails closed.
//
// No emitted error or refusal carries a raw callback, text, caption, chat id, corp id, user id,
// agent id or secret: errors are a closed vocabulary of static sentences. User text travels
// only inside an admitted `AdmittedIngress`, which is a routing payload, not a log or an error.
// This module logs nothing.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_wecom_adapter;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `WecomAdapter` with a real `WecomTransport` (WeCom signature + message/send client) from the
// owning profile's bound activity scope. Until then this module is inert: no branch constructs
// it, no transport implementation exists in this crate, and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::Value;

use crate::gateway_wecom_whatsapp::{
    self, GatewayFacts, GatewayVerdict, WC_CALLBACK_BODY_CAP, WC_FILE_MAX_BYTES,
    WC_IMAGE_MAX_BYTES, WC_MAX_MESSAGE_LENGTH, WC_VIDEO_MAX_BYTES, WC_VOICE_MAX_BYTES,
    WC_VOICE_SUPPORTED_MIMES,
};

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WecomError {
    NoTransport,
    UnboundProfile,
    UnservedProfile,
    NotConfigured,
    WrongBot,
    CrossProfile,
    MalformedCallback,
    UnknownChat,
    UnauthorizedSender,
    BadSignature,
    DecryptFailed,
    Duplicate,
    MediaIneligible,
    BridgeUnpaired,
    MissingReplyReqId,
    TransportFailed,
    Refused,
}

impl WecomError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::UnservedProfile => "unserved_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::CrossProfile => "cross_profile",
            Self::MalformedCallback => "malformed_callback",
            Self::UnknownChat => "unknown_chat",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::BadSignature => "bad_signature",
            Self::DecryptFailed => "decrypt_failed",
            Self::Duplicate => "duplicate",
            Self::MediaIneligible => "media_ineligible",
            Self::BridgeUnpaired => "bridge_unpaired",
            Self::MissingReplyReqId => "no_reply_req_id",
            Self::TransportFailed => "transport_failed",
            Self::Refused => "refused",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: WeCom transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::UnservedProfile => "refused: profile is not served",
            Self::NotConfigured => "refused: WeCom app identity is not configured",
            Self::WrongBot => "refused: bot or corp identity mismatch",
            Self::CrossProfile => "refused: cross-profile delivery refused",
            Self::MalformedCallback => "refused: WeCom callback is malformed",
            Self::UnknownChat => "refused: chat is not known",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::BadSignature => "refused: callback signature is invalid",
            Self::DecryptFailed => "refused: callback could not be decrypted",
            Self::Duplicate => "refused: callback is a duplicate",
            Self::MediaIneligible => "refused: media is ineligible",
            Self::BridgeUnpaired => "refused: bridge is unpaired",
            Self::MissingReplyReqId => "refused: no reply req_id for group send",
            Self::TransportFailed => "refused: WeCom transport rejected the operation",
            Self::Refused => "refused: WeCom callback denied by policy",
        }
    }
}

impl std::fmt::Display for WecomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for WecomError {}

// Map a closed reason string from the pure core to a closed error variant. The mapping is
// total; an unrecognised reason degrades to `Refused`, never to caller text.
fn error_for_reason(reason: &str) -> WecomError {
    match reason {
        "unbound_profile" => WecomError::UnboundProfile,
        "parked_profile" => WecomError::UnboundProfile,
        "profile_mismatch" | "profile_rejected" => WecomError::CrossProfile,
        "unknown_chat" => WecomError::UnknownChat,
        "wrong_bot_delivery" => WecomError::WrongBot,
        "bridge_unpaired" => WecomError::BridgeUnpaired,
        "no_reply_req_id" => WecomError::MissingReplyReqId,
        "duplicate" => WecomError::Duplicate,
        "file_too_large" | "media_ineligible" => WecomError::MediaIneligible,
        "missing_secret"
        | "insecure_non_loopback"
        | "payload_too_large"
        | "no_signature_header"
        | "legacy_v1_replayable"
        | "signature_pin_mismatch"
        | "missing_timestamp"
        | "timestamp_stale"
        | "invalid_signature" => WecomError::BadSignature,
        "route_disabled" | "deliver_only_needs_target" => WecomError::NotConfigured,
        "sender_not_allowed" | "group_not_allowed" | "dm_not_opted_in" | "group_policy"
        | "dm_policy" | "broadcast_filter" | "blank_principal" | "mention_required" => {
            WecomError::UnauthorizedSender
        }
        "event_not_allowed" | "filter_drop" => WecomError::Refused,
        _ => WecomError::Refused,
    }
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected WeCom client. No implementation here has I/O.
// --------------------------------------------------------------------------- //

// Signature material for a callback; the transport owns the crypto and never leaks a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureInput {
    pub msg_signature: String,
    pub timestamp: String,
    pub nonce: String,
    pub body: String,
}

// One already-admitted text send. chat is the WeCom chat id (corp:user for DMs, a group id
// otherwise); the transport owns agent/token framing and the message/send call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSend {
    pub chat_id: String,
    pub corp_id: String,
    pub agent_id: String,
    pub text: String,
    pub reply_req_id: String,
}

// Opaque media reference. `media_id` is a host token: it is forwarded to the transport and
// never copied into an error, a verdict or a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSend {
    pub chat_id: String,
    pub corp_id: String,
    pub agent_id: String,
    // One of the pinned WeCom media kinds (image | video | voice | file).
    pub media_type: String,
    pub media_id: String,
    pub caption: String,
    pub reply_req_id: String,
}

pub trait WecomTransport {
    fn validate_signature(&self, input: &SignatureInput) -> bool;
    fn resolve_corp_user(&self, corp_id: &str, user_id: &str) -> Option<String>;
    fn send_text(&self, send: &TextSend) -> Result<(), WecomError>;
    fn send_media(&self, send: &MediaSend) -> Result<(), WecomError>;
}

// --------------------------------------------------------------------------- //
// Explicit configuration. No env, clock, home or process-global reads anywhere.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WecomCaps {
    pub callback_body_cap: i64,
    pub image_max_bytes: i64,
    pub video_max_bytes: i64,
    pub voice_max_bytes: i64,
    pub file_max_bytes: i64,
    pub text_inject_cap: i64,
    pub message_cap: i64,
}

impl Default for WecomCaps {
    fn default() -> Self {
        Self {
            callback_body_cap: WC_CALLBACK_BODY_CAP,
            image_max_bytes: WC_IMAGE_MAX_BYTES,
            video_max_bytes: WC_VIDEO_MAX_BYTES,
            voice_max_bytes: WC_VOICE_MAX_BYTES,
            file_max_bytes: WC_FILE_MAX_BYTES,
            text_inject_cap: 100 * 1024,
            message_cap: WC_MAX_MESSAGE_LENGTH,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WecomConfig {
    pub corp_id: String,
    pub agent_id: String,
    // Bound profile; egress profile must equal it.
    pub profile: String,
    pub caps: WecomCaps,

    // Chat / sender allowlists. `chats_configured = false` means no chat is known -> refuse all.
    pub chats_configured: bool,
    pub allowed_chats: Vec<String>,
    pub allow_from: Vec<String>,
    pub group_allow_from: Vec<String>,
    pub group_allow_from_present: bool,
    // Per-group sender allowlist: (chat id or "*", allowed senders).
    pub per_group_allow: Vec<(String, Vec<String>)>,
    pub allow_all_users: bool,

    // Intake policy (open | allowlist | disabled | pairing) and mention gate.
    pub dm_policy: String,
    pub group_policy: String,
    pub require_mention: bool,
    pub free_response: bool,

    // Routing / multiplex scope facts, all injected. Defaults are single-profile and bound.
    pub route_enabled: bool,
    pub allowed_events: Vec<String>,
    pub profile_served: bool,
    pub profile_bound: bool,
    pub parked: bool,
    pub bridge_paired: bool,
    pub served_profiles: Vec<String>,
}

impl WecomConfig {
    // Fail-closed defaults: no chats configured, allowlist policies, bound single profile.
    pub fn new(
        corp_id: impl Into<String>,
        agent_id: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        let profile = profile.into();
        let served_profiles = if profile.trim().is_empty() {
            Vec::new()
        } else {
            vec![profile.clone()]
        };
        Self {
            corp_id: corp_id.into(),
            agent_id: agent_id.into(),
            profile,
            caps: WecomCaps::default(),
            chats_configured: false,
            allowed_chats: Vec::new(),
            allow_from: Vec::new(),
            group_allow_from: Vec::new(),
            group_allow_from_present: false,
            per_group_allow: Vec::new(),
            allow_all_users: false,
            dm_policy: "allowlist".to_string(),
            group_policy: "allowlist".to_string(),
            require_mention: false,
            free_response: false,
            route_enabled: true,
            allowed_events: Vec::new(),
            profile_served: true,
            profile_bound: true,
            parked: false,
            bridge_paired: true,
            served_profiles,
        }
    }
}

// Egress message. `profile` must equal the adapter's bound profile. Empty `media_type` means
// a plain text send; a non-empty type routes through `send_media` after the media verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub corp_id: String,
    pub text: String,
    pub profile: String,
    pub reply_req_id: String,
    pub media_type: String,
    pub media_id: String,
    pub media_content_type: String,
    pub media_size: i64,
}

impl OutboundMessage {
    pub fn new(
        target: impl Into<String>,
        text: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        Self {
            target: target.into(),
            corp_id: String::new(),
            text: text.into(),
            profile: profile.into(),
            reply_req_id: String::new(),
            media_type: String::new(),
            media_id: String::new(),
            media_content_type: String::new(),
            media_size: 0,
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts handed back to the host
// --------------------------------------------------------------------------- //

// Routing payload for an admitted callback. The host reads the corp:user identity, chat,
// text, command, eligible media, reply anchor and target profile here. It carries no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedIngress {
    pub kind: String,
    pub chat_id: String,
    pub corp_user: String,
    pub text: String,
    pub command: String,
    pub media: Vec<String>,
    pub reply_req_id: String,
    pub profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(AdmittedIngress),
    Ignored,
    Refused(WecomError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admit(_))
    }

    pub fn refusal(&self) -> Option<WecomError> {
        match self {
            Self::Refused(error) => Some(*error),
            _ => None,
        }
    }

    pub fn ingress(&self) -> Option<&AdmittedIngress> {
        match self {
            Self::Admit(ingress) => Some(ingress),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    Refused(WecomError),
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

    pub fn refusal(&self) -> Option<WecomError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: WecomError) -> DispatchResult {
    DispatchResult {
        verdict: DispatchVerdict::Refused(error),
        sent: 0,
    }
}

// --------------------------------------------------------------------------- //
// Pure mapping helpers (no I/O, no clock, no secret reads)
// --------------------------------------------------------------------------- //

fn field_str<'a>(v: Option<&'a Value>, key: &str) -> &'a str {
    v.and_then(|obj| obj.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn field_string(v: Option<&Value>, key: &str) -> String {
    field_str(v, key).to_owned()
}

fn nested_string(v: Option<&Value>, outer: &str, inner: &str) -> String {
    v.and_then(|obj| obj.get(outer))
        .and_then(|entry| entry.get(inner))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn host_obj(callback: &Value) -> Option<&Value> {
    callback.get("_hermes")
}

fn host_str(callback: &Value, key: &str) -> String {
    field_string(host_obj(callback), key)
}

fn host_bool(callback: &Value, key: &str, default: bool) -> bool {
    host_obj(callback)
        .and_then(|host| host.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn host_i64(callback: &Value, key: &str, default: i64) -> i64 {
    host_obj(callback)
        .and_then(|host| host.get(key))
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

fn first_nonempty(values: &[String]) -> String {
    values
        .iter()
        .find(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_default()
}

fn contains_exact(list: &[String], needle: &str) -> bool {
    let wanted = needle.trim();
    !wanted.is_empty() && list.iter().any(|entry| entry.trim() == wanted)
}

fn strip_ci_prefix<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() >= prefix.len()
        && value.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&value[prefix.len()..])
    } else {
        None
    }
}

// WeCom allowlist entries may carry wecom:/user:/group: prefixes; "*" matches any.
fn normalize_entry(raw: &str) -> String {
    let mut value = raw.trim();
    value = strip_ci_prefix(value, "wecom:").unwrap_or(value);
    value = strip_ci_prefix(value, "user:")
        .or_else(|| strip_ci_prefix(value, "group:"))
        .unwrap_or(value);
    value.trim().to_ascii_lowercase()
}

fn contains_entry(list: &[String], target: &str) -> bool {
    let wanted = normalize_entry(target);
    if wanted.is_empty() {
        return false;
    }
    list.iter()
        .any(|entry| normalize_entry(entry) == wanted || normalize_entry(entry) == "*")
}

fn voice_supported(content_type: &str) -> bool {
    let normalized = content_type.trim().to_ascii_lowercase();
    WC_VOICE_SUPPORTED_MIMES.contains(&normalized.as_str())
}

fn type_max(media_type: &str) -> i64 {
    match media_type {
        "image" => WC_IMAGE_MAX_BYTES,
        "video" => WC_VIDEO_MAX_BYTES,
        "voice" => WC_VOICE_MAX_BYTES,
        "file" => WC_FILE_MAX_BYTES,
        _ => 0,
    }
}

fn leading_mention(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|word| word.starts_with('@'))
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct WecomAdapter {
    config: WecomConfig,
    transport: Option<Rc<dyn WecomTransport>>,
}

impl std::fmt::Debug for WecomAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WecomAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl WecomAdapter {
    // No transport: every operation that would touch WeCom refuses closed.
    pub fn new(config: WecomConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: WecomConfig, transport: Rc<dyn WecomTransport>) -> Self {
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

    fn bound(&self) -> Result<(), WecomError> {
        if self.config.profile.trim().is_empty() {
            Err(WecomError::UnboundProfile)
        } else {
            Ok(())
        }
    }

    fn transport(&self) -> Result<&Rc<dyn WecomTransport>, WecomError> {
        self.transport.as_ref().ok_or(WecomError::NoTransport)
    }

    // Map a raw WeCom callback into the pure core, then execute the verdicts. All non-callback
    // facts come from the injected config; per-callback host state comes from the reserved
    // `_hermes` object. No value is echoed into an error.
    pub fn handle_callback(&self, callback: &Value) -> IngressVerdict {
        if let Err(error) = self.bound() {
            return IngressVerdict::Refused(error);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return IngressVerdict::Refused(error),
        };
        if !callback.is_object() {
            return IngressVerdict::Refused(WecomError::MalformedCallback);
        }
        if self.config.corp_id.trim().is_empty() || self.config.agent_id.trim().is_empty() {
            return IngressVerdict::Refused(WecomError::NotConfigured);
        }

        // One identity per event: reject a callback stamped for another bot or corp.
        let injected_agent = host_str(callback, "agent_id");
        let delivery_agent = host_str(callback, "delivery_agent_id");
        let callback_corp = first_nonempty(&[
            field_string(Some(callback), "ToUserName"),
            field_string(Some(callback), "corp_id"),
        ]);
        let corp_id = if callback_corp.is_empty() {
            self.config.corp_id.clone()
        } else {
            callback_corp
        };
        let wrong_bot = (!injected_agent.is_empty() && injected_agent != self.config.agent_id)
            || (!delivery_agent.is_empty() && delivery_agent != self.config.agent_id)
            || (!host_str(callback, "bot_id").is_empty()
                && host_str(callback, "bot_id") != self.config.agent_id)
            || (corp_id != self.config.corp_id);
        if wrong_bot {
            return IngressVerdict::Refused(WecomError::WrongBot);
        }

        // Signature is decided by the core from the injected transport result + callback facts.
        let sig_input = SignatureInput {
            msg_signature: first_nonempty(&[
                host_str(callback, "msg_signature"),
                field_string(Some(callback), "msg_signature"),
            ]),
            timestamp: first_nonempty(&[
                host_str(callback, "timestamp"),
                field_string(Some(callback), "timestamp"),
            ]),
            nonce: first_nonempty(&[
                host_str(callback, "nonce"),
                field_string(Some(callback), "nonce"),
            ]),
            body: first_nonempty(&[
                host_str(callback, "body"),
                field_string(Some(callback), "Encrypt"),
            ]),
        };
        let signature_valid = transport.validate_signature(&sig_input);
        // Decryption is owned by the host's crypto layer; absence fails closed.
        if !host_bool(callback, "decrypt_ok", false) {
            return IngressVerdict::Refused(WecomError::DecryptFailed);
        }

        // Extract the callback fields (callback-app XML names and AI-bot JSON names both work).
        let body = callback.get("body");
        let user_id = first_nonempty(&[
            field_string(body, "userid"),
            field_string(Some(callback), "FromUserName"),
            field_string(Some(callback), "user_id"),
        ]);
        let chat_id = first_nonempty(&[
            field_string(body, "chatid"),
            field_string(Some(callback), "chatid"),
            field_string(Some(callback), "ChatId"),
            format!("{}:{}", corp_id, user_id),
        ]);
        let is_group = field_string(body, "chattype").eq_ignore_ascii_case("group")
            || field_string(Some(callback), "chattype").eq_ignore_ascii_case("group")
            || field_string(Some(callback), "ChatType").eq_ignore_ascii_case("group")
            || host_bool(callback, "is_group", false);
        let msg_id = first_nonempty(&[
            field_string(body, "msgid"),
            field_string(Some(callback), "MsgId"),
            host_str(callback, "msg_id"),
        ]);
        let req_id = first_nonempty(&[
            host_str(callback, "req_id"),
            field_string(callback.get("headers"), "req_id"),
            field_string(Some(callback), "req_id"),
        ]);
        let text = first_nonempty(&[
            nested_string(body, "text", "content"),
            field_string(Some(callback), "Content"),
            field_string(Some(callback), "text"),
        ]);

        let raw_msg_type = first_nonempty(&[
            field_string(body, "msgtype"),
            field_string(Some(callback), "MsgType"),
        ]);
        let media_type = detect_media(body, Some(callback), &raw_msg_type);
        let media_content_type = first_nonempty(&[
            host_str(callback, "media_content_type"),
            nested_string(body, "image", "content_type"),
            nested_string(body, "file", "content_type"),
        ]);
        let media_size = host_i64(callback, "media_size", 0);

        // Resolve the corp:user through the injected transport; an unknown principal fails closed.
        let resolved = match transport.resolve_corp_user(&corp_id, &user_id) {
            Some(resolved) if !resolved.trim().is_empty() => resolved,
            _ => return IngressVerdict::Refused(WecomError::UnauthorizedSender),
        };

        let chat_known = !self.config.chats_configured
            || contains_exact(&self.config.allowed_chats, &chat_id)
            || self.config.allow_all_users;
        let user_allowed = self.config.allow_all_users
            || contains_entry(&self.config.allow_from, &resolved)
            || contains_entry(&self.config.allow_from, &user_id);
        let group_sender_allowed = if self.config.group_allow_from_present {
            contains_entry(&self.config.group_allow_from, &resolved)
                || contains_entry(&self.config.group_allow_from, &user_id)
        } else {
            true
        };
        let per_group_allowed = self
            .config
            .per_group_allow
            .iter()
            .find(|(chat, _)| chat == &chat_id || chat == "*")
            .map(|(_, senders)| {
                contains_entry(senders, &resolved) || contains_entry(senders, &user_id)
            })
            .unwrap_or(true);
        let allowlisted = if is_group {
            chat_known && group_sender_allowed
        } else {
            user_allowed
        };
        let mentioned = leading_mention(&text);
        let opted_in = user_allowed || self.config.allow_all_users;

        let facts = GatewayFacts {
            // signature (WeCom msg_signature maps to the core's standard family)
            sg_family: "standard".to_string(),
            sg_scheme: "generic".to_string(),
            sg_secret_usable: true,
            sg_timestamp_present: !sig_input.timestamp.is_empty(),
            sg_timestamp_fresh: host_bool(callback, "timestamp_fresh", true),
            sg_mac_valid: signature_valid,
            sg_body_bytes: host_i64(callback, "body_bytes", 0),
            sg_body_cap: self.config.caps.callback_body_cap,
            // routing
            rt_event_type: if raw_msg_type.is_empty() {
                "message".to_string()
            } else {
                raw_msg_type.clone()
            },
            rt_allowed_events: self.config.allowed_events.clone(),
            rt_enabled: self.config.route_enabled,
            rt_filters_match: host_bool(callback, "filters_match", true),
            rt_profile_bound: self.config.profile_bound,
            rt_profile_rejected: false,
            rt_deliver_target: "wecom".to_string(),
            // authorization
            az_platform: "wecom".to_string(),
            az_is_group: is_group,
            az_policy: if is_group {
                self.config.group_policy.clone()
            } else {
                self.config.dm_policy.clone()
            },
            az_opted_in: opted_in,
            az_allowlisted: allowlisted,
            az_per_group_allowed: per_group_allowed,
            az_has_principal: !user_id.is_empty(),
            az_free_response: self.config.free_response,
            az_require_mention: self.config.require_mention,
            az_mention: mentioned || !self.config.require_mention,
            // mention
            mn_platform: "wecom".to_string(),
            mn_is_group: is_group,
            mn_text: text.clone(),
            mn_starts_slash: text.trim().starts_with('/'),
            mn_mentions_bot: mentioned,
            mn_free_response: self.config.free_response,
            mn_require_mention: self.config.require_mention,
            // media
            md_platform: "wecom".to_string(),
            md_detected_type: media_type.clone(),
            md_content_type: media_content_type.clone(),
            md_size: media_size,
            md_type_max: type_max(&media_type),
            md_voice_supported: voice_supported(&media_content_type),
            md_text_inject_cap: self.config.caps.text_inject_cap,
            md_message_chars: text.chars().count() as i64,
            md_message_cap: self.config.caps.message_cap,
            // identity
            rp_platform: "wecom".to_string(),
            rp_corp_id: corp_id.clone(),
            rp_user_id: user_id.clone(),
            rp_msgid: msg_id,
            rp_req_id: req_id.clone(),
            rp_reply_to: first_nonempty(&[
                nested_string(body, "quote", "msgid"),
                host_str(callback, "reply_to"),
            ]),
            rp_cached_req_id: first_nonempty(&[
                host_str(callback, "cached_req_id"),
                req_id.clone(),
            ]),
            rp_is_duplicate: host_bool(callback, "duplicate", false),
            // refusal
            rf_chat_known: chat_known,
            rf_profile_served: self.config.profile_served,
            rf_profile_bound: self.config.profile_bound,
            rf_parked: self.config.parked,
            rf_delivery_owner: !wrong_bot,
            rf_group_req_id: !is_group || !req_id.is_empty(),
            rf_bridge_paired: self.config.bridge_paired,
            ..GatewayFacts::default()
        };

        // Deterministic verdict ladder; every refusal closes before any wire call.
        let Some(GatewayVerdict::Signature(sig)) =
            gateway_wecom_whatsapp::decide(&facts, "signature")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        if !sig.accepted {
            return IngressVerdict::Refused(error_for_reason(&sig.refusal));
        }

        let Some(GatewayVerdict::Routing(route)) =
            gateway_wecom_whatsapp::decide(&facts, "routing")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        match route.decision.as_str() {
            "ignored" => return IngressVerdict::Ignored,
            "refused" => return IngressVerdict::Refused(error_for_reason(&route.reason)),
            _ => {}
        }

        let Some(GatewayVerdict::Refusal(refusal)) =
            gateway_wecom_whatsapp::decide(&facts, "refusal")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        if !refusal.allowed {
            return IngressVerdict::Refused(error_for_reason(&refusal.refusal));
        }

        let Some(GatewayVerdict::Authorization(authz)) =
            gateway_wecom_whatsapp::decide(&facts, "authorization")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        if !authz.admitted {
            return IngressVerdict::Refused(error_for_reason(&authz.refusal));
        }

        let Some(GatewayVerdict::Mention(mention)) =
            gateway_wecom_whatsapp::decide(&facts, "mention")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        if !mention.process {
            return IngressVerdict::Ignored;
        }

        let Some(GatewayVerdict::Media(media)) = gateway_wecom_whatsapp::decide(&facts, "media")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        if media.rejected {
            return IngressVerdict::Refused(error_for_reason(&media.reason));
        }

        let Some(GatewayVerdict::Identity(identity)) =
            gateway_wecom_whatsapp::decide(&facts, "identity")
        else {
            return IngressVerdict::Refused(WecomError::Refused);
        };
        if identity.duplicate {
            return IngressVerdict::Refused(WecomError::Duplicate);
        }

        let media_eligible = media.eligible;
        let media_final_type = media.final_type;
        let media = if media_eligible && !media_type.is_empty() {
            vec![media_final_type]
        } else {
            Vec::new()
        };
        let command = if mention.command {
            mention.translated_text.clone()
        } else {
            String::new()
        };
        IngressVerdict::Admit(AdmittedIngress {
            kind: route.event_type,
            chat_id,
            corp_user: identity.key,
            text: mention.translated_text,
            command,
            media,
            reply_req_id: identity.reply_req_id,
            profile: self.config.profile.clone(),
        })
    }

    // Egress: admit through the pure core FIRST (refusal ladder), only then choose the shape
    // and touch the injected transport. Wire fields come from the message, never from a field
    // of the callback or from a config secret.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        if self.transport.is_none() {
            return refused(WecomError::NoTransport);
        }
        if message.profile != self.config.profile {
            return refused(WecomError::CrossProfile);
        }
        if message.target.trim().is_empty() {
            return refused(WecomError::MalformedCallback);
        }
        let delivery_owner = message.corp_id.is_empty() || message.corp_id == self.config.corp_id;
        let denial = GatewayFacts {
            rf_chat_known: true,
            rf_profile_served: self.config.profile_served,
            rf_profile_bound: self.config.profile_bound,
            rf_parked: self.config.parked,
            rf_delivery_owner: delivery_owner,
            rf_group_req_id: true,
            rf_bridge_paired: self.config.bridge_paired,
            ..GatewayFacts::default()
        };
        let Some(GatewayVerdict::Refusal(refusal)) =
            gateway_wecom_whatsapp::decide(&denial, "refusal")
        else {
            return refused(WecomError::Refused);
        };
        if !refusal.allowed {
            return refused(error_for_reason(&refusal.refusal));
        }

        let media_type = message.media_type.trim().to_ascii_lowercase();
        let send_media = !media_type.is_empty() && !message.media_id.is_empty();
        let transport = self.transport().expect("transport checked above");

        if send_media {
            let media_facts = GatewayFacts {
                md_platform: "wecom".to_string(),
                md_detected_type: media_type.clone(),
                md_content_type: message.media_content_type.clone(),
                md_size: message.media_size,
                md_type_max: type_max(&media_type),
                md_voice_supported: voice_supported(&message.media_content_type),
                md_text_inject_cap: self.config.caps.text_inject_cap,
                md_message_chars: message.text.chars().count() as i64,
                md_message_cap: self.config.caps.message_cap,
                ..GatewayFacts::default()
            };
            let Some(GatewayVerdict::Media(media)) =
                gateway_wecom_whatsapp::decide(&media_facts, "media")
            else {
                return refused(WecomError::Refused);
            };
            if media.rejected || !media.eligible {
                return refused(WecomError::MediaIneligible);
            }
            let send = MediaSend {
                chat_id: message.target.clone(),
                corp_id: self.config.corp_id.clone(),
                agent_id: self.config.agent_id.clone(),
                media_type: media.final_type,
                media_id: message.media_id.clone(),
                caption: message.text.clone(),
                reply_req_id: message.reply_req_id.clone(),
            };
            return match transport.send_media(&send) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(WecomError::TransportFailed),
            };
        }

        if message.text.is_empty()
            || message.text.chars().count() as i64 > self.config.caps.message_cap
        {
            return refused(WecomError::MalformedCallback);
        }
        let send = TextSend {
            chat_id: message.target.clone(),
            corp_id: self.config.corp_id.clone(),
            agent_id: self.config.agent_id.clone(),
            text: message.text.clone(),
            reply_req_id: message.reply_req_id.clone(),
        };
        match transport.send_text(&send) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(WecomError::TransportFailed),
        }
    }
}

fn detect_media(body: Option<&Value>, callback: Option<&Value>, raw_type: &str) -> String {
    let lowered = raw_type.trim().to_ascii_lowercase();
    if matches!(lowered.as_str(), "image" | "file" | "voice" | "video") {
        return lowered;
    }
    for key in ["image", "file", "voice", "video"] {
        if body.and_then(|entry| entry.get(key)).is_some()
            || callback.and_then(|entry| entry.get(key)).is_some()
        {
            return key.to_string();
        }
    }
    String::new()
}

// --------------------------------------------------------------------------- //
// Tests: a recording fake transport; no socket, clock, env or file is touched
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[derive(Debug)]
    struct FakeTransport {
        texts: RefCell<Vec<TextSend>>,
        media: RefCell<Vec<MediaSend>>,
        signature_ok: bool,
        fail: bool,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                texts: RefCell::new(Vec::new()),
                media: RefCell::new(Vec::new()),
                signature_ok: true,
                fail: false,
            }
        }

        fn texts(&self) -> Vec<TextSend> {
            self.texts.borrow().clone()
        }

        fn media(&self) -> Vec<MediaSend> {
            self.media.borrow().clone()
        }
    }

    impl WecomTransport for FakeTransport {
        fn validate_signature(&self, _input: &SignatureInput) -> bool {
            self.signature_ok
        }

        fn resolve_corp_user(&self, corp_id: &str, user_id: &str) -> Option<String> {
            if user_id == "unknown" {
                None
            } else {
                Some(format!("{}:{}", corp_id, user_id))
            }
        }

        fn send_text(&self, send: &TextSend) -> Result<(), WecomError> {
            if self.fail {
                return Err(WecomError::TransportFailed);
            }
            self.texts.borrow_mut().push(send.clone());
            Ok(())
        }

        fn send_media(&self, send: &MediaSend) -> Result<(), WecomError> {
            if self.fail {
                return Err(WecomError::TransportFailed);
            }
            self.media.borrow_mut().push(send.clone());
            Ok(())
        }
    }

    fn config() -> WecomConfig {
        let mut config = WecomConfig::new("corp1", "1000002", "default");
        config.chats_configured = true;
        config.allowed_chats = vec!["corp1:alice".to_string(), "group1".to_string()];
        config.allow_from = vec!["alice".to_string()];
        config.group_allow_from = vec!["alice".to_string()];
        config.group_allow_from_present = true;
        config
    }

    fn adapter() -> (WecomAdapter, Rc<FakeTransport>) {
        let transport = Rc::new(FakeTransport::new());
        let adapter = WecomAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn callback(text: &str, group: bool, chat: &str) -> Value {
        json!({
            "ToUserName": "corp1",
            "FromUserName": "alice",
            "MsgType": "text",
            "Content": text,
            "MsgId": "msgid-1",
            "CreateTime": "1700000000",
            "chattype": if group { "group" } else { "dm" },
            "chatid": chat,
            "_hermes": {
                "msg_signature": "valid",
                "timestamp": "1700000000",
                "nonce": "n1",
                "decrypt_ok": true,
                "req_id": "req-1",
                "body_bytes": 128
            }
        })
    }

    #[test]
    fn text_is_admitted_with_corp_user_identity() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_callback(&callback("hello there", false, "corp1:alice"));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.kind, "text");
        assert_eq!(ingress.chat_id, "corp1:alice");
        assert_eq!(ingress.corp_user, "corp1:alice");
        assert_eq!(ingress.text, "hello there");
        assert_eq!(ingress.command, "");
        assert!(ingress.media.is_empty());
        assert_eq!(ingress.reply_req_id, "");
        assert_eq!(ingress.profile, "default");
        assert!(transport.texts().is_empty());
        assert!(transport.media().is_empty());
    }

    #[test]
    fn at_bot_group_command_is_translated() {
        let (adapter, _) = adapter();
        let verdict = adapter.handle_callback(&callback("@Bot /approve ok", true, "group1"));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.text, "/approve ok");
        assert_eq!(ingress.command, "/approve ok");
        assert_eq!(ingress.corp_user, "corp1:alice");
    }

    #[test]
    fn group_mention_is_required_when_configured() {
        let mut config = config();
        config.require_mention = true;
        let transport = Rc::new(FakeTransport::new());
        let adapter = WecomAdapter::with_transport(config, transport);
        assert_eq!(
            adapter.handle_callback(&callback("no mention here", true, "group1")),
            IngressVerdict::Refused(WecomError::UnauthorizedSender)
        );
        assert!(
            adapter
                .handle_callback(&callback("@Bot status", true, "group1"))
                .is_admitted()
        );
    }

    #[test]
    fn media_is_admitted_with_final_type() {
        let (adapter, _) = adapter();
        let mut inbound = callback("", false, "corp1:alice");
        inbound["MsgType"] = json!("image");
        inbound["_hermes"]["media_size"] = json!(1024);
        inbound["_hermes"]["media_content_type"] = json!("image/png");
        let ingress = match adapter.handle_callback(&inbound) {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admitted media, got {other:?}"),
        };
        assert_eq!(ingress.media, vec!["image".to_string()]);
    }

    #[test]
    fn unauthorized_dm_sender_is_refused() {
        let mut config = config();
        config.allowed_chats.push("corp1:mallory".to_string());
        let transport = Rc::new(FakeTransport::new());
        let adapter = WecomAdapter::with_transport(config, transport);
        let mut inbound = callback("hello", false, "corp1:mallory");
        inbound["FromUserName"] = json!("mallory");
        assert_eq!(
            adapter.handle_callback(&inbound),
            IngressVerdict::Refused(WecomError::UnauthorizedSender)
        );
    }

    #[test]
    fn group_policy_disabled_is_refused() {
        let mut config = config();
        config.group_policy = "disabled".to_string();
        let transport = Rc::new(FakeTransport::new());
        let adapter = WecomAdapter::with_transport(config, transport);
        assert_eq!(
            adapter.handle_callback(&callback("@Bot hi", true, "group1")),
            IngressVerdict::Refused(WecomError::UnauthorizedSender)
        );
    }

    #[test]
    fn per_group_sender_allowlist_is_enforced() {
        let mut config = config();
        config.per_group_allow = vec![("group1".to_string(), vec!["bob".to_string()])];
        let transport = Rc::new(FakeTransport::new());
        let adapter = WecomAdapter::with_transport(config, transport);
        assert_eq!(
            adapter.handle_callback(&callback("@Bot hi", true, "group1")),
            IngressVerdict::Refused(WecomError::UnauthorizedSender)
        );
    }

    #[test]
    fn bad_signature_is_refused() {
        let transport = Rc::new(FakeTransport::new());
        // Signature fail is injected through a transport that always rejects.
        struct Rejecting(Rc<FakeTransport>);
        impl WecomTransport for Rejecting {
            fn validate_signature(&self, _input: &SignatureInput) -> bool {
                false
            }
            fn resolve_corp_user(&self, corp_id: &str, user_id: &str) -> Option<String> {
                self.0.resolve_corp_user(corp_id, user_id)
            }
            fn send_text(&self, send: &TextSend) -> Result<(), WecomError> {
                self.0.send_text(send)
            }
            fn send_media(&self, send: &MediaSend) -> Result<(), WecomError> {
                self.0.send_media(send)
            }
        }
        let adapter = WecomAdapter::with_transport(config(), Rc::new(Rejecting(transport)));
        assert_eq!(
            adapter.handle_callback(&callback("hello", false, "corp1:alice")),
            IngressVerdict::Refused(WecomError::BadSignature)
        );
    }

    #[test]
    fn missing_decrypt_result_fails_closed() {
        let (adapter, _) = adapter();
        let mut inbound = callback("hello", false, "corp1:alice");
        inbound["_hermes"]
            .as_object_mut()
            .unwrap()
            .remove("decrypt_ok");
        assert_eq!(
            adapter.handle_callback(&inbound),
            IngressVerdict::Refused(WecomError::DecryptFailed)
        );
    }

    #[test]
    fn wrong_bot_and_unknown_chat_are_refused() {
        let (adapter, _) = adapter();
        let mut stamped = callback("hello", false, "corp1:alice");
        stamped["_hermes"]["delivery_agent_id"] = json!("9999999");
        assert_eq!(
            adapter.handle_callback(&stamped),
            IngressVerdict::Refused(WecomError::WrongBot)
        );
        assert_eq!(
            adapter.handle_callback(&callback("hello", false, "corp1:nobody")),
            IngressVerdict::Refused(WecomError::UnknownChat)
        );
    }

    #[test]
    fn unbound_profile_is_refused() {
        let transport = Rc::new(FakeTransport::new());
        let adapter = WecomAdapter::with_transport(
            WecomConfig::new("corp1", "1000002", "  "),
            transport.clone(),
        );
        assert_eq!(
            adapter.handle_callback(&callback("hello", false, "corp1:alice")),
            IngressVerdict::Refused(WecomError::UnboundProfile)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("corp1:alice", "answer", "  ")),
            refused(WecomError::UnboundProfile)
        );
        assert!(transport.texts().is_empty());
    }

    #[test]
    fn no_transport_refuses_all_wire_operations() {
        let adapter = WecomAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_callback(&callback("hello", false, "corp1:alice")),
            IngressVerdict::Refused(WecomError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("corp1:alice", "answer", "default")),
            refused(WecomError::NoTransport)
        );
    }

    #[test]
    fn dispatch_selects_text_or_media_from_the_shape() {
        let (adapter, transport) = adapter();
        assert!(
            adapter
                .dispatch(&OutboundMessage::new("corp1:alice", "answer", "default"))
                .is_sent()
        );
        assert_eq!(transport.texts().len(), 1);
        assert_eq!(transport.texts()[0].text, "answer");
        assert_eq!(transport.texts()[0].chat_id, "corp1:alice");
        assert!(transport.media().is_empty());

        let mut outbound = OutboundMessage::new("corp1:alice", "a caption", "default");
        outbound.media_type = "image".to_string();
        outbound.media_id = "opaque-media-token".to_string();
        outbound.media_content_type = "image/png".to_string();
        outbound.media_size = 1024;
        assert!(adapter.dispatch(&outbound).is_sent());
        assert_eq!(transport.media().len(), 1);
        assert_eq!(transport.media()[0].media_type, "image");
        assert_eq!(transport.media()[0].media_id, "opaque-media-token");
        assert_eq!(transport.texts().len(), 1);
    }

    #[test]
    fn oversized_media_dispatch_is_refused() {
        let mut outbound = OutboundMessage::new("corp1:alice", "caption", "default");
        outbound.media_type = "file".to_string();
        outbound.media_id = "token".to_string();
        outbound.media_size = WC_FILE_MAX_BYTES + 1;
        let adapter = WecomAdapter::with_transport(config(), Rc::new(FakeTransport::new()));
        assert_eq!(
            adapter.dispatch(&outbound),
            refused(WecomError::MediaIneligible)
        );
    }

    #[test]
    fn cross_profile_and_transport_failure_are_closed() {
        let (adapter, transport) = adapter();
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("corp1:alice", "answer", "other")),
            refused(WecomError::CrossProfile)
        );
        assert!(transport.texts().is_empty());

        let mut failing = FakeTransport::new();
        failing.fail = true;
        let failing_adapter = WecomAdapter::with_transport(config(), Rc::new(failing));
        assert_eq!(
            failing_adapter.dispatch(&OutboundMessage::new("corp1:alice", "answer", "default")),
            refused(WecomError::TransportFailed)
        );
    }

    #[test]
    fn errors_never_echo_secrets_or_payloads() {
        let secret = "wecom-secret-value";
        let (adapter, _) = adapter();
        let mut inbound = callback(secret, false, "corp1:alice");
        inbound["_hermes"]["delivery_agent_id"] = json!(secret);
        let verdict = adapter.handle_callback(&inbound);
        let error = match &verdict {
            IngressVerdict::Refused(error) => *error,
            other => panic!("expected refusal, got {other:?}"),
        };
        assert!(!error.message().contains(secret));
        assert!(!format!("{verdict:?}").contains(secret));
        assert!(!error.to_string().contains(secret));

        let dispatch = adapter.dispatch(&OutboundMessage::new(secret, secret, "other"));
        assert_eq!(dispatch, refused(WecomError::CrossProfile));
        assert!(!format!("{dispatch:?}").contains(secret));
    }
}
