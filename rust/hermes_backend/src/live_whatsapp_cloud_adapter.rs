// Live, fail-closed WHATSAPP CLOUD API platform adapter transport shell for the Rust native
// gateway. The Python counterpart is `plugins/platforms/whatsapp_cloud/adapter.py`.
//
// This is a shell, not an HTTP client or a crypto engine:
//
// - Every decision is delegated to the byte-verified pure core in
//   `gateway_whatsapp_cloud.rs` (`CloudFacts::from_value` + `decide`, 89 fixtures). This module
//   adds no new decision rule; it maps one Graph webhook `entry[].changes[].value` into the
//   injected facts shape, executes the verdict, and carries the verdict's fields back to the host.
// - The impure edge is exactly ONE seam: `WhatsappCloudTransport`. The adapter only calls
//   `validate_webhook` / `send_text` / `send_template` / `send_media` / `download_media` on a
//   transport the host injected at construction. No implementation here opens a socket, computes
//   an HMAC, reads a clock, reads an env var, resolves a home or touches the filesystem. With no
//   transport every operation refuses closed.
// - Webhook authentication is injected: the caller places the raw body / signature header / GET
//   handshake query under the reserved `_hermes` object, and `validate_webhook` answers with
//   booleans. No secret, token, URL or access-token value is ever copied into a verdict or an error.
// - All configuration is injected through `WhatsappCloudConfig` / `WhatsappCloudCaps` (phone-number
//   id, WABA, allowlists, profile, reach flags, media caps, template-window support). The host
//   binds the owning profile scope before constructing the adapter; a blank profile is unbound.
// - `OutboundMessage.within_window` and the injected `_hermes` dedupe / interactive-state facts are
//   supplied by the host (no clock read here). Template sending is intentionally unimplemented in
//   the pinned adapter, so an out-of-window dispatch is a typed refusal, never a fabricated payload.
//
// No emitted error or refusal carries a raw webhook, body, text, caption, phone number, media id,
// token, app secret or config value: errors are a closed vocabulary of static sentences. User text
// travels only inside an admitted `AdmittedIngress`, which is a routing payload, not a log or error.
// This module logs nothing.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_whatsapp_cloud_adapter;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `WhatsappCloudAdapter` with a real `WhatsappCloudTransport` (Graph client + HMAC verifier) from
// the owning profile's bound activity scope. Until then this module is inert: no branch constructs
// it, no transport implementation exists in this crate, and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_whatsapp_cloud::{
    self, AuthorizationVerdict, CloudFacts, CloudVerdict, EventVerdict, IdentityVerdict,
    MediaVerdict, ShapeVerdict, TapVerdict, TargetVerdict, WebhookVerdict,
};

// Cap on an opaque Graph media id forwarded to /download_media.
pub const MAX_MEDIA_ID_BYTES: usize = 512;
// Cap on a phone-number id / WABA id / chat target carried in config or an outbound message.
pub const MAX_ID_BYTES: usize = 256;

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhatsappCloudError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    WrongBot,
    CrossProfile,
    MalformedWebhook,
    PayloadTooLarge,
    BadSignature,
    HandshakeRefused,
    Duplicate,
    UnauthorizedSender,
    GroupUnsupported,
    UnknownChat,
    BroadcastTarget,
    TargetNotAllowed,
    MediaIneligible,
    TemplateNotImplemented,
    TransportFailed,
    Refused,
}

impl WhatsappCloudError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::CrossProfile => "cross_profile",
            Self::MalformedWebhook => "malformed_webhook",
            Self::PayloadTooLarge => "payload_too_large",
            Self::BadSignature => "bad_signature",
            Self::HandshakeRefused => "handshake_refused",
            Self::Duplicate => "duplicate",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::GroupUnsupported => "group_unsupported",
            Self::UnknownChat => "unknown_chat",
            Self::BroadcastTarget => "broadcast_target",
            Self::TargetNotAllowed => "target_not_allowed",
            Self::MediaIneligible => "media_ineligible",
            Self::TemplateNotImplemented => "template_not_implemented",
            Self::TransportFailed => "transport_failed",
            Self::Refused => "refused",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: WhatsApp Cloud transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: WhatsApp Cloud identity is not configured",
            Self::WrongBot => "refused: bot identity mismatch",
            Self::CrossProfile => "refused: cross-profile delivery refused",
            Self::MalformedWebhook => "refused: WhatsApp Cloud webhook is malformed",
            Self::PayloadTooLarge => "refused: webhook payload exceeds the configured cap",
            Self::BadSignature => "refused: webhook signature verification failed",
            Self::HandshakeRefused => "refused: webhook handshake refused",
            Self::Duplicate => "refused: message is a duplicate",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::GroupUnsupported => "refused: group-shaped chats are unsupported",
            Self::UnknownChat => "refused: chat is not known",
            Self::BroadcastTarget => "refused: broadcast targets are not addressable",
            Self::TargetNotAllowed => "refused: target is not allowed",
            Self::MediaIneligible => "refused: media is ineligible",
            Self::TemplateNotImplemented => {
                "refused: re-engagement templates are not implemented (Graph 131047)"
            }
            Self::TransportFailed => "refused: WhatsApp Cloud transport rejected the operation",
            Self::Refused => "refused: WhatsApp Cloud message denied by policy",
        }
    }
}

impl std::fmt::Display for WhatsappCloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for WhatsappCloudError {}

fn error_for_webhook(reason: &str) -> WhatsappCloudError {
    match reason {
        "payload_too_large" => WhatsappCloudError::PayloadTooLarge,
        "app_secret_unset" | "verify_token_unset" => WhatsappCloudError::NotConfigured,
        "bad_signature_header" | "invalid_signature" | "verify_token_mismatch" => {
            WhatsappCloudError::BadSignature
        }
        "bad_mode" | "missing_challenge" => WhatsappCloudError::HandshakeRefused,
        "invalid_json" | "unknown_phase" => WhatsappCloudError::MalformedWebhook,
        _ => WhatsappCloudError::Refused,
    }
}

fn error_for_authz(refusal: &str) -> WhatsappCloudError {
    match refusal {
        "broadcast_filter" => WhatsappCloudError::BroadcastTarget,
        "blank_principal" | "dm_policy" => WhatsappCloudError::MalformedWebhook,
        "tap_dm_not_allowed" | "sender_not_allowed" | "dm_not_opted_in" | "dm_disabled" => {
            WhatsappCloudError::UnauthorizedSender
        }
        _ => WhatsappCloudError::Refused,
    }
}

fn error_for_target(refusal: &str) -> WhatsappCloudError {
    match refusal {
        "unconfigured" => WhatsappCloudError::NotConfigured,
        "unbound_profile" => WhatsappCloudError::UnboundProfile,
        "profile_mismatch" => WhatsappCloudError::CrossProfile,
        "wrong_bot_delivery" => WhatsappCloudError::WrongBot,
        "broadcast_target" => WhatsappCloudError::BroadcastTarget,
        "unknown_chat" => WhatsappCloudError::UnknownChat,
        "target_not_allowed" => WhatsappCloudError::TargetNotAllowed,
        "empty_target" => WhatsappCloudError::MalformedWebhook,
        _ => WhatsappCloudError::Refused,
    }
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected Graph client / HMAC verifier. No I/O here.
// --------------------------------------------------------------------------- //

// Raw material for the injected webhook verifier. The adapter never sees a secret value; the
// transport owns the app secret and verify token and answers with `WebhookAuthResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookAuth {
    pub phase: String,
    pub signature_header: String,
    pub raw_body: Vec<u8>,
    pub body_bytes: i64,
    pub hub_mode: String,
    pub verify_token: String,
    pub challenge: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebhookAuthResult {
    pub app_secret_set: bool,
    pub verify_token_set: bool,
    pub verify_token_match: bool,
    pub signature_valid: bool,
}

impl WebhookAuthResult {
    // A transport failure or an oversized body degrades to a fully denied result: never a
    // partial pass, never a fabricated success.
    pub fn denied() -> Self {
        Self {
            app_secret_set: false,
            verify_token_set: false,
            verify_token_match: false,
            signature_valid: false,
        }
    }
}

// Validated /text outbound envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTextSend {
    pub target: String,
    pub text: String,
    pub reply_to: String,
}

// Validated template outbound envelope. `name` / `language` come from the pure shape verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTemplateSend {
    pub target: String,
    pub name: String,
    pub language: String,
    pub components: bool,
}

// Validated media outbound envelope. `media_ref` is either a Graph media id or an https link;
// `ref_kind` is the pure media verdict's `ref`. It is forwarded to the transport only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudMediaSend {
    pub target: String,
    pub kind: String,
    pub media_ref: String,
    pub ref_kind: String,
    pub caption: String,
    pub filename: String,
    pub injected_text: bool,
}

pub trait WhatsappCloudTransport {
    fn validate_webhook(&self, auth: &WebhookAuth)
    -> Result<WebhookAuthResult, WhatsappCloudError>;
    fn send_text(&self, send: &CloudTextSend) -> Result<(), WhatsappCloudError>;
    fn send_template(&self, send: &CloudTemplateSend) -> Result<(), WhatsappCloudError>;
    fn send_media(&self, send: &CloudMediaSend) -> Result<(), WhatsappCloudError>;
    fn download_media(&self, media_id: &str) -> Result<Vec<u8>, WhatsappCloudError>;
}

// --------------------------------------------------------------------------- //
// Explicit configuration. No env, clock, home, secret or process-global reads.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhatsappCloudCaps {
    pub webhook_body_cap: i64,
    pub image_max_bytes: i64,
    pub video_max_bytes: i64,
    pub audio_max_bytes: i64,
    pub document_max_bytes: i64,
    pub sticker_max_bytes: i64,
    pub text_inject_cap: i64,
    pub max_message_length: i64,
    pub max_media_id_bytes: usize,
}

impl Default for WhatsappCloudCaps {
    fn default() -> Self {
        Self {
            webhook_body_cap: gateway_whatsapp_cloud::CLOUD_WEBHOOK_MAX_BODY_BYTES,
            image_max_bytes: gateway_whatsapp_cloud::CLOUD_IMAGE_MAX_BYTES,
            video_max_bytes: gateway_whatsapp_cloud::CLOUD_VIDEO_MAX_BYTES,
            audio_max_bytes: gateway_whatsapp_cloud::CLOUD_AUDIO_MAX_BYTES,
            document_max_bytes: gateway_whatsapp_cloud::CLOUD_DOCUMENT_MAX_BYTES,
            sticker_max_bytes: gateway_whatsapp_cloud::CLOUD_STICKER_MAX_BYTES,
            text_inject_cap: gateway_whatsapp_cloud::CLOUD_TEXT_INJECT_CAP,
            max_message_length: gateway_whatsapp_cloud::CLOUD_MAX_MESSAGE_LENGTH,
            max_media_id_bytes: MAX_MEDIA_ID_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsappCloudConfig {
    pub phone_number_id: String,
    pub waba_id: String,
    pub our_number: String,
    pub home_channel: String,
    pub profile: String,
    pub caps: WhatsappCloudCaps,

    // DM / tap policy. `allowed_users` entries are already normalized by the host (phone digits
    // or exact BSUID); `"*"` means wildcard. `dm_policy` is open|allowlist|disabled|pairing.
    pub allowed_users: Vec<String>,
    pub dm_policy: String,
    pub allow_all: bool,

    // Fail-closed target facts. An empty `known_chats` means no chat is addressable.
    pub chats_configured: bool,
    pub known_chats: Vec<String>,
    pub allowed_targets: Vec<String>,

    // Reach scope flags. `token_set` is a boolean fact: no access-token value lives here.
    pub token_set: bool,
    pub profile_served: bool,
    pub profile_bound: bool,
    pub delivery_owner: bool,

    // Template window support. The pinned adapter has no template sender, so `template_supported`
    // is false by default and any out-of-window dispatch is refused by the pure core.
    pub template_supported: bool,
    pub template_approved: bool,
}

impl WhatsappCloudConfig {
    pub fn new(
        phone_number_id: impl Into<String>,
        waba_id: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        Self {
            phone_number_id: phone_number_id.into(),
            waba_id: waba_id.into(),
            our_number: String::new(),
            home_channel: String::new(),
            profile: profile.into(),
            caps: WhatsappCloudCaps::default(),
            allowed_users: Vec::new(),
            dm_policy: "allowlist".to_string(),
            allow_all: false,
            chats_configured: false,
            known_chats: Vec::new(),
            allowed_targets: Vec::new(),
            token_set: true,
            profile_served: true,
            profile_bound: true,
            delivery_owner: true,
            template_supported: false,
            template_approved: false,
        }
    }
}

// Outbound media envelope. `within_window` and `reply_to` live on `OutboundMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudMediaOut {
    pub kind: String,
    pub media_id: String,
    pub link: String,
    pub size: i64,
    pub caption: String,
    pub filename: String,
    pub suffix: String,
    pub inject_bytes: i64,
}

impl CloudMediaOut {
    pub fn new(kind: impl Into<String>, media_id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            media_id: media_id.into(),
            link: String::new(),
            size: 0,
            caption: String::new(),
            filename: String::new(),
            suffix: String::new(),
            inject_bytes: 0,
        }
    }
}

// Egress message. `profile` must equal the adapter's bound profile. `within_window` is injected by
// the host (the 24-hour customer-service window is a clock fact this shell never reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub text: String,
    pub profile: String,
    pub reply_to: String,
    pub within_window: bool,
    pub use_home: bool,
    pub template_name: String,
    pub language: String,
    pub has_components: bool,
    pub media: Option<CloudMediaOut>,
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
            profile: profile.into(),
            reply_to: String::new(),
            within_window: true,
            use_home: false,
            template_name: String::new(),
            language: String::new(),
            has_components: false,
            media: None,
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts handed back to the host
// --------------------------------------------------------------------------- //

// Routing payload for an admitted webhook message. This is where the host reads the phone-scoped
// chat identity, wamid dedupe key, reply anchor, text, button tap and attachment metadata. It is a
// routing payload, not a log or an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressAttachment {
    pub kind: String,
    pub media_id: String,
    pub link: String,
    pub caption: String,
    pub filename: String,
    pub injected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedIngress {
    pub kind: String,
    pub chat_id: String,
    pub sender: String,
    pub dedupe_key: String,
    pub dedupable: bool,
    pub reply_to_id: String,
    pub reply_to_is_own: bool,
    pub reply_text_source: String,
    pub reply_text: String,
    pub text: String,
    pub button_id: String,
    pub button_title: String,
    pub handler: String,
    pub claimed: bool,
    pub attachment: Option<IngressAttachment>,
    pub profile: String,
}

// The admitted variant carries the full validated ingress payload by value so callers can inspect
// it without an allocation; boxing would churn the public verdict API and its construction sites.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(AdmittedIngress),
    // GET handshake accepted; carry the injected challenge echo back to the HTTP responder.
    Handshake(String),
    Ignored,
    Refused(WhatsappCloudError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admit(_))
    }

    pub fn refusal(&self) -> Option<WhatsappCloudError> {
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
    Refused(WhatsappCloudError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchResult {
    pub verdict: DispatchVerdict,
    pub sent: usize,
}

impl DispatchResult {
    pub fn is_sent(&self) -> bool {
        self.verdict == DispatchVerdict::Sent
    }

    pub fn refusal(&self) -> Option<WhatsappCloudError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: WhatsappCloudError) -> DispatchResult {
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

fn host_field<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    payload.get("_hermes").and_then(|host| host.get(key))
}

fn host_str(payload: &Value, key: &str) -> String {
    host_field(payload, key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn host_bool(payload: &Value, key: &str, default: bool) -> bool {
    host_field(payload, key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn host_i64(payload: &Value, key: &str, default: i64) -> i64 {
    host_field(payload, key)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

// `^[A-Z]{2}\.[A-Za-z0-9]{1,128}$` without a regex dependency.
fn is_bsuid(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 4 || bytes.len() > 131 {
        return false;
    }
    bytes[0].is_ascii_uppercase()
        && bytes[1].is_ascii_uppercase()
        && bytes[2] == b'.'
        && bytes[3..].iter().all(|b| b.is_ascii_alphanumeric())
}

fn normalize_allow_id(entry: &str) -> String {
    let bare = entry.split('@').next().unwrap_or("").trim();
    if is_bsuid(bare) {
        return bare.to_string();
    }
    if !bare.is_empty()
        && bare.bytes().all(|b| {
            b.is_ascii_digit()
                || b.is_ascii_whitespace()
                || matches!(b, b'+' | b'(' | b')' | b'.' | b'-')
        })
    {
        let digits: String = bare
            .bytes()
            .filter(|b| b.is_ascii_digit())
            .map(char::from)
            .collect();
        if !digits.is_empty() {
            return digits;
        }
    }
    bare.to_string()
}

fn allowlisted(config: &WhatsappCloudConfig, sender: &str) -> bool {
    if config.allowed_users.iter().any(|e| e.trim() == "*") {
        return true;
    }
    let target = normalize_allow_id(sender);
    if target.is_empty() {
        return false;
    }
    config
        .allowed_users
        .iter()
        .any(|entry| normalize_allow_id(entry) == target)
}

// The strict DM gate re-checked for an interactive tap: pairing alone is intake-only.
fn strict_dm_allowed(config: &WhatsappCloudConfig, sender: &str) -> bool {
    match config.dm_policy.trim().to_ascii_lowercase().as_str() {
        "allowlist" => allowlisted(config, sender),
        "open" => config.allow_all,
        "pairing" => allowlisted(config, sender),
        _ => false,
    }
}

fn is_broadcast(chat: &str) -> bool {
    let lowered = chat.trim().to_ascii_lowercase();
    lowered == "status@broadcast"
        || lowered.ends_with("@broadcast")
        || lowered.ends_with("@newsletter")
}

fn is_valid_media_id(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn caps_for_kind(caps: &WhatsappCloudCaps, kind: &str) -> i64 {
    match kind.trim().to_ascii_lowercase().as_str() {
        "image" => caps.image_max_bytes,
        "video" => caps.video_max_bytes,
        "audio" | "voice" => caps.audio_max_bytes,
        "document" => caps.document_max_bytes,
        "sticker" => caps.sticker_max_bytes,
        _ => 0,
    }
}

fn extension_of(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() => format!(".{}", ext.to_ascii_lowercase()),
        _ => String::new(),
    }
}

fn interactive_inner(raw: &Value) -> Option<&Value> {
    let inter = raw.get("interactive")?;
    inter
        .get("button_reply")
        .or_else(|| inter.get("list_reply"))
}

fn body_of(raw: Option<&Value>, msg_type: &str) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    match msg_type {
        "text" => str_field(raw.get("text"), "body"),
        "button" => str_field(raw.get("button"), "text"),
        "interactive" => interactive_inner(raw)
            .map(|inner| str_field(Some(inner), "title"))
            .unwrap_or_default(),
        kind if gateway_whatsapp_cloud::CLOUD_INBOUND_MEDIA_KINDS.contains(&kind) => {
            str_field(raw.get(kind), "caption")
        }
        _ => String::new(),
    }
}

struct SelectedChange<'a> {
    object_ok: bool,
    field: String,
    entry: Option<&'a Value>,
    value: Option<&'a Value>,
}

// Walk `entry[].changes[]` and prefer the first `messages` change; fall back to the first object
// change so a `template_status_update` can still be classified as a non-message change.
fn select_change<'a>(payload: &'a Value) -> SelectedChange<'a> {
    let object_ok = str_field(Some(payload), "object") == gateway_whatsapp_cloud::CLOUD_WABA_OBJECT;
    let mut first: Option<(&Value, &Value, &Value)> = None;
    let mut message_change: Option<(&Value, &Value, &Value)> = None;
    if let Some(entries) = payload.get("entry").and_then(Value::as_array) {
        for entry in entries {
            if let Some(changes) = entry.get("changes").and_then(Value::as_array) {
                for change in changes {
                    let Some(value) = change.get("value") else {
                        continue;
                    };
                    if !value.is_object() {
                        continue;
                    }
                    if first.is_none() {
                        first = Some((entry, change, value));
                    }
                    if str_field(Some(change), "field")
                        == gateway_whatsapp_cloud::CLOUD_MESSAGES_FIELD
                    {
                        message_change = Some((entry, change, value));
                        break;
                    }
                }
                if message_change.is_some() {
                    break;
                }
            }
        }
    }
    let chosen = message_change.or(first);
    SelectedChange {
        object_ok,
        field: chosen
            .map(|(_, change, _)| str_field(Some(change), "field"))
            .unwrap_or_default(),
        entry: chosen.map(|(entry, _, _)| entry),
        value: chosen.map(|(_, _, value)| value),
    }
}

// --------------------------------------------------------------------------- //
// Typed verdict projection. `decide` is the single entry point; the direct function is only a
// total fallback for an unknown kind (which cannot happen for the literals used here).
// --------------------------------------------------------------------------- //

fn webhook_verdict(facts: &CloudFacts) -> WebhookVerdict {
    match gateway_whatsapp_cloud::decide(facts, "webhook") {
        Some(CloudVerdict::Webhook(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::webhook_decision(facts),
    }
}

fn event_verdict(facts: &CloudFacts) -> EventVerdict {
    match gateway_whatsapp_cloud::decide(facts, "event") {
        Some(CloudVerdict::Event(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::event_decision(facts),
    }
}

fn identity_verdict(facts: &CloudFacts) -> IdentityVerdict {
    match gateway_whatsapp_cloud::decide(facts, "identity") {
        Some(CloudVerdict::Identity(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::identity_decision(facts),
    }
}

fn authz_verdict(facts: &CloudFacts) -> AuthorizationVerdict {
    match gateway_whatsapp_cloud::decide(facts, "authz") {
        Some(CloudVerdict::Authz(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::authz_decision(facts),
    }
}

fn tap_verdict(facts: &CloudFacts) -> TapVerdict {
    match gateway_whatsapp_cloud::decide(facts, "tap") {
        Some(CloudVerdict::Tap(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::tap_decision(facts),
    }
}

fn media_verdict(facts: &CloudFacts) -> MediaVerdict {
    match gateway_whatsapp_cloud::decide(facts, "media") {
        Some(CloudVerdict::Media(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::media_decision(facts),
    }
}

fn shape_verdict(facts: &CloudFacts) -> ShapeVerdict {
    match gateway_whatsapp_cloud::decide(facts, "shape") {
        Some(CloudVerdict::Shape(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::shape_decision(facts),
    }
}

fn target_verdict(facts: &CloudFacts) -> TargetVerdict {
    match gateway_whatsapp_cloud::decide(facts, "target") {
        Some(CloudVerdict::Target(verdict)) => verdict,
        _ => gateway_whatsapp_cloud::target_decision(facts),
    }
}

fn ingress_base(
    facts: &CloudFacts,
    identity: &IdentityVerdict,
    kind: &str,
    profile: &str,
) -> AdmittedIngress {
    AdmittedIngress {
        kind: kind.to_string(),
        chat_id: identity.session_chat_id.clone(),
        sender: facts.sd_sender.trim().to_string(),
        dedupe_key: identity.dedupe_key.clone(),
        dedupable: identity.dedupable,
        reply_to_id: identity.reply_to_id.clone(),
        reply_to_is_own: identity.reply_to_is_own,
        reply_text_source: identity.reply_text_source.clone(),
        reply_text: if identity.reply_text_source == "store" {
            facts.id_cached_text.clone()
        } else {
            String::new()
        },
        text: String::new(),
        button_id: String::new(),
        button_title: String::new(),
        handler: String::new(),
        claimed: false,
        attachment: None,
        profile: profile.to_string(),
    }
}

fn ingress_attachment(facts: &CloudFacts, media: &MediaVerdict) -> Option<IngressAttachment> {
    if !media.eligible {
        return None;
    }
    Some(IngressAttachment {
        kind: media.final_kind.clone(),
        media_id: facts.md_media_id.clone(),
        link: facts.md_link.clone(),
        caption: facts.md_caption.clone(),
        filename: facts.md_filename.clone(),
        injected: media.injected,
    })
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct WhatsappCloudAdapter {
    config: WhatsappCloudConfig,
    transport: Option<Rc<dyn WhatsappCloudTransport>>,
}

impl std::fmt::Debug for WhatsappCloudAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WhatsappCloudAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl WhatsappCloudAdapter {
    // No transport: every operation that would touch Graph refuses closed.
    pub fn new(config: WhatsappCloudConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(
        config: WhatsappCloudConfig,
        transport: Rc<dyn WhatsappCloudTransport>,
    ) -> Self {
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

    fn bound(&self) -> Result<(), WhatsappCloudError> {
        if self.config.profile.trim().is_empty() {
            Err(WhatsappCloudError::UnboundProfile)
        } else {
            Ok(())
        }
    }

    fn transport(&self) -> Result<&Rc<dyn WhatsappCloudTransport>, WhatsappCloudError> {
        self.transport
            .as_ref()
            .ok_or(WhatsappCloudError::NoTransport)
    }

    // Map one Graph webhook into the injected facts, run the pure core, then execute the verdict.
    // All non-wire facts come from injected config; per-event host state comes from `_hermes`.
    pub fn handle_webhook(&self, payload: &Value) -> IngressVerdict {
        if self.bound().is_err() {
            return IngressVerdict::Refused(WhatsappCloudError::UnboundProfile);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return IngressVerdict::Refused(error),
        };
        if !payload.is_object() {
            return IngressVerdict::Refused(WhatsappCloudError::MalformedWebhook);
        }

        let phase = host_str(payload, "phase");
        let phase = if phase.is_empty() {
            "webhook_post".to_string()
        } else {
            phase
        };
        let signature = host_str(payload, "signature");
        let raw_body = host_str(payload, "raw_body").into_bytes();
        let declared_bytes = host_i64(payload, "body_bytes", 0);
        let body_bytes = if declared_bytes > 0 {
            declared_bytes
        } else {
            raw_body.len() as i64
        };
        let auth = WebhookAuth {
            phase: phase.clone(),
            signature_header: signature.clone(),
            raw_body,
            body_bytes,
            hub_mode: host_str(payload, "hub_mode"),
            verify_token: host_str(payload, "verify_token"),
            challenge: host_str(payload, "challenge"),
        };

        // The body cap runs before authentication. Oversized / failed verification degrades to a
        // fully denied injected result; it never becomes a partial pass.
        let too_large = body_bytes > self.config.caps.webhook_body_cap;
        let auth_result = if too_large {
            WebhookAuthResult::denied()
        } else {
            transport
                .validate_webhook(&auth)
                .unwrap_or_else(|_| WebhookAuthResult::denied())
        };

        let hex = signature.strip_prefix("sha256=").unwrap_or("").trim();
        let scheme_ok = signature.starts_with("sha256=") && !hex.is_empty();
        let hex_present = scheme_ok && hex.bytes().all(|b| b.is_ascii_hexdigit());
        let webhook_facts = json!({
            "wh_phase": phase.clone(),
            "wh_verify_token_set": auth_result.verify_token_set,
            "wh_hub_mode": auth.hub_mode.clone(),
            "wh_hub_token_match": auth_result.verify_token_match,
            "wh_challenge_present": !auth.challenge.is_empty(),
            "wh_app_secret_set": auth_result.app_secret_set,
            "wh_sig_scheme_ok": scheme_ok,
            "wh_sig_hex_present": hex_present,
            "wh_mac_valid": auth_result.signature_valid && !too_large,
            "wh_body_bytes": body_bytes,
            "wh_body_cap": self.config.caps.webhook_body_cap,
            "wh_json_object": payload.is_object(),
        });
        let webhook = webhook_verdict(&CloudFacts::from_value(&webhook_facts));
        if !webhook.accepted {
            return IngressVerdict::Refused(error_for_webhook(&webhook.refusal));
        }
        if webhook.challenge_echo {
            return IngressVerdict::Handshake(auth.challenge);
        }

        let selected = select_change(payload);
        let metadata = selected.value.and_then(|value| value.get("metadata"));
        let messages = selected
            .value
            .and_then(|value| value.get("messages"))
            .and_then(Value::as_array);
        let statuses = selected
            .value
            .and_then(|value| value.get("statuses"))
            .and_then(Value::as_array);
        let raw = messages
            .and_then(|items| items.first())
            .filter(|item| item.is_object());
        let msg_type = raw
            .map(|message| str_field(Some(message), "type"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase();

        let sender = raw
            .map(|message| str_field(Some(message), "from"))
            .unwrap_or_default();
        let principal = sender.trim().to_string();
        let is_interactive = msg_type == "interactive" || msg_type == "button";
        let inner = raw.and_then(interactive_inner);
        let button_id = inner
            .map(|entry| str_field(Some(entry), "id"))
            .unwrap_or_default();
        let button_title = inner
            .map(|entry| str_field(Some(entry), "title"))
            .unwrap_or_default();
        let body = body_of(raw, &msg_type);
        let button_parts = button_id.split(':').take(3).count() as i64;
        let handler_known = gateway_whatsapp_cloud::CLOUD_INTERACTIVE_PREFIXES
            .iter()
            .any(|prefix| button_id.starts_with(*prefix));
        let broadcast = is_broadcast(&sender) || host_bool(payload, "broadcast", false);
        let tap_dm_allowed = strict_dm_allowed(&self.config, &principal);

        let media_kind =
            if gateway_whatsapp_cloud::CLOUD_INBOUND_MEDIA_KINDS.contains(&msg_type.as_str()) {
                msg_type.clone()
            } else {
                String::new()
            };
        let media_object = if media_kind.is_empty() {
            None
        } else {
            raw.and_then(|message| message.get(media_kind.as_str()))
        };
        let media_id = media_object
            .map(|entry| str_field(Some(entry), "id"))
            .unwrap_or_default();
        let media_link = host_str(payload, "media_link");
        let media_caption = media_object
            .map(|entry| str_field(Some(entry), "caption"))
            .unwrap_or_default();
        let media_filename = media_object
            .map(|entry| str_field(Some(entry), "filename"))
            .unwrap_or_default();
        let media_cap = caps_for_kind(&self.config.caps, &media_kind);

        let wamid = raw
            .map(|message| str_field(Some(message), "id"))
            .unwrap_or_default();
        let context = raw.and_then(|message| message.get("context"));
        let context_id = context
            .map(|entry| str_field(Some(entry), "id"))
            .unwrap_or_default();
        let context_from = context
            .map(|entry| str_field(Some(entry), "from"))
            .unwrap_or_default();
        let configured_our_number = str_field(metadata, "display_phone_number");
        let our_number = if configured_our_number.is_empty() {
            self.config.our_number.clone()
        } else {
            configured_our_number
        };
        let group_shaped = raw
            .and_then(|message| message.get("chat"))
            .map(|chat| !chat.is_null())
            .unwrap_or(false);
        let phone_match = str_field(metadata, "phone_number_id") == self.config.phone_number_id;
        let entry_id = str_field(selected.entry, "id");
        let waba_configured = !self.config.waba_id.trim().is_empty();

        let facts_value = json!({
            "wh_phase": phase.clone(),
            "wh_verify_token_set": auth_result.verify_token_set,
            "wh_hub_mode": auth.hub_mode.clone(),
            "wh_hub_token_match": auth_result.verify_token_match,
            "wh_challenge_present": !auth.challenge.is_empty(),
            "wh_app_secret_set": auth_result.app_secret_set,
            "wh_sig_scheme_ok": scheme_ok,
            "wh_sig_hex_present": hex_present,
            "wh_mac_valid": auth_result.signature_valid && !too_large,
            "wh_body_bytes": body_bytes,
            "wh_body_cap": self.config.caps.webhook_body_cap,
            "wh_json_object": payload.is_object(),

            "ev_object_ok": selected.object_ok,
            "ev_change_field": selected.field,
            "ev_phone_match": phone_match,
            "ev_waba_configured": waba_configured,
            "ev_waba_match": entry_id == self.config.waba_id,
            "ev_has_messages": messages.map(|items| !items.is_empty()).unwrap_or(false),
            "ev_has_statuses": statuses.map(|items| !items.is_empty()).unwrap_or(false),
            "ev_message_type": msg_type.clone(),
            "ev_contentless": gateway_whatsapp_cloud::CLOUD_CONTENTLESS_KINDS.contains(&msg_type.as_str()),
            "ev_group_shaped": group_shaped,
            "ev_interactive_claimed": false,

            "id_wamid": wamid,
            "id_wamid_seen": host_bool(payload, "wamid_seen", false),
            "id_phone_id": self.config.phone_number_id.clone(),
            "id_context_id": context_id,
            "id_context_from": context_from,
            "id_our_number": our_number,
            "id_cached_text_found": host_bool(payload, "reply_text_found", false),
            "id_cached_text": host_str(payload, "reply_text"),

            "sd_sender": sender,
            "sd_principal": principal.clone(),
            "sd_bsuid": is_bsuid(principal.trim()),
            "sd_allow_entries": self.config.allowed_users.clone(),
            "sd_wildcard": self.config.allowed_users.iter().any(|e| e.trim() == "*"),
            "sd_policy": self.config.dm_policy.clone(),
            "sd_opted_in": self.config.allow_all,
            "sd_allowlisted": allowlisted(&self.config, &principal),
            "sd_is_tap": is_interactive,
            "sd_tap_dm_allowed": tap_dm_allowed,
            "sd_broadcast": broadcast,

            "tp_is_interactive": is_interactive,
            "tp_button_id": button_id,
            "tp_button_parts": button_parts,
            "tp_handler_known": handler_known,
            "tp_state_live": host_bool(payload, "tap_state_live", false),
            "tp_dm_allowed": tap_dm_allowed,
            "tp_text": body.clone(),
            "tp_starts_slash": body.starts_with('/'),
            "tp_caption_command": host_bool(payload, "caption_command", false),
            "tp_broadcast": broadcast,

            "md_kind": media_kind,
            "md_size": host_i64(payload, "media_size", 0),
            "md_cap": media_cap,
            "md_media_id": media_id.clone(),
            "md_id_valid": is_valid_media_id(
                media_id.trim(),
                self.config.caps.max_media_id_bytes,
            ),
            "md_link": media_link,
            "md_source_https": host_str(payload, "media_link").starts_with("https://"),
            "md_upload_has_id": !media_id.trim().is_empty(),
            "md_caption": media_caption,
            "md_filename": media_filename.clone(),
            "md_suffix": extension_of(&media_filename),
            "md_inject_bytes": host_i64(payload, "inject_bytes", 0),
            "md_inject_cap": self.config.caps.text_inject_cap,
        });
        let facts = CloudFacts::from_value(&facts_value);
        let tap = tap_verdict(&facts);
        let authz = authz_verdict(&facts);
        let identity = identity_verdict(&facts);

        // A tap is claimed before ordinary text dispatch only when it also passes the strict DM
        // gate; an unauthorized tap falls through to the authz refusal below.
        let mut ingress_facts = facts.clone();
        ingress_facts.ev_interactive_claimed = tap.claimed && authz.admitted;
        let event = event_verdict(&ingress_facts);

        match event.decision.as_str() {
            "ignore" if event.reason == "wrong_phone_number" || event.reason == "wrong_waba" => {
                IngressVerdict::Refused(WhatsappCloudError::WrongBot)
            }
            "ignore" | "status_log" | "drop_contentless" => IngressVerdict::Ignored,
            "drop_group" => IngressVerdict::Refused(WhatsappCloudError::GroupUnsupported),
            "claim_interactive" => {
                let mut ingress =
                    ingress_base(&ingress_facts, &identity, "tap", &self.config.profile);
                ingress.text = tap.translated_text.clone();
                ingress.button_id = facts.tp_button_id.clone();
                ingress.button_title = button_title;
                ingress.handler = tap.handler.clone();
                ingress.claimed = tap.claimed;
                IngressVerdict::Admit(ingress)
            }
            "dispatch" => {
                if identity.duplicate {
                    return IngressVerdict::Refused(WhatsappCloudError::Duplicate);
                }
                if !authz.admitted {
                    return IngressVerdict::Refused(error_for_authz(&authz.refusal));
                }
                let media = media_verdict(&ingress_facts);
                if media.rejected {
                    return IngressVerdict::Refused(WhatsappCloudError::MediaIneligible);
                }
                let mut ingress = ingress_base(
                    &ingress_facts,
                    &identity,
                    &event.event_type,
                    &self.config.profile,
                );
                ingress.text = tap.translated_text.clone();
                if !tap.process {
                    ingress.kind = "tap".to_string();
                    ingress.button_id = facts.tp_button_id.clone();
                    ingress.button_title = button_title;
                    ingress.handler = tap.handler.clone();
                    ingress.claimed = tap.claimed;
                }
                ingress.attachment = ingress_attachment(&ingress_facts, &media);
                IngressVerdict::Admit(ingress)
            }
            _ => IngressVerdict::Refused(WhatsappCloudError::Refused),
        }
    }

    // Pure egress facts: the caller's outbound payload plus hard-coded base facts (never derived
    // from caller text). The wire parameters are read back from the core's verdicts only.
    fn dispatch_facts(&self, message: &OutboundMessage) -> Value {
        let media = message.media.as_ref();
        let media_kind = media
            .map(|entry| entry.kind.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let media_id = media
            .map(|entry| entry.media_id.clone())
            .unwrap_or_default();
        let media_link = media.map(|entry| entry.link.clone()).unwrap_or_default();
        let media_filename = media
            .map(|entry| entry.filename.clone())
            .unwrap_or_default();
        let media_suffix = media
            .map(|entry| entry.suffix.clone())
            .unwrap_or_else(|| extension_of(&media_filename));
        json!({
            "tg_target": message.target.clone(),
            "tg_home_channel": self.config.home_channel.clone(),
            "tg_use_home": message.use_home,
            "tg_phone_id_set": !self.config.phone_number_id.trim().is_empty(),
            "tg_token_set": self.config.token_set,
            "tg_profile_served": self.config.profile_served,
            "tg_profile_bound": self.config.profile_bound,
            "tg_delivery_owner": self.config.delivery_owner,
            "tg_chat_known": self.config.chats_configured
                && self.config.known_chats.iter().any(|chat| chat.trim() == message.target),
            "tg_broadcast": is_broadcast(&message.target),
            "tg_target_allowed": self.config.allowed_targets.is_empty()
                || self.config
                    .allowed_targets
                    .iter()
                    .any(|entry| entry.trim() == message.target),

            "sh_within_window": message.within_window,
            "sh_template_supported": self.config.template_supported,
            "sh_template_approved": self.config.template_approved,
            "sh_template_name": message.template_name.clone(),
            "sh_language": message.language.clone(),
            "sh_has_components": message.has_components,

            "md_kind": media_kind,
            "md_size": media.map(|entry| entry.size).unwrap_or(0),
            "md_cap": caps_for_kind(&self.config.caps, &media_kind),
            "md_media_id": media_id.clone(),
            "md_id_valid": is_valid_media_id(media_id.trim(), self.config.caps.max_media_id_bytes),
            "md_link": media_link.clone(),
            "md_source_https": media_link.starts_with("https://"),
            "md_upload_has_id": !media_id.trim().is_empty(),
            "md_caption": media.map(|entry| entry.caption.clone()).unwrap_or_default(),
            "md_filename": media_filename,
            "md_suffix": media_suffix,
            "md_inject_bytes": media.map(|entry| entry.inject_bytes).unwrap_or(0),
            "md_inject_cap": self.config.caps.text_inject_cap,
        })
    }

    // Admit through the pure core FIRST; only then touch the injected transport.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        if self.transport.is_none() {
            return refused(WhatsappCloudError::NoTransport);
        }
        if message.profile != self.config.profile {
            return refused(WhatsappCloudError::CrossProfile);
        }
        if message.target.trim().is_empty() || message.target.len() > MAX_ID_BYTES {
            return refused(WhatsappCloudError::MalformedWebhook);
        }
        if self
            .config
            .phone_number_id
            .len()
            .max(self.config.waba_id.len())
            > MAX_ID_BYTES
        {
            return refused(WhatsappCloudError::NotConfigured);
        }
        if message.text.is_empty() && message.media.is_none() {
            return refused(WhatsappCloudError::MalformedWebhook);
        }

        let facts = CloudFacts::from_value(&self.dispatch_facts(message));
        let target = target_verdict(&facts);
        if !target.deliverable {
            return refused(error_for_target(&target.refusal));
        }
        let shape = shape_verdict(&facts);
        if shape.shape == "refused" {
            return refused(WhatsappCloudError::TemplateNotImplemented);
        }

        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };

        if let Some(media) = message.media.as_ref() {
            if !gateway_whatsapp_cloud::CLOUD_INBOUND_MEDIA_KINDS
                .contains(&media.kind.trim().to_ascii_lowercase().as_str())
            {
                return refused(WhatsappCloudError::MediaIneligible);
            }
            let verified = media_verdict(&facts);
            if verified.rejected || verified.ref_kind == "none" {
                return refused(WhatsappCloudError::MediaIneligible);
            }
            let media_ref = if verified.ref_kind == "link" {
                facts.md_link.clone()
            } else {
                facts.md_media_id.clone()
            };
            let send = CloudMediaSend {
                target: target.target.clone(),
                kind: verified.final_kind.clone(),
                media_ref,
                ref_kind: verified.ref_kind.clone(),
                caption: if verified.caption_allowed {
                    facts.md_caption.clone()
                } else {
                    String::new()
                },
                filename: if verified.filename_allowed {
                    facts.md_filename.clone()
                } else {
                    String::new()
                },
                injected_text: verified.injected,
            };
            return match transport.send_media(&send) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(WhatsappCloudError::TransportFailed),
            };
        }

        if shape.shape == "template" {
            let send = CloudTemplateSend {
                target: target.target.clone(),
                name: facts.sh_template_name.clone(),
                language: shape.locale.clone(),
                components: shape.components,
            };
            return match transport.send_template(&send) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(WhatsappCloudError::TransportFailed),
            };
        }

        let send = CloudTextSend {
            target: target.target.clone(),
            text: message.text.clone(),
            reply_to: if shape.quote_allowed {
                message.reply_to.clone()
            } else {
                String::new()
            },
        };
        match transport.send_text(&send) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(WhatsappCloudError::TransportFailed),
        }
    }

    // Fetch an inbound Graph media id through the injected transport. The id and the fetched bytes
    // are both capped before the client is called / before bytes are handed to the caller.
    pub fn fetch_media(&self, media_id: &str, kind: &str) -> Result<Vec<u8>, WhatsappCloudError> {
        self.bound()?;
        let transport = self.transport()?;
        let lowered = kind.trim().to_ascii_lowercase();
        let cap = caps_for_kind(&self.config.caps, &lowered);
        if cap <= 0 || !is_valid_media_id(media_id.trim(), self.config.caps.max_media_id_bytes) {
            return Err(WhatsappCloudError::MediaIneligible);
        }
        let bytes = transport
            .download_media(media_id.trim())
            .map_err(|_| WhatsappCloudError::TransportFailed)?;
        if bytes.len() as i64 > cap {
            return Err(WhatsappCloudError::MediaIneligible);
        }
        Ok(bytes)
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
    struct FakeTransport {
        texts: RefCell<Vec<CloudTextSend>>,
        templates: RefCell<Vec<CloudTemplateSend>>,
        media: RefCell<Vec<CloudMediaSend>>,
        downloads: RefCell<Vec<String>>,
        signature_valid: bool,
        app_secret_set: bool,
        verify_token_set: bool,
        verify_token_match: bool,
        fail: bool,
        oversized_download: bool,
    }

    impl FakeTransport {
        fn accepting() -> Self {
            Self {
                signature_valid: true,
                app_secret_set: true,
                verify_token_set: true,
                verify_token_match: true,
                ..Self::default()
            }
        }

        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::accepting()
            }
        }
    }

    impl WhatsappCloudTransport for FakeTransport {
        fn validate_webhook(
            &self,
            _auth: &WebhookAuth,
        ) -> Result<WebhookAuthResult, WhatsappCloudError> {
            if self.fail {
                return Err(WhatsappCloudError::TransportFailed);
            }
            Ok(WebhookAuthResult {
                app_secret_set: self.app_secret_set,
                verify_token_set: self.verify_token_set,
                verify_token_match: self.verify_token_match,
                signature_valid: self.signature_valid,
            })
        }

        fn send_text(&self, send: &CloudTextSend) -> Result<(), WhatsappCloudError> {
            if self.fail {
                return Err(WhatsappCloudError::TransportFailed);
            }
            self.texts.borrow_mut().push(send.clone());
            Ok(())
        }

        fn send_template(&self, send: &CloudTemplateSend) -> Result<(), WhatsappCloudError> {
            if self.fail {
                return Err(WhatsappCloudError::TransportFailed);
            }
            self.templates.borrow_mut().push(send.clone());
            Ok(())
        }

        fn send_media(&self, send: &CloudMediaSend) -> Result<(), WhatsappCloudError> {
            if self.fail {
                return Err(WhatsappCloudError::TransportFailed);
            }
            self.media.borrow_mut().push(send.clone());
            Ok(())
        }

        fn download_media(&self, media_id: &str) -> Result<Vec<u8>, WhatsappCloudError> {
            if self.fail {
                return Err(WhatsappCloudError::TransportFailed);
            }
            self.downloads.borrow_mut().push(media_id.to_string());
            if self.oversized_download {
                Ok(vec![
                    0u8;
                    (gateway_whatsapp_cloud::CLOUD_IMAGE_MAX_BYTES + 1)
                        as usize
                ])
            } else {
                Ok(vec![7u8; 16])
            }
        }
    }

    fn config() -> WhatsappCloudConfig {
        let mut config = WhatsappCloudConfig::new("1234567890", "waba-1", "default");
        config.our_number = "14155550100".to_string();
        config.dm_policy = "open".to_string();
        config.allow_all = true;
        config.chats_configured = true;
        config.known_chats = vec!["14155550123".to_string()];
        config
    }

    fn adapter() -> (WhatsappCloudAdapter, Rc<FakeTransport>) {
        let transport = Rc::new(FakeTransport::accepting());
        let adapter = WhatsappCloudAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn webhook() -> Value {
        json!({
            "object": "whatsapp_business_account",
            "entry": [{
                "id": "waba-1",
                "changes": [{
                    "field": "messages",
                    "value": {
                        "metadata": {
                            "display_phone_number": "14155550100",
                            "phone_number_id": "1234567890"
                        },
                        "contacts": [{
                            "wa_id": "14155550123",
                            "profile": {"name": "Alice"}
                        }],
                        "messages": [{
                            "id": "wamid.01ABC",
                            "from": "14155550123",
                            "timestamp": "1700000000",
                            "type": "text",
                            "text": {"body": "hello"}
                        }]
                    }
                }]
            }],
            "_hermes": {
                "raw_body": "{\"object\":\"whatsapp_business_account\"}",
                "signature": "sha256=abcdef0123456789"
            }
        })
    }

    #[test]
    fn text_message_is_admitted_with_phone_identity_and_dedupe_key() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_webhook(&webhook());
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.kind, "text");
        assert_eq!(ingress.chat_id, "whatsapp_cloud:1234567890:14155550123");
        assert_eq!(ingress.sender, "14155550123");
        assert_eq!(ingress.dedupe_key, "wamid.01ABC");
        assert!(ingress.dedupable);
        assert_eq!(ingress.text, "hello");
        assert_eq!(ingress.profile, "default");
        assert!(ingress.attachment.is_none());
        assert!(transport.texts.borrow().is_empty());
    }

    #[test]
    fn button_reply_is_admitted_as_a_claimed_tap() {
        let (adapter, _) = adapter();
        let mut payload = webhook();
        let message = &mut payload["entry"][0]["changes"][0]["value"]["messages"][0];
        *message = json!({
            "id": "wamid.btn1",
            "from": "14155550123",
            "type": "interactive",
            "interactive": {
                "type": "button_reply",
                "button_reply": {"id": "cl:state1:0", "title": "Yes"}
            }
        });
        payload["_hermes"]["tap_state_live"] = json!(true);
        let ingress = match adapter.handle_webhook(&payload) {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admitted tap, got {other:?}"),
        };
        assert_eq!(ingress.kind, "tap");
        assert_eq!(ingress.button_id, "cl:state1:0");
        assert_eq!(ingress.button_title, "Yes");
        assert_eq!(ingress.handler, "cl:");
        assert!(ingress.claimed);
        assert_eq!(ingress.dedupe_key, "wamid.btn1");
    }

    #[test]
    fn reaction_and_template_status_are_ignored() {
        let (adapter, _) = adapter();
        let mut reaction = webhook();
        reaction["entry"][0]["changes"][0]["value"]["messages"][0]["type"] = json!("reaction");
        assert_eq!(adapter.handle_webhook(&reaction), IngressVerdict::Ignored);

        let mut status = webhook();
        status["entry"][0]["changes"][0]["field"] = json!("template_status_update");
        assert_eq!(adapter.handle_webhook(&status), IngressVerdict::Ignored);
    }

    #[test]
    fn group_shaped_message_is_refused() {
        let (adapter, _) = adapter();
        let mut payload = webhook();
        payload["entry"][0]["changes"][0]["value"]["messages"][0]["chat"] =
            json!({"id": "group-1"});
        assert_eq!(
            adapter.handle_webhook(&payload),
            IngressVerdict::Refused(WhatsappCloudError::GroupUnsupported)
        );
    }

    #[test]
    fn unauthorized_sender_is_refused() {
        let transport = Rc::new(FakeTransport::accepting());
        let mut config = config();
        config.dm_policy = "allowlist".to_string();
        let adapter = WhatsappCloudAdapter::with_transport(config, transport);
        assert_eq!(
            adapter.handle_webhook(&webhook()),
            IngressVerdict::Refused(WhatsappCloudError::UnauthorizedSender)
        );
    }

    #[test]
    fn wrong_bot_phone_number_is_refused() {
        let (adapter, _) = adapter();
        let mut payload = webhook();
        payload["entry"][0]["changes"][0]["value"]["metadata"]["phone_number_id"] =
            json!("other-number");
        assert_eq!(
            adapter.handle_webhook(&payload),
            IngressVerdict::Refused(WhatsappCloudError::WrongBot)
        );
    }

    #[test]
    fn signature_failure_is_refused() {
        let transport = Rc::new(FakeTransport {
            signature_valid: false,
            ..FakeTransport::accepting()
        });
        let adapter = WhatsappCloudAdapter::with_transport(config(), transport);
        assert_eq!(
            adapter.handle_webhook(&webhook()),
            IngressVerdict::Refused(WhatsappCloudError::BadSignature)
        );
    }

    #[test]
    fn oversized_media_is_refused() {
        let (adapter, _) = adapter();
        let mut payload = webhook();
        let message = &mut payload["entry"][0]["changes"][0]["value"]["messages"][0];
        *message = json!({
            "id": "wamid.media1",
            "from": "14155550123",
            "type": "image",
            "image": {"id": "media-01", "mime_type": "image/jpeg"}
        });
        payload["_hermes"]["media_size"] = json!(gateway_whatsapp_cloud::CLOUD_IMAGE_MAX_BYTES + 1);
        assert_eq!(
            adapter.handle_webhook(&payload),
            IngressVerdict::Refused(WhatsappCloudError::MediaIneligible)
        );
    }

    #[test]
    fn no_transport_refuses_all_wire_operations() {
        let adapter = WhatsappCloudAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_webhook(&webhook()),
            IngressVerdict::Refused(WhatsappCloudError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("14155550123", "answer", "default")),
            refused(WhatsappCloudError::NoTransport)
        );
        assert_eq!(
            adapter.fetch_media("media-01", "image"),
            Err(WhatsappCloudError::NoTransport)
        );
    }

    #[test]
    fn unbound_profile_refuses_all_doors() {
        let transport = Rc::new(FakeTransport::accepting());
        let adapter = WhatsappCloudAdapter::with_transport(
            WhatsappCloudConfig::new("1234567890", "waba-1", "  "),
            transport,
        );
        assert_eq!(
            adapter.handle_webhook(&webhook()),
            IngressVerdict::Refused(WhatsappCloudError::UnboundProfile)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("14155550123", "answer", "  ")),
            refused(WhatsappCloudError::UnboundProfile)
        );
    }

    #[test]
    fn dispatch_sends_text_and_refuses_unimplemented_template() {
        let (adapter, transport) = adapter();
        let message = OutboundMessage::new("14155550123", "answer", "default");
        assert!(adapter.dispatch(&message).is_sent());
        let sends = transport.texts.borrow();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].target, "14155550123");
        assert_eq!(sends[0].text, "answer");
        drop(sends);

        let mut out_of_window = message;
        out_of_window.within_window = false;
        assert_eq!(
            adapter.dispatch(&out_of_window),
            refused(WhatsappCloudError::TemplateNotImplemented)
        );
        assert!(transport.templates.borrow().is_empty());
        assert_eq!(transport.texts.borrow().len(), 1);
    }

    #[test]
    fn dispatch_media_uses_the_pure_media_verdict() {
        let (adapter, transport) = adapter();
        let mut message = OutboundMessage::new("14155550123", "", "default");
        let mut media = CloudMediaOut::new("image", "media-01");
        media.caption = "photo".to_string();
        message.media = Some(media);
        assert!(adapter.dispatch(&message).is_sent());
        let sends = transport.media.borrow();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].kind, "image");
        assert_eq!(sends[0].ref_kind, "id");
        assert_eq!(sends[0].caption, "photo");
        drop(sends);

        let mut oversized = message;
        let mut media = CloudMediaOut::new("image", "media-01");
        media.size = gateway_whatsapp_cloud::CLOUD_IMAGE_MAX_BYTES + 1;
        oversized.media = Some(media);
        assert_eq!(
            adapter.dispatch(&oversized),
            refused(WhatsappCloudError::MediaIneligible)
        );
        assert_eq!(transport.media.borrow().len(), 1);
    }

    #[test]
    fn fetch_media_is_capped_and_transport_failure_is_closed() {
        let (adapter, transport) = adapter();
        assert_eq!(adapter.fetch_media("media-01", "image"), Ok(vec![7u8; 16]));
        assert_eq!(
            transport.downloads.borrow().as_slice(),
            &["media-01".to_string()]
        );

        let oversized = Rc::new(FakeTransport {
            oversized_download: true,
            ..FakeTransport::accepting()
        });
        let oversized_adapter = WhatsappCloudAdapter::with_transport(config(), oversized);
        assert_eq!(
            oversized_adapter.fetch_media("media-01", "image"),
            Err(WhatsappCloudError::MediaIneligible)
        );

        let failing = Rc::new(FakeTransport::failing());
        let failing_adapter = WhatsappCloudAdapter::with_transport(config(), failing);
        assert_eq!(
            failing_adapter.dispatch(&OutboundMessage::new("14155550123", "answer", "default")),
            refused(WhatsappCloudError::TransportFailed)
        );
    }

    #[test]
    fn errors_never_echo_secrets_payloads_or_phones() {
        let secret = "EAAsupersecrettoken";
        let (adapter, _) = adapter();

        let mut payload = webhook();
        payload["_hermes"]["signature"] = json!(format!("sha256={secret}"));
        payload["_hermes"]["verify_token"] = json!(secret);
        payload["entry"][0]["changes"][0]["value"]["metadata"]["phone_number_id"] = json!(secret);
        let verdict = adapter.handle_webhook(&payload);
        let error = match verdict {
            IngressVerdict::Refused(error) => error,
            other => panic!("expected refusal, got {other:?}"),
        };
        assert!(!error.message().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
        assert!(!error.to_string().contains(secret));

        let dispatch = adapter.dispatch(&OutboundMessage::new(secret, secret, "other"));
        assert_eq!(dispatch, refused(WhatsappCloudError::CrossProfile));
        assert!(!format!("{dispatch:?}").contains(secret));
    }
}
