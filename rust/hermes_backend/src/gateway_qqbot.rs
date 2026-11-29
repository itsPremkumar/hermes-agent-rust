// Pure decision core for the QQBOT platform adapter and its WebSocket/REST ingress.
// This is a decision core, not a transport, a WebSocket client, an OAuth engine or a delivery
// mechanism. Every verdict is a verbatim mirror of a real Python fact-derivation over *injected*
// facts:
//
// * routing_decision — adapter.py payload routing (Hello/Dispatch/ACK/Reconnect/Invalid), the five
//   inbound handlers (c2c, group, guild, guild-DM), the dedup/self-filter chain and the
//   interaction/READY side events. Only a known message event reaches the agent.
// * authorization_decision — adapter.py `_entry_matches` (lowercase + `*` wildcard) combined with
//   the shared DM-intake/pairing and group-intake policy chain, plus the bot-source and
//   unknown-channel gates.
// * identity_decision — sender/channel identity and the `agent:<ns>:qqbot:<chat_type>:<chat_id>`
//   session key, with the c2c fallback and the group/guild user-id tail.
// * command_decision — leading @Bot mention stripping and slash-command translation, plus the
//   markdown-vs-plain format flag.
// * media_decision — text/image/voice/file eligibility, ark/embed refusal, URL-vs-chunked-upload
//   routing, the guild-media gap, the caption cap and the inbound media-type detection ladder.
// * dedupe_decision — msg-id dedup claim, seq range, window/size caps and the last-inbound cache
//   used by typing/passive replies.
// * reply_decision — quoted-context marker, reply anchor (explicit -> last inbound -> root) and the
//   first-chunk-only reply rule.
// * delivery_decision — outbound target resolution, c2c/group/guild REST path, body key, msg_type
//   selection and the chunk ladder.
// * refusal_decision — gateway/AGENTS.md one-identity / intake-vs-delivery / fail-closed profile
//   ladder: unbound or parked profile, unknown channel, wrong-bot intake/delivery and the
//   intake-policy refusals. No token, secret or app-id value is ever emitted.
//
// Constants are pinned by the fixture schema and re-read from the real sources by
// migration/gen_gateway_qqbot_fixtures.py. Nothing here reads a clock, env var, config,
// filesystem or profile scope, mints randomness, opens a socket or writes to ~/.hermes. No key,
// token or secret marker is ever copied into a verdict. rust/hermes_contracts::gateway_adapters
// is a field-name mirror only and is never duplicated here.
//
// Fixtures: migration/fixtures/gateway_qqbot.json (generator
// migration/gen_gateway_qqbot_fixtures.py, freshness guard
// migration/test_gateway_qqbot_parity.rs).

use serde::{Deserialize, Serialize};
use serde_json::Value;

// --------------------------------------------------------------------------- #
// Pinned constants (mirrors of the ast-read Python sources)
// --------------------------------------------------------------------------- #

pub const QQ_MAX_MESSAGE_LENGTH: i64 = 4000;
pub const QQ_DEDUP_WINDOW_SECONDS: i64 = 300;
pub const QQ_DEDUP_MAX_SIZE: i64 = 1000;
pub const QQ_MSG_TYPE_TEXT: i64 = 0;
pub const QQ_MSG_TYPE_MARKDOWN: i64 = 2;
pub const QQ_MSG_TYPE_INPUT_NOTIFY: i64 = 6;
pub const QQ_MSG_TYPE_MEDIA: i64 = 7;
pub const QQ_MEDIA_TYPE_IMAGE: i64 = 1;
pub const QQ_MEDIA_TYPE_VIDEO: i64 = 2;
pub const QQ_MEDIA_TYPE_VOICE: i64 = 3;
pub const QQ_MEDIA_TYPE_FILE: i64 = 4;
pub const QQ_INTENTS: i64 = 1_174_409_216;
pub const QQ_INBOUND_EVENTS: [&str; 5] = [
    "C2C_MESSAGE_CREATE",
    "DIRECT_MESSAGE_CREATE",
    "GROUP_AT_MESSAGE_CREATE",
    "GUILD_AT_MESSAGE_CREATE",
    "GUILD_MESSAGE_CREATE",
];
pub const QQ_TEXT_SENDERS: [&str; 3] = ["c2c", "group", "guild"];
pub const QQ_VOICE_EXTENSIONS: [&str; 9] = [
    ".silk", ".amr", ".mp3", ".wav", ".ogg", ".m4a", ".aac", ".speex", ".flac",
];
pub const QQ_APPROVAL_CHOICES: [(&str, &str); 3] = [
    ("allow-once", "once"),
    ("allow-always", "always"),
    ("deny", "deny"),
];
pub const QQ_SCENE_NAMES: [(&str, &str); 3] = [("0", "guild"), ("1", "group"), ("2", "c2c")];
pub const QQ_OPTIN_TRUTHY: [&str; 3] = ["1", "true", "yes"];
pub const QQ_ALLOWED_USERS_ENV: &str = "QQ_ALLOWED_USERS";
pub const QQ_ALLOW_ALL_ENV: &str = "QQ_ALLOW_ALL_USERS";
pub const QQ_GROUP_ALLOWED_CHATS_ENV: &str = "QQ_GROUP_ALLOWED_USERS";
pub const QQ_APPROVAL_PREFIX: &str = "approve:";
pub const QQ_UPDATE_PREFIX: &str = "update_prompt:";
pub const QQ_MAX_SEQ: i64 = 65535;
pub const QQ_MEDIA_KINDS: [&str; 3] = ["image", "voice", "file"];
pub const QQ_UNSUPPORTED_KINDS: [&str; 2] = ["ark", "embed"];
pub const QQ_VOICE_MARKERS: [&str; 3] = ["audio", "voice", "silk"];

// --------------------------------------------------------------------------- #
// Python-defaulted scalar helpers (no panicking parse on a live path)
// --------------------------------------------------------------------------- #

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i64v(raw: &Value, key: &str) -> i64 {
    raw.get(key)
        .and_then(Value::as_i64)
        .or_else(|| raw.get(key).and_then(Value::as_u64).map(|n| n as i64))
        .unwrap_or(0)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

// --------------------------------------------------------------------------- #
// One injected fact bundle (no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QQFacts {
    #[serde(default)]
    pub secret_marker: String,

    // routing
    #[serde(default)]
    pub rt_op: i64,
    #[serde(default)]
    pub rt_event: String,
    #[serde(default)]
    pub rt_msg_id: String,
    #[serde(default)]
    pub rt_dedup: bool,
    #[serde(default)]
    pub rt_profile_bound: bool,
    #[serde(default)]
    pub rt_route_enabled: bool,
    #[serde(default)]
    pub rt_sender_is_bot: bool,
    #[serde(default)]
    pub rt_handler_known: bool,
    #[serde(default)]
    pub rt_scene: String,
    #[serde(default)]
    pub rt_has_session: bool,

    // authorization
    #[serde(default)]
    pub az_scope: String,
    #[serde(default)]
    pub az_policy: String,
    #[serde(default)]
    pub az_principal: String,
    #[serde(default)]
    pub az_chat_id: String,
    #[serde(default)]
    pub az_entries: Vec<String>,
    #[serde(default)]
    pub az_opted_in: bool,
    #[serde(default)]
    pub az_is_bot: bool,
    #[serde(default)]
    pub az_channel_known: bool,

    // identity
    #[serde(default)]
    pub id_chat_id: String,
    #[serde(default)]
    pub id_chat_type: String,
    #[serde(default)]
    pub id_user_id: String,
    #[serde(default)]
    pub id_user_name: String,
    #[serde(default)]
    pub id_message_id: String,
    #[serde(default)]
    pub id_namespace: String,
    #[serde(default)]
    pub id_session_key: String,
    #[serde(default)]
    pub id_is_duplicate: bool,

    // command
    #[serde(default)]
    pub cm_content: String,
    #[serde(default)]
    pub cm_scene: String,
    #[serde(default)]
    pub cm_has_slash: bool,
    #[serde(default)]
    pub cm_command_id: String,
    #[serde(default)]
    pub cm_markdown_support: bool,
    #[serde(default)]
    pub cm_at_bot_prefix: bool,

    // media
    #[serde(default)]
    pub me_kind: String,
    #[serde(default)]
    pub me_chat_type: String,
    #[serde(default)]
    pub me_has_source: bool,
    #[serde(default)]
    pub me_is_url: bool,
    #[serde(default)]
    pub me_file_type: i64,
    #[serde(default)]
    pub me_caption_len: i64,
    #[serde(default)]
    pub me_cap: i64,
    #[serde(default)]
    pub me_has_text: bool,
    #[serde(default)]
    pub me_first_media_type: String,
    #[serde(default)]
    pub me_image_count: i64,

    // dedupe
    #[serde(default)]
    pub du_msg_id: String,
    #[serde(default)]
    pub du_is_duplicate: bool,
    #[serde(default)]
    pub du_last_msg_id: String,
    #[serde(default)]
    pub du_seq: i64,
    #[serde(default)]
    pub du_window_seconds: i64,
    #[serde(default)]
    pub du_max_size: i64,

    // reply
    #[serde(default)]
    pub rp_quote: bool,
    #[serde(default)]
    pub rp_quote_text: bool,
    #[serde(default)]
    pub rp_quote_images: i64,
    #[serde(default)]
    pub rp_reply_to: String,
    #[serde(default)]
    pub rp_last_msg_id: String,
    #[serde(default)]
    pub rp_msg_id: String,
    #[serde(default)]
    pub rp_has_elements: bool,

    // delivery
    #[serde(default)]
    pub dl_chat_id: String,
    #[serde(default)]
    pub dl_chat_type: String,
    #[serde(default)]
    pub dl_markdown: bool,
    #[serde(default)]
    pub dl_reply_to: String,
    #[serde(default)]
    pub dl_chars: i64,
    #[serde(default)]
    pub dl_cap: i64,
    #[serde(default)]
    pub dl_is_media: bool,
    #[serde(default)]
    pub dl_media_kind: String,
    #[serde(default)]
    pub dl_keyboard_ok: bool,
    #[serde(default)]
    pub dl_connected: bool,

    // refusal
    #[serde(default)]
    pub rf_profile_served: bool,
    #[serde(default)]
    pub rf_profile_bound: bool,
    #[serde(default)]
    pub rf_parked: bool,
    #[serde(default)]
    pub rf_scope: String,
    #[serde(default)]
    pub rf_channel_known: bool,
    #[serde(default)]
    pub rf_dm_intake_allowed: bool,
    #[serde(default)]
    pub rf_group_allowed: bool,
    #[serde(default)]
    pub rf_intake_owner: bool,
    #[serde(default)]
    pub rf_delivery_owner: bool,
    #[serde(default)]
    pub rf_msg_id: String,
    #[serde(default)]
    pub rf_ws_mode: bool,
}

impl QQFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            secret_marker: s(raw, "secret_marker"),
            rt_op: i64v(raw, "rt_op"),
            rt_event: s(raw, "rt_event"),
            rt_msg_id: s(raw, "rt_msg_id"),
            rt_dedup: b(raw, "rt_dedup"),
            rt_profile_bound: b(raw, "rt_profile_bound"),
            rt_route_enabled: b(raw, "rt_route_enabled"),
            rt_sender_is_bot: b(raw, "rt_sender_is_bot"),
            rt_handler_known: b(raw, "rt_handler_known"),
            rt_scene: s(raw, "rt_scene"),
            rt_has_session: b(raw, "rt_has_session"),
            az_scope: s(raw, "az_scope"),
            az_policy: s(raw, "az_policy"),
            az_principal: s(raw, "az_principal"),
            az_chat_id: s(raw, "az_chat_id"),
            az_entries: strings(raw, "az_entries"),
            az_opted_in: b(raw, "az_opted_in"),
            az_is_bot: b(raw, "az_is_bot"),
            az_channel_known: b(raw, "az_channel_known"),
            id_chat_id: s(raw, "id_chat_id"),
            id_chat_type: s(raw, "id_chat_type"),
            id_user_id: s(raw, "id_user_id"),
            id_user_name: s(raw, "id_user_name"),
            id_message_id: s(raw, "id_message_id"),
            id_namespace: s(raw, "id_namespace"),
            id_session_key: s(raw, "id_session_key"),
            id_is_duplicate: b(raw, "id_is_duplicate"),
            cm_content: s(raw, "cm_content"),
            cm_scene: s(raw, "cm_scene"),
            cm_has_slash: b(raw, "cm_has_slash"),
            cm_command_id: s(raw, "cm_command_id"),
            cm_markdown_support: b(raw, "cm_markdown_support"),
            cm_at_bot_prefix: b(raw, "cm_at_bot_prefix"),
            me_kind: s(raw, "me_kind"),
            me_chat_type: s(raw, "me_chat_type"),
            me_has_source: b(raw, "me_has_source"),
            me_is_url: b(raw, "me_is_url"),
            me_file_type: i64v(raw, "me_file_type"),
            me_caption_len: i64v(raw, "me_caption_len"),
            me_cap: i64v(raw, "me_cap"),
            me_has_text: b(raw, "me_has_text"),
            me_first_media_type: s(raw, "me_first_media_type"),
            me_image_count: i64v(raw, "me_image_count"),
            du_msg_id: s(raw, "du_msg_id"),
            du_is_duplicate: b(raw, "du_is_duplicate"),
            du_last_msg_id: s(raw, "du_last_msg_id"),
            du_seq: i64v(raw, "du_seq"),
            du_window_seconds: i64v(raw, "du_window_seconds"),
            du_max_size: i64v(raw, "du_max_size"),
            rp_quote: b(raw, "rp_quote"),
            rp_quote_text: b(raw, "rp_quote_text"),
            rp_quote_images: i64v(raw, "rp_quote_images"),
            rp_reply_to: s(raw, "rp_reply_to"),
            rp_last_msg_id: s(raw, "rp_last_msg_id"),
            rp_msg_id: s(raw, "rp_msg_id"),
            rp_has_elements: b(raw, "rp_has_elements"),
            dl_chat_id: s(raw, "dl_chat_id"),
            dl_chat_type: s(raw, "dl_chat_type"),
            dl_markdown: b(raw, "dl_markdown"),
            dl_reply_to: s(raw, "dl_reply_to"),
            dl_chars: i64v(raw, "dl_chars"),
            dl_cap: i64v(raw, "dl_cap"),
            dl_is_media: b(raw, "dl_is_media"),
            dl_media_kind: s(raw, "dl_media_kind"),
            dl_keyboard_ok: b(raw, "dl_keyboard_ok"),
            dl_connected: b(raw, "dl_connected"),
            rf_profile_served: b(raw, "rf_profile_served"),
            rf_profile_bound: b(raw, "rf_profile_bound"),
            rf_parked: b(raw, "rf_parked"),
            rf_scope: s(raw, "rf_scope"),
            rf_channel_known: b(raw, "rf_channel_known"),
            rf_dm_intake_allowed: b(raw, "rf_dm_intake_allowed"),
            rf_group_allowed: b(raw, "rf_group_allowed"),
            rf_intake_owner: b(raw, "rf_intake_owner"),
            rf_delivery_owner: b(raw, "rf_delivery_owner"),
            rf_msg_id: s(raw, "rf_msg_id"),
            rf_ws_mode: b(raw, "rf_ws_mode"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (kind is the serde internal tag; field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoutingVerdict {
    pub decision: String,
    pub event: String,
    pub scene: String,
    pub reason: String,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuthorizationVerdict {
    pub admitted: bool,
    pub scope: String,
    pub matched_entry: String,
    pub target: String,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentityVerdict {
    pub chat_id: String,
    pub chat_type: String,
    pub user_id: String,
    pub namespace: String,
    pub session_chat_id: String,
    pub dedupe_key: String,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandVerdict {
    pub normalized_text: String,
    pub message_type: String,
    pub mention_stripped: bool,
    pub format: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaVerdict {
    pub eligible: bool,
    pub channel: String,
    pub requested: String,
    pub detected_type: String,
    pub message_type: String,
    pub capped_len: i64,
    pub truncated: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DedupeVerdict {
    pub key: String,
    pub duplicate: bool,
    pub within_window: bool,
    pub seq_valid: bool,
    pub claim: bool,
    pub last_id_cached: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReplyVerdict {
    pub reply_to: String,
    pub reply_root: String,
    pub quote_block: String,
    pub quoted_images: i64,
    pub first_chunk_only: bool,
    pub seq_seed: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeliveryVerdict {
    pub target: String,
    pub path: String,
    pub chat_type: String,
    pub msg_type: i64,
    pub body_key: String,
    pub reply_key: String,
    pub chunks: i64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefusalVerdict {
    pub allowed: bool,
    pub refusal: String,
    pub scope: String,
    pub status: i64,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GatewayVerdict {
    Routing(RoutingVerdict),
    Authorization(AuthorizationVerdict),
    Identity(IdentityVerdict),
    Command(CommandVerdict),
    Media(MediaVerdict),
    Dedupe(DedupeVerdict),
    Reply(ReplyVerdict),
    Delivery(DeliveryVerdict),
    Refusal(RefusalVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

// adapter.py::_dispatch_payload + _on_message + the five inbound handlers: profile/route gates
// first, then the WS op ladder, then the dedup/self-filter chain for a known message event.
pub fn routing_decision(facts: &QQFacts) -> RoutingVerdict {
    let event = facts.rt_event.trim().to_owned();
    let scene = if facts.rt_scene.trim().is_empty() {
        String::from("unknown")
    } else {
        facts.rt_scene.trim().to_owned()
    };
    let mut decision = String::from("drop");
    let reason: String;
    let mut status = 200i64;

    if !facts.rt_profile_bound {
        reason = String::from("profile_mismatch");
        status = 404;
    } else if !facts.rt_route_enabled {
        reason = String::from("route_disabled");
        status = 403;
    } else if facts.rt_op == 10 {
        decision = String::from(if facts.rt_has_session {
            "resume"
        } else {
            "identify"
        });
        reason = String::from("hello");
    } else if facts.rt_op == 7 {
        decision = String::from("reconnect");
        reason = String::from("server_reconnect");
    } else if facts.rt_op == 9 {
        decision = String::from("reconnect");
        reason = String::from("invalid_session");
    } else if facts.rt_op == 11 {
        decision = String::from("ack");
        reason = String::from("heartbeat_ack");
    } else if facts.rt_op != 0 {
        reason = String::from("unknown_op");
    } else if event.is_empty() {
        reason = String::from("no_dispatch_type");
    } else if event == "READY" {
        decision = String::from("cache_session");
        reason = String::from("ready");
    } else if event == "RESUMED" {
        decision = String::from("ack");
        reason = String::from("resumed");
    } else if event == "INTERACTION_CREATE" {
        decision = String::from("interaction");
        reason = String::from("button_click");
    } else if !facts.rt_handler_known {
        reason = String::from("unhandled_dispatch");
    } else if facts.rt_msg_id.trim().is_empty() {
        reason = String::from("missing_message_id");
    } else if facts.rt_dedup {
        reason = String::from("dedup");
    } else if facts.rt_sender_is_bot {
        reason = String::from("self_filter");
    } else {
        decision = String::from("dispatch");
        reason = scene.clone();
        status = 202;
    }
    RoutingVerdict {
        decision,
        event,
        scene,
        reason,
        status,
    }
}

// adapter.py::_entry_matches (lowercase + `*`) and OwnAccessPolicyMixin's DM-intake / group-intake
// chain. Guild channels use the group policy; a blank principal, a bot author and an unknown
// channel are refused before any policy is consulted.
pub fn authorization_decision(facts: &QQFacts) -> AuthorizationVerdict {
    let scope = if facts.az_scope.trim() == "group" {
        "group"
    } else {
        "dm"
    };
    let target = if scope == "group" {
        facts.az_chat_id.trim()
    } else {
        facts.az_principal.trim()
    };
    let normalized = target.to_ascii_lowercase();
    let mut wildcard = false;
    let mut matched = false;
    for entry in &facts.az_entries {
        let cleaned = entry.trim().to_ascii_lowercase();
        if cleaned == "*" {
            wildcard = true;
        }
        if !normalized.is_empty() && (cleaned == "*" || cleaned == normalized) {
            matched = true;
        }
    }
    let matched_entry = if matched && wildcard {
        "*"
    } else if matched {
        "allowlist"
    } else {
        ""
    };

    let mut admitted = false;
    let mut refusal = String::new();
    let policy = facts.az_policy.trim().to_ascii_lowercase();
    if !facts.az_channel_known {
        refusal = String::from("unknown_channel");
    } else if facts.az_is_bot {
        refusal = String::from("bot_source");
    } else if facts.az_principal.trim().is_empty() {
        refusal = String::from("blank_principal");
    } else if scope == "group" {
        if policy == "allowlist" {
            admitted = matched;
            if !admitted {
                refusal = String::from("group_not_allowed");
            }
        } else if policy == "open" {
            admitted = true;
        } else {
            refusal = String::from("group_policy");
        }
    } else if policy == "pairing" {
        admitted = true;
    } else if policy == "allowlist" {
        admitted = matched;
        if !admitted {
            refusal = String::from("sender_not_allowed");
        }
    } else if policy == "open" {
        admitted = facts.az_opted_in;
        if !admitted {
            refusal = String::from("dm_not_opted_in");
        }
    } else {
        refusal = String::from("dm_policy");
    }
    AuthorizationVerdict {
        admitted,
        scope: String::from(scope),
        matched_entry: String::from(matched_entry),
        target: target.to_owned(),
        refusal,
    }
}

// adapter.py::build_source + _parse_gateway_session_key + _guess_chat_type: a c2c default for an
// unknown chat type, the multiplex namespace from a valid key, and a group/guild user-id tail.
pub fn identity_decision(facts: &QQFacts) -> IdentityVerdict {
    let chat_id = facts.id_chat_id.trim().to_owned();
    let chat_type = if facts.id_chat_type.trim().is_empty() {
        String::from("c2c")
    } else {
        facts.id_chat_type.trim().to_owned()
    };
    let user_id = if facts.id_user_id.trim().is_empty() {
        chat_id.clone()
    } else {
        facts.id_user_id.trim().to_owned()
    };
    let parts: Vec<&str> = facts.id_session_key.split(':').collect();
    let valid_key =
        parts.len() >= 5 && parts[0] == "agent" && !parts[1].is_empty() && parts[2] == "qqbot";
    let namespace = if valid_key {
        parts[1].to_owned()
    } else if facts.id_namespace.trim().is_empty() {
        String::from("main")
    } else {
        facts.id_namespace.trim().to_owned()
    };
    let tail = if (chat_type == "group" || chat_type == "guild")
        && !user_id.is_empty()
        && user_id != chat_id
    {
        format!(":{}", user_id)
    } else {
        String::new()
    };
    let session_chat_id = if chat_id.is_empty() {
        String::new()
    } else {
        format!(
            "agent:{}:qqbot:{}:{}{}",
            namespace, chat_type, chat_id, tail
        )
    };
    let dedupe_key = if facts.id_message_id.trim().is_empty() {
        String::from("generated")
    } else {
        facts.id_message_id.trim().to_owned()
    };
    IdentityVerdict {
        chat_id,
        chat_type,
        user_id,
        namespace,
        session_chat_id,
        dedupe_key,
        duplicate: facts.id_is_duplicate,
    }
}

// adapter.py::_strip_at_mention + the slash-command rewrite + format_message's markdown flag. The
// leading `@Bot` token (with its trailing whitespace) is removed only for group/guild scenes.
pub fn command_decision(facts: &QQFacts) -> CommandVerdict {
    let original = facts.cm_content.trim().to_owned();
    let mut text = original.clone();
    let mut stripped = false;
    if facts.cm_at_bot_prefix && text.starts_with('@') {
        match text.find(|c: char| c.is_whitespace()) {
            Some(index) => {
                text = text[index..].trim_start().to_owned();
            }
            None => {
                text = String::new();
            }
        }
        stripped = text != original;
    }

    let mut message_type = "text";
    if facts.cm_has_slash {
        message_type = "command";
        let cid = facts.cm_command_id.trim();
        if !cid.is_empty() && !text.starts_with('/') {
            text = format!("/{} {}", cid, text).trim().to_owned();
        }
    } else if text.starts_with('/') {
        message_type = "command";
    }
    let reason = if message_type == "command" {
        "command"
    } else if stripped {
        "mention_stripped"
    } else {
        "text"
    };
    CommandVerdict {
        normalized_text: text,
        message_type: String::from(message_type),
        mention_stripped: stripped,
        format: String::from(if facts.cm_markdown_support {
            "markdown"
        } else {
            "plain"
        }),
        reason: String::from(reason),
    }
}

fn detect_type(image_count: i64, first_type: &str) -> &'static str {
    if image_count <= 0 {
        return "text";
    }
    let ft = first_type.trim().to_ascii_lowercase();
    if ft.is_empty() {
        return "photo";
    }
    for marker in QQ_VOICE_MARKERS.iter().copied() {
        if ft.contains(marker) {
            return "voice";
        }
    }
    if ft.contains("video") {
        "video"
    } else if ft.contains("image") || ft.contains("photo") {
        "photo"
    } else {
        "text"
    }
}

// adapter.py::_detect_message_type / _is_voice_content_type / _send_media: text/image/voice/file
// eligibility, ark/embed refusal, guild-media gap, URL-fetch vs chunked upload, caption cap.
pub fn media_decision(facts: &QQFacts) -> MediaVerdict {
    let kind = facts.me_kind.trim().to_ascii_lowercase();
    let detected = detect_type(facts.me_image_count, &facts.me_first_media_type);
    let cap = if facts.me_cap > 0 {
        facts.me_cap
    } else {
        QQ_MAX_MESSAGE_LENGTH
    };
    let capped_len = facts.me_caption_len.max(0).min(cap);
    let truncated = facts.me_caption_len > cap;
    let mut eligible = false;
    let mut channel = "none";
    let mut message_type = "text";
    let mut reason = "unsupported_kind";

    if kind == "text" {
        eligible = facts.me_has_text || facts.me_caption_len > 0;
        channel = "text_body";
        reason = if eligible { "text" } else { "empty_text" };
    } else if QQ_MEDIA_KINDS.contains(&kind.as_str()) {
        if facts.me_chat_type.trim() == "guild" {
            reason = "guild_media_unsupported";
        } else if !facts.me_has_source {
            reason = "no_media_source";
        } else if kind == "voice" {
            let trimmed = facts.me_first_media_type.trim().to_ascii_lowercase();
            let raw = facts.me_first_media_type.to_ascii_lowercase();
            let is_voice =
                trimmed.starts_with("audio/") || raw.contains("voice") || raw.contains("silk");
            if is_voice {
                eligible = true;
                channel = if facts.me_is_url {
                    "url_fetch"
                } else {
                    "chunked_upload"
                };
                message_type = "media";
                reason = channel;
            } else {
                reason = "voice_type_mismatch";
            }
        } else {
            eligible = true;
            channel = if facts.me_is_url {
                "url_fetch"
            } else {
                "chunked_upload"
            };
            message_type = "media";
            reason = channel;
        }
    }
    MediaVerdict {
        eligible,
        channel: String::from(channel),
        requested: kind,
        detected_type: String::from(detected),
        message_type: String::from(message_type),
        capped_len,
        truncated,
        reason: String::from(reason),
    }
}

// adapter.py::_on_message dedup + handle_message last-id cache + _next_msg_seq range: the claim is
// the idempotency receipt, never the seq itself (the seq is time/random derived in the live path).
pub fn dedupe_decision(facts: &QQFacts) -> DedupeVerdict {
    let key = facts.du_msg_id.trim().to_owned();
    let within_window = facts.du_window_seconds > 0
        && facts.du_window_seconds <= QQ_DEDUP_WINDOW_SECONDS
        && facts.du_max_size > 0
        && facts.du_max_size <= QQ_DEDUP_MAX_SIZE;
    let seq_valid = facts.du_seq >= 0 && facts.du_seq <= QQ_MAX_SEQ;
    let cached = !facts.du_last_msg_id.trim().is_empty() && key == facts.du_last_msg_id.trim();
    let duplicate = facts.du_is_duplicate;
    let claim = !key.is_empty() && !duplicate && within_window && seq_valid;
    let reason = if key.is_empty() {
        "missing_message_id"
    } else if duplicate {
        "dedup"
    } else if !seq_valid {
        "seq_out_of_range"
    } else if !within_window {
        "dedup_window_exceeded"
    } else {
        "claimed"
    };
    DedupeVerdict {
        key,
        duplicate,
        within_window,
        seq_valid,
        claim,
        last_id_cached: cached,
        reason: String::from(reason),
    }
}

// adapter.py::_process_quoted_context + send's reply anchor: explicit reply_to wins, then the last
// inbound id, then the opening message; only the first chunk carries the reply anchor.
pub fn reply_decision(facts: &QQFacts) -> ReplyVerdict {
    let reply_to = if facts.rp_reply_to.trim().is_empty() {
        facts.rp_last_msg_id.trim().to_owned()
    } else {
        facts.rp_reply_to.trim().to_owned()
    };
    let root = if reply_to.is_empty() {
        facts.rp_msg_id.trim().to_owned()
    } else {
        reply_to.clone()
    };
    let mut quote_block = String::new();
    if facts.rp_quote && facts.rp_has_elements {
        quote_block = if facts.rp_quote_text {
            String::from("[Quoted message]:\nquoted")
        } else if facts.rp_quote_images > 0 {
            String::from("[Quoted message]: (image)")
        } else {
            String::new()
        };
    }
    let quoted_images = if facts.rp_quote {
        facts.rp_quote_images
    } else {
        0
    };
    let reason = if !quote_block.is_empty() {
        "quoted"
    } else if !reply_to.is_empty() {
        "reply_to"
    } else {
        "root_message"
    };
    ReplyVerdict {
        first_chunk_only: !reply_to.is_empty(),
        seq_seed: if reply_to.is_empty() {
            String::from("default")
        } else {
            reply_to.clone()
        },
        reply_to,
        reply_root: root,
        quote_block,
        quoted_images,
        reason: String::from(reason),
    }
}

// adapter.py::_guess_chat_type / _text_sender / _rest_path / _build_text_body / send's chunk loop:
// c2c -> /v2/users, group -> /v2/groups, guild -> /channels; media wins over markdown over plain;
// reply_to becomes msg_id on the body; guild keyboards are unsupported.
pub fn delivery_decision(facts: &QQFacts) -> DeliveryVerdict {
    let chat_id = facts.dl_chat_id.trim().to_owned();
    let chat_type = if facts.dl_chat_type.trim().is_empty() {
        String::from("c2c")
    } else {
        facts.dl_chat_type.trim().to_owned()
    };
    let mut sender_ok = QQ_TEXT_SENDERS.contains(&chat_type.as_str());
    if facts.dl_keyboard_ok && chat_type == "guild" {
        sender_ok = false;
    }
    let path = if chat_type == "guild" {
        format!("/channels/{}/messages", chat_id)
    } else {
        let kind = if chat_type == "c2c" {
            "users"
        } else {
            "groups"
        };
        format!("/v2/{}/{}/messages", kind, chat_id)
    };
    let reply_to = facts.dl_reply_to.trim();
    let (msg_type, body_key) = if facts.dl_is_media {
        (QQ_MSG_TYPE_MEDIA, "media")
    } else if facts.dl_markdown {
        (QQ_MSG_TYPE_MARKDOWN, "markdown")
    } else {
        (QQ_MSG_TYPE_TEXT, "content")
    };
    let reply_key = if reply_to.is_empty() {
        String::new()
    } else {
        String::from("msg_id")
    };
    let cap = if facts.dl_cap > 0 {
        facts.dl_cap
    } else {
        QQ_MAX_MESSAGE_LENGTH
    };
    let chars = facts.dl_chars.max(0);
    let chunks = if chars == 0 {
        0
    } else {
        (chars + cap - 1) / cap
    };
    let reason = if !facts.dl_connected {
        "not_connected"
    } else if !sender_ok {
        "unknown_chat_type"
    } else if chat_id.is_empty() {
        "missing_target"
    } else {
        "resolved"
    };
    DeliveryVerdict {
        target: chat_id,
        path,
        chat_type,
        msg_type,
        body_key: String::from(body_key),
        reply_key,
        chunks,
        reason: String::from(reason),
    }
}

// gateway/AGENTS.md: one identity per inbound event, intake vs delivery adapter, fail closed on an
// unbound/parked profile, unknown channel, wrong-bot intake/delivery and intake-policy refusal.
pub fn refusal_decision(facts: &QQFacts) -> RefusalVerdict {
    let scope = if facts.rf_scope.trim() == "group" {
        "group"
    } else {
        "dm"
    };
    let mut refusal = String::new();
    let mut status = 200i64;
    let mut retryable = false;

    if !facts.rf_profile_served {
        if facts.rf_parked {
            refusal = String::from("parked_profile");
            status = 503;
            retryable = true;
        } else {
            refusal = String::from("unbound_profile");
            status = 404;
        }
    } else if !facts.rf_profile_bound {
        refusal = String::from("profile_mismatch");
        status = 404;
    } else if !facts.rf_channel_known {
        refusal = String::from("unknown_channel");
        status = 404;
    } else if !facts.rf_intake_owner {
        refusal = String::from("wrong_bot_intake");
        status = 404;
    } else if !facts.rf_delivery_owner {
        refusal = String::from("wrong_bot_delivery");
        status = 404;
    } else if facts.rf_msg_id.trim().is_empty() {
        refusal = String::from("no_message_id");
        status = 400;
    } else if scope == "group" && !facts.rf_group_allowed {
        refusal = String::from("group_not_allowed");
        status = 403;
    } else if scope == "dm" && !facts.rf_dm_intake_allowed {
        refusal = String::from("dm_not_admitted");
        status = 403;
    }
    RefusalVerdict {
        allowed: refusal.is_empty(),
        refusal,
        scope: String::from(scope),
        status,
        retryable,
    }
}

// One kind -> one verdict. None for an unknown kind (the caller rejects it).
pub fn decide(facts: &QQFacts, kind: &str) -> Option<GatewayVerdict> {
    match kind {
        "routing" => Some(GatewayVerdict::Routing(routing_decision(facts))),
        "authorization" => Some(GatewayVerdict::Authorization(authorization_decision(facts))),
        "identity" => Some(GatewayVerdict::Identity(identity_decision(facts))),
        "command" => Some(GatewayVerdict::Command(command_decision(facts))),
        "media" => Some(GatewayVerdict::Media(media_decision(facts))),
        "dedupe" => Some(GatewayVerdict::Dedupe(dedupe_decision(facts))),
        "reply" => Some(GatewayVerdict::Reply(reply_decision(facts))),
        "delivery" => Some(GatewayVerdict::Delivery(delivery_decision(facts))),
        "refusal" => Some(GatewayVerdict::Refusal(refusal_decision(facts))),
        _ => None,
    }
}

// --------------------------------------------------------------------------- #
// Unit decisions (injected facts, no fixture I/O)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts_with(overrides: Value) -> QQFacts {
        let mut base = json!({
            "rt_op": 0, "rt_event": "C2C_MESSAGE_CREATE", "rt_msg_id": "msg-001",
            "rt_profile_bound": true, "rt_route_enabled": true, "rt_handler_known": true,
            "rt_scene": "c2c",
            "az_scope": "dm", "az_policy": "pairing", "az_principal": "openid-alice",
            "az_chat_id": "openid-alice", "az_channel_known": true,
            "id_chat_id": "openid-alice", "id_chat_type": "c2c", "id_user_id": "openid-alice",
            "id_message_id": "msg-001", "id_namespace": "main",
            "id_session_key": "agent:main:qqbot:c2c:openid-alice",
            "cm_content": "hello", "cm_markdown_support": true,
            "me_kind": "text", "me_chat_type": "c2c", "me_has_text": true,
            "me_cap": QQ_MAX_MESSAGE_LENGTH,
            "du_msg_id": "msg-001", "du_seq": 7,
            "du_window_seconds": QQ_DEDUP_WINDOW_SECONDS, "du_max_size": QQ_DEDUP_MAX_SIZE,
            "rp_msg_id": "msg-001",
            "dl_chat_id": "openid-alice", "dl_chat_type": "c2c", "dl_markdown": true,
            "dl_chars": 100, "dl_cap": QQ_MAX_MESSAGE_LENGTH, "dl_connected": true,
            "rf_profile_served": true, "rf_profile_bound": true, "rf_channel_known": true,
            "rf_scope": "dm", "rf_dm_intake_allowed": true, "rf_group_allowed": true,
            "rf_intake_owner": true, "rf_delivery_owner": true, "rf_msg_id": "msg-001",
            "rf_ws_mode": true,
        })
        .as_object()
        .expect("object")
        .clone();
        for (key, value) in overrides.as_object().expect("object") {
            base.insert(key.clone(), value.clone());
        }
        QQFacts::from_value(&Value::Object(base))
    }

    #[test]
    fn ws_op_ladder_is_deterministic() {
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_op": 10}))).decision,
            "identify"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_op": 10, "rt_has_session": true}))).decision,
            "resume"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_op": 11}))).reason,
            "heartbeat_ack"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({}))).decision,
            "dispatch"
        );
    }

    #[test]
    fn wildcard_allowlist_and_pairing_chain() {
        assert!(authorization_decision(&facts_with(json!({}))).admitted);
        assert_eq!(
            authorization_decision(&facts_with(json!({
                "az_entries": ["*"], "az_policy": "allowlist"
            })))
            .matched_entry,
            "*"
        );
        assert_eq!(
            authorization_decision(&facts_with(json!({
                "az_scope": "group", "az_chat_id": "group-1"
            })))
            .refusal,
            "group_policy"
        );
    }

    #[test]
    fn mention_strip_and_slash_translation() {
        let mention = command_decision(&facts_with(json!({
            "cm_content": "@Hermes hello", "cm_at_bot_prefix": true
        })));
        assert_eq!(mention.normalized_text, "hello");
        assert!(mention.mention_stripped);
        let slash = command_decision(&facts_with(json!({
            "cm_has_slash": true, "cm_command_id": "approve", "cm_content": "ok"
        })));
        assert_eq!(slash.normalized_text, "/approve ok");
        assert_eq!(slash.message_type, "command");
    }

    #[test]
    fn media_and_refusal_are_fail_closed() {
        assert!(!media_decision(&facts_with(json!({"me_kind": "ark"}))).eligible);
        assert!(
            !media_decision(&facts_with(json!({
                "me_kind": "image", "me_chat_type": "guild", "me_has_source": true
            })))
            .eligible
        );
        let refused = refusal_decision(&facts_with(json!({
            "rf_delivery_owner": false
        })));
        assert!(!refused.allowed);
        assert_eq!(refused.refusal, "wrong_bot_delivery");
        assert_eq!(refused.status, 404);
    }
}
