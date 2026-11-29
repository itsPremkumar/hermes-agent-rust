// Pure decision core for the WhatsApp Cloud API (Meta Graph) gateway adapter. This is a decision
// core, not a transport, Graph API client, crypto engine or delivery mechanism. Every verdict is a
// verbatim mirror of a real Python fact-derivation over *injected* facts:
//
// * webhook_decision — plugins/platforms/whatsapp_cloud/adapter.py::_handle_verify (GET handshake:
//   token configured, mode=subscribe, constant-time token match, non-empty challenge) and
//   _handle_webhook / _verify_signature (POST: body cap before auth, app_secret required,
//   sha256=<hex> X-Hub-Signature-256 over the raw body, JSON object after verification).
// * event_decision — _dispatch_payload: whatsapp_business_account object, field=messages only
//   (template_status_update / account_alerts are not ingress), phone-number + WABA binding,
//   status receipts logged only, contentless envelopes and group-shaped payloads dropped,
//   interactive taps claimed before text dispatch.
// * identity_decision — wamid dedup, normalized sender principal, phone-number-scoped session
//   identity and Meta `context` reply resolution (own-number comparison, store lookup).
// * authz_decision — whatsapp_common / access_policy_mixin DM chain with Cloud's phone/BSUID
//   allowlist normalization and the strict re-check that an interactive tap must pass.
// * tap_decision — cl:/appr:/sc: button routing, stale/unknown fallback, unauthorized claim.
// * media_decision — Cloud per-type Graph caps, media-id traversal guard, exactly-one ref rule,
//   document text-injection cap and caption/filename shape.
// * shape_decision — the 24-hour customer-service window: free-form text inside it, template
//   outside it, fail-closed refusal because template support is not implemented (Graph 131047).
// * target_decision — fail-closed outbound target resolution: unconfigured / unbound / parked /
//   mismatch / wrong bot / broadcast / unknown chat / allowlist, then chat or home-channel target.
//
// This module does NOT duplicate the WeCom / Baileys-WhatsApp core in gateway_wecom_whatsapp.rs:
// no signature families, no WeCom crypto, no Baileys device ids and no credential prefix table.
// Constants are pinned by the fixture schema and re-read from the real sources by
// migration/gen_gateway_whatsapp_cloud_fixtures.py. Nothing here reads a clock, env var, config,
// filesystem or profile scope, mints randomness, opens a socket or writes to ~/.hermes. No key,
// token or secret marker is ever copied into a verdict.
//
// Fixtures: migration/fixtures/gateway_whatsapp_cloud.json (generator
// migration/gen_gateway_whatsapp_cloud_fixtures.py, freshness guard
// migration/test_gateway_whatsapp_cloud_parity.py).

use serde::{Deserialize, Serialize};
use serde_json::Value;

// --------------------------------------------------------------------------- #
// Pinned constants (mirrors of the ast-read Python sources)
// --------------------------------------------------------------------------- #

pub const CLOUD_API_VERSION: &str = "v20.0";
pub const CLOUD_GRAPH_BASE: &str = "https://graph.facebook.com";
pub const CLOUD_WEBHOOK_MAX_BODY_BYTES: i64 = 3 * 1024 * 1024;
pub const CLOUD_WAMID_DEDUP_CACHE_SIZE: i64 = 5000;
pub const CLOUD_INTERACTIVE_STATE_CACHE_SIZE: i64 = 1000;
pub const CLOUD_DEFAULT_WEBHOOK_PORT: i64 = 8090;
pub const CLOUD_DEFAULT_WEBHOOK_PATH: &str = "/whatsapp/webhook";

pub const CLOUD_IMAGE_MAX_BYTES: i64 = 5 * 1024 * 1024;
pub const CLOUD_VIDEO_MAX_BYTES: i64 = 16 * 1024 * 1024;
pub const CLOUD_AUDIO_MAX_BYTES: i64 = 16 * 1024 * 1024;
pub const CLOUD_DOCUMENT_MAX_BYTES: i64 = 100 * 1024 * 1024;
pub const CLOUD_STICKER_MAX_BYTES: i64 = 100 * 1024;
pub const CLOUD_MEDIA_ID_REGEX: &str = r"[A-Za-z0-9._-]+";
pub const CLOUD_PHONE_ALLOW_REGEX: &str = r"^\+?[\d\s().-]+$";
pub const CLOUD_PHONE_DIGITS_REGEX: &str = r"^[1-9][0-9]{5,14}$";
pub const CLOUD_BSUID_REGEX: &str = r"^[A-Z]{2}\.[A-Za-z0-9]{1,128}$";

pub const CLOUD_TEXT_INJECT_CAP: i64 = 100 * 1024;
pub const CLOUD_MAX_MESSAGE_LENGTH: i64 = 4096;
pub const CLOUD_REENGAGEMENT_GRAPH_CODE: i64 = 131047;
pub const CLOUD_WABA_OBJECT: &str = "whatsapp_business_account";
pub const CLOUD_MESSAGES_FIELD: &str = "messages";

pub const CLOUD_INBOUND_MEDIA_KINDS: [&str; 6] =
    ["image", "video", "audio", "voice", "document", "sticker"];
pub const CLOUD_CONTENTLESS_KINDS: [&str; 4] = ["system", "reaction", "unsupported", "unknown"];
pub const CLOUD_TEXT_INJECT_EXTS: [&str; 13] = [
    ".txt", ".md", ".csv", ".json", ".xml", ".yaml", ".yml", ".log", ".py", ".js", ".ts", ".html",
    ".css",
];
pub const CLOUD_INTERACTIVE_PREFIXES: [&str; 3] = ["cl:", "appr:", "sc:"];
pub const CLOUD_CAPTION_KINDS: [&str; 3] = ["image", "video", "document"];
pub const CLOUD_HTTP_PREFIXES: [&str; 2] = ["http://", "https://"];
pub const CLOUD_OPTIN_TRUTHY: [&str; 3] = ["true", "1", "yes"];
pub const CLOUD_ALLOW_ALL_ENV: &str = "WHATSAPP_CLOUD_ALLOW_ALL_USERS";
pub const CLOUD_ALLOWED_USERS_ENV: &str = "WHATSAPP_CLOUD_ALLOWED_USERS";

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

// --------------------------------------------------------------------------- #
// One injected fact bundle (no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CloudFacts {
    #[serde(default)]
    pub secret_marker: String,

    // Graph webhook handshake / signature / body admission
    #[serde(default)]
    pub wh_phase: String,
    #[serde(default)]
    pub wh_verify_token_set: bool,
    #[serde(default)]
    pub wh_hub_mode: String,
    #[serde(default)]
    pub wh_hub_token_match: bool,
    #[serde(default)]
    pub wh_challenge_present: bool,
    #[serde(default)]
    pub wh_app_secret_set: bool,
    #[serde(default)]
    pub wh_sig_scheme_ok: bool,
    #[serde(default)]
    pub wh_sig_hex_present: bool,
    #[serde(default)]
    pub wh_mac_valid: bool,
    #[serde(default)]
    pub wh_body_bytes: i64,
    #[serde(default)]
    pub wh_body_cap: i64,
    #[serde(default)]
    pub wh_json_object: bool,

    // Cloud event routing
    #[serde(default)]
    pub ev_object_ok: bool,
    #[serde(default)]
    pub ev_change_field: String,
    #[serde(default)]
    pub ev_phone_match: bool,
    #[serde(default)]
    pub ev_waba_configured: bool,
    #[serde(default)]
    pub ev_waba_match: bool,
    #[serde(default)]
    pub ev_has_messages: bool,
    #[serde(default)]
    pub ev_has_statuses: bool,
    #[serde(default)]
    pub ev_message_type: String,
    #[serde(default)]
    pub ev_contentless: bool,
    #[serde(default)]
    pub ev_group_shaped: bool,
    #[serde(default)]
    pub ev_interactive_claimed: bool,

    // wamid dedupe / reply context / phone-number scope
    #[serde(default)]
    pub id_wamid: String,
    #[serde(default)]
    pub id_wamid_seen: bool,
    #[serde(default)]
    pub id_phone_id: String,
    #[serde(default)]
    pub id_context_id: String,
    #[serde(default)]
    pub id_context_from: String,
    #[serde(default)]
    pub id_our_number: String,
    #[serde(default)]
    pub id_cached_text_found: bool,
    #[serde(default)]
    pub id_cached_text: String,

    // sender principal + allowlist / DM policy
    #[serde(default)]
    pub sd_sender: String,
    #[serde(default)]
    pub sd_principal: String,
    #[serde(default)]
    pub sd_bsuid: bool,
    #[serde(default)]
    pub sd_allow_entries: Vec<String>,
    #[serde(default)]
    pub sd_wildcard: bool,
    #[serde(default)]
    pub sd_policy: String,
    #[serde(default)]
    pub sd_opted_in: bool,
    #[serde(default)]
    pub sd_allowlisted: bool,
    #[serde(default)]
    pub sd_is_tap: bool,
    #[serde(default)]
    pub sd_tap_dm_allowed: bool,
    #[serde(default)]
    pub sd_broadcast: bool,

    // interactive tap / command routing
    #[serde(default)]
    pub tp_is_interactive: bool,
    #[serde(default)]
    pub tp_button_id: String,
    #[serde(default)]
    pub tp_button_parts: i64,
    #[serde(default)]
    pub tp_handler_known: bool,
    #[serde(default)]
    pub tp_state_live: bool,
    #[serde(default)]
    pub tp_dm_allowed: bool,
    #[serde(default)]
    pub tp_text: String,
    #[serde(default)]
    pub tp_starts_slash: bool,
    #[serde(default)]
    pub tp_caption_command: bool,
    #[serde(default)]
    pub tp_broadcast: bool,

    // media caps / id guard / injection / send shape
    #[serde(default)]
    pub md_kind: String,
    #[serde(default)]
    pub md_size: i64,
    #[serde(default)]
    pub md_cap: i64,
    #[serde(default)]
    pub md_media_id: String,
    #[serde(default)]
    pub md_id_valid: bool,
    #[serde(default)]
    pub md_link: String,
    #[serde(default)]
    pub md_source_https: bool,
    #[serde(default)]
    pub md_upload_has_id: bool,
    #[serde(default)]
    pub md_caption: String,
    #[serde(default)]
    pub md_filename: String,
    #[serde(default)]
    pub md_suffix: String,
    #[serde(default)]
    pub md_inject_bytes: i64,
    #[serde(default)]
    pub md_inject_cap: i64,

    // template vs text shape selection
    #[serde(default)]
    pub sh_within_window: bool,
    #[serde(default)]
    pub sh_template_supported: bool,
    #[serde(default)]
    pub sh_template_approved: bool,
    #[serde(default)]
    pub sh_template_name: String,
    #[serde(default)]
    pub sh_language: String,
    #[serde(default)]
    pub sh_has_components: bool,

    // fail-closed outbound target resolution
    #[serde(default)]
    pub tg_target: String,
    #[serde(default)]
    pub tg_home_channel: String,
    #[serde(default)]
    pub tg_use_home: bool,
    #[serde(default)]
    pub tg_phone_id_set: bool,
    #[serde(default)]
    pub tg_token_set: bool,
    #[serde(default)]
    pub tg_profile_served: bool,
    #[serde(default)]
    pub tg_profile_bound: bool,
    #[serde(default)]
    pub tg_delivery_owner: bool,
    #[serde(default)]
    pub tg_chat_known: bool,
    #[serde(default)]
    pub tg_broadcast: bool,
    #[serde(default)]
    pub tg_target_allowed: bool,
}

impl CloudFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            secret_marker: s(raw, "secret_marker"),
            wh_phase: s(raw, "wh_phase"),
            wh_verify_token_set: b(raw, "wh_verify_token_set"),
            wh_hub_mode: s(raw, "wh_hub_mode"),
            wh_hub_token_match: b(raw, "wh_hub_token_match"),
            wh_challenge_present: b(raw, "wh_challenge_present"),
            wh_app_secret_set: b(raw, "wh_app_secret_set"),
            wh_sig_scheme_ok: b(raw, "wh_sig_scheme_ok"),
            wh_sig_hex_present: b(raw, "wh_sig_hex_present"),
            wh_mac_valid: b(raw, "wh_mac_valid"),
            wh_body_bytes: i64v(raw, "wh_body_bytes"),
            wh_body_cap: i64v(raw, "wh_body_cap"),
            wh_json_object: b(raw, "wh_json_object"),
            ev_object_ok: b(raw, "ev_object_ok"),
            ev_change_field: s(raw, "ev_change_field"),
            ev_phone_match: b(raw, "ev_phone_match"),
            ev_waba_configured: b(raw, "ev_waba_configured"),
            ev_waba_match: b(raw, "ev_waba_match"),
            ev_has_messages: b(raw, "ev_has_messages"),
            ev_has_statuses: b(raw, "ev_has_statuses"),
            ev_message_type: s(raw, "ev_message_type"),
            ev_contentless: b(raw, "ev_contentless"),
            ev_group_shaped: b(raw, "ev_group_shaped"),
            ev_interactive_claimed: b(raw, "ev_interactive_claimed"),
            id_wamid: s(raw, "id_wamid"),
            id_wamid_seen: b(raw, "id_wamid_seen"),
            id_phone_id: s(raw, "id_phone_id"),
            id_context_id: s(raw, "id_context_id"),
            id_context_from: s(raw, "id_context_from"),
            id_our_number: s(raw, "id_our_number"),
            id_cached_text_found: b(raw, "id_cached_text_found"),
            id_cached_text: s(raw, "id_cached_text"),
            sd_sender: s(raw, "sd_sender"),
            sd_principal: s(raw, "sd_principal"),
            sd_bsuid: b(raw, "sd_bsuid"),
            sd_allow_entries: strings(raw, "sd_allow_entries"),
            sd_wildcard: b(raw, "sd_wildcard"),
            sd_policy: s(raw, "sd_policy"),
            sd_opted_in: b(raw, "sd_opted_in"),
            sd_allowlisted: b(raw, "sd_allowlisted"),
            sd_is_tap: b(raw, "sd_is_tap"),
            sd_tap_dm_allowed: b(raw, "sd_tap_dm_allowed"),
            sd_broadcast: b(raw, "sd_broadcast"),
            tp_is_interactive: b(raw, "tp_is_interactive"),
            tp_button_id: s(raw, "tp_button_id"),
            tp_button_parts: i64v(raw, "tp_button_parts"),
            tp_handler_known: b(raw, "tp_handler_known"),
            tp_state_live: b(raw, "tp_state_live"),
            tp_dm_allowed: b(raw, "tp_dm_allowed"),
            tp_text: s(raw, "tp_text"),
            tp_starts_slash: b(raw, "tp_starts_slash"),
            tp_caption_command: b(raw, "tp_caption_command"),
            tp_broadcast: b(raw, "tp_broadcast"),
            md_kind: s(raw, "md_kind"),
            md_size: i64v(raw, "md_size"),
            md_cap: i64v(raw, "md_cap"),
            md_media_id: s(raw, "md_media_id"),
            md_id_valid: b(raw, "md_id_valid"),
            md_link: s(raw, "md_link"),
            md_source_https: b(raw, "md_source_https"),
            md_upload_has_id: b(raw, "md_upload_has_id"),
            md_caption: s(raw, "md_caption"),
            md_filename: s(raw, "md_filename"),
            md_suffix: s(raw, "md_suffix"),
            md_inject_bytes: i64v(raw, "md_inject_bytes"),
            md_inject_cap: i64v(raw, "md_inject_cap"),
            sh_within_window: b(raw, "sh_within_window"),
            sh_template_supported: b(raw, "sh_template_supported"),
            sh_template_approved: b(raw, "sh_template_approved"),
            sh_template_name: s(raw, "sh_template_name"),
            sh_language: s(raw, "sh_language"),
            sh_has_components: b(raw, "sh_has_components"),
            tg_target: s(raw, "tg_target"),
            tg_home_channel: s(raw, "tg_home_channel"),
            tg_use_home: b(raw, "tg_use_home"),
            tg_phone_id_set: b(raw, "tg_phone_id_set"),
            tg_token_set: b(raw, "tg_token_set"),
            tg_profile_served: b(raw, "tg_profile_served"),
            tg_profile_bound: b(raw, "tg_profile_bound"),
            tg_delivery_owner: b(raw, "tg_delivery_owner"),
            tg_chat_known: b(raw, "tg_chat_known"),
            tg_broadcast: b(raw, "tg_broadcast"),
            tg_target_allowed: b(raw, "tg_target_allowed"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (kind is the serde internal tag; field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebhookVerdict {
    pub phase: String,
    pub accepted: bool,
    pub status: i64,
    pub refusal: String,
    pub challenge_echo: bool,
    pub dedup_required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EventVerdict {
    pub decision: String,
    pub event_type: String,
    pub reason: String,
    pub dispatch_ingest: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentityVerdict {
    pub sender_principal: String,
    pub session_chat_id: String,
    pub dedupe_key: String,
    pub dedupable: bool,
    pub reply_to_id: String,
    pub reply_to_is_own: bool,
    pub reply_text_source: String,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuthorizationVerdict {
    pub admitted: bool,
    pub scope: String,
    pub policy: String,
    pub matched_entry: String,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TapVerdict {
    pub process: bool,
    pub handler: String,
    pub reason: String,
    pub command: bool,
    pub translated_text: String,
    pub claimed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaVerdict {
    pub final_kind: String,
    pub eligible: bool,
    pub rejected: bool,
    pub reason: String,
    #[serde(rename = "ref")]
    pub ref_kind: String,
    pub injected: bool,
    pub caption_allowed: bool,
    pub filename_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShapeVerdict {
    pub shape: String,
    pub reason: String,
    pub locale: String,
    pub components: bool,
    pub graph_code: i64,
    pub quote_allowed: bool,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TargetVerdict {
    pub target: String,
    pub scope: String,
    pub deliverable: bool,
    pub refusal: String,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CloudVerdict {
    Webhook(WebhookVerdict),
    Event(EventVerdict),
    Identity(IdentityVerdict),
    Authz(AuthorizationVerdict),
    Tap(TapVerdict),
    Media(MediaVerdict),
    Shape(ShapeVerdict),
    Target(TargetVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

// Graph webhook GET handshake and POST admission. The body cap runs before auth; a successful POST
// still needs wamid dedup because Meta retries non-200 deliveries for up to seven days.
pub fn webhook_decision(facts: &CloudFacts) -> WebhookVerdict {
    let (accepted, status, refusal, challenge_echo, dedup_required) =
        if facts.wh_phase == "verify_get" {
            if !facts.wh_verify_token_set {
                (false, 503, "verify_token_unset", false, false)
            } else if facts.wh_hub_mode != "subscribe" {
                (false, 400, "bad_mode", false, false)
            } else if !facts.wh_hub_token_match {
                (false, 403, "verify_token_mismatch", false, false)
            } else if !facts.wh_challenge_present {
                (false, 400, "missing_challenge", false, false)
            } else {
                (true, 200, "", true, false)
            }
        } else if facts.wh_phase == "webhook_post" {
            if facts.wh_body_bytes > facts.wh_body_cap {
                (false, 413, "payload_too_large", false, true)
            } else if !facts.wh_app_secret_set {
                (false, 503, "app_secret_unset", false, true)
            } else if !(facts.wh_sig_scheme_ok && facts.wh_sig_hex_present) {
                (false, 401, "bad_signature_header", false, true)
            } else if !facts.wh_mac_valid {
                (false, 401, "invalid_signature", false, true)
            } else if !facts.wh_json_object {
                (false, 400, "invalid_json", false, true)
            } else {
                (true, 200, "", false, true)
            }
        } else {
            (false, 400, "unknown_phase", false, false)
        };
    WebhookVerdict {
        phase: facts.wh_phase.clone(),
        accepted,
        status,
        refusal: refusal.to_owned(),
        challenge_echo,
        dedup_required,
    }
}

// _dispatch_payload: object/field gates, phone-number + WABA binding, status logging, then the
// message-type gates. A claimed interactive tap is not also dispatched as a fresh agent turn.
pub fn event_decision(facts: &CloudFacts) -> EventVerdict {
    let lowered = facts.ev_message_type.trim().to_ascii_lowercase();
    let event_type = if lowered.is_empty() {
        String::from("unknown")
    } else {
        lowered
    };
    let (decision, reason, dispatch_ingest) = if !facts.ev_object_ok {
        ("ignore", "non_waba_object", false)
    } else if facts.ev_change_field != CLOUD_MESSAGES_FIELD {
        ("ignore", "non_message_change", false)
    } else if !facts.ev_phone_match {
        ("ignore", "wrong_phone_number", false)
    } else if facts.ev_waba_configured && !facts.ev_waba_match {
        ("ignore", "wrong_waba", false)
    } else if !facts.ev_has_messages && facts.ev_has_statuses {
        ("status_log", "status_receipt", false)
    } else if !facts.ev_has_messages {
        ("ignore", "empty_change", false)
    } else if facts.ev_contentless {
        ("drop_contentless", "contentless_envelope", false)
    } else if facts.ev_group_shaped {
        ("drop_group", "group_unsupported", false)
    } else if event_type == "interactive" && facts.ev_interactive_claimed {
        ("claim_interactive", "tap_claimed", false)
    } else {
        ("dispatch", "message_ingress", true)
    };
    EventVerdict {
        decision: String::from(decision),
        event_type,
        reason: String::from(reason),
        dispatch_ingest,
    }
}

// wamid dedupe (a blank wamid cannot be deduped and is admitted), phone-number-scoped session
// identity, and Meta `context` reply identity resolved from the injected store fact.
pub fn identity_decision(facts: &CloudFacts) -> IdentityVerdict {
    let wamid = facts.id_wamid.trim();
    let chat = facts.sd_sender.trim();
    let reply_id = facts.id_context_id.trim();
    let from_id = facts.id_context_from.trim();
    let our_number = facts.id_our_number.trim();
    let reply_to_is_own = !reply_id.is_empty()
        && !from_id.is_empty()
        && !our_number.is_empty()
        && from_id == our_number;
    let reply_text_source = if !reply_id.is_empty() && facts.id_cached_text_found {
        "store"
    } else {
        "none"
    };
    let dedupable = !wamid.is_empty();
    IdentityVerdict {
        sender_principal: facts.sd_principal.trim().to_owned(),
        session_chat_id: format!("whatsapp_cloud:{}:{}", facts.id_phone_id.trim(), chat),
        dedupe_key: wamid.to_owned(),
        dedupable,
        reply_to_id: reply_id.to_owned(),
        reply_to_is_own,
        reply_text_source: String::from(reply_text_source),
        duplicate: dedupable && facts.id_wamid_seen,
    }
}

// whatsapp_common / access_policy_mixin DM chain with the Cloud allowlist already normalized by
// the caller (phone digits or exact BSUID). Pairing admits DM intake only; a tap re-checks the
// strict DM gate and is claimed (never re-dispatched as text) when it fails.
pub fn authz_decision(facts: &CloudFacts) -> AuthorizationVerdict {
    let policy = facts.sd_policy.trim().to_ascii_lowercase();
    let allowlisted = facts.sd_allowlisted || facts.sd_wildcard;
    let matched_entry = if policy == "allowlist" && allowlisted {
        "allowlist"
    } else {
        ""
    };
    let scope = if facts.sd_is_tap { "tap" } else { "dm" };
    let (admitted, refusal) = if facts.sd_broadcast {
        (false, "broadcast_filter")
    } else if facts.sd_sender.trim().is_empty() {
        (false, "blank_principal")
    } else if facts.sd_is_tap {
        if facts.sd_tap_dm_allowed {
            (true, "")
        } else {
            (false, "tap_dm_not_allowed")
        }
    } else if policy == "disabled" {
        (false, "dm_disabled")
    } else if policy == "pairing" {
        (true, "")
    } else if policy == "allowlist" {
        if allowlisted {
            (true, "")
        } else {
            (false, "sender_not_allowed")
        }
    } else if policy == "open" {
        if facts.sd_opted_in {
            (true, "")
        } else {
            (false, "dm_not_opted_in")
        }
    } else {
        (false, "dm_policy")
    };
    AuthorizationVerdict {
        admitted,
        scope: String::from(scope),
        policy,
        matched_entry: String::from(matched_entry),
        refusal: String::from(refusal),
    }
}

// Interactive button ids `cl:` / `appr:` / `sc:` route to their resolver before text dispatch.
// Unknown prefixes, a stale state entry or a blank id fall back to text; an unauthorized tap is
// claimed so it cannot be replayed as a plain message.
pub fn tap_decision(facts: &CloudFacts) -> TapVerdict {
    let text = facts.tp_text.trim();
    let button = facts.tp_button_id.trim();
    let handler = if facts.tp_handler_known {
        CLOUD_INTERACTIVE_PREFIXES
            .iter()
            .find(|prefix| button.starts_with(**prefix))
            .copied()
            .unwrap_or("")
    } else {
        ""
    };
    let (process, claimed, reason) = if facts.tp_broadcast {
        (false, false, "broadcast")
    } else if !facts.tp_is_interactive {
        (true, false, "dm_text")
    } else if button.is_empty() {
        (true, false, "blank_button_id")
    } else if !facts.tp_dm_allowed {
        (false, true, "tap_unauthorized")
    } else if handler.is_empty() || facts.tp_button_parts != 3 {
        (true, false, "tap_text_fallback")
    } else if !facts.tp_state_live {
        (true, false, "tap_stale_fallback")
    } else {
        (false, true, "tap_claimed")
    };
    let translated = if process {
        text.to_owned()
    } else {
        String::new()
    };
    let command = process && (translated.starts_with('/') || facts.tp_caption_command);
    TapVerdict {
        process,
        handler: String::from(handler),
        reason: String::from(reason),
        command,
        translated_text: translated,
        claimed,
    }
}

// Graph per-type caps, the media-id traversal guard, the exactly-one-ref rule, document text
// injection under the 100KB cap, and caption/filename eligibility on the outbound envelope.
pub fn media_decision(facts: &CloudFacts) -> MediaVerdict {
    let lowered = facts.md_kind.trim().to_ascii_lowercase();
    let kind = if lowered.is_empty() {
        String::from("document")
    } else {
        lowered
    };
    let cap = if facts.md_cap > 0 {
        facts.md_cap
    } else {
        CLOUD_DOCUMENT_MAX_BYTES
    };
    let (rejected, reason) = if facts.md_size > cap {
        (true, "file_too_large")
    } else if !facts.md_media_id.trim().is_empty() && !facts.md_link.trim().is_empty() {
        (true, "exactly_one_ref")
    } else {
        (false, "")
    };
    let ref_kind = if !rejected && facts.md_source_https && !facts.md_link.trim().is_empty() {
        "link"
    } else if !rejected
        && facts.md_upload_has_id
        && facts.md_id_valid
        && !facts.md_media_id.trim().is_empty()
    {
        "id"
    } else {
        "none"
    };
    let eligible = !rejected && ref_kind != "none";
    let suffix = facts.md_suffix.trim().to_ascii_lowercase();
    let suffix_ok = CLOUD_TEXT_INJECT_EXTS.contains(&suffix.as_str());
    let injected =
        eligible && kind == "document" && suffix_ok && facts.md_inject_bytes <= facts.md_inject_cap;
    let caption_allowed =
        CLOUD_CAPTION_KINDS.contains(&kind.as_str()) && !facts.md_caption.trim().is_empty();
    let filename_allowed = kind == "document" && !facts.md_filename.trim().is_empty();
    MediaVerdict {
        final_kind: kind,
        eligible,
        rejected,
        reason: String::from(reason),
        ref_kind: String::from(ref_kind),
        injected,
        caption_allowed,
        filename_allowed,
    }
}

// Meta's 24-hour customer-service window: free-form text inside it, template outside it. Template
// sending is not implemented in the pinned adapter, so an out-of-window send is refused with the
// Graph 131047 code instead of fabricating a payload.
pub fn shape_decision(facts: &CloudFacts) -> ShapeVerdict {
    let (shape, reason, status, quote_allowed) = if facts.sh_within_window {
        ("text", "customer_service_window", 200, true)
    } else if !facts.sh_template_supported {
        ("refused", "template_not_implemented", 0, false)
    } else if facts.sh_template_name.trim().is_empty() {
        ("refused", "template_missing_name", 0, false)
    } else if !facts.sh_template_approved {
        ("refused", "template_not_approved", 0, false)
    } else {
        ("template", "reengagement_template", 200, false)
    };
    let is_template = shape == "template";
    ShapeVerdict {
        shape: String::from(shape),
        reason: String::from(reason),
        locale: if is_template {
            facts.sh_language.trim().to_owned()
        } else {
            String::new()
        },
        components: is_template && facts.sh_has_components,
        graph_code: if shape == "refused" {
            CLOUD_REENGAGEMENT_GRAPH_CODE
        } else {
            0
        },
        quote_allowed,
        status,
    }
}

// Fail-closed delivery ladder: an unconfigured adapter, an unserved/unbound/parked profile, the
// wrong bot, a broadcast pseudo-chat, an unknown chat or a disallowed target all refuse before a
// chat (or home-channel) target is resolved.
pub fn target_decision(facts: &CloudFacts) -> TargetVerdict {
    let (target, scope, refusal, status) = if !(facts.tg_phone_id_set && facts.tg_token_set) {
        (String::new(), "", "unconfigured", 503)
    } else if !facts.tg_profile_served {
        (String::new(), "", "unbound_profile", 404)
    } else if !facts.tg_profile_bound {
        (String::new(), "", "profile_mismatch", 404)
    } else if !facts.tg_delivery_owner {
        (String::new(), "", "wrong_bot_delivery", 404)
    } else if facts.tg_broadcast {
        (String::new(), "", "broadcast_target", 403)
    } else if !facts.tg_chat_known {
        (String::new(), "", "unknown_chat", 404)
    } else if !facts.tg_target_allowed {
        (String::new(), "", "target_not_allowed", 403)
    } else {
        let target = if facts.tg_use_home {
            facts.tg_home_channel.trim().to_owned()
        } else {
            facts.tg_target.trim().to_owned()
        };
        let scope = if facts.tg_use_home { "home" } else { "chat" };
        let refusal = if target.is_empty() {
            "empty_target"
        } else {
            ""
        };
        let status = if target.is_empty() { 400 } else { 200 };
        (target, scope, refusal, status)
    };
    TargetVerdict {
        target,
        scope: String::from(scope),
        deliverable: refusal.is_empty(),
        refusal: String::from(refusal),
        status,
    }
}

// One kind -> one verdict. None for an unknown kind (the caller rejects it).
pub fn decide(facts: &CloudFacts, kind: &str) -> Option<CloudVerdict> {
    match kind {
        "webhook" => Some(CloudVerdict::Webhook(webhook_decision(facts))),
        "event" => Some(CloudVerdict::Event(event_decision(facts))),
        "identity" => Some(CloudVerdict::Identity(identity_decision(facts))),
        "authz" => Some(CloudVerdict::Authz(authz_decision(facts))),
        "tap" => Some(CloudVerdict::Tap(tap_decision(facts))),
        "media" => Some(CloudVerdict::Media(media_decision(facts))),
        "shape" => Some(CloudVerdict::Shape(shape_decision(facts))),
        "target" => Some(CloudVerdict::Target(target_decision(facts))),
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

    fn facts_with(overrides: Value) -> CloudFacts {
        let mut base = json!({
            "secret_marker": "",
            "wh_phase": "webhook_post", "wh_verify_token_set": true, "wh_hub_mode": "subscribe",
            "wh_hub_token_match": true, "wh_challenge_present": true, "wh_app_secret_set": true,
            "wh_sig_scheme_ok": true, "wh_sig_hex_present": true, "wh_mac_valid": true,
            "wh_body_bytes": 2048, "wh_body_cap": CLOUD_WEBHOOK_MAX_BODY_BYTES, "wh_json_object": true,
            "ev_object_ok": true, "ev_change_field": "messages", "ev_phone_match": true,
            "ev_has_messages": true, "ev_message_type": "text",
            "id_wamid": "wamid.01ABC", "id_phone_id": "1234567890",
            "id_our_number": "14155550100",
            "sd_sender": "14155550123@s.whatsapp.net", "sd_principal": "14155550123",
            "sd_policy": "open", "sd_opted_in": true, "sd_allowlisted": true,
            "sd_tap_dm_allowed": true,
            "tp_text": "hello",
            "md_kind": "image", "md_size": 1024, "md_cap": CLOUD_IMAGE_MAX_BYTES,
            "md_media_id": "media-01", "md_id_valid": true, "md_upload_has_id": true,
            "md_inject_cap": CLOUD_TEXT_INJECT_CAP,
            "sh_within_window": true, "sh_language": "en",
            "tg_target": "14155550123", "tg_home_channel": "14155550100",
            "tg_phone_id_set": true, "tg_token_set": true, "tg_profile_served": true,
            "tg_profile_bound": true, "tg_delivery_owner": true, "tg_chat_known": true,
            "tg_target_allowed": true,
        })
        .as_object()
        .expect("object")
        .clone();
        for (key, value) in overrides.as_object().expect("object") {
            base.insert(key.clone(), value.clone());
        }
        CloudFacts::from_value(&Value::Object(base))
    }

    #[test]
    fn handshake_and_post_admission_are_distinct() {
        let get = webhook_decision(&facts_with(json!({"wh_phase": "verify_get"})));
        assert!(get.challenge_echo);
        assert!(!get.dedup_required);
        let post = webhook_decision(&facts_with(json!({})));
        assert!(post.dedup_required);
        assert!(post.accepted);
        assert_eq!(
            webhook_decision(&facts_with(
                json!({"wh_phase": "verify_get", "wh_hub_token_match": false})
            ))
            .status,
            403
        );
        assert_eq!(
            webhook_decision(&facts_with(
                json!({"wh_body_bytes": CLOUD_WEBHOOK_MAX_BODY_BYTES + 1})
            ))
            .status,
            413
        );
    }

    #[test]
    fn event_gates_drop_templates_statuses_and_taps() {
        assert_eq!(
            event_decision(&facts_with(
                json!({"ev_change_field": "template_status_update"})
            ))
            .reason,
            "non_message_change"
        );
        assert_eq!(
            event_decision(&facts_with(json!({
                "ev_has_messages": false, "ev_has_statuses": true
            })))
            .decision,
            "status_log"
        );
        // A bare reaction has no contentless flag injected, so it is dispatched as
        // message ingress; the drop is driven by ev_contentless, not the type string.
        assert_eq!(
            event_decision(&facts_with(json!({"ev_message_type": "reaction"}))).decision,
            "dispatch"
        );
        assert_eq!(
            event_decision(&facts_with(json!({
                "ev_message_type": "reaction", "ev_contentless": true
            })))
            .decision,
            "drop_contentless"
        );
        assert_eq!(
            event_decision(&facts_with(json!({
                "ev_message_type": "interactive", "ev_interactive_claimed": true
            })))
            .decision,
            "claim_interactive"
        );
    }

    #[test]
    fn identity_is_phone_scoped_and_dedup_is_wamid_keyed() {
        let verdict = identity_decision(&facts_with(json!({})));
        assert_eq!(
            verdict.session_chat_id,
            "whatsapp_cloud:1234567890:14155550123@s.whatsapp.net"
        );
        assert_eq!(verdict.dedupe_key, "wamid.01ABC");
        assert!(!identity_decision(&facts_with(json!({"id_wamid": "  "}))).dedupable);
        assert!(identity_decision(&facts_with(json!({"id_wamid_seen": true}))).duplicate);
        assert!(
            identity_decision(&facts_with(json!({
                "id_context_id": "wamid.own", "id_context_from": "14155550100"
            })))
            .reply_to_is_own
        );
    }

    #[test]
    fn pairing_is_intake_only_and_taps_recheck_strict_dm() {
        assert!(authz_decision(&facts_with(json!({}))).admitted);
        assert_eq!(
            authz_decision(&facts_with(
                json!({"sd_policy": "pairing", "sd_opted_in": false})
            ))
            .refusal,
            ""
        );
        assert_eq!(
            authz_decision(&facts_with(json!({
                "sd_is_tap": true, "sd_policy": "pairing", "sd_tap_dm_allowed": false
            })))
            .refusal,
            "tap_dm_not_allowed"
        );
        assert_eq!(
            authz_decision(&facts_with(json!({"sd_policy": "disabled"}))).refusal,
            "dm_disabled"
        );
    }

    #[test]
    fn tap_prefixes_claim_and_unknown_falls_back() {
        // handler is only emitted when tp_handler_known is injected; the value is
        // the matched CLOUD_INTERACTIVE_PREFIXES entry (never the id suffix).
        let claim = tap_decision(&facts_with(json!({
            "tp_is_interactive": true, "tp_button_id": "cl:abc:1",
            "tp_handler_known": true, "tp_button_parts": 3, "tp_state_live": true,
            "tp_dm_allowed": true
        })));
        assert!(claim.claimed);
        assert_eq!(claim.handler, "cl:");
        assert_eq!(claim.reason, "tap_claimed");
        assert!(!claim.process);

        // Unknown prefix is fail-closed: emit no handler and fall back to text
        // processing rather than claiming the tap as a command.
        let fallback = tap_decision(&facts_with(json!({
            "tp_is_interactive": true, "tp_button_id": "plugin:abc:1",
            "tp_handler_known": false, "tp_dm_allowed": true
        })));
        assert!(!fallback.claimed);
        assert_eq!(fallback.handler, "");
        assert_eq!(fallback.reason, "tap_text_fallback");
        assert!(fallback.process);

        // An unauthorized tap is still claimed so it cannot be replayed as text.
        assert!(
            tap_decision(&facts_with(json!({
                "tp_is_interactive": true, "tp_button_id": "cl:abc:1", "tp_dm_allowed": false
            })))
            .claimed
        );
    }

    #[test]
    fn media_caps_and_injection_are_local() {
        assert_eq!(
            media_decision(&facts_with(json!({"md_size": CLOUD_IMAGE_MAX_BYTES + 1}))).reason,
            "file_too_large"
        );
        assert_eq!(
            media_decision(&facts_with(json!({
                "md_link": "https://example.com/a.png", "md_source_https": true,
                "md_media_id": "media-01"
            })))
            .reason,
            "exactly_one_ref"
        );
        assert!(
            media_decision(&facts_with(json!({
                "md_kind": "document", "md_suffix": ".txt", "md_inject_bytes": 2048
            })))
            .injected
        );
        assert!(
            !media_decision(&facts_with(json!({
                "md_kind": "document", "md_suffix": ".txt",
                "md_inject_bytes": CLOUD_TEXT_INJECT_CAP + 1
            })))
            .injected
        );
    }

    #[test]
    fn out_of_window_sends_fail_closed_without_templates() {
        let refused = shape_decision(&facts_with(json!({"sh_within_window": false})));
        assert_eq!(refused.reason, "template_not_implemented");
        assert_eq!(refused.graph_code, CLOUD_REENGAGEMENT_GRAPH_CODE);
        let template = shape_decision(&facts_with(json!({
            "sh_within_window": false, "sh_template_supported": true,
            "sh_template_approved": true, "sh_template_name": "daily",
            "sh_language": "en_US", "sh_has_components": true
        })));
        assert_eq!(template.shape, "template");
        assert_eq!(template.locale, "en_US");
        assert!(template.components);
    }

    #[test]
    fn delivery_ladder_refuses_wrong_bot_before_unknown_chat() {
        assert_eq!(
            target_decision(&facts_with(
                json!({"tg_delivery_owner": false, "tg_chat_known": false})
            ))
            .refusal,
            "wrong_bot_delivery"
        );
        assert_eq!(
            target_decision(&facts_with(json!({"tg_profile_served": false}))).refusal,
            "unbound_profile"
        );
        let home = target_decision(&facts_with(json!({"tg_use_home": true})));
        assert_eq!(home.target, "14155550100");
        assert_eq!(home.scope, "home");
    }

    #[test]
    fn diagnostics_never_carry_the_secret_marker() {
        let marker = "EAAsupersecrettoken";
        let f = facts_with(json!({"secret_marker": marker, "wh_mac_valid": false}));
        let verdict = decide(&f, "webhook").expect("verdict");
        let encoded = serde_json::to_string(&verdict).expect("serialize");
        assert!(!encoded.contains(marker));
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&CloudFacts::default(), "not_a_kind").is_none());
    }
}
