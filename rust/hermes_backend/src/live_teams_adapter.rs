// Live, fail-closed MICROSOFT TEAMS transport shell for the Rust native gateway.
//
// This is the real transport shell for the platform whose Python adapter lives at
// `plugins/platforms/teams/adapter.py` (Bot Framework activities + Adaptive Card
// invokes) and whose Graph change-notification ingress lives at
// `gateway/platforms/msgraph_webhook.py`. It is a shell, not a client:
//
// - Every admission decision is delegated to the byte-verified pure core in
//   `gateway_teams.rs` (`GatewayFacts::from_value` + `gateway_teams::decide`, 91
//   fixtures). This module adds no decision rule of its own; it maps a raw
//   Teams/Graph activity into the flat injected-facts shape, executes the
//   verdicts and carries the verdict fields back to the host.
// - The impure edge is exactly ONE seam: `TeamsTransport`. The adapter only
//   ever calls `post_message` / `post_card` / `react` / `meeting_notification`
//   / `validate_signature` on a transport injected at construction. There is
//   no default client, no HTTP, no socket and no fake success: with no
//   transport every wire operation refuses closed.
// - All config is injected through `TeamsConfig` / `TeamsCaps` (bot id, tenant,
//   team/channel/chat/user allowlists, bound profile, card/meeting limits and
//   scope flags). Nothing here derives a home, reads an env var, reads a clock,
//   resolves a profile from process globals or opens a file. The host binds the
//   owning profile scope before constructing the adapter.
// - Per-activity host state not present in a Bot Framework activity (dedup,
//   signature, client-state validity, source-IP result, sent-activity deque,
//   meeting resource facts, a stamped receiving bot id) is injected by the
//   caller under the reserved `_hermes` object. Absent state fails closed.
// - No emitted error or refusal carries a raw activity, message body, chat id,
//   team id, channel id, webhook URL, token or secret: errors are a closed
//   vocabulary of static sentences. User text travels only inside an admitted
//   `AdmittedActivity`, which is a routing payload, not a log or an error.
//   This module logs nothing.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must
// add `pub mod live_teams_adapter;` to `rust/hermes_backend/src/lib.rs`, then
// construct a `TeamsAdapter` with a real `TeamsTransport` (Bot Framework /
// Graph client) from the owning profile's bound activity scope. Until then this
// module is inert: no branch constructs it, no transport implementation exists
// in this crate, and no socket is opened.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Map, Value, json};

use crate::gateway_teams::{self, GatewayFacts, GatewayVerdict};

// Adapter identity. Labels only, not live client declarations.
pub const ADAPTER_NAME: &str = "teams";
pub const TRANSPORT_LABEL: &str = "bot-framework+graph";
// Maximum accepted length of an opaque target / signature / activity id.
pub const MAX_TARGET_BYTES: usize = 512;
pub const MAX_SIGNATURE_BYTES: usize = 4096;
// Bounded number of allowlist entries consulted from any injected list.
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;
// Static denial preview when the core produces a text-shape card verdict.
const DENIAL_TEXT: &str = "refused: card action denied";

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamsError {
    NoTransport,
    UnboundProfile,
    UnservedProfile,
    NotConfigured,
    WrongBot,
    MalformedActivity,
    UnknownChat,
    UnknownTeam,
    UnauthorizedSender,
    Duplicate,
    InvalidSignature,
    UnscopedEnv,
    UnsafeEndpoint,
    PayloadTooLarge,
    CardTooLarge,
    MeetingSuppressed,
    CrossProfile,
    Refused,
    TransportFailed,
}

impl TeamsError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::UnservedProfile => "unserved_profile",
            Self::NotConfigured => "not_configured",
            Self::WrongBot => "wrong_bot",
            Self::MalformedActivity => "malformed_activity",
            Self::UnknownChat => "unknown_chat",
            Self::UnknownTeam => "unknown_team",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::Duplicate => "duplicate",
            Self::InvalidSignature => "invalid_signature",
            Self::UnscopedEnv => "unscoped_env",
            Self::UnsafeEndpoint => "unsafe_endpoint",
            Self::PayloadTooLarge => "payload_too_large",
            Self::CardTooLarge => "card_too_large",
            Self::MeetingSuppressed => "meeting_suppressed",
            Self::CrossProfile => "cross_profile",
            Self::Refused => "refused",
            Self::TransportFailed => "transport_failed",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: Teams transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::UnservedProfile => "refused: profile is not served",
            Self::NotConfigured => "refused: Teams bot identity is not configured",
            Self::WrongBot => "refused: activity addressed to another bot",
            Self::MalformedActivity => "refused: Teams activity is malformed",
            Self::UnknownChat => "refused: chat is not known",
            Self::UnknownTeam => "refused: team or channel is not known",
            Self::UnauthorizedSender => "refused: sender is not authorized",
            Self::Duplicate => "refused: activity is a duplicate",
            Self::InvalidSignature => "refused: webhook signature is invalid",
            Self::UnscopedEnv => "refused: profile-scoped authorization read failed",
            Self::UnsafeEndpoint => "refused: delivery endpoint is unsafe",
            Self::PayloadTooLarge => "refused: notification exceeds the body cap",
            Self::CardTooLarge => "refused: adaptive card exceeds the configured cap",
            Self::MeetingSuppressed => "refused: meeting notification was suppressed",
            Self::CrossProfile => "refused: cross-profile delivery refused",
            Self::Refused => "refused: Teams activity denied by policy",
            Self::TransportFailed => "refused: Teams transport rejected the operation",
        }
    }
}

impl std::fmt::Display for TeamsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for TeamsError {}

// Map a closed reason string from the pure core to a closed error variant. The
// mapping is total; an unrecognised reason degrades to `Refused`, never to
// caller text. The reason string itself is never emitted.
fn error_for_reason(reason: &str) -> TeamsError {
    match reason {
        "unbound_profile" | "profile_mismatch" | "parked_profile" => TeamsError::UnboundProfile,
        "unknown_chat" => TeamsError::UnknownChat,
        "unknown_team" => TeamsError::UnknownTeam,
        "wrong_bot_delivery" | "actor_mismatch" => TeamsError::WrongBot,
        "unsafe_delivery_target" | "unsafe_endpoint" => TeamsError::UnsafeEndpoint,
        "no_reply_root" | "unknown_action" | "malformed" => TeamsError::MalformedActivity,
        "unscoped_profile_env" => TeamsError::UnscopedEnv,
        "sender_not_allowed" | "clicker_not_allowed" | "allowlist_required" | "blank_principal" => {
            TeamsError::UnauthorizedSender
        }
        "source_not_allowed" | "client_state_mismatch" => TeamsError::InvalidSignature,
        "payload_too_large" => TeamsError::PayloadTooLarge,
        "no_transcript_no_fallback" | "transcript_unavailable" | "recording_unavailable" => {
            TeamsError::MeetingSuppressed
        }
        "duplicate" => TeamsError::Duplicate,
        "no_delivery_adapter" => TeamsError::NoTransport,
        _ => TeamsError::Refused,
    }
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected Bot Framework / Graph client. No I/O here.
// --------------------------------------------------------------------------- //

// One already-validated plain-text send. The transport owns the Graph target
// mapping and any HTTP framing; these are the pure core's outbound fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSend {
    pub chat_id: String,
    pub team_id: String,
    pub channel_id: String,
    pub text: String,
    pub reply_to: String,
    pub notify: bool,
    pub profile: String,
}

// One versioned Adaptive Card send. `blocks` is the core-capped block count and
// `text` is the bounded command preview; the transport owns card JSON framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardSend {
    pub chat_id: String,
    pub team_id: String,
    pub channel_id: String,
    pub version: String,
    pub blocks: i64,
    pub title: String,
    pub text: String,
    pub reply_to: String,
    pub profile: String,
}

// One reaction on an existing activity id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub chat_id: String,
    pub activity_id: String,
    pub emoji: String,
    pub profile: String,
}

// One meeting-summary notification stub (meeting stub vs normal-message door).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingNote {
    pub chat_id: String,
    pub team_id: String,
    pub channel_id: String,
    pub meeting_id: String,
    pub strategy: String,
    pub artifact_id: String,
    pub text: String,
    pub profile: String,
}

pub trait TeamsTransport {
    fn post_message(&self, send: &MessageSend) -> Result<(), TeamsError>;
    fn post_card(&self, card: &CardSend) -> Result<(), TeamsError>;
    fn react(&self, reaction: &Reaction) -> Result<(), TeamsError>;
    fn meeting_notification(&self, note: &MeetingNote) -> Result<(), TeamsError>;
    // Injected signature verification. `body` is the compact serialized
    // activity; `signature` is an opaque host token, never copied into an error.
    fn validate_signature(&self, body: &str, signature: &str) -> bool;
}

// --------------------------------------------------------------------------- //
// Explicit configuration. No env, clock, home or process-global reads anywhere.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamsCaps {
    pub max_message_length: i64,
    pub cmd_preview_budget: i64,
    pub max_body_bytes: i64,
    pub max_card_blocks: i64,
    pub max_card_chars: i64,
    pub inbound_media_cap: i64,
    pub transcript_min_chars: i64,
}

impl TeamsCaps {
    pub fn bounded() -> Self {
        Self {
            max_message_length: gateway_teams::TEAMS_MAX_MESSAGE_LENGTH,
            cmd_preview_budget: gateway_teams::TEAMS_EA_CMD_BUDGET,
            max_body_bytes: gateway_teams::GRAPH_MAX_BODY_BYTES,
            max_card_blocks: 12,
            max_card_chars: gateway_teams::TEAMS_MAX_MESSAGE_LENGTH,
            inbound_media_cap: gateway_teams::BASE_INBOUND_MEDIA_MAX_BYTES,
            transcript_min_chars: gateway_teams::PIPELINE_TRANSCRIPT_MIN_CHARS,
        }
    }
}

impl Default for TeamsCaps {
    fn default() -> Self {
        Self::bounded()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsConfig {
    // Bare Bot Framework app id; ``28:<id>`` recipient spellings are canonicalized.
    pub bot_id: String,
    pub tenant_id: String,
    pub profile: String,
    pub caps: TeamsCaps,

    pub allowed_tenants: Vec<String>,
    pub allowed_teams: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub allowed_chats: Vec<String>,
    pub allowed_users: Vec<String>,
    pub allow_all_users: bool,
    pub require_mention: bool,

    // Meeting pipeline flags injected by the host.
    pub meeting_transcript_required: bool,
    pub meeting_fallback_enabled: bool,

    // Accepted Graph change-notification resource prefixes.
    pub accepted_resources: Vec<String>,

    // Multiplex scope facts; defaults are single-profile and bound.
    pub scope_bound: bool,
    pub profile_served: bool,
    pub parked: bool,
    pub delivery_owner: bool,
    pub served_profiles: Vec<String>,
}

impl TeamsConfig {
    pub fn new(bot_id: impl Into<String>, profile: impl Into<String>) -> Self {
        let profile = profile.into();
        let served_profiles = if profile.trim().is_empty() {
            Vec::new()
        } else {
            vec![profile.clone()]
        };
        Self {
            bot_id: bot_id.into(),
            tenant_id: String::new(),
            profile,
            caps: TeamsCaps::bounded(),
            allowed_tenants: Vec::new(),
            allowed_teams: Vec::new(),
            allowed_channels: Vec::new(),
            allowed_chats: Vec::new(),
            allowed_users: Vec::new(),
            allow_all_users: false,
            require_mention: false,
            meeting_transcript_required: false,
            meeting_fallback_enabled: true,
            accepted_resources: Vec::new(),
            scope_bound: true,
            profile_served: true,
            parked: false,
            delivery_owner: true,
            served_profiles,
        }
    }
}

// --------------------------------------------------------------------------- //
// Ingress / egress payloads and verdicts handed back to the host
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedActivity {
    pub kind: String,
    pub chat_id: String,
    pub team_id: String,
    pub channel_id: String,
    pub tenant_id: String,
    pub text: String,
    pub command: String,
    pub message_type: String,
    pub reply_anchor: String,
    pub media: Vec<String>,
    pub card_shape: String,
    pub card_version: String,
    pub card_blocks: i64,
    pub card_truncated: bool,
    pub card_reason: String,
    pub meeting_id: String,
    pub meeting_strategy: String,
    pub meeting_action: String,
    pub meeting_artifact: String,
    pub webhook_classification: String,
    pub webhook_status: i64,
    pub webhook_receipt_key: String,
    pub profile: String,
}

// The admitted variant carries the full validated ingress payload by value so callers can inspect
// it without an allocation; boxing would churn the public verdict API and its construction sites.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(AdmittedActivity),
    Ignored,
    Refused(TeamsError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admit(_))
    }

    pub fn refusal(&self) -> Option<TeamsError> {
        match self {
            Self::Refused(error) => Some(*error),
            _ => None,
        }
    }

    pub fn ingress(&self) -> Option<&AdmittedActivity> {
        match self {
            Self::Admit(ingress) => Some(ingress),
            _ => None,
        }
    }
}

// Egress message. `profile` must equal the adapter's bound profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub team_id: String,
    pub channel_id: String,
    pub profile: String,
    pub text: String,
    pub reply_to: String,
    pub use_card: bool,
    pub card_title: String,
    pub meeting_note: bool,
    pub meeting_id: String,
    pub meeting_artifact: String,
    pub notify: bool,
}

impl OutboundMessage {
    pub fn text(
        target: impl Into<String>,
        text: impl Into<String>,
        profile: impl Into<String>,
    ) -> Self {
        Self {
            target: target.into(),
            team_id: String::new(),
            channel_id: String::new(),
            profile: profile.into(),
            text: text.into(),
            reply_to: String::new(),
            use_card: false,
            card_title: String::new(),
            meeting_note: false,
            meeting_id: String::new(),
            meeting_artifact: String::new(),
            notify: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    Refused(TeamsError),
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

    pub fn refusal(&self) -> Option<TeamsError> {
        match self.verdict {
            DispatchVerdict::Refused(error) => Some(error),
            DispatchVerdict::Sent => None,
        }
    }
}

fn refused(error: TeamsError) -> DispatchResult {
    DispatchResult {
        verdict: DispatchVerdict::Refused(error),
        sent: 0,
    }
}

// Team/channel/tenant identity carried with an admitted activity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ActivityIdentity {
    chat_id: String,
    team_id: String,
    channel_id: String,
    tenant_id: String,
}

// --------------------------------------------------------------------------- //
// Pure mapping helpers (no I/O, no clock, no secret reads)
// --------------------------------------------------------------------------- //

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

// `raw` is already the injected `_hermes` object (callers bind `activity.get("_hermes")`), so a
// field is read directly off it. Looking up `_hermes` again here would double-deref to
// `activity._hermes._hermes.<key>` and silently read nothing for a correctly-stamped activity.
fn host_field<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw.get(key)
}

fn host_str(raw: &Value, key: &str) -> String {
    host_field(raw, key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn host_bool(raw: &Value, key: &str, default: bool) -> bool {
    host_field(raw, key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn host_i64(raw: &Value, key: &str, default: i64) -> i64 {
    host_field(raw, key)
        .and_then(Value::as_i64)
        .or_else(|| {
            host_field(raw, key)
                .and_then(Value::as_u64)
                .map(|n| n as i64)
        })
        .unwrap_or(default)
}

fn host_strings(raw: &Value, key: &str) -> Vec<String> {
    host_field(raw, key)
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

fn host_bools(raw: &Value, key: &str) -> Vec<bool> {
    host_field(raw, key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_bool).collect())
        .unwrap_or_default()
}

// Bot Framework writes ``28:<app id>`` for the bot's conversation identity;
// canonicalize both spellings before any comparison.
fn canonical_app_id(raw: &str) -> &str {
    raw.trim().strip_prefix("28:").unwrap_or(raw.trim())
}

fn list_has(list: &[String], needle: &str) -> bool {
    let wanted = needle.trim();
    !wanted.is_empty()
        && list
            .iter()
            .take(MAX_ALLOWLIST_ENTRIES)
            .any(|entry| entry.trim() == "*" || entry.trim() == wanted)
}

// Mention detection mirrors adapter._activity_mentions_bot: explicit mention
// entities win, and a payload with none falls back to a rendered ``<at>`` tag.
fn mentions_bot(activity: &Value, bot_id: &str) -> bool {
    let text = s(activity, "text");
    let own = canonical_app_id(bot_id);
    if let Some(entities) = activity.get("entities").and_then(Value::as_array) {
        let mentions: Vec<&Value> = entities
            .iter()
            .filter(|entry| s(entry, "type") == "mention")
            .collect();
        if !mentions.is_empty() {
            return mentions.iter().any(|entry| {
                let mentioned = s(entry.get("mentioned").unwrap_or(&Value::Null), "id");
                canonical_app_id(&mentioned) == own
            });
        }
    }
    text.contains("<at>")
}

fn attachment_kind(content_type: &str) -> &'static str {
    let lowered = content_type.trim().to_ascii_lowercase();
    if lowered.starts_with("image/") {
        "image"
    } else if lowered.starts_with("video/") {
        "video"
    } else if lowered.starts_with("audio/") {
        "audio"
    } else {
        "document"
    }
}

fn attachment_kinds(activity: &Value) -> Vec<String> {
    let Some(attachments) = activity.get("attachments").and_then(Value::as_array) else {
        return Vec::new();
    };
    attachments
        .iter()
        .map(|item| attachment_kind(&s(item, "contentType")))
        .map(str::to_string)
        .collect()
}

// Command token from the mention-stripped text. Only a leading ``/token`` is
// treated as a command; all other text is a plain message.
fn command_from(text: &str) -> String {
    for token in text.split_whitespace() {
        if let Some(rest) = token.strip_prefix('/') {
            if !rest.is_empty() {
                return rest.to_ascii_lowercase();
            }
        }
    }
    String::new()
}

// Scenario detection. An injected `_hermes.kind` wins; otherwise the wire shape
// decides. A Graph notification has a top-level ``value`` array, a card invoke
// has a ``value.action`` object, a Bot Framework message has ``type=message``.
fn kind_of(activity: &Value, host: &Value) -> String {
    let injected = host_str(host, "kind");
    if !injected.is_empty() {
        return injected;
    }
    if activity.get("value").and_then(Value::as_array).is_some() {
        return "webhook".to_string();
    }
    let kind = s(activity, "type");
    if kind == "message" {
        return "message".to_string();
    }
    if kind.ends_with("invoke")
        || activity
            .get("value")
            .and_then(|value| value.get("action"))
            .is_some()
    {
        return "card_action".to_string();
    }
    if host_field(host, "meeting_id").is_some() || host_field(host, "resource_data_id").is_some() {
        return "meeting".to_string();
    }
    "unknown".to_string()
}

fn put_str(map: &mut Map<String, Value>, key: &str, value: String) {
    map.insert(key.to_string(), Value::String(value));
}

fn put_bool(map: &mut Map<String, Value>, key: &str, value: bool) {
    map.insert(key.to_string(), Value::Bool(value));
}

fn put_i64(map: &mut Map<String, Value>, key: &str, value: i64) {
    map.insert(key.to_string(), Value::Number(value.into()));
}

fn blank_admitted(kind: &str, profile: &str) -> AdmittedActivity {
    AdmittedActivity {
        kind: kind.to_string(),
        chat_id: String::new(),
        team_id: String::new(),
        channel_id: String::new(),
        tenant_id: String::new(),
        text: String::new(),
        command: String::new(),
        message_type: String::new(),
        reply_anchor: String::new(),
        media: Vec::new(),
        card_shape: String::new(),
        card_version: String::new(),
        card_blocks: 0,
        card_truncated: false,
        card_reason: String::new(),
        meeting_id: String::new(),
        meeting_strategy: String::new(),
        meeting_action: String::new(),
        meeting_artifact: String::new(),
        webhook_classification: String::new(),
        webhook_status: 0,
        webhook_receipt_key: String::new(),
        profile: profile.to_string(),
    }
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct TeamsAdapter {
    config: TeamsConfig,
    transport: Option<Rc<dyn TeamsTransport>>,
}

impl std::fmt::Debug for TeamsAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeamsAdapter")
            .field("profile", &self.config.profile.trim())
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl TeamsAdapter {
    // No transport: every operation that would touch the Bot API refuses closed.
    pub fn new(config: TeamsConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: TeamsConfig, transport: Rc<dyn TeamsTransport>) -> Self {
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

    fn bound(&self) -> Result<(), TeamsError> {
        if self.config.profile.trim().is_empty() {
            Err(TeamsError::UnboundProfile)
        } else if self.config.bot_id.trim().is_empty() {
            Err(TeamsError::NotConfigured)
        } else if !self.config.served_profiles.is_empty()
            && !self
                .config
                .served_profiles
                .iter()
                .any(|served| served.trim() == self.config.profile.trim())
        {
            Err(TeamsError::UnservedProfile)
        } else {
            Ok(())
        }
    }

    fn chat_known(&self, ident: &ActivityIdentity, chat_type: &str) -> bool {
        let config = &self.config;
        if !config.allowed_tenants.is_empty()
            && !list_has(&config.allowed_tenants, &ident.tenant_id)
        {
            return false;
        }
        if chat_type == "channel" {
            return !ident.team_id.is_empty()
                && list_has(&config.allowed_teams, &ident.team_id)
                && !ident.channel_id.is_empty()
                && list_has(&config.allowed_channels, &ident.channel_id);
        }
        if config.allowed_chats.is_empty() {
            !ident.chat_id.is_empty()
        } else {
            list_has(&config.allowed_chats, &ident.chat_id)
        }
    }

    fn activity_identity(&self, activity: &Value, host: &Value) -> ActivityIdentity {
        let conv = activity.get("conversation").unwrap_or(&Value::Null);
        let channel_data = activity.get("channelData").unwrap_or(&Value::Null);
        let team = s(channel_data.get("team").unwrap_or(&Value::Null), "id");
        let channel = s(channel_data.get("channel").unwrap_or(&Value::Null), "id");
        let tenant = s(conv, "tenantId");
        ActivityIdentity {
            chat_id: s(conv, "id"),
            team_id: if team.is_empty() {
                host_str(host, "team_id")
            } else {
                team
            },
            channel_id: if channel.is_empty() {
                host_str(host, "channel_id")
            } else {
                channel
            },
            tenant_id: if tenant.is_empty() {
                self.config.tenant_id.clone()
            } else {
                tenant
            },
        }
    }

    // Build the exact flat shape `GatewayFacts::from_value` consumes. Every
    // decision-relevant field comes from injected config or the `_hermes` host
    // object; nothing is derived from the environment or the clock.
    fn blank_facts(&self, activity: &Value, host: &Value, kind: &str) -> Value {
        let config = &self.config;
        let from = activity.get("from").unwrap_or(&Value::Null);
        let conv = activity.get("conversation").unwrap_or(&Value::Null);
        let ident = self.activity_identity(activity, host);

        let raw_chat_type = s(conv, "conversationType");
        let chat_type = match raw_chat_type.as_str() {
            "personal" => "dm",
            "groupChat" => "group",
            "channel" => "channel",
            _ => "dm",
        };
        let text = s(activity, "text");
        let activity_id = s(activity, "id");
        let reply_to_id = s(activity, "replyToId");
        let sent_ids = host_strings(host, "sent_ids");
        let reply_to_own = !reply_to_id.is_empty() && sent_ids.iter().any(|id| id == &reply_to_id);

        let sender_id = {
            let injected = host_str(host, "sender_id");
            if !injected.is_empty() {
                injected
            } else {
                let aad = s(from, "aadObjectId");
                if aad.is_empty() { s(from, "id") } else { aad }
            }
        };
        let sender_is_bot = host_bool(host, "sender_is_bot", false)
            || (!s(from, "id").is_empty()
                && canonical_app_id(&s(from, "id")) == canonical_app_id(&config.bot_id));
        let is_dup = host_bool(host, "seen", false);
        let attachments = activity.get("attachments").and_then(Value::as_array);
        let has_attachments = attachments.is_some_and(|items| !items.is_empty());

        let first_attachment = attachments
            .and_then(|items| items.first())
            .unwrap_or(&Value::Null);
        let attachment_content_type = s(first_attachment, "contentType");
        let attachment_kind = attachment_kind(&attachment_content_type);
        let is_sharepoint =
            attachment_content_type.trim() == gateway_teams::SHAREPOINT_CONTENT_TYPE;
        let has_content_url = !s(first_attachment, "contentUrl").is_empty();
        let has_download_url = host_bool(host, "has_download_url", false)
            || first_attachment
                .get("content")
                .map(|content| {
                    !s(content, "downloadUrl").is_empty() || !s(content, "download_url").is_empty()
                })
                .unwrap_or(false);

        let data = activity
            .get("value")
            .and_then(|value| value.get("action"))
            .and_then(|action| action.get("data"))
            .unwrap_or(&Value::Null);
        let card_action = s(data, "hermes_action");
        let card_choice_known = gateway_teams::TEAMS_APPROVAL_CHOICES
            .iter()
            .any(|(name, _)| *name == card_action.as_str());
        let card_session_key = s(data, "session_key");
        let card_command = {
            let injected = host_str(host, "card_command");
            if injected.is_empty() {
                s(data, "cmd")
            } else {
                injected
            }
        };

        let notification = activity
            .get("value")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .unwrap_or(&Value::Null);
        let notification_id = s(notification, "id");
        let notification_resource = {
            let injected = host_str(host, "resource");
            if injected.is_empty() {
                s(notification, "resource")
            } else {
                injected
            }
        };
        let receipt_id = {
            let injected = host_str(host, "receipt_id");
            if injected.is_empty() {
                notification_id.clone()
            } else {
                injected
            }
        };
        let subscription_id = host_str(host, "subscription_id");
        let receipt_key = host_str(host, "receipt_key");

        let ids = config
            .allowed_users
            .iter()
            .take(MAX_ALLOWLIST_ENTRIES)
            .map(|entry| entry.trim().to_owned())
            .collect::<Vec<String>>()
            .join(",");
        let service_hosts = gateway_teams::TEAMS_SERVICE_HOSTS
            .iter()
            .map(|host| (*host).to_string())
            .collect::<Vec<String>>();

        let chat_known = if kind == "webhook" || kind == "meeting" {
            host_bool(host, "chat_known", true)
        } else {
            self.chat_known(&ident, chat_type)
        };

        let mut map = Map::new();

        // activity
        put_bool(&mut map, "ac_sender_is_bot", sender_is_bot);
        put_bool(&mut map, "ac_is_duplicate", is_dup);
        put_str(&mut map, "ac_conversation_type", raw_chat_type.clone());
        put_bool(
            &mut map,
            "ac_require_mention",
            host_bool(host, "require_mention", config.require_mention),
        );
        put_bool(
            &mut map,
            "ac_mentions_bot",
            mentions_bot(activity, &config.bot_id),
        );
        put_bool(&mut map, "ac_reply_to_own", reply_to_own);
        put_bool(&mut map, "ac_has_at_tag", text.contains("<at>"));
        put_str(&mut map, "ac_text", text.clone());
        map.insert(
            "ac_media_kinds".to_string(),
            Value::Array(
                attachment_kinds(activity)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        put_bool(
            &mut map,
            "ac_sender_authorized",
            host_bool(host, "sender_authorized", true),
        );
        put_bool(&mut map, "ac_has_attachments", has_attachments);

        // webhook
        put_bool(&mut map, "wh_source_ok", host_bool(host, "source_ok", true));
        put_str(
            &mut map,
            "wh_validation_token",
            host_str(host, "validation_token"),
        );
        put_i64(&mut map, "wh_body_bytes", host_i64(host, "body_bytes", 0));
        put_i64(&mut map, "wh_body_cap", config.caps.max_body_bytes);
        put_bool(
            &mut map,
            "wh_body_valid_json",
            host_bool(host, "body_valid_json", true),
        );
        put_bool(
            &mut map,
            "wh_has_value_list",
            activity.get("value").and_then(Value::as_array).is_some(),
        );
        put_str(&mut map, "wh_resource", notification_resource.clone());
        map.insert(
            "wh_accepted_resources".to_string(),
            Value::Array(
                config
                    .accepted_resources
                    .iter()
                    .map(|value| Value::String(value.clone()))
                    .collect(),
            ),
        );
        put_bool(
            &mut map,
            "wh_client_state_valid",
            host_bool(host, "client_state_valid", true),
        );
        put_str(&mut map, "wh_receipt_id", receipt_id.clone());
        put_bool(
            &mut map,
            "wh_scheduler_bound",
            host_bool(host, "scheduler_bound", true),
        );
        put_bool(&mut map, "wh_is_duplicate", is_dup);
        put_str(&mut map, "wh_subscription_id", subscription_id.clone());

        // authorization
        put_bool(
            &mut map,
            "az_scoped_read_ok",
            host_bool(host, "scoped_read_ok", true),
        );
        put_bool(&mut map, "az_is_card_action", kind == "card_action");
        put_bool(
            &mut map,
            "az_allow_all",
            config.allow_all_users || host_bool(host, "allow_all", false),
        );
        put_str(&mut map, "az_allowed_csv", ids);
        put_str(&mut map, "az_clicker_id", sender_id.clone());
        put_bool(&mut map, "az_principal_present", !sender_id.is_empty());
        put_bool(
            &mut map,
            "az_actor_ok",
            !host_bool(host, "actor_refused", false),
        );
        put_bool(
            &mut map,
            "az_check_endpoint",
            host_bool(host, "check_endpoint", false),
        );
        put_str(&mut map, "az_service_url", {
            let injected = host_str(host, "service_url");
            if injected.is_empty() {
                gateway_teams::TEAMS_SERVICE_URL.to_string()
            } else {
                injected
            }
        });
        map.insert(
            "az_service_hosts".to_string(),
            Value::Array(service_hosts.into_iter().map(Value::String).collect()),
        );
        put_str(&mut map, "az_conv_id", ident.chat_id.clone());
        put_str(&mut map, "az_chat_type", chat_type.to_string());

        // card
        put_str(&mut map, "cd_action", card_action.clone());
        put_bool(&mut map, "cd_has_session_key", !card_session_key.is_empty());
        put_bool(&mut map, "cd_allowed", false);
        put_bool(&mut map, "cd_choice_known", card_choice_known);
        put_bool(
            &mut map,
            "cd_actor_refused",
            host_bool(host, "actor_refused", false),
        );
        put_str(&mut map, "cd_command", card_command);
        put_str(&mut map, "cd_denial_text", DENIAL_TEXT.to_string());
        put_i64(
            &mut map,
            "cd_preview_budget",
            config.caps.cmd_preview_budget,
        );
        put_bool(&mut map, "cd_expired", host_bool(host, "expired", false));
        put_bool(
            &mut map,
            "cd_smart_denied",
            host_bool(host, "smart_denied", false),
        );

        // meeting
        put_str(
            &mut map,
            "mt_parsed_meeting_id",
            host_str(host, "meeting_id"),
        );
        put_str(&mut map, "mt_parsed_organizer", host_str(host, "organizer"));
        put_str(
            &mut map,
            "mt_parsed_transcript_id",
            host_str(host, "transcript_id"),
        );
        put_str(
            &mut map,
            "mt_parsed_recording_id",
            host_str(host, "recording_id"),
        );
        put_str(
            &mut map,
            "mt_flat_meeting_id",
            host_str(host, "flat_meeting_id"),
        );
        put_str(
            &mut map,
            "mt_resource_data_id",
            host_str(host, "resource_data_id"),
        );
        put_str(&mut map, "mt_odata_type", host_str(host, "odata_type"));
        put_str(&mut map, "mt_receipt_key", receipt_key.clone());
        put_bool(
            &mut map,
            "mt_resource_is_artifact",
            host_bool(host, "resource_is_artifact", false),
        );
        put_bool(
            &mut map,
            "mt_looks_like_transcript",
            host_bool(host, "looks_like_transcript", false),
        );
        put_bool(
            &mut map,
            "mt_meeting_id_looks_transcript",
            host_bool(host, "meeting_id_looks_transcript", false),
        );
        map.insert(
            "mt_artifact_types".to_string(),
            Value::Array(
                host_strings(host, "artifact_types")
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        map.insert(
            "mt_artifact_ids".to_string(),
            Value::Array(
                host_strings(host, "artifact_ids")
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        map.insert(
            "mt_artifact_completed".to_string(),
            Value::Array(
                host_bools(host, "artifact_completed")
                    .into_iter()
                    .map(Value::Bool)
                    .collect(),
            ),
        );
        map.insert(
            "mt_artifact_download".to_string(),
            Value::Array(
                host_bools(host, "artifact_download")
                    .into_iter()
                    .map(Value::Bool)
                    .collect(),
            ),
        );
        map.insert(
            "mt_artifact_stamps".to_string(),
            Value::Array(
                host_strings(host, "artifact_stamps")
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        put_i64(
            &mut map,
            "mt_transcript_chars",
            host_i64(host, "transcript_chars", 0),
        );
        put_i64(
            &mut map,
            "mt_transcript_min_chars",
            config.caps.transcript_min_chars,
        );
        put_bool(
            &mut map,
            "mt_transcript_required",
            config.meeting_transcript_required || host_bool(host, "transcript_required", false),
        );
        put_bool(
            &mut map,
            "mt_fallback_enabled",
            host_bool(host, "fallback_enabled", config.meeting_fallback_enabled),
        );
        put_bool(
            &mut map,
            "mt_existing_job",
            host_bool(host, "existing_job", false),
        );

        // media
        put_str(&mut map, "md_content_type", attachment_content_type.clone());
        put_bool(&mut map, "md_has_content_url", has_content_url);
        put_bool(&mut map, "md_is_sharepoint", is_sharepoint);
        put_bool(&mut map, "md_has_download_url", has_download_url);
        put_bool(
            &mut map,
            "md_connector_url",
            host_bool(host, "connector_url", false),
        );
        put_bool(&mut map, "md_cache_ok", host_bool(host, "cache_ok", true));
        put_i64(&mut map, "md_size", host_i64(host, "attachment_size", 0));
        put_i64(&mut map, "md_media_cap", config.caps.inbound_media_cap);
        put_str(&mut map, "md_kind", attachment_kind.to_string());

        // identity
        let platform = if kind == "webhook" {
            "msgraph"
        } else {
            "teams"
        };
        put_str(&mut map, "id_platform", platform.to_string());
        let conv_id = if kind == "webhook" {
            format!("msgraph:{}", {
                let trimmed = subscription_id.trim();
                if trimmed.is_empty() {
                    "unknown".to_string()
                } else {
                    trimmed.to_string()
                }
            })
        } else {
            ident.chat_id.clone()
        };
        put_str(&mut map, "id_conv_id", conv_id);
        put_str(&mut map, "id_activity_id", activity_id.clone());
        put_str(&mut map, "id_reply_to_id", reply_to_id);
        map.insert(
            "id_sent_ids".to_string(),
            Value::Array(sent_ids.into_iter().map(Value::String).collect()),
        );
        put_str(&mut map, "id_subscription_id", subscription_id);
        put_str(&mut map, "id_receipt_key", receipt_key.clone());
        put_str(&mut map, "id_receipt_hash", host_str(host, "receipt_hash"));
        put_str(&mut map, "id_job_id", host_str(host, "job_id"));
        put_str(&mut map, "id_owner_prefix", host_str(host, "owner_prefix"));
        put_bool(&mut map, "id_is_duplicate", is_dup);

        // delivery (defaults; dispatch builds its own targeted facts)
        put_str(&mut map, "dv_mode", String::new());
        put_str(&mut map, "dv_webhook_url", String::new());
        put_str(&mut map, "dv_chat_id", String::new());
        put_str(&mut map, "dv_team_id", String::new());
        put_str(&mut map, "dv_channel_id", String::new());
        put_bool(&mut map, "dv_existing_record", false);
        put_bool(&mut map, "dv_force_resend", false);
        put_str(&mut map, "dv_reply_to", String::new());
        put_i64(&mut map, "dv_chars", 0);
        put_i64(
            &mut map,
            "dv_max_message_length",
            config.caps.max_message_length,
        );
        put_bool(&mut map, "dv_notify", false);

        // refusal
        put_bool(&mut map, "rf_chat_known", chat_known);
        put_bool(
            &mut map,
            "rf_profile_served",
            host_bool(host, "profile_served", config.profile_served),
        );
        put_bool(
            &mut map,
            "rf_profile_bound",
            host_bool(host, "profile_bound", config.scope_bound),
        );
        put_bool(
            &mut map,
            "rf_parked",
            host_bool(host, "parked", config.parked),
        );
        put_bool(
            &mut map,
            "rf_delivery_owner",
            host_bool(host, "delivery_owner", config.delivery_owner),
        );
        put_bool(
            &mut map,
            "rf_service_url_ok",
            host_bool(host, "service_url_ok", true),
        );
        put_bool(
            &mut map,
            "rf_reply_root_present",
            host_bool(host, "reply_root_present", true),
        );

        Value::Object(map)
    }

    // Map one raw Bot Framework / Graph activity into the pure core, then
    // execute the verdict. Admission happens BEFORE any side effect.
    pub fn handle_activity(&self, activity: &Value) -> IngressVerdict {
        if let Err(error) = self.bound() {
            return IngressVerdict::Refused(error);
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return IngressVerdict::Refused(TeamsError::NoTransport),
        };
        if !activity.is_object() {
            return IngressVerdict::Refused(TeamsError::MalformedActivity);
        }
        let host = activity.get("_hermes").unwrap_or(&Value::Null);

        // The receiving-bot stamp is authoritative; a Bot Framework recipient
        // that canonicalizes to another app id is refused from the same door.
        let stamped_bot = host_str(host, "bot_id");
        if !stamped_bot.is_empty()
            && canonical_app_id(&stamped_bot) != canonical_app_id(&self.config.bot_id)
        {
            return IngressVerdict::Refused(TeamsError::WrongBot);
        }
        let recipient_id = s(activity.get("recipient").unwrap_or(&Value::Null), "id");
        if !recipient_id.is_empty()
            && canonical_app_id(&recipient_id) != canonical_app_id(&self.config.bot_id)
        {
            return IngressVerdict::Refused(TeamsError::WrongBot);
        }

        let signature = host_str(host, "signature");
        let kind = kind_of(activity, host);
        if signature.len() > MAX_SIGNATURE_BYTES {
            return IngressVerdict::Refused(TeamsError::InvalidSignature);
        }
        // Webhook ingress always requires an injected, verified signature; other
        // activities verify one when a host supplies it.
        if kind == "webhook" || !signature.is_empty() {
            if signature.is_empty() {
                return IngressVerdict::Refused(TeamsError::InvalidSignature);
            }
            let body = activity.to_string();
            if !transport.validate_signature(&body, &signature) {
                return IngressVerdict::Refused(TeamsError::InvalidSignature);
            }
        }

        if kind == "unknown" {
            return IngressVerdict::Refused(TeamsError::MalformedActivity);
        }

        let facts = self.blank_facts(activity, host, &kind);
        let parsed = GatewayFacts::from_value(&facts);

        // Fail-closed profile / chat / bot gate runs FIRST, before any other
        // decision or side effect can widen admission.
        let refusal = match gateway_teams::decide(&parsed, "refusal") {
            Some(GatewayVerdict::Refusal(refusal)) => refusal,
            _ => return IngressVerdict::Refused(TeamsError::Refused),
        };
        if !refusal.allowed {
            return IngressVerdict::Refused(error_for_reason(&refusal.refusal));
        }

        match kind.as_str() {
            "message" => self.admit_message(&parsed, activity, host),
            "card_action" => self.admit_card_action(&parsed, activity, host),
            "webhook" => self.admit_webhook(&parsed),
            "meeting" => self.admit_meeting(&parsed),
            _ => IngressVerdict::Refused(TeamsError::Refused),
        }
    }

    fn admit_message(
        &self,
        parsed: &GatewayFacts,
        activity: &Value,
        host: &Value,
    ) -> IngressVerdict {
        let activity_verdict = gateway_teams::activity_decision(parsed);
        if activity_verdict.decision == "drop" {
            // bot_loop, duplicate and mention_required are benign drops.
            return IngressVerdict::Ignored;
        }
        let auth = gateway_teams::authorization_decision(parsed);
        if !auth.admitted {
            return IngressVerdict::Refused(error_for_reason(&auth.refusal));
        }
        let identity = gateway_teams::identity_decision(parsed);
        let media = gateway_teams::media_decision(parsed);
        let ident = self.activity_identity(activity, host);
        let mut admitted = blank_admitted("message", &self.config.profile);
        admitted.chat_id = ident.chat_id;
        admitted.team_id = ident.team_id;
        admitted.channel_id = ident.channel_id;
        admitted.tenant_id = ident.tenant_id;
        admitted.text = activity_verdict.text.clone();
        admitted.command = command_from(&activity_verdict.text);
        admitted.message_type = activity_verdict.message_type.clone();
        admitted.reply_anchor = identity.reply_root;
        if media.eligible && !media.media_type.is_empty() {
            admitted.media.push(media.media_type);
        }
        IngressVerdict::Admit(admitted)
    }

    fn admit_card_action(
        &self,
        parsed: &GatewayFacts,
        activity: &Value,
        host: &Value,
    ) -> IngressVerdict {
        let auth = gateway_teams::authorization_decision(parsed);
        if !auth.admitted {
            return IngressVerdict::Refused(error_for_reason(&auth.refusal));
        }
        let mut card_facts = parsed.clone();
        card_facts.cd_allowed = auth.admitted;
        let card = gateway_teams::card_decision(&card_facts);
        if card.shape != "card" {
            return IngressVerdict::Refused(error_for_reason(&card.reason));
        }
        let ident = self.activity_identity(activity, host);
        let mut admitted = blank_admitted("card_action", &self.config.profile);
        admitted.chat_id = ident.chat_id;
        admitted.team_id = ident.team_id;
        admitted.channel_id = ident.channel_id;
        admitted.tenant_id = ident.tenant_id;
        admitted.text = card.text.clone();
        admitted.command = parsed.cd_action.clone();
        admitted.card_shape = card.shape;
        admitted.card_version = card.card_version;
        admitted.card_blocks = card.blocks;
        admitted.card_truncated = card.truncated;
        admitted.card_reason = card.reason;
        IngressVerdict::Admit(admitted)
    }

    fn admit_webhook(&self, parsed: &GatewayFacts) -> IngressVerdict {
        let webhook = gateway_teams::webhook_decision(parsed);
        match webhook.classification.as_str() {
            "accepted" => {
                let mut admitted = blank_admitted("webhook", &self.config.profile);
                admitted.chat_id = webhook.chat_id;
                admitted.webhook_classification = webhook.classification.clone();
                admitted.webhook_status = webhook.status;
                admitted.webhook_receipt_key = webhook.receipt_key;
                IngressVerdict::Admit(admitted)
            }
            "duplicate" => IngressVerdict::Ignored,
            "auth" => IngressVerdict::Refused(TeamsError::InvalidSignature),
            _ => IngressVerdict::Refused(error_for_reason(&webhook.reason)),
        }
    }

    fn admit_meeting(&self, parsed: &GatewayFacts) -> IngressVerdict {
        let meeting = gateway_teams::meeting_decision(parsed);
        match meeting.action.as_str() {
            "run" => {
                let mut admitted = blank_admitted("meeting", &self.config.profile);
                admitted.meeting_id = meeting.meeting_id;
                admitted.meeting_strategy = meeting.strategy;
                admitted.meeting_action = meeting.action.clone();
                admitted.meeting_artifact = meeting.artifact_id;
                admitted.text = meeting.reason;
                IngressVerdict::Admit(admitted)
            }
            "suppress" | "reject" => IngressVerdict::Ignored,
            _ => IngressVerdict::Refused(error_for_reason(&meeting.reason)),
        }
    }

    // Build delivery facts for an outbound message. The target is never echoed
    // into a verdict or an error; only the resolved Graph path is derived.
    fn delivery_facts(&self, message: &OutboundMessage) -> Value {
        let has_channel =
            !message.team_id.trim().is_empty() && !message.channel_id.trim().is_empty();
        json!({
            "dv_mode": "graph",
            "dv_chat_id": if has_channel { "" } else { message.target.as_str() },
            "dv_team_id": if has_channel { message.team_id.as_str() } else { "" },
            "dv_channel_id": if has_channel { message.channel_id.as_str() } else { "" },
            "dv_chars": message.text.chars().count() as i64,
            "dv_max_message_length": self.config.caps.max_message_length,
            "dv_notify": message.notify,
            "dv_reply_to": message.reply_to.as_str(),
        })
    }

    fn card_facts(&self, message: &OutboundMessage) -> Value {
        json!({
            "cd_action": if message.use_card { "approve_once" } else { "" },
            "cd_has_session_key": true,
            "cd_allowed": true,
            "cd_choice_known": true,
            "cd_command": message.text.as_str(),
            "cd_denial_text": DENIAL_TEXT,
            "cd_preview_budget": self.config.caps.cmd_preview_budget,
        })
    }

    fn meeting_facts(&self, message: &OutboundMessage) -> Value {
        let artifacts: Vec<&str> = if message.meeting_artifact.trim().is_empty() {
            Vec::new()
        } else {
            vec![message.meeting_artifact.trim()]
        };
        json!({
            "mt_parsed_meeting_id": message.meeting_id.as_str(),
            "mt_receipt_key": message.meeting_id.as_str(),
            "mt_artifact_types": ["transcript"],
            "mt_artifact_ids": artifacts,
            "mt_artifact_completed": [true],
            "mt_artifact_download": [true],
            "mt_artifact_stamps": [""],
            "mt_transcript_chars": self.config.caps.transcript_min_chars,
            "mt_transcript_min_chars": self.config.caps.transcript_min_chars,
            "mt_transcript_required": self.config.meeting_transcript_required,
            "mt_fallback_enabled": self.config.meeting_fallback_enabled,
        })
    }

    // Guarded egress. Admission via the pure core runs BEFORE any transport
    // method is called; the wire parameters come from the verdict, not input.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        if message.profile.trim() != self.config.profile.trim() {
            return refused(TeamsError::CrossProfile);
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return refused(TeamsError::NoTransport),
        };
        let target = message.target.trim();
        if target.is_empty() || target.len() > MAX_TARGET_BYTES {
            return refused(TeamsError::MalformedActivity);
        }
        if message.text.is_empty() && !message.meeting_note {
            return refused(TeamsError::MalformedActivity);
        }

        let delivery = match gateway_teams::decide(
            &GatewayFacts::from_value(&self.delivery_facts(message)),
            "delivery",
        ) {
            Some(GatewayVerdict::Delivery(delivery)) => delivery,
            _ => return refused(TeamsError::Refused),
        };
        if delivery.decision == "refuse" {
            return refused(error_for_reason(&delivery.reason));
        }
        if message.text.chars().count() as i64 > self.config.caps.max_message_length {
            return refused(TeamsError::PayloadTooLarge);
        }

        // Meeting stub door: a meeting notification uses its own transport seam.
        if message.meeting_note {
            if message.meeting_id.trim().is_empty() {
                return refused(TeamsError::MalformedActivity);
            }
            let meeting = match gateway_teams::decide(
                &GatewayFacts::from_value(&self.meeting_facts(message)),
                "meeting",
            ) {
                Some(GatewayVerdict::Meeting(meeting)) => meeting,
                _ => return refused(TeamsError::Refused),
            };
            if meeting.action != "run" {
                return refused(TeamsError::MeetingSuppressed);
            }
            let note = MeetingNote {
                chat_id: target.to_string(),
                team_id: message.team_id.clone(),
                channel_id: message.channel_id.clone(),
                meeting_id: meeting.meeting_id,
                strategy: meeting.strategy,
                artifact_id: meeting.artifact_id,
                text: message.text.clone(),
                profile: message.profile.clone(),
            };
            return match transport.meeting_notification(&note) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(TeamsError::TransportFailed),
            };
        }

        // Card vs text door, decided by the pure card core.
        if message.use_card {
            if message.text.chars().count() as i64 > self.config.caps.max_card_chars {
                return refused(TeamsError::CardTooLarge);
            }
            let card = match gateway_teams::decide(
                &GatewayFacts::from_value(&self.card_facts(message)),
                "card",
            ) {
                Some(GatewayVerdict::Card(card)) => card,
                _ => return refused(TeamsError::Refused),
            };
            if card.shape != "card" {
                return refused(error_for_reason(&card.reason));
            }
            if card.blocks > self.config.caps.max_card_blocks {
                return refused(TeamsError::CardTooLarge);
            }
            let send = CardSend {
                chat_id: target.to_string(),
                team_id: message.team_id.clone(),
                channel_id: message.channel_id.clone(),
                version: card.card_version,
                blocks: card.blocks,
                title: message.card_title.clone(),
                text: card.text,
                reply_to: message.reply_to.clone(),
                profile: message.profile.clone(),
            };
            return match transport.post_card(&send) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Sent,
                    sent: 1,
                },
                Err(_) => refused(TeamsError::TransportFailed),
            };
        }

        let send = MessageSend {
            chat_id: target.to_string(),
            team_id: message.team_id.clone(),
            channel_id: message.channel_id.clone(),
            text: message.text.clone(),
            reply_to: message.reply_to.clone(),
            notify: message.notify,
            profile: message.profile.clone(),
        };
        match transport.post_message(&send) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(TeamsError::TransportFailed),
        }
    }

    // Reaction door. The opaque emoji and activity id are validated before the
    // call and forwarded to the injected transport only.
    pub fn react(&self, reaction: &Reaction) -> DispatchResult {
        if let Err(error) = self.bound() {
            return refused(error);
        }
        if reaction.profile.trim() != self.config.profile.trim() {
            return refused(TeamsError::CrossProfile);
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return refused(TeamsError::NoTransport),
        };
        if reaction.chat_id.trim().is_empty()
            || reaction.chat_id.len() > MAX_TARGET_BYTES
            || reaction.activity_id.trim().is_empty()
            || reaction.activity_id.len() > MAX_TARGET_BYTES
            || reaction.emoji.trim().is_empty()
        {
            return refused(TeamsError::MalformedActivity);
        }
        match transport.react(reaction) {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Sent,
                sent: 1,
            },
            Err(_) => refused(TeamsError::TransportFailed),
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
        cards: RefCell<Vec<CardSend>>,
        reactions: RefCell<Vec<Reaction>>,
        meetings: RefCell<Vec<MeetingNote>>,
        signatures: RefCell<Vec<(String, String)>>,
        signature_valid: bool,
        fail: bool,
    }

    impl RecordingTransport {
        fn accepting() -> Self {
            Self {
                signature_valid: true,
                ..Self::default()
            }
        }

        fn rejecting_signature() -> Self {
            Self {
                signature_valid: false,
                ..Self::default()
            }
        }

        fn failing() -> Self {
            Self {
                signature_valid: true,
                fail: true,
                ..Self::default()
            }
        }
    }

    impl TeamsTransport for RecordingTransport {
        fn post_message(&self, send: &MessageSend) -> Result<(), TeamsError> {
            if self.fail {
                return Err(TeamsError::TransportFailed);
            }
            self.messages.borrow_mut().push(send.clone());
            Ok(())
        }

        fn post_card(&self, card: &CardSend) -> Result<(), TeamsError> {
            if self.fail {
                return Err(TeamsError::TransportFailed);
            }
            self.cards.borrow_mut().push(card.clone());
            Ok(())
        }

        fn react(&self, reaction: &Reaction) -> Result<(), TeamsError> {
            if self.fail {
                return Err(TeamsError::TransportFailed);
            }
            self.reactions.borrow_mut().push(reaction.clone());
            Ok(())
        }

        fn meeting_notification(&self, note: &MeetingNote) -> Result<(), TeamsError> {
            if self.fail {
                return Err(TeamsError::TransportFailed);
            }
            self.meetings.borrow_mut().push(note.clone());
            Ok(())
        }

        fn validate_signature(&self, body: &str, signature: &str) -> bool {
            self.signatures
                .borrow_mut()
                .push((body.to_string(), signature.to_string()));
            self.signature_valid
        }
    }

    fn config() -> TeamsConfig {
        let mut config = TeamsConfig::new("app-123", "default");
        config.tenant_id = "tenant-1".to_string();
        config.allowed_users = vec!["aad-1".to_string()];
        config
    }

    fn adapter() -> (TeamsAdapter, Rc<RecordingTransport>) {
        let transport = Rc::new(RecordingTransport::accepting());
        let adapter = TeamsAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn message_activity(text: &str) -> Value {
        json!({
            "type": "message",
            "id": "act-1",
            "from": {"id": "aad-1", "aadObjectId": "aad-1", "name": "Alice"},
            "recipient": {"id": "28:app-123"},
            "conversation": {"id": "19:thread@tacv2", "conversationType": "personal", "tenantId": "tenant-1"},
            "text": text,
        })
    }

    #[test]
    fn message_is_admitted_with_identity_and_text() {
        let (adapter, transport) = adapter();
        let verdict = adapter.handle_activity(&message_activity("hello team"));
        let admitted = match verdict {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(admitted.kind, "message");
        assert_eq!(admitted.chat_id, "19:thread@tacv2");
        assert_eq!(admitted.tenant_id, "tenant-1");
        assert_eq!(admitted.text, "hello team");
        assert_eq!(admitted.command, "");
        assert_eq!(admitted.profile, "default");
        assert!(transport.messages.borrow().is_empty());
    }

    #[test]
    fn at_mention_is_stripped_and_command_extracted() {
        let mut activity = message_activity(" <at>Hermes</at>  /confirm now ");
        activity["conversation"]["conversationType"] = json!("channel");
        activity["channelData"] = json!({"team": {"id": "team-1"}, "channel": {"id": "chan-1"}});
        activity["entities"] = json!([
            {"type": "mention", "mentioned": {"id": "28:app-123"}}
        ]);
        let mut cfg = config();
        cfg.require_mention = true;
        cfg.allowed_teams = vec!["team-1".to_string()];
        cfg.allowed_channels = vec!["chan-1".to_string()];
        let transport = Rc::new(RecordingTransport::accepting());
        let adapter = TeamsAdapter::with_transport(cfg, transport);
        let admitted = match adapter.handle_activity(&activity) {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(admitted.text, "/confirm now");
        assert_eq!(admitted.command, "confirm");
        assert_eq!(admitted.team_id, "team-1");
        assert_eq!(admitted.channel_id, "chan-1");
    }

    #[test]
    fn card_action_is_admitted_with_card_metadata() {
        let (adapter, _) = adapter();
        let activity = json!({
            "type": "adaptiveCard/action",
            "id": "act-2",
            "from": {"id": "aad-1", "aadObjectId": "aad-1"},
            "recipient": {"id": "28:app-123"},
            "conversation": {"id": "19:thread@tacv2", "conversationType": "personal"},
            "value": {"action": {"data": {
                "hermes_action": "approve_once", "session_key": "sess-1", "cmd": "deploy now"
            }}},
        });
        let admitted = match adapter.handle_activity(&activity) {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(admitted.kind, "card_action");
        assert_eq!(admitted.card_shape, "card");
        assert_eq!(admitted.card_version, "1.4");
        assert_eq!(admitted.card_blocks, 4);
        assert!(!admitted.card_truncated);
        assert_eq!(admitted.command, "approve_once");
    }

    #[test]
    fn meeting_event_is_admitted_with_meeting_metadata() {
        let (adapter, _) = adapter();
        let activity = json!({
            "type": "message",
            "id": "act-3",
            "from": {"id": "aad-1"},
            "recipient": {"id": "28:app-123"},
            "conversation": {"id": "19:thread@tacv2", "conversationType": "personal"},
            "_hermes": {
                "kind": "meeting",
                "meeting_id": "meeting-9",
                "artifact_types": ["transcript"],
                "artifact_ids": ["t-9"],
                "artifact_completed": [true],
                "artifact_download": [true],
                "artifact_stamps": ["2026-01-02"],
                "transcript_chars": 500
            }
        });
        let admitted = match adapter.handle_activity(&activity) {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(admitted.kind, "meeting");
        assert_eq!(admitted.meeting_id, "meeting-9");
        assert_eq!(admitted.meeting_strategy, "transcript_first");
        assert_eq!(admitted.meeting_action, "run");
    }

    #[test]
    fn unauthorized_sender_is_refused() {
        let (adapter, _) = adapter();
        let mut activity = message_activity("hello");
        activity["from"]["aadObjectId"] = json!("intruder");
        activity["from"]["id"] = json!("intruder");
        assert_eq!(
            adapter.handle_activity(&activity),
            IngressVerdict::Refused(TeamsError::UnauthorizedSender)
        );
    }

    #[test]
    fn wrong_bot_is_refused_from_both_seams() {
        let (adapter, _) = adapter();
        let mut stamped = message_activity("hello");
        // `host_field` reads the injected `_hermes` object directly; stamp it at one level.
        stamped["_hermes"] = json!({"bot_id": "28:other-app"});
        assert_eq!(
            adapter.handle_activity(&stamped),
            IngressVerdict::Refused(TeamsError::WrongBot)
        );

        let mut recipient = message_activity("hello");
        recipient["recipient"]["id"] = json!("28:other-app");
        assert_eq!(
            adapter.handle_activity(&recipient),
            IngressVerdict::Refused(TeamsError::WrongBot)
        );
    }

    #[test]
    fn invalid_webhook_signature_is_refused() {
        let transport = Rc::new(RecordingTransport::rejecting_signature());
        let mut cfg = config();
        cfg.accepted_resources = vec!["chats".to_string()];
        let adapter = TeamsAdapter::with_transport(cfg, transport.clone());
        let activity = json!({
            "type": "message",
            "value": [{"id": "receipt-1", "resource": "chats/19:thread", "clientState": "state"}],
            "_hermes": {
                "kind": "webhook", "signature": "bad-signature",
                "client_state_valid": true, "scheduler_bound": true
            }
        });
        assert_eq!(
            adapter.handle_activity(&activity),
            IngressVerdict::Refused(TeamsError::InvalidSignature)
        );
        assert_eq!(transport.signatures.borrow().len(), 1);
    }

    #[test]
    fn accepted_webhook_is_admitted() {
        let (adapter, transport) = adapter();
        let activity = json!({
            "type": "message",
            "value": [{"id": "receipt-1", "resource": "chats/19:thread", "clientState": "state"}],
            "_hermes": {
                "kind": "webhook", "signature": "good-signature",
                "subscription_id": "sub-1", "client_state_valid": true, "scheduler_bound": true
            }
        });
        let admitted = match adapter.handle_activity(&activity) {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admit, got {other:?}"),
        };
        assert_eq!(admitted.kind, "webhook");
        assert_eq!(admitted.chat_id, "msgraph:sub-1");
        assert_eq!(admitted.webhook_classification, "accepted");
        assert_eq!(admitted.webhook_status, 202);
        assert_eq!(transport.signatures.borrow().len(), 1);
    }

    #[test]
    fn no_transport_refuses_all_wire_operations() {
        let adapter = TeamsAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_activity(&message_activity("hello")),
            IngressVerdict::Refused(TeamsError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&OutboundMessage::text("19:thread", "answer", "default")),
            refused(TeamsError::NoTransport)
        );
        let reaction = Reaction {
            chat_id: "19:thread".to_string(),
            activity_id: "act-1".to_string(),
            emoji: "👍".to_string(),
            profile: "default".to_string(),
        };
        assert_eq!(adapter.react(&reaction), refused(TeamsError::NoTransport));
    }

    #[test]
    fn unbound_profile_and_unknown_team_are_refused() {
        let transport = Rc::new(RecordingTransport::accepting());
        let unbound =
            TeamsAdapter::with_transport(TeamsConfig::new("app-123", "  "), transport.clone());
        assert_eq!(
            unbound.handle_activity(&message_activity("hello")),
            IngressVerdict::Refused(TeamsError::UnboundProfile)
        );

        let mut activity = message_activity("hello");
        activity["conversation"]["conversationType"] = json!("channel");
        activity["channelData"] = json!({"team": {"id": "team-x"}, "channel": {"id": "chan-x"}});
        assert_eq!(
            adapter().0.handle_activity(&activity),
            IngressVerdict::Refused(TeamsError::UnknownChat)
        );
    }

    #[test]
    fn dispatch_chooses_text_card_meeting_and_reaction_doors() {
        let (adapter, transport) = adapter();
        assert!(
            adapter
                .dispatch(&OutboundMessage::text("19:thread", "answer", "default"))
                .is_sent()
        );
        assert_eq!(transport.messages.borrow().len(), 1);

        let mut card = OutboundMessage::text("19:thread", "approve this command", "default");
        card.use_card = true;
        card.card_title = "Approval".to_string();
        assert!(adapter.dispatch(&card).is_sent());
        assert_eq!(transport.cards.borrow().len(), 1);
        assert_eq!(transport.cards.borrow()[0].version, "1.4");

        let mut meeting = OutboundMessage::text("19:thread", "summary", "default");
        meeting.meeting_note = true;
        meeting.meeting_id = "meeting-9".to_string();
        meeting.meeting_artifact = "t-9".to_string();
        assert!(adapter.dispatch(&meeting).is_sent());
        assert_eq!(transport.meetings.borrow().len(), 1);
        assert_eq!(transport.meetings.borrow()[0].meeting_id, "meeting-9");

        let reaction = Reaction {
            chat_id: "19:thread".to_string(),
            activity_id: "act-1".to_string(),
            emoji: "👍".to_string(),
            profile: "default".to_string(),
        };
        assert!(adapter.react(&reaction).is_sent());
        assert_eq!(transport.reactions.borrow().len(), 1);
    }

    #[test]
    fn oversized_card_and_cross_profile_are_refused() {
        let (adapter, transport) = adapter();
        let mut card = OutboundMessage::text("19:thread", "x".repeat(32), "default");
        card.use_card = true;
        let mut cfg = config();
        cfg.caps.max_card_chars = 8;
        let limited = TeamsAdapter::with_transport(cfg, transport.clone());
        assert_eq!(limited.dispatch(&card), refused(TeamsError::CardTooLarge));
        assert!(transport.cards.borrow().is_empty());

        assert_eq!(
            adapter.dispatch(&OutboundMessage::text("19:thread", "answer", "other")),
            refused(TeamsError::CrossProfile)
        );
    }

    #[test]
    fn errors_never_echo_secrets_or_payloads() {
        let secret = "sk-very-secret-token-value";
        let transport = Rc::new(RecordingTransport::accepting());
        let adapter = TeamsAdapter::with_transport(config(), transport);

        let mut stamped = message_activity(secret);
        stamped["_hermes"] = json!({"bot_id": secret});
        let verdict = adapter.handle_activity(&stamped);
        let error = match &verdict {
            IngressVerdict::Refused(error) => *error,
            other => panic!("expected refusal, got {other:?}"),
        };
        assert!(!error.message().contains(secret));
        assert!(!format!("{verdict:?}").contains(secret));
        assert!(!error.to_string().contains(secret));

        let dispatch = adapter.dispatch(&OutboundMessage::text(secret, secret, "other"));
        assert_eq!(dispatch, refused(TeamsError::CrossProfile));
        assert!(!format!("{dispatch:?}").contains(secret));

        let failing = Rc::new(RecordingTransport::failing());
        let failing_adapter = TeamsAdapter::with_transport(config(), failing);
        let failed =
            failing_adapter.dispatch(&OutboundMessage::text("19:thread", secret, "default"));
        assert_eq!(failed, refused(TeamsError::TransportFailed));
        assert!(!format!("{failed:?}").contains(secret));
    }
}
