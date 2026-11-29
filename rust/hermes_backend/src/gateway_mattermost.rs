// Pure decision core for the MATTERMOST platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_mattermost_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/mattermost/adapter.py — WebSocket event admission, mention gating and
//     stripping, slash-command resolution, channel/team identity and reply roots, file/media
//     classification, dedupe claim, Markdown post shaping and the outbound channel/root target.
//   * plugins/platforms/mattermost/gateway_env.py — env→config bridge and the authorization env
//     names (allowed users / allow-all / allow-bots) advertised to the gateway.
//   * plugins/platforms/mattermost/plugin.yaml — declared config surface.
//   * gateway/platforms/base.py — Markdown-safe chunking and the inbound media byte cap.
//   * gateway/platforms/helpers.py — MessageDeduplicator TTL / bounded eviction.
//   * gateway/AGENTS.md — one identity per event, intake-vs-delivery bot, scoped env reads fail
//     closed, no wrong-bot delivery.
//
// Purity / reuse contract:
//   No aiohttp, REST call, WebSocket, filesystem, clock, env, config read, secret or process-global
//   state. Every input is an injected fact in `MattermostFacts`; every output is a serializable
//   verdict. This module composes rather than duplicates the other migration topics: transport
//   normalization lives in `gateway_runtime`, tool-schema gating in `gateway_tool_catalog` and
//   profile routing in `gateway_multiplex`. `gateway_adapters.rs` is a read-only field mirror; its
//   recorded field names are not duplicated here. Live wiring (REST/WS client, scoped gate reads,
//   channel lookup, file download and delivery) stays in the embedding host.
//
// Fail-closed rules enforced here:
//   a self-authored echo, system post or duplicate is dropped; an unknown channel, a non-whitelisted
//   channel or a missing @mention refuses; a bot sender with allow_bots=none refuses; an empty
//   allowlist with no open-mode grant refuses; a secondary profile under multiplex with no profile
//   binding or no scope binding refuses; a delivery profile that differs from the transport profile
//   refuses (no wrong-bot delivery); an oversized or unauthorized attachment is refused.

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator (accessors, constants and class defaults).
pub const SCHEMA: &str = "hermes-gateway-mattermost-v1";
pub const MAX_POST_LENGTH: i64 = 4000;
pub const DEFAULT_REQUIRE_MENTION: bool = true;
pub const DEFAULT_REPLY_MODE: &str = "off";
pub const DEFAULT_ALLOW_ALL_USERS: bool = false;
pub const DEFAULT_ALLOW_BOTS: &str = "none";
pub const VALID_ALLOW_BOTS: &[&str] = &["none", "mentions", "all"];
pub const MENTION_FALSE: &[&str] = &["false", "0", "no"];
pub const MAX_FILES_PER_POST: i64 = 5;
pub const DEDUP_MAX_SIZE: i64 = 2000;
pub const DEDUP_TTL_MS: i64 = 300 * 1000;
pub const MAX_ATTACHMENT_BYTES: i64 = 128 * 1024 * 1024;
pub const KNOWN_COMMANDS: &[&str] = &[
    "/approve",
    "/deny",
    "/help",
    "/model",
    "/new",
    "/queue",
    "/set-home",
    "/status",
    "/stop",
];
pub const REFUSAL_REASONS: &[&str] = &[
    "malformed",
    "self_echo",
    "nonconversational",
    "duplicate",
    "unknown_event",
    "unknown_channel",
    "channel_not_allowed",
    "mention_required",
    "bots_disabled",
    "bot_not_mentioned",
    "no_allowlist",
    "user_not_allowed",
    "unknown_command",
    "command_not_allowed",
    "unauthorized_command",
    "invalid_command",
    "attachment_too_large",
    "unbound_secondary",
    "unscoped_gate",
    "unserved_profile",
    "no_delivery_adapter",
    "wrong_bot",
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

fn channel_type(code: &str) -> &'static str {
    match code {
        "D" => "dm",
        "G" | "P" => "group",
        _ => "channel",
    }
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub message_id: String,
    pub channel_id: String,
    pub channel_code: String,
    pub has_actor: bool,
    pub self_authored: bool,
    pub is_system: bool,
    pub dedup_seen: bool,
    pub is_dm: bool,
    pub is_reply: bool,
    pub command_text: String,
    pub from_bot: bool,
    pub has_file_ids: bool,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            message_id: string(raw, "message_id"),
            channel_id: string(raw, "channel_id"),
            channel_code: string(raw, "channel_code"),
            has_actor: boolean(raw, "has_actor"),
            self_authored: boolean(raw, "self_authored"),
            is_system: boolean(raw, "is_system"),
            dedup_seen: boolean(raw, "dedup_seen"),
            is_dm: boolean(raw, "is_dm"),
            is_reply: boolean(raw, "is_reply"),
            command_text: string(raw, "command_text"),
            from_bot: boolean(raw, "from_bot"),
            has_file_ids: boolean(raw, "has_file_ids"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandFacts {
    pub name: String,
    pub raw_value: String,
    pub text: String,
    pub has_prefix: bool,
    pub known_commands: Vec<String>,
    pub allowed_commands: Vec<String>,
    pub authorized: bool,
}

impl CommandFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            raw_value: string(raw, "raw_value"),
            text: string(raw, "text"),
            has_prefix: boolean(raw, "has_prefix"),
            known_commands: strings(raw, "known_commands"),
            allowed_commands: strings(raw, "allowed_commands"),
            authorized: boolean(raw, "authorized"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityFacts {
    pub channel_id: String,
    pub channel_code: String,
    pub team_id: String,
    pub post_id: String,
    pub root_id: String,
    pub reply_mode: String,
    pub resolved_root_id: String,
    pub root_broken: bool,
    pub notify: bool,
    pub metadata_thread_id: String,
    pub is_dm: bool,
}

impl IdentityFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            channel_id: string(raw, "channel_id"),
            channel_code: string(raw, "channel_code"),
            team_id: string(raw, "team_id"),
            post_id: string(raw, "post_id"),
            root_id: string(raw, "root_id"),
            reply_mode: string(raw, "reply_mode"),
            resolved_root_id: string(raw, "resolved_root_id"),
            root_broken: boolean(raw, "root_broken"),
            notify: boolean(raw, "notify"),
            metadata_thread_id: string(raw, "metadata_thread_id"),
            is_dm: boolean(raw, "is_dm"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthFacts {
    pub kind: String,
    pub actor_id: String,
    pub bot_user_id: String,
    pub is_dm: bool,
    pub channel_id: String,
    pub channel_known: bool,
    pub channel_keys: Vec<String>,
    pub allowed_users: Vec<String>,
    pub allow_all_users: bool,
    pub gateway_allow_all_users: bool,
    pub allowed_channels: Vec<String>,
    pub free_channels: Vec<String>,
    pub require_mention: bool,
    pub has_mention: bool,
    pub from_bot: bool,
    pub allow_bots: String,
    pub sender_authorized: String,
}

impl AuthFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            actor_id: string(raw, "actor_id"),
            bot_user_id: string(raw, "bot_user_id"),
            is_dm: boolean(raw, "is_dm"),
            channel_id: string(raw, "channel_id"),
            channel_known: boolean(raw, "channel_known"),
            channel_keys: strings(raw, "channel_keys"),
            allowed_users: strings(raw, "allowed_users"),
            allow_all_users: boolean(raw, "allow_all_users"),
            gateway_allow_all_users: boolean(raw, "gateway_allow_all_users"),
            allowed_channels: strings(raw, "allowed_channels"),
            free_channels: strings(raw, "free_channels"),
            require_mention: boolean(raw, "require_mention"),
            has_mention: boolean(raw, "has_mention"),
            from_bot: boolean(raw, "from_bot"),
            allow_bots: string(raw, "allow_bots"),
            sender_authorized: string(raw, "sender_authorized"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeFacts {
    pub content: String,
    pub max_message_length: i64,
    pub reply_mode: String,
    pub root_id: String,
    pub format_inline_images: bool,
    pub mentions_disabled: bool,
    pub notify: bool,
    pub broken_root: bool,
}

impl ShapeFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            content: string(raw, "content"),
            max_message_length: integer(raw, "max_message_length"),
            reply_mode: string(raw, "reply_mode"),
            root_id: string(raw, "root_id"),
            format_inline_images: boolean(raw, "format_inline_images"),
            mentions_disabled: boolean(raw, "mentions_disabled"),
            notify: boolean(raw, "notify"),
            broken_root: boolean(raw, "broken_root"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFacts {
    pub file_ids: Vec<String>,
    pub media_types: Vec<String>,
    pub size_bytes: i64,
    pub max_bytes: i64,
    pub sender_authorized: bool,
    pub batch_cap: i64,
}

impl MediaFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            file_ids: strings(raw, "file_ids"),
            media_types: strings(raw, "media_types"),
            size_bytes: integer(raw, "size_bytes"),
            max_bytes: integer(raw, "max_bytes"),
            sender_authorized: boolean(raw, "sender_authorized"),
            batch_cap: integer(raw, "batch_cap"),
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileFacts {
    pub chat_id: String,
    pub channel_id: String,
    pub team_id: String,
    pub is_dm: bool,
    pub chat_known: bool,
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
    pub allowed_users: Vec<String>,
    pub allowed_roles: Vec<String>,
}

impl ProfileFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            chat_id: string(raw, "chat_id"),
            channel_id: string(raw, "channel_id"),
            team_id: string(raw, "team_id"),
            is_dm: boolean(raw, "is_dm"),
            chat_known: boolean(raw, "chat_known"),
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
            allowed_users: strings(raw, "allowed_users"),
            allowed_roles: strings(raw, "allowed_roles"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MattermostFacts {
    pub event: EventFacts,
    pub command: CommandFacts,
    pub identity: IdentityFacts,
    pub auth: AuthFacts,
    pub shape: ShapeFacts,
    pub media: MediaFacts,
    pub dedup: DedupFacts,
    pub profile: ProfileFacts,
}

impl MattermostFacts {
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandVerdict {
    pub kind: String,
    pub name: String,
    pub raw_value: String,
    pub resolution: String,
    pub valid: bool,
    pub trimmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityVerdict {
    pub chat_type: String,
    pub chat_id: String,
    pub team_id: String,
    pub session_thread_id: String,
    pub root_id: String,
    pub reply_anchor: String,
    pub target_id: String,
    pub thread_action: String,
    pub flat_fallback: bool,
    pub drop_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthVerdict {
    pub admitted: bool,
    pub reason: String,
    pub user_authorized: bool,
    pub media_authorized: bool,
    pub effective_require_mention: bool,
    pub mention_stripped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeVerdict {
    pub kind: String,
    pub chunks: Vec<String>,
    pub formatted: String,
    pub mentions_disabled: bool,
    pub root_id: String,
    pub flat_fallback: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaVerdict {
    pub eligible: bool,
    pub message_type: String,
    pub reason: String,
    pub accepted_files: i64,
    pub bytes_accepted: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupVerdict {
    pub key: String,
    pub duplicate: bool,
    pub reason: String,
    pub retained: Vec<String>,
    pub evicted: Vec<String>,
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
pub struct MattermostVerdict {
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

fn format_inline_images(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        if index + 1 < chars.len() && chars[index] == '!' && chars[index + 1] == '[' {
            let close = (index + 2..chars.len()).find(|&cursor| chars[cursor] == ']');
            if let Some(close_at) = close {
                if close_at + 1 < chars.len() && chars[close_at + 1] == '(' {
                    let end = (close_at + 2..chars.len()).find(|&cursor| chars[cursor] == ')');
                    if let Some(end_at) = end {
                        if end_at > close_at + 2 {
                            for character in &chars[close_at + 2..end_at] {
                                out.push(*character);
                            }
                            index = end_at + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn chunk_text(text: &str, limit: i64) -> Vec<String> {
    let budget = limit.max(0) as usize;
    let mut pieces: Vec<String> = Vec::new();
    if budget > 0 && !text.is_empty() {
        let chars: Vec<char> = text.chars().collect();
        for part in chars.chunks(budget) {
            pieces.push(part.iter().collect());
        }
    }
    if pieces.len() <= 1 {
        return pieces;
    }
    let total = pieces.len();
    pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| format!("{} ({}/{})", piece, index + 1, total))
        .collect()
}

fn routing_decision(facts: &EventFacts) -> RoutingVerdict {
    let code = if facts.channel_code.is_empty() {
        "O"
    } else {
        facts.channel_code.as_str()
    };
    let chat_type = if facts.is_dm {
        "dm".to_string()
    } else {
        channel_type(code).to_string()
    };
    let mut verdict = RoutingVerdict {
        kind: "refuse".to_string(),
        action: facts.kind.clone(),
        synthetic_text: String::new(),
        message_type: String::new(),
        drop_reason: String::new(),
        chat_type,
    };
    match facts.kind.as_str() {
        "posted" => {
            verdict.kind = "message".to_string();
            verdict.message_type = "text".to_string();
            if !facts.has_actor || facts.message_id.is_empty() || facts.channel_id.is_empty() {
                verdict.drop_reason = "malformed".to_string();
            } else if facts.self_authored {
                verdict.drop_reason = "self_echo".to_string();
            } else if facts.is_system {
                verdict.drop_reason = "nonconversational".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "duplicate".to_string();
            } else if facts.command_text.starts_with('/') {
                verdict.kind = "command".to_string();
                verdict.message_type = "command".to_string();
            } else if facts.is_reply {
                verdict.kind = "thread_reply".to_string();
            }
        }
        "slash" => {
            verdict.kind = "command".to_string();
            verdict.message_type = "command".to_string();
            if !facts.has_actor || facts.channel_id.is_empty() {
                verdict.drop_reason = "malformed".to_string();
            }
        }
        "reaction_added" | "reaction_removed" => {
            verdict.action = if facts.kind == "reaction_added" {
                "added".to_string()
            } else {
                "removed".to_string()
            };
            verdict.synthetic_text = format!("reaction:{}", verdict.action);
            verdict.kind = "ignore".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
        "post_edited" | "post_deleted" | "typing" => {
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
    let text = facts.text.trim();
    let token: String = text
        .chars()
        .take_while(|character| !character.is_whitespace())
        .collect();
    let name = token.to_lowercase();
    if !name.starts_with('/') {
        return CommandVerdict {
            kind: "text".to_string(),
            name: String::new(),
            raw_value: String::new(),
            resolution: "text".to_string(),
            valid: true,
            trimmed: false,
        };
    }
    let raw_value: String = text
        .chars()
        .skip(token.chars().count())
        .collect::<String>()
        .trim()
        .to_string();
    let resolution = if !contains(&facts.known_commands, &name) {
        "unknown_command"
    } else if !facts.allowed_commands.is_empty() && !contains(&facts.allowed_commands, &name) {
        "command_not_allowed"
    } else if !facts.authorized {
        "unauthorized_command"
    } else {
        "known"
    };
    CommandVerdict {
        kind: "command".to_string(),
        name,
        raw_value,
        resolution: resolution.to_string(),
        valid: resolution == "known",
        trimmed: facts.has_prefix,
    }
}

fn identity_decision(facts: &IdentityFacts) -> IdentityVerdict {
    let code = if facts.channel_code.is_empty() {
        "O"
    } else {
        facts.channel_code.as_str()
    };
    let chat_type = if facts.is_dm {
        "dm".to_string()
    } else {
        channel_type(code).to_string()
    };
    let mut thread_id = facts.root_id.clone();
    let mut action = "none";
    if thread_id.is_empty()
        && facts.reply_mode == "thread"
        && !facts.is_dm
        && !facts.post_id.is_empty()
    {
        thread_id = facts.post_id.clone();
        action = "root_from_post";
    } else if !facts.root_id.is_empty() {
        action = "root_from_reply";
    }
    let root_id = if !facts.resolved_root_id.is_empty() {
        facts.resolved_root_id.clone()
    } else {
        thread_id.clone()
    };
    let reply_anchor = if !facts.metadata_thread_id.is_empty() {
        facts.metadata_thread_id.clone()
    } else if !root_id.is_empty() {
        root_id.clone()
    } else {
        facts.post_id.clone()
    };
    let flat_fallback =
        facts.reply_mode == "thread" && !root_id.is_empty() && facts.root_broken && facts.notify;
    if flat_fallback {
        action = "flat_fallback";
    }
    IdentityVerdict {
        chat_type,
        chat_id: facts.channel_id.clone(),
        team_id: facts.team_id.clone(),
        session_thread_id: thread_id,
        root_id,
        reply_anchor,
        target_id: facts.channel_id.clone(),
        thread_action: action.to_string(),
        flat_fallback,
        drop_reason: String::new(),
    }
}

fn auth_decision(facts: &AuthFacts) -> AuthVerdict {
    fn refuse(reason: &str, media: bool, mention: bool) -> AuthVerdict {
        AuthVerdict {
            admitted: false,
            reason: reason.to_string(),
            user_authorized: false,
            media_authorized: media,
            effective_require_mention: mention,
            mention_stripped: false,
        }
    }

    let is_dm = facts.is_dm;
    let keys = &facts.channel_keys;
    let allowed = &facts.allowed_channels;
    let free = &facts.free_channels;
    let free_channel =
        contains(free, "*") || contains(free, &facts.channel_id) || intersects(free, keys);
    let mention =
        facts.require_mention && !is_dm && !contains(free, "*") && !intersects(keys, free);
    let channel_allowed = !allowed.is_empty()
        && (contains(allowed, "*")
            || contains(allowed, &facts.channel_id)
            || intersects(allowed, keys));

    // Channel-level refusals happen before sender media authorization is read:
    // no known/allowed/mentioned channel means no media authorization either.
    if !facts.channel_known {
        return refuse("unknown_channel", false, mention);
    }
    if !is_dm {
        if !allowed.is_empty() && !contains(allowed, "*") && !channel_allowed {
            return refuse("channel_not_allowed", false, mention);
        }
        if mention && !free_channel && !facts.has_mention {
            return refuse("mention_required", false, mention);
        }
    }
    let media_authorized = facts.sender_authorized == "true";
    if facts.from_bot {
        let mode = facts.allow_bots.as_str();
        if !VALID_ALLOW_BOTS.contains(&mode) || mode == "none" {
            return refuse("bots_disabled", media_authorized, mention);
        }
        if mode == "mentions" && !facts.has_mention {
            return refuse("bot_not_mentioned", media_authorized, mention);
        }
    } else if facts.allowed_users.is_empty() {
        if !facts.allow_all_users && !facts.gateway_allow_all_users {
            return refuse("no_allowlist", media_authorized, mention);
        }
    } else if !contains(&facts.allowed_users, "*")
        && !contains(&facts.allowed_users, &facts.actor_id)
    {
        return refuse("user_not_allowed", media_authorized, mention);
    }
    AuthVerdict {
        admitted: true,
        reason: "admitted".to_string(),
        user_authorized: true,
        media_authorized,
        effective_require_mention: mention,
        mention_stripped: facts.has_mention,
    }
}

fn shape_decision(facts: &ShapeFacts) -> ShapeVerdict {
    let formatted = if facts.format_inline_images {
        format_inline_images(&facts.content)
    } else {
        facts.content.clone()
    };
    let chunks = chunk_text(&formatted, facts.max_message_length);
    let root_id = if facts.reply_mode == "thread" {
        facts.root_id.clone()
    } else {
        String::new()
    };
    let flat_fallback = !root_id.is_empty() && facts.broken_root && facts.notify;
    let truncated = formatted != facts.content || chunks.len() > 1;
    let kind = if root_id.is_empty() {
        "flat".to_string()
    } else {
        "thread".to_string()
    };
    ShapeVerdict {
        kind,
        chunks,
        formatted,
        mentions_disabled: facts.mentions_disabled,
        root_id,
        flat_fallback,
        truncated,
    }
}

fn media_decision(facts: &MediaFacts) -> MediaVerdict {
    fn result(
        eligible: bool,
        message_type: &str,
        reason: &str,
        accepted: i64,
        bytes: i64,
    ) -> MediaVerdict {
        MediaVerdict {
            eligible,
            message_type: message_type.to_string(),
            reason: reason.to_string(),
            accepted_files: accepted,
            bytes_accepted: bytes,
        }
    }
    if facts.file_ids.is_empty() {
        return result(false, "none", "no_files", 0, 0);
    }
    if !facts.sender_authorized {
        return result(false, "none", "sender_unauthorized", 0, 0);
    }
    if facts.max_bytes > 0 && facts.size_bytes > facts.max_bytes {
        return result(false, "none", "too_large", 0, 0);
    }
    let message_type = if facts
        .media_types
        .iter()
        .any(|mime| mime.starts_with("image/"))
    {
        "photo"
    } else if facts
        .media_types
        .iter()
        .any(|mime| mime.starts_with("audio/"))
    {
        "voice"
    } else {
        "document"
    };
    let accepted = (facts.file_ids.len() as i64).min(facts.batch_cap.max(0));
    result(true, message_type, "accepted", accepted, facts.size_bytes)
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    if facts.message_id.is_empty() {
        let mut retained = facts.order.clone();
        retained.sort();
        return DedupVerdict {
            key: String::new(),
            duplicate: false,
            reason: "missing_id".to_string(),
            retained,
            evicted: Vec::new(),
        };
    }
    let duplicate = match facts.seen_at_ms {
        Some(seen) => facts.now_ms - seen < facts.ttl_ms,
        None => false,
    };
    let reason = if duplicate {
        "seen_in_ttl".to_string()
    } else if facts.seen_at_ms.is_some() {
        "expired".to_string()
    } else {
        "new".to_string()
    };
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

    let chat_type = if facts.is_dm {
        "dm".to_string()
    } else {
        "group".to_string()
    };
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
    if !facts.chat_known {
        return refuse("unknown_channel", &chat_type, &delivery, mention, scoped);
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

pub fn decide(facts: &MattermostFacts) -> MattermostVerdict {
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
        ("refuse", command.resolution.as_str())
    } else if matches!(routing.kind.as_str(), "message" | "thread_reply")
        && media.reason == "too_large"
    {
        ("refuse", "attachment_too_large")
    } else if matches!(
        routing.kind.as_str(),
        "message" | "thread_reply" | "command"
    ) {
        ("accept", "accepted")
    } else {
        ("refuse", "unknown_event")
    };
    let no_wrong_bot_delivery = !(!profile.delivery_profile.is_empty()
        && !facts.profile.transport_profile.is_empty()
        && profile.delivery_profile != facts.profile.transport_profile);

    let reason = reason.to_string();
    MattermostVerdict {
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

    fn base() -> MattermostFacts {
        MattermostFacts::from_value(&json!({
            "event": {
                "kind": "posted", "message_id": "m1", "channel_id": "c1", "channel_code": "O",
                "has_actor": true, "self_authored": false, "is_system": false,
                "dedup_seen": false, "is_dm": false, "is_reply": false,
                "command_text": "hello", "from_bot": false, "has_file_ids": false
            },
            "command": {
                "name": "", "raw_value": "", "text": "hello", "has_prefix": false,
                "known_commands": KNOWN_COMMANDS, "allowed_commands": [], "authorized": true
            },
            "identity": {
                "channel_id": "c1", "channel_code": "O", "team_id": "t1", "post_id": "m1",
                "root_id": "", "reply_mode": DEFAULT_REPLY_MODE, "resolved_root_id": "",
                "root_broken": false, "notify": false, "metadata_thread_id": "", "is_dm": false
            },
            "auth": {
                "kind": "posted", "actor_id": "u1", "bot_user_id": "bot1", "is_dm": false,
                "channel_id": "c1", "channel_known": true, "channel_keys": ["c1"],
                "allowed_users": [], "allow_all_users": true, "gateway_allow_all_users": false,
                "allowed_channels": [], "free_channels": [], "require_mention": true,
                "has_mention": true, "from_bot": false, "allow_bots": DEFAULT_ALLOW_BOTS,
                "sender_authorized": "true"
            },
            "shape": {
                "content": "plain answer", "max_message_length": MAX_POST_LENGTH,
                "reply_mode": DEFAULT_REPLY_MODE, "root_id": "", "format_inline_images": true,
                "mentions_disabled": true, "notify": false, "broken_root": false
            },
            "media": {
                "file_ids": [], "media_types": [], "size_bytes": 128,
                "max_bytes": MAX_ATTACHMENT_BYTES, "sender_authorized": true,
                "batch_cap": MAX_FILES_PER_POST
            },
            "dedup": {
                "message_id": "m1", "seen_at_ms": null, "now_ms": 1_000_000,
                "ttl_ms": DEDUP_TTL_MS, "cache_size": DEDUP_MAX_SIZE, "order": [], "claim": true
            },
            "profile": {
                "chat_id": "c1", "channel_id": "c1", "team_id": "t1", "is_dm": false,
                "chat_known": true, "profile_bound": true, "is_secondary": false,
                "multiplex_active": false, "scope_bound": true,
                "transport_profile": "default", "runtime_profile": "default",
                "route_profile": "", "served_profiles": ["default"],
                "bot_owner_profile": "default", "delivery_profile_override": "",
                "delivery_adapter_present": true, "allowed_users": [], "allowed_roles": []
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(verdict.decision, "accept");
        assert_eq!(verdict.routing.kind, "message");
        assert_eq!(verdict.auth.reason, "admitted");
        assert_eq!(verdict.shape.kind, "flat");
        assert_eq!(verdict.media.reason, "no_files");
        assert_eq!(verdict.dedup.reason, "new");
        assert!(verdict.prompt_cache_stable);
        assert!(verdict.no_wrong_bot_delivery);
    }

    #[test]
    fn posted_ingress_drops_echo_system_and_duplicate() {
        let mut facts = base();
        facts.event.self_authored = true;
        assert_eq!(decide(&facts).reason, "self_echo");
        facts = base();
        facts.event.is_system = true;
        assert_eq!(decide(&facts).reason, "nonconversational");
        facts = base();
        facts.event.dedup_seen = true;
        assert_eq!(decide(&facts).reason, "duplicate");
    }

    #[test]
    fn reactions_and_edits_are_ignored_not_dispatched() {
        let mut facts = base();
        facts.event.kind = "reaction_added".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "ignore");
        assert_eq!(verdict.routing.synthetic_text, "reaction:added");
        facts = base();
        facts.event.kind = "post_edited".to_string();
        assert_eq!(decide(&facts).decision, "ignore");
    }

    #[test]
    fn mention_gating_and_channel_allowlist_fail_closed() {
        let mut facts = base();
        facts.auth.has_mention = false;
        assert_eq!(decide(&facts).reason, "mention_required");
        facts = base();
        facts.auth.allowed_channels = vec!["other".to_string()];
        assert_eq!(decide(&facts).reason, "channel_not_allowed");
        facts = base();
        facts.auth.allow_all_users = false;
        assert_eq!(decide(&facts).reason, "no_allowlist");
        facts = base();
        facts.auth.channel_known = false;
        assert_eq!(decide(&facts).reason, "unknown_channel");
    }

    #[test]
    fn channel_refusals_never_authorize_media() {
        let mut facts = base();
        facts.auth.channel_known = false;
        assert!(!decide(&facts).auth.media_authorized);
        facts = base();
        facts.auth.allowed_channels = vec!["other".to_string()];
        assert!(!decide(&facts).auth.media_authorized);
        facts = base();
        facts.auth.has_mention = false;
        assert!(!decide(&facts).auth.media_authorized);
    }

    #[test]
    fn command_resolution_is_fail_closed() {
        let mut facts = base();
        facts.event.command_text = "/frobnicate now".to_string();
        facts.command.text = "/frobnicate now".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.command.resolution, "unknown_command");
        assert_eq!(verdict.reason, "unknown_command");
        facts = base();
        facts.event.command_text = "/stop".to_string();
        facts.command.text = "/stop".to_string();
        facts.command.authorized = false;
        assert_eq!(decide(&facts).reason, "unauthorized_command");
    }

    #[test]
    fn thread_root_and_flat_fallback_are_distinct() {
        let mut facts = base();
        facts.identity.reply_mode = "thread".to_string();
        // shape_decision reads its own ShapeFacts, not IdentityFacts: a non-empty
        // root_id under thread reply mode is what makes shape.kind "thread".
        facts.shape.reply_mode = "thread".to_string();
        facts.shape.root_id = "m1".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.identity.thread_action, "root_from_post");
        assert_eq!(verdict.identity.root_id, "m1");
        assert_eq!(verdict.shape.kind, "thread");
        assert!(!verdict.shape.flat_fallback);

        facts = base();
        facts.identity.reply_mode = "thread".to_string();
        facts.identity.root_id = "r1".to_string();
        facts.identity.resolved_root_id = "r0".to_string();
        facts.identity.root_broken = true;
        facts.identity.notify = true;
        // A broken root plus notify on the shape side is what flips flat_fallback;
        // identity alone cannot drive the shape verdict.
        facts.shape.reply_mode = "thread".to_string();
        facts.shape.root_id = "r0".to_string();
        facts.shape.broken_root = true;
        facts.shape.notify = true;
        let verdict = decide(&facts);
        assert_eq!(verdict.identity.root_id, "r0");
        assert_eq!(verdict.identity.thread_action, "flat_fallback");
        assert!(verdict.identity.flat_fallback);
        assert!(verdict.shape.flat_fallback);
    }

    #[test]
    fn inline_images_are_flattened_and_long_posts_are_chunked() {
        let mut facts = base();
        facts.shape.content = "look ![cat](https://x/c.png) now".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.shape.formatted, "look https://x/c.png now");
        assert!(verdict.shape.truncated);
        facts = base();
        facts.shape.content = "abcdefgh".to_string();
        facts.shape.max_message_length = 4;
        let verdict = decide(&facts);
        assert_eq!(verdict.shape.chunks, ["abcd (1/2)", "efgh (2/2)"]);
    }

    #[test]
    fn oversized_and_unauthorized_attachments_are_refused() {
        let mut facts = base();
        facts.media.file_ids = vec!["f1".to_string()];
        facts.media.media_types = vec!["image/png".to_string()];
        facts.media.size_bytes = MAX_ATTACHMENT_BYTES + 1;
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.reason, "attachment_too_large");
        facts = base();
        facts.media.file_ids = vec!["f1".to_string()];
        facts.media.media_types = vec!["image/png".to_string()];
        facts.media.sender_authorized = false;
        let verdict = decide(&facts);
        assert_eq!(verdict.media.reason, "sender_unauthorized");
        assert!(!verdict.media.eligible);
    }

    #[test]
    fn profile_refusals_never_deliver_with_the_wrong_bot() {
        let mut facts = base();
        facts.profile.is_secondary = true;
        facts.profile.multiplex_active = true;
        facts.profile.profile_bound = false;
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.profile.reason, "unbound_secondary");
        facts = base();
        facts.profile.delivery_profile_override = "satellite".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.profile.reason, "wrong_bot");
        assert!(!verdict.no_wrong_bot_delivery);
    }
}
