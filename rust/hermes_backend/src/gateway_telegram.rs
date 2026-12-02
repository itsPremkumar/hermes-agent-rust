// Pure decision core for the TELEGRAM platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_telegram_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/telegram/adapter.py — update/event dispatch, chat-type normalization,
//     sender auth prefilter, mention/command extraction, callback/inline handling, media size and
//     outbound parse-mode selection.
//   * plugins/platforms/telegram/update_admission.py — the `bot_id:update_id` claim/receipt dedupe
//     key, its 24h TTL and 4096-entry bounded cache.
//   * plugins/platforms/telegram/telegram_addressing.py — leading-handle addressing, foreign
//     command targets and `@bot` trigger cleanup.
//   * plugins/platforms/telegram/telegram_entities.py — text/caption/rich addressing sources.
//   * plugins/platforms/telegram/telegram_ids.py — numeric vs `@username` chat ids, send targets
//     and positive reply anchors.
//   * plugins/platforms/telegram/telegram_media_budget.py — media source keys and budgets.
//   * hermes_cli/commands_platforms.py — Telegram command-name sanitizing, 32-char clamping, the
//     60-slot menu cap and description folding/truncation (registered-command resolution).
//   * gateway/platforms/base.py — the Telegram thread/reply-anchor rule.
//   * gateway/AGENTS.md + plugins/AGENTS.md — one identity per event, token locks, multiplex
//     fail-closed scoped reads, intake-vs-delivery bot and no-wrong-bot delivery.
//
// The field-name mirror `crate::gateway_adapters::ADAPTERS` ("telegram") is read for alignment;
// this module deliberately does not duplicate it.
//
// Purity / reuse contract:
//   No PTB SDK, network, filesystem, clock, env, config read, token, secret or process-global
//   state. Every input is an injected fact in `TelegramFacts`; every output is a serializable
//   verdict. Live wiring (Bot API client, webhook/polling, scoped secret reads, token locks,
//   claim/task ownership, delivery) stays in the embedding host.
//
// Fail-closed rules enforced here:
//   an unknown chat, an unbound secondary profile, an unbound multiplex scope, an unserved route,
//   a denied auth chain without a pairing pass, a resolved delivery bot that is not the receiving
//   bot (no wrong-bot delivery), and a missing delivery adapter all refuse. No token is emitted.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator (see its `defaults` block).
pub const SCHEMA: &str = "hermes-gateway-telegram-v1";
pub const DEFAULT_DEDUP_TTL_MS: i64 = 86_400_000;
pub const DEFAULT_SEEN_CAP: i64 = 4096;
pub const DEFAULT_MAX_CONCURRENT_UPDATES: i64 = 32;
pub const DEFAULT_MENU_MAX_COMMANDS: i64 = 60;
pub const BOT_API_MAX_COMMANDS: i64 = 100;
pub const CMD_NAME_LIMIT: usize = 32;
pub const COMMAND_DESC_CAP: usize = 256;
pub const MENU_DESC_CAP: usize = 40;
pub const DEFAULT_MAX_DOC_BYTES: i64 = 20 * 1024 * 1024;
pub const SELF_HOSTED_MAX_DOC_BYTES: i64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_UNAUTHORIZED_DM: &str = "ignore";
pub const MEDIA_KINDS: &[&str] = &[
    "photo",
    "video",
    "video_note",
    "audio",
    "voice",
    "document",
    "sticker",
    "animation",
];
pub const REFUSAL_REASONS: &[&str] = &[
    "unbound_secondary",
    "unscoped_profile",
    "unknown_chat",
    "unserved_profile",
    "missing_sender",
    "bots_disabled",
    "bot_not_mentioned",
    "no_delivery_adapter",
    "wrong_bot",
    "authz_denied",
];
// update_admission.py::_topic_lane separators and telegram_addressing.py::_SEPARATORS.
const HANDLE_SEPARATORS: &str = " \t\n\r,:;-";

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

fn optional_bool(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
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

fn lower_contains(list: &[String], needle: &str) -> bool {
    list.iter().any(|entry| entry.eq_ignore_ascii_case(needle))
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub update_id: i64,
    pub bot_id: String,
    pub has_message: bool,
    pub has_sender: bool,
    pub sender_id_present: bool,
    pub chat_id_present: bool,
    pub callback_id_present: bool,
    pub inline_id_present: bool,
    pub chat_member_action: String,
    pub is_service: bool,
    pub seen: bool,
    pub pending: bool,
    pub failed: bool,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            update_id: integer(raw, "update_id"),
            bot_id: string(raw, "bot_id"),
            has_message: boolean(raw, "has_message"),
            has_sender: boolean(raw, "has_sender"),
            sender_id_present: boolean(raw, "sender_id_present"),
            chat_id_present: boolean(raw, "chat_id_present"),
            callback_id_present: boolean(raw, "callback_id_present"),
            inline_id_present: boolean(raw, "inline_id_present"),
            chat_member_action: string(raw, "chat_member_action"),
            is_service: boolean(raw, "is_service"),
            seen: boolean(raw, "seen"),
            pending: boolean(raw, "pending"),
            failed: boolean(raw, "failed"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryFact {
    pub name: String,
    pub description: String,
}

impl EntryFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            description: string(raw, "description"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandFacts {
    pub raw_text: String,
    pub bot_username: String,
    pub leading_handles: Vec<String>,
    pub mentioned_usernames: Vec<String>,
    pub foreign_command_target: String,
    pub entries: Vec<EntryFact>,
    pub menu_max: i64,
}

impl CommandFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            raw_text: string(raw, "raw_text"),
            bot_username: string(raw, "bot_username"),
            leading_handles: strings(raw, "leading_handles"),
            mentioned_usernames: strings(raw, "mentioned_usernames"),
            foreign_command_target: string(raw, "foreign_command_target"),
            entries: raw
                .get("entries")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(EntryFact::from_value).collect())
                .unwrap_or_default(),
            menu_max: integer(raw, "menu_max"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthFacts {
    pub user_id: String,
    pub chat_type: String,
    pub allow_from: Vec<String>,
    pub group_allow_from: Vec<String>,
    pub allow_from_present: bool,
    pub group_allow_from_present: bool,
    pub env_allowed_users: Vec<String>,
    pub env_allow_all_users: bool,
    pub env_configured: bool,
    pub unauthorized_dm_behavior: String,
    pub auth_check_decision: Option<bool>,
    pub is_bot: bool,
    pub allow_bots: String,
    pub mentioned_bot: bool,
    pub multiplex_active: bool,
    pub scope_bound: bool,
    pub profile_bound: bool,
    pub is_secondary: bool,
    pub transport_profile: String,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub delivery_profile: String,
    pub delivery_adapter_present: bool,
    pub chat_known: bool,
    /// True when the facts were synthesized by the adapter for its OWN outbound dispatch.
    /// There is no inbound sender, so the `allow_from` rung (which admits *human* senders)
    /// does not apply; every profile, chat, bot and delivery guard still does.
    pub internal_origin: bool,
}

impl AuthFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            user_id: string(raw, "user_id"),
            chat_type: string(raw, "chat_type"),
            allow_from: strings(raw, "allow_from"),
            group_allow_from: strings(raw, "group_allow_from"),
            allow_from_present: boolean(raw, "allow_from_present"),
            group_allow_from_present: boolean(raw, "group_allow_from_present"),
            env_allowed_users: strings(raw, "env_allowed_users"),
            env_allow_all_users: boolean(raw, "env_allow_all_users"),
            env_configured: boolean(raw, "env_configured"),
            unauthorized_dm_behavior: string(raw, "unauthorized_dm_behavior"),
            auth_check_decision: optional_bool(raw, "auth_check_decision"),
            is_bot: boolean(raw, "is_bot"),
            allow_bots: string(raw, "allow_bots"),
            mentioned_bot: boolean(raw, "mentioned_bot"),
            multiplex_active: boolean(raw, "multiplex_active"),
            scope_bound: boolean(raw, "scope_bound"),
            profile_bound: boolean(raw, "profile_bound"),
            is_secondary: boolean(raw, "is_secondary"),
            transport_profile: string(raw, "transport_profile"),
            route_profile: string(raw, "route_profile"),
            served_profiles: strings(raw, "served_profiles"),
            delivery_profile: string(raw, "delivery_profile"),
            delivery_adapter_present: boolean(raw, "delivery_adapter_present"),
            chat_known: boolean(raw, "chat_known"),
            internal_origin: boolean(raw, "internal_origin"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityFacts {
    pub raw_chat_type: String,
    pub is_forum: bool,
    pub thread_id_raw: Option<i64>,
    pub is_topic_message: bool,
    pub reply_to_raw: String,
    pub chat_id_raw: String,
    pub message_id: String,
    pub internal: bool,
}

impl IdentityFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            raw_chat_type: string(raw, "raw_chat_type"),
            is_forum: boolean(raw, "is_forum"),
            thread_id_raw: optional_integer(raw, "thread_id_raw"),
            is_topic_message: boolean(raw, "is_topic_message"),
            reply_to_raw: string(raw, "reply_to_raw"),
            chat_id_raw: string(raw, "chat_id_raw"),
            message_id: string(raw, "message_id"),
            internal: boolean(raw, "internal"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFacts {
    pub kind: String,
    pub file_size: i64,
    pub max_bytes: i64,
    pub has_file: bool,
    pub caption_present: bool,
}

impl MediaFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            file_size: integer(raw, "file_size"),
            max_bytes: integer(raw, "max_bytes"),
            has_file: boolean(raw, "has_file"),
            caption_present: boolean(raw, "caption_present"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupFacts {
    pub key: String,
    pub seen: bool,
    pub pending: bool,
    pub seen_at_ms: Option<i64>,
    pub now_ms: i64,
    pub ttl_ms: i64,
    pub order: Vec<String>,
    pub cap: i64,
    pub accepted: bool,
    pub completed: bool,
    pub failed: bool,
}

impl DedupFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            key: string(raw, "key"),
            seen: boolean(raw, "seen"),
            pending: boolean(raw, "pending"),
            seen_at_ms: optional_integer(raw, "seen_at_ms"),
            now_ms: integer(raw, "now_ms"),
            ttl_ms: integer(raw, "ttl_ms"),
            order: strings(raw, "order"),
            cap: integer(raw, "cap"),
            accepted: boolean(raw, "accepted"),
            completed: boolean(raw, "completed"),
            failed: boolean(raw, "failed"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundFacts {
    pub target_ref: String,
    pub content: String,
    pub thread_id: String,
    pub reply_mode: String,
    pub chunk_index: i64,
    pub reply_to: String,
    pub markdown_requested: bool,
    pub entity_parse_ok: bool,
    pub html_template: bool,
    pub notifications_mode: String,
    pub notify: bool,
    pub is_approval_prompt: bool,
}

impl OutboundFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            target_ref: string(raw, "target_ref"),
            content: string(raw, "content"),
            thread_id: string(raw, "thread_id"),
            reply_mode: string(raw, "reply_mode"),
            chunk_index: integer(raw, "chunk_index"),
            reply_to: string(raw, "reply_to"),
            markdown_requested: boolean(raw, "markdown_requested"),
            entity_parse_ok: boolean(raw, "entity_parse_ok"),
            html_template: boolean(raw, "html_template"),
            notifications_mode: string(raw, "notifications_mode"),
            notify: boolean(raw, "notify"),
            is_approval_prompt: boolean(raw, "is_approval_prompt"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelegramFacts {
    pub event: EventFacts,
    pub command: CommandFacts,
    pub auth: AuthFacts,
    pub identity: IdentityFacts,
    pub media: MediaFacts,
    pub dedup: DedupFacts,
    pub outbound: OutboundFacts,
}

impl TelegramFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            event: EventFacts::from_value(raw.get("event").unwrap_or(&Value::Null)),
            command: CommandFacts::from_value(raw.get("command").unwrap_or(&Value::Null)),
            auth: AuthFacts::from_value(raw.get("auth").unwrap_or(&Value::Null)),
            identity: IdentityFacts::from_value(raw.get("identity").unwrap_or(&Value::Null)),
            media: MediaFacts::from_value(raw.get("media").unwrap_or(&Value::Null)),
            dedup: DedupFacts::from_value(raw.get("dedup").unwrap_or(&Value::Null)),
            outbound: OutboundFacts::from_value(raw.get("outbound").unwrap_or(&Value::Null)),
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
    pub drop_reason: String,
    pub synthetic_text: String,
    pub message_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandVerdict {
    pub text: String,
    pub name: String,
    pub is_command: bool,
    pub registered: bool,
    pub addressed_to_self: bool,
    pub excluded_by_address: bool,
    pub effective_type: String,
    pub menu_commands: Vec<String>,
    pub hidden_count: i64,
    pub menu_max: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthVerdict {
    pub admitted: bool,
    pub reason: String,
    pub chat_type: String,
    pub delivery_profile: String,
    pub effective_allow_bots: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityVerdict {
    pub chat_type: String,
    pub thread_id: String,
    pub reply_to_message_id: String,
    pub chat_id: String,
    pub chat_id_kind: String,
    pub reply_anchor: String,
    pub topic_signal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaVerdict {
    pub kind: String,
    pub eligible: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupVerdict {
    pub key: String,
    pub duplicate: bool,
    pub reason: String,
    pub receipt: bool,
    pub retained: Vec<String>,
    pub evicted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundVerdict {
    pub chat_id: String,
    pub chat_id_kind: String,
    pub thread_id: String,
    pub reply_to_message_id: String,
    pub parse_mode: String,
    pub parse_reason: String,
    pub disable_notification: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelegramVerdict {
    pub routing: RoutingVerdict,
    pub command: CommandVerdict,
    pub auth: AuthVerdict,
    pub identity: IdentityVerdict,
    pub media: MediaVerdict,
    pub dedup: DedupVerdict,
    pub outbound: OutboundVerdict,
    pub decision: String,
    pub reason: String,
    pub no_wrong_bot_delivery: bool,
    pub prompt_cache_stable: bool,
}

// --------------------------------------------------------------------------- //
// Pure transformations
// --------------------------------------------------------------------------- //

// adapter.py::_normalize_chat_type + _gateway_chat_type.
fn normalize_chat_type(chat_type: &str, is_forum: bool) -> String {
    let trimmed = chat_type.trim();
    let normalized = if trimmed.is_empty() {
        "dm".to_string()
    } else {
        trimmed.to_lowercase()
    };
    match normalized.as_str() {
        "private" => "dm".to_string(),
        "supergroup" => {
            if is_forum {
                "forum".to_string()
            } else {
                "group".to_string()
            }
        }
        "group" | "forum" | "channel" => normalized,
        _ => "dm".to_string(),
    }
}

// telegram_addressing.py: drop our @handle from trigger text (entity-free model of
// clean_bot_trigger_text). Boundary is end-of-text or a non-alphanumeric, non-underscore char.
fn strip_handle(text: &str, username: &str) -> String {
    if text.is_empty() || username.is_empty() {
        return text.to_string();
    }
    let handle: Vec<char> = username.to_lowercase().chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '@' && index + 1 + handle.len() <= chars.len() {
            let candidate: Vec<char> = chars[index + 1..index + 1 + handle.len()]
                .iter()
                .flat_map(|c| c.to_lowercase())
                .collect();
            let end = index + 1 + handle.len();
            let boundary =
                end == chars.len() || !(chars[end].is_alphanumeric() || chars[end] == '_');
            if candidate == handle && boundary {
                out.push(' ');
                index = end;
                while index < chars.len() && HANDLE_SEPARATORS.contains(chars[index]) {
                    index += 1;
                }
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    let collected: String = out.into_iter().collect();
    let collapsed = collected
        .split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ");
    if collapsed.is_empty() {
        text.to_string()
    } else {
        collapsed
    }
}

// commands_platforms.py::_sanitize_telegram_name.
fn sanitize_name(raw: &str) -> String {
    let lowered = raw.to_lowercase().replace('-', "_");
    for ch in lowered.chars() {
        if ch.is_alphanumeric() && !ch.is_ascii_alphanumeric() {
            return String::new();
        }
    }
    let kept: Vec<char> = lowered
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    let mut folded: Vec<char> = Vec::new();
    for ch in kept {
        if ch == '_' && folded.last() == Some(&'_') {
            continue;
        }
        folded.push(ch);
    }
    while folded.first() == Some(&'_') {
        folded.remove(0);
    }
    while folded.last() == Some(&'_') {
        folded.pop();
    }
    folded.into_iter().collect()
}

fn truncate_desc(desc: &str, limit: usize) -> String {
    let chars: Vec<char> = desc.chars().collect();
    if chars.len() <= limit {
        return desc.to_string();
    }
    let mut out: String = chars[..limit.saturating_sub(3)].iter().copied().collect();
    out.push_str("...");
    out
}

// commands_platforms.py::_clamp_command_names.
fn clamp_entries(entries: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut result = Vec::new();
    for (name, desc) in entries {
        let chars: Vec<char> = name.chars().collect();
        let mut final_name = name;
        if chars.len() > CMD_NAME_LIMIT {
            let mut candidate: String = chars[..CMD_NAME_LIMIT].iter().copied().collect();
            if used.contains(&candidate) {
                let prefix: String = chars[..CMD_NAME_LIMIT - 1].iter().copied().collect();
                let mut found = false;
                for digit in '0'..='9' {
                    let next = format!("{prefix}{digit}");
                    if !used.contains(&next) {
                        candidate = next;
                        found = true;
                        break;
                    }
                }
                if !found {
                    continue;
                }
            }
            final_name = candidate;
        }
        if used.contains(&final_name) {
            continue;
        }
        used.insert(final_name.clone());
        result.push((final_name, desc));
    }
    result
}

fn command_decision(facts: &CommandFacts) -> CommandVerdict {
    let text = strip_handle(&facts.raw_text, &facts.bot_username);
    let is_command = text.starts_with('/');
    let mut name = String::new();
    if is_command {
        let rest = &text[1..];
        if let Some(token) = rest.split_whitespace().next() {
            let bare = token.split('@').next().unwrap_or(token);
            name = bare.to_lowercase();
        }
    }

    let mut sanitized: Vec<(String, String)> = Vec::new();
    for entry in &facts.entries {
        let clean = sanitize_name(&entry.name);
        if !clean.is_empty() {
            sanitized.push((clean, entry.description.clone()));
        }
    }
    let clamped = clamp_entries(sanitized);
    let menu_max = facts.menu_max.clamp(1, BOT_API_MAX_COMMANDS);
    let desc_cap = MENU_DESC_CAP.min(COMMAND_DESC_CAP);
    let menu_commands: Vec<String> = clamped
        .iter()
        .take(menu_max as usize)
        .map(|(n, desc)| format!("{}:{}", n, truncate_desc(desc, desc_cap)))
        .collect();
    let hidden_count = (clamped.len() as i64 - menu_commands.len() as i64).max(0);

    let own = facts.bot_username.to_lowercase();
    let foreign = facts.foreign_command_target.to_lowercase();
    let addressed = !own.is_empty()
        && foreign.is_empty()
        && (lower_contains(&facts.leading_handles, &own)
            || lower_contains(&facts.mentioned_usernames, &own));
    let excluded = !foreign.is_empty() || (!facts.leading_handles.is_empty() && !addressed);
    let registered = clamped.iter().any(|(entry_name, _)| entry_name == &name);

    let effective_type = (if !is_command {
        "text"
    } else if registered {
        "command"
    } else {
        "unknown_command"
    })
    .to_string();

    CommandVerdict {
        text,
        name,
        is_command,
        registered,
        addressed_to_self: addressed,
        excluded_by_address: excluded,
        effective_type,
        menu_commands,
        hidden_count,
        menu_max,
    }
}

fn routing_decision(facts: &EventFacts) -> RoutingVerdict {
    let mut verdict = RoutingVerdict {
        kind: "refuse".to_string(),
        action: String::new(),
        drop_reason: String::new(),
        synthetic_text: String::new(),
        message_type: String::new(),
    };
    match facts.kind.as_str() {
        "message" | "edited_message" | "channel_post" => {
            verdict.kind = "message".to_string();
            verdict.action = facts.kind.clone();
            verdict.message_type = "text".to_string();
            if !facts.has_message || !facts.has_sender || !facts.sender_id_present {
                verdict.drop_reason = "malformed".to_string();
            } else if !facts.chat_id_present {
                verdict.drop_reason = "missing_chat".to_string();
            }
        }
        "callback_query" => {
            verdict.kind = "callback_query".to_string();
            verdict.message_type = "command".to_string();
            verdict.synthetic_text = "/callback".to_string();
            if !facts.callback_id_present {
                verdict.drop_reason = "missing_callback_id".to_string();
            }
        }
        "inline_query" => {
            verdict.kind = "inline_query".to_string();
            verdict.message_type = "command".to_string();
            verdict.synthetic_text = "/inline".to_string();
            if !facts.inline_id_present {
                verdict.drop_reason = "missing_inline_id".to_string();
            }
        }
        "chat_member" | "my_chat_member" => {
            verdict.kind = "chat_member".to_string();
            verdict.message_type = "command".to_string();
            let action = if facts.chat_member_action.is_empty() {
                "update"
            } else {
                facts.chat_member_action.as_str()
            };
            verdict.action = action.to_string();
            verdict.synthetic_text = format!("/member {}", action);
        }
        "message_reaction" => {
            verdict.kind = "reaction".to_string();
            verdict.message_type = "command".to_string();
            verdict.synthetic_text = "/reaction".to_string();
            if !facts.chat_id_present {
                verdict.drop_reason = "missing_ids".to_string();
            }
        }
        "service_message" => {
            verdict.kind = "ignore".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
        _ => {
            verdict.drop_reason = "unknown_event".to_string();
        }
    }
    verdict
}

fn auth_decision(facts: &AuthFacts) -> AuthVerdict {
    fn refuse(facts: &AuthFacts, reason: &str, delivery: &str, bots: &str) -> AuthVerdict {
        AuthVerdict {
            admitted: false,
            reason: reason.to_string(),
            chat_type: facts.chat_type.clone(),
            delivery_profile: delivery.to_string(),
            effective_allow_bots: bots.to_string(),
        }
    }

    let chat_type = facts.chat_type.clone();
    let is_group = matches!(chat_type.as_str(), "group" | "forum" | "channel");
    let bots = if matches!(facts.allow_bots.as_str(), "mentions" | "all") {
        facts.allow_bots.as_str()
    } else {
        "none"
    };
    let delivery = if !facts.delivery_profile.is_empty() {
        facts.delivery_profile.clone()
    } else {
        facts.transport_profile.clone()
    };
    let wrong_bot = !delivery.is_empty()
        && !facts.transport_profile.is_empty()
        && delivery != facts.transport_profile;

    if facts.is_secondary && facts.multiplex_active && !facts.profile_bound {
        return refuse(facts, "unbound_secondary", &delivery, bots);
    }
    if facts.multiplex_active && !facts.scope_bound {
        return refuse(facts, "unscoped_profile", &delivery, bots);
    }
    if !facts.chat_known {
        return refuse(facts, "unknown_chat", &delivery, bots);
    }
    if !facts.route_profile.is_empty() && !contains(&facts.served_profiles, &facts.route_profile) {
        return refuse(facts, "unserved_profile", &delivery, bots);
    }
    if facts.user_id.is_empty() {
        return refuse(facts, "missing_sender", &delivery, bots);
    }
    if facts.is_bot && bots == "none" {
        return refuse(facts, "bots_disabled", &delivery, bots);
    }
    if facts.is_bot && bots == "mentions" && !facts.mentioned_bot {
        return refuse(facts, "bot_not_mentioned", &delivery, bots);
    }

    let mut allow = facts.allow_from.clone();
    if is_group {
        allow.extend(facts.group_allow_from.iter().cloned());
    }
    let allow_present = facts.allow_from_present || (is_group && facts.group_allow_from_present);
    let admit_reason = if facts.internal_origin {
        // The adapter's own outbound dispatch: there is no inbound sender to authorize, so
        // the `allow_from` / env / pairing rungs (which exist to admit *human* senders) are
        // not consulted. Python never builds an auth context for an outbound send at all.
        // Every guard above still ran: scope, known chat, served profile and sender presence.
        "internal_origin_grant"
    } else if allow_present && (contains(&allow, &facts.user_id) || contains(&allow, "*")) {
        "allowlist_grant"
    } else if !facts.env_allowed_users.is_empty()
        && contains(&facts.env_allowed_users, &facts.user_id)
    {
        "env_allowlist_grant"
    } else if facts.env_allow_all_users {
        "env_allow_all"
    } else if facts.auth_check_decision == Some(true) {
        "auth_check_grant"
    } else if !allow_present && !facts.env_configured {
        "no_policy"
    } else if !is_group && matches!(facts.unauthorized_dm_behavior.as_str(), "pair" | "decline") {
        "pairing_pass"
    } else {
        return refuse(facts, "authz_denied", &delivery, bots);
    };

    if !facts.delivery_adapter_present {
        return refuse(facts, "no_delivery_adapter", &delivery, bots);
    }
    if wrong_bot {
        return refuse(facts, "wrong_bot", &delivery, bots);
    }
    AuthVerdict {
        admitted: true,
        reason: admit_reason.to_string(),
        chat_type,
        delivery_profile: delivery,
        effective_allow_bots: bots.to_string(),
    }
}

// telegram_ids.py::parse_telegram_message_id — a positive int only.
fn parse_message_id(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() || !trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<i64>().ok().filter(|value| *value > 0)
}

fn numeric_chat_id(raw: &str) -> Option<i64> {
    let stripped = raw.strip_prefix('-').unwrap_or(raw);
    if stripped.is_empty() || !stripped.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>().ok()
}

fn identity_decision(facts: &IdentityFacts) -> IdentityVerdict {
    let chat_type = normalize_chat_type(&facts.raw_chat_type, facts.is_forum);
    let forum_signal = facts.thread_id_raw.is_some() && (facts.is_topic_message || facts.is_forum);
    let mut thread_id = String::new();
    if let Some(raw_thread) = facts.thread_id_raw {
        if (chat_type == "forum" && forum_signal) || (chat_type == "dm" && facts.is_topic_message) {
            thread_id = raw_thread.to_string();
        }
    }

    let reply_to_message_id = match parse_message_id(&facts.reply_to_raw) {
        Some(value) => value.to_string(),
        None => String::new(),
    };
    let chat_id = match numeric_chat_id(&facts.chat_id_raw) {
        Some(value) => value.to_string(),
        None => facts.chat_id_raw.trim().to_string(),
    };
    let chat_id_kind = (if numeric_chat_id(&facts.chat_id_raw).is_some() {
        "numeric"
    } else {
        "username"
    })
    .to_string();

    // gateway/platforms/base.py::_reply_anchor_for_event — forum topics carry no reply anchor.
    let reply_anchor = if facts.internal || (chat_type == "forum" && !thread_id.is_empty()) {
        String::new()
    } else if !reply_to_message_id.is_empty() {
        reply_to_message_id.clone()
    } else {
        facts.message_id.clone()
    };

    IdentityVerdict {
        chat_type,
        thread_id,
        reply_to_message_id,
        chat_id,
        chat_id_kind,
        reply_anchor,
        topic_signal: forum_signal,
    }
}

fn media_decision(facts: &MediaFacts) -> MediaVerdict {
    let mut verdict = MediaVerdict {
        kind: facts.kind.clone(),
        eligible: false,
        reason: String::new(),
    };
    if facts.kind.is_empty() {
        verdict.reason = "none".to_string();
        return verdict;
    }
    if !MEDIA_KINDS.contains(&facts.kind.as_str()) {
        verdict.reason = "unsupported".to_string();
        return verdict;
    }
    if !facts.has_file {
        verdict.reason = "missing_file".to_string();
        return verdict;
    }
    if !(0 < facts.file_size && facts.file_size <= facts.max_bytes) {
        verdict.reason = "oversized".to_string();
        return verdict;
    }
    verdict.eligible = true;
    verdict.reason = "eligible".to_string();
    verdict
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    let duplicate = facts.seen || facts.pending;
    let reason = (if facts.key.is_empty() {
        "missing_id"
    } else if duplicate {
        "seen_or_pending"
    } else {
        "new"
    })
    .to_string();

    let mut order = facts.order.clone();
    if let Some(seen) = facts.seen_at_ms {
        if facts.now_ms.saturating_sub(seen) >= facts.ttl_ms {
            order.retain(|entry| entry != &facts.key);
        }
    }
    let receipt = (facts.accepted || facts.completed) && !facts.failed;
    if receipt && !facts.key.is_empty() && !contains(&order, &facts.key) {
        order.push(facts.key.clone());
    }
    let mut evicted = Vec::new();
    let cap = facts.cap.max(0) as usize;
    while order.len() > cap {
        evicted.push(order.remove(0));
    }
    DedupVerdict {
        key: facts.key.clone(),
        duplicate,
        reason,
        receipt,
        retained: order,
        evicted,
    }
}

// telegram_ids.py::parse_send_target — "<chat_id>[:<topic_id>]", a named DM topic or @username.
fn outbound_decision(facts: &OutboundFacts) -> OutboundVerdict {
    let reference = facts.target_ref.trim();
    let mut chat_raw = reference.to_string();
    let mut topic = facts.thread_id.clone();

    let chars: Vec<char> = reference.chars().collect();

    // telegram_ids.py::_SEND_TARGET_RE: `^\s*(-?\d+)(?::(\d+))?\s*$`.
    let mut index = 0usize;
    if chars.first() == Some(&'-') {
        index += 1;
    }
    let digits_start = index;
    while index < chars.len() && chars[index].is_ascii_digit() {
        index += 1;
    }
    let mut numeric_chat = String::new();
    let mut numeric_topic = String::new();
    let numeric = if index > digits_start {
        numeric_chat = chars[..index].iter().copied().collect();
        if index < chars.len() && chars[index] == ':' {
            let topic_start = index + 1;
            index = topic_start;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            if index > topic_start {
                numeric_topic = chars[topic_start..index].iter().copied().collect();
            }
        }
        index == chars.len()
    } else {
        false
    };

    // telegram_ids.py::_NAMED_DM_TOPIC_TARGET_RE: `^\s*(\d+):([^:\s][^:]*?)\s*$`.
    let colon = chars.iter().position(|ch| *ch == ':');
    let named = if !numeric {
        colon.and_then(|at| {
            let left: String = chars[..at].iter().copied().collect();
            let right: String = chars[at + 1..]
                .iter()
                .copied()
                .collect::<String>()
                .trim_end()
                .to_string();
            let first = right.chars().next()?;
            let ok = !left.is_empty()
                && left.chars().all(|ch| ch.is_ascii_digit())
                && !first.is_whitespace()
                && first != ':'
                && !right.contains(':');
            if ok { Some((left, right)) } else { None }
        })
    } else {
        None
    };

    // telegram_ids.py::_TELEGRAM_USERNAME_RE: `@[A-Za-z0-9_]{4,32}`.
    let username = reference.starts_with('@')
        && (4..=32).contains(&(chars.len() - 1))
        && chars[1..]
            .iter()
            .all(|ch| ch.is_ascii_alphanumeric() || *ch == '_');

    let mut chat_id_kind = (if reference.starts_with('@') {
        "username"
    } else {
        "numeric"
    })
    .to_string();
    if numeric {
        chat_raw = numeric_chat;
        if !numeric_topic.is_empty() {
            topic = numeric_topic;
        }
        chat_id_kind = "numeric".to_string();
    } else if let Some((left, right)) = named {
        chat_raw = left;
        topic = right;
        chat_id_kind = "named_dm_topic".to_string();
    } else if username {
        chat_raw = reference.to_string();
        chat_id_kind = "username".to_string();
    }

    let chat_id = match numeric_chat_id(&chat_raw) {
        Some(value) => value.to_string(),
        None => chat_raw.clone(),
    };
    let is_dm = numeric_chat_id(&chat_raw)
        .map(|value| value > 0)
        .unwrap_or(false);

    let reply_to_message_id = if facts.reply_mode == "all"
        || (facts.reply_mode == "first" && facts.chunk_index == 0)
        || (facts.reply_mode != "off" && is_dm && !topic.is_empty() && !facts.reply_to.is_empty())
    {
        facts.reply_to.clone()
    } else {
        String::new()
    };

    let (parse_mode, parse_reason) = if facts.html_template {
        ("HTML", "html_template")
    } else if facts.markdown_requested {
        if facts.entity_parse_ok {
            ("MarkdownV2", "markdown")
        } else {
            ("", "markdown_parse_fallback")
        }
    } else {
        ("", "plain")
    };
    let disable_notification =
        facts.notifications_mode == "important" && !facts.notify && !facts.is_approval_prompt;

    OutboundVerdict {
        chat_id,
        chat_id_kind,
        thread_id: topic,
        reply_to_message_id,
        parse_mode: parse_mode.to_string(),
        parse_reason: parse_reason.to_string(),
        disable_notification,
    }
}

// --------------------------------------------------------------------------- //
// Entry point
// --------------------------------------------------------------------------- //

pub fn decide(facts: &TelegramFacts) -> TelegramVerdict {
    let routing = routing_decision(&facts.event);
    let command = command_decision(&facts.command);
    let auth = auth_decision(&facts.auth);
    let identity = identity_decision(&facts.identity);
    let media = media_decision(&facts.media);
    let dedup = dedup_decision(&facts.dedup);
    let outbound = outbound_decision(&facts.outbound);

    let (decision, reason) = if routing.kind == "ignore" {
        ("ignore", "ignored_event")
    } else if !routing.drop_reason.is_empty() {
        ("refuse", routing.drop_reason.as_str())
    } else if !auth.admitted {
        ("refuse", auth.reason.as_str())
    } else if routing.kind == "message" && dedup.duplicate {
        ("refuse", "duplicate")
    } else if routing.kind == "message" && command.excluded_by_address {
        ("refuse", "wrong_bot_address")
    } else if routing.kind == "message" && !media.kind.is_empty() && !media.eligible {
        ("refuse", "media_ineligible")
    } else if matches!(
        routing.kind.as_str(),
        "message" | "callback_query" | "inline_query" | "chat_member" | "reaction"
    ) {
        ("accept", "accepted")
    } else {
        ("refuse", "unknown_event")
    };
    let no_wrong_bot_delivery = !(!auth.delivery_profile.is_empty()
        && !facts.auth.transport_profile.is_empty()
        && auth.delivery_profile != facts.auth.transport_profile);

    let reason = reason.to_string();
    TelegramVerdict {
        routing,
        command,
        auth,
        identity,
        media,
        dedup,
        outbound,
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

    fn base() -> TelegramFacts {
        TelegramFacts::from_value(&json!({
            "event": {
                "kind": "message", "update_id": 1, "bot_id": "bot1", "has_message": true,
                "has_sender": true, "sender_id_present": true, "chat_id_present": true,
                "callback_id_present": false, "inline_id_present": false,
                "chat_member_action": "", "is_service": false, "seen": false,
                "pending": false, "failed": false
            },
            "command": {
                "raw_text": "hello", "bot_username": "hermes_bot", "leading_handles": [],
                "mentioned_usernames": [], "foreign_command_target": "",
                "entries": [{"name": "help", "description": "Show help"}],
                "menu_max": DEFAULT_MENU_MAX_COMMANDS
            },
            "auth": {
                "user_id": "42", "chat_type": "dm", "allow_from": [], "group_allow_from": [],
                "allow_from_present": false, "group_allow_from_present": false,
                "env_allowed_users": [], "env_allow_all_users": false, "env_configured": false,
                "unauthorized_dm_behavior": DEFAULT_UNAUTHORIZED_DM, "auth_check_decision": null,
                "is_bot": false, "allow_bots": "none", "mentioned_bot": true,
                "multiplex_active": false, "scope_bound": true, "profile_bound": true,
                "is_secondary": false, "transport_profile": "default", "route_profile": "",
                "served_profiles": ["default"], "delivery_profile": "",
                "delivery_adapter_present": true, "chat_known": true
            },
            "identity": {
                "raw_chat_type": "private", "is_forum": false, "thread_id_raw": null,
                "is_topic_message": false, "reply_to_raw": "", "chat_id_raw": "12345",
                "message_id": "101", "internal": false
            },
            "media": {
                "kind": "", "file_size": 0, "max_bytes": DEFAULT_MAX_DOC_BYTES,
                "has_file": true, "caption_present": false
            },
            "dedup": {
                "key": "bot1:1", "seen": false, "pending": false, "seen_at_ms": null,
                "now_ms": 1_000_000, "ttl_ms": DEFAULT_DEDUP_TTL_MS, "order": [],
                "cap": DEFAULT_SEEN_CAP, "accepted": true, "completed": false, "failed": false
            },
            "outbound": {
                "target_ref": "12345", "content": "answer", "thread_id": "",
                "reply_mode": "first", "chunk_index": 0, "reply_to": "101",
                "markdown_requested": true, "entity_parse_ok": true, "html_template": false,
                "notifications_mode": "important", "notify": false, "is_approval_prompt": false
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(verdict.decision, "accept");
        assert_eq!(verdict.routing.kind, "message");
        assert_eq!(verdict.command.effective_type, "text");
        assert_eq!(verdict.auth.reason, "no_policy");
        assert_eq!(verdict.identity.chat_type, "dm");
        assert_eq!(verdict.outbound.parse_mode, "MarkdownV2");
        assert!(verdict.no_wrong_bot_delivery);
        assert!(verdict.prompt_cache_stable);
    }

    #[test]
    fn chat_type_and_thread_identity_are_distinct() {
        let mut facts = base();
        facts.identity = IdentityFacts::from_value(&json!({
            "raw_chat_type": "supergroup", "is_forum": true, "thread_id_raw": 777,
            "is_topic_message": true, "reply_to_raw": "55", "chat_id_raw": "-100123",
            "message_id": "101", "internal": false
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.identity.chat_type, "forum");
        assert_eq!(verdict.identity.thread_id, "777");
        assert_eq!(verdict.identity.reply_anchor, "");

        let mut group = base();
        group.identity = IdentityFacts::from_value(&json!({
            "raw_chat_type": "supergroup", "is_forum": false, "thread_id_raw": 777,
            "is_topic_message": false, "reply_to_raw": "55", "chat_id_raw": "-100123",
            "message_id": "101", "internal": false
        }));
        let verdict = decide(&group);
        assert_eq!(verdict.identity.chat_type, "group");
        assert_eq!(verdict.identity.thread_id, "");
        assert_eq!(verdict.identity.reply_anchor, "55");
    }

    #[test]
    fn fail_closed_refusals_never_deliver_to_the_wrong_bot() {
        let mut facts = base();
        facts.auth = AuthFacts::from_value(&json!({
            "user_id": "42", "chat_type": "dm", "delivery_profile": "satellite",
            "transport_profile": "default", "chat_known": true,
            "served_profiles": ["default"], "delivery_adapter_present": true
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.auth.reason, "wrong_bot");
        assert!(!verdict.no_wrong_bot_delivery);

        let mut unbound = base();
        unbound.auth = AuthFacts::from_value(&json!({
            "user_id": "42", "chat_type": "dm", "is_secondary": true,
            "multiplex_active": true, "profile_bound": false, "chat_known": true,
            "transport_profile": "default", "delivery_adapter_present": true
        }));
        let verdict = decide(&unbound);
        assert_eq!(verdict.auth.reason, "unbound_secondary");
        assert!(verdict.prompt_cache_stable);
    }

    #[test]
    fn registered_command_resolution_is_deterministic() {
        let mut facts = base();
        facts.command = CommandFacts::from_value(&json!({
            "raw_text": "/help@hermes_bot now", "bot_username": "hermes_bot",
            "leading_handles": [], "mentioned_usernames": ["hermes_bot"],
            "foreign_command_target": "", "menu_max": 2,
            "entries": [
                {"name": "help", "description": "Show help"},
                {"name": "中文helper", "description": "Dropped"},
                {"name": "new", "description": "New session"}
            ]
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.command.name, "help");
        assert!(verdict.command.registered);
        assert_eq!(verdict.command.effective_type, "command");
        assert_eq!(
            verdict.command.menu_commands,
            vec!["help:Show help".to_string(), "new:New session".to_string()]
        );
        assert_eq!(verdict.command.hidden_count, 0);
    }

    #[test]
    fn dedupe_receipt_is_bounded_and_parse_mode_falls_back() {
        let mut facts = base();
        facts.dedup = DedupFacts::from_value(&json!({
            "key": "bot1:new", "seen": false, "pending": false, "seen_at_ms": null,
            "now_ms": 100, "ttl_ms": DEFAULT_DEDUP_TTL_MS, "order": ["bot1:old", "bot1:mid"],
            "cap": 2, "accepted": true, "completed": false, "failed": false
        }));
        facts.outbound = OutboundFacts::from_value(&json!({
            "target_ref": "@my_channel", "content": "answer", "thread_id": "",
            "reply_mode": "first", "chunk_index": 0, "reply_to": "101",
            "markdown_requested": true, "entity_parse_ok": false, "html_template": false,
            "notifications_mode": "important", "notify": false, "is_approval_prompt": false
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.dedup.evicted, vec!["bot1:old".to_string()]);
        assert_eq!(
            verdict.dedup.retained,
            vec!["bot1:mid".to_string(), "bot1:new".to_string()]
        );
        assert_eq!(verdict.outbound.parse_mode, "");
        assert_eq!(verdict.outbound.parse_reason, "markdown_parse_fallback");
        assert_eq!(verdict.outbound.chat_id_kind, "username");
    }
}
