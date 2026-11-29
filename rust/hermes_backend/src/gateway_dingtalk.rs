// Pure decision core for the DINGTALK platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_dingtalk_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/dingtalk/adapter.py — stream callback ingress, dedupe, user/chat gates,
//     `is_in_at_list` structured mention routing, session-webhook vs AI-Card send, markdown
//     normalization/truncation, scoped credential reads and standalone webhook delivery.
//   * plugins/platforms/dingtalk/inbound.py — pure text/media extraction (@handles are NEVER
//     regex-stripped: they are routing signals, and stripping damages e-mails/SSH URLs).
//   * plugins/platforms/dingtalk/gateway_env.py — env → gateway config bridge and authz keys.
//   * gateway/platforms/webhook.py + gateway/platforms/_shared.py — signature families, the
//     replay window and the constant-time comparison contract (facts only; no HMAC here).
//   * gateway/platforms/helpers.py — MessageDeduplicator TTL/cap semantics.
//   * gateway/platforms/base.py — the explicit AI-Card `REQUIRES_EDIT_FINALIZE` contract.
//   * gateway/AGENTS.md + plugins/AGENTS.md — one identity per event, scoped secret reads,
//     intake-vs-delivery bot and the no-wrong-bot-delivery invariant.
//
// Purity / reuse contract:
//   No dingtalk-stream SDK, httpx, HMAC, network, filesystem, clock, env, config read, secret or
//   process-global state. Every input is an injected fact in `DingTalkFacts`; every output is a
//   serializable verdict. Field names mirror `hermes_contracts::gateway_adapters` (a read-only
//   field-name mirror); this module does not duplicate that catalog. Live wiring (SDK callbacks,
//   token fetch, profile scope binding, HTTP posts and card SDK calls) stays in the host.
//
// Fail-closed rules enforced here:
//   an unbound secondary profile, an unknown chat, an unserved route or a wrong delivery bot
//   refuses; a non-allowlisted group/user, an unpaired DM and a missing session webhook refuse;
//   a replayed or unverifiable signature refuses; no token, secret or webhook URL is ever emitted.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator (adapter.py, inbound.py, _shared.py, helpers.py).
pub const SCHEMA: &str = "hermes-gateway-dingtalk-v1";
pub const MAX_MESSAGE_LENGTH: usize = 20_000;
pub const SESSION_WEBHOOKS_MAX: usize = 500;
pub const DEFAULT_DEDUP_CACHE_SIZE: usize = 1000;
pub const DEFAULT_DEDUP_TTL_MS: i64 = 300_000;
pub const REPLAY_WINDOW_SECONDS: i64 = 300;
pub const WEBHOOK_SAFETY_MARGIN_MS: i64 = 300_000;
pub const DEFAULT_MAX_MEDIA_BYTES: i64 = 20 * 1024 * 1024;
pub const MARKDOWN_TITLE: &str = "Hermes";
pub const WEBHOOK_HOSTS: &[&str] = &["api.dingtalk.com", "oapi.dingtalk.com"];
pub const SIGNATURE_FAMILIES: &[&str] = &["github", "gitlab", "linear", "standard", "v2"];
pub const TRUTHY: &[&str] = &["true", "1", "yes", "on"];
pub const DEFAULT_REQUIRE_MENTION: bool = false;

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

fn contains_static(list: &[&str], needle: &str) -> bool {
    list.contains(&needle)
}

fn intersects(left: &[String], right: &[String]) -> bool {
    left.iter().any(|entry| contains(right, entry))
}

fn lower(values: &[String]) -> Vec<String> {
    values.iter().map(|entry| entry.to_lowercase()).collect()
}

fn sorted_unique(values: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = values.iter().cloned().collect();
    set.into_iter().collect()
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads, no secrets
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub has_message: bool,
    pub has_sender: bool,
    pub sender_id_present: bool,
    pub message_id: String,
    pub chat_id: String,
    pub is_group: bool,
    pub is_in_at_list: bool,
    pub command_text: String,
    pub card_callback_id: String,
    pub card_value_json: String,
    pub callback_handler_registered: bool,
    pub dedup_seen: bool,
    pub loop_ready: bool,
    pub approval_route: bool,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            has_message: boolean(raw, "has_message"),
            has_sender: boolean(raw, "has_sender"),
            sender_id_present: boolean(raw, "sender_id_present"),
            message_id: string(raw, "message_id"),
            chat_id: string(raw, "chat_id"),
            is_group: boolean(raw, "is_group"),
            is_in_at_list: boolean(raw, "is_in_at_list"),
            command_text: string(raw, "command_text"),
            card_callback_id: string(raw, "card_callback_id"),
            card_value_json: string(raw, "card_value_json"),
            callback_handler_registered: boolean(raw, "callback_handler_registered"),
            dedup_seen: boolean(raw, "dedup_seen"),
            loop_ready: boolean(raw, "loop_ready"),
            approval_route: boolean(raw, "approval_route"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignatureFacts {
    pub secret_configured: bool,
    pub insecure_no_auth: bool,
    pub signature_header_present: bool,
    pub signature_family: String,
    pub scheme_pin: String,
    pub scheme_pin_valid: bool,
    pub timestamp_present: bool,
    pub timestamp_parseable: bool,
    pub timestamp_fresh: bool,
    pub signature_matches: bool,
    pub replay_window_s: i64,
}

impl SignatureFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            secret_configured: boolean(raw, "secret_configured"),
            insecure_no_auth: boolean(raw, "insecure_no_auth"),
            signature_header_present: boolean(raw, "signature_header_present"),
            signature_family: string(raw, "signature_family"),
            scheme_pin: string(raw, "scheme_pin"),
            scheme_pin_valid: boolean(raw, "scheme_pin_valid"),
            timestamp_present: boolean(raw, "timestamp_present"),
            timestamp_parseable: boolean(raw, "timestamp_parseable"),
            timestamp_fresh: boolean(raw, "timestamp_fresh"),
            signature_matches: boolean(raw, "signature_matches"),
            replay_window_s: integer(raw, "replay_window_s"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageFacts {
    pub plain_text: String,
    pub msg_type: String,
    pub rich_text_parts: Vec<String>,
    pub text_fallback: String,
    pub self_name: String,
    pub is_in_at_list: bool,
    pub mention_pattern_matched: bool,
    pub media_urls: Vec<String>,
    pub media_types: Vec<String>,
}

impl MessageFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            plain_text: string(raw, "plain_text"),
            msg_type: string(raw, "msg_type"),
            rich_text_parts: strings(raw, "rich_text_parts"),
            text_fallback: string(raw, "text_fallback"),
            self_name: string(raw, "self_name"),
            is_in_at_list: boolean(raw, "is_in_at_list"),
            mention_pattern_matched: boolean(raw, "mention_pattern_matched"),
            media_urls: strings(raw, "media_urls"),
            media_types: strings(raw, "media_types"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthzFacts {
    pub chat_id: String,
    pub chat_known: bool,
    pub profile_bound: bool,
    pub is_secondary: bool,
    pub multiplex_active: bool,
    pub sender_id: String,
    pub sender_staff_id: String,
    pub sender_ids: Vec<String>,
    pub allowed_users: Vec<String>,
    pub allow_all_users: bool,
    pub allowed_chats: Vec<String>,
    pub free_response_chats: Vec<String>,
    pub require_mention: bool,
    pub is_in_at_list: bool,
    pub mention_pattern_matched: bool,
    pub is_group: bool,
    pub paired_users: Vec<String>,
    pub pairing_required: bool,
    pub allowlist_suppresses_pairing: bool,
    pub bot_ids: Vec<String>,
    pub is_bot: bool,
    pub transport_profile: String,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub bot_owner_profile: String,
    pub delivery_profile_override: String,
    pub delivery_adapter_present: bool,
}

impl AuthzFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            chat_id: string(raw, "chat_id"),
            chat_known: boolean(raw, "chat_known"),
            profile_bound: boolean(raw, "profile_bound"),
            is_secondary: boolean(raw, "is_secondary"),
            multiplex_active: boolean(raw, "multiplex_active"),
            sender_id: string(raw, "sender_id"),
            sender_staff_id: string(raw, "sender_staff_id"),
            sender_ids: strings(raw, "sender_ids"),
            allowed_users: strings(raw, "allowed_users"),
            allow_all_users: boolean(raw, "allow_all_users"),
            allowed_chats: strings(raw, "allowed_chats"),
            free_response_chats: strings(raw, "free_response_chats"),
            require_mention: boolean(raw, "require_mention"),
            is_in_at_list: boolean(raw, "is_in_at_list"),
            mention_pattern_matched: boolean(raw, "mention_pattern_matched"),
            is_group: boolean(raw, "is_group"),
            paired_users: strings(raw, "paired_users"),
            pairing_required: boolean(raw, "pairing_required"),
            allowlist_suppresses_pairing: boolean(raw, "allowlist_suppresses_pairing"),
            bot_ids: strings(raw, "bot_ids"),
            is_bot: boolean(raw, "is_bot"),
            transport_profile: string(raw, "transport_profile"),
            route_profile: string(raw, "route_profile"),
            served_profiles: strings(raw, "served_profiles"),
            bot_owner_profile: string(raw, "bot_owner_profile"),
            delivery_profile_override: string(raw, "delivery_profile_override"),
            delivery_adapter_present: boolean(raw, "delivery_adapter_present"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeFacts {
    pub content: String,
    pub card_template_id_present: bool,
    pub card_sdk_available: bool,
    pub current_message_present: bool,
    pub is_final_reply: bool,
    pub prefer_markdown: bool,
    pub standalone_delivery: bool,
    pub max_length: i64,
    pub actions: Vec<String>,
}

impl ShapeFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            content: string(raw, "content"),
            card_template_id_present: boolean(raw, "card_template_id_present"),
            card_sdk_available: boolean(raw, "card_sdk_available"),
            current_message_present: boolean(raw, "current_message_present"),
            is_final_reply: boolean(raw, "is_final_reply"),
            prefer_markdown: boolean(raw, "prefer_markdown"),
            standalone_delivery: boolean(raw, "standalone_delivery"),
            max_length: integer(raw, "max_length"),
            actions: strings(raw, "actions"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFacts {
    pub media_type: String,
    pub download_code_present: bool,
    pub code_resolved: bool,
    pub mime: String,
    pub file_extension: String,
    pub size_bytes: i64,
    pub max_bytes: i64,
    pub robot_sdk_available: bool,
    pub access_token_available: bool,
    pub outbound_local_file: bool,
}

impl MediaFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            media_type: string(raw, "media_type"),
            download_code_present: boolean(raw, "download_code_present"),
            code_resolved: boolean(raw, "code_resolved"),
            mime: string(raw, "mime"),
            file_extension: string(raw, "file_extension"),
            size_bytes: integer(raw, "size_bytes"),
            max_bytes: integer(raw, "max_bytes"),
            robot_sdk_available: boolean(raw, "robot_sdk_available"),
            access_token_available: boolean(raw, "access_token_available"),
            outbound_local_file: boolean(raw, "outbound_local_file"),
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
    pub dedup_hit: bool,
    pub card_callback_id: String,
    pub card_callback_seen: bool,
    pub webhook_cache_order: Vec<String>,
    pub webhook_cache_size: i64,
    pub chat_id: String,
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
            dedup_hit: boolean(raw, "dedup_hit"),
            card_callback_id: string(raw, "card_callback_id"),
            card_callback_seen: boolean(raw, "card_callback_seen"),
            webhook_cache_order: strings(raw, "webhook_cache_order"),
            webhook_cache_size: integer(raw, "webhook_cache_size"),
            chat_id: string(raw, "chat_id"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetFacts {
    pub chat_id: String,
    pub chat_known: bool,
    pub session_webhook_present: bool,
    pub session_webhook_from_metadata: bool,
    pub webhook_host_allowed: bool,
    pub webhook_expired: bool,
    pub http_client_ready: bool,
    pub card_ready: bool,
    pub standalone_delivery: bool,
    pub standalone_webhook_present: bool,
    pub access_token_available: bool,
    pub conversation_id: String,
    pub robot_code_present: bool,
    pub sender_staff_id: String,
    pub delivery_profile: String,
    pub transport_profile: String,
    pub is_final_reply: bool,
}

impl TargetFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            chat_id: string(raw, "chat_id"),
            chat_known: boolean(raw, "chat_known"),
            session_webhook_present: boolean(raw, "session_webhook_present"),
            session_webhook_from_metadata: boolean(raw, "session_webhook_from_metadata"),
            webhook_host_allowed: boolean(raw, "webhook_host_allowed"),
            webhook_expired: boolean(raw, "webhook_expired"),
            http_client_ready: boolean(raw, "http_client_ready"),
            card_ready: boolean(raw, "card_ready"),
            standalone_delivery: boolean(raw, "standalone_delivery"),
            standalone_webhook_present: boolean(raw, "standalone_webhook_present"),
            access_token_available: boolean(raw, "access_token_available"),
            conversation_id: string(raw, "conversation_id"),
            robot_code_present: boolean(raw, "robot_code_present"),
            sender_staff_id: string(raw, "sender_staff_id"),
            delivery_profile: string(raw, "delivery_profile"),
            transport_profile: string(raw, "transport_profile"),
            is_final_reply: boolean(raw, "is_final_reply"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DingTalkFacts {
    pub event: EventFacts,
    pub signature: SignatureFacts,
    pub message: MessageFacts,
    pub authz: AuthzFacts,
    pub shape: ShapeFacts,
    pub media: MediaFacts,
    pub dedup: DedupFacts,
    pub target: TargetFacts,
}

impl DingTalkFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            event: EventFacts::from_value(raw.get("event").unwrap_or(&Value::Null)),
            signature: SignatureFacts::from_value(raw.get("signature").unwrap_or(&Value::Null)),
            message: MessageFacts::from_value(raw.get("message").unwrap_or(&Value::Null)),
            authz: AuthzFacts::from_value(raw.get("authz").unwrap_or(&Value::Null)),
            shape: ShapeFacts::from_value(raw.get("shape").unwrap_or(&Value::Null)),
            media: MediaFacts::from_value(raw.get("media").unwrap_or(&Value::Null)),
            dedup: DedupFacts::from_value(raw.get("dedup").unwrap_or(&Value::Null)),
            target: TargetFacts::from_value(raw.get("target").unwrap_or(&Value::Null)),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts — typed, serializable, deterministic; never a token or secret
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
pub struct SignatureVerdict {
    pub verified: bool,
    pub reason: String,
    pub family: String,
    pub replay_window_s: i64,
    pub required_scheme: String,
    pub no_secret_emitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageVerdict {
    pub text: String,
    pub command: String,
    pub is_command: bool,
    pub effective_type: String,
    pub dropped: bool,
    pub at_preserved: bool,
    pub mention_source: String,
    pub media_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthzVerdict {
    pub admitted: bool,
    pub reason: String,
    pub chat_type: String,
    pub delivery_profile: String,
    pub effective_require_mention: bool,
    pub trigger: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShapeVerdict {
    pub msg_type: String,
    pub reason: String,
    pub text: String,
    pub truncated: bool,
    pub finalized: bool,
    pub title: String,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaVerdict {
    pub eligible: bool,
    pub kind: String,
    pub reason: String,
    pub upload_type: String,
    pub download_required: bool,
    pub local_upload_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupVerdict {
    pub key: String,
    pub duplicate: bool,
    pub reason: String,
    pub evicted: Vec<String>,
    pub retained: Vec<String>,
    pub card_duplicate: bool,
    pub webhook_evicted: Vec<String>,
    pub webhook_retained: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetVerdict {
    pub api: String,
    pub reason: String,
    pub receive_id: String,
    pub receive_id_type: String,
    pub open_space_id: String,
    pub deliver_model: String,
    pub refused: bool,
}

// The top-level decision is a tagged enum; serde flattens it into the verdict as
// {"decision": "accept"|"ignore"|"refuse", "reason": "..."}.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Accept { reason: String },
    Ignore { reason: String },
    Refuse { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DingTalkVerdict {
    pub routing: RoutingVerdict,
    pub signature: SignatureVerdict,
    pub message: MessageVerdict,
    pub authz: AuthzVerdict,
    pub shape: ShapeVerdict,
    pub media: MediaVerdict,
    pub dedup: DedupVerdict,
    pub target: TargetVerdict,
    #[serde(flatten)]
    pub decision: Decision,
    pub no_wrong_bot_delivery: bool,
    pub prompt_cache_stable: bool,
}

// --------------------------------------------------------------------------- //
// Pure transformations
// --------------------------------------------------------------------------- //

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
    let chat_type = if facts.is_group { "group" } else { "dm" };

    match facts.kind.as_str() {
        "text" => {
            verdict.kind = "message".to_string();
            if !facts.has_message || !facts.has_sender || !facts.sender_id_present {
                verdict.drop_reason = "malformed".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "duplicate".to_string();
            } else {
                verdict.message_type = if facts.command_text.starts_with('/') {
                    "command"
                } else {
                    "text"
                }
                .to_string();
                verdict.synthetic_chat_type = chat_type.to_string();
            }
        }
        "image" | "voice" | "file" | "rich_text" => {
            verdict.kind = "message".to_string();
            verdict.action = facts.kind.clone();
            if !facts.has_message || !facts.has_sender || !facts.sender_id_present {
                verdict.drop_reason = "malformed".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "duplicate".to_string();
            } else {
                verdict.message_type = match facts.kind.as_str() {
                    "image" => "photo",
                    "voice" => "voice",
                    "file" => "document",
                    _ => "rich_text",
                }
                .to_string();
                verdict.synthetic_text = facts.message_id.clone();
                verdict.synthetic_chat_type = chat_type.to_string();
            }
        }
        "card_callback" => {
            verdict.kind = "card_callback".to_string();
            verdict.action = "callback".to_string();
            if !facts.callback_handler_registered {
                verdict.drop_reason = "no_handler".to_string();
            } else if facts.card_callback_id.is_empty() {
                verdict.drop_reason = "missing_callback_id".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "card_duplicate".to_string();
            } else if !facts.loop_ready {
                verdict.drop_reason = "loop_not_ready".to_string();
            } else if facts.approval_route {
                verdict.settles_inline = true;
                verdict.synthetic_chat_type = chat_type.to_string();
            } else {
                let tag = if facts.card_value_json.is_empty() {
                    "button"
                } else {
                    facts.card_value_json.as_str()
                };
                verdict.synthetic_text = format!("/card {}", tag);
                verdict.message_type = "command".to_string();
                verdict.synthetic_chat_type = chat_type.to_string();
            }
        }
        "bot_command" => {
            if !facts.is_in_at_list && !facts.command_text.starts_with('/') {
                verdict.drop_reason = "not_addressed".to_string();
            } else {
                verdict.kind = "command".to_string();
                verdict.action = "trigger".to_string();
                verdict.synthetic_text = facts.command_text.clone();
                verdict.message_type = "command".to_string();
                verdict.synthetic_chat_type = chat_type.to_string();
            }
        }
        "system" => {
            verdict.kind = "ignore".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
        _ => {
            verdict.drop_reason = "unknown_event".to_string();
        }
    }
    verdict
}

// webhook.py::_validate_signature — body-only V1 is never accepted; a V2 header commits the
// request to a timestamped scheme with no downgrade. Only booleans are recorded here.
fn scheme_allows(pin: &str, family: &str) -> bool {
    match pin {
        "generic" => family == "v2" || family == "standard",
        "github" => family == "github",
        "gitlab" => family == "gitlab" || family == "standard",
        "linear" => family == "linear",
        _ => false,
    }
}

fn signature_decision(facts: &SignatureFacts) -> SignatureVerdict {
    let mut verdict = SignatureVerdict {
        verified: false,
        reason: String::new(),
        family: facts.signature_family.clone(),
        replay_window_s: facts.replay_window_s,
        required_scheme: if facts.scheme_pin.is_empty() {
            "any".to_string()
        } else {
            facts.scheme_pin.clone()
        },
        no_secret_emitted: true,
    };
    if facts.insecure_no_auth {
        verdict.verified = true;
        verdict.reason = "no_auth_route".to_string();
        return verdict;
    }
    if !facts.secret_configured {
        verdict.reason = "no_secret".to_string();
        return verdict;
    }
    if !facts.signature_header_present {
        verdict.reason = "missing_signature".to_string();
        return verdict;
    }
    if !facts.scheme_pin.is_empty() && !facts.scheme_pin_valid {
        verdict.reason = "invalid_pin".to_string();
        return verdict;
    }
    if facts.signature_family == "v1" {
        verdict.reason = "body_only_replayable".to_string();
        return verdict;
    }
    if !contains_static(SIGNATURE_FAMILIES, &facts.signature_family) {
        verdict.reason = "unknown_family".to_string();
        return verdict;
    }
    if !facts.scheme_pin.is_empty() && !scheme_allows(&facts.scheme_pin, &facts.signature_family) {
        verdict.reason = "pinned_family_mismatch".to_string();
        return verdict;
    }
    if facts.signature_family == "standard" || facts.signature_family == "v2" {
        if !facts.timestamp_present {
            verdict.reason = "missing_timestamp".to_string();
            return verdict;
        }
        if !facts.timestamp_parseable {
            verdict.reason = "bad_timestamp".to_string();
            return verdict;
        }
        if !facts.timestamp_fresh {
            verdict.reason = "stale_timestamp".to_string();
            return verdict;
        }
    }
    if !facts.signature_matches {
        verdict.reason = "bad_signature".to_string();
        return verdict;
    }
    verdict.verified = true;
    verdict.reason = "verified".to_string();
    verdict
}

// inbound.py::extract_text — @handles are routing signals and are preserved verbatim; only the
// bot's own leading @name is projected away to derive a command token.
fn message_decision(facts: &MessageFacts) -> MessageVerdict {
    let rich = facts
        .rich_text_parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let text = if !facts.plain_text.trim().is_empty() {
        facts.plain_text.trim().to_string()
    } else if !rich.trim().is_empty() {
        rich.trim().to_string()
    } else {
        facts.text_fallback.trim().to_string()
    };
    let trimmed = text.trim();
    let mut is_command = trimmed.starts_with('/');
    let mut body = trimmed;
    if !is_command && !facts.self_name.is_empty() {
        let mention = format!("@{}", facts.self_name);
        if let Some(rest) = trimmed.strip_prefix(&mention) {
            let rest = rest.trim();
            if !rest.is_empty() {
                is_command = true;
                body = rest;
            }
        }
    }
    let command = if is_command {
        body.trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string()
    } else {
        String::new()
    };
    let effective_type = if facts.msg_type.is_empty() || facts.msg_type == "text" {
        if is_command { "command" } else { "text" }
    } else {
        facts.msg_type.as_str()
    }
    .to_string();
    let mention_source = if facts.is_in_at_list {
        "structured"
    } else if facts.mention_pattern_matched {
        "wakeword"
    } else {
        "none"
    };
    // Compute before `text` is moved into the verdict: `trimmed` borrows it.
    let dropped = trimmed.is_empty() && facts.media_urls.is_empty();
    MessageVerdict {
        text,
        command,
        is_command,
        effective_type,
        dropped,
        at_preserved: true,
        mention_source: mention_source.to_string(),
        media_count: facts.media_urls.len() as i64,
    }
}

fn authz_decision(facts: &AuthzFacts) -> AuthzVerdict {
    let chat_type = if facts.chat_known && !facts.is_group {
        "dm"
    } else {
        "group"
    }
    .to_string();
    let require_mention = facts.is_group && facts.require_mention;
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
    let refusal = |reason: &str, trigger: &str| AuthzVerdict {
        admitted: false,
        reason: reason.to_string(),
        chat_type: chat_type.clone(),
        delivery_profile: delivery_profile.clone(),
        effective_require_mention: require_mention,
        trigger: trigger.to_string(),
    };

    if facts.is_secondary && facts.multiplex_active && !facts.profile_bound {
        return refusal("unbound_secondary", "none");
    }
    if !facts.chat_known {
        return refusal("unknown_chat", "none");
    }
    if !facts.route_profile.is_empty() && !contains(&facts.served_profiles, &facts.route_profile) {
        return refusal("unserved_profile", "none");
    }
    let sender_ids = lower(&facts.sender_ids);
    if sender_ids.is_empty() {
        return refusal("missing_sender", "none");
    }
    if intersects(&sender_ids, &lower(&facts.bot_ids)) {
        return refusal("self_echo", "none");
    }
    let allowed_users = lower(&facts.allowed_users);
    let allowlist_active = !allowed_users.is_empty() && !contains(&allowed_users, "*");
    let sender_allowed = intersects(&sender_ids, &allowed_users);
    if allowlist_active && !facts.allow_all_users && !sender_allowed {
        return refusal("user_denied", "none");
    }
    if facts.is_group {
        if !facts.allowed_chats.is_empty()
            && (facts.chat_id.is_empty() || !contains(&facts.allowed_chats, &facts.chat_id))
        {
            return refusal("group_not_allowlisted", "none");
        }
        let free = contains(&facts.free_response_chats, &facts.chat_id);
        let addressed = facts.is_in_at_list || facts.mention_pattern_matched;
        if require_mention && !free && !addressed {
            return refusal("group_not_addressed", "none");
        }
        let trigger = if free {
            "free_response"
        } else if facts.is_in_at_list {
            "mention"
        } else if facts.mention_pattern_matched {
            "wakeword"
        } else {
            "require_mention_off"
        };
        if !facts.delivery_adapter_present {
            return refusal("no_delivery_adapter", trigger);
        }
        if wrong_bot {
            return refusal("wrong_bot", trigger);
        }
        return AuthzVerdict {
            admitted: true,
            reason: "admitted".to_string(),
            chat_type: chat_type.clone(),
            delivery_profile: delivery_profile.clone(),
            effective_require_mention: require_mention,
            trigger: trigger.to_string(),
        };
    }

    let paired =
        !facts.paired_users.is_empty() && intersects(&sender_ids, &lower(&facts.paired_users));
    let allowlist_substitutes =
        facts.allowlist_suppresses_pairing && allowlist_active && sender_allowed;
    if facts.pairing_required && !facts.allow_all_users && !paired && !allowlist_substitutes {
        return refusal("dm_not_paired", "none");
    }
    if !facts.delivery_adapter_present {
        return refusal("no_delivery_adapter", "dm");
    }
    if wrong_bot {
        return refusal("wrong_bot", "dm");
    }
    AuthzVerdict {
        admitted: true,
        reason: "admitted".to_string(),
        chat_type: chat_type.clone(),
        delivery_profile: delivery_profile.clone(),
        effective_require_mention: require_mention,
        trigger: "dm".to_string(),
    }
}

fn numbered_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    index > 0
        && index < bytes.len()
        && bytes[index] == b'.'
        && index + 1 < bytes.len()
        && line[index + 1..]
            .chars()
            .next()
            .is_some_and(|character| character.is_whitespace())
}

// adapter.py::_normalize_markdown — blank line before numbered lists, dedented ``` fences.
fn normalize_markdown(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let stripped = line.trim();
        let previous = if index > 0 {
            lines[index - 1].trim()
        } else {
            ""
        };
        if !previous.is_empty() && numbered_line(stripped) && !numbered_line(previous) {
            out.push(String::new());
        }
        if stripped.starts_with("```") {
            out.push(line.trim_start().to_string());
        } else {
            out.push((*line).to_string());
        }
    }
    out.join("\n")
}

fn shape_decision(facts: &ShapeFacts) -> ShapeVerdict {
    let cap = facts.max_length.max(0) as usize;
    let head: String = facts.content.chars().take(cap).collect();
    let truncated = facts.content.chars().count() > cap;
    let actions = sorted_unique(&facts.actions);
    if facts.standalone_delivery {
        return ShapeVerdict {
            msg_type: "text".to_string(),
            reason: "standalone_text".to_string(),
            text: head,
            truncated,
            finalized: false,
            title: String::new(),
            actions,
        };
    }
    if facts.card_template_id_present && facts.card_sdk_available && facts.current_message_present {
        return ShapeVerdict {
            msg_type: "action_card".to_string(),
            reason: "card_ready".to_string(),
            text: head,
            truncated,
            finalized: facts.is_final_reply,
            title: String::new(),
            actions,
        };
    }
    ShapeVerdict {
        msg_type: "markdown".to_string(),
        reason: if facts.prefer_markdown {
            "markdown_preferred"
        } else {
            "session_webhook"
        }
        .to_string(),
        text: normalize_markdown(&head),
        truncated,
        finalized: false,
        title: MARKDOWN_TITLE.to_string(),
        actions,
    }
}

fn media_decision(facts: &MediaFacts) -> MediaVerdict {
    let result = |eligible: bool, kind: &str, reason: &str, upload_type: &str, download: bool| {
        MediaVerdict {
            eligible,
            kind: kind.to_string(),
            reason: reason.to_string(),
            upload_type: upload_type.to_string(),
            download_required: download,
            local_upload_allowed: false,
        }
    };
    if facts.outbound_local_file {
        return result(false, "none", "local_upload_unsupported", "none", false);
    }
    if !facts.download_code_present {
        return result(false, "none", "no_media", "none", false);
    }
    if !facts.robot_sdk_available || !facts.access_token_available {
        return result(false, "none", "no_resolver", "none", false);
    }
    if facts.size_bytes > facts.max_bytes {
        return result(false, "none", "too_large", "none", false);
    }
    let download = !facts.code_resolved;
    match facts.media_type.as_str() {
        "image" | "photo" if facts.mime.starts_with("image/") || facts.file_extension == ".png" => {
            result(true, "photo", "image", "inline_markdown_image", download)
        }
        "image" | "photo" => result(true, "photo", "image", "inline_markdown_image", download),
        "voice" => result(true, "voice", "native_voice_stt", "stt_text", download),
        "audio" => result(true, "audio", "audio_attachment", "stt_text", download),
        "video" => result(true, "video", "video_attachment", "attachment", download),
        "file" | "document" => result(true, "document", "file_attachment", "attachment", download),
        _ => result(false, "none", "unsupported", "none", false),
    }
}

// helpers.py::MessageDeduplicator — TTL first, then oldest-first cap eviction; the session
// webhook cache is a separate 500-entry LRU keyed by chat id.
fn evict_oldest(order: &mut Vec<String>, key: &str, cap: i64, evicted: &mut Vec<String>) {
    if let Some(position) = order.iter().position(|entry| entry == key) {
        let _ = order.remove(position);
    }
    order.push(key.to_string());
    let cap = cap.max(0) as usize;
    while order.len() > cap {
        evicted.push(order.remove(0));
    }
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    let card_duplicate = !facts.card_callback_id.is_empty() && facts.card_callback_seen;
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
            webhook_evicted: Vec::new(),
            webhook_retained: facts.webhook_cache_order.clone(),
        };
    }
    let in_ttl = facts
        .seen_at_ms
        .is_some_and(|seen| facts.ttl_ms <= 0 || facts.now_ms.saturating_sub(seen) < facts.ttl_ms);
    let duplicate = facts.dedup_hit || in_ttl;
    let reason = if facts.dedup_hit {
        "dedup_hit"
    } else if in_ttl {
        "seen_in_ttl"
    } else if facts.seen_at_ms.is_some() {
        "expired"
    } else {
        "new"
    }
    .to_string();
    let mut order = facts.order.clone();
    let mut evicted: Vec<String> = Vec::new();
    evict_oldest(
        &mut order,
        &facts.message_id,
        facts.cache_size,
        &mut evicted,
    );
    let mut webhook_order = facts.webhook_cache_order.clone();
    let mut webhook_evicted: Vec<String> = Vec::new();
    if !facts.chat_id.is_empty() {
        evict_oldest(
            &mut webhook_order,
            &facts.chat_id,
            facts.webhook_cache_size,
            &mut webhook_evicted,
        );
    }
    DedupVerdict {
        key: facts.message_id.clone(),
        duplicate,
        reason,
        evicted,
        retained: order,
        card_duplicate,
        webhook_evicted,
        webhook_retained: webhook_order,
    }
}

fn target_decision(facts: &TargetFacts) -> TargetVerdict {
    let mut verdict = TargetVerdict {
        api: "none".to_string(),
        reason: String::new(),
        receive_id: String::new(),
        receive_id_type: String::new(),
        open_space_id: String::new(),
        deliver_model: String::new(),
        refused: true,
    };
    let wrong_bot = !facts.delivery_profile.is_empty()
        && !facts.transport_profile.is_empty()
        && facts.delivery_profile != facts.transport_profile;
    if !facts.chat_known {
        verdict.reason = "unknown_chat".to_string();
        return verdict;
    }
    if wrong_bot {
        verdict.reason = "wrong_bot".to_string();
        return verdict;
    }
    if facts.standalone_delivery {
        if !facts.standalone_webhook_present {
            verdict.reason = "no_standalone_webhook".to_string();
            return verdict;
        }
        verdict.api = "standalone_webhook".to_string();
        verdict.reason = "static_robot_webhook".to_string();
        verdict.receive_id = facts.chat_id.clone();
        verdict.receive_id_type = "chat_id".to_string();
        verdict.refused = false;
        return verdict;
    }
    if facts.card_ready {
        if !facts.access_token_available {
            verdict.reason = "no_access_token".to_string();
            return verdict;
        }
        if !facts.conversation_id.is_empty() && facts.robot_code_present {
            verdict.open_space_id = format!("dtv1.card//IM_GROUP.{}", facts.conversation_id);
            verdict.deliver_model = "im_group_open_deliver_model".to_string();
        } else if !facts.sender_staff_id.is_empty() {
            verdict.open_space_id = format!("dtv1.card//IM_ROBOT.{}", facts.sender_staff_id);
            verdict.deliver_model = "im_robot_open_deliver_model".to_string();
        } else {
            verdict.reason = "card_missing_space".to_string();
            return verdict;
        }
        verdict.api = "ai_card".to_string();
        verdict.reason = if facts.is_final_reply {
            "card_finalized"
        } else {
            "card_streaming"
        }
        .to_string();
        verdict.receive_id_type = "open_space_id".to_string();
        verdict.refused = false;
        return verdict;
    }
    if !facts.session_webhook_present {
        verdict.reason = "no_session_webhook".to_string();
        return verdict;
    }
    if !facts.webhook_host_allowed {
        verdict.reason = "webhook_host_denied".to_string();
        return verdict;
    }
    if facts.webhook_expired {
        verdict.reason = "webhook_expired".to_string();
        return verdict;
    }
    if !facts.http_client_ready {
        verdict.reason = "no_http_client".to_string();
        return verdict;
    }
    verdict.api = "session_webhook".to_string();
    verdict.reason = if facts.session_webhook_from_metadata {
        "metadata_webhook"
    } else {
        "cached_session_webhook"
    }
    .to_string();
    verdict.receive_id = facts.chat_id.clone();
    verdict.receive_id_type = "chat_id".to_string();
    verdict.refused = false;
    verdict
}

// --------------------------------------------------------------------------- //
// Entry point
// --------------------------------------------------------------------------- //

pub fn decide(facts: &DingTalkFacts) -> DingTalkVerdict {
    let routing = routing_decision(&facts.event);
    let signature = signature_decision(&facts.signature);
    let message = message_decision(&facts.message);
    let authz = authz_decision(&facts.authz);
    let shape = shape_decision(&facts.shape);
    let media = media_decision(&facts.media);
    let dedup = dedup_decision(&facts.dedup);
    let target = target_decision(&facts.target);

    let (name, reason): (&str, String) = if routing.kind == "ignore" {
        ("ignore", "ignored_event".to_string())
    } else if !signature.verified {
        ("refuse", signature.reason.clone())
    } else if !routing.drop_reason.is_empty() {
        ("refuse", routing.drop_reason.clone())
    } else if !authz.admitted {
        ("refuse", authz.reason.clone())
    } else if dedup.duplicate || dedup.card_duplicate {
        (
            "refuse",
            if dedup.duplicate {
                "duplicate".to_string()
            } else {
                "card_duplicate".to_string()
            },
        )
    } else if routing.kind == "message" && message.dropped {
        ("refuse", "empty_message".to_string())
    } else if target.refused {
        ("refuse", target.reason.clone())
    } else if matches!(
        routing.kind.as_str(),
        "message" | "command" | "card_callback"
    ) {
        ("accept", "accepted".to_string())
    } else {
        ("refuse", "unknown_event".to_string())
    };
    let decision = match name {
        "accept" => Decision::Accept { reason },
        "ignore" => Decision::Ignore { reason },
        _ => Decision::Refuse { reason },
    };
    let no_wrong_bot_delivery = !(!facts.authz.delivery_profile_override.is_empty()
        && !facts.authz.transport_profile.is_empty()
        && facts.authz.delivery_profile_override != facts.authz.transport_profile)
        && !(!facts.target.delivery_profile.is_empty()
            && !facts.target.transport_profile.is_empty()
            && facts.target.delivery_profile != facts.target.transport_profile);

    DingTalkVerdict {
        routing,
        signature,
        message,
        authz,
        shape,
        media,
        dedup,
        target,
        decision,
        no_wrong_bot_delivery,
        prompt_cache_stable: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> DingTalkFacts {
        DingTalkFacts::from_value(&json!({
            "event": {
                "kind": "text", "has_message": true, "has_sender": true,
                "sender_id_present": true, "message_id": "mid1", "chat_id": "cid1",
                "is_group": false, "is_in_at_list": false, "command_text": "",
                "card_callback_id": "", "card_value_json": "",
                "callback_handler_registered": false, "dedup_seen": false,
                "loop_ready": true, "approval_route": false
            },
            "signature": {
                "secret_configured": true, "insecure_no_auth": true,
                "signature_header_present": false, "signature_family": "none",
                "scheme_pin": "", "scheme_pin_valid": true, "timestamp_present": false,
                "timestamp_parseable": false, "timestamp_fresh": false,
                "signature_matches": false, "replay_window_s": REPLAY_WINDOW_SECONDS
            },
            "message": {
                "plain_text": "hello", "msg_type": "text", "rich_text_parts": [],
                "text_fallback": "", "self_name": "", "is_in_at_list": false,
                "mention_pattern_matched": false, "media_urls": [], "media_types": []
            },
            "authz": {
                "chat_id": "cid1", "chat_known": true, "profile_bound": true,
                "is_secondary": false, "multiplex_active": false,
                "sender_id": "u1", "sender_staff_id": "s1", "sender_ids": ["u1"],
                "allowed_users": [], "allow_all_users": false, "allowed_chats": [],
                "free_response_chats": [], "require_mention": false,
                "is_in_at_list": false, "mention_pattern_matched": false, "is_group": false,
                "paired_users": [], "pairing_required": false,
                "allowlist_suppresses_pairing": true, "bot_ids": [], "is_bot": false,
                "transport_profile": "default", "route_profile": "",
                "served_profiles": ["default"], "bot_owner_profile": "default",
                "delivery_profile_override": "", "delivery_adapter_present": true
            },
            "shape": {
                "content": "plain answer", "card_template_id_present": false,
                "card_sdk_available": false, "current_message_present": false,
                "is_final_reply": true, "prefer_markdown": false,
                "standalone_delivery": false, "max_length": MAX_MESSAGE_LENGTH as i64,
                "actions": []
            },
            "media": {
                "media_type": "text", "download_code_present": false, "code_resolved": false,
                "mime": "", "file_extension": "", "size_bytes": 0,
                "max_bytes": DEFAULT_MAX_MEDIA_BYTES, "robot_sdk_available": true,
                "access_token_available": true, "outbound_local_file": false
            },
            "dedup": {
                "message_id": "mid1", "seen_at_ms": null, "now_ms": 1_000_000,
                "ttl_ms": DEFAULT_DEDUP_TTL_MS, "cache_size": DEFAULT_DEDUP_CACHE_SIZE as i64,
                "order": [], "dedup_hit": false, "card_callback_id": "",
                "card_callback_seen": false, "webhook_cache_order": [],
                "webhook_cache_size": SESSION_WEBHOOKS_MAX as i64, "chat_id": "cid1"
            },
            "target": {
                "chat_id": "cid1", "chat_known": true, "session_webhook_present": true,
                "session_webhook_from_metadata": false, "webhook_host_allowed": true,
                "webhook_expired": false, "http_client_ready": true, "card_ready": false,
                "standalone_delivery": false, "standalone_webhook_present": false,
                "access_token_available": true, "conversation_id": "cid1",
                "robot_code_present": true, "sender_staff_id": "s1",
                "delivery_profile": "default", "transport_profile": "default",
                "is_final_reply": true
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(
            verdict.decision,
            Decision::Accept {
                reason: "accepted".to_string()
            }
        );
        assert_eq!(verdict.routing.kind, "message");
        assert_eq!(verdict.message.text, "hello");
        assert_eq!(verdict.shape.msg_type, "markdown");
        assert_eq!(verdict.target.api, "session_webhook");
        assert!(verdict.signature.no_secret_emitted);
        assert!(verdict.message.at_preserved);
        assert!(verdict.no_wrong_bot_delivery);
        assert!(verdict.prompt_cache_stable);
    }

    #[test]
    fn at_handles_are_preserved_and_commands_are_projected() {
        let mut facts = base();
        facts.message.plain_text = "@Hermes deploy now".to_string();
        facts.message.self_name = "Hermes".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.message.text, "@Hermes deploy now");
        assert_eq!(verdict.message.command, "deploy");
        assert!(verdict.message.is_command);
        assert_eq!(verdict.message.effective_type, "command");
    }

    #[test]
    fn signature_refusal_precedes_everything() {
        let mut facts = base();
        facts.signature.insecure_no_auth = false;
        facts.signature.secret_configured = true;
        facts.signature.signature_header_present = true;
        facts.signature.signature_family = "v2".to_string();
        facts.signature.timestamp_present = true;
        facts.signature.timestamp_parseable = true;
        facts.signature.timestamp_fresh = false;
        let verdict = decide(&facts);
        assert_eq!(
            verdict.decision,
            Decision::Refuse {
                reason: "stale_timestamp".to_string()
            }
        );
        assert!(verdict.signature.no_secret_emitted);
    }

    #[test]
    fn group_gate_is_fail_closed() {
        let mut facts = base();
        facts.authz.is_group = true;
        facts.authz.require_mention = true;
        facts.authz.allowed_chats = vec!["cid_other".to_string()];
        let verdict = decide(&facts);
        assert_eq!(verdict.authz.reason, "group_not_allowlisted");
        assert_eq!(
            verdict.decision,
            Decision::Refuse {
                reason: "group_not_allowlisted".to_string()
            }
        );
    }

    #[test]
    fn unbound_secondary_and_wrong_bot_refuse() {
        let mut facts = base();
        facts.authz.is_secondary = true;
        facts.authz.multiplex_active = true;
        facts.authz.profile_bound = false;
        assert_eq!(decide(&facts).authz.reason, "unbound_secondary");

        let mut facts = base();
        facts.authz.delivery_profile_override = "satellite".to_string();
        facts.target.delivery_profile = "satellite".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.authz.reason, "wrong_bot");
        assert!(!verdict.no_wrong_bot_delivery);
    }

    #[test]
    fn truncation_and_card_selection_are_deterministic() {
        let mut facts = base();
        facts.shape.content = "x".repeat(MAX_MESSAGE_LENGTH + 3);
        let verdict = decide(&facts);
        assert!(verdict.shape.truncated);
        assert_eq!(verdict.shape.text.chars().count(), MAX_MESSAGE_LENGTH);

        let mut facts = base();
        facts.shape.card_template_id_present = true;
        facts.shape.card_sdk_available = true;
        facts.shape.current_message_present = true;
        assert_eq!(decide(&facts).shape.msg_type, "action_card");
    }

    #[test]
    fn local_uploads_and_large_media_refuse() {
        let mut facts = base();
        facts.media.media_type = "file".to_string();
        facts.media.download_code_present = true;
        facts.media.mime = "application/octet-stream".to_string();
        facts.media.size_bytes = DEFAULT_MAX_MEDIA_BYTES + 1;
        assert_eq!(decide(&facts).media.reason, "too_large");

        let mut facts = base();
        facts.media.outbound_local_file = true;
        assert_eq!(decide(&facts).media.reason, "local_upload_unsupported");
    }

    #[test]
    fn dedupe_evicts_oldest_and_never_emits_a_webhook_url() {
        let mut facts = base();
        facts.dedup.order = vec!["m_old".to_string(), "m_mid".to_string()];
        facts.dedup.cache_size = 2;
        // The current chat id must be absent from the cache: re-inserting an existing key
        // only reorders it, so oldest-first eviction happens for a newly seen chat id.
        facts.dedup.webhook_cache_order = vec!["c_old".to_string(), "c_mid".to_string()];
        facts.dedup.webhook_cache_size = 2;
        let verdict = decide(&facts);
        assert_eq!(verdict.dedup.evicted, vec!["m_old".to_string()]);
        assert_eq!(verdict.dedup.webhook_evicted, vec!["c_old".to_string()]);
        let serialized = serde_json::to_string(&verdict).expect("serializes");
        assert!(!serialized.contains("access_token"));
        assert!(!serialized.contains("https://"));
    }
}
