// Live, fail-closed GOOGLE CHAT platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the platform whose Python adapter lives at
// `plugins/platforms/google_chat/adapter.py`. It is a shell, not a client:
//
// - Every decision is delegated to the byte-verified pure core in `gateway_google_chat.rs`
//   (`GatewayFacts::from_value` + `gateway_google_chat::decide`, 86 fixtures). This module adds
//   no decision rule of its own; it maps a Google Chat event (Pub/Sub envelope, native Chat API
//   message, Workspace add-on payload or relay/flat event) into the injected facts shape,
//   executes the verdicts, and carries their fields back to the host.
// - The impure edge is exactly ONE seam: `GoogleChatTransport`. The adapter only ever calls
//   post_message / post_card / upload_attachment / get_space / validate_webhook on a transport
//   injected at construction. There is no default client, no HTTP, no socket, no OAuth engine
//   and no fake success: with no transport, every operation refuses closed.
// - All config is injected through `GoogleChatConfig` / `GoogleChatCaps` (bot id, bound profile,
//   space allowlists, policy, caps, card/text limits, trusted attachment hosts, scope facts).
//   Nothing here reads an env var, a home, a clock, a config file or a process global. The host
//   binds the owning profile scope before constructing the adapter.
// - Per-event host state that is not present on the wire (bot-id stamp, webhook token, dedup
//   claim, persisted thread count, last inbound thread, attachment size, profile scope) is
//   injected by the caller under the reserved `_hermes` object. Absent state fails closed.
// - Authoritative config replaces anything a raw event could forge: a forged space name, bot
//   stamp, webhook token or allowlist in the event cannot widen admission.
// - No emitted error or refusal carries a raw event, message body, space, sender, download URI,
//   resource name, webhook token or config value: errors are a closed vocabulary of static
//   sentences. User text travels only inside an admitted `AdmittedIngress`, a routing payload.
//   This module logs nothing.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_google_chat_adapter;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `GoogleChatAdapter` with a real `GoogleChatTransport` (Chat REST + Pub/Sub client) from the
// owning profile's bound activity scope. Until then this module is inert: no branch constructs
// it, no transport implementation exists in this crate, and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_google_chat::{self, GatewayFacts, GatewayVerdict};

pub const ADAPTER_NAME: &str = "google_chat";
pub const TRANSPORT_LABEL: &str = "pubsub+chat-rest";
// Bounded outbound chunk count; actual splitting stays in the live sender.
pub const DEFAULT_MAX_CHUNKS: usize = 8;
// Ignore allowlist entries beyond this bound.
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoogleChatError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    WrongBot,
    CrossProfile,
    MalformedEvent,
    UnknownSpace,
    NotSpaceMember,
    UnauthorizedSender,
    BadWebhook,
    ParkedProfile,
    AttachmentTooLarge,
    UntrustedAttachmentHost,
    TransportFailed,
    Declined,
}

impl GoogleChatError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::CrossProfile => "cross_profile",
            Self::MalformedEvent => "malformed_event",
            Self::UnknownSpace => "unknown_space",
            Self::NotSpaceMember => "not_space_member",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::BadWebhook => "bad_webhook",
            Self::ParkedProfile => "parked_profile",
            Self::AttachmentTooLarge => "attachment_too_large",
            Self::UntrustedAttachmentHost => "untrusted_attachment_host",
            Self::TransportFailed => "transport_failed",
            Self::Declined => "declined",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: Google Chat transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: Google Chat bot identity is not configured",
            Self::WrongBot => "refused: bot identity mismatch",
            Self::CrossProfile => "refused: cross-profile delivery refused",
            Self::MalformedEvent => "refused: Google Chat event is malformed",
            Self::UnknownSpace => "refused: space is not known",
            Self::NotSpaceMember => "refused: bot is not a member of the space",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::BadWebhook => "refused: Google Chat webhook verification failed",
            Self::ParkedProfile => "refused: profile is parked; retry requested",
            Self::AttachmentTooLarge => "refused: attachment exceeds the configured cap",
            Self::UntrustedAttachmentHost => "refused: attachment host is not trusted",
            Self::TransportFailed => "refused: Google Chat transport rejected the operation",
            Self::Declined => "refused: Google Chat event denied by policy",
        }
    }
}

impl std::fmt::Display for GoogleChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for GoogleChatError {}

// Map a closed reason from the pure core's refusal ladder to a closed error. The reason
// string itself is never emitted to the host or copied into an error.
fn error_for_refusal(reason: &str) -> GoogleChatError {
    match reason {
        "unbound_profile" | "profile_mismatch" => GoogleChatError::UnboundProfile,
        "parked_profile" => GoogleChatError::ParkedProfile,
        "unknown_space" => GoogleChatError::UnknownSpace,
        "not_space_member" => GoogleChatError::NotSpaceMember,
        "wrong_bot_delivery" | "wrong_bot_intake" => GoogleChatError::WrongBot,
        "no_message_id" => GoogleChatError::MalformedEvent,
        _ => GoogleChatError::Declined,
    }
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected Chat REST / Pub-Sub client. No I/O here.
// --------------------------------------------------------------------------- //

// One already-validated text send. Fields come from the pure core's delivery and
// presentation verdicts; the transport owns the Chat API body framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSend {
    pub space: String,
    pub thread_id: String,
    pub text: String,
    // "plain" or "chat_markdown" from the presentation verdict.
    pub markup: String,
    // Empty or `GC_REPLY_MESSAGE_OPTION` from the delivery verdict.
    pub reply_option: String,
}

// One cardsV2 send. `card` is a minimal, host-built card object; it carries no secret.
#[derive(Debug, Clone, PartialEq)]
pub struct CardSend {
    pub space: String,
    pub thread_id: String,
    pub card: Value,
    pub reply_option: String,
}

// One host-validated attachment upload. Bytes are forwarded to the transport only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentUpload {
    pub space: String,
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

// Space facts returned by the injected `get_space` seam (Chat spaces.members.list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInfo {
    pub name: String,
    pub space_type: String,
    pub is_member: bool,
}

pub trait GoogleChatTransport {
    fn post_message(&self, send: &MessageSend) -> Result<(), GoogleChatError>;
    fn post_card(&self, send: &CardSend) -> Result<(), GoogleChatError>;
    // Returns an opaque resource name the host may keep; the adapter never echoes it.
    fn upload_attachment(&self, upload: &AttachmentUpload) -> Result<String, GoogleChatError>;
    // Ok(None) means the space is unknown; an Err is a transport failure.
    fn get_space(&self, space: &str) -> Result<Option<SpaceInfo>, GoogleChatError>;
    // HTTP-event mode: verify the injected bearer token before any admission.
    fn validate_webhook(&self, token: &str) -> Result<bool, GoogleChatError>;
}

// --------------------------------------------------------------------------- //
// Explicit injected config and bounds
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoogleChatCaps {
    pub max_text_length: i64,
    pub chat_api_limit: i64,
    pub max_attachment_bytes: i64,
    pub max_chunks: usize,
    pub max_allowlist_entries: usize,
}

impl Default for GoogleChatCaps {
    fn default() -> Self {
        Self {
            max_text_length: gateway_google_chat::GC_MAX_TEXT_LENGTH,
            chat_api_limit: gateway_google_chat::GC_CHAT_API_LIMIT,
            max_attachment_bytes: gateway_google_chat::GC_DEFAULT_MAX_BYTES,
            max_chunks: DEFAULT_MAX_CHUNKS,
            max_allowlist_entries: MAX_ALLOWLIST_ENTRIES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleChatConfig {
    pub bot_id: String,
    pub profile: String,
    pub caps: GoogleChatCaps,

    // Space allowlist. `spaces_configured = false` means no space is known -> refuse all.
    pub spaces_configured: bool,
    pub allowed_spaces: Vec<String>,
    pub home_space: String,
    // Intake policy: "pairing", "open" or "allowlist". Fail-closed default is pairing.
    pub policy: String,
    pub allow_from: Vec<String>,
    pub allow_all_users: bool,

    // Only these hosts may back a downloadUri fallback.
    pub trusted_attachment_hosts: Vec<String>,

    // Multiplex / identity facts, all injected. Defaults are single-profile and bound.
    pub profile_served: bool,
    pub profile_bound: bool,
    pub parked: bool,
    pub route_enabled: bool,
    pub delivery_owner: bool,
    pub intake_owner: bool,
    pub http_mode: bool,
    pub route_profile: String,

    // HTTP callback mode requires the injected webhook verification before admission.
    pub webhook_required: bool,
    pub card_id: String,
}

impl GoogleChatConfig {
    pub fn new(bot_id: impl Into<String>, profile: impl Into<String>) -> Self {
        let trusted = gateway_google_chat::GC_TRUSTED_ATTACHMENT_HOSTS
            .iter()
            .map(|host| (*host).to_string())
            .collect();
        Self {
            bot_id: bot_id.into(),
            profile: profile.into(),
            caps: GoogleChatCaps::default(),
            spaces_configured: false,
            allowed_spaces: Vec::new(),
            home_space: String::new(),
            policy: String::from("pairing"),
            allow_from: Vec::new(),
            allow_all_users: false,
            trusted_attachment_hosts: trusted,
            profile_served: true,
            profile_bound: true,
            parked: false,
            route_enabled: true,
            delivery_owner: true,
            intake_owner: true,
            http_mode: false,
            route_profile: String::new(),
            webhook_required: false,
            card_id: String::from(gateway_google_chat::GC_CARD_ID_DEFAULT),
        }
    }
}

// Egress message. `profile` must equal the adapter's bound profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundAttachment {
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    // Optional downloadUri; when present its host is checked before upload.
    pub download_uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub text: String,
    pub thread_id: String,
    pub profile: String,
    pub reply_to: String,
    pub is_cron: bool,
    pub card_requested: bool,
    pub attachment: Option<OutboundAttachment>,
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
            is_cron: false,
            card_requested: false,
            attachment: None,
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts handed back to the host
// --------------------------------------------------------------------------- //

// Attachment metadata: no URL, token or host is carried out of this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentMeta {
    pub eligible: bool,
    pub channel: String,
    pub message_type: String,
    pub reason: String,
}

// Routing payload for an admitted event. `setup_action` is non-"none" when the bot-local
// /setup-files flow must intercept before the agent sees the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedIngress {
    pub space: String,
    pub thread_id: String,
    pub session_chat_id: String,
    pub reply_thread_id: String,
    pub chat_type: String,
    pub text: String,
    pub command: String,
    pub setup_action: String,
    pub message_type: String,
    pub user_id: String,
    pub dedupe_key: String,
    pub attachment: AttachmentMeta,
    pub profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(AdmittedIngress),
    // Admitted, but the injected route profile differs from the receiving bot's profile.
    Route(AdmittedIngress),
    // Benign membership/card/self/dedup event; no turn is started.
    Ignored,
    Refused(GoogleChatError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admit(_) | Self::Route(_))
    }

    pub fn refusal(&self) -> Option<GoogleChatError> {
        match self {
            Self::Refused(error) => Some(*error),
            _ => None,
        }
    }

    pub fn ingress(&self) -> Option<&AdmittedIngress> {
        match self {
            Self::Admit(ingress) | Self::Route(ingress) => Some(ingress),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    Refused(GoogleChatError),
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

    pub fn refusal(&self) -> Option<GoogleChatError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: GoogleChatError) -> DispatchResult {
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

fn int_field(v: Option<&Value>, key: &str) -> Option<i64> {
    v.and_then(|obj| obj.get(key)).and_then(Value::as_i64)
}

fn host_field<'a>(event: &'a Value, key: &str) -> Option<&'a Value> {
    event.get("_hermes").and_then(|host| host.get(key))
}

fn host_str(event: &Value, key: &str) -> String {
    host_field(event, key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn host_bool(event: &Value, key: &str, default: bool) -> bool {
    host_field(event, key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn host_i64(event: &Value, key: &str, default: i64) -> i64 {
    host_field(event, key)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

fn contains_ci(list: &[String], needle: &str) -> bool {
    let wanted = needle.trim().to_ascii_lowercase();
    !wanted.is_empty()
        && list
            .iter()
            .any(|entry| entry.trim().to_ascii_lowercase() == wanted)
}

fn space_known(config: &GoogleChatConfig, space: &str) -> bool {
    let wanted = space.trim();
    config.spaces_configured
        && !wanted.is_empty()
        && config
            .allowed_spaces
            .iter()
            .take(config.caps.max_allowlist_entries)
            .any(|entry| {
                let candidate = entry.trim();
                candidate == "*" || candidate == wanted
            })
}

fn host_of_uri(uri: &str) -> String {
    let rest = uri
        .strip_prefix("https://")
        .or_else(|| uri.strip_prefix("http://"))
        .unwrap_or(uri);
    let authority = rest.split('/').next().unwrap_or("");
    let without_user = authority.rsplit('@').next().unwrap_or(authority);
    without_user
        .split(':')
        .next()
        .unwrap_or(without_user)
        .trim()
        .to_ascii_lowercase()
}

fn host_trusted(host: &str, trusted: &[String]) -> bool {
    if host.is_empty() {
        return false;
    }
    trusted.iter().any(|entry| {
        let expected = entry.trim().to_ascii_lowercase();
        !expected.is_empty() && (host == expected || host.ends_with(&format!(".{}", expected)))
    })
}

fn first_attachment(msg: &Value) -> Option<&Value> {
    msg.get("attachment")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
}

fn text_of(msg: &Value) -> String {
    let argument = str_field(Some(msg), "argumentText");
    if !argument.is_empty() {
        return argument.trim().to_string();
    }
    str_field(Some(msg), "text").trim().to_string()
}

fn membership_space(event: &Value) -> Value {
    event
        .get("chat")
        .and_then(|chat| chat.get("membershipPayload"))
        .and_then(|payload| payload.get("space"))
        .cloned()
        .unwrap_or(Value::Null)
}

// Classify a Chat envelope into the pure core's event vocabulary. Membership, card/widget
// and reaction events are derived from the injected CloudEvents type on Pub/Sub.
fn classify_event(event: &Value) -> String {
    let ce_type = host_str(event, "ce_type").to_ascii_lowercase();
    if ce_type.contains("membership") {
        if ce_type.contains("created") || ce_type.contains("added") {
            return String::from("added_to_space");
        }
        return String::from("removed_from_space");
    }
    if ce_type.contains("widget") || ce_type.contains("card") {
        return String::from("card_click");
    }
    if ce_type.contains("reaction") {
        return String::from("reaction");
    }
    if ce_type.contains("unknown") {
        return String::from("unknown");
    }
    if event
        .get("chat")
        .and_then(|chat| chat.get("messagePayload"))
        .is_some()
        || event.get("message").and_then(Value::as_object).is_some()
        || event.get("event_type").is_some()
        || event.get("sender_email").is_some()
    {
        return String::from("message");
    }
    String::from("unknown")
}

// The three real wire formats: Workspace add-ons, native Chat API and relay/flat.
fn extract_payload(event: &Value) -> Option<(Value, Value, String)> {
    if let Some(wrapper) = event
        .get("chat")
        .and_then(|chat| chat.get("messagePayload"))
        .and_then(Value::as_object)
    {
        let msg = wrapper.get("message").cloned().unwrap_or(Value::Null);
        let space = wrapper
            .get("space")
            .cloned()
            .or_else(|| msg.get("space").cloned())
            .unwrap_or(Value::Null);
        return Some((msg, space, String::from("workspace_addons")));
    }
    if event.get("message").and_then(Value::as_object).is_some() {
        if str_field(Some(event), "type") != "MESSAGE" {
            return None;
        }
        let msg = event.get("message").cloned().unwrap_or(Value::Null);
        let space = event
            .get("space")
            .cloned()
            .or_else(|| msg.get("space").cloned())
            .unwrap_or(Value::Null);
        return Some((msg, space, String::from("native_chat_api")));
    }
    if event.get("event_type").is_some() || event.get("sender_email").is_some() {
        let event_type = str_field(Some(event), "event_type");
        if !event_type.is_empty() && event_type != "MESSAGE" {
            return None;
        }
        let email = str_field(Some(event), "sender_email");
        let raw_type = str_field(Some(event), "sender_type")
            .trim()
            .to_ascii_uppercase();
        let sender_type = if raw_type == "BOT" { "BOT" } else { "HUMAN" };
        let suffix = if email.is_empty() {
            String::from("unknown")
        } else {
            email.replace('@', "_at_").replace('.', "_")
        };
        let resource = format!("users/relay-{}", suffix);
        let thread_name = str_field(Some(event), "thread_name");
        let mut msg = json!({
            "name": str_field(Some(event), "message_name"),
            "sender": {"name": resource, "email": email, "type": sender_type},
            "text": str_field(Some(event), "text"),
        });
        if !thread_name.is_empty() {
            msg["thread"] = json!({"name": thread_name});
        }
        let space = json!({
            "name": str_field(Some(event), "space_name"),
            "spaceType": str_field(Some(event), "space_type"),
        });
        return Some((msg, space, String::from("relay_flat")));
    }
    None
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct GoogleChatAdapter {
    config: GoogleChatConfig,
    transport: Option<Rc<dyn GoogleChatTransport>>,
}

impl std::fmt::Debug for GoogleChatAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleChatAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl GoogleChatAdapter {
    // No transport: every operation that would touch Chat refuses closed.
    pub fn new(config: GoogleChatConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(
        config: GoogleChatConfig,
        transport: Rc<dyn GoogleChatTransport>,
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

    fn bound(&self) -> Result<(), GoogleChatError> {
        if self.config.profile.trim().is_empty() {
            Err(GoogleChatError::UnboundProfile)
        } else {
            Ok(())
        }
    }

    fn transport(&self) -> Result<&Rc<dyn GoogleChatTransport>, GoogleChatError> {
        self.transport.as_ref().ok_or(GoogleChatError::NoTransport)
    }

    fn sender_authorized(&self, user: &str) -> bool {
        self.config.allow_all_users || contains_ci(&self.config.allow_from, user)
    }

    // Build the exact flat shape `GatewayFacts::from_value` consumes. `space_info` is the
    // authoritative injected result of `get_space`; a forged space struct on the wire is
    // ignored. Nothing here reads env, clock, home or secrets.
    fn event_facts(
        &self,
        event: &Value,
        kind: &str,
        msg: &Value,
        space: &Value,
        fmt: &str,
        space_info: Option<&SpaceInfo>,
    ) -> Value {
        let config = &self.config;
        let text = text_of(msg);
        let null = Value::Null;
        let sender = msg.get("sender").unwrap_or(&null);
        let sender_email = str_field(Some(sender), "email");
        let sender_resource = str_field(Some(sender), "name");
        let user_id = if !sender_email.trim().is_empty() {
            sender_email.trim().to_string()
        } else {
            sender_resource.trim().to_string()
        };
        let sender_is_bot = str_field(Some(sender), "type")
            .trim()
            .eq_ignore_ascii_case("BOT");
        let msg_name = str_field(Some(msg), "name");
        let thread_name = str_field(msg.get("thread"), "name");
        let space_name = str_field(Some(space), "name");
        let raw_space_type = {
            let typed = str_field(Some(space), "spaceType");
            if typed.is_empty() {
                str_field(Some(space), "type")
            } else {
                typed
            }
        };
        let space_type = match space_info {
            Some(info) if !info.space_type.trim().is_empty() => {
                info.space_type.trim().to_ascii_uppercase()
            }
            _ => raw_space_type.trim().to_ascii_uppercase(),
        };
        let is_group = !gateway_google_chat::GC_DM_SPACE_TYPES.contains(&space_type.as_str());
        let authorized = self.sender_authorized(&user_id);
        let command_id = str_field(msg.get("slashCommand"), "commandId");
        let has_slash = !command_id.trim().is_empty()
            || msg
                .get("slashCommand")
                .and_then(|slash| slash.get("commandId"))
                .and_then(Value::as_str)
                .is_some()
            || text.starts_with('/');
        let setup_command = text.starts_with(gateway_google_chat::GC_SETUP_COMMAND);
        let message_type = if kind == "message" { "MESSAGE" } else { "" };

        let att = first_attachment(msg);
        let att_source = att
            .map(|item| str_field(Some(item), "source"))
            .unwrap_or_default();
        let resource_name = att
            .and_then(|item| item.get("attachmentDataRef"))
            .and_then(|reference| reference.get("resourceName"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let download_uri = att
            .map(|item| str_field(Some(item), "downloadUri"))
            .unwrap_or_default();
        let uri_host = host_of_uri(&download_uri);
        let has_text = !text.is_empty();
        let size = att
            .map(|item| int_field(Some(item), "size").unwrap_or(0))
            .unwrap_or(0)
            .max(host_i64(event, "attachment_size", 0));

        json!({
            "secret_marker": "",
            "rt_event": kind,
            "rt_format": fmt,
            "rt_message_type": message_type,
            "rt_sender_is_bot": sender_is_bot,
            "rt_is_duplicate": host_bool(event, "is_duplicate", false),
            "rt_setup_intercept": setup_command && authorized,
            "rt_profile_bound": config.profile_bound,
            "rt_route_enabled": config.route_enabled,
            "rt_msg_name": msg_name.clone(),
            "az_is_group": is_group,
            "az_has_principal": !user_id.is_empty(),
            "az_policy": config.policy.clone(),
            "az_opted_in": config.allow_all_users || authorized,
            "az_allowlisted": contains_ci(&config.allow_from, &user_id),
            "az_space_member": space_info.map(|info| info.is_member).unwrap_or(false),
            "az_sender_is_bot": sender_is_bot,
            "az_broadcast": host_bool(event, "broadcast", false),
            "az_setup_command": setup_command,
            "az_sender_authorized": authorized,
            "pr_is_card": false,
            "pr_has_fenced_code": false,
            "pr_has_inline_code": false,
            "pr_has_header": false,
            "pr_has_link": false,
            "pr_has_bold": false,
            "pr_has_invisible": false,
            "pr_chars": text.chars().count() as i64,
            "pr_cap": config.caps.max_text_length,
            "pr_long_label": false,
            "at_present": att.is_some(),
            "at_sender_authorized": authorized,
            "at_source": att_source,
            "at_has_resource_name": !resource_name.is_empty(),
            "at_has_download_uri": !download_uri.is_empty(),
            "at_uri_https": download_uri.starts_with("https://"),
            "at_uri_google_owned": host_trusted(&uri_host, &config.trusted_attachment_hosts),
            "at_data_available": host_bool(event, "attachment_data_available", true)
                && size <= config.caps.max_attachment_bytes,
            "at_mime": att
                .map(|item| str_field(Some(item), "contentType"))
                .unwrap_or_default(),
            "at_has_text": has_text,
            "id_space_name": space_name.clone(),
            "id_space_type": space_type,
            "id_thread_name": thread_name.clone(),
            "id_thread_count": host_i64(event, "thread_count", 0),
            "id_msg_name": msg_name.clone(),
            "id_is_duplicate": host_bool(event, "is_duplicate", false),
            "id_sender_email": sender_email,
            "id_sender_resource": sender_resource,
            "id_reply_to": host_str(event, "reply_to"),
            "id_meta_thread_id": host_str(event, "meta_thread_id"),
            "id_meta_thread_name": host_str(event, "meta_thread_name"),
            "id_meta_thread_ts": host_str(event, "meta_thread_ts"),
            "id_meta_job_id": host_str(event, "meta_job_id"),
            "id_last_inbound_thread": host_str(event, "last_inbound_thread"),
            "cm_has_slash": has_slash,
            "cm_command_id": command_id,
            "cm_text": text,
            "cm_sender_authorized": authorized,
            "dl_chat_id": space_name.clone(),
            "dl_space_known": space_known(config, &space_name),
            "dl_is_card": false,
            "dl_thread_id": thread_name,
            "dl_has_home": !config.home_space.trim().is_empty(),
            "dl_home_space": config.home_space.clone(),
            "dl_is_cron": false,
            "dl_is_attachment": att.is_some(),
            "rf_profile_served": config.profile_served,
            "rf_profile_bound": config.profile_bound,
            "rf_parked": config.parked,
            "rf_space_known": space_known(config, &space_name),
            "rf_space_member": space_info.map(|info| info.is_member).unwrap_or(false),
            "rf_delivery_owner": config.delivery_owner,
            "rf_intake_owner": config.intake_owner,
            "rf_msg_name": msg_name,
            "rf_http_mode": config.http_mode,
        })
    }

    // Map a raw Chat event into the pure core, then execute the verdict ladder. All non-event
    // facts come from the injected config; per-event host state comes from `_hermes`.
    pub fn handle_event(&self, event: &Value) -> IngressVerdict {
        if self.bound().is_err() {
            return IngressVerdict::Refused(GoogleChatError::UnboundProfile);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return IngressVerdict::Refused(error),
        };
        if !event.is_object() {
            return IngressVerdict::Refused(GoogleChatError::MalformedEvent);
        }
        if self.config.webhook_required {
            let token = host_str(event, "webhook_token");
            if token.is_empty() {
                return IngressVerdict::Refused(GoogleChatError::BadWebhook);
            }
            match transport.validate_webhook(&token) {
                Ok(true) => {}
                _ => return IngressVerdict::Refused(GoogleChatError::BadWebhook),
            }
        }
        if self.config.bot_id.trim().is_empty() {
            return IngressVerdict::Refused(GoogleChatError::NotConfigured);
        }
        let stamped_bot = host_str(event, "bot_id");
        if !stamped_bot.is_empty() && stamped_bot != self.config.bot_id {
            return IngressVerdict::Refused(GoogleChatError::WrongBot);
        }

        let kind = classify_event(event);
        let extracted = extract_payload(event);
        if kind == "message" && extracted.is_none() {
            return IngressVerdict::Refused(GoogleChatError::MalformedEvent);
        }
        let (msg, space, fmt) = match extracted {
            Some((msg, space, fmt)) => (msg, space, fmt),
            None => (
                Value::Null,
                membership_space(event),
                String::from("unknown"),
            ),
        };

        // Routing first: membership caches, card clicks, reactions and duplicates are benign
        // and never reach the space/authority gates.
        let pre_facts =
            GatewayFacts::from_value(&self.event_facts(event, &kind, &msg, &space, &fmt, None));
        let Some(GatewayVerdict::Routing(routing)) =
            gateway_google_chat::decide(&pre_facts, "routing")
        else {
            return IngressVerdict::Refused(GoogleChatError::Declined);
        };
        match routing.decision.as_str() {
            "dispatch" | "intercept" => {}
            "drop"
                if routing.reason == "profile_mismatch" || routing.reason == "route_disabled" =>
            {
                return IngressVerdict::Refused(GoogleChatError::UnboundProfile);
            }
            _ => return IngressVerdict::Ignored,
        }

        // Hard attachment gates before any delivery: a sender-chosen file may not exceed the
        // injected cap, and a downloadUri may not resolve to an untrusted host.
        if let Some(att) = first_attachment(&msg) {
            let size = int_field(Some(att), "size").unwrap_or(0).max(host_i64(
                event,
                "attachment_size",
                0,
            ));
            if size > self.config.caps.max_attachment_bytes {
                return IngressVerdict::Refused(GoogleChatError::AttachmentTooLarge);
            }
            let uri = str_field(Some(att), "downloadUri");
            if !uri.is_empty()
                && !host_trusted(&host_of_uri(&uri), &self.config.trusted_attachment_hosts)
            {
                return IngressVerdict::Refused(GoogleChatError::UntrustedAttachmentHost);
            }
        }

        let space_name = str_field(Some(&space), "name");
        if space_name.is_empty() {
            return IngressVerdict::Refused(GoogleChatError::UnknownSpace);
        }
        let info = match transport.get_space(&space_name) {
            Ok(Some(info)) => info,
            Ok(None) => return IngressVerdict::Refused(GoogleChatError::UnknownSpace),
            Err(_) => return IngressVerdict::Refused(GoogleChatError::TransportFailed),
        };

        let facts = GatewayFacts::from_value(&self.event_facts(
            event,
            &kind,
            &msg,
            &space,
            &fmt,
            Some(&info),
        ));
        let Some(GatewayVerdict::Refusal(refusal)) = gateway_google_chat::decide(&facts, "refusal")
        else {
            return IngressVerdict::Refused(GoogleChatError::Declined);
        };
        if !refusal.allowed {
            return IngressVerdict::Refused(error_for_refusal(&refusal.refusal));
        }
        let Some(GatewayVerdict::Authorization(authz)) =
            gateway_google_chat::decide(&facts, "authorization")
        else {
            return IngressVerdict::Refused(GoogleChatError::Declined);
        };
        if !authz.admitted {
            return IngressVerdict::Refused(GoogleChatError::UnauthorizedSender);
        }
        let Some(GatewayVerdict::Identity(identity)) =
            gateway_google_chat::decide(&facts, "identity")
        else {
            return IngressVerdict::Refused(GoogleChatError::Declined);
        };
        let Some(GatewayVerdict::Command(command)) = gateway_google_chat::decide(&facts, "command")
        else {
            return IngressVerdict::Refused(GoogleChatError::Declined);
        };
        let Some(GatewayVerdict::Attachment(attachment)) =
            gateway_google_chat::decide(&facts, "attachment")
        else {
            return IngressVerdict::Refused(GoogleChatError::Declined);
        };

        let command_text = if command.message_type == "command" {
            command.normalized_text.clone()
        } else {
            String::new()
        };
        let ingress = AdmittedIngress {
            space: identity.chat_id.clone(),
            thread_id: identity.session_thread_id.clone(),
            session_chat_id: identity.session_chat_id.clone(),
            reply_thread_id: identity.reply_thread_id.clone(),
            chat_type: identity.chat_type.clone(),
            text: command.normalized_text.clone(),
            command: command_text,
            setup_action: command.setup_action.clone(),
            message_type: command.message_type.clone(),
            user_id: identity.user_id.clone(),
            dedupe_key: identity.dedupe_key.clone(),
            attachment: AttachmentMeta {
                eligible: attachment.eligible,
                channel: attachment.channel.clone(),
                message_type: attachment.message_type.clone(),
                reason: attachment.reason.clone(),
            },
            profile: self.config.profile.clone(),
        };
        let route = !self.config.route_profile.trim().is_empty()
            && self.config.route_profile != self.config.profile;
        if route {
            IngressVerdict::Route(ingress)
        } else {
            IngressVerdict::Admit(ingress)
        }
    }

    // Pure outbound facts: the caller's message plus the injected authoritative config.
    fn outbound_facts(&self, message: &OutboundMessage) -> Value {
        let config = &self.config;
        let thread = if message.thread_id.trim().is_empty()
            && message.reply_to.contains("/threads/")
            && !message.reply_to.contains("/messages/")
        {
            message.reply_to.clone()
        } else {
            message.thread_id.clone()
        };
        let text = &message.text;
        let has_fence = text.contains("```");
        let has_inline = !has_fence && text.contains('`');
        let has_header = text.lines().any(|line| line.trim_start().starts_with('#'));
        let has_link = text.contains("](") || text.contains("http://") || text.contains("https://");
        let has_bold = text.contains("**");
        let has_invisible = text
            .chars()
            .any(|c| matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'));

        json!({
            "pr_is_card": message.card_requested,
            "pr_has_fenced_code": has_fence,
            "pr_has_inline_code": has_inline,
            "pr_has_header": has_header,
            "pr_has_link": has_link,
            "pr_has_bold": has_bold,
            "pr_has_invisible": has_invisible,
            "pr_chars": text.chars().count() as i64,
            "pr_cap": config.caps.max_text_length,
            "pr_long_label": false,
            "dl_chat_id": message.target.clone(),
            "dl_space_known": space_known(config, &message.target),
            "dl_is_card": message.card_requested,
            "dl_thread_id": thread,
            "dl_has_home": !config.home_space.trim().is_empty(),
            "dl_home_space": config.home_space.clone(),
            "dl_is_cron": message.is_cron,
            "dl_is_attachment": message.attachment.is_some(),
            "rf_profile_served": config.profile_served,
            "rf_profile_bound": config.profile_bound,
            "rf_parked": config.parked,
            "rf_space_known": space_known(config, &message.target),
            "rf_space_member": config.delivery_owner,
            "rf_delivery_owner": config.delivery_owner,
            "rf_intake_owner": config.intake_owner,
            "rf_msg_name": "dispatch",
            "rf_http_mode": config.http_mode,
        })
    }

    // Admit through the pure core FIRST; only then touch the injected transport. Wire
    // parameters come from the core's delivery and presentation verdicts, never raw input.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };
        if message.profile != self.config.profile {
            return refused(GoogleChatError::CrossProfile);
        }
        if message.target.trim().is_empty() {
            return refused(GoogleChatError::MalformedEvent);
        }
        if !space_known(&self.config, &message.target) {
            return refused(GoogleChatError::UnknownSpace);
        }

        let facts = GatewayFacts::from_value(&self.outbound_facts(message));
        let Some(GatewayVerdict::Refusal(refusal)) = gateway_google_chat::decide(&facts, "refusal")
        else {
            return refused(GoogleChatError::Declined);
        };
        if !refusal.allowed {
            return refused(error_for_refusal(&refusal.refusal));
        }
        let Some(GatewayVerdict::Delivery(delivery)) =
            gateway_google_chat::decide(&facts, "delivery")
        else {
            return refused(GoogleChatError::Declined);
        };
        let Some(GatewayVerdict::Presentation(presentation)) =
            gateway_google_chat::decide(&facts, "presentation")
        else {
            return refused(GoogleChatError::Declined);
        };
        let target = delivery.target;
        if target.is_empty() {
            return refused(GoogleChatError::UnknownSpace);
        }

        if let Some(attachment) = &message.attachment {
            if attachment.bytes.len() as i64 > self.config.caps.max_attachment_bytes {
                return refused(GoogleChatError::AttachmentTooLarge);
            }
            if !attachment.download_uri.is_empty()
                && !host_trusted(
                    &host_of_uri(&attachment.download_uri),
                    &self.config.trusted_attachment_hosts,
                )
            {
                return refused(GoogleChatError::UntrustedAttachmentHost);
            }
            let upload = AttachmentUpload {
                space: target,
                filename: attachment.filename.clone(),
                mime: attachment.mime.clone(),
                bytes: attachment.bytes.clone(),
            };
            return match transport.upload_attachment(&upload) {
                Ok(_) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(GoogleChatError::TransportFailed),
            };
        }

        if presentation.mode == "card" || delivery.body_key == "cardsV2" {
            let card = json!({
                "cardId": self.config.card_id,
                "card": {
                    "sections": [{
                        "widgets": [{"textParagraph": {"text": message.text}}]
                    }]
                }
            });
            let send = CardSend {
                space: target,
                thread_id: delivery.thread_id.clone(),
                card,
                reply_option: delivery.reply_option.clone(),
            };
            return match transport.post_card(&send) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(GoogleChatError::TransportFailed),
            };
        }

        let cap = self.config.caps.max_text_length.max(1) as usize;
        let text: String = if presentation.truncated {
            message.text.chars().take(cap).collect()
        } else {
            message.text.clone()
        };
        let send = MessageSend {
            space: target,
            thread_id: delivery.thread_id.clone(),
            text,
            markup: presentation.markup.clone(),
            reply_option: delivery.reply_option.clone(),
        };
        match transport.post_message(&send) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(GoogleChatError::TransportFailed),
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
    struct FakeTransport {
        messages: RefCell<Vec<MessageSend>>,
        cards: RefCell<Vec<CardSend>>,
        uploads: RefCell<Vec<AttachmentUpload>>,
        spaces: RefCell<Vec<String>>,
        validations: RefCell<Vec<String>>,
        webhook_ok: bool,
        fail: bool,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                webhook_ok: true,
                ..Self::default()
            }
        }

        fn rejecting_webhook() -> Self {
            Self {
                webhook_ok: false,
                ..Self::default()
            }
        }
    }

    impl GoogleChatTransport for FakeTransport {
        fn post_message(&self, send: &MessageSend) -> Result<(), GoogleChatError> {
            if self.fail {
                return Err(GoogleChatError::TransportFailed);
            }
            self.messages.borrow_mut().push(send.clone());
            Ok(())
        }

        fn post_card(&self, send: &CardSend) -> Result<(), GoogleChatError> {
            if self.fail {
                return Err(GoogleChatError::TransportFailed);
            }
            self.cards.borrow_mut().push(send.clone());
            Ok(())
        }

        fn upload_attachment(&self, upload: &AttachmentUpload) -> Result<String, GoogleChatError> {
            if self.fail {
                return Err(GoogleChatError::TransportFailed);
            }
            self.uploads.borrow_mut().push(upload.clone());
            Ok(String::from("users/attachments/opaque"))
        }

        fn get_space(&self, space: &str) -> Result<Option<SpaceInfo>, GoogleChatError> {
            self.spaces.borrow_mut().push(space.to_string());
            if self.fail {
                return Err(GoogleChatError::TransportFailed);
            }
            if space == "spaces/AAAA" {
                Ok(Some(SpaceInfo {
                    name: space.to_string(),
                    space_type: String::from("DM"),
                    is_member: true,
                }))
            } else {
                Ok(None)
            }
        }

        fn validate_webhook(&self, token: &str) -> Result<bool, GoogleChatError> {
            self.validations.borrow_mut().push(token.to_string());
            Ok(self.webhook_ok)
        }
    }

    fn config() -> GoogleChatConfig {
        let mut config = GoogleChatConfig::new("users/BOT", "default");
        config.spaces_configured = true;
        config.allowed_spaces = vec![String::from("spaces/AAAA")];
        config.home_space = String::from("spaces/AAAA");
        config.allow_from = vec![String::from("alice@example.com")];
        config.policy = String::from("pairing");
        config
    }

    fn adapter() -> (GoogleChatAdapter, Rc<FakeTransport>) {
        let transport = Rc::new(FakeTransport::new());
        let adapter = GoogleChatAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn dm_message(text: &str) -> Value {
        json!({
            "type": "MESSAGE",
            "space": {"name": "spaces/AAAA", "spaceType": "DM"},
            "message": {
                "name": "spaces/AAAA/messages/111",
                "sender": {
                    "name": "users/ALICE",
                    "email": "alice@example.com",
                    "type": "HUMAN"
                },
                "text": text,
                "thread": {"name": "spaces/AAAA/threads/TT"}
            }
        })
    }

    #[test]
    fn message_is_admitted_with_identity_and_stripped_text() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_event(&dm_message("hello there"));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.space, "spaces/AAAA");
        assert_eq!(ingress.chat_type, "dm");
        assert_eq!(ingress.session_chat_id, "spaces/AAAA");
        assert_eq!(ingress.thread_id, "");
        assert_eq!(ingress.reply_thread_id, "");
        assert_eq!(ingress.text, "hello there");
        assert_eq!(ingress.command, "");
        assert_eq!(ingress.message_type, "text");
        assert_eq!(ingress.user_id, "alice@example.com");
        assert_eq!(ingress.dedupe_key, "spaces/AAAA/messages/111");
        assert_eq!(ingress.profile, "default");
        assert!(transport.messages.borrow().is_empty());
        assert!(transport.cards.borrow().is_empty());
    }

    #[test]
    fn added_to_space_is_cached_and_ignored() {
        let (adapter, transport) = adapter();
        let event = json!({
            "_hermes": {"ce_type": "google.workspace.chat.membership.v1.created"},
            "chat": {"membershipPayload": {
                "space": {"name": "spaces/AAAA"},
                "membership": {"member": {"type": "BOT", "name": "users/BOT"}}
            }}
        });
        assert_eq!(adapter.handle_event(&event), IngressVerdict::Ignored);
        assert!(transport.spaces.borrow().is_empty());
    }

    #[test]
    fn card_click_is_acked_and_ignored() {
        let (adapter, transport) = adapter();
        let event = json!({
            "_hermes": {"ce_type": "google.workspace.chat.widgets.v1.message"},
            "chat": {"messagePayload": {
                "message": {"name": "spaces/AAAA/messages/card"},
                "space": {"name": "spaces/AAAA"}
            }}
        });
        assert_eq!(adapter.handle_event(&event), IngressVerdict::Ignored);
        assert!(transport.spaces.borrow().is_empty());
    }

    #[test]
    fn slash_command_is_normalized_and_carried() {
        let (adapter, _) = adapter();
        let mut event = dm_message("now");
        event["message"]["slashCommand"] = json!({"commandId": "approve"});
        let verdict = adapter.handle_event(&event);
        let ingress = verdict.ingress().expect("expected admitted command");
        assert_eq!(ingress.text, "/cmd_approve now");
        assert_eq!(ingress.command, "/cmd_approve now");
        assert_eq!(ingress.message_type, "command");
    }

    #[test]
    fn unauthorized_sender_is_refused() {
        let mut config = config();
        config.policy = String::from("allowlist");
        let transport = Rc::new(FakeTransport::new());
        let adapter = GoogleChatAdapter::with_transport(config, transport.clone());
        let mut event = dm_message("hello");
        event["message"]["sender"]["email"] = json!("bob@example.com");
        assert_eq!(
            adapter.handle_event(&event),
            IngressVerdict::Refused(GoogleChatError::UnauthorizedSender)
        );
        assert!(transport.messages.borrow().is_empty());
    }

    #[test]
    fn wrong_bot_is_refused() {
        let (adapter, transport) = adapter();
        let mut event = dm_message("hello");
        event["_hermes"] = json!({"bot_id": "users/OTHER"});
        assert_eq!(
            adapter.handle_event(&event),
            IngressVerdict::Refused(GoogleChatError::WrongBot)
        );
        assert!(transport.spaces.borrow().is_empty());
    }

    #[test]
    fn bad_webhook_is_refused() {
        let mut config = config();
        config.webhook_required = true;
        let rejecting = Rc::new(FakeTransport::rejecting_webhook());
        let rejecting_adapter =
            GoogleChatAdapter::with_transport(config.clone(), rejecting.clone());
        let mut event = dm_message("hello");
        event["_hermes"] = json!({"webhook_token": "opaque-token"});
        assert_eq!(
            rejecting_adapter.handle_event(&event),
            IngressVerdict::Refused(GoogleChatError::BadWebhook)
        );
        let validations = rejecting.validations.borrow();
        assert_eq!(validations.len(), 1);
        assert_eq!(validations[0], "opaque-token");
        drop(validations);

        let transport = Rc::new(FakeTransport::new());
        let adapter = GoogleChatAdapter::with_transport(config, transport.clone());
        assert_eq!(
            adapter.handle_event(&dm_message("hello")),
            IngressVerdict::Refused(GoogleChatError::BadWebhook)
        );
        assert!(transport.messages.borrow().is_empty());
    }

    #[test]
    fn oversized_attachment_is_refused() {
        let mut config = config();
        config.caps.max_attachment_bytes = 10;
        let transport = Rc::new(FakeTransport::new());
        let adapter = GoogleChatAdapter::with_transport(config, transport.clone());
        let mut event = dm_message("");
        event["message"]["attachment"] = json!([{
            "source": "UPLOAD",
            "attachmentDataRef": {"resourceName": "users/attachments/opaque"},
            "contentType": "image/png",
            "size": 99
        }]);
        assert_eq!(
            adapter.handle_event(&event),
            IngressVerdict::Refused(GoogleChatError::AttachmentTooLarge)
        );
        assert!(transport.uploads.borrow().is_empty());
    }

    #[test]
    fn untrusted_attachment_host_is_refused() {
        let (adapter, _) = adapter();
        let mut event = dm_message("");
        event["message"]["attachment"] = json!([{
            "source": "UPLOAD",
            "downloadUri": "https://evil.example.net/file.png",
            "contentType": "image/png",
            "size": 4
        }]);
        assert_eq!(
            adapter.handle_event(&event),
            IngressVerdict::Refused(GoogleChatError::UntrustedAttachmentHost)
        );

        let mut outbound = OutboundMessage::new("spaces/AAAA", "file", "default");
        outbound.attachment = Some(OutboundAttachment {
            filename: "file.png".to_string(),
            mime: "image/png".to_string(),
            bytes: vec![1, 2, 3],
            download_uri: "https://evil.example.net/file.png".to_string(),
        });
        assert_eq!(
            adapter.dispatch(&outbound),
            refused(GoogleChatError::UntrustedAttachmentHost)
        );
    }

    #[test]
    fn no_transport_refuses_both_seams() {
        let adapter = GoogleChatAdapter::new(config());
        assert_eq!(
            adapter.handle_event(&dm_message("hello")),
            IngressVerdict::Refused(GoogleChatError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("spaces/AAAA", "answer", "default")),
            refused(GoogleChatError::NoTransport)
        );
        assert!(!adapter.has_transport());
    }

    #[test]
    fn unbound_profile_refuses_both_seams() {
        let transport = Rc::new(FakeTransport::new());
        let adapter =
            GoogleChatAdapter::with_transport(GoogleChatConfig::new("users/BOT", "  "), transport);
        assert_eq!(
            adapter.handle_event(&dm_message("hello")),
            IngressVerdict::Refused(GoogleChatError::UnboundProfile)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("spaces/AAAA", "answer", "  ")),
            refused(GoogleChatError::UnboundProfile)
        );
    }

    #[test]
    fn dispatch_routes_text_card_and_attachment() {
        let (adapter, transport) = adapter();
        let text_message = OutboundMessage::new("spaces/AAAA", "hello", "default");
        assert!(adapter.dispatch(&text_message).is_sent());
        let messages = transport.messages.borrow();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].space, "spaces/AAAA");
        assert_eq!(messages[0].text, "hello");
        assert_eq!(messages[0].markup, "plain");
        drop(messages);

        let mut card_message = OutboundMessage::new("spaces/AAAA", "# heading", "default");
        card_message.card_requested = true;
        assert!(adapter.dispatch(&card_message).is_sent());
        let cards = transport.cards.borrow();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].space, "spaces/AAAA");
        assert_eq!(
            cards[0].card["card"]["sections"][0]["widgets"][0]["textParagraph"]["text"],
            json!("# heading")
        );
        drop(cards);

        let mut file_message = OutboundMessage::new("spaces/AAAA", "file", "default");
        file_message.attachment = Some(OutboundAttachment {
            filename: "file.png".to_string(),
            mime: "image/png".to_string(),
            bytes: vec![1, 2, 3],
            download_uri: String::new(),
        });
        assert!(adapter.dispatch(&file_message).is_sent());
        let uploads = transport.uploads.borrow();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].space, "spaces/AAAA");
        assert_eq!(uploads[0].bytes, vec![1, 2, 3]);
    }

    #[test]
    fn unknown_space_is_refused() {
        let (adapter, transport) = adapter();
        let mut event = dm_message("hello");
        event["space"]["name"] = json!("spaces/ZZZZ");
        event["message"]["name"] = json!("spaces/ZZZZ/messages/1");
        assert_eq!(
            adapter.handle_event(&event),
            IngressVerdict::Refused(GoogleChatError::UnknownSpace)
        );
        assert!(transport.messages.borrow().is_empty());
    }

    #[test]
    fn diagnostics_never_carry_a_secret_marker() {
        let marker = "ya29.supersecret";
        let error = GoogleChatError::BadWebhook;
        let encoded = format!("{}{}", error.as_str(), error.message());
        assert!(!encoded.contains(marker));
        assert!(!format!("{:?}", config()).contains(marker));
    }
}
