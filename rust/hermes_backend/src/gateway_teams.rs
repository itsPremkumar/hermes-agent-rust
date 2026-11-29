// Pure decision core for the Microsoft Teams platform adapter (Bot Framework activities, Adaptive
// Card approvals, Graph change-notification ingress and the meeting-summary pipeline).
// This is a decision core, not a transport, an HTTP server, a crypto engine, a Graph client or a
// delivery mechanism. Every verdict is a verbatim mirror of a real Python fact-derivation over
// *injected* facts:
//
// * activity_decision — plugins/platforms/teams/adapter.py::_on_message and _activity_mentions_bot:
//   ``28:<app id>`` bot-id canonicalization, self-message drop, activity-id dedup, require-mention
//   gate, ``<at>`` stripping, chat-type map and the document>image>video>audio media precedence.
// * webhook_decision — gateway/platforms/msgraph_webhook.py::source-IP / validation-token / body cap
//   / clientState / resource-prefix gates and the accepted|duplicate|auth|other -> 202|403|400|413
//   ladder, with receipt dedupe and ``msgraph:<subscription>`` chat identity.
// * authorization_decision — TEAMS_ALLOWED_USERS / TEAMS_ALLOW_ALL_USERS, the card-action default
//   deny, the True-only sender authorization result, fail-closed scoped env reads and the Bot
//   Framework service-host + conversation-id charset guards.
// * card_decision — AdaptiveCard invoke shape vs text invoke message, the 1.4 card version, the
//   2000-char command preview budget and the approval block ladder.
// * meeting_decision — teams_pipeline/store.py receipt keys, pipeline.py meeting-id fallback ladder
//   and terminal/active job suppression, and meetings.py preferred-transcript ordering.
// * media_decision — adapter._cache_attachment skip/download/bearer ladder and the 128 MiB inbound
//   media cap from gateway/platforms/base.py.
// * identity_decision — conversation/activity reply-root identity, Graph webhook receipt identity and
//   the pipeline job identity; only own sent activity ids are valid reply anchors.
// * delivery_decision — summary_writer.py outgoing-webhook vs Graph chat/channel target resolution,
//   already-delivered resend suppression and markdown chunking.
// * refusal_decision — gateway/AGENTS.md one-identity / intake-vs-delivery / fail-closed multiplex
//   ladder: unbound or parked profile, profile mismatch, unknown chat, wrong bot, unsafe endpoint.
//
// Constants are pinned by the fixture schema and re-read from the real sources by
// migration/gen_gateway_teams_fixtures.py. Nothing here reads a clock, env var, config, filesystem or
// profile scope, mints randomness, opens a socket or writes to ~/.hermes. No token, webhook URL or
// secret marker is ever copied into a verdict.
//
// Fixtures: migration/fixtures/gateway_teams.json (generator
// migration/gen_gateway_teams_fixtures.py, freshness guard migration/test_gateway_teams_parity.py).

use serde::{Deserialize, Serialize};
use serde_json::Value;

// --------------------------------------------------------------------------- #
// Pinned constants (mirrors of the ast-read Python sources)
// --------------------------------------------------------------------------- #

pub const TEAMS_PORT: i64 = 3978;
pub const TEAMS_MAX_BODY_BYTES: i64 = 1_048_576;
pub const TEAMS_WEBHOOK_PATH: &str = "/api/messages";
pub const TEAMS_SERVICE_URL: &str = "https://smba.trafficmanager.net/teams/";
pub const TEAMS_SERVICE_HOSTS: [&str; 2] = [
    "smba.infra.gov.teams.microsoft.us",
    "smba.trafficmanager.net",
];
pub const TEAMS_CONV_ID_PATTERN: &str = "re.compile(r\"^[A-Za-z0-9:@\\-_.]+$\")";
pub const TEAMS_BF_TOKEN_SCOPE: &str = "https://api.botframework.com/.default";
pub const TEAMS_MAX_MESSAGE_LENGTH: i64 = 28000;
pub const TEAMS_EA_CMD_BUDGET: i64 = 2000;
pub const TEAMS_EA_PREVIEWS_KEPT: i64 = 256;
pub const CARD_VERSION: &str = "1.4";
pub const CARD_TRUNCATE_SUFFIX: &str = "...";
pub const TEAMS_CHAT_TYPES: [(&str, &str); 3] = [
    ("personal", "dm"),
    ("groupChat", "group"),
    ("channel", "channel"),
];
pub const TEAMS_APPROVAL_CHOICES: [(&str, &str); 4] = [
    ("approve_once", "once"),
    ("approve_session", "session"),
    ("approve_always", "always"),
    ("deny", "deny"),
];
// First match wins: document outranks image/video/audio for mixed attachments.
pub const TEAMS_MEDIA_PRECEDENCE: [(&str, &str); 4] = [
    ("document", "document"),
    ("image", "photo"),
    ("video", "video"),
    ("audio", "audio"),
];

pub const GRAPH_DEFAULT_PORT: i64 = 8646;
pub const GRAPH_WEBHOOK_PATH: &str = "/msgraph/webhook";
pub const GRAPH_MAX_SEEN_RECEIPTS: i64 = 5000;
pub const GRAPH_MAX_BODY_BYTES: i64 = 1_048_576;
pub const GRAPH_SCOPE: &str = "https://graph.microsoft.com/.default";
pub const GRAPH_AUTHORITY_URL: &str = "https://login.microsoftonline.com";
pub const GRAPH_TOKEN_SKEW_SECONDS: i64 = 120;
pub const GRAPH_REQUIRED_ENV: [&str; 3] = [
    "MSGRAPH_TENANT_ID",
    "MSGRAPH_CLIENT_ID",
    "MSGRAPH_CLIENT_SECRET",
];

pub const MEETING_RESOURCE_SENTINELS: [&str; 4] = [
    "getallrecordings",
    "getalltranscripts",
    "recordings",
    "transcripts",
];
pub const PIPELINE_TRANSCRIPT_MIN_CHARS: i64 = 80;
pub const PIPELINE_TERMINAL_STATES: [&str; 3] = ["completed", "failed", "retry_scheduled"];
pub const PIPELINE_ACTIVE_STATES: [&str; 9] = [
    "downloading_recording",
    "fetching_transcript",
    "received",
    "resolving_meeting",
    "sending_teams",
    "summarizing",
    "transcribing_audio",
    "writing_linear",
    "writing_notion",
];

pub const BASE_INBOUND_MEDIA_MAX_BYTES: i64 = 128 * 1024 * 1024;
pub const BASE_TRUTHY: [&str; 4] = ["1", "on", "true", "yes"];
pub const BASE_MEDIA_KIND_KEYS: [&str; 4] = ["audio", "file", "image", "video"];
pub const BASE_TRUNCATE_DEFAULT: i64 = 4096;
pub const ALLOW_ALL_TRUTHY: [&str; 3] = ["1", "true", "yes"];
pub const REQUIRE_MENTION_FALSY: [&str; 4] = ["false", "0", "no", "off"];
pub const SKIPPED_CONTENT_TYPES: [&str; 2] = ["text/html", "text/plain"];
pub const CARD_CONTENT_PREFIX: &str = "application/vnd.microsoft.card";
pub const SHAREPOINT_CONTENT_TYPE: &str = "application/vnd.microsoft.teams.file.download.info";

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
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn bools(raw: &Value, key: &str) -> Vec<bool> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_bool).collect())
        .unwrap_or_default()
}

// --------------------------------------------------------------------------- #
// One injected fact bundle (no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayFacts {
    pub secret_marker: String,

    // activity routing
    pub ac_sender_is_bot: bool,
    pub ac_is_duplicate: bool,
    pub ac_conversation_type: String,
    pub ac_require_mention: bool,
    pub ac_mentions_bot: bool,
    pub ac_reply_to_own: bool,
    pub ac_has_at_tag: bool,
    pub ac_text: String,
    pub ac_media_kinds: Vec<String>,
    pub ac_sender_authorized: bool,
    pub ac_has_attachments: bool,

    // Graph webhook ingress
    pub wh_source_ok: bool,
    pub wh_validation_token: String,
    pub wh_body_bytes: i64,
    pub wh_body_cap: i64,
    pub wh_body_valid_json: bool,
    pub wh_has_value_list: bool,
    pub wh_resource: String,
    pub wh_accepted_resources: Vec<String>,
    pub wh_client_state_valid: bool,
    pub wh_receipt_id: String,
    pub wh_scheduler_bound: bool,
    pub wh_is_duplicate: bool,
    pub wh_subscription_id: String,

    // authorization + endpoint safety
    pub az_scoped_read_ok: bool,
    pub az_is_card_action: bool,
    pub az_allow_all: bool,
    pub az_allowed_csv: String,
    pub az_clicker_id: String,
    pub az_principal_present: bool,
    pub az_actor_ok: bool,
    pub az_check_endpoint: bool,
    pub az_service_url: String,
    pub az_service_hosts: Vec<String>,
    pub az_conv_id: String,
    pub az_chat_type: String,

    // Adaptive Card vs text shape
    pub cd_action: String,
    pub cd_has_session_key: bool,
    pub cd_allowed: bool,
    pub cd_choice_known: bool,
    pub cd_actor_refused: bool,
    pub cd_command: String,
    pub cd_denial_text: String,
    pub cd_preview_budget: i64,
    pub cd_expired: bool,
    pub cd_smart_denied: bool,

    // meeting resource + artifact decision
    pub mt_parsed_meeting_id: String,
    pub mt_parsed_organizer: String,
    pub mt_parsed_transcript_id: String,
    pub mt_parsed_recording_id: String,
    pub mt_flat_meeting_id: String,
    pub mt_resource_data_id: String,
    pub mt_odata_type: String,
    pub mt_receipt_key: String,
    pub mt_resource_is_artifact: bool,
    pub mt_looks_like_transcript: bool,
    pub mt_meeting_id_looks_transcript: bool,
    pub mt_artifact_types: Vec<String>,
    pub mt_artifact_ids: Vec<String>,
    pub mt_artifact_completed: Vec<bool>,
    pub mt_artifact_download: Vec<bool>,
    pub mt_artifact_stamps: Vec<String>,
    pub mt_transcript_chars: i64,
    pub mt_transcript_min_chars: i64,
    pub mt_transcript_required: bool,
    pub mt_fallback_enabled: bool,
    pub mt_existing_job: bool,

    // attachment eligibility
    pub md_content_type: String,
    pub md_has_content_url: bool,
    pub md_is_sharepoint: bool,
    pub md_has_download_url: bool,
    pub md_connector_url: bool,
    pub md_cache_ok: bool,
    pub md_size: i64,
    pub md_media_cap: i64,
    pub md_kind: String,

    // reply-root / dedupe identity
    pub id_platform: String,
    pub id_conv_id: String,
    pub id_activity_id: String,
    pub id_reply_to_id: String,
    pub id_sent_ids: Vec<String>,
    pub id_subscription_id: String,
    pub id_receipt_key: String,
    pub id_receipt_hash: String,
    pub id_job_id: String,
    pub id_owner_prefix: String,
    pub id_is_duplicate: bool,

    // outbound target resolution
    pub dv_mode: String,
    pub dv_webhook_url: String,
    pub dv_chat_id: String,
    pub dv_team_id: String,
    pub dv_channel_id: String,
    pub dv_existing_record: bool,
    pub dv_force_resend: bool,
    pub dv_reply_to: String,
    pub dv_chars: i64,
    pub dv_max_message_length: i64,
    pub dv_notify: bool,

    // fail-closed refusal
    pub rf_chat_known: bool,
    pub rf_profile_served: bool,
    pub rf_profile_bound: bool,
    pub rf_parked: bool,
    pub rf_delivery_owner: bool,
    pub rf_service_url_ok: bool,
    pub rf_reply_root_present: bool,
}

impl GatewayFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            secret_marker: s(raw, "secret_marker"),
            ac_sender_is_bot: b(raw, "ac_sender_is_bot"),
            ac_is_duplicate: b(raw, "ac_is_duplicate"),
            ac_conversation_type: s(raw, "ac_conversation_type"),
            ac_require_mention: b(raw, "ac_require_mention"),
            ac_mentions_bot: b(raw, "ac_mentions_bot"),
            ac_reply_to_own: b(raw, "ac_reply_to_own"),
            ac_has_at_tag: b(raw, "ac_has_at_tag"),
            ac_text: s(raw, "ac_text"),
            ac_media_kinds: strings(raw, "ac_media_kinds"),
            ac_sender_authorized: b(raw, "ac_sender_authorized"),
            ac_has_attachments: b(raw, "ac_has_attachments"),
            wh_source_ok: b(raw, "wh_source_ok"),
            wh_validation_token: s(raw, "wh_validation_token"),
            wh_body_bytes: i64v(raw, "wh_body_bytes"),
            wh_body_cap: i64v(raw, "wh_body_cap"),
            wh_body_valid_json: b(raw, "wh_body_valid_json"),
            wh_has_value_list: b(raw, "wh_has_value_list"),
            wh_resource: s(raw, "wh_resource"),
            wh_accepted_resources: strings(raw, "wh_accepted_resources"),
            wh_client_state_valid: b(raw, "wh_client_state_valid"),
            wh_receipt_id: s(raw, "wh_receipt_id"),
            wh_scheduler_bound: b(raw, "wh_scheduler_bound"),
            wh_is_duplicate: b(raw, "wh_is_duplicate"),
            wh_subscription_id: s(raw, "wh_subscription_id"),
            az_scoped_read_ok: b(raw, "az_scoped_read_ok"),
            az_is_card_action: b(raw, "az_is_card_action"),
            az_allow_all: b(raw, "az_allow_all"),
            az_allowed_csv: s(raw, "az_allowed_csv"),
            az_clicker_id: s(raw, "az_clicker_id"),
            az_principal_present: b(raw, "az_principal_present"),
            az_actor_ok: b(raw, "az_actor_ok"),
            az_check_endpoint: b(raw, "az_check_endpoint"),
            az_service_url: s(raw, "az_service_url"),
            az_service_hosts: strings(raw, "az_service_hosts"),
            az_conv_id: s(raw, "az_conv_id"),
            az_chat_type: s(raw, "az_chat_type"),
            cd_action: s(raw, "cd_action"),
            cd_has_session_key: b(raw, "cd_has_session_key"),
            cd_allowed: b(raw, "cd_allowed"),
            cd_choice_known: b(raw, "cd_choice_known"),
            cd_actor_refused: b(raw, "cd_actor_refused"),
            cd_command: s(raw, "cd_command"),
            cd_denial_text: s(raw, "cd_denial_text"),
            cd_preview_budget: i64v(raw, "cd_preview_budget"),
            cd_expired: b(raw, "cd_expired"),
            cd_smart_denied: b(raw, "cd_smart_denied"),
            mt_parsed_meeting_id: s(raw, "mt_parsed_meeting_id"),
            mt_parsed_organizer: s(raw, "mt_parsed_organizer"),
            mt_parsed_transcript_id: s(raw, "mt_parsed_transcript_id"),
            mt_parsed_recording_id: s(raw, "mt_parsed_recording_id"),
            mt_flat_meeting_id: s(raw, "mt_flat_meeting_id"),
            mt_resource_data_id: s(raw, "mt_resource_data_id"),
            mt_odata_type: s(raw, "mt_odata_type"),
            mt_receipt_key: s(raw, "mt_receipt_key"),
            mt_resource_is_artifact: b(raw, "mt_resource_is_artifact"),
            mt_looks_like_transcript: b(raw, "mt_looks_like_transcript"),
            mt_meeting_id_looks_transcript: b(raw, "mt_meeting_id_looks_transcript"),
            mt_artifact_types: strings(raw, "mt_artifact_types"),
            mt_artifact_ids: strings(raw, "mt_artifact_ids"),
            mt_artifact_completed: bools(raw, "mt_artifact_completed"),
            mt_artifact_download: bools(raw, "mt_artifact_download"),
            mt_artifact_stamps: strings(raw, "mt_artifact_stamps"),
            mt_transcript_chars: i64v(raw, "mt_transcript_chars"),
            mt_transcript_min_chars: i64v(raw, "mt_transcript_min_chars"),
            mt_transcript_required: b(raw, "mt_transcript_required"),
            mt_fallback_enabled: b(raw, "mt_fallback_enabled"),
            mt_existing_job: b(raw, "mt_existing_job"),
            md_content_type: s(raw, "md_content_type"),
            md_has_content_url: b(raw, "md_has_content_url"),
            md_is_sharepoint: b(raw, "md_is_sharepoint"),
            md_has_download_url: b(raw, "md_has_download_url"),
            md_connector_url: b(raw, "md_connector_url"),
            md_cache_ok: b(raw, "md_cache_ok"),
            md_size: i64v(raw, "md_size"),
            md_media_cap: i64v(raw, "md_media_cap"),
            md_kind: s(raw, "md_kind"),
            id_platform: s(raw, "id_platform"),
            id_conv_id: s(raw, "id_conv_id"),
            id_activity_id: s(raw, "id_activity_id"),
            id_reply_to_id: s(raw, "id_reply_to_id"),
            id_sent_ids: strings(raw, "id_sent_ids"),
            id_subscription_id: s(raw, "id_subscription_id"),
            id_receipt_key: s(raw, "id_receipt_key"),
            id_receipt_hash: s(raw, "id_receipt_hash"),
            id_job_id: s(raw, "id_job_id"),
            id_owner_prefix: s(raw, "id_owner_prefix"),
            id_is_duplicate: b(raw, "id_is_duplicate"),
            dv_mode: s(raw, "dv_mode"),
            dv_webhook_url: s(raw, "dv_webhook_url"),
            dv_chat_id: s(raw, "dv_chat_id"),
            dv_team_id: s(raw, "dv_team_id"),
            dv_channel_id: s(raw, "dv_channel_id"),
            dv_existing_record: b(raw, "dv_existing_record"),
            dv_force_resend: b(raw, "dv_force_resend"),
            dv_reply_to: s(raw, "dv_reply_to"),
            dv_chars: i64v(raw, "dv_chars"),
            dv_max_message_length: i64v(raw, "dv_max_message_length"),
            dv_notify: b(raw, "dv_notify"),
            rf_chat_known: b(raw, "rf_chat_known"),
            rf_profile_served: b(raw, "rf_profile_served"),
            rf_profile_bound: b(raw, "rf_profile_bound"),
            rf_parked: b(raw, "rf_parked"),
            rf_delivery_owner: b(raw, "rf_delivery_owner"),
            rf_service_url_ok: b(raw, "rf_service_url_ok"),
            rf_reply_root_present: b(raw, "rf_reply_root_present"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (kind is the serde internal tag; field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActivityVerdict {
    pub decision: String,
    pub chat_type: String,
    pub reason: String,
    pub message_type: String,
    pub text: String,
    pub attachments_eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebhookVerdict {
    pub classification: String,
    pub status: i64,
    pub reason: String,
    pub receipt_key: String,
    pub chat_id: String,
    pub suppressed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuthorizationVerdict {
    pub admitted: bool,
    pub refusal: String,
    pub scope: String,
    pub matched_entry: String,
    pub endpoint_ok: bool,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CardVerdict {
    pub shape: String,
    pub text: String,
    pub card_version: String,
    pub blocks: i64,
    pub truncated: bool,
    pub reason: String,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MeetingVerdict {
    pub meeting_id: String,
    pub organizer_user_id: String,
    pub receipt_key: String,
    pub transcript_id: String,
    pub recording_id: String,
    pub strategy: String,
    pub artifact_id: String,
    pub action: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaVerdict {
    pub eligible: bool,
    pub media_type: String,
    pub reason: String,
    pub bearer_required: bool,
    pub within_cap: bool,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentityVerdict {
    pub key: String,
    pub dedupe_key: String,
    pub reply_root: String,
    pub session_chat_id: String,
    pub duplicate: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeliveryVerdict {
    pub decision: String,
    pub mode: String,
    pub target_type: String,
    pub path: String,
    pub chunks: i64,
    pub notify: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefusalVerdict {
    pub allowed: bool,
    pub refusal: String,
    pub status: i64,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GatewayVerdict {
    Activity(ActivityVerdict),
    Webhook(WebhookVerdict),
    Authorization(AuthorizationVerdict),
    Card(CardVerdict),
    Meeting(MeetingVerdict),
    Media(MediaVerdict),
    Identity(IdentityVerdict),
    Delivery(DeliveryVerdict),
    Refusal(RefusalVerdict),
}

// --------------------------------------------------------------------------- #
// Pure helpers
// --------------------------------------------------------------------------- #

fn starts_at(chars: &[char], at: usize, needle: [char; 4]) -> bool {
    at + 4 <= chars.len() && chars[at..at + 4] == needle
}

fn find_at_close(chars: &[char], start: usize) -> Option<usize> {
    let mut j = start;
    while j + 5 <= chars.len() {
        if chars[j] == '<' {
            return if chars[j..j + 5] == ['<', '/', 'a', 't', '>'] {
                Some(j)
            } else {
                None
            };
        }
        j += 1;
    }
    None
}

// Pure mirror of re.sub(r"<at>[^<]*</at>\s*", "", text).strip().
fn strip_at_tags(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if starts_at(&chars, i, ['<', 'a', 't', '>']) {
            if let Some(close) = find_at_close(&chars, i + 4) {
                i = close + 5;
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_owned()
}

fn chat_type(raw: &str) -> &'static str {
    TEAMS_CHAT_TYPES
        .iter()
        .find(|(name, _)| *name == raw)
        .map(|(_, value)| *value)
        .unwrap_or("dm")
}

fn media_type(kinds: &[String]) -> &'static str {
    TEAMS_MEDIA_PRECEDENCE
        .iter()
        .find(|(kind, _)| kinds.iter().any(|item| item.as_str() == *kind))
        .map(|(_, value)| *value)
        .unwrap_or("text")
}

fn resource_accepted(resource: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    let trimmed = resource.trim().trim_matches('/');
    for pattern in patterns {
        let mut candidate = pattern.trim().trim_matches('/');
        if let Some(head) = candidate.strip_suffix('*') {
            candidate = head.trim_end_matches('/');
        }
        if !candidate.is_empty()
            && (trimmed == candidate || trimmed.starts_with(&format!("{}/", candidate)))
        {
            return true;
        }
    }
    false
}

fn conv_id_ok(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii() && (ch.is_ascii_alphanumeric() || ":@-_.".contains(ch)))
}

fn service_url_ok(url: &str, hosts: &[String]) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = authority
        .split(':')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    hosts.iter().any(|allowed| allowed == &host)
}

fn allowed_ids(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn truncate_preview(text: &str, budget: i64) -> (String, bool) {
    if (text.chars().count() as i64) > budget {
        let head: String = text.chars().take(budget.max(0) as usize).collect();
        (format!("{}{}", head, CARD_TRUNCATE_SUFFIX), true)
    } else {
        (text.to_owned(), false)
    }
}

fn url_quote(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", *byte));
        }
    }
    out
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

// adapter._on_message: bot self-loop, activity dedup, the require-mention gate, <at> stripping and
// the sender-authorized-only attachment fetch with document>image>video>audio message type.
pub fn activity_decision(facts: &GatewayFacts) -> ActivityVerdict {
    let mut decision = String::from("process");
    let mut reason = String::new();
    let kind = chat_type(&facts.ac_conversation_type);
    if facts.ac_sender_is_bot {
        decision = String::from("drop");
        reason = String::from("bot_loop");
    } else if facts.ac_is_duplicate {
        decision = String::from("drop");
        reason = String::from("duplicate");
    } else if facts.ac_require_mention
        && kind != "dm"
        && !facts.ac_mentions_bot
        && !facts.ac_reply_to_own
    {
        decision = String::from("drop");
        reason = String::from("mention_required");
    }
    let text = if facts.ac_has_at_tag {
        strip_at_tags(&facts.ac_text)
    } else {
        facts.ac_text.clone()
    };
    let attachments_eligible = facts.ac_has_attachments && facts.ac_sender_authorized;
    let effective: Vec<String> = if attachments_eligible {
        facts.ac_media_kinds.clone()
    } else {
        Vec::new()
    };
    ActivityVerdict {
        decision,
        chat_type: String::from(kind),
        reason,
        message_type: String::from(media_type(&effective)),
        text,
        attachments_eligible,
    }
}

// msgraph_webhook._handle_notification / _ingest_notification: source-IP, validation echo, body cap,
// JSON shape, resource prefix, clientState, receipt dedupe then the batch status ladder.
pub fn webhook_decision(facts: &GatewayFacts) -> WebhookVerdict {
    let mut classification = String::from("other");
    let mut status = 200i64;
    let reason: String;
    let mut suppressed = false;
    let explicit = facts.wh_receipt_id.trim();
    let receipt_key = if explicit.is_empty() {
        String::new()
    } else {
        format!("id:{}", explicit)
    };
    let subscription = {
        let trimmed = facts.wh_subscription_id.trim();
        if trimmed.is_empty() {
            "unknown"
        } else {
            trimmed
        }
    };

    if !facts.wh_source_ok {
        reason = String::from("source_not_allowed");
        status = 403;
    } else if !facts.wh_validation_token.is_empty() {
        reason = String::from("validation_echo");
    } else if facts.wh_body_bytes > facts.wh_body_cap {
        reason = String::from("payload_too_large");
        status = 413;
    } else if !facts.wh_body_valid_json {
        reason = String::from("invalid_json");
        status = 400;
    } else if !facts.wh_has_value_list {
        reason = String::from("missing_value_list");
        status = 400;
    } else if !resource_accepted(&facts.wh_resource, &facts.wh_accepted_resources) {
        reason = String::from("resource_not_accepted");
        status = 400;
    } else if !facts.wh_client_state_valid {
        classification = String::from("auth");
        reason = String::from("client_state_mismatch");
        status = 403;
    } else if facts.wh_scheduler_bound && facts.wh_is_duplicate {
        classification = String::from("duplicate");
        reason = String::from("receipt_seen");
        status = 202;
        suppressed = true;
    } else {
        classification = String::from("accepted");
        reason = String::from("notified");
        status = 202;
    }

    WebhookVerdict {
        classification,
        status,
        reason,
        receipt_key,
        chat_id: format!("msgraph:{}", subscription),
        suppressed,
    }
}

// adapter._card_action_denied + base._is_sender_authorized: the card-action default deny, the
// True-only authorization result, fail-closed scoped reads and the outbound endpoint guards.
pub fn authorization_decision(facts: &GatewayFacts) -> AuthorizationVerdict {
    let mut admitted = false;
    let mut refusal = String::new();
    let mut matched = String::new();
    let scope = if facts.az_is_card_action {
        String::from("card_action")
    } else {
        let trimmed = facts.az_chat_type.trim();
        if trimmed.is_empty() {
            String::from("dm")
        } else {
            trimmed.to_ascii_lowercase()
        }
    };
    let ids = allowed_ids(&facts.az_allowed_csv);
    let clicker = facts.az_clicker_id.trim();

    if !facts.az_scoped_read_ok {
        refusal = String::from("unscoped_profile_env");
    } else if facts.az_is_card_action {
        if facts.az_allow_all {
            admitted = true;
            matched = String::from("allow_all");
        } else if facts.az_allowed_csv.trim().is_empty() {
            refusal = String::from("allowlist_required");
        } else if !facts.az_actor_ok {
            refusal = String::from("actor_mismatch");
        } else if ids.iter().any(|item| item.as_str() == "*") {
            admitted = true;
            matched = String::from("allowlist_wildcard");
        } else if ids.iter().any(|item| item.as_str() == clicker) {
            admitted = true;
            matched = String::from("allowlist");
        } else {
            refusal = String::from("clicker_not_allowed");
        }
    } else if !facts.az_principal_present {
        refusal = String::from("blank_principal");
    } else if facts.az_allow_all {
        admitted = true;
        matched = String::from("allow_all");
    } else if !ids.is_empty() {
        if ids
            .iter()
            .any(|item| item.as_str() == clicker || item.as_str() == "*")
        {
            admitted = true;
            matched = String::from("allowlist");
        } else {
            refusal = String::from("sender_not_allowed");
        }
    } else {
        admitted = true;
        matched = String::from("trust_unknown");
    }

    let endpoint_ok = service_url_ok(&facts.az_service_url, &facts.az_service_hosts)
        && conv_id_ok(&facts.az_conv_id);
    if admitted && facts.az_check_endpoint && !endpoint_ok {
        admitted = false;
        matched.clear();
        refusal = String::from("unsafe_endpoint");
    }
    AuthorizationVerdict {
        admitted,
        refusal,
        scope,
        matched_entry: matched,
        endpoint_ok,
        status: if admitted { 200 } else { 403 },
    }
}

// adapter._invoke_message / _invoke_card / _approval_body: text invoke for a rejected action, the
// versioned Adaptive Card for a live or expired approval, with the bounded command preview.
pub fn card_decision(facts: &GatewayFacts) -> CardVerdict {
    let mut shape = String::from("text");
    let mut text = facts.cd_denial_text.clone();
    let mut blocks = 0i64;
    let reason: String;
    let (preview, truncated) = truncate_preview(&facts.cd_command, facts.cd_preview_budget);

    if !facts.cd_has_session_key || facts.cd_action.is_empty() {
        reason = String::from("unknown_action");
    } else if !facts.cd_allowed {
        reason = String::from("not_authorized");
    } else if !facts.cd_choice_known {
        reason = String::from("unknown_action");
    } else if facts.cd_actor_refused {
        reason = String::from("actor_mismatch");
    } else {
        shape = String::from("card");
        blocks = 4; // header + fenced command + reason + resolved/expired line
        if facts.cd_smart_denied {
            blocks += 1;
        }
        reason = if facts.cd_expired {
            String::from("expired")
        } else {
            String::from("resolved")
        };
        text = preview;
    }

    CardVerdict {
        shape,
        text,
        card_version: String::from(CARD_VERSION),
        blocks,
        truncated,
        reason,
        status: 200,
    }
}

// teams_pipeline receipt key, meeting-id fallback ladder and preferred-transcript selection.
pub fn meeting_decision(facts: &GatewayFacts) -> MeetingVerdict {
    let mut meeting_id = if !facts.mt_parsed_meeting_id.is_empty() {
        facts.mt_parsed_meeting_id.trim().to_owned()
    } else {
        facts.mt_flat_meeting_id.trim().to_owned()
    };
    let mut transcript = facts.mt_parsed_transcript_id.trim().to_owned();
    let recording = facts.mt_parsed_recording_id.trim().to_owned();
    let resource_id = facts.mt_resource_data_id.trim();

    if !resource_id.is_empty() && !facts.mt_resource_is_artifact && meeting_id.is_empty() {
        meeting_id = resource_id.to_owned();
    } else if !resource_id.is_empty() && transcript.is_empty() && facts.mt_looks_like_transcript {
        transcript = resource_id.to_owned();
    }
    if meeting_id.is_empty() {
        meeting_id = if !transcript.is_empty() {
            transcript.clone()
        } else if !recording.is_empty() {
            recording.clone()
        } else {
            facts.mt_receipt_key.trim().to_owned()
        };
    }

    let mut action = String::from("run");
    let mut strategy = String::new();
    let mut artifact_id = String::new();
    let reason: String;
    if facts.mt_existing_job {
        action = String::from("suppress");
        reason = String::from("existing_job");
    } else if facts.mt_meeting_id_looks_transcript {
        action = String::from("reject");
        reason = String::from("transcript_id_as_meeting");
    } else {
        let mut best: Option<(String, i64, i64, String)> = None;
        for idx in 0..facts.mt_artifact_ids.len() {
            let kind = facts
                .mt_artifact_types
                .get(idx)
                .map(String::as_str)
                .unwrap_or("");
            if kind != "transcript" {
                continue;
            }
            let completed = if facts
                .mt_artifact_completed
                .get(idx)
                .copied()
                .unwrap_or(false)
            {
                1
            } else {
                0
            };
            let download = if facts
                .mt_artifact_download
                .get(idx)
                .copied()
                .unwrap_or(false)
            {
                1
            } else {
                0
            };
            let candidate = (
                facts.mt_artifact_ids[idx].clone(),
                completed,
                download,
                facts
                    .mt_artifact_stamps
                    .get(idx)
                    .cloned()
                    .unwrap_or_default(),
            );
            let better = match &best {
                None => true,
                Some(current) => {
                    (candidate.1, candidate.2, candidate.3.as_str())
                        > (current.1, current.2, current.3.as_str())
                }
            };
            if better {
                best = Some(candidate);
            }
        }
        if best.is_some() && facts.mt_transcript_chars >= facts.mt_transcript_min_chars {
            strategy = String::from("transcript_first");
            artifact_id = best
                .as_ref()
                .map(|value| value.0.clone())
                .unwrap_or_default();
            reason = String::from("preferred_transcript");
        } else if facts.mt_transcript_required {
            action = String::from("retry");
            reason = String::from("transcript_unavailable");
        } else if !facts.mt_fallback_enabled {
            action = String::from("fail");
            reason = String::from("no_transcript_no_fallback");
        } else {
            let first_recording = facts
                .mt_artifact_ids
                .iter()
                .zip(facts.mt_artifact_types.iter())
                .find(|(_, kind)| kind.as_str() == "recording")
                .map(|(id, _)| id.clone());
            if let Some(id) = first_recording {
                strategy = String::from("recording_stt_fallback");
                artifact_id = id;
                reason = String::from("first_recording");
            } else {
                action = String::from("retry");
                reason = String::from("recording_unavailable");
            }
        }
    }

    MeetingVerdict {
        meeting_id,
        organizer_user_id: facts.mt_parsed_organizer.trim().to_owned(),
        receipt_key: facts.mt_receipt_key.clone(),
        transcript_id: transcript,
        recording_id: recording,
        strategy,
        artifact_id,
        action,
        reason,
    }
}

// adapter._cache_attachment: skip body/card payloads, SharePoint consent-free downloads, connector
// bearer URLs and the shared inbound media cap.
pub fn media_decision(facts: &GatewayFacts) -> MediaVerdict {
    let mut eligible = true;
    let mut media_type = String::new();
    let mut reason = String::new();
    let mut bearer = false;
    let content_type = facts.md_content_type.trim().to_ascii_lowercase();

    if SKIPPED_CONTENT_TYPES.contains(&content_type.as_str()) && !facts.md_has_content_url {
        eligible = false;
        reason = String::from("body_attachment");
    } else if content_type.starts_with(CARD_CONTENT_PREFIX) {
        eligible = false;
        reason = String::from("card_attachment");
    } else if facts.md_is_sharepoint {
        if !facts.md_has_download_url {
            eligible = false;
            reason = String::from("missing_download_url");
        } else if !facts.md_cache_ok {
            eligible = false;
            reason = String::from("unsupported_document");
        } else {
            media_type = String::from("document");
        }
    } else if facts.md_has_content_url && content_type.starts_with("image/") {
        if !facts.md_cache_ok {
            eligible = false;
            reason = String::from("image_validation_failed");
        } else {
            media_type = String::from("image");
            bearer = facts.md_connector_url;
        }
    } else if facts.md_has_content_url {
        if !facts.md_cache_ok {
            eligible = false;
            reason = String::from("attachment_failed");
        } else {
            media_type = facts.md_kind.clone();
        }
    } else {
        eligible = false;
        reason = String::from("no_content_url");
    }

    let within_cap = facts.md_media_cap <= 0 || facts.md_size <= facts.md_media_cap;
    eligible = eligible && within_cap;
    MediaVerdict {
        eligible,
        media_type,
        reason,
        bearer_required: bearer,
        within_cap,
        status: if eligible { 200 } else { 400 },
    }
}

// Conversation/activity identity, Graph receipt identity and pipeline job identity. Only an id in
// the bounded ``_sent_ids`` deque is a valid reply anchor, so a foreign reply is a flat send.
pub fn identity_decision(facts: &GatewayFacts) -> IdentityVerdict {
    let platform = facts.id_platform.as_str();
    let mut key: String;
    let dedupe: String;
    let mut reply_root = String::new();
    let session: String;
    let reason;

    if platform == "teams" {
        key = facts.id_conv_id.trim().to_owned();
        dedupe = facts.id_activity_id.trim().to_owned();
        let reply = facts.id_reply_to_id.trim();
        if !reply.is_empty() && facts.id_sent_ids.iter().any(|id| id == reply) {
            reply_root = reply.to_owned();
        }
        session = key.clone();
        reason = "conversation";
    } else if platform == "msgraph" {
        let subscription = facts.id_subscription_id.trim();
        key = if subscription.is_empty() {
            String::from("msgraph:unknown")
        } else {
            format!("msgraph:{}", subscription)
        };
        dedupe = if facts.id_receipt_key.trim().is_empty() {
            facts.id_receipt_hash.trim().to_owned()
        } else {
            facts.id_receipt_key.trim().to_owned()
        };
        session = key.clone();
        reason = "webhook";
    } else {
        key = facts.id_job_id.trim().to_owned();
        dedupe = if facts.id_receipt_key.trim().is_empty() {
            facts.id_receipt_hash.trim().to_owned()
        } else {
            facts.id_receipt_key.trim().to_owned()
        };
        session = key.clone();
        reason = "pipeline";
    }

    let prefix = facts.id_owner_prefix.as_str();
    if !prefix.is_empty() && !key.is_empty() && !key.starts_with(prefix) {
        key = format!("{}{}", prefix, key);
    }

    IdentityVerdict {
        key,
        dedupe_key: dedupe,
        reply_root,
        session_chat_id: session,
        duplicate: facts.id_is_duplicate,
        reason: String::from(reason),
    }
}

// summary_writer.write_summary: mode inference, Graph chat/channel target paths, already-delivered
// suppression and reply-vs-flat sends. The webhook URL is never part of the verdict.
pub fn delivery_decision(facts: &GatewayFacts) -> DeliveryVerdict {
    let mut mode = facts.dv_mode.trim().to_ascii_lowercase();
    if mode.is_empty() && !facts.dv_webhook_url.trim().is_empty() {
        mode = String::from("incoming_webhook");
    } else if mode.is_empty()
        && (!facts.dv_chat_id.trim().is_empty()
            || (!facts.dv_team_id.trim().is_empty() && !facts.dv_channel_id.trim().is_empty()))
    {
        mode = String::from("graph");
    }

    let mut decision: String;
    let mut target_type = String::new();
    let mut path = String::new();
    let mut reason: String;
    if facts.dv_existing_record && !facts.dv_force_resend {
        decision = String::from("skip");
        reason = String::from("already_delivered");
    } else if mode == "incoming_webhook" {
        if facts.dv_webhook_url.trim().is_empty() {
            decision = String::from("refuse");
            reason = String::from("missing_webhook_url");
        } else {
            decision = String::from("send");
            target_type = String::from("webhook");
            reason = String::from("webhook_ok");
        }
    } else if mode == "graph" {
        if !facts.dv_chat_id.trim().is_empty() {
            decision = String::from("send");
            target_type = String::from("chat");
            path = format!("/chats/{}/messages", url_quote(facts.dv_chat_id.trim()));
            reason = String::from("chat_target");
        } else if !facts.dv_team_id.trim().is_empty() && !facts.dv_channel_id.trim().is_empty() {
            decision = String::from("send");
            target_type = String::from("channel");
            path = format!(
                "/teams/{}/channels/{}/messages",
                url_quote(facts.dv_team_id.trim()),
                url_quote(facts.dv_channel_id.trim())
            );
            reason = String::from("channel_target");
        } else {
            decision = String::from("refuse");
            reason = String::from("missing_graph_target");
        }
    } else {
        decision = String::from("refuse");
        reason = String::from("invalid_mode");
    }

    let reply_to = facts.dv_reply_to.trim();
    if decision == "send"
        && !reply_to.is_empty()
        && reply_to.chars().all(|ch| ch.is_ascii_digit())
        && reply_to != "0"
    {
        decision = String::from("reply");
        reason = format!("{}_reply", reason);
    }

    let limit = facts.dv_max_message_length;
    let chunks = if facts.dv_chars > 0 && limit > 0 {
        (facts.dv_chars + limit - 1) / limit
    } else {
        0
    };

    DeliveryVerdict {
        decision,
        mode,
        target_type,
        path,
        chunks,
        notify: facts.dv_notify,
        reason,
    }
}

// gateway/AGENTS.md: one identity per event, intake vs delivery adapter and fail-closed profile
// scoping. Deterministic ladder order.
pub fn refusal_decision(facts: &GatewayFacts) -> RefusalVerdict {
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
    } else if !facts.rf_chat_known {
        refusal = String::from("unknown_chat");
        status = 404;
    } else if !facts.rf_delivery_owner {
        refusal = String::from("wrong_bot_delivery");
        status = 404;
    } else if !facts.rf_service_url_ok {
        refusal = String::from("unsafe_delivery_target");
        status = 400;
    } else if !facts.rf_reply_root_present {
        refusal = String::from("no_reply_root");
        status = 400;
    }

    RefusalVerdict {
        allowed: refusal.is_empty(),
        refusal,
        status,
        retryable,
    }
}

// One kind -> one verdict. None for an unknown kind (the caller rejects it).
pub fn decide(facts: &GatewayFacts, kind: &str) -> Option<GatewayVerdict> {
    match kind {
        "activity" => Some(GatewayVerdict::Activity(activity_decision(facts))),
        "webhook" => Some(GatewayVerdict::Webhook(webhook_decision(facts))),
        "authorization" => Some(GatewayVerdict::Authorization(authorization_decision(facts))),
        "card" => Some(GatewayVerdict::Card(card_decision(facts))),
        "meeting" => Some(GatewayVerdict::Meeting(meeting_decision(facts))),
        "media" => Some(GatewayVerdict::Media(media_decision(facts))),
        "identity" => Some(GatewayVerdict::Identity(identity_decision(facts))),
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

    fn facts_with(overrides: Value) -> GatewayFacts {
        let mut base = json!({
            "secret_marker": "",
            "ac_conversation_type": "personal", "ac_text": "hello team", "ac_sender_authorized": true,
            "wh_source_ok": true, "wh_body_bytes": 128, "wh_body_cap": GRAPH_MAX_BODY_BYTES,
            "wh_body_valid_json": true, "wh_has_value_list": true, "wh_client_state_valid": true,
            "wh_receipt_id": "receipt-1", "wh_scheduler_bound": true, "wh_subscription_id": "sub-1",
            "az_scoped_read_ok": true, "az_allowed_csv": "aad-1", "az_clicker_id": "aad-1",
            "az_principal_present": true, "az_actor_ok": true, "az_chat_type": "dm",
            "az_service_url": TEAMS_SERVICE_URL, "az_service_hosts": TEAMS_SERVICE_HOSTS,
            "az_conv_id": "19:thread@tacv2",
            "cd_action": "approve_once", "cd_has_session_key": true, "cd_allowed": true,
            "cd_choice_known": true, "cd_command": "deploy", "cd_denial_text": "unknown action",
            "cd_preview_budget": TEAMS_EA_CMD_BUDGET,
            "mt_parsed_meeting_id": "meeting-1", "mt_receipt_key": "id:receipt-1",
            "mt_artifact_types": ["transcript"], "mt_artifact_ids": ["t1"],
            "mt_artifact_completed": [true], "mt_artifact_download": [true],
            "mt_artifact_stamps": ["2026-01-02"], "mt_transcript_chars": 500,
            "mt_transcript_min_chars": PIPELINE_TRANSCRIPT_MIN_CHARS, "mt_fallback_enabled": true,
            "md_content_type": "image/png", "md_has_content_url": true, "md_cache_ok": true,
            "md_size": 1024, "md_media_cap": BASE_INBOUND_MEDIA_MAX_BYTES, "md_kind": "document",
            "id_platform": "teams", "id_conv_id": "19:thread@tacv2", "id_activity_id": "act-1",
            "id_sent_ids": [], "id_receipt_key": "id:receipt-1", "id_job_id": "teams-job-1",
            "dv_chat_id": "19:thread@tacv2", "dv_chars": 100,
            "dv_max_message_length": TEAMS_MAX_MESSAGE_LENGTH,
            "rf_chat_known": true, "rf_profile_served": true, "rf_profile_bound": true,
            "rf_delivery_owner": true, "rf_service_url_ok": true, "rf_reply_root_present": true,
        })
        .as_object()
        .expect("object")
        .clone();
        for (key, value) in overrides.as_object().expect("object") {
            base.insert(key.clone(), value.clone());
        }
        GatewayFacts::from_value(&Value::Object(base))
    }

    #[test]
    fn bot_self_and_duplicate_activities_are_dropped() {
        let verdict = activity_decision(&facts_with(json!({"ac_sender_is_bot": true})));
        assert_eq!(verdict.decision, "drop");
        assert_eq!(verdict.reason, "bot_loop");
        assert_eq!(
            activity_decision(&facts_with(json!({"ac_is_duplicate": true}))).reason,
            "duplicate"
        );
    }

    #[test]
    fn require_mention_only_guards_non_dm_chats() {
        assert_eq!(
            activity_decision(&facts_with(json!({
                "ac_conversation_type": "channel", "ac_require_mention": true
            })))
            .reason,
            "mention_required"
        );
        assert_eq!(
            activity_decision(&facts_with(json!({
                "ac_conversation_type": "channel", "ac_require_mention": true, "ac_mentions_bot": true
            })))
            .decision,
            "process"
        );
    }

    #[test]
    fn at_tags_are_stripped_before_dispatch() {
        assert_eq!(
            activity_decision(&facts_with(json!({
                "ac_has_at_tag": true, "ac_text": " <at>Hermes</at>  hello "
            })))
            .text,
            "hello"
        );
    }

    #[test]
    fn webhook_auth_failure_and_duplicate_are_distinct() {
        let auth = webhook_decision(&facts_with(json!({"wh_client_state_valid": false})));
        assert_eq!(auth.classification, "auth");
        assert_eq!(auth.status, 403);
        let dup = webhook_decision(&facts_with(json!({"wh_is_duplicate": true})));
        assert_eq!(dup.classification, "duplicate");
        assert!(dup.suppressed);
        assert_eq!(dup.status, 202);
    }

    #[test]
    fn card_action_default_denies_without_an_allowlist() {
        let denied = authorization_decision(&facts_with(json!({
            "az_is_card_action": true, "az_allowed_csv": ""
        })));
        assert!(!denied.admitted);
        assert_eq!(denied.refusal, "allowlist_required");
        assert_eq!(denied.scope, "card_action");
    }

    #[test]
    fn unscoped_env_read_fails_closed() {
        assert_eq!(
            authorization_decision(&facts_with(json!({"az_scoped_read_ok": false}))).refusal,
            "unscoped_profile_env"
        );
    }

    #[test]
    fn long_command_preview_is_bounded() {
        let verdict = card_decision(&facts_with(json!({"cd_command": "x".repeat(2010)})));
        assert!(verdict.truncated);
        assert_eq!(verdict.text.chars().count(), 2003);
        assert_eq!(verdict.card_version, "1.4");
    }

    #[test]
    fn transcript_beats_recording_and_short_text_falls_back() {
        assert_eq!(
            meeting_decision(&facts_with(json!({}))).strategy,
            "transcript_first"
        );
        assert_eq!(
            meeting_decision(&facts_with(json!({
                "mt_transcript_chars": 10,
                "mt_artifact_types": ["transcript", "recording"],
                "mt_artifact_ids": ["t1", "r1"],
                "mt_artifact_completed": [true, true],
                "mt_artifact_download": [true, true],
                "mt_artifact_stamps": ["2026-01-02", "2026-01-01"]
            })))
            .strategy,
            "recording_stt_fallback"
        );
    }

    #[test]
    fn sharepoint_and_card_attachments_are_classified() {
        let doc = media_decision(&facts_with(json!({
            "md_is_sharepoint": true, "md_has_download_url": true,
            "md_content_type": "application/pdf"
        })));
        assert!(doc.eligible);
        assert_eq!(doc.media_type, "document");
        assert!(!doc.bearer_required);
        assert_eq!(
            media_decision(&facts_with(json!({
                "md_content_type": "application/vnd.microsoft.card.adaptive"
            })))
            .reason,
            "card_attachment"
        );
    }

    #[test]
    fn only_own_sent_activity_is_a_reply_root() {
        let own = identity_decision(&facts_with(json!({
            "id_reply_to_id": "act-0", "id_sent_ids": ["act-0"]
        })));
        assert_eq!(own.reply_root, "act-0");
        let foreign = identity_decision(&facts_with(json!({
            "id_reply_to_id": "act-x", "id_sent_ids": ["act-0"]
        })));
        assert_eq!(foreign.reply_root, "");
    }

    #[test]
    fn delivery_resolves_chat_channel_and_webhook_targets() {
        let chat = delivery_decision(&facts_with(json!({})));
        assert_eq!(chat.target_type, "chat");
        assert_eq!(chat.path, "/chats/19%3Athread%40tacv2/messages");
        let channel = delivery_decision(&facts_with(json!({
            "dv_chat_id": "", "dv_team_id": "team 1", "dv_channel_id": "chan:2"
        })));
        assert_eq!(channel.target_type, "channel");
        assert_eq!(channel.path, "/teams/team%201/channels/chan%3A2/messages");
        let hook = delivery_decision(&facts_with(json!({
            "dv_chat_id": "", "dv_webhook_url": "https://example.invalid/hook"
        })));
        assert_eq!(hook.mode, "incoming_webhook");
        assert_eq!(hook.decision, "send");
    }

    #[test]
    fn refusal_ladder_is_fail_closed() {
        assert_eq!(
            refusal_decision(&facts_with(json!({"rf_profile_served": false}))).refusal,
            "unbound_profile"
        );
        let parked = refusal_decision(&facts_with(json!({
            "rf_profile_served": false, "rf_parked": true
        })));
        assert_eq!(parked.refusal, "parked_profile");
        assert!(parked.retryable);
        assert_eq!(
            refusal_decision(&facts_with(json!({"rf_delivery_owner": false}))).refusal,
            "wrong_bot_delivery"
        );
    }

    #[test]
    fn diagnostics_never_carry_the_secret_marker_or_webhook_url() {
        let marker = "token-xyz";
        let facts = facts_with(json!({
            "secret_marker": marker, "wh_validation_token": marker,
            "dv_webhook_url": "https://example.invalid/hook"
        }));
        for kind in ["webhook", "delivery"] {
            let verdict = decide(&facts, kind).expect("verdict");
            let encoded = serde_json::to_string(&verdict).expect("serialize");
            assert!(!encoded.contains(marker), "{kind} leaked a secret marker");
            assert!(
                !encoded.contains("example.invalid"),
                "{kind} leaked a webhook URL"
            );
        }
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&GatewayFacts::default(), "not_a_kind").is_none());
    }
}
