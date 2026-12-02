// Live, fail-closed DISCORD platform adapter transport shell for the Rust native
// gateway. This is the Rust counterpart of `plugins/platforms/discord/adapter.py`
// at the ingress/egress boundary only.
//
// Shape of the shell:
// - Every admission decision is delegated to the pure core in
//   `gateway_discord.rs` (`DiscordFacts::from_value` + `gateway_discord::decide`).
//   This module reads no environment, socket, clock, filesystem or secret store;
//   all facts are injected by the host as a `serde_json::Value`.
// - The impure edge is exactly ONE seam: `DiscordTransport`. The adapter only
//   ever calls send/embed/react/thread on a transport injected at construction.
//   There is no default client and no fake success: with no transport every
//   operation that would touch the wire refuses closed.
// - All config is injected through `DiscordConfig` (guild/channel allowlists,
//   bot id, bound profile and caps). Nothing here resolves a profile from
//   process globals; the host binds the owning profile scope before constructing.
// - Authoritative config REPLACES the corresponding fields of the injected
//   facts before `decide` runs: a forged `channel_known`, `profile_bound`,
//   `transport_profile`, `allowed_*` or bot stamp in the raw event cannot widen
//   admission. Unknown guild/channel, an unbound profile, a wrong-bot stamp and
//   an oversized embed all fail closed.
// - No emitted error or refusal carries a raw event, message body, channel,
//   guild, user, emoji or config value: errors are a closed vocabulary of static
//   sentences and raw identifiers are consumed only inside comparisons.
//
// HOST WIRING (done by the parent, not here):
// * declare `pub mod live_discord_adapter;` in `src/lib.rs`;
// * construct a `DiscordAdapter` with a real `DiscordTransport` whose methods
//   own the discord.py gateway/REST client and its token;
// * normalize each SDK callback (`on_message`, `on_interaction`, reactions and
//   thread events) into the nested fact `Value` shape consumed by
//   `DiscordFacts::from_value`, then call `handle_event` from the owning
//   profile's bound activity scope.
//
// E2E seam: this build cannot run cargo, so the parent compiles and wires.

#![deny(warnings)]

use std::rc::Rc;

use serde_json::{Value, json};

use crate::gateway_discord::{self, DiscordFacts};

// Adapter identity. Labels only, not live client declarations.
pub const ADAPTER_NAME: &str = "discord";
pub const TRANSPORT_LABEL: &str = "gateway+rest";
// Bounded number of outbound text chunks/embeds per dispatch.
pub const DEFAULT_MAX_CHUNKS: usize = 8;
// Maximum admitted allowlist entries; anything past this is ignored.
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;

// --------------------------------------------------------------------------- //
// Closed error vocabulary (never carries a raw event, identifier or secret)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    UnauthorizedGuild,
    UnauthorizedChannel,
    UnauthorizedUser,
    WrongBot,
    MalformedEvent,
    PayloadTooLarge,
    OversizedEmbed,
    Declined,
    SendFailed,
}

impl DiscordError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::UnauthorizedGuild => "unauthorized_guild",
            Self::UnauthorizedChannel => "unauthorized_channel",
            Self::UnauthorizedUser => "unauthorized_user",
            Self::WrongBot => "wrong_bot",
            Self::MalformedEvent => "malformed_event",
            Self::PayloadTooLarge => "payload_too_large",
            Self::OversizedEmbed => "oversized_embed",
            Self::Declined => "declined",
            Self::SendFailed => "send_failed",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: Discord transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: Discord bot identity is not configured",
            Self::UnauthorizedGuild => "refused: guild is not allowlisted",
            Self::UnauthorizedChannel => "refused: channel is not allowlisted",
            Self::UnauthorizedUser => "refused: sender is not authorized",
            Self::WrongBot => "refused: delivery bot differs from the receiving bot",
            Self::MalformedEvent => "refused: Discord event is malformed",
            Self::PayloadTooLarge => "refused: attachment exceeds the configured cap",
            Self::OversizedEmbed => "refused: embed exceeds the configured cap",
            Self::Declined => "refused: event declined by admission policy",
            Self::SendFailed => "refused: Discord transport rejected the operation",
        }
    }
}

impl std::fmt::Display for DiscordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for DiscordError {}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected client. No implementation opens a socket.
// --------------------------------------------------------------------------- //

pub trait DiscordTransport {
    // Send one already-validated text chunk to a channel or thread.
    fn send_message(&self, channel_id: &str, text: &str) -> Result<(), DiscordError>;
    // Send an embed (title + description) after core shaping/truncation.
    fn send_embed(
        &self,
        channel_id: &str,
        title: &str,
        description: &str,
    ) -> Result<(), DiscordError>;
    // Add a reaction to a message.
    fn react(&self, channel_id: &str, message_id: &str, emoji: &str) -> Result<(), DiscordError>;
    // Create a thread on a channel/message with a bounded name.
    fn create_thread(
        &self,
        channel_id: &str,
        message_id: &str,
        name: &str,
    ) -> Result<(), DiscordError>;
    // Component shape. The default shares the text seam so a fake only has to
    // implement the four methods above; a real client may override it.
    fn send_components(
        &self,
        channel_id: &str,
        text: &str,
        _label: &str,
        _options: &[String],
        _placeholder: &str,
    ) -> Result<(), DiscordError> {
        self.send_message(channel_id, text)
    }
}

// --------------------------------------------------------------------------- //
// Explicit injected config and bounds
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscordCaps {
    pub max_message_length: usize,
    pub embed_title_limit: usize,
    // Hard ceiling for one embed description; raw text beyond
    // `max_embed_chars * max_chunks` is refused, not silently mangled.
    pub max_embed_chars: usize,
    pub button_label_limit: usize,
    pub select_field_limit: usize,
    pub select_placeholder_limit: usize,
    pub max_attachment_bytes: i64,
    pub max_chunks: usize,
}

impl DiscordCaps {
    // Bounded defaults mirror the pinned Python adapter / pure core constants.
    pub fn bounded() -> Self {
        Self {
            max_message_length: gateway_discord::MAX_MESSAGE_LENGTH as usize,
            embed_title_limit: gateway_discord::EMBED_TITLE_LIMIT as usize,
            max_embed_chars: gateway_discord::MAX_MESSAGE_LENGTH as usize,
            button_label_limit: gateway_discord::BUTTON_LABEL_LIMIT as usize,
            select_field_limit: gateway_discord::SELECT_FIELD_LIMIT as usize,
            select_placeholder_limit: gateway_discord::SELECT_PLACEHOLDER_LIMIT as usize,
            max_attachment_bytes: gateway_discord::MAX_ATTACHMENT_BYTES,
            max_chunks: DEFAULT_MAX_CHUNKS,
        }
    }
}

impl Default for DiscordCaps {
    fn default() -> Self {
        Self::bounded()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordConfig {
    pub bot_id: String,
    pub profile: String,
    pub allowed_guilds: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub allowed_users: Vec<String>,
    pub allowed_roles: Vec<String>,
    pub ignored_channels: Vec<String>,
    pub free_channels: Vec<String>,
    // Explicit operator opt-in. Empty allowlists admit nobody by default.
    pub allow_all_users: bool,
    pub caps: DiscordCaps,
}

impl DiscordConfig {
    pub fn new(bot_id: impl Into<String>, profile: impl Into<String>) -> Self {
        Self {
            bot_id: bot_id.into(),
            profile: profile.into(),
            allowed_guilds: Vec::new(),
            allowed_channels: Vec::new(),
            allowed_users: Vec::new(),
            allowed_roles: Vec::new(),
            ignored_channels: Vec::new(),
            free_channels: Vec::new(),
            allow_all_users: false,
            caps: DiscordCaps::bounded(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Pure helpers: string reads, allowlists, mention stripping
// --------------------------------------------------------------------------- //

fn string(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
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

fn coerce_allow(raw: &[String]) -> Vec<String> {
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

// Consume `<@id>`, `<@!id>`, `<@&id>` and `<#id>` forms, then collapse whitespace. Never
// echoes the raw body into an error; this is the admitted text only.
// Python `_self_is_explicitly_mentioned` + `normalized_content.replace(f"<@{bot_id}>", "")`:
// the receiving bot's own mention is removed by EXACT id first — a real Discord id is numeric,
// but the token is not guaranteed to be digits-only, so a `\d+`-shaped stripper alone is not
// Python parity. Other users' digit-id mentions are then stripped.
#[allow(dead_code)]
fn strip_mentions(text: &str, bot_id: &str) -> String {
    let mut owned = text.to_string();
    if !bot_id.is_empty() {
        owned = owned
            .replace(&format!("<@{bot_id}>"), "")
            .replace(&format!("<@!{bot_id}>"), "");
    }
    let chars: Vec<char> = owned.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        if index + 3 < chars.len()
            && chars[index] == '<'
            && (chars[index + 1] == '@' || chars[index + 1] == '#')
        {
            let mut cursor = index + 2;
            if cursor < chars.len() && (chars[cursor] == '!' || chars[cursor] == '&') {
                cursor += 1;
            }
            let mut end = cursor;
            while end < chars.len() && (chars[end].is_ascii_digit() || chars[end] == '-') {
                end += 1;
            }
            if end < chars.len() && chars[end] == '>' {
                index = end + 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    let collected: String = out.into_iter().collect();
    collected
        .split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ")
}

fn content_from(raw: &Value) -> String {
    let top = string(raw, "content");
    if !top.is_empty() {
        return top;
    }
    let text = string(raw, "text");
    if !text.is_empty() {
        return text;
    }
    string(raw.get("event").unwrap_or(&Value::Null), "content")
}

// Map a closed reason from the pure core onto the adapter's closed error
// vocabulary. Benign drops become `Ignored` upstream; policy/security drops
// become a static refusal. The reason string itself is never emitted.
fn reason_to_error(reason: &str) -> DiscordError {
    match reason {
        "self_echo" | "nonconversational" | "duplicate" | "bot_origin" | "channel_ignored" => {
            DiscordError::Declined
        }
        "malformed" | "missing_ids" | "unknown_event" => DiscordError::MalformedEvent,
        "unbound_secondary" | "unscoped_gate" | "unserved_profile" => DiscordError::UnboundProfile,
        "unknown_guild_or_channel" => DiscordError::UnauthorizedChannel,
        "channel_not_allowed" => DiscordError::UnauthorizedChannel,
        "no_allowlist"
        | "user_not_allowed"
        | "bots_disabled"
        | "bot_not_mentioned"
        | "other_bots_mentioned"
        | "mention_required" => DiscordError::UnauthorizedUser,
        "no_delivery_adapter" => DiscordError::NoTransport,
        "wrong_bot" => DiscordError::WrongBot,
        "attachment_too_large" => DiscordError::PayloadTooLarge,
        _ => DiscordError::Declined,
    }
}

fn is_benign_reason(reason: &str) -> bool {
    matches!(
        reason,
        "self_echo" | "nonconversational" | "duplicate" | "bot_origin" | "channel_ignored"
    )
}

// --------------------------------------------------------------------------- //
// Ingress types
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundEvent {
    pub text: String,
    pub channel_id: String,
    pub thread_id: String,
    pub parent_id: String,
    pub guild_id: String,
    pub chat_type: String,
    pub command: String,
    pub command_value: String,
    pub user_id: String,
    pub message_id: String,
    pub target_id: String,
    pub thread_action: String,
    pub thread_name: String,
}

// Public enum: boxing Admitted would change its payload type for downstream callers,
// so keep the value inline and waive the size lint instead.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admitted(InboundEvent),
    Ignored,
    Refused(DiscordError),
}

impl IngressVerdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, IngressVerdict::Admitted(_))
    }

    pub fn refusal(&self) -> Option<DiscordError> {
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
    Embed,
    Components,
    Mixed,
    React,
    Thread,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    pub channel_id: String,
    pub thread_id: String,
    pub guild_id: String,
    pub profile: String,
    pub bot_id: String,
    pub kind: OutboundKind,
    pub text: String,
    pub embed_title: String,
    pub embed_description: String,
    pub component_label: String,
    pub select_placeholder: String,
    pub select_options: Vec<String>,
    // Message id a reaction or new thread attaches to.
    pub anchor_id: String,
    pub emoji: String,
    pub thread_name: String,
}

impl OutboundMessage {
    pub fn text(channel_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            channel_id: channel_id.into(),
            thread_id: String::new(),
            guild_id: String::new(),
            profile: String::new(),
            bot_id: String::new(),
            kind: OutboundKind::Text,
            text: text.into(),
            embed_title: String::new(),
            embed_description: String::new(),
            component_label: String::new(),
            select_placeholder: String::new(),
            select_options: Vec::new(),
            anchor_id: String::new(),
            emoji: String::new(),
            thread_name: String::new(),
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
    RefusedUnauthorizedChannel,
    RefusedWrongBot,
    RefusedOversizedEmbed,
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

pub struct DiscordAdapter {
    config: DiscordConfig,
    transport: Option<Rc<dyn DiscordTransport>>,
}

impl std::fmt::Debug for DiscordAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscordAdapter")
            .field("profile", &self.config.profile.trim())
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl DiscordAdapter {
    // No transport: every action that would touch the wire refuses closed.
    pub fn new(config: DiscordConfig) -> Self {
        Self {
            config,
            transport: None,
        }
    }

    pub fn with_transport(config: DiscordConfig, transport: Rc<dyn DiscordTransport>) -> Self {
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

    fn channel_permitted(&self, channel_id: &str) -> bool {
        contains_allow(&self.config.allowed_channels, channel_id)
    }

    fn guild_permitted(&self, guild_id: &str) -> bool {
        if guild_id.trim().is_empty() {
            return false;
        }
        contains_allow(&self.config.allowed_guilds, guild_id)
    }

    // Replace host-supplied identity/authorization fields with the values bound
    // at construction. A raw event can never widen its own admission.
    fn enforce_config(&self, facts: &mut DiscordFacts, raw: &Value) {
        let content = content_from(raw);
        let event_channel = facts.event.channel_id.clone();
        let event_guild = facts.event.guild_id.clone();

        if facts.identity.channel_id.is_empty() {
            facts.identity.channel_id = event_channel.clone();
        }
        if facts.identity.guild_id.is_empty() {
            facts.identity.guild_id = event_guild.clone();
        }
        if facts.identity.content.is_empty() {
            facts.identity.content = content.clone();
        }
        // Shape verdicts are computed from message content; keep an empty source from
        // hiding the mention-stripped body.
        if facts.shape.content.is_empty() {
            facts.shape.content = content.clone();
        }
        if facts.auth.channel_id.is_empty() {
            facts.auth.channel_id = event_channel.clone();
        }
        if facts.auth.guild_id.is_empty() {
            facts.auth.guild_id = event_guild.clone();
        }
        if facts.auth.actor_id.is_empty() {
            facts.auth.actor_id = string(raw, "user_id");
        }
        if facts.profile.channel_id.is_empty() {
            facts.profile.channel_id = event_channel.clone();
        }
        if facts.profile.chat_id.is_empty() {
            facts.profile.chat_id = event_channel.clone();
        }
        if facts.profile.guild_id.is_empty() {
            facts.profile.guild_id = event_guild.clone();
        }

        let channel_id = facts.auth.channel_id.clone();
        let guild_id = facts.auth.guild_id.clone();
        let is_dm = facts.event.is_dm || facts.profile.is_dm;
        let channel_known = self.channel_permitted(&channel_id);
        let guild_known = is_dm || self.guild_permitted(&guild_id);

        facts.auth.is_dm = is_dm;
        facts.profile.is_dm = is_dm;
        facts.identity.is_dm = is_dm;
        facts.auth.channel_known = channel_known;
        facts.auth.guild_known = guild_known;
        facts.auth.channel_keys = if channel_known {
            vec![channel_id]
        } else {
            Vec::new()
        };
        facts.auth.allowed_channels = coerce_allow(&self.config.allowed_channels);
        facts.auth.ignored_channels = coerce_allow(&self.config.ignored_channels);
        facts.auth.free_channels = coerce_allow(&self.config.free_channels);
        facts.auth.allowed_users = coerce_allow(&self.config.allowed_users);
        facts.auth.allowed_roles = coerce_allow(&self.config.allowed_roles);
        facts.auth.bot_id = self.config.bot_id.trim().to_string();
        facts.auth.allow_all_users = self.config.allow_all_users;
        facts.auth.gateway_allow_all_users = false;
        facts.auth.allow_bots = gateway_discord::DEFAULT_ALLOW_BOTS.to_string();
        facts.auth.require_mention = gateway_discord::DEFAULT_REQUIRE_MENTION;
        facts.auth.bots_require_inline_mention =
            gateway_discord::DEFAULT_BOTS_REQUIRE_INLINE_MENTION;
        facts.auth.ignore_no_mention = gateway_discord::DEFAULT_IGNORE_NO_MENTION;
        facts.auth.pairing_approved = false;
        facts.auth.role_authorized = !facts.auth.allowed_roles.is_empty();

        facts.profile.chat_known = channel_known;
        facts.profile.guild_known = guild_known;
        facts.profile.profile_bound = true;
        facts.profile.is_secondary = false;
        facts.profile.multiplex_active = false;
        facts.profile.scope_bound = true;
        facts.profile.route_profile.clear();
        facts.profile.transport_profile = self.config.profile.trim().to_string();
        facts.profile.runtime_profile = self.config.profile.trim().to_string();
        facts.profile.delivery_profile_override.clear();
        facts.profile.delivery_adapter_present = self.transport.is_some();
        facts.profile.served_profiles = vec![self.config.profile.trim().to_string()];
        facts.profile.bot_owner_profile = self.config.profile.trim().to_string();
        facts.profile.allow_all_users = self.config.allow_all_users;
        facts.profile.allowed_users = coerce_allow(&self.config.allowed_users);
        facts.profile.allowed_roles = coerce_allow(&self.config.allowed_roles);

        facts.media.max_bytes = self.config.caps.max_attachment_bytes;
        facts.shape.max_message_length = self.config.caps.max_message_length as i64;
        facts.shape.embed_title_limit = self.config.caps.embed_title_limit as i64;
        facts.shape.button_label_limit = self.config.caps.button_label_limit as i64;
        facts.shape.select_field_limit = self.config.caps.select_field_limit as i64;
        facts.shape.select_placeholder_limit = self.config.caps.select_placeholder_limit as i64;
    }

    // Normalize one SDK callback (already shaped as the nested fact `Value`)
    // into an admission verdict. Admission happens BEFORE any side effect.
    pub fn handle_event(&self, raw: &Value) -> IngressVerdict {
        if self.config.profile.trim().is_empty() {
            return IngressVerdict::Refused(DiscordError::UnboundProfile);
        }
        if self.transport.is_none() {
            return IngressVerdict::Refused(DiscordError::NoTransport);
        }
        if self.config.bot_id.trim().is_empty() {
            return IngressVerdict::Refused(DiscordError::NotConfigured);
        }
        // Explicit receiving-bot stamp: an event for a different bot is never
        // admitted by this adapter, even if every other fact would pass.
        let stamped_bot = string(raw, "bot_id");
        if !stamped_bot.is_empty() && stamped_bot != self.config.bot_id.trim() {
            return IngressVerdict::Refused(DiscordError::WrongBot);
        }
        if !raw.is_object() {
            return IngressVerdict::Refused(DiscordError::MalformedEvent);
        }

        let mut facts = DiscordFacts::from_value(raw);
        self.enforce_config(&mut facts, raw);
        let raw_text = content_from(raw);
        let verdict = gateway_discord::decide(&facts);

        if verdict.decision == "ignore" {
            return IngressVerdict::Ignored;
        }
        if verdict.decision == "refuse" {
            if is_benign_reason(&verdict.reason) {
                return IngressVerdict::Ignored;
            }
            return IngressVerdict::Refused(reason_to_error(&verdict.reason));
        }
        if !verdict.no_wrong_bot_delivery {
            return IngressVerdict::Refused(DiscordError::WrongBot);
        }
        if verdict.decision != "accept" {
            return IngressVerdict::Refused(DiscordError::Declined);
        }

        // text output comes from `verdict.shape.chunks`; raw content needs no separate extraction
        let command = if verdict.routing.kind == "command" {
            verdict.command.name.clone()
        } else {
            String::new()
        };
        IngressVerdict::Admitted(InboundEvent {
            text: strip_mentions(&raw_text, self.config.bot_id.trim()),
            channel_id: verdict.identity.chat_id.clone(),
            thread_id: verdict.identity.session_thread_id.clone(),
            parent_id: verdict.identity.parent_chat_id.clone(),
            guild_id: facts.auth.guild_id.clone(),
            chat_type: verdict.identity.chat_type.clone(),
            command,
            command_value: verdict.command.coerced_value.clone(),
            user_id: facts.auth.actor_id.clone(),
            message_id: facts.event.message_id.clone(),
            target_id: verdict.identity.target_id.clone(),
            thread_action: verdict.identity.thread_action.clone(),
            thread_name: verdict.identity.thread_name.clone(),
        })
    }

    // Build the pure shape verdict for one outbound message. Only `shape` is
    // consumed; the other sections of `decide` are intentionally left empty
    // here because egress gates are enforced by this adapter, not re-derived.
    fn shape_of(&self, message: &OutboundMessage) -> gateway_discord::ShapeVerdict {
        let has_embed = matches!(message.kind, OutboundKind::Embed | OutboundKind::Mixed);
        let has_components = matches!(message.kind, OutboundKind::Components | OutboundKind::Mixed);
        let raw = json!({
            "shape": {
                "content": message.text,
                "max_message_length": self.config.caps.max_message_length,
                "embed_title": message.embed_title,
                "embed_description": message.embed_description,
                "component_label": message.component_label,
                "select_placeholder": message.select_placeholder,
                "select_options": message.select_options,
                "button_label_limit": self.config.caps.button_label_limit,
                "select_field_limit": self.config.caps.select_field_limit,
                "select_placeholder_limit": self.config.caps.select_placeholder_limit,
                "embed_title_limit": self.config.caps.embed_title_limit,
                "has_embed": has_embed,
                "has_components": has_components,
                "allow_everyone": false,
                "allow_roles": false,
                "allow_users": false,
                "allow_replied_user": false
            }
        });
        gateway_discord::decide(&DiscordFacts::from_value(&raw)).shape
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
        if self.transport.is_none() {
            return refused(OutboundVerdict::RefusedNoTransport);
        }
        if self.config.bot_id.trim().is_empty() {
            return refused(OutboundVerdict::RefusedNotConfigured);
        }
        if !message.bot_id.trim().is_empty() && message.bot_id.trim() != self.config.bot_id.trim() {
            return refused(OutboundVerdict::RefusedWrongBot);
        }
        let target = if message.thread_id.trim().is_empty() {
            message.channel_id.trim()
        } else {
            message.thread_id.trim()
        };
        let parent_allowed = self.channel_permitted(&message.channel_id)
            || self
                .config
                .allowed_channels
                .iter()
                .take(MAX_ALLOWLIST_ENTRIES)
                .any(|entry| {
                    entry.trim() == message.thread_id.trim() && !message.thread_id.trim().is_empty()
                });
        if !parent_allowed || target.is_empty() {
            return refused(OutboundVerdict::RefusedUnauthorizedChannel);
        }
        if !message.guild_id.trim().is_empty() && !self.guild_permitted(&message.guild_id) {
            return refused(OutboundVerdict::RefusedUnauthorizedChannel);
        }

        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => return refused(OutboundVerdict::RefusedNoTransport),
        };

        // Reaction and thread actions use their dedicated injected seams.
        match message.kind {
            OutboundKind::React => {
                if message.emoji.trim().is_empty() || message.anchor_id.trim().is_empty() {
                    return refused(OutboundVerdict::RefusedMalformed);
                }
                return match transport.react(target, message.anchor_id.trim(), message.emoji.trim())
                {
                    Ok(()) => DispatchResult {
                        verdict: OutboundVerdict::Admitted,
                        sent: 1,
                        truncated: false,
                    },
                    Err(_) => refused(OutboundVerdict::SendFailed),
                };
            }
            OutboundKind::Thread => {
                if message.thread_name.trim().is_empty() {
                    return refused(OutboundVerdict::RefusedMalformed);
                }
                let anchor = if message.anchor_id.trim().is_empty() {
                    ""
                } else {
                    message.anchor_id.trim()
                };
                return match transport.create_thread(target, anchor, message.thread_name.trim()) {
                    Ok(()) => DispatchResult {
                        verdict: OutboundVerdict::Admitted,
                        sent: 1,
                        truncated: false,
                    },
                    Err(_) => refused(OutboundVerdict::SendFailed),
                };
            }
            OutboundKind::Text
            | OutboundKind::Embed
            | OutboundKind::Components
            | OutboundKind::Mixed => {}
        }

        let hard_ceiling = self
            .config
            .caps
            .max_embed_chars
            .saturating_mul(self.config.caps.max_chunks);
        if message.embed_description.chars().count() > hard_ceiling
            || self.config.caps.embed_title_limit == 0
            || self.config.caps.max_message_length == 0
        {
            return refused(OutboundVerdict::RefusedOversizedEmbed);
        }

        let shape = self.shape_of(message);
        let truncated = shape.truncated;
        let sent = match shape.kind.as_str() {
            "text" => {
                let mut count = 0usize;
                if shape.chunks.is_empty() {
                    return refused(OutboundVerdict::RefusedMalformed);
                }
                if shape.chunks.len() > self.config.caps.max_chunks {
                    return refused(OutboundVerdict::RefusedOversizedEmbed);
                }
                for chunk in &shape.chunks {
                    if transport.send_message(target, chunk).is_err() {
                        return DispatchResult {
                            verdict: OutboundVerdict::SendFailed,
                            sent: count,
                            truncated,
                        };
                    }
                    count += 1;
                }
                count
            }
            "embed" => {
                if shape.embed_description.is_empty() && shape.embed_title.is_empty() {
                    return refused(OutboundVerdict::RefusedMalformed);
                }
                match transport.send_embed(target, &shape.embed_title, &shape.embed_description) {
                    Ok(()) => 1,
                    Err(_) => return refused(OutboundVerdict::SendFailed),
                }
            }
            "components" | "mixed" => {
                let text = shape.chunks.first().cloned().unwrap_or_default();
                match transport.send_components(
                    target,
                    &text,
                    &shape.component_label,
                    &shape.select_options,
                    &shape.select_placeholder,
                ) {
                    Ok(()) => 1,
                    Err(_) => return refused(OutboundVerdict::SendFailed),
                }
            }
            _ => return refused(OutboundVerdict::Declined),
        };
        DispatchResult {
            verdict: OutboundVerdict::Admitted,
            sent,
            truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    type ComponentCall = (String, String, String, Vec<String>, String);

    #[derive(Debug, Default)]
    struct FakeTransport {
        messages: RefCell<Vec<(String, String)>>,
        embeds: RefCell<Vec<(String, String, String)>>,
        reactions: RefCell<Vec<(String, String, String)>>,
        threads: RefCell<Vec<(String, String, String)>>,
        components: RefCell<Vec<ComponentCall>>,
    }

    impl FakeTransport {
        fn messages(&self) -> Vec<(String, String)> {
            self.messages.borrow().clone()
        }

        fn embeds(&self) -> Vec<(String, String, String)> {
            self.embeds.borrow().clone()
        }

        fn reactions(&self) -> Vec<(String, String, String)> {
            self.reactions.borrow().clone()
        }

        fn threads(&self) -> Vec<(String, String, String)> {
            self.threads.borrow().clone()
        }
    }

    impl DiscordTransport for FakeTransport {
        fn send_message(&self, channel_id: &str, text: &str) -> Result<(), DiscordError> {
            self.messages
                .borrow_mut()
                .push((channel_id.to_string(), text.to_string()));
            Ok(())
        }

        fn send_embed(
            &self,
            channel_id: &str,
            title: &str,
            description: &str,
        ) -> Result<(), DiscordError> {
            self.embeds.borrow_mut().push((
                channel_id.to_string(),
                title.to_string(),
                description.to_string(),
            ));
            Ok(())
        }

        fn react(
            &self,
            channel_id: &str,
            message_id: &str,
            emoji: &str,
        ) -> Result<(), DiscordError> {
            self.reactions.borrow_mut().push((
                channel_id.to_string(),
                message_id.to_string(),
                emoji.to_string(),
            ));
            Ok(())
        }

        fn create_thread(
            &self,
            channel_id: &str,
            message_id: &str,
            name: &str,
        ) -> Result<(), DiscordError> {
            self.threads.borrow_mut().push((
                channel_id.to_string(),
                message_id.to_string(),
                name.to_string(),
            ));
            Ok(())
        }

        fn send_components(
            &self,
            channel_id: &str,
            text: &str,
            label: &str,
            options: &[String],
            placeholder: &str,
        ) -> Result<(), DiscordError> {
            self.components.borrow_mut().push((
                channel_id.to_string(),
                text.to_string(),
                label.to_string(),
                options.to_vec(),
                placeholder.to_string(),
            ));
            Ok(())
        }
    }

    fn config() -> DiscordConfig {
        let mut config = DiscordConfig::new("bot-1", "default");
        config.allowed_guilds = vec!["g1".into()];
        config.allowed_channels = vec!["c1".into()];
        config.allowed_users = vec!["u1".into()];
        config
    }

    fn adapter() -> (DiscordAdapter, Rc<FakeTransport>) {
        let fake = Rc::new(FakeTransport::default());
        let adapter = DiscordAdapter::with_transport(config(), fake.clone());
        (adapter, fake)
    }

    fn base_event() -> Value {
        json!({
            "bot_id": "bot-1",
            "content": "<@bot-1> deploy now",
            "event": {
                "kind": "message", "message_id": "m1", "channel_id": "c1", "guild_id": "g1",
                "message_type": "default", "has_actor": true, "self_authored": false,
                "author_bot": false, "webhook": false, "dedup_seen": false, "emoji": "",
                "mentioned_self": true, "raw_mentioned_self": true, "mentioned_others": false,
                "in_bot_thread": false, "is_thread": false, "is_dm": false
            },
            "command": {
                "name": "", "option_name": "", "option_type": 1, "raw_value": "",
                "required": false, "autocomplete": false, "choice_values": [],
                "choice_labels": [], "channel_types": [], "resolved_channel_type": "",
                "has_min": false, "min_value": 0, "has_max": false, "max_value": 0,
                "has_min_length": false, "min_length": 0, "has_max_length": false,
                "max_length": 0, "authorized": true, "autocomplete_query": "",
                "skill_entries": [], "choice_limit": 25, "text_limit": 100
            },
            "identity": {
                "channel_id": "c1", "guild_id": "g1", "parent_id": "", "is_thread": false,
                "is_dm": false, "is_forum_parent": false, "reply_to_mode": "first",
                "reply_to": "", "reference_message_id": "", "reference_resolved_id": "",
                "metadata_thread_id": "", "auto_thread_enabled": false,
                "auto_thread_created": false, "auto_thread_failed": false,
                "created_thread_id": "", "content": "", "no_thread_channel": false,
                "free_response_channel": false, "free_response_auto_thread": false,
                "voice_linked": false, "is_reply_message": false
            },
            "auth": {
                "kind": "message", "actor_id": "u1", "bot_id": "", "author_bot": false,
                "webhook": false, "self_authored": false, "is_dm": false, "guild_id": "g1",
                "channel_id": "c1", "channel_known": false, "guild_known": false,
                "role_ids": [], "allowed_users": [], "allowed_roles": [],
                "allowed_channels": [], "ignored_channels": [], "channel_keys": [],
                "free_channels": [], "allow_all_users": true, "gateway_allow_all_users": false,
                "allow_bots": "none", "pairing_approved": false,
                "dm_role_auth_guild": false, "guild_member_role_ids": [],
                "require_mention": true, "mentioned_self": true, "raw_mentioned_self": true,
                "mentioned_others": false, "bot_tag_continuation": false, "in_bot_thread": false,
                "bots_require_inline_mention": true, "ignore_no_mention": true,
                "role_authorized": false
            },
            "shape": {
                "content": "", "max_message_length": 4096, "embed_title": "",
                "embed_description": "", "component_label": "", "select_placeholder": "",
                "select_options": [], "button_label_limit": 80, "select_field_limit": 100,
                "select_placeholder_limit": 150, "embed_title_limit": 256, "has_embed": false,
                "has_components": false, "allow_everyone": false, "allow_roles": false,
                "allow_users": false, "allow_replied_user": false
            },
            "media": {
                "content_type": "text/plain", "is_voice_message": false,
                "has_duration_waveform": false, "size_bytes": 128, "max_bytes": 0,
                "has_attachment": false, "voice_active": false, "voice_channel_id": ""
            },
            "dedup": {
                "message_id": "m1", "seen_at_ms": null, "now_ms": 1_000_000,
                "ttl_ms": 300_000, "cache_size": 2000, "order": [], "claim": true,
                "auto_thread_starter_id": ""
            },
            "profile": {
                "chat_id": "c1", "guild_id": "g1", "channel_id": "c1", "is_dm": false,
                "chat_known": false, "guild_known": false, "profile_bound": false,
                "is_secondary": false, "multiplex_active": false, "scope_bound": false,
                "transport_profile": "", "runtime_profile": "", "route_profile": "",
                "served_profiles": [], "bot_owner_profile": "", "delivery_profile_override": "",
                "delivery_adapter_present": false, "allow_all_users": false,
                "allowed_users": [], "allowed_roles": []
            }
        })
    }

    fn outbound(kind: OutboundKind) -> OutboundMessage {
        let mut message = OutboundMessage::text("c1", "hello");
        message.profile = "default".into();
        message.bot_id = "bot-1".into();
        message.guild_id = "g1".into();
        message.kind = kind;
        message
    }

    #[test]
    fn message_admitted_with_mention_stripped_text() {
        let (adapter, _fake) = adapter();
        let verdict = adapter.handle_event(&base_event());
        let inbound = match verdict {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted message, got {other:?}"),
        };
        assert_eq!(inbound.text, "deploy now");
        assert_eq!(inbound.channel_id, "c1");
        assert_eq!(inbound.guild_id, "g1");
        assert_eq!(inbound.chat_type, "group");
        assert_eq!(inbound.user_id, "u1");
        assert_eq!(inbound.message_id, "m1");
        assert_eq!(inbound.command, "");
        assert!(inbound.thread_id.is_empty());
    }

    #[test]
    fn slash_command_admitted() {
        let (adapter, _fake) = adapter();
        let mut raw = base_event();
        raw["event"]["kind"] = json!("slash");
        raw["event"]["message_type"] = json!("command");
        raw["command"]["name"] = json!("deploy");
        raw["command"]["raw_value"] = json!("prod");
        let inbound = match adapter.handle_event(&raw) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted command, got {other:?}"),
        };
        assert_eq!(inbound.command, "deploy");
        assert_eq!(inbound.command_value, "prod");
    }

    #[test]
    fn reaction_and_thread_events_admitted() {
        let (adapter, _fake) = adapter();
        let mut reaction = base_event();
        reaction["content"] = json!("");
        reaction["event"]["kind"] = json!("reaction_added");
        reaction["event"]["message_id"] = json!("m0");
        reaction["event"]["emoji"] = json!("ðŸš€");
        let inbound = match adapter.handle_event(&reaction) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted reaction, got {other:?}"),
        };
        assert_eq!(inbound.message_id, "m0");

        let mut thread = base_event();
        thread["event"]["kind"] = json!("thread_created");
        thread["identity"]["is_thread"] = json!(true);
        thread["identity"]["parent_id"] = json!("c1");
        let inbound = match adapter.handle_event(&thread) {
            IngressVerdict::Admitted(inbound) => inbound,
            other => panic!("expected an admitted thread event, got {other:?}"),
        };
        assert_eq!(inbound.chat_type, "thread");
        assert_eq!(inbound.thread_id, "c1");
        assert_eq!(inbound.parent_id, "c1");
    }

    #[test]
    fn unauthorized_user_and_channel_refuse_closed() {
        let (adapter, _fake) = adapter();
        let mut raw = base_event();
        raw["auth"]["actor_id"] = json!("mallory");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(DiscordError::UnauthorizedUser)
        );

        let mut raw = base_event();
        raw["event"]["channel_id"] = json!("c2");
        raw["auth"]["channel_id"] = json!("c2");
        raw["profile"]["channel_id"] = json!("c2");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(DiscordError::UnauthorizedChannel)
        );

        let mut raw = base_event();
        raw["event"]["guild_id"] = json!("g2");
        raw["auth"]["guild_id"] = json!("g2");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(DiscordError::UnauthorizedChannel)
        );
    }

    #[test]
    fn wrong_bot_stamp_refuses_closed() {
        let (adapter, _fake) = adapter();
        let mut raw = base_event();
        raw["bot_id"] = json!("other-bot");
        assert_eq!(
            adapter.handle_event(&raw),
            IngressVerdict::Refused(DiscordError::WrongBot)
        );
    }

    #[test]
    fn dispatch_routes_text_and_reaction_and_thread() {
        let (adapter, fake) = adapter();
        let result = adapter.dispatch(&outbound(OutboundKind::Text));
        assert_eq!(result.verdict, OutboundVerdict::Admitted);
        assert_eq!(result.sent, 1);
        assert_eq!(
            fake.messages(),
            vec![("c1".to_string(), "hello".to_string())]
        );

        let mut react = outbound(OutboundKind::React);
        react.anchor_id = "m0".into();
        react.emoji = "ðŸš€".into();
        assert_eq!(adapter.dispatch(&react).verdict, OutboundVerdict::Admitted);
        assert_eq!(
            fake.reactions(),
            vec![("c1".to_string(), "m0".to_string(), "ðŸš€".to_string())]
        );

        let mut thread = outbound(OutboundKind::Thread);
        thread.anchor_id = "m0".into();
        thread.thread_name = "deploy".into();
        assert_eq!(adapter.dispatch(&thread).verdict, OutboundVerdict::Admitted);
        assert_eq!(
            fake.threads(),
            vec![("c1".to_string(), "m0".to_string(), "deploy".to_string())]
        );
    }

    #[test]
    fn embed_is_truncated_by_the_pure_core() {
        let (adapter, fake) = adapter();
        let mut message = outbound(OutboundKind::Embed);
        message.embed_title = "t".repeat(300);
        message.embed_description = "d".repeat(50);
        let result = adapter.dispatch(&message);
        assert_eq!(result.verdict, OutboundVerdict::Admitted);
        assert!(result.truncated);
        let embeds = fake.embeds();
        assert_eq!(embeds.len(), 1);
        assert_eq!(
            embeds[0].1.chars().count(),
            gateway_discord::EMBED_TITLE_LIMIT as usize
        );
        assert_eq!(embeds[0].2, "d".repeat(50));
    }

    #[test]
    fn oversized_embed_refuses_closed() {
        let mut config = config();
        config.caps.max_embed_chars = 4;
        config.caps.max_chunks = 1;
        let fake = Rc::new(FakeTransport::default());
        let adapter = DiscordAdapter::with_transport(config, fake.clone());
        let mut message = outbound(OutboundKind::Embed);
        message.embed_description = "d".repeat(50);
        assert_eq!(
            adapter.dispatch(&message).verdict,
            OutboundVerdict::RefusedOversizedEmbed
        );
        assert!(fake.embeds().is_empty());
    }

    #[test]
    fn no_transport_and_unbound_profile_refuse_closed() {
        let adapter = DiscordAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        assert_eq!(
            adapter.handle_event(&base_event()),
            IngressVerdict::Refused(DiscordError::NoTransport)
        );
        assert_eq!(
            adapter.dispatch(&outbound(OutboundKind::Text)).verdict,
            OutboundVerdict::RefusedNoTransport
        );

        let fake = Rc::new(FakeTransport::default());
        let unbound =
            DiscordAdapter::with_transport(DiscordConfig::new("bot-1", "  "), fake.clone());
        assert_eq!(
            unbound.handle_event(&base_event()),
            IngressVerdict::Refused(DiscordError::UnboundProfile)
        );
        assert_eq!(
            unbound.dispatch(&outbound(OutboundKind::Text)).verdict,
            OutboundVerdict::RefusedUnboundProfile
        );
    }

    #[test]
    fn errors_never_echo_raw_values() {
        let (adapter, _fake) = adapter();
        let mut raw = base_event();
        raw["content"] = json!("s3cr3t-token-value");
        raw["auth"]["actor_id"] = json!("mallory");
        let verdict = adapter.handle_event(&raw);
        let IngressVerdict::Refused(error) = &verdict else {
            panic!("expected a refusal, got {verdict:?}");
        };
        assert!(!error.message().contains("s3cr3t-token-value"));
        assert!(!format!("{verdict:?}").contains("s3cr3t-token-value"));

        let mut foreign = outbound(OutboundKind::Text);
        foreign.profile = "other".into();
        foreign.text = "s3cr3t-token-value".into();
        let result = adapter.dispatch(&foreign);
        assert_eq!(result.verdict, OutboundVerdict::RefusedForeignProfile);
        assert!(!format!("{result:?}").contains("s3cr3t-token-value"));
    }
}
