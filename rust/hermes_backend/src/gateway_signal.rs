// Pure decision core for the SIGNAL platform adapter.
//
// Ported from the real pinned Python decision points (read with `ast` by
// `migration/gen_gateway_signal_fixtures.py`):
//
// * `plugins/platforms/signal/adapter.py` — envelope unwrap / story / group /
//   mention / contentless gates, sender identity, quote + own-message detection,
//   attachment fetch gates, scoped phone lock, typing and reaction hooks,
//   recipient resolution and the `group:` target convention.
// * `plugins/platforms/signal/register.py` — `_parse_send_target` and
//   `NOT_EXPLICIT` for an empty `group:` target.
// * `plugins/platforms/signal/gateway_env.py` — the profile-scoped authz env
//   names and `allowlist_suppresses_pairing` declaration.
// * `plugins/platforms/signal/signal_format.py` / `signal_rate_limit.py` —
//   the UTF-16 message budget and the attachment batch caps / send timeout.
// * `gateway/platforms/base.py` — `_is_sender_authorized` (strict tri-state),
//   `build_source`, the base typing loop and command-bearing event shape.
// * `gateway/platforms/event.py` — `is_command` / `get_command` /
//   `get_command_args` and their attachment-ref stripping.
// * `gateway/authz_mixin.py` — `_principal_authorized` / `_chat_scoped_grant`
//   ordering (group chats, allow-bots, allow-all, role, pairing, allowlists).
// * `gateway/slash_access.py` — DM vs group admins for slash commands.
// * `gateway/platforms/helpers.py` — `hash_for_log` / `redact_phone` (the host
//   passes opaque refs so this core never carries a raw identifier outward).
//
// This module NEVER reads the environment, filesystem, clock, network, secret
// store, process globals or a live signal-cli client. Every impure leaf is an
// injected fact; the embedding host executes the verdicts. No emitted verdict
// contains a token, a secret or a phone number: caller-supplied identifiers are
// only consumed inside comparisons, never copied into a decision.
//
// `rust/hermes_contracts/src/gateway_adapters.rs` is the FIELD-NAME mirror of
// the first-party adapters. This core deliberately does not duplicate it: it
// consumes opaque ids/kinds supplied by the host.

use serde::{Deserialize, Serialize};

// Pinned Python constants (see the generator's AST pins).
pub const SIGNAL_MAX_ATTACHMENT_SIZE: u64 = 100 * 1024 * 1024;
pub const SIGNAL_MAX_ATTACHMENTS_PER_MSG: usize = 32;
pub const SIGNAL_MAX_MESSAGE_LENGTH: usize = 8000;
pub const SIGNAL_SEEN_TIMESTAMP_CAP: usize = 512;
pub const SIGNAL_SENT_TIMESTAMP_CAP: usize = 500;
pub const SIGNAL_RECENT_TTL_SECONDS: u64 = 300;
pub const SIGNAL_BATCH_PACING_NOTICE_THRESHOLD: f64 = 10.0;
pub const SIGNAL_RATE_LIMIT_MAX_ATTEMPTS: u32 = 2;

// `utils.env.TRUTHY_STRINGS` (used by SIGNAL_REQUIRE_MENTION).
pub const TRUTHY: [&str; 4] = ["1", "true", "yes", "on"];
// `SignalAdapter._reactions_enabled`: these three spellings switch it off.
pub const REACTIONS_DISABLED: [&str; 3] = ["false", "0", "no"];
// `gateway.authz_mixin._TRUTHY` (narrower than TRUTHY: "on" is not authz truthy).
pub const AUTHZ_TRUTHY: [&str; 3] = ["true", "1", "yes"];
// `gateway.platforms.event`: read-only floor kept by every allowed user.
pub const ALWAYS_ALLOWED_FOR_USERS: [&str; 2] = ["help", "whoami"];
// `plugins.platforms.signal.adapter._QUOTE_AUTHOR_KEYS`, in priority order.
pub const QUOTE_AUTHOR_KEYS: [&str; 6] = [
    "author",
    "authorNumber",
    "authorUuid",
    "authorAci",
    "authorServiceId",
    "authorServiceIdString",
];
// `gateway.platforms.api_server_run_idempotency._CLOSED_FINGERPRINT`.
pub const CLOSED_FINGERPRINT: &str = "closed";

// Python `utils.env.is_truthy_value` shape, lowered + trimmed first.
pub fn truthy(raw: &str) -> bool {
    let lowered = raw.trim().to_lowercase();
    TRUTHY.contains(&lowered.as_str())
}

// `SIGNAL_REACTIONS` gate: enabled unless explicitly false/0/no.
pub fn reactions_enabled(raw: &str) -> bool {
    let lowered = raw.trim().to_lowercase();
    !REACTIONS_DISABLED.contains(&lowered.as_str())
}

// `gateway.authz_mixin._env_truthy`: deliberately excludes "on".
pub fn authz_truthy(raw: &str) -> bool {
    let lowered = raw.trim().to_lowercase();
    AUTHZ_TRUTHY.contains(&lowered.as_str())
}

// Python `gateway.authz_mixin._coerce_allow_set`: trim, drop blanks, sort +
// dedupe so every replay has a deterministic order (the source builds a set).
pub fn coerce_allow_set(raw: &[String]) -> Vec<String> {
    let mut values: Vec<String> = raw
        .iter()
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

// Python `gateway.authz_mixin._allows`: "*" grants everyone; an empty candidate
// never matches. The host passes the sender value only for this comparison.
pub fn allows(allowed: &[String], candidate: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    allowed
        .iter()
        .any(|entry| entry.as_str() == "*" || entry.as_str() == candidate)
}

// Python `hermes_cli.profiles.normalize_profile_name`: trim, case-insensitive
// `default`, everything else lowercased; blank fails closed.
pub fn normalize_profile_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Some("default".to_string());
    }
    Some(trimmed.to_lowercase())
}

// Python `SignalAdapter._looks_like_e164_number`.
pub fn is_e164(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('+') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && (7..=15).contains(&digits.len())
}

fn is_canonical_uuid(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    let widths = [8usize, 4, 4, 4, 12];
    parts.len() == widths.len()
        && parts.iter().zip(widths.iter()).all(|(part, width)| {
            part.len() == *width && part.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

// Python `SignalAdapter._is_signal_service_id` narrowed to canonical UUIDs so
// the Rust and Python mirrors agree without a UUID dependency.
pub fn is_service_id(value: &str) -> bool {
    value.starts_with("PNI:") || value.starts_with("u:") || is_canonical_uuid(value)
}

// Opaque identity classification; the value itself is never emitted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    E164,
    ServiceId,
    Opaque,
    #[default]
    None,
}

pub fn identity_kind(value: &str) -> IdentityKind {
    if value.is_empty() {
        IdentityKind::None
    } else if is_e164(value) {
        IdentityKind::E164
    } else if is_service_id(value) {
        IdentityKind::ServiceId
    } else {
        IdentityKind::Opaque
    }
}

fn ceil_div(value: usize, divisor: usize) -> usize {
    if divisor == 0 {
        return 1;
    }
    value.max(1).div_ceil(divisor)
}

// Python `signal_rate_limit._signal_send_timeout`.
pub fn signal_send_timeout(num_attachments: usize) -> u64 {
    if num_attachments == 0 {
        30
    } else {
        60.max(5 * num_attachments as u64)
    }
}

// Python `SignalAdapter._utf16_offsets` consumer: signal-cli budgets in UTF-16
// code units, so the host supplies `text_length` in that unit.
pub fn message_chunks(text_length: usize, max_length: usize) -> usize {
    ceil_div(text_length, max_length)
}

// ---------------------------------------------------------------------------
// A. Envelope routing: DM / group, stories, reactions, typing.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvelopeFacts {
    // "message" | "reaction" | "typing".
    pub kind: String,
    // "start" | "complete" for a reaction lifecycle hook.
    pub phase: String,
    pub sender_present: bool,
    pub is_note_to_self: bool,
    pub is_sync_echo: bool,
    pub is_self_sender: bool,
    pub is_story: bool,
    pub ignore_stories: bool,
    pub has_data_message: bool,
    pub is_group: bool,
    pub group_allowed: bool,
    pub require_mention: bool,
    pub bot_mentioned: bool,
    pub has_content: bool,
    // Reaction gate (the hook fires before the runner's auth gate).
    pub reactions_on: bool,
    pub reaction_sender_allowlisted: bool,
    pub authorization: Option<bool>,
    pub eyes_sent: bool,
    // "success" | "failure" | "cancelled".
    pub outcome: String,
    pub reaction_target_present: bool,
    // Typing backoff (`sendTyping` is skipped after 3 failures).
    pub typing_cooldown_active: bool,
    pub typing_failures: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeVerdict {
    #[default]
    DispatchDm,
    DispatchGroup,
    DropNoSender,
    DropStory,
    DropSelf,
    DropEcho,
    DropNoData,
    DropGroupNotAllowed,
    DropNotMentioned,
    DropContentless,
    TypingSend,
    TypingSkipped,
    ReactionEyes,
    ReactionSuccess,
    ReactionFailure,
    ReactionNoop,
    ReactionSuppressed,
    UnknownKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Dm,
    Group,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct EnvelopeDecision {
    pub verdict: EnvelopeVerdict,
    pub chat_kind: ChatKind,
    pub dispatch: bool,
    pub send_typing: bool,
    pub send_reaction: bool,
}

fn envelope_result(
    verdict: EnvelopeVerdict,
    chat_kind: ChatKind,
    dispatch: bool,
    send_typing: bool,
    send_reaction: bool,
) -> EnvelopeDecision {
    EnvelopeDecision {
        verdict,
        chat_kind,
        dispatch,
        send_typing,
        send_reaction,
    }
}

// Pure `SignalAdapter._handle_envelope` gate order plus the two lifecycle
// hooks. Typing and reaction events never open an agent turn.
pub fn decide_envelope(facts: &EnvelopeFacts) -> EnvelopeDecision {
    let chat_kind = if facts.is_group {
        ChatKind::Group
    } else {
        ChatKind::Dm
    };
    match facts.kind.as_str() {
        "typing" => {
            if facts.typing_cooldown_active || facts.typing_failures >= 3 {
                envelope_result(
                    EnvelopeVerdict::TypingSkipped,
                    chat_kind,
                    false,
                    false,
                    false,
                )
            } else {
                envelope_result(EnvelopeVerdict::TypingSend, chat_kind, false, true, false)
            }
        }
        "reaction" => {
            if !facts.reactions_on
                || !facts.reaction_sender_allowlisted
                || facts.authorization == Some(false)
            {
                return envelope_result(
                    EnvelopeVerdict::ReactionSuppressed,
                    chat_kind,
                    false,
                    false,
                    false,
                );
            }
            if facts.phase == "start" {
                return if facts.reaction_target_present {
                    envelope_result(EnvelopeVerdict::ReactionEyes, chat_kind, false, false, true)
                } else {
                    envelope_result(
                        EnvelopeVerdict::ReactionNoop,
                        chat_kind,
                        false,
                        false,
                        false,
                    )
                };
            }
            if facts.outcome == "cancelled" || !facts.eyes_sent || !facts.reaction_target_present {
                return envelope_result(
                    EnvelopeVerdict::ReactionNoop,
                    chat_kind,
                    false,
                    false,
                    false,
                );
            }
            let verdict = match facts.outcome.as_str() {
                "success" => EnvelopeVerdict::ReactionSuccess,
                "failure" => EnvelopeVerdict::ReactionFailure,
                _ => EnvelopeVerdict::ReactionNoop,
            };
            envelope_result(
                verdict,
                chat_kind,
                false,
                false,
                verdict != EnvelopeVerdict::ReactionNoop,
            )
        }
        "message" => {
            let verdict = if !facts.sender_present {
                EnvelopeVerdict::DropNoSender
            } else if facts.is_sync_echo {
                EnvelopeVerdict::DropEcho
            } else if facts.is_self_sender && !facts.is_note_to_self {
                EnvelopeVerdict::DropSelf
            } else if facts.is_story && facts.ignore_stories {
                EnvelopeVerdict::DropStory
            } else if !facts.has_data_message {
                EnvelopeVerdict::DropNoData
            } else if facts.is_group && !facts.group_allowed {
                EnvelopeVerdict::DropGroupNotAllowed
            } else if facts.require_mention && !facts.bot_mentioned {
                EnvelopeVerdict::DropNotMentioned
            } else if !facts.has_content {
                EnvelopeVerdict::DropContentless
            } else if facts.is_group {
                EnvelopeVerdict::DispatchGroup
            } else {
                EnvelopeVerdict::DispatchDm
            };
            envelope_result(
                verdict,
                chat_kind,
                verdict == EnvelopeVerdict::DispatchDm || verdict == EnvelopeVerdict::DispatchGroup,
                false,
                false,
            )
        }
        _ => envelope_result(EnvelopeVerdict::UnknownKind, chat_kind, false, false, false),
    }
}

// ---------------------------------------------------------------------------
// B. Sender identity + allowlist / authz chain (pairing, groups, bots).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthzFacts {
    // Opaque supplied id. Consumed for allowlist comparison only; never emitted.
    pub sender: String,
    pub sender_present: bool,
    pub is_group: bool,
    pub chat_id_present: bool,
    // `SIGNAL_GROUP_ALLOWED_USERS`: "*" or an explicit group id hit.
    pub group_chat_allowed: bool,
    pub trusted_upstream: bool,
    pub is_bot: bool,
    pub allow_bots_mode: String,
    pub platform_allow_all: bool,
    pub role_authorized: bool,
    pub pairing_approved: bool,
    // SIGNAL_ALLOWED_USERS (DM scope) / group-user / GATEWAY_ALLOWED_USERS.
    pub dm_allowed: Vec<String>,
    pub group_allowed_users: Vec<String>,
    pub global_allowed: Vec<String>,
    // Strict tri-state from `gateway.platforms.base._is_sender_authorized`.
    pub own_policy_verdict: Option<bool>,
    pub adapter_extra_allow: Vec<String>,
    pub global_allow_all: bool,
    pub bot_loop_admitted: bool,
    pub bot_loop_blocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthzVerdict {
    TrustedUpstream,
    GroupChatAllowed,
    AllowBots,
    AllowAllGrant,
    RoleAuthorized,
    PairingApproved,
    AllowlistHit,
    OwnPolicy,
    AdapterExtra,
    GlobalAllowAll,
    Unauthorized,
    DroppedBotLoop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AuthzDecision {
    pub verdict: AuthzVerdict,
    pub authorized: bool,
    pub dispatch: bool,
    pub sender_kind: IdentityKind,
}

// Pure projection of `authz_mixin._principal_authorized` + `_is_user_authorized`
// with Signal's DM group-allowlist policy (`allowlist_suppresses_pairing`).
pub fn decide_authz(facts: &AuthzFacts) -> AuthzDecision {
    let sender_kind = identity_kind(&facts.sender);
    let grant = if facts.trusted_upstream {
        Some(AuthzVerdict::TrustedUpstream)
    } else if facts.is_group && facts.chat_id_present && facts.group_chat_allowed {
        Some(AuthzVerdict::GroupChatAllowed)
    } else if facts.is_bot
        && (facts.allow_bots_mode == "mentions" || facts.allow_bots_mode == "all")
    {
        Some(AuthzVerdict::AllowBots)
    } else if !facts.sender_present || facts.sender.is_empty() {
        None
    } else if facts.platform_allow_all {
        Some(AuthzVerdict::AllowAllGrant)
    } else if facts.role_authorized {
        Some(AuthzVerdict::RoleAuthorized)
    } else if facts.pairing_approved {
        Some(AuthzVerdict::PairingApproved)
    } else {
        let mut allowed = coerce_allow_set(&facts.dm_allowed);
        allowed.extend(coerce_allow_set(&facts.group_allowed_users));
        allowed.extend(coerce_allow_set(&facts.global_allowed));
        allowed.sort();
        allowed.dedup();
        if !allowed.is_empty() {
            if allows(&allowed, &facts.sender) {
                Some(AuthzVerdict::AllowlistHit)
            } else {
                None
            }
        } else if let Some(verdict) = facts.own_policy_verdict {
            if verdict {
                Some(AuthzVerdict::OwnPolicy)
            } else {
                None
            }
        } else if allows(&coerce_allow_set(&facts.adapter_extra_allow), &facts.sender) {
            Some(AuthzVerdict::AdapterExtra)
        } else if facts.global_allow_all {
            Some(AuthzVerdict::GlobalAllowAll)
        } else {
            None
        }
    };
    let Some(verdict) = grant else {
        return AuthzDecision {
            verdict: AuthzVerdict::Unauthorized,
            authorized: false,
            dispatch: false,
            sender_kind,
        };
    };
    if facts.is_bot && (facts.bot_loop_blocked || !facts.bot_loop_admitted) {
        return AuthzDecision {
            verdict: AuthzVerdict::DroppedBotLoop,
            authorized: true,
            dispatch: false,
            sender_kind,
        };
    }
    AuthzDecision {
        verdict,
        authorized: true,
        dispatch: true,
        sender_kind,
    }
}

// ---------------------------------------------------------------------------
// C. Attachment eligibility, size caps and media classification.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachmentFact {
    pub id_present: bool,
    pub size_bytes: u64,
    pub mime: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaFacts {
    // "inbound" | "outbound".
    pub direction: String,
    pub attachments: Vec<AttachmentFact>,
    pub has_text: bool,
    pub ignore_attachments: bool,
    // Only an explicit True lets the gateway copy inbound files into its cache.
    pub sender_authorized: Option<bool>,
    pub max_attachment_bytes: u64,
    pub outbound_file_present: bool,
    pub outbound_file_size: u64,
    pub batch_count: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaVerdict {
    #[default]
    TextOnly,
    Accepted,
    RejectedNoId,
    RejectedOversize,
    SkippedUnauthorized,
    SkippedIgnored,
    EmptyBatch,
    OutboundAccepted,
    OutboundMissing,
    OutboundOversize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    #[default]
    Text,
    Photo,
    Voice,
    Video,
    Document,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct MediaDecision {
    pub verdict: MediaVerdict,
    pub accepted: usize,
    pub skipped_oversize: usize,
    pub skipped_no_id: usize,
    pub message_kind: MessageKind,
    pub batches: usize,
    pub send_timeout_seconds: u64,
}

// First matching MIME prefix wins (`adapter._MEDIA_TYPE_BY_MIME_PREFIX`); every
// other type is a DOCUMENT so document-context injection sees the cached path.
fn classify_media(mimes: &[String]) -> MessageKind {
    if mimes.is_empty() {
        return MessageKind::Text;
    }
    if mimes.iter().any(|mime| mime.starts_with("audio/")) {
        MessageKind::Voice
    } else if mimes.iter().any(|mime| mime.starts_with("image/")) {
        MessageKind::Photo
    } else if mimes.iter().any(|mime| mime.starts_with("video/")) {
        MessageKind::Video
    } else {
        MessageKind::Document
    }
}

pub fn decide_media(facts: &MediaFacts) -> MediaDecision {
    if facts.direction == "outbound" {
        let verdict = if !facts.outbound_file_present {
            MediaVerdict::OutboundMissing
        } else if facts.outbound_file_size > facts.max_attachment_bytes {
            MediaVerdict::OutboundOversize
        } else if facts.batch_count == 0 {
            MediaVerdict::EmptyBatch
        } else {
            MediaVerdict::OutboundAccepted
        };
        return MediaDecision {
            verdict,
            batches: ceil_div(facts.batch_count, SIGNAL_MAX_ATTACHMENTS_PER_MSG),
            send_timeout_seconds: signal_send_timeout(facts.batch_count),
            ..MediaDecision::default()
        };
    }
    if facts.ignore_attachments || facts.attachments.is_empty() {
        return MediaDecision {
            verdict: MediaVerdict::TextOnly,
            message_kind: MessageKind::Text,
            send_timeout_seconds: 30,
            ..MediaDecision::default()
        };
    }
    if facts.sender_authorized != Some(true) {
        return MediaDecision {
            verdict: MediaVerdict::SkippedUnauthorized,
            skipped_no_id: facts.attachments.len(),
            message_kind: MessageKind::Text,
            send_timeout_seconds: 30,
            ..MediaDecision::default()
        };
    }
    let mut accepted_mimes: Vec<String> = Vec::new();
    let mut skipped_oversize = 0usize;
    let mut skipped_no_id = 0usize;
    for att in &facts.attachments {
        if !att.id_present {
            skipped_no_id += 1;
        } else if att.size_bytes > facts.max_attachment_bytes {
            skipped_oversize += 1;
        } else {
            accepted_mimes.push(att.mime.clone());
        }
    }
    let accepted = accepted_mimes.len();
    let verdict = if accepted == 0 {
        if skipped_oversize > 0 {
            MediaVerdict::RejectedOversize
        } else {
            MediaVerdict::RejectedNoId
        }
    } else {
        MediaVerdict::Accepted
    };
    MediaDecision {
        verdict,
        accepted,
        skipped_oversize,
        skipped_no_id,
        message_kind: classify_media(&accepted_mimes),
        send_timeout_seconds: 30,
        ..MediaDecision::default()
    }
}

// ---------------------------------------------------------------------------
// D. Dedupe / idempotency keys (echo filter + replay ledger).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DedupeFacts {
    // Host-supplied opaque chat ref (hash_for_log or a synthetic id), never a
    // raw phone number. The envelope timestamp is the Signal message identity.
    pub chat_ref: String,
    pub timestamp_ms: u64,
    pub key_present: bool,
    pub seen_keys: Vec<String>,
    pub echo_consumed: bool,
    pub teardown_cancelled: bool,
    pub reservation_existing: Option<String>,
    pub reservation_request: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupeVerdict {
    #[default]
    NoKey,
    Admitted,
    Duplicate,
    EchoDropped,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationVerdict {
    #[default]
    Created,
    Reused,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupeDecision {
    pub verdict: DedupeVerdict,
    pub key: Option<String>,
    pub reservation: ReservationVerdict,
    pub claim_released: bool,
}

pub fn dedupe_key(facts: &DedupeFacts) -> Option<String> {
    if !facts.key_present || facts.chat_ref.is_empty() || facts.timestamp_ms == 0 {
        return None;
    }
    Some(format!("signal:{}:{}", facts.chat_ref, facts.timestamp_ms))
}

pub fn reservation_outcome(facts: &DedupeFacts) -> ReservationVerdict {
    match facts.reservation_existing.as_deref() {
        None => ReservationVerdict::Created,
        Some(existing) if existing == CLOSED_FINGERPRINT => ReservationVerdict::Conflict,
        Some(existing) if existing == facts.reservation_request => ReservationVerdict::Reused,
        Some(_) => ReservationVerdict::Conflict,
    }
}

pub fn decide_dedupe(facts: &DedupeFacts) -> DedupeDecision {
    let key = dedupe_key(facts);
    let verdict = if facts.echo_consumed {
        DedupeVerdict::EchoDropped
    } else {
        match &key {
            None => DedupeVerdict::NoKey,
            Some(key) if facts.seen_keys.iter().any(|seen| seen == key) => DedupeVerdict::Duplicate,
            Some(_) => DedupeVerdict::Admitted,
        }
    };
    DedupeDecision {
        verdict,
        claim_released: facts.teardown_cancelled && key.is_some(),
        key,
        reservation: reservation_outcome(facts),
    }
}

// ---------------------------------------------------------------------------
// E. Reply root / quote / thread identity. Signal has no thread id: the quote
// timestamp is the reply anchor.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplyFacts {
    pub quote_present: bool,
    pub quote_id: u64,
    // First truthy of `adapter._QUOTE_AUTHOR_KEYS`, supplied by the host.
    pub quote_author: String,
    pub id_in_sent_timestamps: bool,
    pub author_is_account: bool,
    pub author_is_account_uuid: bool,
    pub number_by_author_is_account: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyVerdict {
    #[default]
    None,
    Reply,
    OwnReply,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyDecision {
    pub verdict: ReplyVerdict,
    pub reply_root: Option<String>,
    pub own_message: bool,
    pub author_kind: IdentityKind,
}

pub fn decide_reply(facts: &ReplyFacts) -> ReplyDecision {
    let author_kind = identity_kind(&facts.quote_author);
    let has_quote = facts.quote_present && facts.quote_id != 0;
    let author_present = !facts.quote_author.is_empty();
    let own_message = facts.id_in_sent_timestamps
        || facts.author_is_account
        || facts.author_is_account_uuid
        || facts.number_by_author_is_account;
    let verdict = if !has_quote && !author_present {
        ReplyVerdict::None
    } else if own_message {
        ReplyVerdict::OwnReply
    } else {
        ReplyVerdict::Reply
    };
    ReplyDecision {
        verdict,
        reply_root: has_quote.then(|| format!("quote:{}", facts.quote_id)),
        own_message,
        author_kind,
    }
}

// ---------------------------------------------------------------------------
// F. Command parsing + DM/group admins (`gateway/slash_access.py`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandFacts {
    pub text: String,
    pub allow_gateway_control: bool,
    pub sender: String,
    pub gating_enabled: bool,
    pub admin_ids: Vec<String>,
    pub user_allowed_commands: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandVerdict {
    #[default]
    Plain,
    CommandAllowed,
    CommandAdmin,
    CommandRefused,
    InvalidCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandDecision {
    pub verdict: CommandVerdict,
    pub canonical: String,
    pub args_present: bool,
    pub admin: bool,
}

// Python `MessageEvent._command_text`: strip leading Desktop attachment refs
// (case-insensitive, each matching to end-of-line) before looking for `/`.
fn strip_attachment_refs(text: &str) -> &str {
    let mut rest = text.trim_start();
    loop {
        let lowered = rest.to_lowercase();
        let prefix_len = if lowered.starts_with("@image:") {
            7
        } else if lowered.starts_with("@file:") {
            6
        } else if lowered.starts_with("@url:") {
            5
        } else {
            break;
        };
        let after = &rest[prefix_len..];
        let Some(newline) = after.find('\n') else {
            if !after.is_empty() {
                rest = "";
            }
            break;
        };
        if newline == 0 {
            break;
        }
        rest = after[newline + 1..].trim_start();
    }
    rest
}

fn normalize_command_args(args: &str) -> String {
    args.replace("——", "--")
        .replace('—', "--")
        .replace('–', "-")
}

fn parse_command(text: &str, allow_control: bool) -> Option<(String, bool)> {
    if !allow_control {
        return None;
    }
    let stripped = strip_attachment_refs(text);
    if !stripped.starts_with('/') {
        return None;
    }
    let body = &stripped[1..];
    let (raw_name, args) = match body.find(|ch: char| ch.is_whitespace()) {
        Some(index) => (&body[..index], body[index..].trim_start()),
        None => (body, ""),
    };
    let name = raw_name.split('@').next().unwrap_or("").to_lowercase();
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let _normalized_args = normalize_command_args(args);
    Some((name, !args.is_empty()))
}

pub fn decide_command(facts: &CommandFacts) -> CommandDecision {
    let Some((canonical, args_present)) = parse_command(&facts.text, facts.allow_gateway_control)
    else {
        return CommandDecision {
            verdict: if !facts.allow_gateway_control {
                CommandVerdict::Plain
            } else {
                let stripped = strip_attachment_refs(&facts.text);
                if stripped.starts_with('/') {
                    CommandVerdict::InvalidCommand
                } else {
                    CommandVerdict::Plain
                }
            },
            canonical: String::new(),
            args_present: false,
            admin: false,
        };
    };
    let admin_ids = coerce_allow_set(&facts.admin_ids);
    let admin = !facts.gating_enabled
        || (!facts.sender.is_empty() && admin_ids.iter().any(|entry| entry == &facts.sender));
    let user_commands: Vec<String> = facts
        .user_allowed_commands
        .iter()
        .map(|entry| entry.trim().trim_start_matches('/').to_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect();
    let user_commands = if user_commands.iter().any(|entry| entry == "approve") {
        let mut with_deny = user_commands;
        with_deny.push("deny".to_string());
        with_deny
    } else {
        user_commands
    };
    let allowed = ALWAYS_ALLOWED_FOR_USERS.contains(&canonical.as_str())
        || user_commands.iter().any(|entry| entry == &canonical);
    let verdict = if admin {
        CommandVerdict::CommandAdmin
    } else if allowed {
        CommandVerdict::CommandAllowed
    } else {
        CommandVerdict::CommandRefused
    };
    CommandDecision {
        verdict,
        canonical,
        args_present,
        admin,
    }
}

// ---------------------------------------------------------------------------
// G. Outbound target resolution + fail-closed refusals.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutboundFacts {
    pub target_ref: String,
    pub profile_bound: bool,
    pub profile_served: bool,
    // Opaque receiving-bot ids from RoutingIdentity; never emitted.
    pub expected_bot: String,
    pub observed_bot: String,
    pub credential_present: bool,
    pub group_allowed: bool,
    pub uuid_for_number: Option<String>,
    pub recipient_known: bool,
    pub text_length: usize,
    pub max_message_length: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundVerdict {
    #[default]
    GroupTarget,
    RecipientTarget,
    ServiceIdTarget,
    RefusedNotExplicit,
    RefusedUnknownRecipient,
    RefusedUnboundProfile,
    RefusedUnservedProfile,
    RefusedWrongBot,
    RefusedNoCredential,
    RefusedGroupNotAllowed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Group,
    Recipient,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    #[default]
    Refused,
    Direct,
    CachedServiceId,
    GroupId,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct OutboundDecision {
    pub verdict: OutboundVerdict,
    pub target_kind: TargetKind,
    pub chunks: usize,
    pub resolution: Resolution,
}

fn outbound_result(
    verdict: OutboundVerdict,
    target_kind: TargetKind,
    chunks: usize,
    resolution: Resolution,
) -> OutboundDecision {
    OutboundDecision {
        verdict,
        target_kind,
        chunks,
        resolution,
    }
}

// Pure `_parse_send_target` + `_with_target` + `_resolve_recipient` projection.
// Refusal priority is load-bearing: scope, bot identity and credential are
// checked before any recipient is resolved, so an unknown recipient can never
// be reached through another bot or the launch profile.
pub fn decide_outbound(facts: &OutboundFacts) -> OutboundDecision {
    let refused = |verdict| outbound_result(verdict, TargetKind::None, 1, Resolution::Refused);
    if !facts.profile_bound {
        return refused(OutboundVerdict::RefusedUnboundProfile);
    }
    if !facts.profile_served {
        return refused(OutboundVerdict::RefusedUnservedProfile);
    }
    if facts.expected_bot.is_empty()
        || facts.observed_bot.is_empty()
        || facts.expected_bot != facts.observed_bot
    {
        return refused(OutboundVerdict::RefusedWrongBot);
    }
    if !facts.credential_present {
        return refused(OutboundVerdict::RefusedNoCredential);
    }
    let target = facts.target_ref.trim();
    if target.is_empty() {
        return refused(OutboundVerdict::RefusedNotExplicit);
    }
    let chunks = message_chunks(facts.text_length, facts.max_message_length);
    if let Some(group_id) = target.strip_prefix("group:") {
        if group_id.trim().is_empty() {
            return refused(OutboundVerdict::RefusedNotExplicit);
        }
        if !facts.group_allowed {
            return refused(OutboundVerdict::RefusedGroupNotAllowed);
        }
        return outbound_result(
            OutboundVerdict::GroupTarget,
            TargetKind::Group,
            chunks,
            Resolution::GroupId,
        );
    }
    if is_e164(target) {
        if facts.uuid_for_number.is_some() {
            return outbound_result(
                OutboundVerdict::ServiceIdTarget,
                TargetKind::Recipient,
                chunks,
                Resolution::CachedServiceId,
            );
        }
        if !facts.recipient_known {
            return refused(OutboundVerdict::RefusedUnknownRecipient);
        }
        return outbound_result(
            OutboundVerdict::RecipientTarget,
            TargetKind::Recipient,
            chunks,
            Resolution::Direct,
        );
    }
    if is_service_id(target) {
        return outbound_result(
            OutboundVerdict::ServiceIdTarget,
            TargetKind::Recipient,
            chunks,
            Resolution::CachedServiceId,
        );
    }
    refused(OutboundVerdict::RefusedUnknownRecipient)
}

// ---------------------------------------------------------------------------
// H. Profile scope + scoped credential lock (`signal-phone`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeFacts {
    pub requesting_profile: String,
    pub served_profiles: Vec<String>,
    pub lock_holder_profile: Option<String>,
    pub holder_pid_alive: bool,
    pub holder_start_time_matches: bool,
    pub is_reconnect: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileState {
    #[default]
    Unbound,
    Unserved,
    Bound,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenLockVerdict {
    #[default]
    LockAcquired,
    LockHeldByOtherProfile,
    StaleLockRecovered,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeVerdict {
    #[default]
    Unbound,
    Unserved,
    LockAcquired,
    LockHeldByOtherProfile,
    StaleLockRecovered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ScopeDecision {
    pub verdict: ScopeVerdict,
    pub profile_state: ProfileState,
    pub token_lock: TokenLockVerdict,
}

pub fn token_lock_verdict(facts: &ScopeFacts) -> TokenLockVerdict {
    let requester = normalize_profile_name(&facts.requesting_profile);
    let holder = facts
        .lock_holder_profile
        .as_deref()
        .and_then(normalize_profile_name);
    if holder.is_none() {
        return TokenLockVerdict::LockAcquired;
    }
    if holder.as_deref() == requester.as_deref() && (facts.is_reconnect || facts.holder_pid_alive) {
        return TokenLockVerdict::LockAcquired;
    }
    if !facts.holder_pid_alive || !facts.holder_start_time_matches {
        return TokenLockVerdict::StaleLockRecovered;
    }
    TokenLockVerdict::LockHeldByOtherProfile
}

pub fn decide_scope(facts: &ScopeFacts) -> ScopeDecision {
    let requester = normalize_profile_name(&facts.requesting_profile);
    let served: Vec<String> = facts
        .served_profiles
        .iter()
        .filter_map(|entry| normalize_profile_name(entry))
        .collect();
    let profile_state = match &requester {
        None => ProfileState::Unbound,
        Some(name) if served.iter().any(|entry| entry == name) => ProfileState::Bound,
        Some(_) => ProfileState::Unserved,
    };
    let token_lock = token_lock_verdict(facts);
    let verdict = match profile_state {
        ProfileState::Unbound => ScopeVerdict::Unbound,
        ProfileState::Unserved => ScopeVerdict::Unserved,
        ProfileState::Bound => match token_lock {
            TokenLockVerdict::LockAcquired => ScopeVerdict::LockAcquired,
            TokenLockVerdict::LockHeldByOtherProfile => ScopeVerdict::LockHeldByOtherProfile,
            TokenLockVerdict::StaleLockRecovered => ScopeVerdict::StaleLockRecovered,
        },
    };
    ScopeDecision {
        verdict,
        profile_state,
        token_lock,
    }
}

// ---------------------------------------------------------------------------
// Composed decision + tagged per-bundle replay surface.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignalFacts {
    pub envelope: EnvelopeFacts,
    pub authz: AuthzFacts,
    pub media: MediaFacts,
    pub dedupe: DedupeFacts,
    pub reply: ReplyFacts,
    pub command: CommandFacts,
    pub outbound: OutboundFacts,
    pub scope: ScopeFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignalVerdict {
    pub envelope: EnvelopeDecision,
    pub authz: AuthzDecision,
    pub media: MediaDecision,
    pub dedupe: DedupeDecision,
    pub reply: ReplyDecision,
    pub command: CommandDecision,
    pub outbound: OutboundDecision,
    pub scope: ScopeDecision,
}

// Every sub-decision is replayable independently through this tagged enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalBundle {
    Envelope,
    Authz,
    Media,
    Dedupe,
    Reply,
    Command,
    Outbound,
    Scope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "bundle", content = "decision", rename_all = "snake_case")]
pub enum SignalDecision {
    Envelope(EnvelopeDecision),
    Authz(AuthzDecision),
    Media(MediaDecision),
    Dedupe(DedupeDecision),
    Reply(ReplyDecision),
    Command(CommandDecision),
    Outbound(OutboundDecision),
    Scope(ScopeDecision),
}

pub fn decide(facts: &SignalFacts) -> SignalVerdict {
    SignalVerdict {
        envelope: decide_envelope(&facts.envelope),
        authz: decide_authz(&facts.authz),
        media: decide_media(&facts.media),
        dedupe: decide_dedupe(&facts.dedupe),
        reply: decide_reply(&facts.reply),
        command: decide_command(&facts.command),
        outbound: decide_outbound(&facts.outbound),
        scope: decide_scope(&facts.scope),
    }
}

pub fn decide_bundle(facts: &SignalFacts, bundle: SignalBundle) -> SignalDecision {
    match bundle {
        SignalBundle::Envelope => SignalDecision::Envelope(decide_envelope(&facts.envelope)),
        SignalBundle::Authz => SignalDecision::Authz(decide_authz(&facts.authz)),
        SignalBundle::Media => SignalDecision::Media(decide_media(&facts.media)),
        SignalBundle::Dedupe => SignalDecision::Dedupe(decide_dedupe(&facts.dedupe)),
        SignalBundle::Reply => SignalDecision::Reply(decide_reply(&facts.reply)),
        SignalBundle::Command => SignalDecision::Command(decide_command(&facts.command)),
        SignalBundle::Outbound => SignalDecision::Outbound(decide_outbound(&facts.outbound)),
        SignalBundle::Scope => SignalDecision::Scope(decide_scope(&facts.scope)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_fail_closed_and_stay_deterministic() {
        assert!(truthy(" YES "));
        assert!(!truthy("on-unknown"));
        assert!(!authz_truthy("on"));
        assert!(!reactions_enabled("No"));
        assert!(reactions_enabled("true"));
        assert_eq!(
            coerce_allow_set(&[" u2 ".into(), "u1".into(), "u1".into(), " ".into()]),
            vec!["u1", "u2"]
        );
        assert!(allows(&["*".into()], "anyone"));
        assert!(!allows(&["u1".into()], ""));
        assert!(is_e164("+12025550123"));
        assert!(!is_e164("+12"));
        assert!(is_service_id("PNI:abc"));
        assert!(is_service_id("u:abc"));
        assert!(is_service_id("123e4567-e89b-12d3-a456-426614174000"));
        assert_eq!(identity_kind("+12025550123"), IdentityKind::E164);
        assert_eq!(identity_kind(""), IdentityKind::None);
    }

    #[test]
    fn envelope_gates_story_group_and_lifecycle() {
        let mut facts = EnvelopeFacts {
            kind: "message".into(),
            sender_present: true,
            has_data_message: true,
            group_allowed: true,
            has_content: true,
            ignore_stories: true,
            ..EnvelopeFacts::default()
        };
        assert_eq!(decide_envelope(&facts).verdict, EnvelopeVerdict::DispatchDm);
        facts.is_group = true;
        assert_eq!(
            decide_envelope(&facts).verdict,
            EnvelopeVerdict::DispatchGroup
        );
        facts.group_allowed = false;
        assert_eq!(
            decide_envelope(&facts).verdict,
            EnvelopeVerdict::DropGroupNotAllowed
        );
        facts.is_story = true;
        assert_eq!(decide_envelope(&facts).verdict, EnvelopeVerdict::DropStory);
        facts.kind = "typing".into();
        assert_eq!(decide_envelope(&facts).verdict, EnvelopeVerdict::TypingSend);
        facts.typing_failures = 3;
        assert_eq!(
            decide_envelope(&facts).verdict,
            EnvelopeVerdict::TypingSkipped
        );
    }

    #[test]
    fn authz_pairing_and_bot_loop_order() {
        let mut facts = AuthzFacts {
            sender: "u-alice".into(),
            sender_present: true,
            ..AuthzFacts::default()
        };
        assert_eq!(decide_authz(&facts).verdict, AuthzVerdict::Unauthorized);
        facts.pairing_approved = true;
        assert_eq!(decide_authz(&facts).verdict, AuthzVerdict::PairingApproved);
        facts.is_bot = true;
        facts.bot_loop_blocked = true;
        let decision = decide_authz(&facts);
        assert_eq!(decision.verdict, AuthzVerdict::DroppedBotLoop);
        assert!(decision.authorized);
        assert!(!decision.dispatch);
    }

    #[test]
    fn media_caps_and_batch_timeout() {
        let facts = MediaFacts {
            direction: "inbound".into(),
            attachments: vec![
                AttachmentFact {
                    id_present: true,
                    size_bytes: 10,
                    mime: "image/png".into(),
                },
                AttachmentFact {
                    id_present: true,
                    size_bytes: SIGNAL_MAX_ATTACHMENT_SIZE + 1,
                    mime: "application/pdf".into(),
                },
            ],
            sender_authorized: Some(true),
            max_attachment_bytes: SIGNAL_MAX_ATTACHMENT_SIZE,
            ..MediaFacts::default()
        };
        let decision = decide_media(&facts);
        assert_eq!(decision.verdict, MediaVerdict::Accepted);
        assert_eq!(decision.accepted, 1);
        assert_eq!(decision.skipped_oversize, 1);
        assert_eq!(decision.message_kind, MessageKind::Photo);
        assert_eq!(signal_send_timeout(32), 160);
        assert_eq!(message_chunks(8001, SIGNAL_MAX_MESSAGE_LENGTH), 2);
    }

    #[test]
    fn dedupe_echo_outweighs_replay_and_claim_refunds() {
        let facts = DedupeFacts {
            chat_ref: "ref-1".into(),
            timestamp_ms: 1234,
            key_present: true,
            seen_keys: vec!["signal:ref-1:1234".into()],
            echo_consumed: true,
            teardown_cancelled: true,
            ..DedupeFacts::default()
        };
        let decision = decide_dedupe(&facts);
        assert_eq!(decision.verdict, DedupeVerdict::EchoDropped);
        assert_eq!(decision.key.as_deref(), Some("signal:ref-1:1234"));
        assert!(decision.claim_released);
        assert_eq!(decision.reservation, ReservationVerdict::Created);
    }

    #[test]
    fn reply_own_detection_and_command_admin_scope() {
        let reply = decide_reply(&ReplyFacts {
            quote_present: true,
            quote_id: 99,
            quote_author: "+12025550123".into(),
            author_is_account: true,
            ..ReplyFacts::default()
        });
        assert_eq!(reply.verdict, ReplyVerdict::OwnReply);
        assert_eq!(reply.author_kind, IdentityKind::E164);
        assert_eq!(reply.reply_root.as_deref(), Some("quote:99"));

        let cmd = decide_command(&CommandFacts {
            text: "/new@hermes now".into(),
            allow_gateway_control: true,
            sender: "u-alice".into(),
            gating_enabled: true,
            admin_ids: vec!["u-alice".into()],
            ..CommandFacts::default()
        });
        assert_eq!(cmd.verdict, CommandVerdict::CommandAdmin);
        assert_eq!(cmd.canonical, "new");
        assert!(cmd.args_present);
        assert!(cmd.admin);
    }

    #[test]
    fn outbound_fail_closed_on_scope_bot_and_recipient() {
        let mut facts = OutboundFacts {
            target_ref: "+12025550123".into(),
            profile_bound: true,
            profile_served: true,
            expected_bot: "bot-a".into(),
            observed_bot: "bot-a".into(),
            credential_present: true,
            recipient_known: true,
            ..OutboundFacts::default()
        };
        assert_eq!(
            decide_outbound(&facts).verdict,
            OutboundVerdict::RecipientTarget
        );
        facts.observed_bot = "bot-b".into();
        assert_eq!(
            decide_outbound(&facts).verdict,
            OutboundVerdict::RefusedWrongBot
        );
        facts.observed_bot = "bot-a".into();
        facts.target_ref = "group:g1".into();
        // Group delivery is fail-closed: the allowlist fact must be set to reach GroupTarget.
        facts.group_allowed = true;
        assert_eq!(
            decide_outbound(&facts).verdict,
            OutboundVerdict::GroupTarget
        );
        facts.group_allowed = false;
        assert_eq!(
            decide_outbound(&facts).verdict,
            OutboundVerdict::RefusedGroupNotAllowed
        );
        facts.target_ref = "".into();
        assert_eq!(
            decide_outbound(&facts).verdict,
            OutboundVerdict::RefusedNotExplicit
        );
    }

    #[test]
    fn scope_lock_recovers_stale_and_refuses_foreign_holder() {
        let mut facts = ScopeFacts {
            requesting_profile: "alice".into(),
            served_profiles: vec!["default".into(), "alice".into()],
            lock_holder_profile: Some("default".into()),
            holder_pid_alive: true,
            holder_start_time_matches: true,
            ..ScopeFacts::default()
        };
        assert_eq!(
            decide_scope(&facts).verdict,
            ScopeVerdict::LockHeldByOtherProfile
        );
        facts.holder_pid_alive = false;
        assert_eq!(
            decide_scope(&facts).verdict,
            ScopeVerdict::StaleLockRecovered
        );
        facts.lock_holder_profile = None;
        assert_eq!(decide_scope(&facts).verdict, ScopeVerdict::LockAcquired);
        facts.requesting_profile = "carol".into();
        assert_eq!(decide_scope(&facts).verdict, ScopeVerdict::Unserved);
    }

    #[test]
    fn tagged_bundle_replay_matches_composed_decision() {
        let facts = SignalFacts::default();
        let composed = decide(&facts);
        assert_eq!(
            decide_bundle(&facts, SignalBundle::Envelope),
            SignalDecision::Envelope(composed.envelope)
        );
        assert_eq!(
            decide_bundle(&facts, SignalBundle::Outbound),
            SignalDecision::Outbound(composed.outbound)
        );
    }
}
