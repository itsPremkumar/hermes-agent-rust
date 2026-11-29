// Pure decision core for the LINE platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_line_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/line/adapter.py — webhook body cap and base64 HMAC-SHA256 signature
//     gate, event dispatch (message / postback / follow / unfollow / join / leave; beacon and
//     memberJoined / memberLeft are ignored), three-list user/group/room allowlist, source
//     identity, synthetic text for sticker / location / media / unsupported messages,
//     webhookEventId dedupe, reply-token stash, postback cache, reply-then-push outbound and
//     media caps.
//   * plugins/platforms/line/plugin.yaml — credential and allowlist env keys.
//   * gateway/platforms/webhook.py + shared_ingress.py + base.py + helpers.py + _shared.py —
//     shared listener, reply-anchor rule (LINE has no branch), bounded deduper and the one
//     scoped-secret / constant-time compare implementation (LINE owns its own signature check).
//   * gateway/AGENTS.md + plugins/AGENTS.md — one identity per event, token locks, multiplex
//     fail-closed scoped reads, intake-vs-delivery bot and no-wrong-bot delivery.
//
// The field-name mirror `crate::gateway_adapters::ADAPTERS` is read for alignment; LINE is a
// plugin adapter and has no entry there, so this module deliberately does not duplicate it.
//
// Purity / reuse contract:
//   No aiohttp SDK, network, filesystem, clock, env, config read, token, secret or process-global
//   state. Every input is an injected fact in `LineFacts`; every output is a serializable
//   verdict. The HMAC is never computed here — `signature_valid` is an injected boolean fact and
//   only booleans, statuses, ids and reasons are emitted. Live wiring (the webhook server,
//   signature verification, scoped secret reads, token lock, reply tokens, postback cache, media
//   serving and delivery) stays in the embedding host.
//
// Fail-closed rules enforced here:
//   an oversized body, a missing/invalid signature or bad JSON, a duplicate or self-echo event,
//   an unknown chat, an unbound secondary profile, an unscoped multiplex scope, an unserved route,
//   a denied three-list allowlist, a wrong-bot delivery, an ineligible attachment and a missing
//   delivery adapter all refuse. No token or secret is ever emitted.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator (see its `defaults` block).
pub const SCHEMA: &str = "hermes-gateway-line-v1";
pub const BODY_CAP: i64 = 1_048_576;
pub const BUBBLE_CHARS: i64 = 5000;
pub const SAFE_CHARS: i64 = 4500;
pub const MAX_MESSAGES: i64 = 5;
pub const REPLY_TOKEN_TTL_S: i64 = 50;
pub const IMAGE_CAP: i64 = 10 * 1024 * 1024;
pub const AV_CAP: i64 = 200 * 1024 * 1024;
pub const MEDIA_TOKEN_TTL_S: i64 = 1800;
pub const DEDUP_CAP: i64 = 1000;
pub const SLOW_THRESHOLD_S: f64 = 45.0;
pub const WEBHOOK_PORT: i64 = 8646;
pub const LIFECYCLE_EVENTS: &[&str] = &["follow", "unfollow", "join", "leave"];
pub const IGNORED_EVENTS: &[&str] = &["beacon", "memberJoined", "memberLeft"];
pub const INBOUND_MEDIA_EXT: &[(&str, &str)] = &[
    ("image", ".jpg"),
    ("audio", ".m4a"),
    ("video", ".mp4"),
    ("file", ".bin"),
];
pub const MESSAGE_TYPES: &[(&str, &str)] = &[
    ("text", "TEXT"),
    ("image", "PHOTO"),
    ("video", "VIDEO"),
    ("audio", "VOICE"),
    ("file", "DOCUMENT"),
    ("location", "LOCATION"),
    ("sticker", "STICKER"),
];
pub const REFUSAL_REASONS: &[&str] = &[
    "payload_too_large",
    "invalid_signature",
    "bad_json",
    "duplicate",
    "self_echo",
    "missing_source",
    "unknown_chat",
    "missing_credentials",
    "unbound_secondary",
    "unscoped_profile",
    "unserved_profile",
    "missing_sender",
    "authz_denied",
    "no_delivery_adapter",
    "wrong_bot",
    "media_ineligible",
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

fn string_set(v: &Value, key: &str) -> BTreeSet<String> {
    strings(v, key).into_iter().collect()
}

fn lookup<'a>(table: &'a [(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    table
        .iter()
        .find(|entry| entry.0 == key)
        .map(|entry| entry.1)
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignatureFacts {
    pub body_bytes: i64,
    pub body_cap: i64,
    pub signature_present: bool,
    pub secret_present: bool,
    pub signature_valid: bool,
    pub json_valid: bool,
}

impl SignatureFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            body_bytes: integer(raw, "body_bytes"),
            body_cap: integer(raw, "body_cap"),
            signature_present: boolean(raw, "signature_present"),
            secret_present: boolean(raw, "secret_present"),
            signature_valid: boolean(raw, "signature_valid"),
            json_valid: boolean(raw, "json_valid"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub dedup_seen: bool,
    pub self_message: bool,
    pub bot_user_id_present: bool,
    pub source_type: String,
    pub source_id_present: bool,
    pub reply_token_present: bool,
    pub message_type: String,
    pub message_id_present: bool,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            dedup_seen: boolean(raw, "dedup_seen"),
            self_message: boolean(raw, "self_message"),
            bot_user_id_present: boolean(raw, "bot_user_id_present"),
            source_type: string(raw, "source_type"),
            source_id_present: boolean(raw, "source_id_present"),
            reply_token_present: boolean(raw, "reply_token_present"),
            message_type: string(raw, "message_type"),
            message_id_present: boolean(raw, "message_id_present"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityFacts {
    pub source_type: String,
    pub source_user_id: String,
    pub group_id: String,
    pub room_id: String,
    pub reply_token_present: bool,
}

impl IdentityFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            source_type: string(raw, "source_type"),
            source_user_id: string(raw, "source_user_id"),
            group_id: string(raw, "group_id"),
            room_id: string(raw, "room_id"),
            reply_token_present: boolean(raw, "reply_token_present"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthFacts {
    pub credentials_present: bool,
    pub allow_all: bool,
    pub allowed_users: BTreeSet<String>,
    pub allowed_groups: BTreeSet<String>,
    pub allowed_rooms: BTreeSet<String>,
    pub source_type: String,
    pub resolved_chat_id: String,
    pub chat_type: String,
    pub source_id_present: bool,
    pub multiplex_active: bool,
    pub scope_bound: bool,
    pub profile_bound: bool,
    pub is_secondary: bool,
    pub transport_profile: String,
    pub route_profile: String,
    pub served_profiles: BTreeSet<String>,
    pub delivery_profile: String,
    pub delivery_adapter_present: bool,
    pub chat_known: bool,
}

impl AuthFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            credentials_present: boolean(raw, "credentials_present"),
            allow_all: boolean(raw, "allow_all"),
            allowed_users: string_set(raw, "allowed_users"),
            allowed_groups: string_set(raw, "allowed_groups"),
            allowed_rooms: string_set(raw, "allowed_rooms"),
            source_type: string(raw, "source_type"),
            resolved_chat_id: string(raw, "resolved_chat_id"),
            chat_type: string(raw, "chat_type"),
            source_id_present: boolean(raw, "source_id_present"),
            multiplex_active: boolean(raw, "multiplex_active"),
            scope_bound: boolean(raw, "scope_bound"),
            profile_bound: boolean(raw, "profile_bound"),
            is_secondary: boolean(raw, "is_secondary"),
            transport_profile: string(raw, "transport_profile"),
            route_profile: string(raw, "route_profile"),
            served_profiles: string_set(raw, "served_profiles"),
            delivery_profile: string(raw, "delivery_profile"),
            delivery_adapter_present: boolean(raw, "delivery_adapter_present"),
            chat_known: boolean(raw, "chat_known"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageFacts {
    pub msg_type: String,
    pub raw_text: String,
    pub sticker_keywords: Vec<String>,
    pub location_title: String,
    pub location_address: String,
    pub message_id_present: bool,
    pub client_present: bool,
}

impl MessageFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            msg_type: string(raw, "msg_type"),
            raw_text: string(raw, "raw_text"),
            sticker_keywords: strings(raw, "sticker_keywords"),
            location_title: string(raw, "location_title"),
            location_address: string(raw, "location_address"),
            message_id_present: boolean(raw, "message_id_present"),
            client_present: boolean(raw, "client_present"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupFacts {
    pub key: String,
    pub seen: bool,
    pub order: Vec<String>,
    pub cap: i64,
    pub accepted: bool,
}

impl DedupFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            key: string(raw, "key"),
            seen: boolean(raw, "seen"),
            order: strings(raw, "order"),
            cap: integer(raw, "cap"),
            accepted: boolean(raw, "accepted"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundFacts {
    pub target_ref: String,
    pub reply_token_present: bool,
    pub reply_token_unexpired: bool,
    pub force_push: bool,
    pub content: String,
    pub pending_state: String,
    pub is_interim: bool,
    pub media_kind: String,
    pub media_bytes: i64,
    pub media_file_exists: bool,
    pub image_cap: i64,
    pub av_cap: i64,
    pub public_url_present: bool,
    pub public_url_https: bool,
    pub wildcard_bind: bool,
    pub safe_chars: i64,
    pub max_messages: i64,
}

impl OutboundFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            target_ref: string(raw, "target_ref"),
            reply_token_present: boolean(raw, "reply_token_present"),
            reply_token_unexpired: boolean(raw, "reply_token_unexpired"),
            force_push: boolean(raw, "force_push"),
            content: string(raw, "content"),
            pending_state: string(raw, "pending_state"),
            is_interim: boolean(raw, "is_interim"),
            media_kind: string(raw, "media_kind"),
            media_bytes: integer(raw, "media_bytes"),
            media_file_exists: boolean(raw, "media_file_exists"),
            image_cap: integer(raw, "image_cap"),
            av_cap: integer(raw, "av_cap"),
            public_url_present: boolean(raw, "public_url_present"),
            public_url_https: boolean(raw, "public_url_https"),
            wildcard_bind: boolean(raw, "wildcard_bind"),
            safe_chars: integer(raw, "safe_chars"),
            max_messages: integer(raw, "max_messages"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostbackFacts {
    pub action: String,
    pub request_id: String,
    pub entry_present: bool,
    pub entry_chat_id: String,
    pub entry_state: String,
    pub reply_token_present: bool,
    pub target_chat_id: String,
    pub pending_button_matches: bool,
    pub client_present: bool,
    pub reply_send_ok: bool,
}

impl PostbackFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            action: string(raw, "action"),
            request_id: string(raw, "request_id"),
            entry_present: boolean(raw, "entry_present"),
            entry_chat_id: string(raw, "entry_chat_id"),
            entry_state: string(raw, "entry_state"),
            reply_token_present: boolean(raw, "reply_token_present"),
            target_chat_id: string(raw, "target_chat_id"),
            pending_button_matches: boolean(raw, "pending_button_matches"),
            client_present: boolean(raw, "client_present"),
            reply_send_ok: boolean(raw, "reply_send_ok"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineFacts {
    pub signature: SignatureFacts,
    pub event: EventFacts,
    pub identity: IdentityFacts,
    pub auth: AuthFacts,
    pub message: MessageFacts,
    pub dedup: DedupFacts,
    pub outbound: OutboundFacts,
    pub postback: PostbackFacts,
}

impl LineFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            signature: SignatureFacts::from_value(raw.get("signature").unwrap_or(&Value::Null)),
            event: EventFacts::from_value(raw.get("event").unwrap_or(&Value::Null)),
            identity: IdentityFacts::from_value(raw.get("identity").unwrap_or(&Value::Null)),
            auth: AuthFacts::from_value(raw.get("auth").unwrap_or(&Value::Null)),
            message: MessageFacts::from_value(raw.get("message").unwrap_or(&Value::Null)),
            dedup: DedupFacts::from_value(raw.get("dedup").unwrap_or(&Value::Null)),
            outbound: OutboundFacts::from_value(raw.get("outbound").unwrap_or(&Value::Null)),
            postback: PostbackFacts::from_value(raw.get("postback").unwrap_or(&Value::Null)),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts — typed, serializable, deterministic
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignatureVerdict {
    pub verified: bool,
    pub status: i64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutingVerdict {
    pub kind: String,
    pub action: String,
    pub drop_reason: String,
    pub event_class: String,
    pub message_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityVerdict {
    pub chat_id: String,
    pub chat_type: String,
    pub user_id: String,
    pub identity_kind: String,
    pub chat_type_from_prefix: String,
    pub reply_token_stashable: bool,
    pub loading_eligible: bool,
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthVerdict {
    pub admitted: bool,
    pub reason: String,
    pub grant: String,
    pub chat_type: String,
    pub delivery_profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageVerdict {
    pub text: String,
    pub message_type: String,
    pub media_kind: String,
    pub media_reason: String,
    pub media_eligible: bool,
    pub synthetic: bool,
    pub is_command: bool,
    pub command_name: String,
    pub mentions_stripped: bool,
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
    pub target: String,
    pub target_kind: String,
    pub route: String,
    pub reply_token_used: bool,
    pub chunk_count: i64,
    pub media_eligible: bool,
    pub media_reason: String,
    pub send_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostbackVerdict {
    pub action_kind: String,
    pub request_id: String,
    pub delivery: String,
    pub notice: String,
    pub entry_settled: bool,
    pub pending_mapping_cleared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineVerdict {
    pub signature: SignatureVerdict,
    pub routing: RoutingVerdict,
    pub identity: IdentityVerdict,
    pub auth: AuthVerdict,
    pub message: MessageVerdict,
    pub dedup: DedupVerdict,
    pub outbound: OutboundVerdict,
    pub postback: PostbackVerdict,
    pub decision: String,
    pub reason: String,
    pub no_wrong_bot_delivery: bool,
    pub prompt_cache_stable: bool,
}

// --------------------------------------------------------------------------- //
// Pure transformations
// --------------------------------------------------------------------------- //

// adapter.py::_handle_webhook — body cap, then HMAC gate, then JSON parse.
fn signature_decision(facts: &SignatureFacts) -> SignatureVerdict {
    let (status, reason) = if facts.body_bytes > facts.body_cap {
        (413, "payload_too_large")
    } else if !(facts.signature_present && facts.secret_present && facts.signature_valid) {
        (401, "invalid_signature")
    } else if !facts.json_valid {
        (400, "bad_json")
    } else {
        (200, "ok")
    };
    SignatureVerdict {
        verified: status == 200,
        status,
        reason: reason.to_string(),
    }
}

// adapter.py::_dispatch_event — dedupe, self-echo, then the event-type table.
fn routing_decision(facts: &EventFacts) -> RoutingVerdict {
    let mut verdict = RoutingVerdict {
        kind: "refuse".to_string(),
        action: String::new(),
        drop_reason: String::new(),
        event_class: String::new(),
        message_type: String::new(),
    };
    if facts.dedup_seen {
        verdict.drop_reason = "duplicate".to_string();
    } else if facts.self_message && facts.bot_user_id_present {
        verdict.drop_reason = "self_echo".to_string();
        return verdict;
    }
    match facts.kind.as_str() {
        "message" => {
            verdict.kind = "message".to_string();
            verdict.action = "message".to_string();
            verdict.event_class = "message".to_string();
            verdict.message_type = lookup(MESSAGE_TYPES, &facts.message_type)
                .unwrap_or("TEXT")
                .to_string();
            if !facts.source_id_present {
                verdict.drop_reason = "missing_source".to_string();
            }
        }
        "postback" => {
            verdict.kind = "postback".to_string();
            verdict.action = "postback".to_string();
            verdict.event_class = "postback".to_string();
            verdict.message_type = "command".to_string();
        }
        kind if LIFECYCLE_EVENTS.contains(&kind) => {
            verdict.kind = "lifecycle".to_string();
            verdict.action = kind.to_string();
            verdict.event_class = "lifecycle".to_string();
        }
        kind if IGNORED_EVENTS.contains(&kind) => {
            verdict.kind = "ignore".to_string();
            verdict.action = kind.to_string();
            verdict.event_class = "ignored".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
        kind => {
            verdict.kind = "ignore".to_string();
            verdict.action = kind.to_string();
            verdict.event_class = "ignored".to_string();
            verdict.drop_reason = "unknown_event".to_string();
        }
    }
    verdict
}

// adapter.py::_resolve_chat + handle_message's `user_id = source.userId or chat_id` +
// get_chat_info's prefix inference + the reply-token stash / DM-only loading indicator.
fn identity_decision(facts: &IdentityFacts) -> IdentityVerdict {
    let (chat_id, chat_type, identity_kind) = match facts.source_type.as_str() {
        "group" => (facts.group_id.clone(), "group", "group"),
        "room" => (facts.room_id.clone(), "room", "room"),
        "user" => (facts.source_user_id.clone(), "dm", "user"),
        _ => (String::new(), "dm", "fallback"),
    };
    let user_id = if facts.source_user_id.is_empty() {
        chat_id.clone()
    } else {
        facts.source_user_id.clone()
    };
    let chat_type_from_prefix = match chat_id.chars().next() {
        Some('U') => "dm",
        Some('C') => "group",
        Some('R') => "channel",
        _ => "dm",
    };
    IdentityVerdict {
        reply_token_stashable: !chat_id.is_empty() && facts.reply_token_present,
        loading_eligible: chat_type == "dm" && chat_id.starts_with('U'),
        chat_id,
        chat_type: chat_type.to_string(),
        user_id,
        identity_kind: identity_kind.to_string(),
        chat_type_from_prefix: chat_type_from_prefix.to_string(),
        thread_id: String::new(),
    }
}

// adapter.py::_allowed_for_source + connect's credential/lock guards + the gateway's fail-closed
// multiplex chain and no-wrong-bot delivery rule.
fn auth_decision(facts: &AuthFacts) -> AuthVerdict {
    fn refuse(facts: &AuthFacts, reason: &str) -> AuthVerdict {
        AuthVerdict {
            admitted: false,
            reason: reason.to_string(),
            grant: String::new(),
            chat_type: facts.chat_type.clone(),
            delivery_profile: facts.delivery_profile.clone(),
        }
    }

    if !facts.credentials_present {
        return refuse(facts, "missing_credentials");
    }
    if facts.is_secondary && facts.multiplex_active && !facts.profile_bound {
        return refuse(facts, "unbound_secondary");
    }
    if facts.multiplex_active && !facts.scope_bound {
        return refuse(facts, "unscoped_profile");
    }
    if !facts.chat_known {
        return refuse(facts, "unknown_chat");
    }
    if !facts.route_profile.is_empty()
        && !facts.served_profiles.contains(facts.route_profile.as_str())
    {
        return refuse(facts, "unserved_profile");
    }
    if !facts.source_id_present || facts.resolved_chat_id.is_empty() {
        return refuse(facts, "missing_sender");
    }

    let chat_type = if matches!(facts.chat_type.as_str(), "dm" | "group" | "room") {
        facts.chat_type.as_str()
    } else {
        "dm"
    };
    let sid = facts.resolved_chat_id.as_str();
    let member = match chat_type {
        "group" => facts.allowed_groups.contains(sid),
        "room" => facts.allowed_rooms.contains(sid),
        _ => facts.allowed_users.contains(sid),
    };
    let grant = if facts.allow_all {
        "allow_all"
    } else if member {
        match chat_type {
            "group" => "group_allowlist",
            "room" => "room_allowlist",
            _ => "user_allowlist",
        }
    } else {
        return refuse(facts, "authz_denied");
    };
    if !facts.delivery_adapter_present {
        return refuse(facts, "no_delivery_adapter");
    }
    let wrong_bot = !facts.delivery_profile.is_empty()
        && !facts.transport_profile.is_empty()
        && facts.delivery_profile != facts.transport_profile;
    if wrong_bot {
        return refuse(facts, "wrong_bot");
    }
    let delivery = if facts.delivery_profile.is_empty() {
        facts.transport_profile.clone()
    } else {
        facts.delivery_profile.clone()
    };
    AuthVerdict {
        admitted: true,
        reason: "accepted".to_string(),
        grant: grant.to_string(),
        chat_type: chat_type.to_string(),
        delivery_profile: delivery,
    }
}

// adapter.py::_handle_message_event text synthesis and MessageType mapping. LINE has no
// @mention stripping: text is passed verbatim, all other kinds get a bracketed synthetic text.
fn message_decision(facts: &MessageFacts) -> MessageVerdict {
    let msg_type = facts.msg_type.as_str();
    let text = if msg_type == "text" {
        facts.raw_text.clone()
    } else if lookup(INBOUND_MEDIA_EXT, msg_type).is_some() {
        format!("[{msg_type}]")
    } else if msg_type == "sticker" {
        if facts.sticker_keywords.is_empty() {
            "[sticker]".to_string()
        } else {
            format!("[sticker: {}]", facts.sticker_keywords.join(", "))
        }
    } else if msg_type == "location" {
        format!(
            "[location: {} {}]",
            facts.location_title, facts.location_address
        )
    } else {
        format!("[unsupported message type: {msg_type}]")
    };
    let media_kind = lookup(INBOUND_MEDIA_EXT, msg_type)
        .unwrap_or("")
        .to_string();
    let media_reason = if media_kind.is_empty() {
        "none"
    } else if !facts.message_id_present {
        "missing_id"
    } else if !facts.client_present {
        "no_client"
    } else {
        "eligible"
    };
    let is_command = text.starts_with('/');
    let mut command_name = String::new();
    if is_command {
        let rest = &text[1..];
        if let Some(token) = rest.split_whitespace().next() {
            command_name = token.split('@').next().unwrap_or(token).to_lowercase();
        }
    }
    MessageVerdict {
        media_eligible: media_reason == "eligible",
        synthetic: msg_type != "text",
        mentions_stripped: false,
        text,
        message_type: lookup(MESSAGE_TYPES, msg_type)
            .unwrap_or("TEXT")
            .to_string(),
        media_kind,
        media_reason: media_reason.to_string(),
        is_command,
        command_name,
    }
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    let duplicate = facts.seen;
    let reason = if facts.key.is_empty() {
        "missing_id"
    } else if duplicate {
        "seen"
    } else {
        "new"
    };
    let receipt = facts.accepted && !duplicate && !facts.key.is_empty();
    let mut order = facts.order.clone();
    if receipt && !order.contains(&facts.key) {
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
        reason: reason.to_string(),
        receipt,
        retained: order,
        evicted,
    }
}

// split_for_line's rfind on the first `limit` chars; returns a relative index or -1.
fn rfind_chars(haystack: &[char], needle: &[char]) -> i64 {
    if needle.is_empty() {
        return haystack.len() as i64;
    }
    if needle.len() > haystack.len() {
        return -1;
    }
    let mut index = haystack.len() - needle.len();
    loop {
        if &haystack[index..index + needle.len()] == needle {
            return index as i64;
        }
        if index == 0 {
            return -1;
        }
        index -= 1;
    }
}

// adapter.py::split_for_line — count the bubbles the chunker would emit.
fn split_count(text: &str, max_chars: i64, max_messages: i64) -> i64 {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    if chars.len() as i64 <= max_chars {
        return 1;
    }
    let limit = max_chars.max(1) as usize;
    let half = (limit as f64 * 0.5) as i64;
    let paragraph: Vec<char> = "\n\n".chars().collect();
    let line: Vec<char> = "\n".chars().collect();
    let space: Vec<char> = " ".chars().collect();
    let mut chunks = 0i64;
    let mut start = 0usize;
    while start < chars.len() && (chars.len() - start) > limit && chunks < max_messages {
        let window = &chars[start..(start + limit).min(chars.len())];
        let candidates: [i64; 3] = [
            rfind_chars(window, &paragraph),
            rfind_chars(window, &line),
            rfind_chars(window, &space),
        ];
        let chosen = candidates
            .iter()
            .copied()
            .find(|candidate| *candidate >= half)
            .unwrap_or(candidates[2]);
        let cut = if chosen <= 0 { limit } else { chosen as usize };
        start += cut;
        while start < chars.len() && chars[start].is_whitespace() {
            start += 1;
        }
        chunks += 1;
    }
    if start < chars.len() && chunks < max_messages {
        chunks += 1;
    }
    chunks
}

// adapter.py::_consume_reply_token / _send_messages / _check_media_file. LINE has no threads:
// the reply token (single-use, 50s TTL) is the reply identity; push is the metered fallback.
fn outbound_decision(facts: &OutboundFacts) -> OutboundVerdict {
    let target = facts.target_ref.trim().to_string();
    let target_kind = match target.chars().next() {
        Some('U') => "dm",
        Some('C') => "group",
        Some('R') => "room",
        _ => "dm",
    };
    let route = if target.is_empty() {
        "none"
    } else if facts.pending_state == "pending" && !facts.is_interim {
        "cache"
    } else if facts.reply_token_present && facts.reply_token_unexpired && !facts.force_push {
        "reply"
    } else {
        "push"
    };
    let chunk_count = if route == "cache" {
        0
    } else {
        split_count(&facts.content, facts.safe_chars, facts.max_messages)
    };

    let media_kind = facts.media_kind.as_str();
    let (media_eligible, media_reason) = if media_kind.is_empty() {
        (true, "none")
    } else if !facts.media_file_exists {
        (false, "missing_file")
    } else {
        let cap = if media_kind == "image" {
            facts.image_cap
        } else {
            facts.av_cap
        };
        if facts.media_bytes > cap {
            (false, "oversized")
        } else if !facts.public_url_present && facts.wildcard_bind {
            (false, "no_public_url")
        } else if facts.public_url_present && !facts.public_url_https {
            (false, "not_https")
        } else {
            (true, "eligible")
        }
    };
    OutboundVerdict {
        reply_token_used: route == "reply",
        target,
        target_kind: target_kind.to_string(),
        route: route.to_string(),
        chunk_count,
        media_eligible,
        media_reason: media_reason.to_string(),
        send_kind: (if media_eligible { media_kind } else { "text" }).to_string(),
    }
}

// adapter.py::_handle_postback_event — request id is a routing handle, not a capability; a
// different chat gets the same expired notice as an unknown id (SECURITY.md §2.6).
fn postback_decision(facts: &PostbackFacts) -> PostbackVerdict {
    let make = |action_kind: &str, delivery: &str, notice: &str, settled: bool, cleared: bool| {
        PostbackVerdict {
            action_kind: action_kind.to_string(),
            request_id: facts.request_id.clone(),
            delivery: delivery.to_string(),
            notice: notice.to_string(),
            entry_settled: settled,
            pending_mapping_cleared: cleared,
        }
    };
    if !facts.client_present || !facts.reply_token_present {
        return make("no_token", "none", "", false, false);
    }
    let usable = facts.entry_present
        && facts.action == "show_response"
        && !facts.request_id.is_empty()
        && facts.entry_chat_id == facts.target_chat_id;
    if !usable {
        let delivery = if facts.reply_send_ok { "reply" } else { "none" };
        return make(
            "expired",
            delivery,
            "expired",
            false,
            facts.pending_button_matches,
        );
    }
    match facts.entry_state.as_str() {
        "ready" | "error" => {
            let error = facts.entry_state == "error";
            let (delivery, settled) = if facts.reply_send_ok {
                ("reply", true)
            } else if !error {
                ("push", true)
            } else {
                ("none", false)
            };
            make(
                "deliver",
                delivery,
                if error { "error" } else { "" },
                settled,
                settled,
            )
        }
        state => {
            let notice = if state == "delivered" {
                "delivered"
            } else {
                "pending"
            };
            make(
                "notice",
                if facts.reply_send_ok { "reply" } else { "none" },
                notice,
                false,
                false,
            )
        }
    }
}

// --------------------------------------------------------------------------- //
// Entry point
// --------------------------------------------------------------------------- //

pub fn decide(facts: &LineFacts) -> LineVerdict {
    let signature = signature_decision(&facts.signature);
    let routing = routing_decision(&facts.event);
    let identity = identity_decision(&facts.identity);
    let auth = auth_decision(&facts.auth);
    let message = message_decision(&facts.message);
    let dedup = dedup_decision(&facts.dedup);
    let outbound = outbound_decision(&facts.outbound);
    let postback = postback_decision(&facts.postback);

    let (decision, reason) = if signature.status != 200 {
        ("refuse", signature.reason.as_str())
    } else if !routing.drop_reason.is_empty() {
        (
            if routing.kind == "ignore" {
                "ignore"
            } else {
                "refuse"
            },
            routing.drop_reason.as_str(),
        )
    } else if !auth.admitted {
        ("refuse", auth.reason.as_str())
    } else if dedup.duplicate
        && matches!(
            routing.event_class.as_str(),
            "message" | "postback" | "lifecycle"
        )
    {
        ("refuse", "duplicate")
    } else if routing.event_class == "message"
        && !message.media_kind.is_empty()
        && !message.media_eligible
    {
        ("refuse", "media_ineligible")
    } else if routing.event_class == "message" && message.text.is_empty() {
        ("refuse", "empty_message")
    } else if routing.event_class == "postback" && postback.action_kind == "no_token" {
        ("ignore", "no_reply_token")
    } else if routing.kind == "lifecycle" {
        ("accept", "lifecycle_event")
    } else if matches!(routing.event_class.as_str(), "message" | "postback") {
        ("accept", "accepted")
    } else {
        ("refuse", "unknown_event")
    };
    let reason = reason.to_string();

    let a = &facts.auth;
    let wrong_bot = !a.delivery_profile.is_empty()
        && !a.transport_profile.is_empty()
        && a.delivery_profile != a.transport_profile;

    LineVerdict {
        signature,
        routing,
        identity,
        auth,
        message,
        dedup,
        outbound,
        postback,
        decision: decision.to_string(),
        reason,
        no_wrong_bot_delivery: !wrong_bot,
        prompt_cache_stable: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const USER: &str = "U1234567890";

    fn base() -> LineFacts {
        LineFacts::from_value(&json!({
            "signature": {
                "body_bytes": 512, "body_cap": BODY_CAP, "signature_present": true,
                "secret_present": true, "signature_valid": true, "json_valid": true
            },
            "event": {
                "kind": "message", "dedup_seen": false, "self_message": false,
                "bot_user_id_present": true, "source_type": "user", "source_id_present": true,
                "reply_token_present": true, "message_type": "text", "message_id_present": true
            },
            "identity": {
                "source_type": "user", "source_user_id": USER, "group_id": "", "room_id": "",
                "reply_token_present": true
            },
            "auth": {
                "credentials_present": true, "allow_all": false, "allowed_users": [USER],
                "allowed_groups": [], "allowed_rooms": [], "source_type": "user",
                "resolved_chat_id": USER, "chat_type": "dm", "source_id_present": true,
                "multiplex_active": false, "scope_bound": true, "profile_bound": true,
                "is_secondary": false, "transport_profile": "default", "route_profile": "",
                "served_profiles": ["default"], "delivery_profile": "",
                "delivery_adapter_present": true, "chat_known": true
            },
            "message": {
                "msg_type": "text", "raw_text": "hello", "sticker_keywords": [],
                "location_title": "", "location_address": "", "message_id_present": true,
                "client_present": true
            },
            "dedup": {"key": "evt-1", "seen": false, "order": [], "cap": DEDUP_CAP, "accepted": true},
            "outbound": {
                "target_ref": USER, "reply_token_present": true, "reply_token_unexpired": true,
                "force_push": false, "content": "answer", "pending_state": "", "is_interim": false,
                "media_kind": "", "media_bytes": 0, "media_file_exists": true,
                "image_cap": IMAGE_CAP, "av_cap": AV_CAP, "public_url_present": true,
                "public_url_https": true, "wildcard_bind": false, "safe_chars": SAFE_CHARS,
                "max_messages": MAX_MESSAGES
            },
            "postback": {
                "action": "show_response", "request_id": "rid-1", "entry_present": true,
                "entry_chat_id": USER, "entry_state": "ready", "reply_token_present": true,
                "target_chat_id": USER, "pending_button_matches": true, "client_present": true,
                "reply_send_ok": true
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(verdict.decision, "accept");
        assert_eq!(verdict.signature.status, 200);
        assert_eq!(verdict.routing.kind, "message");
        assert_eq!(verdict.routing.message_type, "TEXT");
        assert_eq!(verdict.identity.chat_type, "dm");
        assert_eq!(verdict.auth.grant, "user_allowlist");
        assert_eq!(verdict.message.text, "hello");
        assert_eq!(verdict.outbound.route, "reply");
        assert_eq!(verdict.postback.action_kind, "deliver");
        assert!(verdict.no_wrong_bot_delivery);
        assert!(verdict.prompt_cache_stable);
    }

    #[test]
    fn signature_gate_fails_closed() {
        let mut facts = base();
        facts.signature = SignatureFacts::from_value(&json!({
            "body_bytes": BODY_CAP + 1, "body_cap": BODY_CAP, "signature_present": true,
            "secret_present": true, "signature_valid": true, "json_valid": true
        }));
        assert_eq!(decide(&facts).reason, "payload_too_large");

        let mut bad = base();
        bad.signature.signature_valid = false;
        assert_eq!(decide(&bad).reason, "invalid_signature");
        assert!(!decide(&bad).signature.verified);

        let mut json = base();
        json.signature.json_valid = false;
        assert_eq!(decide(&json).reason, "bad_json");
    }

    #[test]
    fn lifecycle_beacon_and_unknown_events_are_distinct() {
        let mut facts = base();
        facts.event = EventFacts::from_value(&json!({
            "kind": "join", "dedup_seen": false, "self_message": false,
            "bot_user_id_present": true, "source_type": "group", "source_id_present": true,
            "reply_token_present": true, "message_type": "text", "message_id_present": true
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.routing.kind, "lifecycle");
        assert_eq!(verdict.reason, "lifecycle_event");

        facts.event.kind = "beacon".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.routing.event_class, "ignored");
        assert_eq!(verdict.decision, "ignore");

        facts.event.kind = "something_else".to_string();
        assert_eq!(decide(&facts).reason, "unknown_event");
    }

    #[test]
    fn group_room_and_dm_identity_are_distinct() {
        let mut facts = base();
        facts.identity = IdentityFacts::from_value(&json!({
            "source_type": "group", "source_user_id": USER, "group_id": "C123", "room_id": "",
            "reply_token_present": true
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.identity.chat_id, "C123");
        assert_eq!(verdict.identity.chat_type, "group");
        assert_eq!(verdict.identity.chat_type_from_prefix, "group");
        assert!(!verdict.identity.loading_eligible);
        assert!(verdict.identity.thread_id.is_empty());

        facts.identity.source_type = "room".to_string();
        facts.identity.room_id = "R123".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.identity.chat_type, "room");
        assert_eq!(verdict.identity.chat_type_from_prefix, "channel");
    }

    #[test]
    fn fail_closed_refusals_never_deliver_to_the_wrong_bot() {
        let mut facts = base();
        facts.auth.delivery_profile = "satellite".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.auth.reason, "wrong_bot");
        assert!(!verdict.no_wrong_bot_delivery);

        let mut unbound = base();
        unbound.auth.is_secondary = true;
        unbound.auth.multiplex_active = true;
        unbound.auth.profile_bound = false;
        assert_eq!(decide(&unbound).auth.reason, "unbound_secondary");

        let mut unknown = base();
        unknown.auth.chat_known = false;
        assert_eq!(decide(&unknown).auth.reason, "unknown_chat");
        assert!(decide(&unknown).prompt_cache_stable);
    }

    #[test]
    fn synthetic_text_and_media_eligibility_are_deterministic() {
        let mut facts = base();
        facts.message = MessageFacts::from_value(&json!({
            "msg_type": "sticker", "raw_text": "", "sticker_keywords": ["hi", "ok"],
            "location_title": "", "location_address": "", "message_id_present": true,
            "client_present": true
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.message.text, "[sticker: hi, ok]");
        assert_eq!(verdict.message.message_type, "STICKER");
        assert!(verdict.message.synthetic);
        assert!(!verdict.message.mentions_stripped);

        facts.message = MessageFacts::from_value(&json!({
            "msg_type": "image", "raw_text": "", "sticker_keywords": [],
            "location_title": "", "location_address": "", "message_id_present": false,
            "client_present": true
        }));
        let verdict = decide(&facts);
        assert_eq!(verdict.message.media_kind, ".jpg");
        assert_eq!(verdict.message.media_reason, "missing_id");
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.reason, "media_ineligible");
    }

    #[test]
    fn reply_cache_and_media_caps_bound_the_outbound_path() {
        let mut facts = base();
        facts.outbound.pending_state = "pending".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.outbound.route, "cache");
        assert_eq!(verdict.outbound.chunk_count, 0);

        facts.outbound.is_interim = true;
        assert_eq!(decide(&facts).outbound.route, "reply");

        let mut media = base();
        media.outbound.media_kind = "image".to_string();
        media.outbound.media_bytes = IMAGE_CAP + 1;
        let verdict = decide(&media);
        assert_eq!(verdict.outbound.media_reason, "oversized");
        assert!(!verdict.outbound.media_eligible);
    }

    #[test]
    fn postback_request_id_is_a_routing_handle_not_a_capability() {
        let mut facts = base();
        facts.postback.entry_chat_id = "Uother".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.postback.action_kind, "expired");
        assert_eq!(verdict.postback.delivery, "reply");
        assert!(verdict.postback.pending_mapping_cleared);
        assert_eq!(verdict.decision, "accept");

        facts.postback.request_id.clear();
        facts.postback.entry_chat_id = USER.to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.postback.action_kind, "expired");
        assert!(verdict.postback.notice == "expired");
    }
}
