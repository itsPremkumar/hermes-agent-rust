// Pure decision core for the WeCom + WhatsApp gateway adapters and their webhook ingress.
// This is a decision core, not a transport, HTTP/WS server, crypto engine or delivery mechanism.
// Every verdict is a verbatim mirror of a real Python fact-derivation over *injected* facts:
//
// * signature_decision — gateway/platforms/webhook.py::_validate_signature / _validate_svix_signature
//   family detection, the pin allowlist, auth-before-body size cap and loopback-only INSECURE_NO_AUTH.
// * routing_decision — webhook.py::_handle_webhook event-type chain, allowed-event / filter gates,
//   profile binding and the deliver_only / cron_job / coalesce branch order.
// * authorization_decision — gateway/platforms/access_policy_mixin.py DM/group policy chain plus the
//   WeCom per-group sender allowlist and the WhatsApp broadcast / mention_required gate.
// * mention_decision — whatsapp_common.py mention/reply/command/spoken gate and WeCom's "@Bot /cmd"
//   translation.
// * media_decision — plugins/platforms/wecom/media.py size ladder and the WhatsApp inject cap.
// * identity_decision — WeCom (corp:user, msgid, quote req_id) and webhook
//   (profile, route, delivery_id -> webhook:v2:<b64url>) reply identity / dedupe keys.
// * credential_decision — hermes_cli/profile_channels.py ownership: canonical + alias prefixes,
//   and the rule that a prefix shared with tools is stripped only when the source runs that adapter.
// * refusal_decision — gateway/AGENTS.md one-identity / no-wrong-bot-delivery / fail-closed profile
//   ladder: unknown chat, unbound or parked profile, profile mismatch, missing adapter or req_id.
//
// Constants are pinned by the fixture schema and re-read from the real sources by
// migration/gen_gateway_wecom_whatsapp_fixtures.py. Nothing here reads a clock, env var, config,
// filesystem or profile scope, mints randomness, opens a socket or writes to ~/.hermes. No key,
// token or secret marker is ever copied into a verdict.
//
// Fixtures: migration/fixtures/gateway_wecom_whatsapp.json (generator
// migration/gen_gateway_wecom_whatsapp_fixtures.py, freshness guard
// migration/test_gateway_wecom_whatsapp_parity.py).

use serde::{Deserialize, Serialize};
use serde_json::Value;

// --------------------------------------------------------------------------- #
// Pinned constants (mirrors of the ast-read Python sources)
// --------------------------------------------------------------------------- #

pub const SG_FAMILY_ORDER: [&str; 6] = ["standard", "linear", "github", "gitlab", "v2", "v1"];
pub const SG_SCHEMES: [&str; 4] = ["generic", "github", "gitlab", "linear"];
pub const INSECURE_NO_AUTH: &str = "INSECURE_NO_AUTH";
pub const WEBHOOK_DEFAULT_BODY_CAP: i64 = 1_048_576;
pub const WEBHOOK_IDEMPOTENCY_TTL: i64 = 3600;

pub const WC_MAX_MESSAGE_LENGTH: i64 = 4000;
pub const WC_CALLBACK_MAX_CHARS: i64 = 2048;
pub const WC_CALLBACK_PORT: i64 = 8645;
pub const WC_CALLBACK_BODY_CAP: i64 = 65_536;
pub const WC_DEDUP_TTL: i64 = 300;
pub const WC_DEDUP_MAX_SIZE: i64 = 1000;
pub const WC_IMAGE_MAX_BYTES: i64 = 10 * 1024 * 1024;
pub const WC_VIDEO_MAX_BYTES: i64 = 10 * 1024 * 1024;
pub const WC_VOICE_MAX_BYTES: i64 = 2 * 1024 * 1024;
pub const WC_FILE_MAX_BYTES: i64 = 20 * 1024 * 1024;
pub const WC_ABSOLUTE_MAX_BYTES: i64 = WC_FILE_MAX_BYTES;
pub const WC_UPLOAD_CHUNK_SIZE: i64 = 512 * 1024;
pub const WC_MAX_UPLOAD_CHUNKS: i64 = 100;
pub const WC_VOICE_SUPPORTED_MIMES: [&str; 1] = ["audio/amr"];

pub const WA_MAX_MESSAGE_LENGTH: i64 = 4096;
pub const WA_DEFAULT_REPLY_PREFIX: &str = "\u{2624} *Hermes Agent*\n\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n";
pub const WA_TEXT_INJECT_CAP: i64 = 100 * 1024;
pub const WA_OWNER_REPLY_PREFIX: &str = "[owner reply] ";

pub const ACCESS_OPTIN_TRUTHY: [&str; 3] = ["1", "true", "yes"];
pub const GATEWAY_POLICY_KEYS: [&str; 2] = ["GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS"];
pub const POLICY_MARKERS: [&str; 5] = [
    "_ALLOWED_USERS",
    "_ALLOW_ALL_USERS",
    "_ALLOWED_CHATS",
    "_HOME_CHANNEL",
    "_HOME_ADDRESS",
];
pub const CREDENTIAL_SUFFIXES: [&str; 10] = [
    "_TOKEN",
    "_SECRET",
    "_KEY",
    "_PASSWORD",
    "_APP_ID",
    "_CLIENT_ID",
    "_BOT_ID",
    "_ACCOUNT_SID",
    "_SERVICE_ACCOUNT_JSON",
    "_PROJECT_ID",
];
pub const GATEWAY_OWNER_KEYS: [&str; 2] = ["multiplex_profiles", "profile_routes"];

// profile_channels._PLATFORM_ENV_PREFIX_ALIASES (sorted by platform id).
const ENV_ALIASES: [(&str, &[&str]); 4] = [
    ("email", &["EMAIL_"]),
    ("qqbot", &["QQ_"]),
    ("relay", &["GATEWAY_RELAY_"]),
    ("sms", &["TWILIO_"]),
];
// profile_channels._SHARED_WITH_TOOLS.
const SHARED_WITH_TOOLS: [(&str, &[&str]); 2] = [("email", &["EMAIL_"]), ("sms", &["TWILIO_"])];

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
pub struct GatewayFacts {
    #[serde(default)]
    pub secret_marker: String,

    // signature
    #[serde(default)]
    pub sg_family: String,
    #[serde(default)]
    pub sg_scheme: String,
    #[serde(default)]
    pub sg_secret_usable: bool,
    #[serde(default)]
    pub sg_insecure: bool,
    #[serde(default)]
    pub sg_loopback: bool,
    #[serde(default)]
    pub sg_timestamp_present: bool,
    #[serde(default)]
    pub sg_timestamp_fresh: bool,
    #[serde(default)]
    pub sg_mac_valid: bool,
    #[serde(default)]
    pub sg_body_bytes: i64,
    #[serde(default)]
    pub sg_body_cap: i64,

    // routing
    #[serde(default)]
    pub rt_event_type: String,
    #[serde(default)]
    pub rt_allowed_events: Vec<String>,
    #[serde(default)]
    pub rt_enabled: bool,
    #[serde(default)]
    pub rt_filters_match: bool,
    #[serde(default)]
    pub rt_profile_bound: bool,
    #[serde(default)]
    pub rt_profile_rejected: bool,
    #[serde(default)]
    pub rt_deliver_only: bool,
    #[serde(default)]
    pub rt_cron_job: bool,
    #[serde(default)]
    pub rt_coalesce: bool,
    #[serde(default)]
    pub rt_deliver_target: String,

    // authorization
    #[serde(default)]
    pub az_platform: String,
    #[serde(default)]
    pub az_is_group: bool,
    #[serde(default)]
    pub az_policy: String,
    #[serde(default)]
    pub az_opted_in: bool,
    #[serde(default)]
    pub az_allowlisted: bool,
    #[serde(default)]
    pub az_per_group_allowed: bool,
    #[serde(default)]
    pub az_has_principal: bool,
    #[serde(default)]
    pub az_broadcast: bool,
    #[serde(default)]
    pub az_free_response: bool,
    #[serde(default)]
    pub az_require_mention: bool,
    #[serde(default)]
    pub az_mention: bool,

    // mention
    #[serde(default)]
    pub mn_platform: String,
    #[serde(default)]
    pub mn_is_group: bool,
    #[serde(default)]
    pub mn_text: String,
    #[serde(default)]
    pub mn_starts_slash: bool,
    #[serde(default)]
    pub mn_reply_to_bot: bool,
    #[serde(default)]
    pub mn_mentions_bot: bool,
    #[serde(default)]
    pub mn_pattern_match: bool,
    #[serde(default)]
    pub mn_spoken_mention: bool,
    #[serde(default)]
    pub mn_free_response: bool,
    #[serde(default)]
    pub mn_require_mention: bool,
    #[serde(default)]
    pub mn_broadcast: bool,

    // media
    #[serde(default)]
    pub md_platform: String,
    #[serde(default)]
    pub md_detected_type: String,
    #[serde(default)]
    pub md_content_type: String,
    #[serde(default)]
    pub md_size: i64,
    #[serde(default)]
    pub md_type_max: i64,
    #[serde(default)]
    pub md_voice_supported: bool,
    #[serde(default)]
    pub md_text_inject_bytes: i64,
    #[serde(default)]
    pub md_text_inject_cap: i64,
    #[serde(default)]
    pub md_message_chars: i64,
    #[serde(default)]
    pub md_message_cap: i64,

    // identity
    #[serde(default)]
    pub rp_platform: String,
    #[serde(default)]
    pub rp_corp_id: String,
    #[serde(default)]
    pub rp_user_id: String,
    #[serde(default)]
    pub rp_msgid: String,
    #[serde(default)]
    pub rp_req_id: String,
    #[serde(default)]
    pub rp_reply_to: String,
    #[serde(default)]
    pub rp_cached_req_id: String,
    #[serde(default)]
    pub rp_is_duplicate: bool,
    #[serde(default)]
    pub rp_profile: String,
    #[serde(default)]
    pub rp_route: String,
    #[serde(default)]
    pub rp_delivery_id: String,
    #[serde(default)]
    pub rp_chat_id: String,
    #[serde(default)]
    pub rp_owner_prefix: String,

    // credential
    #[serde(default)]
    pub cr_key: String,
    #[serde(default)]
    pub cr_platform: String,
    #[serde(default)]
    pub cr_declared_owner: String,
    #[serde(default)]
    pub cr_runs_adapter: bool,
    #[serde(default)]
    pub cr_is_policy: bool,

    // refusal
    #[serde(default)]
    pub rf_chat_known: bool,
    #[serde(default)]
    pub rf_profile_served: bool,
    #[serde(default)]
    pub rf_profile_bound: bool,
    #[serde(default)]
    pub rf_parked: bool,
    #[serde(default)]
    pub rf_delivery_owner: bool,
    #[serde(default)]
    pub rf_group_req_id: bool,
    #[serde(default)]
    pub rf_bridge_paired: bool,
}

impl GatewayFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            secret_marker: s(raw, "secret_marker"),
            sg_family: s(raw, "sg_family"),
            sg_scheme: s(raw, "sg_scheme"),
            sg_secret_usable: b(raw, "sg_secret_usable"),
            sg_insecure: b(raw, "sg_insecure"),
            sg_loopback: b(raw, "sg_loopback"),
            sg_timestamp_present: b(raw, "sg_timestamp_present"),
            sg_timestamp_fresh: b(raw, "sg_timestamp_fresh"),
            sg_mac_valid: b(raw, "sg_mac_valid"),
            sg_body_bytes: i64v(raw, "sg_body_bytes"),
            sg_body_cap: i64v(raw, "sg_body_cap"),
            rt_event_type: s(raw, "rt_event_type"),
            rt_allowed_events: strings(raw, "rt_allowed_events"),
            rt_enabled: b(raw, "rt_enabled"),
            rt_filters_match: b(raw, "rt_filters_match"),
            rt_profile_bound: b(raw, "rt_profile_bound"),
            rt_profile_rejected: b(raw, "rt_profile_rejected"),
            rt_deliver_only: b(raw, "rt_deliver_only"),
            rt_cron_job: b(raw, "rt_cron_job"),
            rt_coalesce: b(raw, "rt_coalesce"),
            rt_deliver_target: s(raw, "rt_deliver_target"),
            az_platform: s(raw, "az_platform"),
            az_is_group: b(raw, "az_is_group"),
            az_policy: s(raw, "az_policy"),
            az_opted_in: b(raw, "az_opted_in"),
            az_allowlisted: b(raw, "az_allowlisted"),
            az_per_group_allowed: b(raw, "az_per_group_allowed"),
            az_has_principal: b(raw, "az_has_principal"),
            az_broadcast: b(raw, "az_broadcast"),
            az_free_response: b(raw, "az_free_response"),
            az_require_mention: b(raw, "az_require_mention"),
            az_mention: b(raw, "az_mention"),
            mn_platform: s(raw, "mn_platform"),
            mn_is_group: b(raw, "mn_is_group"),
            mn_text: s(raw, "mn_text"),
            mn_starts_slash: b(raw, "mn_starts_slash"),
            mn_reply_to_bot: b(raw, "mn_reply_to_bot"),
            mn_mentions_bot: b(raw, "mn_mentions_bot"),
            mn_pattern_match: b(raw, "mn_pattern_match"),
            mn_spoken_mention: b(raw, "mn_spoken_mention"),
            mn_free_response: b(raw, "mn_free_response"),
            mn_require_mention: b(raw, "mn_require_mention"),
            mn_broadcast: b(raw, "mn_broadcast"),
            md_platform: s(raw, "md_platform"),
            md_detected_type: s(raw, "md_detected_type"),
            md_content_type: s(raw, "md_content_type"),
            md_size: i64v(raw, "md_size"),
            md_type_max: i64v(raw, "md_type_max"),
            md_voice_supported: b(raw, "md_voice_supported"),
            md_text_inject_bytes: i64v(raw, "md_text_inject_bytes"),
            md_text_inject_cap: i64v(raw, "md_text_inject_cap"),
            md_message_chars: i64v(raw, "md_message_chars"),
            md_message_cap: i64v(raw, "md_message_cap"),
            rp_platform: s(raw, "rp_platform"),
            rp_corp_id: s(raw, "rp_corp_id"),
            rp_user_id: s(raw, "rp_user_id"),
            rp_msgid: s(raw, "rp_msgid"),
            rp_req_id: s(raw, "rp_req_id"),
            rp_reply_to: s(raw, "rp_reply_to"),
            rp_cached_req_id: s(raw, "rp_cached_req_id"),
            rp_is_duplicate: b(raw, "rp_is_duplicate"),
            rp_profile: s(raw, "rp_profile"),
            rp_route: s(raw, "rp_route"),
            rp_delivery_id: s(raw, "rp_delivery_id"),
            rp_chat_id: s(raw, "rp_chat_id"),
            rp_owner_prefix: s(raw, "rp_owner_prefix"),
            cr_key: s(raw, "cr_key"),
            cr_platform: s(raw, "cr_platform"),
            cr_declared_owner: s(raw, "cr_declared_owner"),
            cr_runs_adapter: b(raw, "cr_runs_adapter"),
            cr_is_policy: b(raw, "cr_is_policy"),
            rf_chat_known: b(raw, "rf_chat_known"),
            rf_profile_served: b(raw, "rf_profile_served"),
            rf_profile_bound: b(raw, "rf_profile_bound"),
            rf_parked: b(raw, "rf_parked"),
            rf_delivery_owner: b(raw, "rf_delivery_owner"),
            rf_group_req_id: b(raw, "rf_group_req_id"),
            rf_bridge_paired: b(raw, "rf_bridge_paired"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (kind is the serde internal tag; field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SignatureVerdict {
    pub refusal: String,
    pub accepted: bool,
    pub family: String,
    pub status: i64,
    pub replay_safe: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoutingVerdict {
    pub decision: String,
    pub event_type: String,
    pub reason: String,
    pub status: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuthorizationVerdict {
    pub admitted: bool,
    pub scope: String,
    pub matched_entry: String,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MentionVerdict {
    pub process: bool,
    pub translated_text: String,
    pub reason: String,
    pub command: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaVerdict {
    pub final_type: String,
    pub rejected: bool,
    pub downgraded: bool,
    pub eligible: bool,
    pub injected: bool,
    pub reason: String,
    pub chunks: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentityVerdict {
    pub key: String,
    pub dedupe_key: String,
    pub reply_req_id: String,
    pub session_chat_id: String,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CredentialVerdict {
    pub owner: String,
    pub shared: bool,
    pub strip: bool,
    pub reason: String,
    pub credential: bool,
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
    Signature(SignatureVerdict),
    Routing(RoutingVerdict),
    Authorization(AuthorizationVerdict),
    Mention(MentionVerdict),
    Media(MediaVerdict),
    Identity(IdentityVerdict),
    Credential(CredentialVerdict),
    Refusal(RefusalVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

fn allowed_families(scheme: &str) -> Vec<&'static str> {
    if scheme.is_empty() {
        return SG_FAMILY_ORDER[..5].to_vec();
    }
    match scheme {
        "generic" => vec!["standard", "v2"],
        "github" => vec!["github"],
        "gitlab" => vec!["gitlab", "standard"],
        "linear" => vec!["linear"],
        _ => Vec::new(),
    }
}

// webhook._validate_signature + _read_authenticated_body: missing/blank secret fails closed,
// INSECURE_NO_AUTH is loopback-only, body cap runs before signature work, and body-only V1 is never
// accepted because its signature never expires.
pub fn signature_decision(facts: &GatewayFacts) -> SignatureVerdict {
    let mut refusal = String::new();
    let mut accepted = false;
    let mut status = 200i64;
    let mut family = facts.sg_family.clone();
    let mut replay_safe = true;

    if !facts.sg_secret_usable {
        refusal = String::from("missing_secret");
        status = 403;
    } else if facts.sg_insecure && !facts.sg_loopback {
        refusal = String::from("insecure_non_loopback");
        status = 403;
    } else if facts.sg_body_bytes > facts.sg_body_cap {
        refusal = String::from("payload_too_large");
        status = 413;
    } else if facts.sg_insecure {
        accepted = true;
        family = String::from("insecure");
    } else if family.is_empty() {
        refusal = String::from("no_signature_header");
        status = 404;
    } else if family == "v1" {
        refusal = String::from("legacy_v1_replayable");
        status = 404;
        replay_safe = false;
    } else {
        let allowed = allowed_families(&facts.sg_scheme);
        if !allowed.contains(&family.as_str()) {
            refusal = String::from("signature_pin_mismatch");
            status = 404;
        } else if family == "standard" || family == "v2" {
            if !facts.sg_timestamp_present {
                refusal = String::from("missing_timestamp");
                status = 404;
            } else if !facts.sg_timestamp_fresh {
                refusal = String::from("timestamp_stale");
                status = 404;
            } else if !facts.sg_mac_valid {
                refusal = String::from("invalid_signature");
                status = 404;
            } else {
                accepted = true;
            }
        } else if !facts.sg_mac_valid {
            refusal = String::from("invalid_signature");
            status = 404;
        } else {
            accepted = true;
        }
    }
    SignatureVerdict {
        refusal,
        accepted,
        family,
        status,
        replay_safe,
    }
}

// webhook._handle_webhook: profile binding, route enabled, allowed events, filters, then the
// deliver_only / cron_job / coalesce branches. deliver_only with a log target is refused at config.
pub fn routing_decision(facts: &GatewayFacts) -> RoutingVerdict {
    let mut decision = String::from("dispatch");
    let mut reason = String::new();
    let mut status = 202i64;
    let trimmed = facts.rt_event_type.trim();
    let event_type = if trimmed.is_empty() {
        String::from("unknown")
    } else {
        trimmed.to_owned()
    };

    if facts.rt_profile_rejected {
        decision = String::from("refused");
        reason = String::from("profile_rejected");
        status = 404;
    } else if !facts.rt_profile_bound {
        decision = String::from("refused");
        reason = String::from("profile_mismatch");
        status = 404;
    } else if !facts.rt_enabled {
        decision = String::from("refused");
        reason = String::from("route_disabled");
        status = 403;
    } else if !facts.rt_allowed_events.is_empty()
        && !facts
            .rt_allowed_events
            .iter()
            .any(|item| item == &event_type)
    {
        decision = String::from("ignored");
        reason = String::from("event_not_allowed");
        status = 200;
    } else if !facts.rt_filters_match {
        decision = String::from("ignored");
        reason = String::from("filter_drop");
        status = 200;
    } else if facts.rt_deliver_only
        && (facts.rt_deliver_target.is_empty() || facts.rt_deliver_target == "log")
    {
        decision = String::from("refused");
        reason = String::from("deliver_only_needs_target");
        status = 403;
    } else if facts.rt_cron_job {
        decision = String::from("cron");
        reason = String::from("cron_trigger");
        status = 202;
    } else if facts.rt_deliver_only {
        decision = String::from("deliver_only");
        reason = String::from("direct_delivery");
        status = 200;
    } else if facts.rt_coalesce {
        decision = String::from("coalesced");
        reason = String::from("debounced");
        status = 202;
    }
    RoutingVerdict {
        decision,
        event_type,
        reason,
        status,
    }
}

// access_policy_mixin._is_dm_intake_allowed / _is_group_allowed, WeCom's per-group sender
// allowlist, and whatsapp_common._should_process_message's mention_required gate.
pub fn authorization_decision(facts: &GatewayFacts) -> AuthorizationVerdict {
    let mut admitted = false;
    let mut refusal = String::new();
    let scope = if facts.az_is_group { "group" } else { "dm" };
    let matched_entry = if facts.az_allowlisted {
        String::from("allowlist")
    } else {
        String::new()
    };
    let policy = facts.az_policy.trim().to_ascii_lowercase();

    if facts.az_broadcast {
        refusal = String::from("broadcast_filter");
    } else if !facts.az_has_principal {
        refusal = String::from("blank_principal");
    } else if facts.az_is_group {
        if policy != "open" && policy != "allowlist" {
            refusal = String::from("group_policy");
        } else if policy == "allowlist" && !facts.az_allowlisted {
            refusal = String::from("group_not_allowed");
        } else if !facts.az_per_group_allowed {
            refusal = String::from("sender_not_allowed");
        } else if facts.az_require_mention && !facts.az_free_response && !facts.az_mention {
            refusal = String::from("mention_required");
        } else {
            admitted = true;
        }
    } else if policy == "pairing" {
        admitted = true;
    } else if policy == "allowlist" {
        admitted = facts.az_allowlisted;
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
        matched_entry,
        refusal,
    }
}

// whatsapp_common._should_process_message group branch + WeCom's "@Bot /cmd" -> "/cmd".
pub fn mention_decision(facts: &GatewayFacts) -> MentionVerdict {
    let mut process = false;
    let reason: String;
    let mut translated = facts.mn_text.clone();
    let mut command = false;

    if facts.mn_broadcast {
        reason = String::from("broadcast");
    } else if !facts.mn_is_group {
        process = true;
        reason = String::from("dm");
    } else if facts.mn_platform == "wecom" {
        let stripped = translated.trim();
        if stripped.starts_with('@') {
            translated = match stripped.find(char::is_whitespace) {
                Some(idx) => stripped[idx..].trim().to_owned(),
                None => String::new(),
            };
        } else {
            translated = stripped.to_owned();
        }
        process = true;
        reason = String::from("wecom_group");
    } else if facts.mn_free_response || !facts.mn_require_mention {
        process = true;
        reason = if facts.mn_free_response {
            String::from("free_response")
        } else {
            String::from("mention_not_required")
        };
    } else if facts.mn_starts_slash {
        process = true;
        reason = String::from("command");
        command = true;
    } else if facts.mn_reply_to_bot {
        process = true;
        reason = String::from("reply_to_bot");
    } else if facts.mn_mentions_bot {
        process = true;
        reason = String::from("mention");
    } else if facts.mn_spoken_mention {
        process = true;
        reason = String::from("spoken_mention");
    } else if facts.mn_pattern_match {
        process = true;
        reason = String::from("mention_pattern");
    } else {
        reason = String::from("mention_required");
    }

    if !process {
        translated.clear();
    }
    if process {
        command = translated.trim().starts_with('/');
    }
    MentionVerdict {
        process,
        translated_text: translated,
        reason,
        command,
    }
}

// plugins/platforms/wecom/media.py::_apply_file_size_limits. A voice note with an unsupported
// MIME is downgraded to file; an over-cap image/video/voice is downgraded; anything over the
// 20MB absolute cap is rejected. Upload chunking is derived from the pinned 512K chunk size.
pub fn media_decision(facts: &GatewayFacts) -> MediaVerdict {
    let mut final_type = facts.md_detected_type.trim().to_ascii_lowercase();
    if final_type.is_empty() {
        final_type = String::from("file");
    }
    let mut rejected = false;
    let mut downgraded = false;
    let mut reason = String::new();
    let content_type = facts.md_content_type.trim().to_ascii_lowercase();

    if facts.md_size > WC_FILE_MAX_BYTES {
        rejected = true;
        reason = String::from("file_too_large");
    } else if final_type == "voice" && !content_type.is_empty() && !facts.md_voice_supported {
        final_type = String::from("file");
        downgraded = true;
        reason = String::from("voice_format_downgraded");
    } else if facts.md_type_max > 0 && facts.md_size > facts.md_type_max {
        final_type = String::from("file");
        downgraded = true;
        reason = String::from("size_downgraded");
    }

    let chunks = if facts.md_size > 0 {
        (facts.md_size + WC_UPLOAD_CHUNK_SIZE - 1) / WC_UPLOAD_CHUNK_SIZE
    } else {
        0
    };
    let eligible = !rejected && chunks <= WC_MAX_UPLOAD_CHUNKS;
    let injected = eligible && facts.md_text_inject_bytes <= facts.md_text_inject_cap;
    MediaVerdict {
        final_type,
        rejected,
        downgraded,
        eligible,
        injected,
        reason,
        chunks,
    }
}

// Minimal URL-safe base64 encoder (stdlib only) matching Python's urlsafe_b64encode(...).rstrip('=').
fn b64url(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0usize;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    let rest = input.len() - i;
    if rest == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
    } else if rest == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
    }
    out
}

fn json_string(raw: &str) -> String {
    let mut out = String::from("\"");
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

// WeCom corp:user chat key + msgid dedup + quote-aware req_id; webhook's versioned delivery
// identity (profile, route, delivery_id -> webhook:v2:<b64url canonical tuple>); WhatsApp chat id.
pub fn identity_decision(facts: &GatewayFacts) -> IdentityVerdict {
    let platform = facts.rp_platform.as_str();
    let msg_id = if !facts.rp_msgid.trim().is_empty() {
        facts.rp_msgid.trim().to_owned()
    } else if !facts.rp_req_id.trim().is_empty() {
        facts.rp_req_id.trim().to_owned()
    } else {
        String::from("generated")
    };
    let reply_to = facts.rp_reply_to.trim();
    let reply_req_id = if !reply_to.is_empty() && !reply_to.starts_with("quote:") {
        facts.rp_cached_req_id.clone()
    } else {
        String::new()
    };

    let (mut key, dedupe_key, session_chat_id);
    if platform == "wecom" {
        let corp = facts.rp_corp_id.trim();
        let user = facts.rp_user_id.trim();
        key = if corp.is_empty() {
            user.to_owned()
        } else {
            format!("{}:{}", corp, user)
        };
        dedupe_key = msg_id;
        session_chat_id = key.clone();
    } else if platform == "webhook" {
        let profile = if facts.rp_profile.is_empty() {
            "default"
        } else {
            facts.rp_profile.trim()
        };
        let tuple_text = format!(
            "[{},{},{}]",
            json_string(profile),
            json_string(facts.rp_route.trim()),
            json_string(facts.rp_delivery_id.trim())
        );
        dedupe_key = tuple_text.clone();
        session_chat_id = format!("webhook:v2:{}", b64url(tuple_text.as_bytes()));
        key = facts.rp_route.trim().to_owned();
    } else {
        key = facts.rp_chat_id.trim().to_owned();
        dedupe_key = msg_id;
        session_chat_id = key.clone();
    }
    if !facts.rp_owner_prefix.is_empty() && !key.starts_with(facts.rp_owner_prefix.as_str()) {
        key = format!("{}{}", facts.rp_owner_prefix, key);
    }
    IdentityVerdict {
        key,
        dedupe_key,
        reply_req_id,
        session_chat_id,
        duplicate: facts.rp_is_duplicate,
    }
}

fn aliases_for(pid: &str) -> &'static [&'static str] {
    ENV_ALIASES
        .iter()
        .find(|(name, _)| *name == pid)
        .map(|(_, prefixes)| *prefixes)
        .unwrap_or(&[])
}

fn shared_for(pid: &str) -> &'static [&'static str] {
    SHARED_WITH_TOOLS
        .iter()
        .find(|(name, _)| *name == pid)
        .map(|(_, prefixes)| *prefixes)
        .unwrap_or(&[])
}

// hermes_cli.profile_channels.ChannelKeyIndex.platform_for: declared key wins, then the longest
// owned prefix; a prefix shared with tools is kept unless the source runs that adapter (or the key
// is an authorization/policy key, which is always channel-owned).
pub fn credential_decision(facts: &GatewayFacts) -> CredentialVerdict {
    let pid = facts.cr_platform.trim().to_ascii_lowercase();
    let key = facts.cr_key.trim();
    let canonical = format!("{}_", pid.to_ascii_uppercase().replace('-', "_"));

    let mut prefixes: Vec<&str> = vec![canonical.as_str()];
    for prefix in aliases_for(&pid) {
        if !prefixes.contains(prefix) {
            prefixes.push(*prefix);
        }
    }
    for prefix in shared_for(&pid) {
        if !prefixes.contains(prefix) {
            prefixes.push(*prefix);
        }
    }
    prefixes.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));

    let mut owner = facts.cr_declared_owner.trim().to_owned();
    if owner.is_empty() {
        for prefix in &prefixes {
            if key.starts_with(*prefix) {
                owner = (*prefix).to_owned();
                break;
            }
        }
    }
    let shared = !owner.is_empty()
        && shared_for(&pid)
            .iter()
            .any(|prefix| key.starts_with(*prefix));
    let (strip, reason) = if owner.is_empty() {
        (false, "not_a_channel_key")
    } else if shared && !facts.cr_runs_adapter && !facts.cr_is_policy {
        (false, "shared_tool_key_kept")
    } else if facts.cr_is_policy {
        (true, "policy_key_stripped")
    } else {
        (true, "channel_key_stripped")
    };
    let credential = CREDENTIAL_SUFFIXES
        .iter()
        .any(|suffix| key.ends_with(*suffix));

    CredentialVerdict {
        owner,
        shared,
        strip,
        reason: String::from(reason),
        credential,
    }
}

// gateway/AGENTS.md: one identity per inbound event, intake vs delivery adapter, fail closed on
// an unbound/parked profile and never deliver through the wrong bot. Deterministic ladder order.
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
    } else if !facts.rf_bridge_paired {
        refusal = String::from("bridge_unpaired");
        status = 503;
        retryable = true;
    } else if !facts.rf_group_req_id {
        refusal = String::from("no_reply_req_id");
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
        "signature" => Some(GatewayVerdict::Signature(signature_decision(facts))),
        "routing" => Some(GatewayVerdict::Routing(routing_decision(facts))),
        "authorization" => Some(GatewayVerdict::Authorization(authorization_decision(facts))),
        "mention" => Some(GatewayVerdict::Mention(mention_decision(facts))),
        "media" => Some(GatewayVerdict::Media(media_decision(facts))),
        "identity" => Some(GatewayVerdict::Identity(identity_decision(facts))),
        "credential" => Some(GatewayVerdict::Credential(credential_decision(facts))),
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
            "sg_secret_usable": true, "sg_loopback": true, "sg_timestamp_present": true,
            "sg_timestamp_fresh": true, "sg_mac_valid": true, "sg_body_cap": WEBHOOK_DEFAULT_BODY_CAP,
            "rt_enabled": true, "rt_filters_match": true, "rt_profile_bound": true,
            "rt_deliver_target": "telegram",
            "az_platform": "whatsapp", "az_policy": "pairing", "az_has_principal": true,
            "az_per_group_allowed": true,
            "mn_platform": "whatsapp", "mn_text": "hello",
            "md_platform": "wecom", "md_detected_type": "image", "md_content_type": "image/png",
            "md_size": 1024, "md_type_max": WC_IMAGE_MAX_BYTES, "md_voice_supported": true,
            "md_text_inject_cap": WA_TEXT_INJECT_CAP, "md_message_cap": WC_MAX_MESSAGE_LENGTH,
            "rp_platform": "wecom", "rp_corp_id": "corp1", "rp_user_id": "alice",
            "rp_msgid": "msgid-1", "rp_req_id": "req-1", "rp_cached_req_id": "req-1",
            "rp_profile": "default", "rp_route": "git", "rp_delivery_id": "d1",
            "cr_key": "WECOM_BOT_ID", "cr_platform": "wecom", "cr_runs_adapter": true,
            "rf_chat_known": true, "rf_profile_served": true, "rf_profile_bound": true,
            "rf_delivery_owner": true, "rf_group_req_id": true, "rf_bridge_paired": true,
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
    fn body_only_v1_and_pin_mismatch_are_refused() {
        assert_eq!(
            signature_decision(&facts_with(json!({"sg_family": "v1"}))).refusal,
            "legacy_v1_replayable"
        );
        assert_eq!(
            signature_decision(&facts_with(
                json!({"sg_family": "v2", "sg_scheme": "linear"})
            ))
            .refusal,
            "signature_pin_mismatch"
        );
        assert!(
            signature_decision(&facts_with(json!({
                "sg_family": "github", "sg_scheme": "github"
            })))
            .accepted
        );
    }

    #[test]
    fn v2_requires_a_fresh_timestamp() {
        assert_eq!(
            signature_decision(&facts_with(json!({
                "sg_family": "v2", "sg_scheme": "generic", "sg_timestamp_present": false
            })))
            .refusal,
            "missing_timestamp"
        );
        assert_eq!(
            signature_decision(&facts_with(json!({
                "sg_family": "v2", "sg_scheme": "generic", "sg_timestamp_fresh": false
            })))
            .refusal,
            "timestamp_stale"
        );
    }

    #[test]
    fn routing_branch_order_is_stable() {
        assert_eq!(
            routing_decision(&facts_with(
                json!({"rt_cron_job": true, "rt_coalesce": true})
            ))
            .decision,
            "cron"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_deliver_only": true}))).decision,
            "deliver_only"
        );
        assert_eq!(
            routing_decision(&facts_with(
                json!({"rt_event_type": "ping", "rt_allowed_events": ["push"]})
            ))
            .reason,
            "event_not_allowed"
        );
    }

    #[test]
    fn dm_pairing_admits_but_group_pairing_does_not() {
        assert!(authorization_decision(&facts_with(json!({}))).admitted);
        assert_eq!(
            authorization_decision(&facts_with(json!({"az_is_group": true}))).refusal,
            "group_policy"
        );
        assert_eq!(
            authorization_decision(&facts_with(json!({"az_broadcast": true}))).refusal,
            "broadcast_filter"
        );
    }

    #[test]
    fn wecom_group_command_is_translated() {
        let verdict = mention_decision(&facts_with(json!({
            "mn_platform": "wecom", "mn_is_group": true, "mn_text": "@Bot /approve ok"
        })));
        assert_eq!(verdict.translated_text, "/approve ok");
        assert!(verdict.command);
    }

    #[test]
    fn media_ladder_downgrades_then_rejects() {
        assert_eq!(
            media_decision(&facts_with(json!({"md_size": WC_IMAGE_MAX_BYTES + 1}))).final_type,
            "file"
        );
        let rejected = media_decision(&facts_with(json!({
            "md_detected_type": "file", "md_type_max": 0, "md_size": WC_FILE_MAX_BYTES + 1
        })));
        assert!(rejected.rejected);
        assert!(!rejected.eligible);
    }

    #[test]
    fn webhook_identity_is_versioned_and_deterministic() {
        let verdict = identity_decision(&facts_with(json!({
            "rp_platform": "webhook", "rp_profile": "work", "rp_route": "git", "rp_delivery_id": "d1"
        })));
        assert_eq!(verdict.dedupe_key, "[\"work\",\"git\",\"d1\"]");
        assert!(verdict.session_chat_id.starts_with("webhook:v2:"));
        assert_eq!(
            identity_decision(&facts_with(json!({"rp_reply_to": "quote:msgid-1"}))).reply_req_id,
            ""
        );
    }

    #[test]
    fn shared_prefix_is_kept_unless_the_adapter_ran() {
        let kept = credential_decision(&facts_with(json!({
            "cr_key": "TWILIO_ACCOUNT_SID", "cr_platform": "sms", "cr_runs_adapter": false
        })));
        assert!(!kept.strip);
        assert_eq!(kept.reason, "shared_tool_key_kept");
        let stripped = credential_decision(&facts_with(json!({
            "cr_key": "TWILIO_ACCOUNT_SID", "cr_platform": "sms", "cr_runs_adapter": true
        })));
        assert!(stripped.strip);
        assert!(stripped.credential);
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
    fn diagnostics_never_carry_the_secret_marker() {
        let marker = "ghp_supersecret";
        let f = facts_with(json!({
            "secret_marker": marker, "sg_family": "github", "sg_scheme": "github"
        }));
        let verdict = decide(&f, "signature").expect("verdict");
        let encoded = serde_json::to_string(&verdict).expect("serialize");
        assert!(!encoded.contains(marker));
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&GatewayFacts::default(), "not_a_kind").is_none());
    }
}
