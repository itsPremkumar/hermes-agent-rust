// Pure decision core for the FEISHU platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_feishu_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/feishu/adapter.py — event dispatch, `_admit`, mention map/strip and
//     command translation, `_build_outbound_payload` (text/post), reply-root vs native
//     `thread_id`, `_is_duplicate` TTL and `_resolve_outbound_file_routing`.
//   * plugins/platforms/feishu/adapter_synthetic_events.py — reactions/card clicks as
//     synthetic turns and the fail-closed synthetic chat type.
//   * plugins/platforms/feishu/feishu_comment.py + feishu_comment_rules.py — drive-comment
//     filtering, per-document rule fallback, pairing policy and the unbound secondary-profile
//     refusal; tools/feishu_doc_tool.py + feishu_drive_tool.py — the comment toolsets.
//   * gateway/platforms/base.py — the Feishu reply-anchor rule (thread reply vs message id).
//   * gateway/AGENTS.md + plugins/AGENTS.md — one canonical identity per event, scoped secret
//     reads, intake-vs-delivery bot and the no-wrong-bot-delivery invariant.
//
// Purity / reuse contract:
//   No lark SDK, network, filesystem, clock, env, config read, secret or process-global state.
//   Every input is an injected fact in `FeishuFacts`; every output is a serializable verdict.
//   This module composes rather than duplicates the other migration topics: the small Feishu
//   text-normalizer slice lives in `crate::gateway_runtime`, tool-schema gating in
//   `crate::gateway_tool_catalog` and curator decisions in `crate::gateway_skill_curator`.
//   Live wiring (SDK callbacks, client contextvar, chat-info lookup, secret scope binding and
//   delivery) stays in the embedding host.
//
// Fail-closed rules enforced here:
//   an unknown chat or an unbound secondary profile refuses; a routed-to-unserved profile
//   refuses; a resolved delivery bot that is not the receiving bot refuses (no wrong-bot
//   delivery); a reaction on a message not authored by our app is dropped; a synthetic event
//   whose chat lookup failed is judged by group policy, never treated as a DM.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator (adapter.py::_load_settings and constants).
pub const SCHEMA: &str = "hermes-gateway-feishu-v1";
pub const DEFAULT_DEDUP_TTL_MS: i64 = 86_400_000;
pub const DEFAULT_CARD_DEDUP_TTL_MS: i64 = 900_000;
pub const DEFAULT_DEDUP_CACHE_SIZE: i64 = 2048;
pub const DEFAULT_GROUP_POLICY: &str = "allowlist";
pub const DEFAULT_COMMENT_POLICY: &str = "pairing";
pub const DEFAULT_ALLOW_BOTS: &str = "none";
pub const DEFAULT_REQUIRE_MENTION: bool = true;
pub const PREFERRED_LOCALE: &str = "zh_cn";
pub const COMMENT_TOOLSETS: &[&str] = &["feishu_doc", "feishu_drive"];
pub const INTERACTIVE_CARD_KINDS: &[&str] = &["approval", "update_prompt", "clarify", "picker"];
pub const VALID_COMMENT_POLICIES: &[&str] = &["allowlist", "pairing"];
pub const REPLY_FALLBACK_CODES: &[i64] = &[230011, 231003];
pub const OPUS_UPLOAD_EXTENSIONS: &[&str] = &[".ogg", ".opus"];
pub const MEDIA_UPLOAD_EXTENSIONS: &[&str] = &[".mp4", ".mov", ".avi", ".m4v"];
pub const IMAGE_EXTENSIONS: &[&str] = &[".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp"];
pub const IMAGE_UPLOAD_TYPE: &str = "message";
pub const FILE_UPLOAD_TYPE: &str = "stream";
// adapter.py::_MENTION_BOUNDARY_CHARS / _TRAILING_TERMINAL_PUNCT.
const MENTION_BOUNDARY_CHARS: &str = " \t\n\r.,;:!?、，。；：！？()[]{}<>\"'`";
const TRAILING_TERMINAL_PUNCT: &str = " \t\n\r.!?。！？";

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

fn sorted_unique(values: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = values.iter().cloned().collect();
    set.into_iter().collect()
}

fn char_set(value: &str) -> BTreeSet<char> {
    value.chars().collect()
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotFact {
    pub open_id: String,
    pub user_id: String,
    pub name: String,
}

impl BotFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            open_id: string(raw, "open_id"),
            user_id: string(raw, "user_id"),
            name: string(raw, "name"),
        }
    }

    // _FeishuBotIdentity.matches: open_id > user_id > name; ids authoritative when both present.
    fn matches(&self, open_id: &str, user_id: &str, name: &str) -> bool {
        if !open_id.is_empty() && !self.open_id.is_empty() {
            return open_id == self.open_id;
        }
        if !user_id.is_empty() && !self.user_id.is_empty() {
            return user_id == self.user_id;
        }
        !self.name.is_empty() && name == self.name
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MentionFact {
    pub key: String,
    pub open_id: String,
    pub user_id: String,
    pub name: String,
    pub is_all: bool,
}

impl MentionFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            key: string(raw, "key"),
            open_id: string(raw, "open_id"),
            user_id: string(raw, "user_id"),
            name: string(raw, "name"),
            is_all: boolean(raw, "is_all"),
        }
    }

    fn display(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if !self.open_id.is_empty() {
            self.open_id.clone()
        } else {
            "user".to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub operator_type: String,
    pub has_message: bool,
    pub has_sender: bool,
    pub sender_id_present: bool,
    pub message_id: String,
    pub chat_id: String,
    pub emoji: String,
    pub token: String,
    pub card_token: String,
    pub card_token_seen: bool,
    pub card_tag: String,
    pub card_value_json: String,
    pub approval_route: bool,
    pub operator_open_id: String,
    pub loop_ready: bool,
    pub chat_known: bool,
    pub chat_mode: String,
    pub dedup_seen: bool,
    pub bot_app_id: String,
    pub reacted_sender_id: String,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            operator_type: string(raw, "operator_type"),
            has_message: boolean(raw, "has_message"),
            has_sender: boolean(raw, "has_sender"),
            sender_id_present: boolean(raw, "sender_id_present"),
            message_id: string(raw, "message_id"),
            chat_id: string(raw, "chat_id"),
            emoji: string(raw, "emoji"),
            token: string(raw, "token"),
            card_token: string(raw, "card_token"),
            card_token_seen: boolean(raw, "card_token_seen"),
            card_tag: string(raw, "card_tag"),
            card_value_json: string(raw, "card_value_json"),
            approval_route: boolean(raw, "approval_route"),
            operator_open_id: string(raw, "operator_open_id"),
            loop_ready: boolean(raw, "loop_ready"),
            chat_known: boolean(raw, "chat_known"),
            chat_mode: string(raw, "chat_mode"),
            dedup_seen: boolean(raw, "dedup_seen"),
            bot_app_id: string(raw, "bot_app_id"),
            reacted_sender_id: string(raw, "reacted_sender_id"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageFacts {
    pub raw_type: String,
    pub raw_text: String,
    pub mentions: Vec<MentionFact>,
    pub bot: BotFact,
    pub inbound_type: String,
    pub media_urls: Vec<String>,
}

impl MessageFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            raw_type: string(raw, "raw_type"),
            raw_text: string(raw, "raw_text"),
            mentions: raw
                .get("mentions")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(MentionFact::from_value).collect())
                .unwrap_or_default(),
            bot: BotFact::from_value(raw.get("bot").unwrap_or(&Value::Null)),
            inbound_type: string(raw, "inbound_type"),
            media_urls: strings(raw, "media_urls"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundFacts {
    pub content: String,
    pub prefer_post: bool,
    pub markdown_hint: bool,
    pub card_kind: String,
    pub card_template: String,
    pub has_actions: bool,
}

impl OutboundFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            content: string(raw, "content"),
            prefer_post: boolean(raw, "prefer_post"),
            markdown_hint: boolean(raw, "markdown_hint"),
            card_kind: string(raw, "card_kind"),
            card_template: string(raw, "card_template"),
            has_actions: boolean(raw, "has_actions"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocGateFacts {
    pub comment_event: bool,
    pub self_author: bool,
    pub addressed_to_self: bool,
    pub notice_allowed: bool,
    pub required_fields_present: bool,
    pub scope_bound: bool,
    pub secondary_unbound: bool,
    pub rule_enabled: bool,
    pub policy: String,
    pub allow_from: Vec<String>,
    pub pairing_approved: Vec<String>,
    pub user_open_id: String,
    pub file_type: String,
    pub file_token: String,
    pub exact_keys: Vec<String>,
    pub wildcard_present: bool,
    pub wiki_token: String,
    pub wiki_keys_present: bool,
    pub sdk_available: bool,
    pub client_bound: bool,
    pub comment_tools: Vec<String>,
}

impl DocGateFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            comment_event: boolean(raw, "comment_event"),
            self_author: boolean(raw, "self_author"),
            addressed_to_self: boolean(raw, "addressed_to_self"),
            notice_allowed: boolean(raw, "notice_allowed"),
            required_fields_present: boolean(raw, "required_fields_present"),
            scope_bound: boolean(raw, "scope_bound"),
            secondary_unbound: boolean(raw, "secondary_unbound"),
            rule_enabled: boolean(raw, "rule_enabled"),
            policy: string(raw, "policy"),
            allow_from: strings(raw, "allow_from"),
            pairing_approved: strings(raw, "pairing_approved"),
            user_open_id: string(raw, "user_open_id"),
            file_type: string(raw, "file_type"),
            file_token: string(raw, "file_token"),
            exact_keys: strings(raw, "exact_keys"),
            wildcard_present: boolean(raw, "wildcard_present"),
            wiki_token: string(raw, "wiki_token"),
            wiki_keys_present: boolean(raw, "wiki_keys_present"),
            sdk_available: boolean(raw, "sdk_available"),
            client_bound: boolean(raw, "client_bound"),
            comment_tools: strings(raw, "comment_tools"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyFacts {
    pub thread_id: String,
    pub parent_id: String,
    pub upper_message_id: String,
    pub root_id: String,
    pub message_id: String,
    pub metadata_thread_id: String,
    pub metadata_reply_to: String,
    pub reply_to_override: String,
    pub chat_id: String,
    pub internal: bool,
    pub reply_error_code: i64,
}

impl ReplyFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            thread_id: string(raw, "thread_id"),
            parent_id: string(raw, "parent_id"),
            upper_message_id: string(raw, "upper_message_id"),
            root_id: string(raw, "root_id"),
            message_id: string(raw, "message_id"),
            metadata_thread_id: string(raw, "metadata_thread_id"),
            metadata_reply_to: string(raw, "metadata_reply_to"),
            reply_to_override: string(raw, "reply_to_override"),
            chat_id: string(raw, "chat_id"),
            internal: boolean(raw, "internal"),
            reply_error_code: integer(raw, "reply_error_code"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFacts {
    pub file_path: String,
    pub requested_message_type: String,
    pub is_voice: bool,
    pub connected: bool,
    pub exists: bool,
    pub transcode_available: bool,
}

impl MediaFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            file_path: string(raw, "file_path"),
            requested_message_type: string(raw, "requested_message_type"),
            is_voice: boolean(raw, "is_voice"),
            connected: boolean(raw, "connected"),
            exists: boolean(raw, "exists"),
            transcode_available: boolean(raw, "transcode_available"),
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
    pub card_token: String,
    pub card_token_seen: bool,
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
            card_token: string(raw, "card_token"),
            card_token_seen: boolean(raw, "card_token_seen"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileFacts {
    pub chat_id: String,
    pub chat_known: bool,
    pub profile_bound: bool,
    pub is_secondary: bool,
    pub multiplex_active: bool,
    pub transport_profile: String,
    pub runtime_profile: String,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub bot_owner_profile: String,
    pub delivery_profile_override: String,
    pub delivery_adapter_present: bool,
    pub allow_all_dm: bool,
    pub group_policy: String,
    pub allowed_users: Vec<String>,
    pub admins: Vec<String>,
    pub blacklist: Vec<String>,
    pub sender_ids: Vec<String>,
    pub bot_ids: Vec<String>,
    pub is_bot: bool,
    pub allow_bots: String,
    pub require_mention: bool,
    pub has_chat_rule: bool,
    pub chat_require_mention: bool,
    pub is_group: bool,
    pub mentioned_bot: bool,
}

impl ProfileFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            chat_id: string(raw, "chat_id"),
            chat_known: boolean(raw, "chat_known"),
            profile_bound: boolean(raw, "profile_bound"),
            is_secondary: boolean(raw, "is_secondary"),
            multiplex_active: boolean(raw, "multiplex_active"),
            transport_profile: string(raw, "transport_profile"),
            runtime_profile: string(raw, "runtime_profile"),
            route_profile: string(raw, "route_profile"),
            served_profiles: strings(raw, "served_profiles"),
            bot_owner_profile: string(raw, "bot_owner_profile"),
            delivery_profile_override: string(raw, "delivery_profile_override"),
            delivery_adapter_present: boolean(raw, "delivery_adapter_present"),
            allow_all_dm: boolean(raw, "allow_all_dm"),
            group_policy: string(raw, "group_policy"),
            allowed_users: strings(raw, "allowed_users"),
            admins: strings(raw, "admins"),
            blacklist: strings(raw, "blacklist"),
            sender_ids: strings(raw, "sender_ids"),
            bot_ids: strings(raw, "bot_ids"),
            is_bot: boolean(raw, "is_bot"),
            allow_bots: string(raw, "allow_bots"),
            require_mention: boolean(raw, "require_mention"),
            has_chat_rule: boolean(raw, "has_chat_rule"),
            chat_require_mention: boolean(raw, "chat_require_mention"),
            is_group: boolean(raw, "is_group"),
            mentioned_bot: boolean(raw, "mentioned_bot"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeishuFacts {
    pub event: EventFacts,
    pub message: MessageFacts,
    pub outbound: OutboundFacts,
    pub doc_gate: DocGateFacts,
    pub reply: ReplyFacts,
    pub media: MediaFacts,
    pub dedup: DedupFacts,
    pub profile: ProfileFacts,
}

impl FeishuFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            event: EventFacts::from_value(raw.get("event").unwrap_or(&Value::Null)),
            message: MessageFacts::from_value(raw.get("message").unwrap_or(&Value::Null)),
            outbound: OutboundFacts::from_value(raw.get("outbound").unwrap_or(&Value::Null)),
            doc_gate: DocGateFacts::from_value(raw.get("doc_gate").unwrap_or(&Value::Null)),
            reply: ReplyFacts::from_value(raw.get("reply").unwrap_or(&Value::Null)),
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
    pub synthetic_chat_type: String,
    pub settles_inline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MentionVerdict {
    pub text: String,
    pub command: String,
    pub is_command: bool,
    pub hint: String,
    pub mentions_bot: bool,
    pub dropped: bool,
    pub effective_type: String,
    pub self_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeVerdict {
    pub msg_type: String,
    pub reason: String,
    pub locale: String,
    pub template: String,
    pub actions: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocGateVerdict {
    pub allowed: bool,
    pub reason: String,
    pub match_source: String,
    pub policy: String,
    pub toolsets: Vec<String>,
    pub wiki_recheck: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyVerdict {
    pub session_thread_id: String,
    pub reply_to_message_id: String,
    pub reply_in_thread: bool,
    pub reply_anchor: String,
    pub effective_reply_to: String,
    pub receive_id: String,
    pub receive_id_type: String,
    pub api: String,
    pub fallback_to_create: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaVerdict {
    pub upload_type: String,
    pub msg_type: String,
    pub eligible: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupVerdict {
    pub key: String,
    pub duplicate: bool,
    pub reason: String,
    pub evicted: Vec<String>,
    pub retained: Vec<String>,
    pub card_duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileVerdict {
    pub admitted: bool,
    pub reason: String,
    pub chat_type: String,
    pub delivery_profile: String,
    pub effective_require_mention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeishuVerdict {
    pub routing: RoutingVerdict,
    pub mentions: MentionVerdict,
    pub shape: ShapeVerdict,
    pub doc_gate: DocGateVerdict,
    pub reply: ReplyVerdict,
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

fn normalize_text(text: &str, refs: &[MentionFact]) -> String {
    let chars: Vec<char> = text.chars().collect();
    let prefix: Vec<char> = "@_user_".chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        if index + prefix.len() <= chars.len() && chars[index..index + prefix.len()] == prefix[..] {
            let mut end = index + prefix.len();
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            if end > index + prefix.len() {
                let key: String = chars[index..end].iter().collect();
                match refs.iter().find(|ref_row| ref_row.key == key) {
                    None => out.push(' '),
                    Some(ref_row) => {
                        out.push(' ');
                        out.push('@');
                        out.extend(ref_row.display().chars());
                    }
                }
                index = end;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    let collected: String = out.into_iter().collect();
    let replaced = collected
        .replace("@_all", "@all")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    for line in replaced.split('\n') {
        let mut collapsed = String::new();
        let mut in_whitespace = false;
        for character in line.chars() {
            if character.is_whitespace() {
                if !in_whitespace && !collapsed.is_empty() {
                    collapsed.push(' ');
                }
                in_whitespace = true;
            } else {
                collapsed.push(character);
                in_whitespace = false;
            }
        }
        let candidate = collapsed.trim().to_string();
        if !candidate.is_empty() {
            lines.push(candidate);
        }
    }
    lines.join("\n").trim().to_string()
}

fn strip_edge_self_mentions(text: &str, self_names: &[String]) -> String {
    if text.is_empty() || self_names.is_empty() {
        return text.to_string();
    }
    let boundary = char_set(MENTION_BOUNDARY_CHARS);
    let terminal = char_set(TRAILING_TERMINAL_PUNCT);
    let mut remaining: Vec<char> = text.chars().collect();
    let mut start = 0usize;
    while start < remaining.len() && remaining[start].is_whitespace() {
        start += 1;
    }
    let _ = remaining.drain(0..start);

    loop {
        let mut changed = false;
        for name in self_names {
            let mention: Vec<char> = name.chars().collect();
            if mention.is_empty() || mention.len() > remaining.len() {
                continue;
            }
            if remaining[..mention.len()] != mention[..] {
                continue;
            }
            let after = mention.len();
            if after < remaining.len() && !boundary.contains(&remaining[after]) {
                continue;
            }
            let _ = remaining.drain(0..after);
            let mut lead = 0usize;
            while lead < remaining.len() && remaining[lead].is_whitespace() {
                lead += 1;
            }
            let _ = remaining.drain(0..lead);
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }

    loop {
        let mut end = remaining.len();
        while end > 0 && terminal.contains(&remaining[end - 1]) {
            end -= 1;
        }
        let body = &remaining[..end];
        let tail: Vec<char> = remaining[end..].to_vec();
        let mut changed = false;
        for name in self_names {
            let mention: Vec<char> = name.chars().collect();
            if mention.is_empty() || mention.len() > body.len() {
                continue;
            }
            let begin = body.len() - mention.len();
            if body[begin..] == mention[..] {
                let mut cut = begin;
                while cut > 0 && body[cut - 1].is_whitespace() {
                    cut -= 1;
                }
                let mut next: Vec<char> = body[..cut].to_vec();
                next.extend(tail.iter().copied());
                remaining = next;
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    remaining.into_iter().collect()
}

fn routing_decision(facts: &EventFacts) -> RoutingVerdict {
    let mut verdict = RoutingVerdict {
        kind: "refuse".to_string(),
        action: String::new(),
        synthetic_text: String::new(),
        message_type: String::new(),
        drop_reason: String::new(),
        synthetic_chat_type: String::new(),
        settles_inline: false,
    };
    let chat_type = if facts.chat_known && facts.chat_mode == "p2p" {
        "p2p"
    } else {
        "group"
    }
    .to_string();

    match facts.kind.as_str() {
        "message" => {
            verdict.kind = "message".to_string();
            if !facts.has_message || !facts.has_sender || !facts.sender_id_present {
                verdict.drop_reason = "malformed".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "duplicate".to_string();
            }
        }
        "reaction_added" | "reaction_removed" => {
            verdict.action = if facts.kind == "reaction_added" {
                "added"
            } else {
                "removed"
            }
            .to_string();
            if facts.operator_type == "bot" || facts.operator_type == "app" {
                verdict.drop_reason = "bot_origin".to_string();
            } else if facts.message_id.is_empty() {
                verdict.drop_reason = "missing_ids".to_string();
            } else if !facts.loop_ready {
                verdict.drop_reason = "loop_not_ready".to_string();
            } else if !facts.bot_app_id.is_empty() && facts.reacted_sender_id != facts.bot_app_id {
                verdict.drop_reason = "not_our_message".to_string();
            } else {
                verdict.kind = "reaction".to_string();
                let emoji = if facts.emoji.is_empty() {
                    "UNKNOWN"
                } else {
                    facts.emoji.as_str()
                };
                verdict.synthetic_text = format!("reaction:{}:{}", verdict.action, emoji);
                verdict.message_type = "text".to_string();
                verdict.synthetic_chat_type = chat_type;
            }
        }
        "card_action" => {
            if facts.operator_open_id.is_empty() || facts.chat_id.is_empty() {
                verdict.drop_reason = "missing_ids".to_string();
            } else if !facts.card_token.is_empty() && facts.card_token_seen {
                verdict.drop_reason = "card_duplicate".to_string();
            } else if !facts.loop_ready {
                verdict.drop_reason = "loop_not_ready".to_string();
            } else if facts.approval_route {
                verdict.kind = "card_action".to_string();
                verdict.settles_inline = true;
            } else {
                verdict.kind = "card_action".to_string();
                let tag = if facts.card_tag.is_empty() {
                    "button"
                } else {
                    facts.card_tag.as_str()
                };
                verdict.synthetic_text = format!("/card {}", tag);
                if !facts.card_value_json.is_empty() {
                    verdict.synthetic_text.push(' ');
                    verdict.synthetic_text.push_str(&facts.card_value_json);
                }
                verdict.message_type = "command".to_string();
                verdict.synthetic_chat_type = chat_type;
            }
        }
        "chat_member_added" | "chat_member_removed" => {
            verdict.kind = "chat_member".to_string();
        }
        "drive_comment" => {
            verdict.kind = "drive_comment".to_string();
        }
        "meeting_invite" => {
            verdict.kind = "meeting_invite".to_string();
        }
        "message_read" | "message_recalled" => {
            verdict.kind = "ignore".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
        _ => {
            verdict.drop_reason = "unknown_event".to_string();
        }
    }
    verdict
}

fn mentions_decision(facts: &MessageFacts) -> MentionVerdict {
    let mut self_names: Vec<String> = Vec::new();
    let mut hint_parts: Vec<String> = Vec::new();
    let mut seen_hints: BTreeSet<String> = BTreeSet::new();
    let mut mentions_bot = facts.raw_text.contains("@_all");

    for mention in &facts.mentions {
        let is_self = facts
            .bot
            .matches(&mention.open_id, &mention.user_id, &mention.name);
        if is_self || mention.is_all {
            mentions_bot = true;
        }
        if is_self {
            self_names.push(format!("@{}", mention.display()));
        } else {
            let signature = format!(
                "{}:{}:{}",
                if mention.is_all { "1" } else { "0" },
                mention.open_id,
                mention.name
            );
            if seen_hints.insert(signature) {
                let part = if mention.is_all {
                    "@all".to_string()
                } else if !mention.open_id.is_empty() {
                    let name = if mention.name.is_empty() {
                        "unknown"
                    } else {
                        mention.name.as_str()
                    };
                    format!("{} (open_id={})", name, mention.open_id)
                } else if mention.name.is_empty() {
                    "unknown".to_string()
                } else {
                    mention.name.clone()
                };
                hint_parts.push(part);
            }
        }
    }

    let text = strip_edge_self_mentions(
        &normalize_text(&facts.raw_text, &facts.mentions),
        &self_names,
    );
    let is_command = text.starts_with('/');
    let rest = if is_command { text[1..].trim() } else { "" };
    let command = rest.split_whitespace().next().unwrap_or("").to_string();
    let effective_type = if facts.inbound_type.is_empty() || facts.inbound_type == "text" {
        if is_command { "command" } else { "text" }
    } else {
        facts.inbound_type.as_str()
    }
    .to_string();
    let dropped = (facts.inbound_type.is_empty() || facts.inbound_type == "text")
        && text.is_empty()
        && facts.media_urls.is_empty();
    let hint = if hint_parts.is_empty() {
        String::new()
    } else {
        format!("[Mentioned: {}]", hint_parts.join(", "))
    };
    MentionVerdict {
        text,
        command,
        is_command,
        hint,
        mentions_bot,
        dropped,
        effective_type,
        self_names: {
            let mut names = self_names;
            names.sort();
            names
        },
    }
}

fn shape_decision(facts: &OutboundFacts) -> ShapeVerdict {
    if INTERACTIVE_CARD_KINDS.contains(&facts.card_kind.as_str()) {
        return ShapeVerdict {
            msg_type: "interactive".to_string(),
            reason: format!("card:{}", facts.card_kind),
            locale: String::new(),
            template: facts.card_template.clone(),
            actions: facts.has_actions,
        };
    }
    if facts.prefer_post {
        return ShapeVerdict {
            msg_type: "post".to_string(),
            reason: "prefer_post".to_string(),
            locale: PREFERRED_LOCALE.to_string(),
            template: String::new(),
            actions: false,
        };
    }
    if facts.markdown_hint {
        return ShapeVerdict {
            msg_type: "post".to_string(),
            reason: "markdown_hint".to_string(),
            locale: PREFERRED_LOCALE.to_string(),
            template: String::new(),
            actions: false,
        };
    }
    ShapeVerdict {
        msg_type: "text".to_string(),
        reason: "plain_text".to_string(),
        locale: String::new(),
        template: String::new(),
        actions: false,
    }
}

fn doc_gate_decision(facts: &DocGateFacts) -> DocGateVerdict {
    fn refuse(reason: &str, match_source: &str, policy: &str) -> DocGateVerdict {
        DocGateVerdict {
            allowed: false,
            reason: reason.to_string(),
            match_source: match_source.to_string(),
            policy: policy.to_string(),
            toolsets: Vec::new(),
            wiki_recheck: false,
        }
    }

    if !facts.comment_event {
        return refuse("not_comment_event", "top", DEFAULT_COMMENT_POLICY);
    }
    if facts.secondary_unbound {
        return refuse("unbound_secondary", "top", DEFAULT_COMMENT_POLICY);
    }
    if facts.self_author {
        return refuse("self_author", "top", DEFAULT_COMMENT_POLICY);
    }
    if !facts.addressed_to_self {
        return refuse("not_addressed", "top", DEFAULT_COMMENT_POLICY);
    }
    if !facts.notice_allowed {
        return refuse("bad_notice", "top", DEFAULT_COMMENT_POLICY);
    }
    if !facts.required_fields_present {
        return refuse("missing_fields", "top", DEFAULT_COMMENT_POLICY);
    }

    let key = format!("{}:{}", facts.file_type, facts.file_token);
    let wiki_key = if facts.wiki_token.is_empty() {
        String::new()
    } else {
        format!("wiki:{}", facts.wiki_token)
    };
    let mut match_source = "top".to_string();
    let mut priority = 2u8;
    if contains(&facts.exact_keys, &key) {
        match_source = format!("exact:{}", key);
        priority = 0;
    } else if !wiki_key.is_empty() && contains(&facts.exact_keys, &wiki_key) {
        match_source = format!("exact:{}", wiki_key);
        priority = 0;
    } else if facts.wildcard_present {
        match_source = "wildcard".to_string();
        priority = 1;
    }
    let wiki_recheck = priority >= 1 && facts.wiki_keys_present && !facts.wiki_token.is_empty();
    if wiki_recheck && contains(&facts.exact_keys, &wiki_key) {
        match_source = format!("exact:{}", wiki_key);
    }
    let policy = if VALID_COMMENT_POLICIES.contains(&facts.policy.as_str()) {
        facts.policy.clone()
    } else {
        DEFAULT_COMMENT_POLICY.to_string()
    };
    if !facts.rule_enabled {
        return refuse("comments_disabled", &match_source, &policy);
    }
    let allowed_user = contains(&facts.allow_from, &facts.user_open_id)
        || (policy == DEFAULT_COMMENT_POLICY
            && contains(&facts.pairing_approved, &facts.user_open_id));
    if !allowed_user {
        return refuse("user_denied", &match_source, &policy);
    }
    if !facts.sdk_available {
        return refuse("no_sdk", &match_source, &policy);
    }
    if !facts.client_bound || !facts.scope_bound {
        return refuse("no_client", &match_source, &policy);
    }
    DocGateVerdict {
        allowed: true,
        reason: "allowed".to_string(),
        match_source,
        policy,
        toolsets: sorted_unique(&facts.comment_tools),
        wiki_recheck,
    }
}

fn reply_decision(facts: &ReplyFacts) -> ReplyVerdict {
    let thread = facts.thread_id.clone();
    let reply_to = if !facts.parent_id.is_empty() {
        facts.parent_id.clone()
    } else if !facts.upper_message_id.is_empty() {
        facts.upper_message_id.clone()
    } else {
        facts.root_id.clone()
    };
    let anchor = if facts.internal {
        String::new()
    } else if !thread.is_empty() && !reply_to.is_empty() {
        reply_to.clone()
    } else {
        facts.message_id.clone()
    };
    let effective = if !facts.reply_to_override.is_empty() {
        facts.reply_to_override.clone()
    } else if !facts.metadata_thread_id.is_empty() {
        facts.metadata_reply_to.clone()
    } else {
        String::new()
    };
    let (api, receive_id, receive_id_type) = if !effective.is_empty() {
        ("reply", String::new(), String::new())
    } else if !facts.metadata_thread_id.is_empty() {
        (
            "create",
            facts.metadata_thread_id.clone(),
            "thread_id".to_string(),
        )
    } else if let Some(rest) = facts.chat_id.strip_prefix("feishu_user_id:") {
        ("create", rest.to_string(), "user_id".to_string())
    } else if facts.chat_id.starts_with("ou_") {
        ("create", facts.chat_id.clone(), "open_id".to_string())
    } else {
        ("create", facts.chat_id.clone(), "chat_id".to_string())
    };
    ReplyVerdict {
        session_thread_id: thread,
        reply_to_message_id: reply_to,
        reply_in_thread: !facts.thread_id.is_empty(),
        reply_anchor: anchor,
        effective_reply_to: effective,
        receive_id,
        receive_id_type,
        api: api.to_string(),
        fallback_to_create: REPLY_FALLBACK_CODES.contains(&facts.reply_error_code),
    }
}

fn file_extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.rsplit('\\').next().unwrap_or(name);
    match name.rfind('.') {
        Some(index) => name[index..].to_lowercase(),
        None => String::new(),
    }
}

fn doc_upload_type(ext: &str) -> Option<&'static str> {
    match ext {
        ".pdf" => Some("pdf"),
        ".doc" | ".docx" => Some("doc"),
        ".xls" | ".xlsx" => Some("xls"),
        ".ppt" | ".pptx" => Some("ppt"),
        _ => None,
    }
}

fn media_decision(facts: &MediaFacts) -> MediaVerdict {
    fn result(upload_type: &str, msg_type: &str, eligible: bool, reason: &str) -> MediaVerdict {
        MediaVerdict {
            upload_type: upload_type.to_string(),
            msg_type: msg_type.to_string(),
            eligible,
            reason: reason.to_string(),
        }
    }
    if !facts.connected {
        return result("", "", false, "not_connected");
    }
    if !facts.exists {
        return result("", "", false, "missing_file");
    }
    let ext = file_extension(&facts.file_path);
    let requested = facts.requested_message_type.as_str();
    if IMAGE_EXTENSIONS.contains(&ext.as_str()) && requested == "photo" {
        return result(IMAGE_UPLOAD_TYPE, "image", true, "image");
    }
    if OPUS_UPLOAD_EXTENSIONS.contains(&ext.as_str()) && requested == "audio" {
        return if facts.is_voice {
            result("opus", "audio", true, "voice_intent")
        } else {
            result(FILE_UPLOAD_TYPE, "file", true, "audio_downgrade")
        };
    }
    if requested == "audio" && !facts.transcode_available {
        return result(FILE_UPLOAD_TYPE, "file", true, "audio_no_transcode");
    }
    if MEDIA_UPLOAD_EXTENSIONS.contains(&ext.as_str()) {
        return result("mp4", "media", true, "media_extension");
    }
    if let Some(upload_type) = doc_upload_type(&ext) {
        return result(upload_type, "file", true, "doc_extension");
    }
    result(FILE_UPLOAD_TYPE, "file", true, "file_default")
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    let card_duplicate = !facts.card_token.is_empty() && facts.card_token_seen;
    if facts.message_id.is_empty() {
        let mut retained = facts.order.clone();
        retained.sort();
        return DedupVerdict {
            key: String::new(),
            duplicate: false,
            reason: "missing_id".to_string(),
            evicted: Vec::new(),
            retained,
            card_duplicate,
        };
    }
    let duplicate = match facts.seen_at_ms {
        Some(seen) => facts.ttl_ms <= 0 || facts.now_ms - seen < facts.ttl_ms,
        None => false,
    };
    let reason = if duplicate {
        "seen_in_ttl"
    } else if facts.seen_at_ms.is_some() {
        "expired"
    } else {
        "new"
    }
    .to_string();
    let mut order: Vec<String> = facts
        .order
        .iter()
        .filter(|entry| *entry != &facts.message_id)
        .cloned()
        .collect();
    order.push(facts.message_id.clone());
    let mut evicted: Vec<String> = Vec::new();
    let cap = facts.cache_size.max(0) as usize;
    while order.len() > cap {
        evicted.push(order.remove(0));
    }
    DedupVerdict {
        key: facts.message_id.clone(),
        duplicate,
        reason,
        evicted,
        retained: order,
        card_duplicate,
    }
}

fn profile_decision(facts: &ProfileFacts) -> ProfileVerdict {
    fn refuse(
        reason: &str,
        chat_type: &str,
        delivery_profile: &str,
        effective_mention: bool,
    ) -> ProfileVerdict {
        ProfileVerdict {
            admitted: false,
            reason: reason.to_string(),
            chat_type: chat_type.to_string(),
            delivery_profile: delivery_profile.to_string(),
            effective_require_mention: effective_mention,
        }
    }

    let chat_type = if facts.chat_known && !facts.is_group {
        "p2p"
    } else {
        "group"
    }
    .to_string();
    let require_mention = facts.is_group
        && (if facts.has_chat_rule {
            facts.chat_require_mention
        } else {
            facts.require_mention
        });
    let delivery_profile = if !facts.delivery_profile_override.is_empty() {
        facts.delivery_profile_override.clone()
    } else if !facts.transport_profile.is_empty() {
        facts.transport_profile.clone()
    } else if contains(&facts.served_profiles, &facts.bot_owner_profile) {
        facts.bot_owner_profile.clone()
    } else {
        String::new()
    };
    let wrong_bot = !delivery_profile.is_empty()
        && !facts.transport_profile.is_empty()
        && delivery_profile != facts.transport_profile;
    let mk = |reason: &str| refuse(reason, &chat_type, &delivery_profile, require_mention);

    if facts.is_secondary && facts.multiplex_active && !facts.profile_bound {
        return mk("unbound_secondary");
    }
    if !facts.chat_known {
        return mk("unknown_chat");
    }
    if !facts.route_profile.is_empty() && !contains(&facts.served_profiles, &facts.route_profile) {
        return mk("unserved_profile");
    }
    if facts.sender_ids.is_empty() {
        return mk("missing_sender");
    }
    if intersects(&facts.sender_ids, &facts.bot_ids) {
        return mk("self_echo");
    }
    if facts.is_bot {
        if facts.allow_bots != "mentions" && facts.allow_bots != "all" {
            return mk("bots_disabled");
        }
        if facts.allow_bots == "mentions" && !require_mention && !facts.mentioned_bot {
            return mk("bot_not_mentioned");
        }
    }
    if facts.is_group {
        if !intersects(&facts.sender_ids, &facts.admins) {
            let policy = facts.group_policy.as_str();
            if policy == "disabled" || policy == "admin_only" {
                return mk("group_policy_rejected");
            }
            if policy != "open" && !facts.is_bot {
                if policy == "allowlist" && !intersects(&facts.sender_ids, &facts.allowed_users) {
                    return mk("group_policy_rejected");
                }
                if policy == "blacklist" && intersects(&facts.sender_ids, &facts.blacklist) {
                    return mk("group_policy_rejected");
                }
                if policy != "allowlist"
                    && policy != "blacklist"
                    && !intersects(&facts.sender_ids, &facts.allowed_users)
                {
                    return mk("group_policy_rejected");
                }
            }
        }
        if require_mention && !facts.mentioned_bot {
            return mk("group_policy_rejected");
        }
    } else if !facts.allow_all_dm
        && !facts.allowed_users.is_empty()
        && !intersects(&facts.sender_ids, &facts.allowed_users)
    {
        return mk("dm_policy_rejected");
    }
    if !facts.delivery_adapter_present {
        return mk("no_delivery_adapter");
    }
    if wrong_bot {
        return mk("wrong_bot");
    }
    ProfileVerdict {
        admitted: true,
        reason: "admitted".to_string(),
        chat_type,
        delivery_profile,
        effective_require_mention: require_mention,
    }
}

// --------------------------------------------------------------------------- //
// Entry point
// --------------------------------------------------------------------------- //

pub fn decide(facts: &FeishuFacts) -> FeishuVerdict {
    let routing = routing_decision(&facts.event);
    let mentions = mentions_decision(&facts.message);
    let shape = shape_decision(&facts.outbound);
    let doc_gate = doc_gate_decision(&facts.doc_gate);
    let reply = reply_decision(&facts.reply);
    let media = media_decision(&facts.media);
    let dedup = dedup_decision(&facts.dedup);
    let profile = profile_decision(&facts.profile);

    let (decision, reason) = if routing.kind == "ignore" {
        ("ignore", "ignored_event")
    } else if !routing.drop_reason.is_empty() {
        ("refuse", routing.drop_reason.as_str())
    } else if !profile.admitted {
        ("refuse", profile.reason.as_str())
    } else if routing.kind == "message" && mentions.dropped {
        ("refuse", "empty_message")
    } else if routing.kind == "drive_comment" && !doc_gate.allowed {
        ("refuse", "doc_gate:")
    } else if matches!(
        routing.kind.as_str(),
        "message" | "reaction" | "card_action" | "drive_comment" | "meeting_invite" | "chat_member"
    ) {
        ("accept", "accepted")
    } else {
        ("refuse", "unknown_event")
    };
    let reason = if reason == "doc_gate:" {
        format!("doc_gate:{}", doc_gate.reason)
    } else {
        reason.to_string()
    };
    let no_wrong_bot_delivery = !(!profile.delivery_profile.is_empty()
        && !facts.profile.transport_profile.is_empty()
        && profile.delivery_profile != facts.profile.transport_profile);

    FeishuVerdict {
        routing,
        mentions,
        shape,
        doc_gate,
        reply,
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

    fn base() -> FeishuFacts {
        FeishuFacts::from_value(&json!({
            "event": {
                "kind": "message", "operator_type": "", "has_message": true,
                "has_sender": true, "sender_id_present": true, "message_id": "om1",
                "chat_id": "oc1", "emoji": "", "token": "", "card_token": "",
                "card_token_seen": false, "card_tag": "button", "card_value_json": "",
                "approval_route": false, "operator_open_id": "", "loop_ready": true,
                "chat_known": true, "chat_mode": "group", "dedup_seen": false,
                "bot_app_id": "", "reacted_sender_id": ""
            },
            "message": {
                "raw_type": "text", "raw_text": "hello", "mentions": [],
                "bot": {"open_id": "", "user_id": "", "name": ""},
                "inbound_type": "text", "media_urls": []
            },
            "outbound": {
                "content": "plain", "prefer_post": false, "markdown_hint": false,
                "card_kind": "", "card_template": "", "has_actions": false
            },
            "doc_gate": {
                "comment_event": false, "self_author": false, "addressed_to_self": true,
                "notice_allowed": true, "required_fields_present": true, "scope_bound": true,
                "secondary_unbound": false, "rule_enabled": true, "policy": "pairing",
                "allow_from": [], "pairing_approved": [], "user_open_id": "",
                "file_type": "docx", "file_token": "", "exact_keys": [],
                "wildcard_present": false, "wiki_token": "", "wiki_keys_present": false,
                "sdk_available": true, "client_bound": true,
                "comment_tools": ["feishu_doc", "feishu_drive"]
            },
            "reply": {
                "thread_id": "", "parent_id": "", "upper_message_id": "", "root_id": "",
                "message_id": "om1", "metadata_thread_id": "", "metadata_reply_to": "",
                "reply_to_override": "", "chat_id": "oc1", "internal": false,
                "reply_error_code": 0
            },
            "media": {
                "file_path": "report.pdf", "requested_message_type": "document",
                "is_voice": false, "connected": true, "exists": true,
                "transcode_available": true
            },
            "dedup": {
                "message_id": "om1", "seen_at_ms": null, "now_ms": 1000,
                "ttl_ms": DEFAULT_DEDUP_TTL_MS, "cache_size": DEFAULT_DEDUP_CACHE_SIZE,
                "order": [], "card_token": "", "card_token_seen": false
            },
            "profile": {
                "chat_id": "oc1", "chat_known": true, "profile_bound": true,
                "is_secondary": false, "multiplex_active": false,
                "transport_profile": "default", "runtime_profile": "default",
                "route_profile": "", "served_profiles": ["default"],
                "bot_owner_profile": "default", "delivery_profile_override": "",
                "delivery_adapter_present": true, "allow_all_dm": false,
                "group_policy": "allowlist", "allowed_users": [], "admins": [],
                "blacklist": [], "sender_ids": ["ou_user"], "bot_ids": [],
                "is_bot": false, "allow_bots": "none", "require_mention": true,
                "has_chat_rule": false, "chat_require_mention": false,
                "is_group": false, "mentioned_bot": true
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(verdict.decision, "accept");
        assert_eq!(verdict.mentions.text, "hello");
        assert_eq!(verdict.shape.msg_type, "text");
        assert_eq!(verdict.reply.api, "create");
        assert_eq!(verdict.media.upload_type, "pdf");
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
    fn native_thread_id_alone_opens_a_topic() {
        let mut facts = base();
        facts.reply.thread_id = "om_thread".to_string();
        facts.reply.root_id = "om_root".to_string();
        facts.reply.parent_id = "om_parent".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.reply.session_thread_id, "om_thread");
        assert_eq!(verdict.reply.reply_anchor, "om_parent");
        assert!(verdict.reply.reply_in_thread);
    }
}
