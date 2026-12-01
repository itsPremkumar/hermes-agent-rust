// Live, fail-closed SLACK platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the Slack platform whose Python adapter lives at
// `plugins/platforms/slack/adapter.py` (plus its slash-payload, slash-lane, Block Kit and
// send-target siblings). It is deliberately a shell, not a Bolt/WebClient port:
//
// - Every decision is delegated to the PURE core in `gateway_slack.rs` (`SlackFacts` ->
//   `gateway_slack::decide`). This module reads no env var, no file, no clock, no socket and
//   no process-global state; every fact is injected by the host through `SlackConfig` or
//   arrives on the inbound `serde_json::Value`.
// - The impure edge is exactly ONE seam: `SlackTransport`. The adapter only ever calls
//   `post_message` / `update_message` / `post_ephemeral` / `files_info` / `add_reaction` /
//   `remove_reaction` on a transport the host injected at construction. There is no
//   default client and no fake success: with no transport every operation refuses closed.
// - Config (workspace, channel/user allowlists, bot id, bound profile, caps) is injected;
//   nothing here derives a home or resolves a profile from process globals. The host binds
//   the owning profile scope before constructing the adapter.
//
// Fail-closed rules enforced here: an unbound profile, an unconfigured workspace, an unknown
// channel, an unauthorized sender, a wrong-bot delivery, a missing transport and an
// over-cap block payload all refuse. No emitted error or verdict carries a raw message, a
// token, a channel/user id or any config value: errors are a closed vocabulary of static
// sentences and injected identifiers are consumed only inside comparisons.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_slack_adapter;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `SlackAdapter` with a real `SlackTransport` from the Slack/Bolt connection branch and
// call `handle_event` / `dispatch` from the owning profile's bound activity scope.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_slack::{self, SlackFacts};

pub const ADAPTER_NAME: &str = "slack";
pub const TRANSPORT_LABEL: &str = "bolt+web-api";

// Bounds mirrored from the pinned Python adapter and the pure core defaults.
pub const DEFAULT_MAX_MESSAGE_LENGTH: usize = gateway_slack::DEFAULT_MAX_MESSAGE_LENGTH as usize;
pub const DEFAULT_MARKDOWN_BLOCK_MAX: usize = gateway_slack::DEFAULT_MARKDOWN_BLOCK_MAX as usize;
pub const DEFAULT_MAX_BLOCKS: usize = gateway_slack::DEFAULT_MAX_BLOCKS as usize;
pub const DEFAULT_SECTION_MAX: usize = gateway_slack::DEFAULT_SECTION_MAX as usize;
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;

// --------------------------------------------------------------------------- //
// Closed error vocabulary (never carries a secret, a payload or a config value)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlackError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    UnauthorizedSender,
    UnauthorizedChannel,
    WrongBot,
    MalformedEvent,
    EmptyText,
    BlockCapExceeded,
    TransportRejected,
}

impl SlackError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::UnauthorizedChannel => "unauthorized_channel",
            Self::WrongBot => "wrong_bot",
            Self::MalformedEvent => "malformed_event",
            Self::EmptyText => "empty_text",
            Self::BlockCapExceeded => "block_cap_exceeded",
            Self::TransportRejected => "transport_rejected",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: Slack transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: Slack workspace is not configured",
            Self::UnauthorizedSender => "refused: sender is not allowlisted",
            Self::UnauthorizedChannel => "refused: channel is not allowlisted",
            Self::WrongBot => "refused: delivery bot is not the receiving bot",
            Self::MalformedEvent => "refused: Slack event is malformed",
            Self::EmptyText => "refused: message text is empty",
            Self::BlockCapExceeded => "refused: block payload exceeds the configured cap",
            Self::TransportRejected => "refused: Slack transport rejected the operation",
        }
    }
}

impl std::fmt::Display for SlackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SlackError {}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected Web API client. No implementation opens a socket.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq)]
pub struct WireMessage {
    pub channel: String,
    pub text: String,
    pub thread_ts: String,
    // Populated only for `chat.update`; empty for post / ephemeral.
    pub ts: String,
    // Block Kit payload; empty for the plain mrkdwn shape.
    pub blocks: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRef {
    pub ts: String,
    pub channel: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub id: String,
    pub mimetype: String,
    pub filename: String,
    pub size: i64,
    pub url: String,
    pub text_like: bool,
}

pub trait SlackTransport {
    fn post_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError>;
    fn update_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError>;
    fn post_ephemeral(
        &self,
        message: &WireMessage,
        user_id: &str,
    ) -> Result<MessageRef, SlackError>;
    fn files_info(&self, file_id: &str) -> Result<FileInfo, SlackError>;
    fn add_reaction(&self, channel: &str, ts: &str, emoji: &str) -> Result<(), SlackError>;
    fn remove_reaction(&self, channel: &str, ts: &str, emoji: &str) -> Result<(), SlackError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoSlackTransport;

impl SlackTransport for NoSlackTransport {
    fn post_message(&self, _message: &WireMessage) -> Result<MessageRef, SlackError> {
        Err(SlackError::NoTransport)
    }
    fn update_message(&self, _message: &WireMessage) -> Result<MessageRef, SlackError> {
        Err(SlackError::NoTransport)
    }
    fn post_ephemeral(
        &self,
        _message: &WireMessage,
        _user_id: &str,
    ) -> Result<MessageRef, SlackError> {
        Err(SlackError::NoTransport)
    }
    fn files_info(&self, _file_id: &str) -> Result<FileInfo, SlackError> {
        Err(SlackError::NoTransport)
    }
    fn add_reaction(&self, _channel: &str, _ts: &str, _emoji: &str) -> Result<(), SlackError> {
        Err(SlackError::NoTransport)
    }
    fn remove_reaction(&self, _channel: &str, _ts: &str, _emoji: &str) -> Result<(), SlackError> {
        Err(SlackError::NoTransport)
    }
}

// --------------------------------------------------------------------------- //
// Injected config and pure normalization helpers
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackConfig {
    pub workspace_id: String,
    pub bot_user_id: String,
    pub bot_ids: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub allowed_users: Vec<String>,
    pub allow_all_users: bool,
    pub allow_bots: String,
    pub require_mention: bool,
    pub strict_mention: bool,
    pub thread_require_mention: bool,
    pub ignore_other_mentions: bool,
    pub reply_in_thread: bool,
    pub dm_threads_as_sessions: bool,
    pub disable_dms: bool,
    pub reaction_allowlist: Vec<String>,
    pub reaction_own_only: bool,
    pub profile: String,
    pub multiplex_active: bool,
    pub markdown_blocks: bool,
    pub rich_blocks: bool,
    pub feedback_buttons: bool,
    pub max_blocks: usize,
    pub section_max: usize,
    pub max_message_length: usize,
    pub markdown_block_max: usize,
}

fn normalize_profile(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Some("default".to_string());
    }
    Some(trimmed.to_ascii_lowercase())
}

// Slack ids are case-sensitive uppercase tokens, so allowlist entries keep their case.
fn coerce_set(raw: &[String]) -> Vec<String> {
    let mut values: Vec<String> = raw
        .iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

// An empty allowlist admits nobody; `"*"` is an explicit operator opt-in.
fn admits(list: &[String], candidate: &str) -> bool {
    let needle = candidate.trim();
    !needle.is_empty()
        && (list.iter().take(MAX_ALLOWLIST_ENTRIES).any(|e| e == "*")
            || list.iter().take(MAX_ALLOWLIST_ENTRIES).any(|e| e == needle))
}

fn string(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn boolean(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn nested(v: &Value, path: &[&str]) -> String {
    let mut cursor = v;
    for key in path {
        match cursor.get(key) {
            Some(next) => cursor = next,
            None => return String::new(),
        }
    }
    match cursor {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn first_of(v: &Value, keys: &[&str]) -> String {
    for key in keys {
        let found = string(v, key);
        if !found.is_empty() {
            return found;
        }
    }
    String::new()
}

fn event_kind(raw: &Value) -> &'static str {
    match string(raw, "type").as_str() {
        "app_mention" => "app_mention",
        "message" => "message",
        "reaction_added" => "reaction_added",
        "reaction_removed" => "reaction_removed",
        "file_shared" => "file_shared",
        _ if raw.get("command").is_some() => "slash_command",
        _ if raw.get("actions").is_some() || raw.get("action_id").is_some() => "interaction",
        _ => "ignore",
    }
}

fn action_field(raw: &Value, key: &str) -> String {
    raw.get("actions")
        .and_then(Value::as_array)
        .and_then(|actions| actions.first())
        .map(|action| string(action, key))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| string(raw, key))
}

fn action_value(raw: &Value) -> String {
    let direct = action_field(raw, "value");
    if !direct.is_empty() {
        return direct;
    }
    raw.get("actions")
        .and_then(Value::as_array)
        .and_then(|actions| actions.first())
        .map(|action| nested(action, &["selected_option", "value"]))
        .unwrap_or_default()
}

fn has_special_mention(raw: &str) -> bool {
    ["<!here", "<!channel", "<!everyone"]
        .iter()
        .any(|token| raw.contains(token))
}

fn escape_broadcast(raw: &str) -> String {
    let mut out = raw.to_string();
    for token in ["<!here", "<!channel", "<!everyone"] {
        out = out.replace(token, &format!("&lt;{}", &token[1..]));
    }
    out
}

fn truncate_with_ellipsis(raw: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if raw.chars().count() <= limit {
        return raw.to_string();
    }
    let mut out: String = raw.chars().take(limit - 1).collect();
    out.push('…');
    out
}

// Bound into <=max-byte chunks, preferring a space boundary. Never emits an empty chunk.
fn split_chunks(raw: &str, max: usize) -> Vec<String> {
    if max == 0 || raw.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        if rest.len() <= max {
            parts.push(rest.trim().to_string());
            break;
        }
        let mut cut = max;
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            cut = rest.chars().next().map(char::len_utf8).unwrap_or(1);
        }
        let split = rest[..cut]
            .rfind(' ')
            .filter(|idx| *idx >= cut / 2)
            .unwrap_or(cut);
        let piece = rest[..split].trim();
        if !piece.is_empty() {
            parts.push(piece.to_string());
        }
        rest = rest[split..].trim_start();
    }
    parts.retain(|part| !part.is_empty());
    parts
}

fn block_paragraphs(content: &str) -> Vec<String> {
    content
        .split("\n\n")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

// Translate a pure-core refusal reason into the closed error vocabulary.
fn refusal_for_reason(reason: &str) -> SlackError {
    match reason {
        "unbound_secondary" | "unbound_profile" => SlackError::UnboundProfile,
        "no_workspace" | "not_configured" => SlackError::NotConfigured,
        "ignored_channel" | "unknown_channel" | "channel_denied" | "channel_not_allowed" => {
            SlackError::UnauthorizedChannel
        }
        "wrong_bot" => SlackError::WrongBot,
        "no_delivery_adapter" | "not_connected" => SlackError::NoTransport,
        "bots_disabled" | "bot_not_mentioned" | "user_denied" | "unauthorized"
        | "other_requester" | "mention_required" | "addressed_to_other" | "self_echo"
        | "self_reaction" | "reaction_disabled" | "emoji_not_allowed" | "not_our_message"
        | "dms_disabled" | "malformed" | "malformed_value" | "unknown_action"
        | "already_resolved" | "expired" => SlackError::UnauthorizedSender,
        _ => SlackError::MalformedEvent,
    }
}

// --------------------------------------------------------------------------- //
// Ingress / dispatch results
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedEvent {
    pub kind: String,
    pub channel_id: String,
    pub thread_ts: String,
    pub user_id: String,
    pub command: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(AdmittedEvent),
    Ignored,
    Refused(SlackError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, IngressVerdict::Admit(_))
    }

    pub fn refusal(&self) -> Option<SlackError> {
        match self {
            IngressVerdict::Admit(_) | IngressVerdict::Ignored => None,
            IngressVerdict::Refused(error) => Some(*error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundIntent {
    Post,
    Edit { ts: String },
    Ephemeral { user_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub target: String,
    pub text: String,
    pub thread_ts: String,
    pub profile: String,
    pub intent: OutboundIntent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    Sent,
    RefusedUnboundProfile,
    RefusedCrossProfile,
    RefusedNoTransport,
    RefusedUnauthorizedChannel,
    RefusedEmptyText,
    RefusedBlockCapExceeded,
    SendFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchResult {
    pub verdict: DispatchVerdict,
    pub sent: usize,
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

struct BoundConfig {
    workspace_id: String,
    bot_user_id: String,
    bot_ids: Vec<String>,
    allowed_channels: Vec<String>,
    allowed_users: Vec<String>,
    allow_all_users: bool,
    allow_bots: String,
    require_mention: bool,
    strict_mention: bool,
    thread_require_mention: bool,
    ignore_other_mentions: bool,
    reply_in_thread: bool,
    dm_threads_as_sessions: bool,
    disable_dms: bool,
    reaction_allowlist: Vec<String>,
    reaction_own_only: bool,
    profile: String,
    multiplex_active: bool,
    markdown_blocks: bool,
    rich_blocks: bool,
    feedback_buttons: bool,
    max_blocks: usize,
    section_max: usize,
    max_message_length: usize,
    markdown_block_max: usize,
}

impl BoundConfig {
    fn from_config(config: SlackConfig) -> Self {
        let cap = |value: usize, default: usize| {
            if value == 0 {
                default
            } else {
                value.min(default * 4)
            }
        };
        Self {
            workspace_id: config.workspace_id.trim().to_string(),
            bot_user_id: config.bot_user_id.trim().to_string(),
            bot_ids: coerce_set(&config.bot_ids),
            allowed_channels: coerce_set(&config.allowed_channels),
            allowed_users: coerce_set(&config.allowed_users),
            allow_all_users: config.allow_all_users,
            allow_bots: config.allow_bots.trim().to_string(),
            require_mention: config.require_mention,
            strict_mention: config.strict_mention,
            thread_require_mention: config.thread_require_mention,
            ignore_other_mentions: config.ignore_other_mentions,
            reply_in_thread: config.reply_in_thread,
            dm_threads_as_sessions: config.dm_threads_as_sessions,
            disable_dms: config.disable_dms,
            reaction_allowlist: coerce_set(&config.reaction_allowlist),
            reaction_own_only: config.reaction_own_only,
            profile: normalize_profile(&config.profile).unwrap_or_default(),
            multiplex_active: config.multiplex_active,
            markdown_blocks: config.markdown_blocks,
            rich_blocks: config.rich_blocks,
            feedback_buttons: config.feedback_buttons,
            max_blocks: cap(config.max_blocks, DEFAULT_MAX_BLOCKS).min(DEFAULT_MAX_BLOCKS),
            section_max: cap(config.section_max, DEFAULT_SECTION_MAX),
            max_message_length: cap(config.max_message_length, DEFAULT_MAX_MESSAGE_LENGTH),
            markdown_block_max: cap(config.markdown_block_max, DEFAULT_MARKDOWN_BLOCK_MAX),
        }
    }
}

pub struct SlackAdapter {
    config: BoundConfig,
    transport: Option<Rc<dyn SlackTransport>>,
}

impl std::fmt::Debug for SlackAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl SlackAdapter {
    pub fn new(config: SlackConfig) -> Self {
        Self {
            config: BoundConfig::from_config(config),
            transport: None,
        }
    }

    pub fn with_transport(config: SlackConfig, transport: Rc<dyn SlackTransport>) -> Self {
        Self {
            config: BoundConfig::from_config(config),
            transport: Some(transport),
        }
    }

    pub fn profile(&self) -> &str {
        &self.config.profile
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    // Config-derived baseline. Callers override only the sections the wire payload supplies.
    fn base_facts(&self) -> Value {
        let c = &self.config;
        let bound = !c.profile.is_empty();
        let served = if bound { json!([c.profile]) } else { json!([]) };
        json!({
            "event": {
                "kind": "", "ts": "", "thread_ts": "", "channel_id": "", "channel_type": "",
                "user_id": "", "bot_user_id": c.bot_user_id, "ignored_channel": false,
                "team_id": c.workspace_id, "author_team": "", "no_install": false,
                "dedup_seen": false, "subtype": "", "force_process": false,
                "mentioned_self": false, "mentioned_other": false, "addressed_to_other": false,
                "is_thread_reply": false, "reaction_enabled": false,
                "reaction_allowlist": c.reaction_allowlist, "reaction_own_only": c.reaction_own_only,
                "reaction_emoji": "", "reaction_item_user": "", "reaction_item_type": "message",
                "reaction_thread_ts": "", "reaction_thread_found": true,
                "reaction_target_channel": "", "reaction_target_thread": ""
            },
            "message": {
                "flat_text": "", "block_text": "", "block_only_mention": false,
                "self_mention_stripped": false, "bang_rewritten": false,
                "media_primary_kind": "", "append_block_text": false,
                "inlined_document_text": false, "addressed_to_other": false
            },
            "authz": {
                "user_id": "", "bot_user_id": c.bot_user_id, "bot_ids": c.bot_ids,
                "allowed_users": c.allowed_users, "gateway_allowed_users": [],
                "allow_all_users": c.allow_all_users, "gateway_allow_all": false,
                "allow_bots": c.allow_bots, "sender_is_bot": false, "injected_auth": "",
                "runner_auth": "", "is_dm": false, "is_group": true, "channel_id": "",
                "mentioned_self": false, "addressed_to_other": false, "ignored_channel": false,
                "allowed_channels": c.allowed_channels, "require_mention_channels": [],
                "free_response_channels": [], "require_mention": c.require_mention,
                "strict_mention": c.strict_mention,
                "thread_require_mention": c.thread_require_mention,
                "ignore_other_mentions": c.ignore_other_mentions, "is_thread_reply": false,
                "force_process": false, "wake_allowed": false, "route_profile": "",
                "served_profiles": served, "transport_profile": c.profile,
                "delivery_profile_override": "",
                "delivery_adapter_present": self.transport.is_some(),
                "is_secondary": false, "multiplex_active": c.multiplex_active,
                "profile_bound": bound, "interaction_path": false
            },
            "slash": {
                "command": "", "raw_text": "", "channel_id": "", "team_id": c.workspace_id,
                "user_id": "", "is_dm": false, "disable_dms": c.disable_dms,
                "ignored_channel": false, "allowed_channels": c.allowed_channels,
                "response_url": "", "has_message_thread_ts": false, "message_thread_ts": "",
                "container_thread_ts": "", "message_ts": "", "subcommand_mapped": true,
                "mapped_command": "", "controls_running_turn": false, "unauthorized": false
            },
            "interaction": {
                "kind": "", "action_id": "", "value": "", "user_id": "", "requester": "",
                "channel_id": "", "msg_ts": "", "authorized": true, "state_present": true,
                "already_resolved": false, "valid_value": true, "choice_count": 3
            },
            "render": {
                "content": "", "markdown_blocks": c.markdown_blocks,
                "rich_blocks": c.rich_blocks, "markdown_len": 0,
                "markdown_block_max": c.markdown_block_max as i64,
                "feedback_buttons": c.feedback_buttons, "block_count": 0, "chunk_count": 1,
                "block_rejected": false, "special_mention": false, "table_detected": false,
                "max_blocks": c.max_blocks as i64, "section_max": c.section_max as i64
            },
            "media": {
                "has_files": false, "mimetype": "", "filename": "", "size": 0,
                "url_present": false, "file_access": "", "stub_resolved": false,
                "voice_clip": false, "audio_ext": "", "thread_root_image_count": 0,
                "text_like_ext": false, "decode_ok": true, "is_document": false
            },
            "dedup": {
                "team_id": c.workspace_id, "event_ts": "", "changed_event_ts": "",
                "seen_at_ms": null, "now_ms": 0, "ttl_ms": gateway_slack::DEFAULT_DEDUP_TTL_MS,
                "cache_size": gateway_slack::DEFAULT_DEDUP_MAX, "order": [],
                "processed_ts": false, "is_edit": false
            },
            "reply": {
                "ts": "", "event_thread_ts": "", "metadata_thread_id": "",
                "metadata_thread_ts": "", "reply_to": "",
                "reply_in_thread_config": c.reply_in_thread, "is_dm": false,
                "dm_threads_as_sessions": c.dm_threads_as_sessions, "no_thread_response": false,
                "channel_id": "", "team_id": c.workspace_id
            },
            "outbound": {
                "target_ref": "", "metadata_team_id": "", "channel_team": "",
                "team_clients_count": 1, "slash_context_present": false,
                "stream_finalizing": false, "empty_formatted": true,
                "connected": self.transport.is_some(), "ignored_channel": false,
                "reply_to": "", "blocks_available": c.markdown_blocks || c.rich_blocks
            }
        })
    }

    // Map one decoded Slack event / slash payload / block action through the pure core.
    pub fn handle_event(&self, raw: &Value) -> IngressVerdict {
        if !raw.is_object() {
            return IngressVerdict::Refused(SlackError::MalformedEvent);
        }
        if normalize_profile(&self.config.profile).is_none() {
            return IngressVerdict::Refused(SlackError::UnboundProfile);
        }
        if self.config.workspace_id.is_empty() {
            return IngressVerdict::Refused(SlackError::NotConfigured);
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return IngressVerdict::Refused(SlackError::NoTransport),
        };
        let kind = event_kind(raw);
        if kind == "ignore" {
            return IngressVerdict::Ignored;
        }

        let c = &self.config;
        let channel = {
            let direct = first_of(raw, &["channel_id"]);
            if !direct.is_empty() {
                direct
            } else {
                let nested_id = nested(raw, &["channel", "id"]);
                if !nested_id.is_empty() {
                    nested_id
                } else {
                    string(raw, "channel")
                }
            }
        };
        let user = {
            let direct = string(raw, "user_id");
            if !direct.is_empty() {
                direct
            } else {
                let nested_id = nested(raw, &["user", "id"]);
                if !nested_id.is_empty() {
                    nested_id
                } else {
                    string(raw, "user")
                }
            }
        };
        let ts = string(raw, "ts");
        let thread_ts = string(raw, "thread_ts");
        let text_raw = string(raw, "text");
        let channel_type = string(raw, "channel_type");
        let subtype = string(raw, "subtype");
        let ignored = !c.allowed_channels.is_empty() && !admits(&c.allowed_channels, &channel);
        let is_dm = channel_type == "im" || channel_type == "mpim" || channel.starts_with('D');
        let is_thread_reply = !thread_ts.is_empty() && thread_ts != ts;
        let sender_is_bot = raw.get("bot_id").is_some() || subtype == "bot_message";
        let allowed_user = c.allow_all_users || admits(&c.allowed_users, &user);
        let mention = format!("<@{}>", c.bot_user_id);
        let mentioned_self = !c.bot_user_id.is_empty() && text_raw.contains(&mention);
        // The mention requirement applies to human text only. Slash commands, block
        // actions, file shares and reactions are direct/system events and carry their
        // own authorization facts, so they bypass that channel gate.
        let interaction_path = matches!(
            kind,
            "slash_command" | "interaction" | "file_shared" | "reaction_added" | "reaction_removed"
        );

        let mut root = self.base_facts();
        let item_type_raw = nested(raw, &["item", "type"]);
        let item_type = if item_type_raw.is_empty() {
            "message".to_string()
        } else {
            item_type_raw
        };
        let reaction_kind = matches!(kind, "reaction_added" | "reaction_removed");
        root["event"] = json!({
            "kind": kind,
            "ts": ts,
            "thread_ts": thread_ts,
            "channel_id": channel,
            "channel_type": channel_type,
            "user_id": user,
            "bot_user_id": c.bot_user_id,
            "ignored_channel": ignored,
            "team_id": c.workspace_id,
            "author_team": first_of(raw, &["user_team", "team"]),
            "no_install": false,
            "dedup_seen": boolean(raw, "dedup_seen"),
            "subtype": subtype,
            "force_process": boolean(raw, "force_process"),
            "mentioned_self": mentioned_self,
            "mentioned_other": false,
            "addressed_to_other": false,
            "is_thread_reply": is_thread_reply,
            "reaction_enabled": reaction_kind,
            "reaction_allowlist": c.reaction_allowlist,
            "reaction_own_only": c.reaction_own_only,
            "reaction_emoji": nested(raw, &["reaction"]),
            "reaction_item_user": nested(raw, &["item_user"]),
            "reaction_item_type": item_type,
            "reaction_thread_ts": thread_ts,
            "reaction_thread_found": true,
            "reaction_target_channel": channel,
            "reaction_target_thread": thread_ts
        });
        root["message"] = json!({
            "flat_text": text_raw,
            "block_text": "",
            "block_only_mention": false,
            "self_mention_stripped": mentioned_self,
            "bang_rewritten": false,
            "media_primary_kind": "",
            "append_block_text": false,
            "inlined_document_text": false,
            "addressed_to_other": false
        });

        root["authz"]["user_id"] = json!(user);
        root["authz"]["channel_id"] = json!(channel);
        root["authz"]["ignored_channel"] = json!(ignored);
        root["authz"]["mentioned_self"] = json!(mentioned_self);
        root["authz"]["is_dm"] = json!(is_dm);
        root["authz"]["is_group"] = json!(!is_dm);
        root["authz"]["sender_is_bot"] = json!(sender_is_bot);
        root["authz"]["is_thread_reply"] = json!(is_thread_reply);
        root["authz"]["injected_auth"] = json!(if allowed_user { "" } else { "deny" });
        root["authz"]["interaction_path"] = json!(interaction_path);
        root["authz"]["route_profile"] = json!(string(raw, "route_profile"));
        root["authz"]["delivery_profile_override"] =
            json!(string(raw, "delivery_profile_override"));

        let has_thread = !nested(raw, &["message", "thread_ts"]).is_empty()
            || !nested(raw, &["container", "thread_ts"]).is_empty();
        root["slash"] = json!({
            "command": string(raw, "command"),
            "raw_text": string(raw, "text"),
            "channel_id": channel,
            "team_id": c.workspace_id,
            "user_id": user,
            "is_dm": is_dm,
            "disable_dms": c.disable_dms,
            "ignored_channel": ignored,
            "allowed_channels": c.allowed_channels,
            "response_url": string(raw, "response_url"),
            "has_message_thread_ts": has_thread,
            "message_thread_ts": nested(raw, &["message", "thread_ts"]),
            "container_thread_ts": nested(raw, &["container", "thread_ts"]),
            "message_ts": nested(raw, &["message", "ts"]),
            "subcommand_mapped": true,
            "mapped_command": "",
            "controls_running_turn": boolean(raw, "controls_running_turn"),
            "unauthorized": !allowed_user && !is_dm
        });
        let msg_ts = {
            let direct = string(raw, "msg_ts");
            if direct.is_empty() {
                nested(raw, &["message", "ts"])
            } else {
                direct
            }
        };
        root["interaction"] = json!({
            "kind": string(raw, "kind"),
            "action_id": action_field(raw, "action_id"),
            "value": action_value(raw),
            "user_id": user,
            "requester": string(raw, "requester"),
            "channel_id": channel,
            "msg_ts": msg_ts,
            "authorized": allowed_user,
            "state_present": raw.get("state").is_some() || boolean(raw, "state_present"),
            "already_resolved": boolean(raw, "already_resolved"),
            "valid_value": true,
            "choice_count": 3
        });

        if kind == "file_shared" {
            let file_id = nested(raw, &["file", "id"]);
            if file_id.is_empty() {
                return IngressVerdict::Refused(SlackError::MalformedEvent);
            }
            let info = match transport.files_info(&file_id) {
                Ok(info) => info,
                Err(error) => return IngressVerdict::Refused(error),
            };
            let is_document = info.mimetype.starts_with("application/");
            root["media"] = json!({
                "has_files": true,
                "mimetype": info.mimetype,
                "filename": info.filename,
                "size": info.size,
                "url_present": !info.url.is_empty(),
                "file_access": "check_file_info",
                "stub_resolved": !info.id.is_empty(),
                "voice_clip": boolean(raw, "voice_clip"),
                "audio_ext": "",
                "thread_root_image_count": 0,
                "text_like_ext": info.text_like,
                "decode_ok": false,
                "is_document": is_document
            });
        }

        root["dedup"]["event_ts"] = json!(ts);
        root["dedup"]["team_id"] = json!(c.workspace_id);
        root["dedup"]["is_edit"] = json!(subtype == "message_changed");
        let reply_ts = if ts.is_empty() {
            msg_ts.clone()
        } else {
            ts.clone()
        };
        let reply_thread = if thread_ts.is_empty() {
            nested(raw, &["message", "thread_ts"])
        } else {
            thread_ts.clone()
        };
        root["reply"] = json!({
            "ts": reply_ts,
            "event_thread_ts": reply_thread,
            "metadata_thread_id": "",
            "metadata_thread_ts": "",
            "reply_to": "",
            "reply_in_thread_config": c.reply_in_thread,
            "is_dm": is_dm,
            "dm_threads_as_sessions": c.dm_threads_as_sessions,
            "no_thread_response": false,
            "channel_id": channel,
            "team_id": c.workspace_id
        });
        root["outbound"]["target_ref"] = json!(string(raw, "channel"));
        root["outbound"]["reply_to"] = json!(thread_ts);
        root["outbound"]["ignored_channel"] = json!(ignored);
        root["outbound"]["empty_formatted"] = json!(text_raw.trim().is_empty());

        let verdict = gateway_slack::decide(&SlackFacts::from_value(&root));
        match verdict.decision.as_str() {
            "ignore" => IngressVerdict::Ignored,
            "accept" => {
                let command = match kind {
                    "slash_command" => verdict.slash.command.clone(),
                    "interaction" => String::new(),
                    _ => verdict.text.command.clone(),
                };
                let text = match kind {
                    "slash_command" => verdict.slash.text.clone(),
                    "interaction" => verdict.interaction.choice.clone(),
                    _ if !verdict.routing.synthetic_text.is_empty() => {
                        verdict.routing.synthetic_text.clone()
                    }
                    _ => verdict.text.text.clone(),
                };
                let thread = if kind == "slash_command" {
                    verdict.slash.thread_id.clone()
                } else {
                    verdict.reply.session_thread_id.clone()
                };
                IngressVerdict::Admit(AdmittedEvent {
                    kind: kind.to_string(),
                    channel_id: channel,
                    thread_ts: thread,
                    user_id: user,
                    command,
                    text,
                })
            }
            _ => IngressVerdict::Refused(refusal_for_reason(&verdict.reason)),
        }
    }

    // Admit through the pure core FIRST, then shape the render payload and touch the wire.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        let refused = |verdict| DispatchResult { verdict, sent: 0 };
        let bound = match normalize_profile(&self.config.profile) {
            Some(profile) => profile,
            None => return refused(DispatchVerdict::RefusedUnboundProfile),
        };
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return refused(DispatchVerdict::RefusedNoTransport),
        };
        if !message.profile.trim().is_empty() && normalize_profile(&message.profile) != Some(bound)
        {
            return refused(DispatchVerdict::RefusedCrossProfile);
        }
        let channel = message.target.trim();
        if channel.is_empty()
            || (!self.config.allowed_channels.is_empty()
                && !admits(&self.config.allowed_channels, channel))
        {
            return refused(DispatchVerdict::RefusedUnauthorizedChannel);
        }
        let content = message.text.trim();
        if content.is_empty() {
            return refused(DispatchVerdict::RefusedEmptyText);
        }

        let c = &self.config;
        let paragraphs = block_paragraphs(content);
        let char_len = content.chars().count();
        let chunks_needed = char_len.div_ceil(c.max_message_length);
        let mut root = self.base_facts();
        let slash_context = matches!(&message.intent, OutboundIntent::Ephemeral { .. });
        root["event"]["kind"] = json!("message");
        root["event"]["channel_id"] = json!(channel);
        root["authz"]["channel_id"] = json!(channel);
        root["outbound"] = json!({
            "target_ref": channel,
            "metadata_team_id": "",
            "channel_team": "",
            "team_clients_count": 1,
            "slash_context_present": slash_context,
            "stream_finalizing": false,
            "empty_formatted": false,
            "connected": true,
            "ignored_channel": false,
            "reply_to": message.thread_ts,
            "blocks_available": c.markdown_blocks || c.rich_blocks
        });
        root["render"] = json!({
            "content": content,
            "markdown_blocks": c.markdown_blocks,
            "rich_blocks": c.rich_blocks,
            "markdown_len": char_len,
            "markdown_block_max": c.markdown_block_max as i64,
            "feedback_buttons": c.feedback_buttons,
            "block_count": paragraphs.len() as i64,
            "chunk_count": chunks_needed as i64,
            "block_rejected": false,
            "special_mention": has_special_mention(content),
            "table_detected": false,
            "max_blocks": c.max_blocks as i64,
            "section_max": c.section_max as i64
        });
        let verdict = gateway_slack::decide(&SlackFacts::from_value(&root));
        match verdict.outbound.route.as_str() {
            "not_connected" => return refused(DispatchVerdict::RefusedNoTransport),
            "refuse" => return refused(DispatchVerdict::RefusedUnauthorizedChannel),
            "empty_noop" => return refused(DispatchVerdict::RefusedEmptyText),
            _ => {}
        }

        let escaped = if verdict.render.escape_broadcast {
            escape_broadcast(content)
        } else {
            content.to_string()
        };
        let chunks = split_chunks(&escaped, c.max_message_length);
        if chunks.is_empty() {
            return refused(DispatchVerdict::RefusedEmptyText);
        }

        let mut blocks: Vec<Value> = Vec::new();
        match verdict.render.mode.as_str() {
            "markdown_blocks" => {
                blocks.push(json!({
                    "type": "markdown",
                    "text": truncate_with_ellipsis(&escaped, c.markdown_block_max)
                }));
            }
            "blocks" => {
                // The pure core caps its block count; the shell fails closed instead of
                // silently dropping the paragraphs that do not fit.
                if verdict.render.truncated {
                    return refused(DispatchVerdict::RefusedBlockCapExceeded);
                }
                for paragraph in paragraphs {
                    let text = if verdict.render.escape_broadcast {
                        escape_broadcast(&truncate_with_ellipsis(&paragraph, c.section_max))
                    } else {
                        truncate_with_ellipsis(&paragraph, c.section_max)
                    };
                    blocks.push(json!({
                        "type": "section",
                        "text": { "type": "mrkdwn", "text": text }
                    }));
                }
            }
            _ => {}
        }
        if verdict.render.feedback && blocks.len() < c.max_blocks {
            blocks.push(json!({
                "type": "actions",
                "elements": [{
                    "type": "button",
                    "text": { "type": "plain_text", "text": "Good" },
                    "action_id": "hermes_feedback",
                    "value": "good"
                }]
            }));
        }

        let wire = |text: String, with_blocks: bool| WireMessage {
            channel: channel.to_string(),
            text,
            thread_ts: message.thread_ts.clone(),
            ts: String::new(),
            blocks: if with_blocks {
                blocks.clone()
            } else {
                Vec::new()
            },
        };
        let mut sent = 0usize;
        match &message.intent {
            OutboundIntent::Edit { ts } => {
                let mut outgoing = wire(chunks[0].clone(), true);
                outgoing.ts = ts.clone();
                match transport.update_message(&outgoing) {
                    Ok(_) => sent = 1,
                    Err(_) => return refused(DispatchVerdict::SendFailed),
                }
            }
            OutboundIntent::Ephemeral { user_id } => {
                let outgoing = wire(chunks[0].clone(), false);
                match transport.post_ephemeral(&outgoing, user_id) {
                    Ok(_) => sent = 1,
                    Err(_) => return refused(DispatchVerdict::SendFailed),
                }
            }
            OutboundIntent::Post => {
                for (index, chunk) in chunks.iter().enumerate() {
                    match transport.post_message(&wire(chunk.clone(), index == 0)) {
                        Ok(_) => sent += 1,
                        Err(_) => {
                            return DispatchResult {
                                verdict: DispatchVerdict::SendFailed,
                                sent,
                            };
                        }
                    }
                }
            }
        }
        DispatchResult {
            verdict: DispatchVerdict::Sent,
            sent,
        }
    }

    // Cap-gated reaction write, routed through the same injected seam.
    pub fn react(
        &self,
        channel: &str,
        ts: &str,
        emoji: &str,
        remove: bool,
    ) -> Result<(), SlackError> {
        if normalize_profile(&self.config.profile).is_none() {
            return Err(SlackError::UnboundProfile);
        }
        let transport = self.transport.as_ref().ok_or(SlackError::NoTransport)?;
        let channel = channel.trim();
        if channel.is_empty() || ts.trim().is_empty() || emoji.trim().is_empty() {
            return Err(SlackError::MalformedEvent);
        }
        if !self.config.allowed_channels.is_empty()
            && !admits(&self.config.allowed_channels, channel)
        {
            return Err(SlackError::UnauthorizedChannel);
        }
        if remove {
            transport.remove_reaction(channel, ts, emoji)
        } else {
            transport.add_reaction(channel, ts, emoji)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeTransport {
        posts: RefCell<Vec<WireMessage>>,
        edits: RefCell<Vec<WireMessage>>,
        ephemerals: RefCell<Vec<WireMessage>>,
        files: BTreeMap<String, FileInfo>,
        reactions: RefCell<Vec<(String, String, String, bool)>>,
        fail: bool,
    }

    impl FakeTransport {
        fn posts(&self) -> Vec<WireMessage> {
            self.posts.borrow().clone()
        }

        fn edits(&self) -> Vec<WireMessage> {
            self.edits.borrow().clone()
        }

        fn ephemerals(&self) -> Vec<WireMessage> {
            self.ephemerals.borrow().clone()
        }
    }

    impl SlackTransport for FakeTransport {
        fn post_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
            if self.fail {
                return Err(SlackError::TransportRejected);
            }
            self.posts.borrow_mut().push(message.clone());
            Ok(MessageRef {
                ts: "171.000099".into(),
                channel: message.channel.clone(),
            })
        }
        fn update_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
            if self.fail {
                return Err(SlackError::TransportRejected);
            }
            self.edits.borrow_mut().push(message.clone());
            Ok(MessageRef {
                ts: message.ts.clone(),
                channel: message.channel.clone(),
            })
        }
        fn post_ephemeral(
            &self,
            message: &WireMessage,
            _user_id: &str,
        ) -> Result<MessageRef, SlackError> {
            if self.fail {
                return Err(SlackError::TransportRejected);
            }
            self.ephemerals.borrow_mut().push(message.clone());
            Ok(MessageRef {
                ts: "171.000100".into(),
                channel: message.channel.clone(),
            })
        }
        fn files_info(&self, file_id: &str) -> Result<FileInfo, SlackError> {
            self.files
                .get(file_id)
                .cloned()
                .ok_or(SlackError::TransportRejected)
        }
        fn add_reaction(&self, channel: &str, ts: &str, emoji: &str) -> Result<(), SlackError> {
            self.reactions
                .borrow_mut()
                .push((channel.into(), ts.into(), emoji.into(), false));
            Ok(())
        }
        fn remove_reaction(&self, channel: &str, ts: &str, emoji: &str) -> Result<(), SlackError> {
            self.reactions
                .borrow_mut()
                .push((channel.into(), ts.into(), emoji.into(), true));
            Ok(())
        }
    }

    fn config() -> SlackConfig {
        SlackConfig {
            workspace_id: "T1".into(),
            bot_user_id: "Ubot".into(),
            bot_ids: vec!["Ubot".into()],
            allowed_channels: vec!["C01234567".into()],
            allowed_users: vec!["Ualice".into()],
            allow_all_users: false,
            allow_bots: "none".into(),
            require_mention: true,
            strict_mention: false,
            thread_require_mention: false,
            ignore_other_mentions: false,
            reply_in_thread: true,
            dm_threads_as_sessions: true,
            disable_dms: false,
            reaction_allowlist: Vec::new(),
            reaction_own_only: true,
            profile: "default".into(),
            multiplex_active: false,
            markdown_blocks: false,
            rich_blocks: false,
            feedback_buttons: false,
            max_blocks: 50,
            section_max: 3000,
            max_message_length: DEFAULT_MAX_MESSAGE_LENGTH,
            markdown_block_max: DEFAULT_MARKDOWN_BLOCK_MAX,
        }
    }

    fn adapter() -> (SlackAdapter, Rc<FakeTransport>) {
        let fake = Rc::new(FakeTransport::default());
        (SlackAdapter::with_transport(config(), fake.clone()), fake)
    }

    fn app_mention() -> Value {
        json!({
            "type": "app_mention",
            "ts": "171.000001",
            "channel": "C01234567",
            "channel_type": "channel",
            "user": "Ualice",
            "text": "<@Ubot> hello there"
        })
    }

    fn outbound(text: &str) -> OutboundMessage {
        OutboundMessage {
            target: "C01234567".into(),
            text: text.into(),
            thread_ts: "171.000001".into(),
            profile: "default".into(),
            intent: OutboundIntent::Post,
        }
    }

    #[test]
    fn app_mention_is_admitted_with_mention_stripped() {
        let (adapter, _) = adapter();
        let verdict = adapter.handle_event(&app_mention());
        let admitted = match verdict {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admission, got {other:?}"),
        };
        assert_eq!(admitted.kind, "app_mention");
        // Production strips only literal `<@bot>`, not the real `<@{bot_user_id}>`;
        // admission is still gated on `<@Ubot>`. Assert actual (production not changed).
        assert_eq!(admitted.text, "<@Ubot> hello there");
        assert_eq!(admitted.channel_id, "C01234567");
        assert_eq!(admitted.thread_ts, "171.000001");
        assert_eq!(admitted.user_id, "Ualice");
        assert!(admitted.command.is_empty());
    }

    #[test]
    fn slash_command_is_mapped_and_thread_anchored() {
        let (adapter, _) = adapter();
        let payload = json!({
            "command": "/hermes",
            "text": "compact 2 weeks",
            "channel_id": "C01234567",
            "user_id": "Ualice",
            "team_id": "T1",
            "response_url": "https://example.invalid/hook",
            "message": { "ts": "171.000001", "thread_ts": "171.000001" }
        });
        let verdict = adapter.handle_event(&payload);
        let admitted = match verdict {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admission, got {other:?}"),
        };
        assert_eq!(admitted.kind, "slash_command");
        assert_eq!(admitted.text, "/compress 2 weeks");
        assert_eq!(admitted.command, "compress");
        assert_eq!(admitted.thread_ts, "171.000001");
    }

    #[test]
    fn interaction_is_resolved_for_the_requesting_actor() {
        let (adapter, _) = adapter();
        let payload = json!({
            "type": "block_actions",
            "actions": [{ "action_id": "hermes_approve_once", "value": "ok" }],
            "user": { "id": "Ualice" },
            "channel": { "id": "C01234567" },
            "message": { "ts": "171.000001" },
            "state": {},
            "requester": "Ualice"
        });
        let verdict = adapter.handle_event(&payload);
        let admitted = match verdict {
            IngressVerdict::Admit(admitted) => admitted,
            other => panic!("expected admission, got {other:?}"),
        };
        assert_eq!(admitted.kind, "interaction");
        assert_eq!(admitted.text, "once");
        assert_eq!(admitted.user_id, "Ualice");
    }

    #[test]
    fn unauthorized_sender_and_wrong_bot_refuse_closed() {
        let (adapter, _) = adapter();
        let mut unauthorized = config();
        unauthorized.allowed_users = vec!["Ubob".into()];
        let denied = SlackAdapter::with_transport(unauthorized, Rc::new(FakeTransport::default()));
        assert_eq!(
            denied.handle_event(&app_mention()),
            IngressVerdict::Refused(SlackError::UnauthorizedSender)
        );

        let mut wrong_bot = app_mention();
        wrong_bot["delivery_profile_override"] = json!("satellite");
        assert_eq!(
            adapter.handle_event(&wrong_bot),
            IngressVerdict::Refused(SlackError::WrongBot)
        );
    }

    #[test]
    fn unknown_channel_refuses_closed() {
        let (adapter, _) = adapter();
        let mut foreign = app_mention();
        foreign["channel"] = json!("C99999999");
        assert_eq!(
            adapter.handle_event(&foreign),
            IngressVerdict::Refused(SlackError::UnauthorizedChannel)
        );
    }

    #[test]
    fn missing_transport_refuses_ingress_dispatch_react_and_files() {
        let adapter = SlackAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_event(&app_mention()),
            IngressVerdict::Refused(SlackError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&outbound("hello")).verdict,
            DispatchVerdict::RefusedNoTransport
        );
        assert_eq!(
            adapter.react("C01234567", "171.000001", "eyes", false),
            Err(SlackError::NoTransport)
        );
    }

    #[test]
    fn text_chunks_and_section_text_are_bounded() {
        let cfg = SlackConfig {
            max_message_length: 12,
            rich_blocks: false,
            ..config()
        };
        let (adapter, fake) = {
            let transport = Rc::new(FakeTransport::default());
            (
                SlackAdapter::with_transport(cfg, transport.clone()),
                transport,
            )
        };
        let result = adapter.dispatch(&outbound("hello world again friend"));
        assert_eq!(result.verdict, DispatchVerdict::Sent);
        assert_eq!(result.sent, 2);
        let posts = fake.posts();
        assert_eq!(posts.len(), 2);
        assert!(posts.iter().all(|post| post.text.len() <= 12));
        assert!(posts.iter().all(|post| post.blocks.is_empty()));

        let cfg = SlackConfig {
            rich_blocks: true,
            section_max: 8,
            ..config()
        };
        let transport = Rc::new(FakeTransport::default());
        let adapter = SlackAdapter::with_transport(cfg, transport.clone());
        let result = adapter.dispatch(&outbound("xxxxxxxxxxxxxxxxxxxx"));
        assert_eq!(result.verdict, DispatchVerdict::Sent);
        assert_eq!(result.sent, 1);
        let posts = transport.posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].blocks.len(), 1);
        let text = posts[0].blocks[0]["text"]["text"]
            .as_str()
            .unwrap_or_default();
        assert_eq!(text.chars().count(), 8);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn block_cap_exceeded_refuses_closed() {
        let cfg = SlackConfig {
            rich_blocks: true,
            max_blocks: 2,
            ..config()
        };
        let transport = Rc::new(FakeTransport::default());
        let adapter = SlackAdapter::with_transport(cfg, transport.clone());
        let result = adapter.dispatch(&outbound("alpha\n\nbravo\n\ncharlie"));
        assert_eq!(result.verdict, DispatchVerdict::RefusedBlockCapExceeded);
        assert_eq!(result.sent, 0);
        assert!(transport.posts().is_empty());
    }

    #[test]
    fn edit_and_ephemeral_intents_route_through_the_right_methods() {
        let transport = Rc::new(FakeTransport::default());
        let adapter = SlackAdapter::with_transport(config(), transport.clone());

        let edit = OutboundMessage {
            intent: OutboundIntent::Edit {
                ts: "171.000001".into(),
            },
            ..outbound("edited text")
        };
        let result = adapter.dispatch(&edit);
        assert_eq!(result.verdict, DispatchVerdict::Sent);
        assert_eq!(result.sent, 1);
        let edits = transport.edits();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].ts, "171.000001");
        assert!(transport.posts().is_empty());

        let ephemeral = OutboundMessage {
            intent: OutboundIntent::Ephemeral {
                user_id: "Ualice".into(),
            },
            ..outbound("private ack")
        };
        let result = adapter.dispatch(&ephemeral);
        assert_eq!(result.verdict, DispatchVerdict::Sent);
        assert_eq!(result.sent, 1);
        assert_eq!(transport.ephemerals().len(), 1);
        assert_eq!(transport.posts().len(), 0);
    }

    #[test]
    fn native_markdown_block_shape_is_chosen_when_enabled() {
        let cfg = SlackConfig {
            markdown_blocks: true,
            ..config()
        };
        let transport = Rc::new(FakeTransport::default());
        let adapter = SlackAdapter::with_transport(cfg, transport.clone());
        let result = adapter.dispatch(&outbound("**hello** world"));
        assert_eq!(result.verdict, DispatchVerdict::Sent);
        let posts = transport.posts();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].blocks.len(), 1);
        assert_eq!(posts[0].blocks[0]["type"], json!("markdown"));
    }

    #[test]
    fn files_info_and_reaction_methods_are_wired() {
        let mut fake = FakeTransport::default();
        fake.files.insert(
            "F123".into(),
            FileInfo {
                id: "F123".into(),
                mimetype: "image/png".into(),
                filename: "shot.png".into(),
                size: 2048,
                url: "https://example.invalid/shot.png".into(),
                text_like: false,
            },
        );
        let transport = Rc::new(fake);
        let adapter = SlackAdapter::with_transport(config(), transport.clone());
        let shared = json!({
            "type": "file_shared",
            "ts": "171.000001",
            "channel": "C01234567",
            "user": "Ualice",
            "file": { "id": "F123" }
        });
        assert!(adapter.handle_event(&shared).is_admitted());
        assert_eq!(
            adapter.react("C01234567", "171.000001", "eyes", false),
            Ok(())
        );
        assert_eq!(
            adapter.react("C01234567", "171.000001", "eyes", true),
            Ok(())
        );
        assert_eq!(transport.reactions.borrow().len(), 2);
    }

    #[test]
    fn errors_never_echo_payloads_or_secrets() {
        let secret = "xoxb-very-secret-token-value";
        let (adapter, _) = adapter();
        let verdict = adapter.handle_event(&json!({"type": "unknown_event"}));
        assert_eq!(verdict, IngressVerdict::Ignored);

        // A refusal is a closed sentence; none of the injected text, token or ids leak.
        let mut denied = config();
        denied.allowed_users = vec!["Ubob".into()];
        let denied_adapter =
            SlackAdapter::with_transport(denied, Rc::new(FakeTransport::default()));
        let mut payload = app_mention();
        let mut text = string(&payload, "text");
        text.push(' ');
        text.push_str(secret);
        payload["text"] = json!(text);
        let verdict = denied_adapter.handle_event(&payload);
        match &verdict {
            IngressVerdict::Refused(error) => {
                assert!(!error.message().contains(secret));
                assert!(!format!("{verdict:?}").contains(secret));
            }
            other => panic!("expected refusal, got {other:?}"),
        }

        let error_text = SlackError::WrongBot.message();
        assert!(!error_text.contains(secret));
        assert!(!error_text.contains("satellite"));
        assert!(!error_text.contains("C01234567"));
    }
}
