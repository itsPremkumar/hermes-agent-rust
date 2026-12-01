// Live, fail-closed SIGNAL platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the platform whose Python adapter lives at
// `plugins/platforms/signal/adapter.py`. It is a shell, not a client:
//
// - Every decision is delegated to the byte-verified pure core in `gateway_signal.rs`
//   (`SignalFacts` + `gateway_signal::decide`, 98 fixtures). This module adds no decision
//   rule of its own: it maps a signal-cli JSON envelope into the exact fact shape the
//   core consumes (through `facts_from_value`, the local `from_value` seam), executes
//   the composed verdict, and carries the verdict's fields back to the host.
// - The impure edge is exactly ONE seam: `SignalTransport`. The adapter only ever calls
//   `send_message` / `send_typing` / `send_reaction` / `upload_attachment` / `resolve_group`
//   on a transport the host injected at construction. There is no default client, no HTTP,
//   no socket, no clock and no fake success: with no transport, every operation refuses
//   closed.
// - All config is injected through `SignalConfig` / `SignalCaps` (bot number + uuid, group
//   and DM allowlists, bound profile, reach caps, max attachment bytes, batch size). Nothing
//   here derives a home, reads an env var, reads a clock, resolves a profile from process
//   globals, or opens a file. The host binds the owning profile scope before constructing
//   the adapter.
// - Per-event host state not present in a signal-cli envelope (dedupe chat ref / seen keys,
//   stamped bot id, group-lock holder, authorization hints, reaction lifecycle phase) is
//   injected under the reserved `_hermes` object. Absent state always fails closed.
//
// No emitted error or refusal carries a raw envelope, text, phone number, uuid, path,
// secret or config value: errors are a closed vocabulary of static sentences. User text
// travels only inside an admitted `SignalIngress`, which is a routing payload, not a log
// or an error. This module logs nothing.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_signal_adapter;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `SignalAdapter` with a real `SignalTransport` (signal-cli JSON-RPC client) from the
// owning profile's bound activity scope. Until then this module is inert: no branch
// constructs it, no transport implementation exists in this crate, and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_signal::{
    self, ChatKind, CommandVerdict, DedupeVerdict, EnvelopeVerdict, IdentityKind, MessageKind,
    OutboundFacts, OutboundVerdict, ScopeFacts, ScopeVerdict, SignalFacts, SignalVerdict,
};

// Upper bound on an opaque target string (E.164, uuid or `group:<id>`). Longer is malformed.
pub const MAX_TARGET_BYTES: usize = 256;
// Upper bound on an opaque attachment id / host-side upload path token.
pub const MAX_ATTACHMENT_REF_BYTES: usize = 1024;

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalError {
    NoTransport,
    UnboundProfile,
    UnservedProfile,
    NotConfigured,
    WrongBot,
    CrossProfile,
    MalformedMessage,
    UnknownGroup,
    NotExplicit,
    UnknownRecipient,
    GroupNotAllowed,
    UnauthorizedSender,
    Duplicate,
    AttachmentOversize,
    CommandDenied,
    TransportFailed,
    Refused,
}

impl SignalError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::UnservedProfile => "unserved_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::CrossProfile => "cross_profile",
            Self::MalformedMessage => "malformed_message",
            Self::UnknownGroup => "unknown_group",
            Self::NotExplicit => "not_explicit",
            Self::UnknownRecipient => "unknown_recipient",
            Self::GroupNotAllowed => "group_not_allowed",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::Duplicate => "duplicate",
            Self::AttachmentOversize => "attachment_oversize",
            Self::CommandDenied => "command_denied",
            Self::TransportFailed => "transport_failed",
            Self::Refused => "refused",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: SIGNAL transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::UnservedProfile => "refused: profile is not served",
            Self::NotConfigured => "refused: SIGNAL bot identity is not configured",
            Self::WrongBot => "refused: bot identity mismatch",
            Self::CrossProfile => "refused: cross-profile delivery refused",
            Self::MalformedMessage => "refused: SIGNAL envelope is malformed",
            Self::UnknownGroup => "refused: group is not known",
            Self::NotExplicit => "refused: send target is not explicit",
            Self::UnknownRecipient => "refused: recipient is not known",
            Self::GroupNotAllowed => "refused: group is not allowed",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::Duplicate => "refused: envelope is a duplicate",
            Self::AttachmentOversize => "refused: attachment exceeds the size cap",
            Self::CommandDenied => "refused: command is denied",
            Self::TransportFailed => "refused: SIGNAL transport rejected the operation",
            Self::Refused => "refused: SIGNAL envelope denied by policy",
        }
    }
}

impl std::fmt::Display for SignalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SignalError {}

// Map a closed outbound verdict from the pure core to a closed error variant. The mapping
// is total; a dispatch-shaped verdict degrades to `Refused`, never to caller text.
fn error_for_outbound(verdict: OutboundVerdict) -> SignalError {
    match verdict {
        OutboundVerdict::RefusedNotExplicit => SignalError::NotExplicit,
        OutboundVerdict::RefusedUnknownRecipient => SignalError::UnknownRecipient,
        OutboundVerdict::RefusedUnboundProfile => SignalError::UnboundProfile,
        OutboundVerdict::RefusedUnservedProfile => SignalError::UnservedProfile,
        OutboundVerdict::RefusedWrongBot => SignalError::WrongBot,
        OutboundVerdict::RefusedNoCredential => SignalError::NoTransport,
        OutboundVerdict::RefusedGroupNotAllowed => SignalError::GroupNotAllowed,
        _ => SignalError::Refused,
    }
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected signal-cli client. No implementation here has I/O.
// --------------------------------------------------------------------------- //

// Routing target form. The pure outbound verdict chooses which form is used; the transport
// maps it to a `groupId` or a `recipient` array entry on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetForm {
    Group,
    E164,
    ServiceId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRef {
    pub form: TargetForm,
    pub value: String,
}

impl TargetRef {
    pub fn group(value: impl Into<String>) -> Self {
        Self {
            form: TargetForm::Group,
            value: value.into(),
        }
    }

    pub fn recipient(value: impl Into<String>, service_id: bool) -> Self {
        Self {
            form: if service_id {
                TargetForm::ServiceId
            } else {
                TargetForm::E164
            },
            value: value.into(),
        }
    }

    // The `group:` convention used by the core's outbound target parser.
    pub fn ref_string(&self) -> String {
        if self.form == TargetForm::Group {
            format!("group:{}", self.value)
        } else {
            self.value.clone()
        }
    }
}

// One already-validated text send. `reply_timestamp` is a Signal quote id (0 = no quote).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalSend {
    pub target: TargetRef,
    pub text: String,
    pub reply_timestamp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalTyping {
    pub target: TargetRef,
}

// A reaction to a message (author id + Signal ms timestamp), or its removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalReaction {
    pub target: TargetRef,
    pub emoji: String,
    pub target_author: String,
    pub target_timestamp: u64,
    pub remove: bool,
}

// An opaque host path token forwarded to the transport only. It is never copied into an
// error, a verdict or a log. The returned string is the remote attachment id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentUpload {
    pub target: TargetRef,
    pub path: String,
    pub size_bytes: u64,
    pub mime: String,
}

pub trait SignalTransport {
    fn send_message(&self, send: &SignalSend) -> Result<(), SignalError>;
    fn send_typing(&self, typing: &SignalTyping) -> Result<(), SignalError>;
    fn send_reaction(&self, reaction: &SignalReaction) -> Result<(), SignalError>;
    fn upload_attachment(&self, upload: &AttachmentUpload) -> Result<String, SignalError>;
    fn resolve_group(&self, group_ref: &str) -> Result<String, SignalError>;
}

// --------------------------------------------------------------------------- //
// Explicit configuration. No env, clock, home or process-global reads anywhere.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalCaps {
    pub max_attachment_bytes: u64,
    pub max_message_length: usize,
    pub batch_size: usize,
}

impl Default for SignalCaps {
    fn default() -> Self {
        Self {
            max_attachment_bytes: gateway_signal::SIGNAL_MAX_ATTACHMENT_SIZE,
            max_message_length: gateway_signal::SIGNAL_MAX_MESSAGE_LENGTH,
            batch_size: gateway_signal::SIGNAL_MAX_ATTACHMENTS_PER_MSG,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalConfig {
    // Own account identity; compared against envelope senders, never emitted.
    pub bot_number: String,
    pub bot_uuid: String,
    // Bound profile; doubles as the transport profile in the injected scope facts.
    pub profile: String,
    pub served_profiles: Vec<String>,

    // Injected authorization facts (opaque ids; "*" grants everyone).
    pub dm_allowed: Vec<String>,
    pub group_allow_from: Vec<String>,
    pub group_allowed_users: Vec<String>,
    pub global_allowed: Vec<String>,
    pub admin_ids: Vec<String>,
    pub user_allowed_commands: Vec<String>,
    pub allow_bots_mode: String,

    // Reach + behavior caps injected by the host.
    pub caps: SignalCaps,
    pub require_mention: bool,
    pub ignore_stories: bool,
    pub ignore_attachments: bool,
    pub reactions_on: bool,
    pub allow_gateway_control: bool,
    pub command_gating_enabled: bool,

    // Multiplex scope facts, all injected. Defaults are single-profile and bound.
    pub profile_bound: bool,
    pub credential_present: bool,
    pub route_profile: String,
}

impl SignalConfig {
    pub fn new(bot_number: impl Into<String>, profile: impl Into<String>) -> Self {
        let profile = profile.into();
        let served_profiles = if profile.trim().is_empty() {
            Vec::new()
        } else {
            vec![profile.clone()]
        };
        Self {
            bot_number: bot_number.into(),
            bot_uuid: String::new(),
            profile,
            served_profiles,
            dm_allowed: Vec::new(),
            group_allow_from: Vec::new(),
            group_allowed_users: Vec::new(),
            global_allowed: Vec::new(),
            admin_ids: Vec::new(),
            user_allowed_commands: Vec::new(),
            allow_bots_mode: "none".to_string(),
            caps: SignalCaps::default(),
            require_mention: false,
            ignore_stories: true,
            ignore_attachments: false,
            reactions_on: true,
            allow_gateway_control: true,
            command_gating_enabled: false,
            profile_bound: true,
            credential_present: true,
            route_profile: String::new(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Egress message + routing payloads
// --------------------------------------------------------------------------- //

// What the host wants to emit. The host sets `Reaction` / `Typing` from the envelope
// verdict returned by `handle_message` (ReactionEyes / ReactionSuccess / ReactionFailure /
// TypingSend); the adapter never guesses an emoji or a lifecycle phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressKind {
    Message,
    Typing,
    Reaction {
        emoji: String,
        target_author: String,
        target_timestamp: u64,
        remove: bool,
    },
}

// An optional outbound attachment: the path token, size and mime are validated before the
// transport is touched and the cap is read from injected caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentSpec {
    pub path: String,
    pub size_bytes: u64,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub text: String,
    pub profile: String,
    pub kind: EgressKind,
    // Cached service id for an E.164 target; bypasses recipient lookup in the core.
    pub uuid_for_number: String,
    // Host-derived contact knowledge for a direct E.164 target. Defaults to false.
    pub recipient_known: bool,
    pub reply_timestamp: u64,
    pub observed_bot: String,
    pub attachment: Option<AttachmentSpec>,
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
            kind: EgressKind::Message,
            uuid_for_number: String::new(),
            recipient_known: false,
            reply_timestamp: 0,
            observed_bot: String::new(),
            attachment: None,
        }
    }
}

// Eligible inbound attachment metadata. The id is an opaque signal-cli attachment id; the
// host fetches bytes out of band. No path or secret is carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalAttachment {
    pub id: String,
    pub size_bytes: u64,
    pub mime: String,
}

// Routing payload for an admitted envelope. This is where the host reads chat kind, group
// id, sender, text, command, attachment metadata, reply anchor, dedupe key and profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalIngress {
    pub kind: String,
    pub chat_id: String,
    pub group_id: String,
    pub sender: String,
    pub text: String,
    pub command: String,
    pub attachments: Vec<SignalAttachment>,
    pub message_kind: String,
    pub reply_timestamp: u64,
    pub timestamp_ms: u64,
    pub dedupe_key: Option<String>,
    pub profile: String,
}

impl SignalIngress {
    // (target author, Signal ms timestamp) used to build a reaction to this message.
    pub fn reaction_target(&self) -> (String, u64) {
        (self.sender.clone(), self.timestamp_ms)
    }

    // The target to type into, derived from the admitted chat kind.
    pub fn typing_target(&self) -> TargetRef {
        if self.group_id.is_empty() {
            TargetRef::recipient(
                self.sender.clone(),
                gateway_signal::identity_kind(&self.sender) == IdentityKind::ServiceId,
            )
        } else {
            TargetRef::group(self.group_id.clone())
        }
    }

    pub fn reaction_request(&self, emoji: &str) -> SignalReaction {
        let (author, timestamp) = self.reaction_target();
        SignalReaction {
            target: self.typing_target(),
            emoji: emoji.to_string(),
            target_author: author,
            target_timestamp: timestamp,
            remove: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(SignalIngress),
    // Admitted, but the canonical identity routes the turn to a served profile other
    // than the receiving bot's bound profile.
    Route(SignalIngress),
    Ignored,
    Refused(SignalError),
}

impl IngressVerdict {
    pub fn is_admitted(self) -> bool {
        matches!(self, Self::Admit(_) | Self::Route(_))
    }

    pub fn refusal(self) -> Option<SignalError> {
        match self {
            Self::Refused(error) => Some(error),
            _ => None,
        }
    }

    pub fn ingress(self) -> Option<SignalIngress> {
        match self {
            Self::Admit(ingress) | Self::Route(ingress) => Some(ingress),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    Refused(SignalError),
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

    pub fn refusal(&self) -> Option<SignalError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: SignalError) -> DispatchResult {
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

fn num_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn u64_field(v: Option<&Value>, key: &str) -> u64 {
    num_u64(v.and_then(|obj| obj.get(key)))
}

fn as_strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn first_nonempty(values: [String; 3]) -> String {
    values
        .into_iter()
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default()
}

// Free function (not a closure) so it never borrows `sender` across the fact JSON build.
fn sender_is_own(sender: &str, value: &str) -> bool {
    !value.trim().is_empty() && sender.trim().eq_ignore_ascii_case(value.trim())
}

fn host_field<'a>(message: &'a Value, key: &str) -> Option<&'a Value> {
    message.get("_hermes").and_then(|host| host.get(key))
}

fn host_str(message: &Value, key: &str) -> String {
    host_field(message, key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn host_str_opt(message: &Value, key: &str) -> Option<String> {
    host_field(message, key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn host_bool(message: &Value, key: &str, default: bool) -> bool {
    host_field(message, key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn host_u64(message: &Value, key: &str) -> u64 {
    num_u64(host_field(message, key))
}

fn host_strings(message: &Value, key: &str) -> Vec<String> {
    as_strings(host_field(message, key))
}

fn message_kind_name(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Text => "text",
        MessageKind::Photo => "photo",
        MessageKind::Voice => "voice",
        MessageKind::Video => "video",
        MessageKind::Document => "document",
    }
}

// The local `from_value` seam: the core's fact structs derive Deserialize with `#[serde(default)]`,
// so a fully-shaped fact object replays exactly as the fixture generator builds it. A shape
// error refuses closed; no caller text is ever echoed into the error.
fn facts_from_value(raw: Value) -> Result<SignalFacts, SignalError> {
    serde_json::from_value::<SignalFacts>(raw).map_err(|_| SignalError::MalformedMessage)
}

// Wire-only values the composed verdict does not carry (the core deliberately consumes
// opaque ids and never emits them). These stay inside the admitted routing payload.
struct Extracted {
    sender: String,
    group_id: String,
    text: String,
    timestamp_ms: u64,
    quote_id: u64,
    attachments: Vec<SignalAttachment>,
    reaction_author: String,
    reaction_timestamp: u64,
}

fn reaction_for(
    verdict: EnvelopeVerdict,
    target: TargetRef,
    extracted: &Extracted,
) -> SignalReaction {
    let emoji = match verdict {
        EnvelopeVerdict::ReactionEyes => "\u{1f440}",
        EnvelopeVerdict::ReactionSuccess => "\u{2705}",
        EnvelopeVerdict::ReactionFailure => "\u{274c}",
        _ => "",
    };
    let author = if extracted.reaction_author.is_empty() {
        extracted.sender.clone()
    } else {
        extracted.reaction_author.clone()
    };
    let timestamp = if extracted.reaction_timestamp == 0 {
        extracted.timestamp_ms
    } else {
        extracted.reaction_timestamp
    };
    SignalReaction {
        target,
        emoji: emoji.to_string(),
        target_author: author,
        target_timestamp: timestamp,
        remove: false,
    }
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct SignalAdapter {
    config: SignalConfig,
    transport: Option<Rc<dyn SignalTransport>>,
}

impl std::fmt::Debug for SignalAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl SignalAdapter {
    // No transport: every operation that would touch signal-cli refuses closed.
    pub fn new(config: SignalConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: SignalConfig, transport: Rc<dyn SignalTransport>) -> Self {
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

    fn bound(&self) -> Result<(), SignalError> {
        if self.config.profile.trim().is_empty() || !self.config.profile_bound {
            Err(SignalError::UnboundProfile)
        } else {
            Ok(())
        }
    }

    fn transport(&self) -> Result<&Rc<dyn SignalTransport>, SignalError> {
        self.transport.as_ref().ok_or(SignalError::NoTransport)
    }

    fn profile_served(&self) -> bool {
        let Some(bound) = gateway_signal::normalize_profile_name(&self.config.profile) else {
            return false;
        };
        self.config
            .served_profiles
            .iter()
            .filter_map(|name| gateway_signal::normalize_profile_name(name))
            .any(|name| name == bound)
    }

    fn resolve_group_checked(&self, group_ref: &str) -> Result<String, SignalError> {
        let canonical = self.transport()?.resolve_group(group_ref)?;
        if canonical.trim().is_empty() || canonical.len() > MAX_TARGET_BYTES {
            Err(SignalError::UnknownGroup)
        } else {
            Ok(canonical)
        }
    }

    // Map one signal-cli envelope into the exact fact shape `gateway_signal::decide`
    // consumes, then run the composed core. Nothing in this function reads a home, a clock,
    // an env var or a secret; every host-only fact comes from the injected `_hermes` object.
    fn verdict_for(&self, message: &Value) -> Result<(SignalVerdict, Extracted), SignalError> {
        let envelope = message
            .get("envelope")
            .filter(|value| value.is_object())
            .unwrap_or(message);
        let is_note_to_self = envelope.get("syncMessage").is_some();
        let data = envelope
            .get("dataMessage")
            .or_else(|| {
                envelope
                    .get("editMessage")
                    .and_then(|edit| edit.get("dataMessage"))
            })
            .or_else(|| {
                envelope
                    .get("syncMessage")
                    .and_then(|sync| sync.get("sentMessage"))
            })
            .filter(|value| value.is_object());
        let reaction_wire = data
            .and_then(|data| data.get("reaction"))
            .filter(|value| value.is_object());
        let kind = if envelope.get("typingMessage").is_some() {
            "typing"
        } else if reaction_wire.is_some() {
            "reaction"
        } else if data.is_some() {
            "message"
        } else {
            "unknown"
        };

        let sender = first_nonempty([
            str_field(Some(envelope), "sourceNumber"),
            str_field(Some(envelope), "sourceUuid"),
            str_field(Some(envelope), "source"),
        ]);
        let timestamp_ms = u64_field(Some(envelope), "timestamp");
        let group_id = data
            .and_then(|data| data.get("groupInfo"))
            .map(|info| str_field(Some(info), "groupId"))
            .unwrap_or_default();
        let is_group = !group_id.is_empty();

        let raw_text = data
            .map(|data| str_field(Some(data), "message"))
            .unwrap_or_default();
        let is_self_sender = sender_is_own(&sender, &self.config.bot_number)
            || sender_is_own(&sender, &self.config.bot_uuid);
        let bot_mentioned = {
            let number = self.config.bot_number.trim();
            let uuid = self.config.bot_uuid.trim();
            let in_text = (!number.is_empty() && raw_text.contains(&format!("@{number}")))
                || (!uuid.is_empty() && raw_text.contains(&format!("@{uuid}")));
            let in_meta = data
                .and_then(|data| data.get("mentions"))
                .and_then(Value::as_array)
                .map(|mentions| {
                    mentions.iter().any(|mention| {
                        let number_hit = str_field(Some(mention), "number");
                        let uuid_hit = str_field(Some(mention), "uuid");
                        (!number.is_empty() && number_hit == number)
                            || (!uuid.is_empty() && uuid_hit == uuid)
                    })
                })
                .unwrap_or(false);
            in_text || in_meta
        };
        let mut text = raw_text.clone();
        if is_group {
            if !self.config.bot_number.trim().is_empty() {
                text = text.replace(&format!("@{}", self.config.bot_number), "");
            }
            if !self.config.bot_uuid.trim().is_empty() {
                text = text.replace(&format!("@{}", self.config.bot_uuid), "");
            }
        }

        let mut attachments: Vec<SignalAttachment> = Vec::new();
        if let Some(list) = data
            .and_then(|data| data.get("attachments"))
            .and_then(Value::as_array)
        {
            for item in list {
                let mime = str_field(Some(item), "contentType");
                attachments.push(SignalAttachment {
                    id: str_field(Some(item), "id"),
                    size_bytes: u64_field(Some(item), "size"),
                    mime: if mime.is_empty() {
                        "application/octet-stream".to_string()
                    } else {
                        mime
                    },
                });
            }
        }

        let quote = data.and_then(|data| data.get("quote"));
        let quote_id = num_u64(quote.and_then(|value| value.get("id")));
        let quote_author = {
            let mut found = String::new();
            for key in gateway_signal::QUOTE_AUTHOR_KEYS {
                let value = str_field(quote, key);
                if !value.is_empty() {
                    found = value;
                    break;
                }
            }
            found
        };
        let reaction_author = str_field(reaction_wire, "targetAuthor");
        let reaction_timestamp = u64_field(reaction_wire, "targetTimestamp");

        let group_allowed = if is_group {
            gateway_signal::allows(&self.config.group_allow_from, &group_id)
        } else {
            false
        };
        let has_content =
            !text.trim().is_empty() || attachments.iter().any(|item| !item.id.is_empty());
        let reaction_sender_allowlisted = if self.config.dm_allowed.is_empty() {
            true
        } else {
            gateway_signal::allows(&self.config.dm_allowed, &sender)
        };

        let attachment_facts: Vec<Value> = attachments
            .iter()
            .map(|item| {
                json!({
                    "id_present": !item.id.is_empty(),
                    "size_bytes": item.size_bytes,
                    "mime": item.mime,
                })
            })
            .collect();
        let chat_ref = host_str(message, "chat_ref");
        let observed_bot = {
            let stamped = host_str(message, "bot_id");
            if stamped.is_empty() {
                self.config.bot_number.clone()
            } else {
                stamped
            }
        };
        // Precompute every value that borrows a String moved into the fact object below. The
        // json! macro takes its values in field order, so a later field must not read a
        // String an earlier field already consumed.
        let sender_present = !sender.is_empty();
        let chat_id_present = is_group || sender_present;
        let key_present = !chat_ref.is_empty() && timestamp_ms != 0;
        let quote_present = quote_id != 0 || !quote_author.is_empty();
        let author_is_account = !quote_author.is_empty() && sender_is_own(&sender, &quote_author);
        let author_is_account_uuid =
            !self.config.bot_uuid.is_empty() && quote_author == self.config.bot_uuid;
        let outcome = {
            let raw = host_str(message, "reaction_outcome");
            if raw.is_empty() {
                "success".to_string()
            } else {
                raw
            }
        };
        let authorization = host_field(message, "authorization").and_then(Value::as_bool);
        let own_policy_verdict = host_field(message, "own_policy_verdict").and_then(Value::as_bool);
        let reaction_target_present =
            host_bool(message, "reaction_target_present", reaction_wire.is_some());
        let reactions_on = host_bool(message, "reactions_on", self.config.reactions_on);
        let reaction_sender_allowlisted = host_bool(
            message,
            "reaction_sender_allowlisted",
            reaction_sender_allowlisted,
        );

        let facts = json!({
            "envelope": {
                "kind": kind,
                "phase": host_str(message, "reaction_phase"),
                "sender_present": sender_present,
                "is_note_to_self": is_note_to_self,
                "is_sync_echo": host_bool(message, "sync_echo", false),
                "is_self_sender": is_self_sender,
                "is_story": envelope.get("storyMessage").is_some(),
                "ignore_stories": self.config.ignore_stories,
                "has_data_message": data.is_some(),
                "is_group": is_group,
                "group_allowed": group_allowed,
                "require_mention": self.config.require_mention,
                "bot_mentioned": bot_mentioned,
                "has_content": has_content,
                "reactions_on": reactions_on,
                "reaction_sender_allowlisted": reaction_sender_allowlisted,
                "authorization": authorization,
                "eyes_sent": host_bool(message, "eyes_sent", false),
                "outcome": outcome,
                "reaction_target_present": reaction_target_present,
                "typing_cooldown_active": host_bool(message, "typing_cooldown_active", false),
                "typing_failures": host_u64(message, "typing_failures") as u32,
            },
            "authz": {
                "sender": sender.clone(),
                "sender_present": sender_present,
                "is_group": is_group,
                "chat_id_present": chat_id_present,
                "group_chat_allowed": group_allowed,
                "trusted_upstream": host_bool(message, "trusted_upstream", false),
                "is_bot": host_bool(message, "is_bot", false),
                "allow_bots_mode": self.config.allow_bots_mode.clone(),
                "platform_allow_all": host_bool(message, "platform_allow_all", false),
                "role_authorized": host_bool(message, "role_authorized", false),
                "pairing_approved": host_bool(message, "pairing_approved", false),
                "dm_allowed": self.config.dm_allowed.clone(),
                "group_allowed_users": self.config.group_allowed_users.clone(),
                "global_allowed": self.config.global_allowed.clone(),
                "own_policy_verdict": own_policy_verdict,
                "adapter_extra_allow": host_strings(message, "adapter_extra_allow"),
                "global_allow_all": host_bool(message, "global_allow_all", false),
                "bot_loop_admitted": host_bool(message, "bot_loop_admitted", true),
                "bot_loop_blocked": host_bool(message, "bot_loop_blocked", false),
            },
            "media": {
                "direction": "inbound",
                "attachments": attachment_facts,
                "has_text": !raw_text.trim().is_empty(),
                "ignore_attachments": self.config.ignore_attachments,
                "sender_authorized": null,
                "max_attachment_bytes": self.config.caps.max_attachment_bytes,
                "outbound_file_present": false,
                "outbound_file_size": 0,
                "batch_count": 0,
            },
            "dedupe": {
                "chat_ref": chat_ref,
                "timestamp_ms": timestamp_ms,
                "key_present": key_present,
                "seen_keys": host_strings(message, "seen_keys"),
                "echo_consumed": host_bool(message, "echo_consumed", false),
                "teardown_cancelled": host_bool(message, "teardown_cancelled", false),
                "reservation_existing": host_str_opt(message, "reservation_existing"),
                "reservation_request": host_str(message, "reservation_request"),
            },
            "reply": {
                "quote_present": quote_present,
                "quote_id": quote_id,
                "quote_author": quote_author,
                "id_in_sent_timestamps": host_bool(message, "id_in_sent_timestamps", false),
                "author_is_account": author_is_account,
                "author_is_account_uuid": author_is_account_uuid,
                "number_by_author_is_account": host_bool(
                    message, "number_by_author_is_account", false
                ),
            },
            "command": {
                "text": text,
                "allow_gateway_control": self.config.allow_gateway_control,
                "sender": sender.clone(),
                "gating_enabled": self.config.command_gating_enabled,
                "admin_ids": self.config.admin_ids.clone(),
                "user_allowed_commands": self.config.user_allowed_commands.clone(),
            },
            "outbound": {
                "target_ref": "",
                "profile_bound": self.config.profile_bound,
                "profile_served": self.profile_served(),
                "expected_bot": self.config.bot_number.clone(),
                "observed_bot": observed_bot,
                "credential_present": true,
                "group_allowed": group_allowed,
                "uuid_for_number": null,
                "recipient_known": false,
                "text_length": 0,
                "max_message_length": self.config.caps.max_message_length,
            },
            "scope": {
                "requesting_profile": self.config.profile.clone(),
                "served_profiles": self.config.served_profiles.clone(),
                "lock_holder_profile": host_str_opt(message, "lock_holder_profile"),
                "holder_pid_alive": host_bool(message, "holder_pid_alive", false),
                "holder_start_time_matches": host_bool(
                    message, "holder_start_time_matches", false
                ),
                "is_reconnect": host_bool(message, "is_reconnect", false),
            },
        });

        let mut parsed = facts_from_value(facts)?;
        // Attachment fetch is only permitted for an authorized sender. Derive that single
        // fact from the core's own auth decision before the composed replay.
        let authz_pre = gateway_signal::decide_authz(&parsed.authz);
        parsed.media.sender_authorized = Some(authz_pre.authorized && authz_pre.dispatch);
        let verdict = gateway_signal::decide(&parsed);
        let extracted = Extracted {
            sender,
            group_id,
            text: raw_text,
            timestamp_ms,
            quote_id,
            attachments,
            reaction_author,
            reaction_timestamp,
        };
        Ok((verdict, extracted))
    }

    // Expose the composed core verdict for hosts that build reaction/typing egress from it.
    pub fn inspect(&self, message: &Value) -> Result<SignalVerdict, SignalError> {
        self.bound()?;
        self.transport()?;
        if !message.is_object() {
            return Err(SignalError::MalformedMessage);
        }
        Ok(self.verdict_for(message)?.0)
    }

    // Map a raw signal-cli envelope into the pure core, then execute the verdict. All
    // non-envelope facts come from injected config; per-event host state comes from the
    // reserved `_hermes` object. No value is echoed into an error.
    pub fn handle_message(&self, message: &Value) -> IngressVerdict {
        if let Err(error) = self.bound() {
            return IngressVerdict::Refused(error);
        }
        if self.transport.is_none() {
            return IngressVerdict::Refused(SignalError::NoTransport);
        }
        if self.config.bot_number.trim().is_empty() {
            return IngressVerdict::Refused(SignalError::NotConfigured);
        }
        if !message.is_object() {
            return IngressVerdict::Refused(SignalError::MalformedMessage);
        }
        let stamped_bot = host_str(message, "bot_id");
        if !stamped_bot.is_empty() && stamped_bot != self.config.bot_number {
            return IngressVerdict::Refused(SignalError::WrongBot);
        }

        let (verdict, extracted) = match self.verdict_for(message) {
            Ok(values) => values,
            Err(error) => return IngressVerdict::Refused(error),
        };

        match verdict.scope.verdict {
            ScopeVerdict::LockAcquired | ScopeVerdict::StaleLockRecovered => {}
            ScopeVerdict::Unbound => return IngressVerdict::Refused(SignalError::UnboundProfile),
            ScopeVerdict::Unserved => return IngressVerdict::Refused(SignalError::UnservedProfile),
            ScopeVerdict::LockHeldByOtherProfile => {
                return IngressVerdict::Refused(SignalError::WrongBot);
            }
        }

        // Typing and reaction lifecycle hooks never open an agent turn. They are the only
        // ingress paths that touch the transport, and they follow the envelope verdict.
        let chat_kind = verdict.envelope.chat_kind;
        let target = if chat_kind == ChatKind::Group {
            TargetRef::group(extracted.group_id.clone())
        } else {
            TargetRef::recipient(
                extracted.sender.clone(),
                gateway_signal::identity_kind(&extracted.sender) == IdentityKind::ServiceId,
            )
        };
        if verdict.envelope.send_typing {
            let typing = SignalTyping { target };
            return match self
                .transport()
                .expect("transport checked above")
                .send_typing(&typing)
            {
                Ok(()) => IngressVerdict::Ignored,
                Err(_) => IngressVerdict::Refused(SignalError::TransportFailed),
            };
        }
        if verdict.envelope.send_reaction {
            let reaction = reaction_for(verdict.envelope.verdict, target, &extracted);
            return match self
                .transport()
                .expect("transport checked above")
                .send_reaction(&reaction)
            {
                Ok(()) => IngressVerdict::Ignored,
                Err(_) => IngressVerdict::Refused(SignalError::TransportFailed),
            };
        }

        match verdict.envelope.verdict {
            EnvelopeVerdict::DispatchDm | EnvelopeVerdict::DispatchGroup => {}
            EnvelopeVerdict::DropGroupNotAllowed => {
                return IngressVerdict::Refused(SignalError::GroupNotAllowed);
            }
            _ => return IngressVerdict::Ignored,
        }
        if chat_kind == ChatKind::Group && self.resolve_group_checked(&extracted.group_id).is_err()
        {
            return IngressVerdict::Refused(SignalError::UnknownGroup);
        }
        if !verdict.authz.authorized {
            return IngressVerdict::Refused(SignalError::UnauthorizedSender);
        }
        if !verdict.authz.dispatch {
            return IngressVerdict::Ignored;
        }
        match verdict.dedupe.verdict {
            DedupeVerdict::Duplicate => return IngressVerdict::Refused(SignalError::Duplicate),
            DedupeVerdict::EchoDropped => return IngressVerdict::Ignored,
            _ => {}
        }
        match verdict.command.verdict {
            CommandVerdict::CommandRefused | CommandVerdict::InvalidCommand => {
                return IngressVerdict::Refused(SignalError::CommandDenied);
            }
            _ => {}
        }
        if verdict.media.skipped_oversize > 0 {
            return IngressVerdict::Refused(SignalError::AttachmentOversize);
        }

        let command = match verdict.command.verdict {
            CommandVerdict::CommandAllowed | CommandVerdict::CommandAdmin => {
                verdict.command.canonical.clone()
            }
            _ => String::new(),
        };
        let attachments: Vec<SignalAttachment> = if verdict.media.accepted == 0 {
            Vec::new()
        } else {
            extracted
                .attachments
                .into_iter()
                .filter(|item| {
                    !item.id.is_empty() && item.size_bytes <= self.config.caps.max_attachment_bytes
                })
                .collect()
        };
        let chat_id = if chat_kind == ChatKind::Group {
            format!("group:{}", extracted.group_id)
        } else {
            extracted.sender.clone()
        };
        let ingress = SignalIngress {
            kind: if chat_kind == ChatKind::Group {
                "group".to_string()
            } else {
                "dm".to_string()
            },
            chat_id,
            group_id: extracted.group_id,
            sender: extracted.sender,
            text: extracted.text,
            command,
            attachments,
            message_kind: message_kind_name(verdict.media.message_kind).to_string(),
            reply_timestamp: extracted.quote_id,
            timestamp_ms: extracted.timestamp_ms,
            dedupe_key: verdict.dedupe.key,
            profile: self.config.profile.clone(),
        };
        if !self.config.route_profile.is_empty() && self.config.route_profile != self.config.profile
        {
            IngressVerdict::Route(ingress)
        } else {
            IngressVerdict::Admit(ingress)
        }
    }

    // Build only the outbound fact bundle. Every field is either injected config or a
    // validated caller payload; the base shape is the core's Default, never caller text.
    fn outbound_facts(&self, message: &OutboundMessage) -> SignalFacts {
        let target = message.target.trim();
        let group_allowed = target
            .strip_prefix("group:")
            .map(|group_id| gateway_signal::allows(&self.config.group_allow_from, group_id.trim()))
            .unwrap_or(false);
        let uuid_for_number = if message.uuid_for_number.trim().is_empty() {
            None
        } else {
            Some(message.uuid_for_number.trim().to_string())
        };
        let observed_bot = if message.observed_bot.trim().is_empty() {
            self.config.bot_number.clone()
        } else {
            message.observed_bot.trim().to_string()
        };
        SignalFacts {
            outbound: OutboundFacts {
                target_ref: target.to_string(),
                profile_bound: self.config.profile_bound,
                profile_served: self.profile_served(),
                expected_bot: self.config.bot_number.clone(),
                observed_bot,
                credential_present: self.config.credential_present && self.transport.is_some(),
                group_allowed,
                uuid_for_number,
                recipient_known: message.recipient_known,
                text_length: message.text.encode_utf16().count(),
                max_message_length: self.config.caps.max_message_length,
            },
            scope: ScopeFacts {
                requesting_profile: self.config.profile.clone(),
                served_profiles: self.config.served_profiles.clone(),
                lock_holder_profile: None,
                holder_pid_alive: false,
                holder_start_time_matches: false,
                is_reconnect: false,
            },
            ..Default::default()
        }
    }

    // Admit through the pure core FIRST; only then touch the injected transport. The wire
    // parameters are read from the core's outbound verdict, never from raw caller text.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        if self.transport.is_none() {
            return refused(SignalError::NoTransport);
        }
        if self.config.bot_number.trim().is_empty() {
            return refused(SignalError::NotConfigured);
        }
        let Some(bound_profile) = gateway_signal::normalize_profile_name(&self.config.profile)
        else {
            return refused(SignalError::UnboundProfile);
        };
        let Some(message_profile) = gateway_signal::normalize_profile_name(&message.profile) else {
            return refused(SignalError::UnboundProfile);
        };
        if bound_profile != message_profile {
            return refused(SignalError::CrossProfile);
        }
        if message.target.trim().is_empty() || message.target.len() > MAX_TARGET_BYTES {
            return refused(SignalError::MalformedMessage);
        }

        let facts = self.outbound_facts(message);
        let outbound = gateway_signal::decide_outbound(&facts.outbound);
        if outbound.verdict == OutboundVerdict::GroupTarget
            || outbound.verdict == OutboundVerdict::RecipientTarget
            || outbound.verdict == OutboundVerdict::ServiceIdTarget
        {
            // admitted by the core
        } else {
            return refused(error_for_outbound(outbound.verdict));
        }
        let scope = gateway_signal::decide_scope(&facts.scope);
        match scope.verdict {
            ScopeVerdict::LockAcquired | ScopeVerdict::StaleLockRecovered => {}
            ScopeVerdict::Unbound => return refused(SignalError::UnboundProfile),
            ScopeVerdict::Unserved => return refused(SignalError::UnservedProfile),
            ScopeVerdict::LockHeldByOtherProfile => return refused(SignalError::WrongBot),
        }
        // The core resolved the target form; the transport resolves a group to its canonical
        // opaque id and refuses an unknown group before any message is emitted.
        let target = match outbound.verdict {
            OutboundVerdict::GroupTarget => {
                let group_ref = message
                    .target
                    .trim()
                    .strip_prefix("group:")
                    .unwrap_or(message.target.trim())
                    .trim();
                match self.resolve_group_checked(group_ref) {
                    Ok(canonical) => TargetRef::group(canonical),
                    Err(error) => return refused(error),
                }
            }
            OutboundVerdict::ServiceIdTarget => {
                TargetRef::recipient(message.target.trim().to_string(), true)
            }
            OutboundVerdict::RecipientTarget => {
                TargetRef::recipient(message.target.trim().to_string(), false)
            }
            _ => return refused(SignalError::Refused),
        };

        let transport = match self.transport() {
            Ok(transport) => transport,
            Err(error) => return refused(error),
        };
        match &message.kind {
            EgressKind::Typing => {
                let typing = SignalTyping { target };
                match transport.send_typing(&typing) {
                    Ok(()) => DispatchResult {
                        verdict: DispatchVerdict::Sent,
                        sent: 1,
                    },
                    Err(_) => refused(SignalError::TransportFailed),
                }
            }
            EgressKind::Reaction {
                emoji,
                target_author,
                target_timestamp,
                remove,
            } => {
                let reaction = SignalReaction {
                    target,
                    emoji: emoji.clone(),
                    target_author: target_author.clone(),
                    target_timestamp: *target_timestamp,
                    remove: *remove,
                };
                match transport.send_reaction(&reaction) {
                    Ok(()) => DispatchResult {
                        verdict: DispatchVerdict::Sent,
                        sent: 1,
                    },
                    Err(_) => refused(SignalError::TransportFailed),
                }
            }
            EgressKind::Message => {
                if let Err(error) = self.check_outbound_attachment(&message.attachment) {
                    return refused(error);
                }
                if let Some(spec) = &message.attachment {
                    let upload = AttachmentUpload {
                        target: target.clone(),
                        path: spec.path.clone(),
                        size_bytes: spec.size_bytes,
                        mime: spec.mime.clone(),
                    };
                    if transport.upload_attachment(&upload).is_err() {
                        return refused(SignalError::TransportFailed);
                    }
                }
                let send = SignalSend {
                    target,
                    text: message.text.clone(),
                    reply_timestamp: message.reply_timestamp,
                };
                match transport.send_message(&send) {
                    Ok(()) => DispatchResult {
                        verdict: DispatchVerdict::Sent,
                        sent: 1,
                    },
                    Err(_) => refused(SignalError::TransportFailed),
                }
            }
        }
    }

    fn check_outbound_attachment(&self, spec: &Option<AttachmentSpec>) -> Result<(), SignalError> {
        let Some(spec) = spec else {
            return Ok(());
        };
        if spec.path.trim().is_empty() || spec.path.len() > MAX_ATTACHMENT_REF_BYTES {
            return Err(SignalError::MalformedMessage);
        }
        if spec.size_bytes > self.config.caps.max_attachment_bytes {
            return Err(SignalError::AttachmentOversize);
        }
        Ok(())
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
        messages: RefCell<Vec<SignalSend>>,
        typing: RefCell<Vec<SignalTyping>>,
        reactions: RefCell<Vec<SignalReaction>>,
        uploads: RefCell<Vec<AttachmentUpload>>,
        groups: RefCell<Vec<String>>,
        fail: bool,
    }

    impl RecordingTransport {
        fn new() -> Self {
            Self::default()
        }

        fn messages(&self) -> Vec<SignalSend> {
            self.messages.borrow().clone()
        }

        fn typing(&self) -> Vec<SignalTyping> {
            self.typing.borrow().clone()
        }

        fn reactions(&self) -> Vec<SignalReaction> {
            self.reactions.borrow().clone()
        }

        fn uploads(&self) -> Vec<AttachmentUpload> {
            self.uploads.borrow().clone()
        }

        fn groups(&self) -> Vec<String> {
            self.groups.borrow().clone()
        }
    }

    impl SignalTransport for RecordingTransport {
        fn send_message(&self, send: &SignalSend) -> Result<(), SignalError> {
            if self.fail {
                return Err(SignalError::TransportFailed);
            }
            self.messages.borrow_mut().push(send.clone());
            Ok(())
        }

        fn send_typing(&self, typing: &SignalTyping) -> Result<(), SignalError> {
            if self.fail {
                return Err(SignalError::TransportFailed);
            }
            self.typing.borrow_mut().push(typing.clone());
            Ok(())
        }

        fn send_reaction(&self, reaction: &SignalReaction) -> Result<(), SignalError> {
            if self.fail {
                return Err(SignalError::TransportFailed);
            }
            self.reactions.borrow_mut().push(reaction.clone());
            Ok(())
        }

        fn upload_attachment(&self, upload: &AttachmentUpload) -> Result<String, SignalError> {
            if self.fail {
                return Err(SignalError::TransportFailed);
            }
            self.uploads.borrow_mut().push(upload.clone());
            Ok("remote-attachment-id".to_string())
        }

        fn resolve_group(&self, group_ref: &str) -> Result<String, SignalError> {
            if self.fail {
                return Err(SignalError::TransportFailed);
            }
            self.groups.borrow_mut().push(group_ref.to_string());
            Ok(group_ref.to_string())
        }
    }

    fn config() -> SignalConfig {
        let mut config = SignalConfig::new("+12025550123", "default");
        config.bot_uuid = "u:bot-123".to_string();
        config.dm_allowed = vec!["+15550001111".to_string()];
        config.group_allow_from = vec!["grp-1".to_string()];
        config
    }

    fn adapter() -> (SignalAdapter, Rc<RecordingTransport>) {
        let transport = Rc::new(RecordingTransport::new());
        let adapter = SignalAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn dm_message(text: &str) -> Value {
        json!({
            "envelope": {
                "sourceNumber": "+15550001111",
                "sourceUuid": "u:alice-1",
                "timestamp": 1700000000000u64,
                "dataMessage": {"message": text},
            },
        })
    }

    #[test]
    fn dm_message_is_admitted_with_routing_payload() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_message(&dm_message("hello there"));
        let ingress = match verdict {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.kind, "dm");
        assert_eq!(ingress.chat_id, "+15550001111");
        assert_eq!(ingress.group_id, "");
        assert_eq!(ingress.sender, "+15550001111");
        assert_eq!(ingress.text, "hello there");
        assert_eq!(ingress.command, "");
        assert_eq!(ingress.timestamp_ms, 1700000000000);
        assert_eq!(ingress.message_kind, "text");
        assert_eq!(ingress.dedupe_key, None);
        assert_eq!(ingress.profile, "default");
        assert!(ingress.attachments.is_empty());
        assert!(transport.messages().is_empty());
        assert!(transport.groups().is_empty());
    }

    #[test]
    fn group_message_is_admitted_and_resolved() {
        let (adapter, transport) = adapter();
        let message = json!({
            "envelope": {
                "sourceNumber": "+15550001111",
                "timestamp": 1700000000001u64,
                "dataMessage": {
                    "message": "hi team",
                    "groupInfo": {"groupId": "grp-1", "groupName": "Team"},
                },
            },
        });
        let ingress = match adapter.handle_message(&message) {
            IngressVerdict::Admit(ingress) => ingress,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(ingress.kind, "group");
        assert_eq!(ingress.chat_id, "group:grp-1");
        assert_eq!(ingress.group_id, "grp-1");
        assert_eq!(ingress.text, "hi team");
        assert_eq!(transport.groups(), vec!["grp-1".to_string()]);
    }

    #[test]
    fn reaction_hook_follows_verdict() {
        let (adapter, transport) = adapter();
        let mut message = dm_message("hello");
        message["envelope"]["dataMessage"]["reaction"] = json!({
            "emoji": "\u{1f440}",
            "targetAuthor": "+15550001111",
            "targetTimestamp": 1700000000000u64,
        });
        message["_hermes"] = json!({
            "reaction_target_present": true,
            "reaction_sender_allowlisted": true,
            "reactions_on": true,
            "reaction_phase": "start",
        });
        assert_eq!(adapter.handle_message(&message), IngressVerdict::Ignored);
        let reactions = transport.reactions();
        assert_eq!(reactions.len(), 1);
        assert_eq!(reactions[0].emoji, "\u{1f440}");
        assert_eq!(reactions[0].target_author, "+15550001111");
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn typing_hook_follows_verdict() {
        let (adapter, transport) = adapter();
        let mut message = dm_message("");
        message["envelope"]["typingMessage"] = json!({"action": "START"});
        assert_eq!(adapter.handle_message(&message), IngressVerdict::Ignored);
        assert_eq!(transport.typing().len(), 1);
        assert_eq!(transport.typing()[0].target.value, "+15550001111");
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn unauthorized_sender_is_refused() {
        let transport = Rc::new(RecordingTransport::new());
        let mut config = config();
        config.dm_allowed = vec!["+19990000000".to_string()];
        let adapter = SignalAdapter::with_transport(config, transport.clone());
        assert_eq!(
            adapter.handle_message(&dm_message("hello")),
            IngressVerdict::Refused(SignalError::UnauthorizedSender)
        );
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn oversized_attachment_is_refused() {
        let transport = Rc::new(RecordingTransport::new());
        let mut config = config();
        config.caps.max_attachment_bytes = 64;
        let adapter = SignalAdapter::with_transport(config, transport.clone());
        let mut message = dm_message("");
        message["envelope"]["dataMessage"]["attachments"] = json!([
            {"id": "att-1", "size": 65, "contentType": "image/png"}
        ]);
        assert_eq!(
            adapter.handle_message(&message),
            IngressVerdict::Refused(SignalError::AttachmentOversize)
        );
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn missing_transport_is_refused_from_both_seams() {
        let adapter = SignalAdapter::new(config());
        assert_eq!(
            adapter.handle_message(&dm_message("hi")),
            IngressVerdict::Refused(SignalError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::new("+15550001111", "hi", "default")),
            refused(SignalError::NoTransport)
        );
    }

    #[test]
    fn unbound_profile_and_unknown_group_are_refused() {
        let transport = Rc::new(RecordingTransport::new());
        let unbound = SignalAdapter::with_transport(
            SignalConfig::new("+12025550123", "  "),
            transport.clone(),
        );
        assert_eq!(
            unbound.handle_message(&dm_message("hi")),
            IngressVerdict::Refused(SignalError::UnboundProfile)
        );
        assert_eq!(
            unbound.dispatch(&OutboundMessage::new("+15550001111", "hi", "  ")),
            refused(SignalError::UnboundProfile)
        );

        let (adapter, _) = adapter();
        let mut message = dm_message("hi");
        message["envelope"]["dataMessage"]["groupInfo"] = json!({"groupId": "grp-unknown"});
        assert_eq!(
            adapter.handle_message(&message),
            IngressVerdict::Refused(SignalError::GroupNotAllowed)
        );
    }

    #[test]
    fn dispatch_chooses_group_e164_and_service_id_targets() {
        let (adapter, transport) = adapter();

        let mut group = OutboundMessage::new("group:grp-1", "reply", "default");
        group.reply_timestamp = 1700000000000;
        assert!(adapter.dispatch(&group).is_sent());
        assert_eq!(transport.groups(), vec!["grp-1".to_string()]);
        assert_eq!(transport.messages().len(), 1);
        assert_eq!(transport.messages()[0].target.form, TargetForm::Group);
        assert_eq!(transport.messages()[0].reply_timestamp, 1700000000000);

        let mut e164 = OutboundMessage::new("+15550001111", "reply", "default");
        e164.recipient_known = true;
        assert!(adapter.dispatch(&e164).is_sent());
        assert_eq!(transport.messages()[1].target.form, TargetForm::E164);

        let service = OutboundMessage::new("u:alice-1", "reply", "default");
        assert!(adapter.dispatch(&service).is_sent());
        assert_eq!(transport.messages()[2].target.form, TargetForm::ServiceId);
    }

    #[test]
    fn dispatch_routes_reaction_typing_and_upload() {
        let (adapter, transport) = adapter();

        let mut reaction = OutboundMessage::new("+15550001111", "", "default");
        reaction.recipient_known = true;
        reaction.kind = EgressKind::Reaction {
            emoji: "\u{2705}".to_string(),
            target_author: "+15550001111".to_string(),
            target_timestamp: 1700000000000,
            remove: false,
        };
        assert!(adapter.dispatch(&reaction).is_sent());
        assert_eq!(transport.reactions()[0].emoji, "\u{2705}");

        let mut typing = OutboundMessage::new("+15550001111", "", "default");
        typing.recipient_known = true;
        typing.kind = EgressKind::Typing;
        assert!(adapter.dispatch(&typing).is_sent());
        assert_eq!(transport.typing().len(), 1);

        let mut upload = OutboundMessage::new("+15550001111", "caption", "default");
        upload.recipient_known = true;
        upload.attachment = Some(AttachmentSpec {
            path: "opaque-host-token".to_string(),
            size_bytes: 10,
            mime: "image/png".to_string(),
        });
        assert!(adapter.dispatch(&upload).is_sent());
        assert_eq!(transport.uploads().len(), 1);
        assert_eq!(transport.messages().len(), 1);
    }

    #[test]
    fn outbound_oversize_is_refused_before_transport() {
        let (adapter, transport) = adapter();
        let mut message = OutboundMessage::new("+15550001111", "caption", "default");
        message.recipient_known = true;
        message.attachment = Some(AttachmentSpec {
            path: "opaque-host-token".to_string(),
            size_bytes: config().caps.max_attachment_bytes + 1,
            mime: "image/png".to_string(),
        });
        assert_eq!(
            adapter.dispatch(&message),
            refused(SignalError::AttachmentOversize)
        );
        assert!(transport.uploads().is_empty());
        assert!(transport.messages().is_empty());
    }

    #[test]
    fn errors_never_leak_identifiers_or_paths() {
        let phone = "+15550001111";
        let secret = "super-secret-token";
        for error in [
            SignalError::UnauthorizedSender,
            SignalError::UnknownGroup,
            SignalError::TransportFailed,
            SignalError::Refused,
            SignalError::AttachmentOversize,
        ] {
            let rendered = format!("{}|{}", error.as_str(), error);
            assert!(!rendered.contains(phone));
            assert!(!rendered.contains(secret));
            assert!(!rendered.contains('/'));
        }
    }
}
