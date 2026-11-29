// Pure decision core for the DISCORD platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_discord_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/discord/adapter.py — event admission, slash-command canonicalization and
//     autocomplete, channel/thread identity and reply roots, component/embed caps, attachment
//     classification, dedupe claim and the outbound send target.
//   * plugins/platforms/discord/adapter_slash_auth.py — side-effect-free slash authorization and
//     the role grant stamped on an interaction event.
//   * plugins/platforms/discord/adapter_component_auth.py — button/select authorization and the
//     component chat-type label (a click in a thread gets the thread's verdict).
//   * plugins/platforms/discord/adapter_authorization.py — bot/webhook author classification.
//   * plugins/platforms/discord/adapter_config_readers.py — timeout clamps and fail-closed admin gate.
//   * plugins/platforms/discord/adapter_thread_titles.py — guarded auto-thread rename bookkeeping.
//   * gateway/platforms/base.py — UTF-16 component caps and Markdown-safe message chunking.
//   * gateway/platforms/helpers.py — MessageDeduplicator TTL / bounded eviction.
//   * gateway/AGENTS.md — one identity per event, intake-vs-delivery bot, scoped env reads fail
//     closed, no wrong-bot delivery.
//
// Purity / reuse contract:
//   No discord.py SDK, network, filesystem, clock, env, config read, secret or process-global
//   state. Every input is an injected fact in `DiscordFacts`; every output is a serializable
//   verdict. This module composes rather than duplicates the other migration topics: the transport
//   normalizer slice lives in `gateway_runtime` (the `discord_runtime` fixture), tool-schema gating
//   in `gateway_tool_catalog` and profile routing in `gateway_multiplex`. `gateway_adapters.rs`
//   is a read-only field mirror; its recorded field names are not duplicated here. Live wiring
//   (SDK callbacks, scoped gate reads, channel lookup, client binding and delivery) stays in the
//   embedding host.
//
// Fail-closed rules enforced here:
//   a self-authored echo or a nonconversational message type is dropped; an unknown guild/channel
//   refuses; no allowlist/open-mode refuses; a secondary profile under multiplex with no profile
//   binding or no scope binding refuses; a delivery profile that differs from the transport profile
//   refuses (no wrong-bot delivery); autocomplete for an unauthorized clicker returns no choices;
//   an oversized attachment is refused.

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator (accessors, constants and class defaults).
pub const SCHEMA: &str = "hermes-gateway-discord-v1";
pub const DEFAULT_ALLOW_BOTS: &str = "none";
pub const DEFAULT_REQUIRE_MENTION: bool = true;
pub const DEFAULT_BOTS_REQUIRE_INLINE_MENTION: bool = true;
pub const DEFAULT_THREAD_REQUIRE_MENTION: bool = false;
pub const DEFAULT_AUTO_THREAD: bool = true;
pub const DEFAULT_ALLOW_ALL_USERS: bool = false;
pub const DEFAULT_IGNORE_NO_MENTION: bool = true;
pub const VALID_ALLOW_BOTS: &[&str] = &["none", "mentions", "all"];
pub const CHOICE_LIMIT: i64 = 25;
pub const APP_TEXT_LIMIT: i64 = 100;
pub const BUTTON_LABEL_LIMIT: i64 = 80;
pub const SELECT_FIELD_LIMIT: i64 = 100;
pub const SELECT_PLACEHOLDER_LIMIT: i64 = 150;
pub const EMBED_TITLE_LIMIT: i64 = 256;
pub const MAX_MESSAGE_LENGTH: i64 = 4096;
pub const DEDUP_MAX_SIZE: i64 = 2000;
pub const DEDUP_TTL_MS: i64 = 300 * 1000;
pub const MAX_ATTACHMENT_BYTES: i64 = 32 * 1024 * 1024;
pub const ELLIPSIS: &str = "\u{2026}";
pub const THREAD_DEFAULT_NAME: &str = "New thread";
pub const FORUM_DEFAULT_TITLE: &str = "New forum post";
pub const REFUSAL_REASONS: &[&str] = &[
    "self_echo",
    "nonconversational",
    "duplicate",
    "malformed",
    "missing_ids",
    "bot_origin",
    "bots_disabled",
    "bot_not_mentioned",
    "unknown_guild_or_channel",
    "channel_not_allowed",
    "channel_ignored",
    "mention_required",
    "other_bots_mentioned",
    "no_allowlist",
    "user_not_allowed",
    "unbound_secondary",
    "unscoped_gate",
    "unserved_profile",
    "no_delivery_adapter",
    "wrong_bot",
    "auto_thread_failed",
    "attachment_too_large",
    "invalid_option",
    "unknown_event",
];

fn string(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn boolean(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn integer(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn optional_integer(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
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

fn contains(list: &[String], needle: &str) -> bool {
    list.iter().any(|entry| entry == needle)
}

fn intersects(left: &[String], right: &[String]) -> bool {
    left.iter().any(|entry| contains(right, entry))
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub message_id: String,
    pub channel_id: String,
    pub guild_id: String,
    pub message_type: String,
    pub has_actor: bool,
    pub self_authored: bool,
    pub author_bot: bool,
    pub webhook: bool,
    pub dedup_seen: bool,
    pub emoji: String,
    pub mentioned_self: bool,
    pub raw_mentioned_self: bool,
    pub mentioned_others: bool,
    pub in_bot_thread: bool,
    pub is_thread: bool,
    pub is_dm: bool,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            message_id: string(raw, "message_id"),
            channel_id: string(raw, "channel_id"),
            guild_id: string(raw, "guild_id"),
            message_type: string(raw, "message_type"),
            has_actor: boolean(raw, "has_actor"),
            self_authored: boolean(raw, "self_authored"),
            author_bot: boolean(raw, "author_bot"),
            webhook: boolean(raw, "webhook"),
            dedup_seen: boolean(raw, "dedup_seen"),
            emoji: string(raw, "emoji"),
            mentioned_self: boolean(raw, "mentioned_self"),
            raw_mentioned_self: boolean(raw, "raw_mentioned_self"),
            mentioned_others: boolean(raw, "mentioned_others"),
            in_bot_thread: boolean(raw, "in_bot_thread"),
            is_thread: boolean(raw, "is_thread"),
            is_dm: boolean(raw, "is_dm"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandFacts {
    pub name: String,
    pub option_name: String,
    pub option_type: i64,
    pub raw_value: String,
    pub required: bool,
    pub autocomplete: bool,
    pub choice_values: Vec<String>,
    pub choice_labels: Vec<String>,
    pub channel_types: Vec<String>,
    pub resolved_channel_type: String,
    pub has_min: bool,
    pub min_value: i64,
    pub has_max: bool,
    pub max_value: i64,
    pub has_min_length: bool,
    pub min_length: i64,
    pub has_max_length: bool,
    pub max_length: i64,
    pub authorized: bool,
    pub autocomplete_query: String,
    pub skill_entries: Vec<String>,
    pub choice_limit: i64,
    pub text_limit: i64,
}

impl CommandFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            option_name: string(raw, "option_name"),
            option_type: integer(raw, "option_type"),
            raw_value: string(raw, "raw_value"),
            required: boolean(raw, "required"),
            autocomplete: boolean(raw, "autocomplete"),
            choice_values: strings(raw, "choice_values"),
            choice_labels: strings(raw, "choice_labels"),
            channel_types: strings(raw, "channel_types"),
            resolved_channel_type: string(raw, "resolved_channel_type"),
            has_min: boolean(raw, "has_min"),
            min_value: integer(raw, "min_value"),
            has_max: boolean(raw, "has_max"),
            max_value: integer(raw, "max_value"),
            has_min_length: boolean(raw, "has_min_length"),
            min_length: integer(raw, "min_length"),
            has_max_length: boolean(raw, "has_max_length"),
            max_length: integer(raw, "max_length"),
            authorized: boolean(raw, "authorized"),
            autocomplete_query: string(raw, "autocomplete_query"),
            skill_entries: strings(raw, "skill_entries"),
            choice_limit: integer(raw, "choice_limit"),
            text_limit: integer(raw, "text_limit"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityFacts {
    pub channel_id: String,
    pub guild_id: String,
    pub parent_id: String,
    pub is_thread: bool,
    pub is_dm: bool,
    pub is_forum_parent: bool,
    pub reply_to_mode: String,
    pub reply_to: String,
    pub reference_message_id: String,
    pub reference_resolved_id: String,
    pub metadata_thread_id: String,
    pub auto_thread_enabled: bool,
    pub auto_thread_created: bool,
    pub auto_thread_failed: bool,
    pub created_thread_id: String,
    pub content: String,
    pub no_thread_channel: bool,
    pub free_response_channel: bool,
    pub free_response_auto_thread: bool,
    pub voice_linked: bool,
    pub is_reply_message: bool,
}

impl IdentityFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            channel_id: string(raw, "channel_id"),
            guild_id: string(raw, "guild_id"),
            parent_id: string(raw, "parent_id"),
            is_thread: boolean(raw, "is_thread"),
            is_dm: boolean(raw, "is_dm"),
            is_forum_parent: boolean(raw, "is_forum_parent"),
            reply_to_mode: string(raw, "reply_to_mode"),
            reply_to: string(raw, "reply_to"),
            reference_message_id: string(raw, "reference_message_id"),
            reference_resolved_id: string(raw, "reference_resolved_id"),
            metadata_thread_id: string(raw, "metadata_thread_id"),
            auto_thread_enabled: boolean(raw, "auto_thread_enabled"),
            auto_thread_created: boolean(raw, "auto_thread_created"),
            auto_thread_failed: boolean(raw, "auto_thread_failed"),
            created_thread_id: string(raw, "created_thread_id"),
            content: string(raw, "content"),
            no_thread_channel: boolean(raw, "no_thread_channel"),
            free_response_channel: boolean(raw, "free_response_channel"),
            free_response_auto_thread: boolean(raw, "free_response_auto_thread"),
            voice_linked: boolean(raw, "voice_linked"),
            is_reply_message: boolean(raw, "is_reply_message"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthFacts {
    pub kind: String,
    pub actor_id: String,
    pub bot_id: String,
    pub author_bot: bool,
    pub webhook: bool,
    pub self_authored: bool,
    pub is_dm: bool,
    pub guild_id: String,
    pub channel_id: String,
    pub channel_known: bool,
    pub guild_known: bool,
    pub role_ids: Vec<String>,
    pub allowed_users: Vec<String>,
    pub allowed_roles: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub ignored_channels: Vec<String>,
    pub channel_keys: Vec<String>,
    pub free_channels: Vec<String>,
    pub allow_all_users: bool,
    pub gateway_allow_all_users: bool,
    pub allow_bots: String,
    pub pairing_approved: bool,
    pub dm_role_auth_guild: bool,
    pub guild_member_role_ids: Vec<String>,
    pub require_mention: bool,
    pub mentioned_self: bool,
    pub raw_mentioned_self: bool,
    pub mentioned_others: bool,
    pub bot_tag_continuation: bool,
    pub in_bot_thread: bool,
    pub bots_require_inline_mention: bool,
    pub ignore_no_mention: bool,
    pub role_authorized: bool,
}

impl AuthFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            actor_id: string(raw, "actor_id"),
            bot_id: string(raw, "bot_id"),
            author_bot: boolean(raw, "author_bot"),
            webhook: boolean(raw, "webhook"),
            self_authored: boolean(raw, "self_authored"),
            is_dm: boolean(raw, "is_dm"),
            guild_id: string(raw, "guild_id"),
            channel_id: string(raw, "channel_id"),
            channel_known: boolean(raw, "channel_known"),
            guild_known: boolean(raw, "guild_known"),
            role_ids: strings(raw, "role_ids"),
            allowed_users: strings(raw, "allowed_users"),
            allowed_roles: strings(raw, "allowed_roles"),
            allowed_channels: strings(raw, "allowed_channels"),
            ignored_channels: strings(raw, "ignored_channels"),
            channel_keys: strings(raw, "channel_keys"),
            free_channels: strings(raw, "free_channels"),
            allow_all_users: boolean(raw, "allow_all_users"),
            gateway_allow_all_users: boolean(raw, "gateway_allow_all_users"),
            allow_bots: string(raw, "allow_bots"),
            pairing_approved: boolean(raw, "pairing_approved"),
            dm_role_auth_guild: boolean(raw, "dm_role_auth_guild"),
            guild_member_role_ids: strings(raw, "guild_member_role_ids"),
            require_mention: boolean(raw, "require_mention"),
            mentioned_self: boolean(raw, "mentioned_self"),
            raw_mentioned_self: boolean(raw, "raw_mentioned_self"),
            mentioned_others: boolean(raw, "mentioned_others"),
            bot_tag_continuation: boolean(raw, "bot_tag_continuation"),
            in_bot_thread: boolean(raw, "in_bot_thread"),
            bots_require_inline_mention: boolean(raw, "bots_require_inline_mention"),
            ignore_no_mention: boolean(raw, "ignore_no_mention"),
            role_authorized: boolean(raw, "role_authorized"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeFacts {
    pub content: String,
    pub max_message_length: i64,
    pub embed_title: String,
    pub embed_description: String,
    pub component_label: String,
    pub select_placeholder: String,
    pub select_options: Vec<String>,
    pub button_label_limit: i64,
    pub select_field_limit: i64,
    pub select_placeholder_limit: i64,
    pub embed_title_limit: i64,
    pub has_embed: bool,
    pub has_components: bool,
    pub allow_everyone: bool,
    pub allow_roles: bool,
    pub allow_users: bool,
    pub allow_replied_user: bool,
}

impl ShapeFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            content: string(raw, "content"),
            max_message_length: integer(raw, "max_message_length"),
            embed_title: string(raw, "embed_title"),
            embed_description: string(raw, "embed_description"),
            component_label: string(raw, "component_label"),
            select_placeholder: string(raw, "select_placeholder"),
            select_options: strings(raw, "select_options"),
            button_label_limit: integer(raw, "button_label_limit"),
            select_field_limit: integer(raw, "select_field_limit"),
            select_placeholder_limit: integer(raw, "select_placeholder_limit"),
            embed_title_limit: integer(raw, "embed_title_limit"),
            has_embed: boolean(raw, "has_embed"),
            has_components: boolean(raw, "has_components"),
            allow_everyone: boolean(raw, "allow_everyone"),
            allow_roles: boolean(raw, "allow_roles"),
            allow_users: boolean(raw, "allow_users"),
            allow_replied_user: boolean(raw, "allow_replied_user"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFacts {
    pub content_type: String,
    pub is_voice_message: bool,
    pub has_duration_waveform: bool,
    pub size_bytes: i64,
    pub max_bytes: i64,
    pub has_attachment: bool,
    pub voice_active: bool,
    pub voice_channel_id: String,
}

impl MediaFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            content_type: string(raw, "content_type"),
            is_voice_message: boolean(raw, "is_voice_message"),
            has_duration_waveform: boolean(raw, "has_duration_waveform"),
            size_bytes: integer(raw, "size_bytes"),
            max_bytes: integer(raw, "max_bytes"),
            has_attachment: boolean(raw, "has_attachment"),
            voice_active: boolean(raw, "voice_active"),
            voice_channel_id: string(raw, "voice_channel_id"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupFacts {
    pub message_id: String,
    pub seen_at_ms: Option<i64>,
    pub now_ms: i64,
    pub ttl_ms: i64,
    pub cache_size: i64,
    pub order: Vec<String>,
    pub claim: bool,
    pub auto_thread_starter_id: String,
}

impl DedupFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            message_id: string(raw, "message_id"),
            seen_at_ms: optional_integer(raw, "seen_at_ms"),
            now_ms: integer(raw, "now_ms"),
            ttl_ms: integer(raw, "ttl_ms"),
            cache_size: integer(raw, "cache_size"),
            order: strings(raw, "order"),
            claim: boolean(raw, "claim"),
            auto_thread_starter_id: string(raw, "auto_thread_starter_id"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileFacts {
    pub chat_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub is_dm: bool,
    pub chat_known: bool,
    pub guild_known: bool,
    pub profile_bound: bool,
    pub is_secondary: bool,
    pub multiplex_active: bool,
    pub scope_bound: bool,
    pub transport_profile: String,
    pub runtime_profile: String,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub bot_owner_profile: String,
    pub delivery_profile_override: String,
    pub delivery_adapter_present: bool,
    pub allow_all_users: bool,
    pub allowed_users: Vec<String>,
    pub allowed_roles: Vec<String>,
}

impl ProfileFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            chat_id: string(raw, "chat_id"),
            guild_id: string(raw, "guild_id"),
            channel_id: string(raw, "channel_id"),
            is_dm: boolean(raw, "is_dm"),
            chat_known: boolean(raw, "chat_known"),
            guild_known: boolean(raw, "guild_known"),
            profile_bound: boolean(raw, "profile_bound"),
            is_secondary: boolean(raw, "is_secondary"),
            multiplex_active: boolean(raw, "multiplex_active"),
            scope_bound: boolean(raw, "scope_bound"),
            transport_profile: string(raw, "transport_profile"),
            runtime_profile: string(raw, "runtime_profile"),
            route_profile: string(raw, "route_profile"),
            served_profiles: strings(raw, "served_profiles"),
            bot_owner_profile: string(raw, "bot_owner_profile"),
            delivery_profile_override: string(raw, "delivery_profile_override"),
            delivery_adapter_present: boolean(raw, "delivery_adapter_present"),
            allow_all_users: boolean(raw, "allow_all_users"),
            allowed_users: strings(raw, "allowed_users"),
            allowed_roles: strings(raw, "allowed_roles"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordFacts {
    pub event: EventFacts,
    pub command: CommandFacts,
    pub identity: IdentityFacts,
    pub auth: AuthFacts,
    pub shape: ShapeFacts,
    pub media: MediaFacts,
    pub dedup: DedupFacts,
    pub profile: ProfileFacts,
}

impl DiscordFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            event: EventFacts::from_value(raw.get("event").unwrap_or(&Value::Null)),
            command: CommandFacts::from_value(raw.get("command").unwrap_or(&Value::Null)),
            identity: IdentityFacts::from_value(raw.get("identity").unwrap_or(&Value::Null)),
            auth: AuthFacts::from_value(raw.get("auth").unwrap_or(&Value::Null)),
            shape: ShapeFacts::from_value(raw.get("shape").unwrap_or(&Value::Null)),
            media: MediaFacts::from_value(raw.get("media").unwrap_or(&Value::Null)),
            dedup: DedupFacts::from_value(raw.get("dedup").unwrap_or(&Value::Null)),
            profile: ProfileFacts::from_value(raw.get("profile").unwrap_or(&Value::Null)),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts — typed, serializable, deterministic
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutingVerdict {
    pub kind: String,
    pub action: String,
    pub synthetic_text: String,
    pub message_type: String,
    pub drop_reason: String,
    pub chat_type: String,
    pub settles_inline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandVerdict {
    pub option_type: i64,
    pub name: String,
    pub coerced_value: String,
    pub coercion: String,
    pub valid: bool,
    pub autocomplete_allowed: bool,
    pub autocomplete_reason: String,
    pub choices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityVerdict {
    pub chat_type: String,
    pub chat_id: String,
    pub session_thread_id: String,
    pub parent_chat_id: String,
    pub reply_anchor: String,
    pub reply_reference: bool,
    pub reply_to_mode: String,
    pub thread_action: String,
    pub thread_name: String,
    pub target_id: String,
    pub forum_post: bool,
    pub drop_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthVerdict {
    pub admitted: bool,
    pub reason: String,
    pub role_authorized: bool,
    pub effective_require_mention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeVerdict {
    pub kind: String,
    pub chunks: Vec<String>,
    pub embed_title: String,
    pub embed_description: String,
    pub component_label: String,
    pub select_placeholder: String,
    pub select_options: Vec<String>,
    pub allowed_mentions: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaVerdict {
    pub message_type: String,
    pub eligible: bool,
    pub reason: String,
    pub bytes_accepted: i64,
    pub voice_eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupVerdict {
    pub key: String,
    pub duplicate: bool,
    pub reason: String,
    pub retained: Vec<String>,
    pub evicted: Vec<String>,
    pub auto_thread_seen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileVerdict {
    pub admitted: bool,
    pub reason: String,
    pub chat_type: String,
    pub delivery_profile: String,
    pub effective_require_mention: bool,
    pub scoped_gate_ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordVerdict {
    pub routing: RoutingVerdict,
    pub command: CommandVerdict,
    pub identity: IdentityVerdict,
    pub auth: AuthVerdict,
    pub shape: ShapeVerdict,
    pub media: MediaVerdict,
    pub dedup: DedupVerdict,
    pub profile: ProfileVerdict,
    pub decision: String,
    pub reason: String,
    pub no_wrong_bot_delivery: bool,
    pub prompt_cache_stable: bool,
}

// --------------------------------------------------------------------------- //
// Pure transformations
// --------------------------------------------------------------------------- //

fn utf16_prefix(text: &str, limit: i64) -> String {
    let mut out = String::new();
    let mut used = 0i64;
    let budget = limit.max(0);
    for character in text.chars() {
        let width = character.len_utf16() as i64;
        if used + width > budget {
            break;
        }
        out.push(character);
        used += width;
    }
    out
}

fn clamp_label(text: &str, limit: i64) -> String {
    let chars: Vec<char> = text.chars().collect();
    if (chars.len() as i64) <= limit {
        return text.to_string();
    }
    let keep = (limit - 3).max(0) as usize;
    let mut out: String = chars[..keep.min(chars.len())].iter().collect();
    out.push_str("...");
    out
}

fn strip_discord_mentions(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        if index + 2 < chars.len()
            && chars[index] == '<'
            && (chars[index + 1] == '@' || chars[index + 1] == '#')
        {
            let mut cursor = index + 2;
            if cursor < chars.len() && (chars[cursor] == '!' || chars[cursor] == '&') {
                cursor += 1;
            }
            let mut end = cursor;
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            if end > cursor && end < chars.len() && chars[end] == '>' {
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

fn auto_thread_name(content: &str) -> String {
    let cleaned = strip_discord_mentions(content);
    if cleaned.is_empty() {
        return THREAD_DEFAULT_NAME.to_string();
    }
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() <= 80 {
        return cleaned;
    }
    let mut name: String = chars[..77].iter().collect();
    name.push_str("...");
    name
}

fn forum_thread_name(content: &str) -> String {
    let first_line = content
        .trim()
        .split('\n')
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches('#')
        .trim();
    let chosen = if first_line.is_empty() {
        FORUM_DEFAULT_TITLE
    } else {
        first_line
    };
    let chars: Vec<char> = chosen.chars().collect();
    chars[..chars.len().min(100)].iter().collect()
}

fn routing_decision(facts: &EventFacts) -> RoutingVerdict {
    let mut verdict = RoutingVerdict {
        kind: "refuse".to_string(),
        action: String::new(),
        synthetic_text: String::new(),
        message_type: String::new(),
        drop_reason: String::new(),
        chat_type: if facts.is_dm {
            "dm".to_string()
        } else if facts.is_thread {
            "thread".to_string()
        } else {
            "group".to_string()
        },
        settles_inline: false,
    };
    match facts.kind.as_str() {
        "message" => {
            verdict.kind = "message".to_string();
            verdict.message_type = "text".to_string();
            if !facts.has_actor || facts.message_id.is_empty() || facts.channel_id.is_empty() {
                verdict.drop_reason = "malformed".to_string();
            } else if facts.self_authored {
                verdict.drop_reason = "self_echo".to_string();
            } else if facts.message_type != "default" && facts.message_type != "reply" {
                verdict.drop_reason = "nonconversational".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "duplicate".to_string();
            }
        }
        "slash" => {
            verdict.kind = "command".to_string();
            verdict.message_type = "command".to_string();
            if !facts.has_actor || facts.channel_id.is_empty() {
                verdict.drop_reason = "missing_ids".to_string();
            }
        }
        "button" | "select" => {
            verdict.kind = "component".to_string();
            verdict.action = facts.kind.clone();
            verdict.message_type = "command".to_string();
            verdict.synthetic_text = format!("/component {}", facts.kind);
            if !facts.has_actor || facts.channel_id.is_empty() {
                verdict.drop_reason = "missing_ids".to_string();
            }
        }
        "reaction_added" | "reaction_removed" => {
            verdict.action = if facts.kind == "reaction_added" {
                "added".to_string()
            } else {
                "removed".to_string()
            };
            if facts.author_bot || facts.self_authored {
                verdict.drop_reason = "bot_origin".to_string();
            } else if facts.message_id.is_empty() {
                verdict.drop_reason = "missing_ids".to_string();
            } else {
                verdict.kind = "reaction".to_string();
                verdict.message_type = "text".to_string();
                let emoji = if facts.emoji.is_empty() {
                    "UNKNOWN"
                } else {
                    facts.emoji.as_str()
                };
                verdict.synthetic_text = format!("reaction:{}:{}", verdict.action, emoji);
            }
        }
        "thread_created" | "thread_updated" => {
            verdict.kind = "thread".to_string();
            verdict.action = if facts.kind == "thread_created" {
                "created".to_string()
            } else {
                "updated".to_string()
            };
            verdict.message_type = "text".to_string();
        }
        "typing" | "message_edit" | "message_delete" => {
            verdict.kind = "ignore".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
        _ => {
            verdict.drop_reason = "unknown_event".to_string();
        }
    }
    verdict
}

fn command_decision(facts: &CommandFacts) -> CommandVerdict {
    let raw = facts.raw_value.trim();
    let mut coerced = raw.to_string();
    let mut coercion: String;
    let mut valid = true;
    let option_type = facts.option_type;
    let parsed_integer = raw.parse::<i64>().ok();

    if facts.required && raw.is_empty() {
        valid = false;
        coercion = "missing_required".to_string();
    } else if option_type == 2 || option_type == 8 {
        if option_type == 2 {
            match parsed_integer {
                Some(_) => coercion = "integer".to_string(),
                None => {
                    valid = false;
                    coercion = "invalid_integer".to_string();
                }
            }
        } else {
            coercion = "number".to_string();
        }
        if valid && option_type == 2 {
            if let Some(value) = parsed_integer {
                if facts.has_min && value < facts.min_value {
                    valid = false;
                    coercion = "below_min".to_string();
                } else if facts.has_max && value > facts.max_value {
                    valid = false;
                    coercion = "above_max".to_string();
                }
            }
        }
    } else if option_type == 3 {
        let lowered = raw.to_lowercase();
        if lowered == "true" || lowered == "1" || lowered == "yes" || lowered == "on" {
            coerced = "true".to_string();
            coercion = "boolean_true".to_string();
        } else if lowered == "false" || lowered == "0" || lowered == "no" || lowered == "off" {
            coerced = "false".to_string();
            coercion = "boolean_false".to_string();
        } else {
            valid = false;
            coercion = "invalid_boolean".to_string();
        }
    } else if (4..=7).contains(&option_type) {
        if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
            valid = false;
            coercion = "invalid_snowflake".to_string();
        } else {
            coercion = "snowflake".to_string();
        }
    } else {
        coercion = "string".to_string();
    }

    if valid && facts.has_min_length && (coerced.chars().count() as i64) < facts.min_length {
        valid = false;
        coercion = "min_length".to_string();
    }
    if valid && facts.has_max_length && (coerced.chars().count() as i64) > facts.max_length {
        let keep = facts.max_length.max(0) as usize;
        coerced = coerced.chars().take(keep).collect();
        coercion = "max_length".to_string();
    }
    if valid && !facts.choice_values.is_empty() && !contains(&facts.choice_values, &coerced) {
        valid = false;
        coercion = "not_in_choices".to_string();
    }
    if valid
        && !facts.channel_types.is_empty()
        && !contains(&facts.channel_types, &facts.resolved_channel_type)
    {
        valid = false;
        coercion = "channel_type_rejected".to_string();
    }

    let mut allowed = false;
    let mut reason = "no_autocomplete".to_string();
    let mut choices: Vec<String> = Vec::new();
    if facts.autocomplete {
        if !facts.authorized {
            reason = "unauthorized".to_string();
        } else {
            allowed = true;
            reason = "authorized".to_string();
            let query = facts.autocomplete_query.trim().to_lowercase();
            for entry in &facts.skill_entries {
                let (name, description) = match entry.split_once('\t') {
                    Some((name, description)) => (name, description),
                    None => (entry.as_str(), ""),
                };
                let name_lower = name.to_lowercase();
                let desc_lower = description.to_lowercase();
                if query.is_empty()
                    || name_lower.contains(&query)
                    || (!description.is_empty() && desc_lower.contains(&query))
                {
                    let mut label = if description.is_empty() {
                        name.to_string()
                    } else {
                        format!("{} \u{2014} {}", name, description)
                    };
                    if (label.chars().count() as i64) > facts.text_limit {
                        label = clamp_label(&label, facts.text_limit);
                    }
                    choices.push(label);
                    if (choices.len() as i64) >= facts.choice_limit {
                        break;
                    }
                }
            }
        }
    }
    CommandVerdict {
        option_type,
        name: facts.name.clone(),
        coerced_value: coerced,
        coercion,
        valid,
        autocomplete_allowed: allowed,
        autocomplete_reason: reason,
        choices,
    }
}

fn identity_decision(facts: &IdentityFacts) -> IdentityVerdict {
    let is_thread = facts.is_thread;
    let chat_type = if facts.is_dm {
        "dm"
    } else if is_thread {
        "thread"
    } else {
        "group"
    }
    .to_string();
    let chat_id = facts.channel_id.clone();
    let mut session_thread_id = if is_thread {
        chat_id.clone()
    } else {
        String::new()
    };
    let parent_chat_id = if is_thread {
        facts.parent_id.clone()
    } else {
        String::new()
    };
    let anchor = if !facts.reference_resolved_id.is_empty() {
        facts.reference_resolved_id.clone()
    } else if !facts.reference_message_id.is_empty() {
        facts.reference_message_id.clone()
    } else {
        facts.reply_to.clone()
    };
    let mode = facts.reply_to_mode.clone();
    let reply_reference = mode != "off" && !anchor.is_empty();
    let mut thread_action = "none".to_string();
    let mut thread_name = String::new();
    let mut target_id = if !facts.metadata_thread_id.is_empty() {
        facts.metadata_thread_id.clone()
    } else {
        chat_id.clone()
    };
    let mut forum_post = false;
    let mut drop_reason = String::new();
    if !is_thread {
        if facts.is_forum_parent && facts.metadata_thread_id.is_empty() {
            forum_post = true;
            thread_action = "create_forum_post".to_string();
            thread_name = forum_thread_name(&facts.content);
        } else if !facts.is_dm {
            let skip = facts.no_thread_channel
                || (facts.free_response_channel && !facts.free_response_auto_thread)
                || facts.voice_linked
                || facts.is_reply_message;
            if facts.auto_thread_enabled && !skip {
                if facts.auto_thread_created {
                    thread_action = "create".to_string();
                    thread_name = auto_thread_name(&facts.content);
                    let effective = if facts.created_thread_id.is_empty() {
                        chat_id.clone()
                    } else {
                        facts.created_thread_id.clone()
                    };
                    session_thread_id = effective.clone();
                    target_id = effective;
                } else {
                    thread_action = "failed".to_string();
                    drop_reason = "auto_thread_failed".to_string();
                }
            }
        }
    }
    IdentityVerdict {
        chat_type,
        chat_id,
        session_thread_id,
        parent_chat_id,
        reply_anchor: anchor,
        reply_reference,
        reply_to_mode: mode,
        thread_action,
        thread_name,
        target_id,
        forum_post,
        drop_reason,
    }
}

fn auth_decision(facts: &AuthFacts) -> AuthVerdict {
    fn refuse(reason: &str, role: bool, mention: bool) -> AuthVerdict {
        AuthVerdict {
            admitted: false,
            reason: reason.to_string(),
            role_authorized: role,
            effective_require_mention: mention,
        }
    }

    let mention = facts.require_mention && !facts.in_bot_thread;
    let channel_allowed = !facts.allowed_channels.is_empty()
        && (contains(&facts.allowed_channels, "*")
            || intersects(&facts.channel_keys, &facts.allowed_channels));
    let channel_ignored = !facts.ignored_channels.is_empty()
        && (contains(&facts.ignored_channels, "*")
            || intersects(&facts.channel_keys, &facts.ignored_channels));
    let free_channel = contains(&facts.free_channels, "*")
        || intersects(&facts.channel_keys, &facts.free_channels);
    let role_authorized = !facts.allowed_roles.is_empty();

    if facts.self_authored {
        return refuse("self_echo", role_authorized, mention);
    }
    if !facts.channel_known {
        return refuse("unknown_guild_or_channel", role_authorized, mention);
    }
    if !facts.is_dm && !facts.guild_known {
        return refuse("unknown_guild_or_channel", role_authorized, mention);
    }
    if facts.author_bot || facts.webhook {
        if !VALID_ALLOW_BOTS.contains(&facts.allow_bots.as_str()) || facts.allow_bots == "none" {
            return refuse("bots_disabled", role_authorized, mention);
        }
        if facts.allow_bots == "mentions" && !facts.mentioned_self && !facts.bot_tag_continuation {
            return refuse("bot_not_mentioned", role_authorized, mention);
        }
        if facts.bots_require_inline_mention
            && !facts.raw_mentioned_self
            && !facts.bot_tag_continuation
        {
            return refuse("bot_not_mentioned", role_authorized, mention);
        }
    } else {
        let mut role_ids = facts.role_ids.clone();
        role_ids.extend(facts.guild_member_role_ids.iter().cloned());
        if !facts.pairing_approved {
            if facts.allowed_users.is_empty() && facts.allowed_roles.is_empty() {
                if !(facts.allow_all_users || facts.gateway_allow_all_users)
                    && (facts.is_dm || !channel_allowed)
                {
                    return refuse("no_allowlist", false, mention);
                }
            } else if contains(&facts.allowed_users, "*")
                || contains(&facts.allowed_users, &facts.actor_id)
            {
                // User grant.
            } else if !facts.allowed_roles.is_empty() && intersects(&role_ids, &facts.allowed_roles)
            {
                // Role grant.
            } else {
                return refuse("user_not_allowed", role_authorized, mention);
            }
        }
    }

    if facts.kind == "message" && !facts.is_dm {
        if channel_ignored {
            return refuse("channel_ignored", role_authorized, mention);
        }
        if !facts.allowed_channels.is_empty()
            && !contains(&facts.allowed_channels, "*")
            && !channel_allowed
        {
            return refuse("channel_not_allowed", role_authorized, mention);
        }
        if facts.mentioned_others && !facts.mentioned_self {
            return refuse("other_bots_mentioned", role_authorized, mention);
        }
        if facts.ignore_no_mention
            && !facts.mentioned_self
            && !facts.mentioned_others
            && !facts.in_bot_thread
            && !free_channel
        {
            return refuse("mention_required", role_authorized, mention);
        }
        if mention && !free_channel && !facts.in_bot_thread && !facts.mentioned_self {
            return refuse("mention_required", role_authorized, mention);
        }
    }
    AuthVerdict {
        admitted: true,
        reason: "admitted".to_string(),
        role_authorized,
        effective_require_mention: mention,
    }
}

fn shape_decision(facts: &ShapeFacts) -> ShapeVerdict {
    let limit = facts.max_message_length.max(0) as usize;
    let chars: Vec<char> = facts.content.chars().collect();
    let mut chunks: Vec<String> = Vec::new();
    if limit > 0 && !chars.is_empty() {
        for part in chars.chunks(limit) {
            chunks.push(part.iter().collect());
        }
    }
    let embed_title = utf16_prefix(&facts.embed_title, facts.embed_title_limit);
    let embed_description = utf16_prefix(&facts.embed_description, facts.max_message_length);
    let component_label = utf16_prefix(&facts.component_label, facts.button_label_limit);
    let placeholder = utf16_prefix(&facts.select_placeholder, facts.select_placeholder_limit);
    let options: Vec<String> = facts
        .select_options
        .iter()
        .map(|option| utf16_prefix(option, facts.select_field_limit))
        .collect();
    let truncated = embed_title != facts.embed_title
        || embed_description != facts.embed_description
        || component_label != facts.component_label
        || placeholder != facts.select_placeholder
        || options
            .iter()
            .zip(facts.select_options.iter())
            .any(|(clamped, original)| clamped != original);
    let kind = if facts.has_components {
        if facts.has_embed {
            "mixed"
        } else {
            "components"
        }
    } else if facts.has_embed {
        "embed"
    } else {
        "text"
    }
    .to_string();
    let allowed = format!(
        "everyone={},roles={},users={},replied_user={}",
        i32::from(facts.allow_everyone),
        i32::from(facts.allow_roles),
        i32::from(facts.allow_users),
        i32::from(facts.allow_replied_user),
    );
    ShapeVerdict {
        kind,
        chunks,
        embed_title,
        embed_description,
        component_label,
        select_placeholder: placeholder,
        select_options: options,
        allowed_mentions: allowed,
        truncated,
    }
}

fn media_decision(facts: &MediaFacts) -> MediaVerdict {
    fn result(
        message_type: &str,
        eligible: bool,
        reason: &str,
        accepted: i64,
        voice: bool,
    ) -> MediaVerdict {
        MediaVerdict {
            message_type: message_type.to_string(),
            eligible,
            reason: reason.to_string(),
            bytes_accepted: accepted,
            voice_eligible: voice,
        }
    }
    let voice = facts.voice_active && !facts.voice_channel_id.is_empty();
    if !facts.has_attachment {
        return result("none", false, "no_attachment", 0, voice);
    }
    if facts.max_bytes > 0 && facts.size_bytes > facts.max_bytes {
        return result("", false, "too_large", 0, voice);
    }
    let size = facts.size_bytes;
    let content_type = facts.content_type.as_str();
    if content_type.starts_with("image/") {
        result("photo", true, "image", size, voice)
    } else if content_type.starts_with("video/") {
        result("video", true, "video", size, voice)
    } else if content_type.starts_with("audio/") {
        if facts.is_voice_message || facts.has_duration_waveform {
            result("voice", true, "voice_note", size, voice)
        } else {
            result("audio", true, "audio", size, voice)
        }
    } else {
        result("document", true, "document", size, voice)
    }
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    let auto_seen = !facts.auto_thread_starter_id.is_empty()
        && facts.auto_thread_starter_id == facts.message_id;
    if facts.message_id.is_empty() {
        let mut retained = facts.order.clone();
        retained.sort();
        return DedupVerdict {
            key: String::new(),
            duplicate: false,
            reason: "missing_id".to_string(),
            retained,
            evicted: Vec::new(),
            auto_thread_seen: auto_seen,
        };
    }
    let duplicate = match facts.seen_at_ms {
        Some(seen) => facts.now_ms - seen < facts.ttl_ms,
        None => false,
    };
    let reason = if duplicate {
        "seen_in_ttl"
    } else if facts.seen_at_ms.is_some() {
        "expired"
    } else if auto_seen {
        "auto_thread_starter"
    } else {
        "new"
    }
    .to_string();
    let mut order: Vec<String> = Vec::new();
    let mut evicted: Vec<String> = Vec::new();
    if facts.claim {
        let mut seen_id = false;
        for entry in &facts.order {
            if entry == &facts.message_id && !seen_id {
                seen_id = true;
                continue;
            }
            order.push(entry.clone());
        }
        order.push(facts.message_id.clone());
        let cap = facts.cache_size.max(0) as usize;
        while order.len() > cap {
            evicted.push(order.remove(0));
        }
    }
    DedupVerdict {
        key: facts.message_id.clone(),
        duplicate,
        reason,
        retained: order,
        evicted,
        auto_thread_seen: auto_seen,
    }
}

fn profile_decision(facts: &ProfileFacts) -> ProfileVerdict {
    fn refuse(
        reason: &str,
        chat_type: &str,
        delivery: &str,
        mention: bool,
        scoped: bool,
    ) -> ProfileVerdict {
        ProfileVerdict {
            admitted: false,
            reason: reason.to_string(),
            chat_type: chat_type.to_string(),
            delivery_profile: delivery.to_string(),
            effective_require_mention: mention,
            scoped_gate_ok: scoped,
        }
    }

    let chat_type = if facts.is_dm { "dm" } else { "group" }.to_string();
    let transport = facts.transport_profile.as_str();
    let delivery = if !facts.delivery_profile_override.is_empty() {
        facts.delivery_profile_override.clone()
    } else if !transport.is_empty() {
        transport.to_string()
    } else if contains(&facts.served_profiles, &facts.bot_owner_profile) {
        facts.bot_owner_profile.clone()
    } else {
        String::new()
    };
    let scoped = !(facts.multiplex_active && facts.is_secondary && !facts.scope_bound);
    let wrong_bot = !delivery.is_empty() && !transport.is_empty() && delivery != transport;
    let mention = !facts.allowed_roles.is_empty() || !facts.allowed_users.is_empty();

    if facts.is_secondary && facts.multiplex_active && !facts.profile_bound {
        return refuse("unbound_secondary", &chat_type, &delivery, mention, scoped);
    }
    if !scoped {
        return refuse("unscoped_gate", &chat_type, &delivery, mention, scoped);
    }
    if !facts.chat_known || (!facts.is_dm && !facts.guild_known) {
        return refuse(
            "unknown_guild_or_channel",
            &chat_type,
            &delivery,
            mention,
            scoped,
        );
    }
    if !facts.route_profile.is_empty() && !contains(&facts.served_profiles, &facts.route_profile) {
        return refuse("unserved_profile", &chat_type, &delivery, mention, scoped);
    }
    if !facts.delivery_adapter_present {
        return refuse(
            "no_delivery_adapter",
            &chat_type,
            &delivery,
            mention,
            scoped,
        );
    }
    if wrong_bot {
        return refuse("wrong_bot", &chat_type, &delivery, mention, scoped);
    }
    ProfileVerdict {
        admitted: true,
        reason: "admitted".to_string(),
        chat_type,
        delivery_profile: delivery,
        effective_require_mention: mention,
        scoped_gate_ok: scoped,
    }
}

// --------------------------------------------------------------------------- //
// Entry point
// --------------------------------------------------------------------------- //

pub fn decide(facts: &DiscordFacts) -> DiscordVerdict {
    let routing = routing_decision(&facts.event);
    let command = command_decision(&facts.command);
    let identity = identity_decision(&facts.identity);
    let auth = auth_decision(&facts.auth);
    let shape = shape_decision(&facts.shape);
    let media = media_decision(&facts.media);
    let dedup = dedup_decision(&facts.dedup);
    let profile = profile_decision(&facts.profile);

    let (decision, reason) = if routing.kind == "ignore" {
        ("ignore", "ignored_event")
    } else if !routing.drop_reason.is_empty() {
        ("refuse", routing.drop_reason.as_str())
    } else if !profile.admitted {
        ("refuse", profile.reason.as_str())
    } else if !auth.admitted {
        ("refuse", auth.reason.as_str())
    } else if routing.kind == "command" && !command.valid {
        ("refuse", "invalid_option")
    } else if routing.kind == "message" && !identity.drop_reason.is_empty() {
        ("refuse", identity.drop_reason.as_str())
    } else if routing.kind == "message" && !media.eligible && media.reason == "too_large" {
        ("refuse", "attachment_too_large")
    } else if matches!(
        routing.kind.as_str(),
        "message" | "command" | "component" | "reaction" | "thread"
    ) {
        ("accept", "accepted")
    } else {
        ("refuse", "unknown_event")
    };
    let no_wrong_bot_delivery = !(!profile.delivery_profile.is_empty()
        && !facts.profile.transport_profile.is_empty()
        && profile.delivery_profile != facts.profile.transport_profile);

    let reason = reason.to_string();
    DiscordVerdict {
        routing,
        command,
        identity,
        auth,
        shape,
        media,
        dedup,
        profile,
        decision: decision.to_string(),
        reason,
        no_wrong_bot_delivery,
        prompt_cache_stable: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> DiscordFacts {
        DiscordFacts::from_value(&json!({
            "event": {
                "kind": "message", "message_id": "m1", "channel_id": "c1", "guild_id": "g1",
                "message_type": "default", "has_actor": true, "self_authored": false,
                "author_bot": false, "webhook": false, "dedup_seen": false, "emoji": "",
                "mentioned_self": true, "raw_mentioned_self": true, "mentioned_others": false,
                "in_bot_thread": false, "is_thread": false, "is_dm": false
            },
            "command": {
                "name": "model", "option_name": "", "option_type": 1, "raw_value": "",
                "required": false, "autocomplete": false, "choice_values": [],
                "choice_labels": [], "channel_types": [], "resolved_channel_type": "",
                "has_min": false, "min_value": 0, "has_max": false, "max_value": 0,
                "has_min_length": false, "min_length": 0, "has_max_length": false,
                "max_length": 0, "authorized": true, "autocomplete_query": "",
                "skill_entries": [], "choice_limit": CHOICE_LIMIT, "text_limit": APP_TEXT_LIMIT
            },
            "identity": {
                "channel_id": "c1", "guild_id": "g1", "parent_id": "", "is_thread": false,
                "is_dm": false, "is_forum_parent": false, "reply_to_mode": "first",
                "reply_to": "", "reference_message_id": "", "reference_resolved_id": "",
                "metadata_thread_id": "", "auto_thread_enabled": false,
                "auto_thread_created": false, "auto_thread_failed": false,
                "created_thread_id": "", "content": "deploy now", "no_thread_channel": false,
                "free_response_channel": false, "free_response_auto_thread": false,
                "voice_linked": false, "is_reply_message": false
            },
            "auth": {
                "kind": "message", "actor_id": "u1", "bot_id": "bot1", "author_bot": false,
                "webhook": false, "self_authored": false, "is_dm": false, "guild_id": "g1",
                "channel_id": "c1", "channel_known": true, "guild_known": true, "role_ids": [],
                "allowed_users": [], "allowed_roles": [], "allowed_channels": [],
                "ignored_channels": [], "channel_keys": ["c1"], "free_channels": [],
                "allow_all_users": true, "gateway_allow_all_users": false,
                "allow_bots": DEFAULT_ALLOW_BOTS, "pairing_approved": false,
                "dm_role_auth_guild": false, "guild_member_role_ids": [],
                "require_mention": DEFAULT_REQUIRE_MENTION, "mentioned_self": true,
                "raw_mentioned_self": true, "mentioned_others": false,
                "bot_tag_continuation": false, "in_bot_thread": false,
                "bots_require_inline_mention": DEFAULT_BOTS_REQUIRE_INLINE_MENTION,
                "ignore_no_mention": DEFAULT_IGNORE_NO_MENTION, "role_authorized": false
            },
            "shape": {
                "content": "plain answer", "max_message_length": MAX_MESSAGE_LENGTH,
                "embed_title": "", "embed_description": "", "component_label": "",
                "select_placeholder": "", "select_options": [],
                "button_label_limit": BUTTON_LABEL_LIMIT, "select_field_limit": SELECT_FIELD_LIMIT,
                "select_placeholder_limit": SELECT_PLACEHOLDER_LIMIT,
                "embed_title_limit": EMBED_TITLE_LIMIT, "has_embed": false,
                "has_components": false, "allow_everyone": false, "allow_roles": false,
                "allow_users": true, "allow_replied_user": true
            },
            "media": {
                "content_type": "text/plain", "is_voice_message": false,
                "has_duration_waveform": false, "size_bytes": 128,
                "max_bytes": MAX_ATTACHMENT_BYTES, "has_attachment": false,
                "voice_active": false, "voice_channel_id": ""
            },
            "dedup": {
                "message_id": "m1", "seen_at_ms": null, "now_ms": 1_000_000,
                "ttl_ms": DEDUP_TTL_MS, "cache_size": DEDUP_MAX_SIZE, "order": [],
                "claim": true, "auto_thread_starter_id": ""
            },
            "profile": {
                "chat_id": "c1", "guild_id": "g1", "channel_id": "c1", "is_dm": false,
                "chat_known": true, "guild_known": true, "profile_bound": true,
                "is_secondary": false, "multiplex_active": false, "scope_bound": true,
                "transport_profile": "default", "runtime_profile": "default",
                "route_profile": "", "served_profiles": ["default"],
                "bot_owner_profile": "default", "delivery_profile_override": "",
                "delivery_adapter_present": true, "allow_all_users": false,
                "allowed_users": [], "allowed_roles": []
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(verdict.decision, "accept");
        assert_eq!(verdict.routing.kind, "message");
        assert_eq!(verdict.auth.reason, "admitted");
        assert_eq!(verdict.shape.kind, "text");
        assert_eq!(verdict.media.message_type, "none");
        assert_eq!(verdict.dedup.reason, "new");
        assert!(verdict.prompt_cache_stable);
        assert!(verdict.no_wrong_bot_delivery);
    }

    #[test]
    fn unbound_secondary_refuses_and_never_delivers() {
        let mut facts = base();
        facts.profile.is_secondary = true;
        facts.profile.multiplex_active = true;
        facts.profile.profile_bound = false;
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.profile.reason, "unbound_secondary");
        assert!(verdict.no_wrong_bot_delivery);
    }

    #[test]
    fn unscoped_secondary_gate_fails_closed() {
        let mut facts = base();
        facts.profile.is_secondary = true;
        facts.profile.multiplex_active = true;
        facts.profile.scope_bound = false;
        let verdict = decide(&facts);
        assert_eq!(verdict.profile.reason, "unscoped_gate");
        assert!(!verdict.profile.scoped_gate_ok);
    }

    #[test]
    fn delivery_bot_must_be_the_receiving_bot() {
        let mut facts = base();
        facts.profile.delivery_profile_override = "satellite".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.profile.reason, "wrong_bot");
        assert!(!verdict.no_wrong_bot_delivery);
    }

    #[test]
    fn autocomplete_is_gated_by_slash_authorization() {
        let mut facts = base();
        facts.event.kind = "slash".to_string();
        facts.command.autocomplete = true;
        facts.command.skill_entries = vec!["deploy\tProduction deploy".to_string()];
        assert!(decide(&facts).command.autocomplete_allowed);
        facts.command.skill_entries.clear();
        facts.command.authorized = false;
        let verdict = decide(&facts);
        assert!(!verdict.command.autocomplete_allowed);
        assert_eq!(verdict.command.autocomplete_reason, "unauthorized");
        assert!(verdict.command.choices.is_empty());
    }

    #[test]
    fn thread_identity_and_reply_anchor_are_distinct() {
        let mut facts = base();
        facts.identity.is_thread = true;
        facts.identity.parent_id = "c1".to_string();
        facts.identity.reference_message_id = "m0".to_string();
        facts.identity.reference_resolved_id = "m-resolved".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.identity.session_thread_id, "c1");
        assert_eq!(verdict.identity.parent_chat_id, "c1");
        assert_eq!(verdict.identity.reply_anchor, "m-resolved");
        assert!(verdict.identity.reply_reference);
    }

    #[test]
    fn oversized_attachment_is_refused() {
        let mut facts = base();
        facts.media.has_attachment = true;
        facts.media.content_type = "image/png".to_string();
        facts.media.size_bytes = MAX_ATTACHMENT_BYTES + 1;
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.reason, "attachment_too_large");
        assert!(!verdict.media.eligible);
    }
}
