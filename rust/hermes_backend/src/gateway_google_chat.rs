// Pure decision core for the Google Chat platform adapter and its webhook/Pub-Sub ingress.
// This is a decision core, not a transport, an HTTP client, an OAuth engine or a delivery
// mechanism. Every verdict is a verbatim mirror of a real Python fact-derivation over *injected*
// facts:
//
// * routing_decision — adapter.py event chain: profile binding, message/added-to-space/
//   removed-from-space/card-click/reaction/none classification, self-filter, dedup and the
//   /setup-files intercept (only MESSAGE envelopes reach the agent; membership events cache the
//   bot id, card clicks are ACK'd and deferred, reactions are dropped).
// * authorization_decision — access_policy_mixin.py DM/group intake policy chain plus Google
//   Chat's space-membership gate, bot-source filter and the /setup-files sender check.
// * presentation_decision — cards.py Markdown -> Chat markup conversion, card-vs-text selection,
//   numbered clarify labels and adapter.py text length cap / chunk ladder.
// * attachment_decision — adapter.py attachment gates: sender authorization, Drive-picker vs
//   bot-media resourceName, the Google-owned https host check on downloadUri, and MIME->type.
// * identity_decision — space/thread/reply identity: DM main-flow vs side-thread heuristic,
//   persisted thread count, reply-thread resolution (metadata -> reply_to -> last inbound),
//   canonical email user id and msg-name dedupe key.
// * command_decision — adapter.py slash-command rewriting (/cmd_<id>) and setup_files.py
//   subcommand parsing (status/start/revoke/exchange).
// * delivery_decision — adapter.py outbound target resolution (explicit space -> home space),
//   reply-thread option and body key (text/cardsV2/attachment).
// * refusal_decision — gateway/AGENTS.md one-identity / intake-vs-delivery / fail-closed profile
//   ladder: parked or unbound profile, unknown space, non-member, wrong bot and Google Chat HTTP
//   retryable ingress (ParkedRouteRefused 503).
//
// Constants are pinned by the fixture schema and re-read from the real sources by
// migration/gen_gateway_google_chat_fixtures.py. Nothing here reads a clock, env var, config,
// filesystem or profile scope, mints randomness, opens a socket or writes to ~/.hermes. No key,
// token or secret marker is ever copied into a verdict. rust/hermes_contracts::gateway_adapters
// is a field-name mirror only and is never duplicated here.
//
// Fixtures: migration/fixtures/gateway_google_chat.json (generator
// migration/gen_gateway_google_chat_fixtures.py, freshness guard
// migration/test_gateway_google_chat_parity.py).

use serde::{Deserialize, Serialize};
use serde_json::Value;

// --------------------------------------------------------------------------- #
// Pinned constants (mirrors of the ast-read Python sources)
// --------------------------------------------------------------------------- #

pub const GC_MAX_TEXT_LENGTH: i64 = 4000;
pub const GC_CHAT_API_LIMIT: i64 = 4096;
pub const GC_DEFAULT_MAX_BYTES: i64 = 16 * 1024 * 1024;
pub const GC_TRUSTED_ATTACHMENT_HOSTS: [&str; 8] = [
    "googleapis.com",
    "chat.google.com",
    "drive.google.com",
    "docs.google.com",
    "lh3.googleusercontent.com",
    "lh4.googleusercontent.com",
    "lh5.googleusercontent.com",
    "lh6.googleusercontent.com",
];
pub const GC_MIME_MESSAGE_TYPES: [(&str, &str); 3] = [
    ("image/", "photo"),
    ("audio/", "audio"),
    ("video/", "video"),
];
pub const GC_DM_SPACE_TYPES: [&str; 2] = ["DIRECT_MESSAGE", "DM"];
pub const GC_THREAD_KEYS: [&str; 3] = ["thread_id", "thread_name", "thread_ts"];
pub const GC_REPLY_MESSAGE_OPTION: &str = "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD";
pub const ACCESS_OPTIN_TRUTHY: [&str; 3] = ["1", "true", "yes"];
pub const GC_SETUP_COMMAND: &str = "/setup-files";
pub const GC_LEGACY_USER_IDENTITY: &str = "__legacy__";
pub const GC_TYPING_CONSUMED_SENTINEL: &str = "<consumed>";
pub const GC_CLARIFY_MAX_LABEL_COLS: i64 = 48;
pub const GC_CARD_ID_DEFAULT: &str = "hermes-card";
pub const GC_DRIVE_FILE_SOURCE: &str = "DRIVE_FILE";
pub const GC_OAUTH_SCOPES: [&str; 1] = ["https://www.googleapis.com/auth/chat.messages.create"];
pub const GC_CARD_WIDGET_TYPES: [&str; 9] = [
    "button_list",
    "buttons",
    "decorated_text",
    "divider",
    "image",
    "selection",
    "selection_input",
    "text",
    "text_paragraph",
];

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

// --------------------------------------------------------------------------- #
// One injected fact bundle (no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GatewayFacts {
    #[serde(default)]
    pub secret_marker: String,

    // routing
    #[serde(default)]
    pub rt_event: String,
    #[serde(default)]
    pub rt_format: String,
    #[serde(default)]
    pub rt_message_type: String,
    #[serde(default)]
    pub rt_sender_is_bot: bool,
    #[serde(default)]
    pub rt_is_duplicate: bool,
    #[serde(default)]
    pub rt_setup_intercept: bool,
    #[serde(default)]
    pub rt_profile_bound: bool,
    #[serde(default)]
    pub rt_route_enabled: bool,
    #[serde(default)]
    pub rt_msg_name: String,

    // authorization
    #[serde(default)]
    pub az_is_group: bool,
    #[serde(default)]
    pub az_has_principal: bool,
    #[serde(default)]
    pub az_policy: String,
    #[serde(default)]
    pub az_opted_in: bool,
    #[serde(default)]
    pub az_allowlisted: bool,
    #[serde(default)]
    pub az_space_member: bool,
    #[serde(default)]
    pub az_sender_is_bot: bool,
    #[serde(default)]
    pub az_broadcast: bool,
    #[serde(default)]
    pub az_setup_command: bool,
    #[serde(default)]
    pub az_sender_authorized: bool,

    // presentation
    #[serde(default)]
    pub pr_is_card: bool,
    #[serde(default)]
    pub pr_has_fenced_code: bool,
    #[serde(default)]
    pub pr_has_inline_code: bool,
    #[serde(default)]
    pub pr_has_header: bool,
    #[serde(default)]
    pub pr_has_link: bool,
    #[serde(default)]
    pub pr_has_bold: bool,
    #[serde(default)]
    pub pr_has_invisible: bool,
    #[serde(default)]
    pub pr_chars: i64,
    #[serde(default)]
    pub pr_cap: i64,
    #[serde(default)]
    pub pr_long_label: bool,

    // attachment
    #[serde(default)]
    pub at_present: bool,
    #[serde(default)]
    pub at_sender_authorized: bool,
    #[serde(default)]
    pub at_source: String,
    #[serde(default)]
    pub at_has_resource_name: bool,
    #[serde(default)]
    pub at_has_download_uri: bool,
    #[serde(default)]
    pub at_uri_https: bool,
    #[serde(default)]
    pub at_uri_google_owned: bool,
    #[serde(default)]
    pub at_data_available: bool,
    #[serde(default)]
    pub at_mime: String,
    #[serde(default)]
    pub at_has_text: bool,

    // identity
    #[serde(default)]
    pub id_space_name: String,
    #[serde(default)]
    pub id_space_type: String,
    #[serde(default)]
    pub id_thread_name: String,
    #[serde(default)]
    pub id_thread_count: i64,
    #[serde(default)]
    pub id_msg_name: String,
    #[serde(default)]
    pub id_is_duplicate: bool,
    #[serde(default)]
    pub id_sender_email: String,
    #[serde(default)]
    pub id_sender_resource: String,
    #[serde(default)]
    pub id_reply_to: String,
    #[serde(default)]
    pub id_meta_thread_id: String,
    #[serde(default)]
    pub id_meta_thread_name: String,
    #[serde(default)]
    pub id_meta_thread_ts: String,
    #[serde(default)]
    pub id_meta_job_id: String,
    #[serde(default)]
    pub id_last_inbound_thread: String,

    // command
    #[serde(default)]
    pub cm_has_slash: bool,
    #[serde(default)]
    pub cm_command_id: String,
    #[serde(default)]
    pub cm_text: String,
    #[serde(default)]
    pub cm_sender_authorized: bool,

    // delivery
    #[serde(default)]
    pub dl_chat_id: String,
    #[serde(default)]
    pub dl_space_known: bool,
    #[serde(default)]
    pub dl_is_card: bool,
    #[serde(default)]
    pub dl_thread_id: String,
    #[serde(default)]
    pub dl_has_home: bool,
    #[serde(default)]
    pub dl_home_space: String,
    #[serde(default)]
    pub dl_is_cron: bool,
    #[serde(default)]
    pub dl_is_attachment: bool,

    // refusal
    #[serde(default)]
    pub rf_profile_served: bool,
    #[serde(default)]
    pub rf_profile_bound: bool,
    #[serde(default)]
    pub rf_parked: bool,
    #[serde(default)]
    pub rf_space_known: bool,
    #[serde(default)]
    pub rf_space_member: bool,
    #[serde(default)]
    pub rf_delivery_owner: bool,
    #[serde(default)]
    pub rf_intake_owner: bool,
    #[serde(default)]
    pub rf_msg_name: String,
    #[serde(default)]
    pub rf_http_mode: bool,
}

impl GatewayFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            secret_marker: s(raw, "secret_marker"),
            rt_event: s(raw, "rt_event"),
            rt_format: s(raw, "rt_format"),
            rt_message_type: s(raw, "rt_message_type"),
            rt_sender_is_bot: b(raw, "rt_sender_is_bot"),
            rt_is_duplicate: b(raw, "rt_is_duplicate"),
            rt_setup_intercept: b(raw, "rt_setup_intercept"),
            rt_profile_bound: b(raw, "rt_profile_bound"),
            rt_route_enabled: b(raw, "rt_route_enabled"),
            rt_msg_name: s(raw, "rt_msg_name"),
            az_is_group: b(raw, "az_is_group"),
            az_has_principal: b(raw, "az_has_principal"),
            az_policy: s(raw, "az_policy"),
            az_opted_in: b(raw, "az_opted_in"),
            az_allowlisted: b(raw, "az_allowlisted"),
            az_space_member: b(raw, "az_space_member"),
            az_sender_is_bot: b(raw, "az_sender_is_bot"),
            az_broadcast: b(raw, "az_broadcast"),
            az_setup_command: b(raw, "az_setup_command"),
            az_sender_authorized: b(raw, "az_sender_authorized"),
            pr_is_card: b(raw, "pr_is_card"),
            pr_has_fenced_code: b(raw, "pr_has_fenced_code"),
            pr_has_inline_code: b(raw, "pr_has_inline_code"),
            pr_has_header: b(raw, "pr_has_header"),
            pr_has_link: b(raw, "pr_has_link"),
            pr_has_bold: b(raw, "pr_has_bold"),
            pr_has_invisible: b(raw, "pr_has_invisible"),
            pr_chars: i64v(raw, "pr_chars"),
            pr_cap: i64v(raw, "pr_cap"),
            pr_long_label: b(raw, "pr_long_label"),
            at_present: b(raw, "at_present"),
            at_sender_authorized: b(raw, "at_sender_authorized"),
            at_source: s(raw, "at_source"),
            at_has_resource_name: b(raw, "at_has_resource_name"),
            at_has_download_uri: b(raw, "at_has_download_uri"),
            at_uri_https: b(raw, "at_uri_https"),
            at_uri_google_owned: b(raw, "at_uri_google_owned"),
            at_data_available: b(raw, "at_data_available"),
            at_mime: s(raw, "at_mime"),
            at_has_text: b(raw, "at_has_text"),
            id_space_name: s(raw, "id_space_name"),
            id_space_type: s(raw, "id_space_type"),
            id_thread_name: s(raw, "id_thread_name"),
            id_thread_count: i64v(raw, "id_thread_count"),
            id_msg_name: s(raw, "id_msg_name"),
            id_is_duplicate: b(raw, "id_is_duplicate"),
            id_sender_email: s(raw, "id_sender_email"),
            id_sender_resource: s(raw, "id_sender_resource"),
            id_reply_to: s(raw, "id_reply_to"),
            id_meta_thread_id: s(raw, "id_meta_thread_id"),
            id_meta_thread_name: s(raw, "id_meta_thread_name"),
            id_meta_thread_ts: s(raw, "id_meta_thread_ts"),
            id_meta_job_id: s(raw, "id_meta_job_id"),
            id_last_inbound_thread: s(raw, "id_last_inbound_thread"),
            cm_has_slash: b(raw, "cm_has_slash"),
            cm_command_id: s(raw, "cm_command_id"),
            cm_text: s(raw, "cm_text"),
            cm_sender_authorized: b(raw, "cm_sender_authorized"),
            dl_chat_id: s(raw, "dl_chat_id"),
            dl_space_known: b(raw, "dl_space_known"),
            dl_is_card: b(raw, "dl_is_card"),
            dl_thread_id: s(raw, "dl_thread_id"),
            dl_has_home: b(raw, "dl_has_home"),
            dl_home_space: s(raw, "dl_home_space"),
            dl_is_cron: b(raw, "dl_is_cron"),
            dl_is_attachment: b(raw, "dl_is_attachment"),
            rf_profile_served: b(raw, "rf_profile_served"),
            rf_profile_bound: b(raw, "rf_profile_bound"),
            rf_parked: b(raw, "rf_parked"),
            rf_space_known: b(raw, "rf_space_known"),
            rf_space_member: b(raw, "rf_space_member"),
            rf_delivery_owner: b(raw, "rf_delivery_owner"),
            rf_intake_owner: b(raw, "rf_intake_owner"),
            rf_msg_name: s(raw, "rf_msg_name"),
            rf_http_mode: b(raw, "rf_http_mode"),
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
    pub format: String,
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
pub struct PresentationVerdict {
    pub mode: String,
    pub markup: String,
    pub truncated: bool,
    pub chunks: i64,
    pub numbered: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttachmentVerdict {
    pub eligible: bool,
    pub channel: String,
    pub message_type: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentityVerdict {
    pub chat_id: String,
    pub chat_type: String,
    pub user_id: String,
    pub session_thread_id: String,
    pub session_chat_id: String,
    pub dedupe_key: String,
    pub reply_thread_id: String,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandVerdict {
    pub normalized_text: String,
    pub message_type: String,
    pub setup_action: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeliveryVerdict {
    pub target: String,
    pub thread_id: String,
    pub reply_option: String,
    pub body_key: String,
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
    Routing(RoutingVerdict),
    Authorization(AuthorizationVerdict),
    Presentation(PresentationVerdict),
    Attachment(AttachmentVerdict),
    Identity(IdentityVerdict),
    Command(CommandVerdict),
    Delivery(DeliveryVerdict),
    Refusal(RefusalVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

// adapter.py::_handle_pubsub_message + _prepare_inbound: profile binding first, then the
// event chain. Membership-created caches the bot id; membership-removed and card clicks are
// ACK'd; reactions and unknown envelopes are dropped; only MESSAGE events reach the agent after
// the self-filter, dedup guard and /setup-files intercept.
pub fn routing_decision(facts: &GatewayFacts) -> RoutingVerdict {
    let event = facts.rt_event.trim().to_owned();
    let mut fmt = facts.rt_format.trim().to_owned();
    if fmt.is_empty() {
        fmt = String::from("unknown");
    }
    let mut decision = String::from("drop");
    let reason: String;
    let mut status = 200i64;

    if !facts.rt_profile_bound {
        reason = String::from("profile_mismatch");
        status = 404;
    } else if !facts.rt_route_enabled {
        reason = String::from("route_disabled");
        status = 403;
    } else if event == "added_to_space" {
        decision = String::from("cache_bot_id");
        reason = String::from("bot_membership");
    } else if event == "removed_from_space" {
        decision = String::from("ack");
        reason = String::from("membership_removed");
    } else if event == "card_click" {
        decision = String::from("ack");
        reason = String::from("card_deferred");
    } else if event == "reaction" {
        reason = String::from("unsupported_event");
    } else if event == "unknown" {
        reason = String::from("unknown_envelope");
    } else if facts.rt_message_type.trim() != "MESSAGE" {
        reason = String::from("not_message");
    } else if facts.rt_sender_is_bot {
        reason = String::from("self_filter");
    } else if facts.rt_is_duplicate {
        reason = String::from("dedup");
    } else if facts.rt_setup_intercept {
        decision = String::from("intercept");
        reason = String::from("setup_files");
        status = 202;
    } else {
        decision = String::from("dispatch");
        reason = fmt.clone();
        status = 202;
    }
    RoutingVerdict {
        decision,
        event,
        format: fmt,
        reason,
        status,
    }
}

// access_policy_mixin._is_dm_intake_allowed / _is_group_allowed plus the Google Chat space-member
// gate, bot-source filter and the /setup-files sender authorization check.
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

    if facts.az_sender_is_bot {
        refusal = String::from("bot_source");
    } else if facts.az_broadcast {
        refusal = String::from("broadcast_filter");
    } else if !facts.az_has_principal {
        refusal = String::from("blank_principal");
    } else if facts.az_setup_command && !facts.az_sender_authorized {
        refusal = String::from("setup_unauthorized");
    } else if facts.az_is_group {
        if !facts.az_space_member {
            refusal = String::from("not_space_member");
        } else if policy == "open" || (policy == "allowlist" && facts.az_allowlisted) {
            admitted = true;
        } else if policy == "allowlist" {
            refusal = String::from("sender_not_allowed");
        } else {
            refusal = String::from("group_policy");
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

// cards.py format_message / card_spec_to_cards_v2 and adapter.py send/_chunk_text: card-vs-text
// selection, the Markdown -> Chat dialect flags, numbered clarify labels, the 4000-char cap and
// the ceil chunk count. The newline-preferring split itself stays in the live sender.
pub fn presentation_decision(facts: &GatewayFacts) -> PresentationVerdict {
    let mode = if facts.pr_is_card { "card" } else { "text" };
    let converted = facts.pr_has_fenced_code
        || facts.pr_has_inline_code
        || facts.pr_has_header
        || facts.pr_has_link
        || facts.pr_has_bold
        || facts.pr_has_invisible;
    let markup = if converted { "chat_markdown" } else { "plain" };
    let numbered = facts.pr_is_card && facts.pr_long_label;
    let cap = if facts.pr_cap > 0 {
        facts.pr_cap
    } else {
        GC_MAX_TEXT_LENGTH
    };
    let truncated = facts.pr_chars > cap;
    let chunks = if facts.pr_chars <= 0 {
        0
    } else {
        (facts.pr_chars + cap - 1) / cap
    };
    let reason = if truncated {
        "length_capped"
    } else if numbered {
        "clarify_numbered"
    } else if facts.pr_is_card {
        "card_render"
    } else if converted {
        "markdown_converted"
    } else {
        "plain_text"
    };
    PresentationVerdict {
        mode: String::from(mode),
        markup: String::from(markup),
        truncated,
        chunks,
        numbered,
        reason: String::from(reason),
    }
}

fn mime_message_type(mime: &str) -> &'static str {
    for (prefix, kind) in GC_MIME_MESSAGE_TYPES.iter().copied() {
        if !mime.is_empty() && mime.starts_with(prefix) {
            return kind;
        }
    }
    "document"
}

// adapter.py::_download_attachment + _is_google_owned_host: unauthorized senders lose attachments,
// Drive-picker shares without a resourceName need user OAuth, a resourceName uses the bot's
// media.download, and downloadUri is a last resort restricted to Google-owned https hosts.
pub fn attachment_decision(facts: &GatewayFacts) -> AttachmentVerdict {
    let mut channel = "none";
    let mut reason = "no_attachment";
    let mut eligible = false;

    if !facts.at_present {
        // no attachment on the message
    } else if !facts.at_sender_authorized {
        reason = "sender_not_authorized";
    } else if facts.at_source == GC_DRIVE_FILE_SOURCE && !facts.at_has_resource_name {
        channel = "user_oauth";
        reason = "drive_picker_needs_user_oauth";
    } else if facts.at_has_resource_name {
        channel = "bot_media";
        eligible = facts.at_data_available;
        reason = if eligible {
            "fetched"
        } else {
            "download_failed"
        };
    } else if facts.at_has_download_uri {
        if !facts.at_uri_https {
            reason = "download_uri_not_https";
        } else if !facts.at_uri_google_owned {
            reason = "download_uri_non_google_host";
        } else {
            channel = "uri_fallback";
            eligible = facts.at_data_available;
            reason = if eligible {
                "fetched"
            } else {
                "download_failed"
            };
        }
    } else {
        reason = "no_fetch_route";
    }

    let mut message_type = "text";
    if eligible && !facts.at_has_text {
        message_type = mime_message_type(facts.at_mime.trim().to_ascii_lowercase().as_str());
    }
    AttachmentVerdict {
        eligible,
        channel: String::from(channel),
        message_type: String::from(message_type),
        reason: String::from(reason),
    }
}

fn is_dm_space(space_type: &str) -> bool {
    GC_DM_SPACE_TYPES.contains(&space_type)
}

// adapter.py::_build_message_event + _resolve_thread_id: space is the chat id; DMs share a main
// flow when the persisted thread count is 0 and isolate side-threads when it is >= 1; groups
// always isolate. Reply target resolves metadata keys first, then an existing reply_to thread,
// then the last inbound thread (skipped for cron deliveries). Message name is the dedupe key.
pub fn identity_decision(facts: &GatewayFacts) -> IdentityVerdict {
    let space = facts.id_space_name.trim();
    let thread = facts.id_thread_name.trim();
    let chat_type = if is_dm_space(facts.id_space_type.trim()) {
        "dm"
    } else {
        "group"
    };
    let session_thread_id = if chat_type == "dm" && facts.id_thread_count <= 0 {
        ""
    } else {
        thread
    };
    let session_chat_id = if session_thread_id.is_empty() {
        space.to_owned()
    } else {
        format!("{}:{}", space, session_thread_id)
    };
    let user_id = if !facts.id_sender_email.trim().is_empty() {
        facts.id_sender_email.trim().to_owned()
    } else {
        facts.id_sender_resource.trim().to_owned()
    };
    let dedupe_key = if !facts.id_msg_name.trim().is_empty() {
        facts.id_msg_name.trim().to_owned()
    } else {
        String::from("generated")
    };

    let mut reply = String::new();
    for candidate in [
        facts.id_meta_thread_id.trim(),
        facts.id_meta_thread_name.trim(),
        facts.id_meta_thread_ts.trim(),
    ] {
        if !candidate.is_empty() {
            reply = candidate.to_owned();
            break;
        }
    }
    if reply.is_empty() {
        let reply_to = facts.id_reply_to.trim();
        if !reply_to.is_empty()
            && reply_to.contains("/threads/")
            && !reply_to.contains("/messages/")
        {
            reply = reply_to.to_owned();
        } else if facts.id_meta_job_id.trim().is_empty() {
            reply = facts.id_last_inbound_thread.trim().to_owned();
        }
    }
    IdentityVerdict {
        chat_id: space.to_owned(),
        chat_type: String::from(chat_type),
        user_id,
        session_thread_id: session_thread_id.to_owned(),
        session_chat_id,
        dedupe_key,
        reply_thread_id: reply,
        duplicate: facts.id_is_duplicate,
    }
}

// adapter.py::_build_message_event slash rewrite and setup_files.py::handle_setup_files_command:
// a commandId without a leading slash becomes /cmd_<id>; only an authorized sender's
// /setup-files is intercepted and split into status/start/revoke/exchange.
pub fn command_decision(facts: &GatewayFacts) -> CommandVerdict {
    let mut text = facts.cm_text.trim().to_owned();
    let mut message_type = "text";
    if facts.cm_has_slash {
        message_type = "command";
        let cid = facts.cm_command_id.trim();
        if !cid.is_empty() && !text.starts_with('/') {
            text = format!("/cmd_{} {}", cid, text).trim().to_owned();
        }
    }
    let mut action = "none";
    let mut reason = if message_type == "command" {
        "slash_command"
    } else {
        "text"
    };
    if text.starts_with(GC_SETUP_COMMAND) {
        if facts.cm_sender_authorized {
            let mut parts = text.splitn(2, |c: char| c.is_whitespace());
            let _ = parts.next();
            let arg = parts.next().unwrap_or("").trim();
            action = if arg.is_empty() {
                "status"
            } else if arg == "start" {
                "start"
            } else if arg == "revoke" {
                "revoke"
            } else {
                "exchange"
            };
            reason = "setup_intercept";
        } else {
            reason = "setup_denied";
        }
    }
    CommandVerdict {
        normalized_text: text,
        message_type: String::from(message_type),
        setup_action: String::from(action),
        reason: String::from(reason),
    }
}

// adapter.py send / send_card / _send_file target resolution: an explicit known space wins, then
// the home space; cron deliveries never inherit the last inbound thread; a thread carries the
// REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD option and the body key selects text/cardsV2/attachment.
pub fn delivery_decision(facts: &GatewayFacts) -> DeliveryVerdict {
    let target = if facts.dl_space_known && !facts.dl_chat_id.trim().is_empty() {
        facts.dl_chat_id.trim().to_owned()
    } else if facts.dl_has_home && !facts.dl_home_space.trim().is_empty() {
        facts.dl_home_space.trim().to_owned()
    } else {
        String::new()
    };
    let thread_id = if facts.dl_is_cron {
        String::new()
    } else {
        facts.dl_thread_id.trim().to_owned()
    };
    let reply_option = if thread_id.is_empty() {
        String::new()
    } else {
        String::from(GC_REPLY_MESSAGE_OPTION)
    };
    let body_key = if facts.dl_is_card {
        "cardsV2"
    } else if facts.dl_is_attachment {
        "attachment"
    } else {
        "text"
    };
    let reason = if target.is_empty() {
        "unknown_space"
    } else {
        "resolved"
    };
    DeliveryVerdict {
        target,
        thread_id,
        reply_option,
        body_key: String::from(body_key),
        reason: String::from(reason),
    }
}

// gateway/AGENTS.md: one identity per inbound event, intake vs delivery adapter, fail closed on
// a parked/unbound profile, unknown or non-member space, wrong bot, and Google Chat HTTP events
// answered retryably (ParkedRouteRefused 503) rather than refused in-channel.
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
    } else if !facts.rf_space_known {
        refusal = String::from("unknown_space");
        status = 404;
    } else if !facts.rf_space_member {
        refusal = String::from("not_space_member");
        status = 404;
    } else if !facts.rf_delivery_owner {
        refusal = String::from("wrong_bot_delivery");
        status = 404;
    } else if !facts.rf_intake_owner {
        refusal = String::from("wrong_bot_intake");
        status = 404;
    } else if facts.rf_msg_name.trim().is_empty() {
        refusal = String::from("no_message_id");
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
        "routing" => Some(GatewayVerdict::Routing(routing_decision(facts))),
        "authorization" => Some(GatewayVerdict::Authorization(authorization_decision(facts))),
        "presentation" => Some(GatewayVerdict::Presentation(presentation_decision(facts))),
        "attachment" => Some(GatewayVerdict::Attachment(attachment_decision(facts))),
        "identity" => Some(GatewayVerdict::Identity(identity_decision(facts))),
        "command" => Some(GatewayVerdict::Command(command_decision(facts))),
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
            "rt_event": "message", "rt_format": "native_chat_api", "rt_message_type": "MESSAGE",
            "rt_profile_bound": true, "rt_route_enabled": true,
            "az_policy": "pairing", "az_has_principal": true, "az_space_member": true,
            "az_sender_authorized": true,
            "pr_chars": 100, "pr_cap": GC_MAX_TEXT_LENGTH,
            "at_source": "UPLOAD", "at_sender_authorized": true, "at_has_text": true,
            "id_space_name": "spaces/AAAA", "id_space_type": "SPACE",
            "id_thread_name": "spaces/AAAA/threads/TT", "id_msg_name": "spaces/AAAA/messages/111",
            "id_sender_email": "alice@example.com",
            "cm_text": "hello", "cm_sender_authorized": true,
            "dl_chat_id": "spaces/AAAA", "dl_space_known": true, "dl_has_home": true,
            "dl_home_space": "spaces/AAAA",
            "rf_profile_served": true, "rf_profile_bound": true, "rf_space_known": true,
            "rf_space_member": true, "rf_delivery_owner": true, "rf_intake_owner": true,
            "rf_msg_name": "spaces/AAAA/messages/111",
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
    fn membership_and_card_events_are_acked_or_cached() {
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_event": "added_to_space"}))).decision,
            "cache_bot_id"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_event": "card_click"}))).decision,
            "ack"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_event": "reaction"}))).reason,
            "unsupported_event"
        );
    }

    #[test]
    fn self_filter_and_dedup_drop_before_dispatch() {
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_sender_is_bot": true}))).reason,
            "self_filter"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({"rt_is_duplicate": true}))).reason,
            "dedup"
        );
        assert_eq!(
            routing_decision(&facts_with(json!({}))).decision,
            "dispatch"
        );
    }

    #[test]
    fn group_policy_chain_is_fail_closed() {
        assert!(authorization_decision(&facts_with(json!({}))).admitted);
        assert_eq!(
            authorization_decision(&facts_with(json!({"az_is_group": true}))).refusal,
            "group_policy"
        );
        assert!(
            authorization_decision(&facts_with(
                json!({"az_is_group": true, "az_policy": "open"})
            ))
            .admitted
        );
        assert_eq!(
            authorization_decision(&facts_with(
                json!({"az_is_group": true, "az_space_member": false})
            ))
            .refusal,
            "not_space_member"
        );
    }

    #[test]
    fn markup_and_chunk_ladder_is_deterministic() {
        let plain = presentation_decision(&facts_with(json!({})));
        assert_eq!(plain.markup, "plain");
        assert_eq!(plain.chunks, 1);
        let capped = presentation_decision(&facts_with(json!({
            "pr_chars": GC_MAX_TEXT_LENGTH + 1
        })));
        assert!(capped.truncated);
        assert_eq!(capped.chunks, 2);
        assert_eq!(capped.reason, "length_capped");
    }

    #[test]
    fn attachment_fetch_routes_are_distinct() {
        let drive = attachment_decision(&facts_with(json!({
            "at_present": true, "at_source": GC_DRIVE_FILE_SOURCE
        })));
        assert_eq!(drive.channel, "user_oauth");
        let media = attachment_decision(&facts_with(json!({
            "at_present": true, "at_has_resource_name": true, "at_data_available": true,
            "at_has_text": false, "at_mime": "image/png"
        })));
        assert_eq!(media.message_type, "photo");
        assert!(media.eligible);
        let uri = attachment_decision(&facts_with(json!({
            "at_present": true, "at_has_download_uri": true, "at_uri_https": true,
            "at_uri_google_owned": true, "at_data_available": true
        })));
        assert_eq!(uri.channel, "uri_fallback");
    }

    #[test]
    fn dm_main_flow_and_side_thread_identity() {
        let main = identity_decision(&facts_with(json!({"id_space_type": "DM"})));
        assert_eq!(main.session_thread_id, "");
        assert_eq!(main.session_chat_id, "spaces/AAAA");
        let side = identity_decision(&facts_with(json!({
            "id_space_type": "DIRECT_MESSAGE", "id_thread_count": 1
        })));
        assert_eq!(side.session_thread_id, "spaces/AAAA/threads/TT");
        assert!(side.session_chat_id.starts_with("spaces/AAAA:"));
    }

    #[test]
    fn slash_and_setup_commands_are_parsed() {
        let slash = command_decision(&facts_with(json!({
            "cm_has_slash": true, "cm_command_id": "approve", "cm_text": "ok"
        })));
        assert_eq!(slash.normalized_text, "/cmd_approve ok");
        assert_eq!(slash.message_type, "command");
        assert_eq!(
            command_decision(&facts_with(json!({"cm_text": "/setup-files revoke"}))).setup_action,
            "revoke"
        );
        assert_eq!(
            command_decision(&facts_with(json!({
                "cm_text": "/setup-files start", "cm_sender_authorized": false
            })))
            .reason,
            "setup_denied"
        );
    }

    #[test]
    fn delivery_target_and_thread_option_resolve() {
        let threaded = delivery_decision(&facts_with(json!({
            "dl_thread_id": "spaces/AAAA/threads/TT"
        })));
        assert_eq!(threaded.reply_option, GC_REPLY_MESSAGE_OPTION);
        let cron = delivery_decision(&facts_with(json!({
            "dl_thread_id": "spaces/AAAA/threads/TT", "dl_is_cron": true
        })));
        assert_eq!(cron.thread_id, "");
        assert_eq!(cron.reply_option, "");
        let home = delivery_decision(&facts_with(json!({
            "dl_space_known": false, "dl_chat_id": "spaces/BBBB"
        })));
        assert_eq!(home.target, "spaces/AAAA");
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
        let marker = "ya29.supersecret";
        let f = facts_with(json!({"secret_marker": marker}));
        let verdict = decide(&f, "routing").expect("verdict");
        let encoded = serde_json::to_string(&verdict).expect("serialize");
        assert!(!encoded.contains(marker));
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&GatewayFacts::default(), "not_a_kind").is_none());
    }
}
