//! Pure decision core for the MATRIX platform adapter.
//!
//! Ported from the REAL pinned Python sources (read with `ast` by
//! `migration/gen_gateway_matrix_fixtures.py`):
//!
//! * `plugins/platforms/matrix/adapter.py` — event-type routing (`_on_room_message`,
//!   `_on_reaction`, `_on_invite`, the `m.room.redaction` non-handler), command
//!   translation (`_MATRIX_BANG_COMMAND_RE` / `_normalize_matrix_bang_command`),
//!   mention + room gates (`_is_bot_mentioned`, `_content_mentions_bot`,
//!   `_strip_mention`, `_resolve_message_context`, `_is_allowed_matrix_room_event`,
//!   `_is_authorized_user`), thread/reply identity (`_thread_root`,
//!   `_extract_reply_fallback`, `_strip_reply_fallback`, `_apply_relation_metadata`),
//!   media capability (`_classify_inbound_media`, `_is_bare_media_filename`,
//!   `_resolve_max_message_length`, `_build_text_message_content`) and event dedupe
//!   (`_is_duplicate_event`, bounded 1000-entry FIFO).
//! * `plugins/platforms/matrix/voice_mention.py` — `has_voice_marker`,
//!   `is_voice_event`, parked-voice bounds.
//! * `plugins/platforms/matrix/send_targets.py` — `_parse_send_target` (`room:$event`).
//! * `gateway/AGENTS.md` — one identity per event, intake vs delivery bot,
//!   fail-closed unserved profile / unknown room, no wrong-bot delivery.
//!
//! Every fact is injected via a `*Facts` bundle. This module never reads the
//! environment, filesystem, clock, network, credential store, mautrix client or
//! any process global — no socket, no live client, no `os.environ`. It is a
//! DECISION core; the embedding host owns all impure leaves (room identity
//! lookups, media download, secret reads, actual send/ACK).
//!
//! # Fail-closed invariants
//!
//! * An unbound profile scope, a profile this gateway does not serve, a foreign
//!   (non-first-party) adapter and an unknown room are always refusals — never a
//!   fallback to `agent:main`, the launch profile or a guessed delivery bot.
//! * Mention-gated rooms never widen access: a bare `m.notice` sender still needs
//!   the mention/human rung, and `m.mentions.user_ids` is authoritative.
//! * Dedupe keys are stable event IDs in arrival order; the oldest key is evicted
//!   only at the bounded FIFO capacity, so a replay is dropped, never rerun.
//! * No regex crate is used: the two load-bearing Python regexes are expressed as
//!   byte scanners so the recorded decision is deterministic and dependency-free.
//!
//! # PARTIAL — what stays Python-owned
//!
//! `rust/hermes_contracts::gateway_adapters` is the field-name mirror and is
//! deliberately NOT duplicated here. Room identity state (`m.direct`, member
//! count, TTL cache), the known-command registry, display names, media download,
//! reaction prompt registries and the actual Matrix send are impure leaves; their
//! outcomes arrive as facts.

use serde::{Deserialize, Serialize};

/// `MatrixAdapter.typed_command_prefix` — Matrix clients reserve typed `/`, so
/// Hermes commands arrive as `!command` and are translated to `/command`.
pub const BANG_PREFIX: char = '!';
/// The Hermes dispatch prefix produced by command translation.
pub const COMMAND_PREFIX: char = '/';
/// `_STARTUP_GRACE_SECONDS` — messages older than this before startup are dropped.
pub const STARTUP_GRACE_SECONDS: f64 = 5.0;
/// `_MAX_CONTENT_BYTES` — the homeserver's per-event JSON budget.
pub const MAX_CONTENT_BYTES: usize = 45_000;
/// `MATRIX_MAX_MESSAGE_LENGTH_CEILING = _MAX_CONTENT_BYTES // 3`.
pub const MAX_MESSAGE_LENGTH_CEILING: usize = 15_000;
pub const DEFAULT_MAX_MESSAGE_LENGTH: usize = 15_000;
/// `_resolve_max_message_length` floor for an explicitly configured value.
pub const MIN_MAX_MESSAGE_LENGTH: usize = 500;
/// `self._processed_events` deque `maxlen` (event dedupe, newest kept).
pub const SEEN_EVENT_MAX: usize = 1_000;
/// `MATRIX_MAX_MEDIA_BYTES` default.
pub const DEFAULT_MAX_MEDIA_BYTES: u64 = 100 * 1024 * 1024;
/// A room with `<= 2` joined members is auto-classified as a DM.
pub const DM_MEMBER_THRESHOLD: usize = 2;
/// `voice_mention.CLAIM_WINDOW_SECONDS`.
pub const CLAIM_WINDOW_SECONDS: f64 = 120.0;
/// `voice_mention.MAX_PARKED_PER_SENDER`.
pub const MAX_PARKED_PER_SENDER: usize = 4;
/// `MATRIX_ROOM_IDENTITY_TTL_SECONDS` default.
pub const ROOM_IDENTITY_TTL_SECONDS: f64 = 60.0;
/// `MATRIX_APPROVAL_TIMEOUT_SECONDS` default.
pub const APPROVAL_TIMEOUT_SECONDS: u64 = 300;
/// `_on_room_message` text msgtypes.
pub const TEXT_MSGTYPES: [&str; 2] = ["m.text", "m.notice"];
/// `_on_room_message` media msgtypes.
pub const MEDIA_MSGTYPES: [&str; 4] = ["m.image", "m.audio", "m.video", "m.file"];
/// `_MATRIX_IMAGE_FILENAME_EXTS`.
pub const MATRIX_IMAGE_EXTS: [&str; 10] = [
    ".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".svg", ".heic", ".heif", ".avif",
];
/// `_MATRIX_MEDIA_FILENAME_EXTS`.
pub const MATRIX_MEDIA_EXTS: [&str; 13] = [
    ".ogg", ".oga", ".opus", ".m4a", ".mp3", ".wav", ".flac", ".aac", ".amr", ".mp4", ".webm",
    ".mov", ".mkv",
];
/// `_env_truthy` / `_is_authorized_user` fallback vocabulary (no `"on"`).
pub const MATRIX_TRUTHY: [&str; 3] = ["true", "1", "yes"];

// ---------------------------------------------------------------------------
// Shared profile guard
// ---------------------------------------------------------------------------

/// `hermes_cli.profiles.normalize_profile_name`: trim; `default` matched
/// case-insensitively; every other name lowercased. Blank fails closed.
pub fn normalize_profile(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Some("default".to_string());
    }
    Some(trimmed.to_lowercase())
}

/// Python `_env_truthy` / `_is_authorized_user` fallback: lowercase membership
/// in `"true"`, `"1"`, `"yes"`. A quoted `"on"` is NOT truthy here.
pub fn matrix_truthy(raw: &str) -> bool {
    MATRIX_TRUTHY.contains(&raw.trim().to_lowercase().as_str())
}

/// Inputs to the fail-closed profile / room guard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileGuardFacts {
    /// Profile scope bound to this event / send. Empty = unbound → refuse.
    pub bound_profile: String,
    /// Names actually served by this gateway process.
    pub served_profiles: Vec<String>,
    /// Room the event belongs to (or the outbound target room).
    pub room_id: String,
    /// Host-injected result of `_resolve_room_identity` (unknown = refuse).
    pub room_known: bool,
    /// False for a plugin/foreign adapter — never selected by the core.
    pub first_party: bool,
}

/// Verdict of the profile / room guard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileGuardVerdict {
    /// In-scope, first-party, known room.
    #[default]
    Bound,
    /// No bound profile scope.
    DroppedUnbound,
    /// Profile is bound but this gateway does not serve it.
    DroppedUnserved,
    /// Only a foreign (plugin) adapter matched.
    DroppedForeignAdapter,
    /// Room identity could not be resolved.
    DroppedUnknownRoom,
}

/// Typed guard decision. `profile` is the canonical bound name only when `Bound`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileGuardDecision {
    pub verdict: ProfileGuardVerdict,
    pub profile: Option<String>,
}

/// Pure fail-closed guard. Order is load-bearing: unbound → foreign → unserved
/// → unknown room, so no refusal is ever softened into a delivery.
pub fn profile_guard(facts: &ProfileGuardFacts) -> ProfileGuardDecision {
    let Some(profile) = normalize_profile(&facts.bound_profile) else {
        return ProfileGuardDecision {
            verdict: ProfileGuardVerdict::DroppedUnbound,
            profile: None,
        };
    };
    if !facts.first_party {
        return ProfileGuardDecision {
            verdict: ProfileGuardVerdict::DroppedForeignAdapter,
            profile: None,
        };
    }
    let served: Vec<String> = facts
        .served_profiles
        .iter()
        .filter_map(|entry| normalize_profile(entry))
        .collect();
    if !served.iter().any(|entry| entry == &profile) {
        return ProfileGuardDecision {
            verdict: ProfileGuardVerdict::DroppedUnserved,
            profile: None,
        };
    }
    if facts.room_id.is_empty() || !facts.room_known {
        return ProfileGuardDecision {
            verdict: ProfileGuardVerdict::DroppedUnknownRoom,
            profile: None,
        };
    }
    ProfileGuardDecision {
        verdict: ProfileGuardVerdict::Bound,
        profile: Some(profile),
    }
}

// ---------------------------------------------------------------------------
// A. Event-type routing
// ---------------------------------------------------------------------------

/// The Matrix timeline event families the adapter has handlers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    RoomMessage,
    Reaction,
    Invite,
    /// `m.room.member` with a membership other than `invite`.
    RoomMember,
    /// `m.room.redaction` — outbound only; no inbound agent handler.
    Redaction,
    /// `m.room.encrypted` — needs a decryptor; never routed as plain text.
    Encrypted,
    Unsupported,
}

/// Pure `m.relates_to` / event-type classification.
pub fn classify_event_type(event_type: &str, membership: &str) -> EventKind {
    match event_type.trim().to_lowercase().as_str() {
        "m.room.message" => EventKind::RoomMessage,
        "m.reaction" => EventKind::Reaction,
        "m.room.member" if membership.trim().to_lowercase() == "invite" => EventKind::Invite,
        "m.room.member" => EventKind::RoomMember,
        "m.room.redaction" => EventKind::Redaction,
        "m.room.encrypted" => EventKind::Encrypted,
        _ => EventKind::Unsupported,
    }
}

/// Injected facts for one inbound event's routing decision. Gate order mirrors
/// `_on_room_message`: self → system/bridge → ignore-pattern → room allowlist →
/// dedupe → startup grace → edit → notice → media/text dispatch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventRouteFacts {
    pub event_type: String,
    /// `content.membership` for `m.room.member`.
    pub membership: String,
    pub msgtype: String,
    /// `m.relates_to.rel_type`; `"m.replace"` is an edit and is dropped.
    pub rel_type: String,
    pub is_self_sender: bool,
    pub is_system_sender: bool,
    /// Matched `MATRIX_IGNORE_USER_PATTERNS`.
    pub sender_ignored: bool,
    /// `_is_allowed_matrix_room_event` host result (DMs exempt).
    pub room_allowed: bool,
    pub is_duplicate: bool,
    /// Seconds; `0.0` disables the grace check.
    pub event_ts: f64,
    pub startup_ts: f64,
    /// `MATRIX_PROCESS_NOTICES` default false.
    pub process_notices: bool,
    /// Guard verdict computed once by `profile_guard` and injected.
    pub guard_verdict: ProfileGuardVerdict,
}

/// Disposition of one inbound event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventRouteVerdict {
    HandleText,
    HandleMedia,
    HandleReaction,
    HandleInvite,
    DroppedGuard,
    DroppedRedaction,
    DroppedEncrypted,
    DroppedNonInviteMember,
    DroppedUnsupported,
    DroppedSelf,
    DroppedSystemSender,
    DroppedIgnoredSender,
    DroppedRoom,
    DroppedDuplicate,
    DroppedOld,
    DroppedEdit,
    DroppedNotice,
}

/// Typed event decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventDecision {
    pub kind: EventKind,
    pub verdict: EventRouteVerdict,
    pub guard: ProfileGuardVerdict,
}

/// Pure `_on_room_message` / `_on_reaction` / `_on_invite` routing projection.
pub fn route_event(facts: &EventRouteFacts) -> EventDecision {
    let kind = classify_event_type(&facts.event_type, &facts.membership);
    let verdict = if facts.guard_verdict != ProfileGuardVerdict::Bound {
        EventRouteVerdict::DroppedGuard
    } else {
        match kind {
            EventKind::Redaction => EventRouteVerdict::DroppedRedaction,
            EventKind::Encrypted => EventRouteVerdict::DroppedEncrypted,
            EventKind::RoomMember => EventRouteVerdict::DroppedNonInviteMember,
            EventKind::Unsupported => EventRouteVerdict::DroppedUnsupported,
            EventKind::Invite => {
                if facts.is_self_sender {
                    EventRouteVerdict::DroppedSelf
                } else if facts.is_system_sender {
                    EventRouteVerdict::DroppedSystemSender
                } else if facts.sender_ignored {
                    EventRouteVerdict::DroppedIgnoredSender
                } else {
                    EventRouteVerdict::HandleInvite
                }
            }
            EventKind::Reaction => {
                if facts.is_self_sender {
                    EventRouteVerdict::DroppedSelf
                } else if facts.is_duplicate {
                    EventRouteVerdict::DroppedDuplicate
                } else {
                    EventRouteVerdict::HandleReaction
                }
            }
            EventKind::RoomMessage => {
                if facts.is_self_sender {
                    EventRouteVerdict::DroppedSelf
                } else if facts.is_system_sender {
                    EventRouteVerdict::DroppedSystemSender
                } else if facts.sender_ignored {
                    EventRouteVerdict::DroppedIgnoredSender
                } else if !facts.room_allowed {
                    EventRouteVerdict::DroppedRoom
                } else if facts.is_duplicate {
                    EventRouteVerdict::DroppedDuplicate
                } else if facts.event_ts != 0.0
                    && facts.event_ts < facts.startup_ts - STARTUP_GRACE_SECONDS
                {
                    EventRouteVerdict::DroppedOld
                } else if facts.rel_type == "m.replace" {
                    EventRouteVerdict::DroppedEdit
                } else if facts.msgtype == "m.notice" && !facts.process_notices {
                    EventRouteVerdict::DroppedNotice
                } else if MEDIA_MSGTYPES.contains(&facts.msgtype.as_str()) {
                    EventRouteVerdict::HandleMedia
                } else if TEXT_MSGTYPES.contains(&facts.msgtype.as_str()) {
                    EventRouteVerdict::HandleText
                } else {
                    EventRouteVerdict::DroppedUnsupported
                }
            }
        }
    };
    EventDecision {
        kind,
        verdict,
        guard: facts.guard_verdict,
    }
}

// ---------------------------------------------------------------------------
// B. Command parsing / translation
// ---------------------------------------------------------------------------

/// Parse `!name tail` with the exact shape of `_MATRIX_BANG_COMMAND_RE`
/// (`^!([A-Za-z][A-Za-z0-9_-]*)(?=$|\s)(.*)$`). The lookahead is zero-width, so
/// the returned tail keeps its leading whitespace, as Python's group(2) does.
fn parse_bang(text: &str) -> Option<(String, String)> {
    if !text.starts_with(BANG_PREFIX) {
        return None;
    }
    let rest = &text[1..];
    let first = rest.chars().next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut name_end = first.len_utf8();
    for (idx, ch) in rest.char_indices().skip(1) {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            name_end = idx + ch.len_utf8();
        } else if ch.is_whitespace() {
            return Some((rest[..idx].to_string(), rest[idx..].to_string()));
        } else {
            return None;
        }
    }
    Some((rest[..name_end].to_string(), String::new()))
}

/// Inputs to Matrix `!command` → Hermes `/command` translation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandFacts {
    /// Reply-fallback-stripped text body.
    pub body: String,
    /// Host-injected known gateway/skill command tokens (`is_gateway_known_command`).
    pub known_commands: Vec<String>,
    /// Slash-prefixed skill commands (`get_skill_commands()` keys, e.g. `/arxiv`).
    pub known_skills: Vec<String>,
}

/// Whether a dispatchable command token was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandVerdict {
    Command,
    PlainText,
}

/// Typed translation decision. `prompt` is always the exact text to hand to the
/// dispatcher; `token` is present only when a command resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandDecision {
    pub verdict: CommandVerdict,
    pub prompt: String,
    pub token: Option<String>,
}

/// Pure `_resolve_matrix_bang_command` + `_normalize_matrix_bang_command`.
/// Candidate order is `name.lower()` then `_`→`-` (deduped, order preserved);
/// gateway commands are checked for ALL candidates before skills, exactly as
/// the Python helper does. An unresolved `!word` stays chat text.
pub fn translate_command(facts: &CommandFacts) -> CommandDecision {
    let Some((name, tail)) = parse_bang(&facts.body) else {
        return CommandDecision {
            verdict: CommandVerdict::PlainText,
            prompt: facts.body.clone(),
            token: None,
        };
    };
    let lower = name.to_lowercase();
    let dashed = lower.replace('_', "-");
    let mut candidates = vec![lower];
    if dashed != candidates[0] {
        candidates.push(dashed);
    }
    let mut resolved: Option<String> = None;
    for candidate in &candidates {
        if facts.known_commands.iter().any(|known| known == candidate) {
            resolved = Some(candidate.clone());
            break;
        }
    }
    if resolved.is_none() {
        for candidate in &candidates {
            let slash = format!("{}{}", COMMAND_PREFIX, candidate);
            if facts.known_skills.iter().any(|known| known == &slash) {
                resolved = Some(candidate.clone());
                break;
            }
        }
    }
    match resolved {
        Some(token) => CommandDecision {
            verdict: CommandVerdict::Command,
            prompt: format!("{}{}{}", COMMAND_PREFIX, token, tail),
            token: Some(token),
        },
        None => CommandDecision {
            verdict: CommandVerdict::PlainText,
            prompt: facts.body.clone(),
            token: None,
        },
    }
}

// ---------------------------------------------------------------------------
// C. Mention + room authorization
// ---------------------------------------------------------------------------

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Case-insensitive whole-word search over ASCII word boundaries — the pure
/// equivalent of `re.search(r"\b" + re.escape(localpart) + r"\b", body, re.I)`.
fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let lower = haystack.to_lowercase();
    let token = needle.to_lowercase();
    let bytes = lower.as_bytes();
    let tok = token.as_bytes();
    let mut start = 0usize;
    while start + tok.len() <= bytes.len() {
        let Some(rel) = lower[start..].find(token.as_str()) else {
            return false;
        };
        let at = start + rel;
        let before = at == 0 || !is_word_byte(bytes[at - 1]);
        let after = at + tok.len();
        if before && (after == bytes.len() || !is_word_byte(bytes[after])) {
            return true;
        }
        start = at + 1;
    }
    false
}

/// Remove `(?<![\w])@localpart\b` (case-insensitive) from a string, byte-safe.
fn strip_at_localpart(body: &str, token: &str) -> String {
    let bytes = body.as_bytes();
    let tok = token.as_bytes();
    if tok.is_empty() {
        return body.to_string();
    }
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let matches = i + tok.len() <= bytes.len()
            && bytes[i..i + tok.len()].eq_ignore_ascii_case(tok)
            && (i == 0 || !is_word_byte(bytes[i - 1]))
            && (i + tok.len() == bytes.len() || !is_word_byte(bytes[i + tok.len()]));
        if matches {
            i += tok.len();
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| body.to_string())
}

/// Python's `[ \t]{2,}` → `" "` then `\s+([,.;:!?])` → punctuation then `.strip()`.
fn normalize_mention_spacing(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let mut collapsed: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == ' ' || chars[i] == '\t' {
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
            collapsed.push(' ');
        } else {
            collapsed.push(chars[i]);
            i += 1;
        }
    }
    let mut out = String::new();
    let mut k = 0usize;
    while k < collapsed.len() {
        if collapsed[k].is_whitespace() {
            let mut j = k;
            while j < collapsed.len() && collapsed[j].is_whitespace() {
                j += 1;
            }
            if j == collapsed.len() || !matches!(collapsed[j], ',' | '.' | ';' | ':' | '!' | '?') {
                out.push(collapsed[k]);
            }
            k = j;
        } else {
            out.push(collapsed[k]);
            k += 1;
        }
    }
    out.trim().to_string()
}

/// `@bot:server` → `bot`; empty when the user ID has no server part.
fn user_localpart(user_id: &str) -> &str {
    if user_id.is_empty() {
        return "";
    }
    match user_id.split_once(':') {
        Some((local, _)) => local.strip_prefix('@').unwrap_or(local),
        None => "",
    }
}

/// Pure `_is_bot_mentioned` (MSC3952 `m.mentions.user_ids` is authoritative).
pub fn is_bot_mentioned(
    body: &str,
    formatted_body: &str,
    mention_user_ids: &[String],
    bot_user_id: &str,
) -> bool {
    if !bot_user_id.is_empty() && mention_user_ids.iter().any(|id| id == bot_user_id) {
        return true;
    }
    if body.is_empty() && formatted_body.is_empty() {
        return false;
    }
    if !bot_user_id.is_empty() && body.contains(bot_user_id) {
        return true;
    }
    let localpart = user_localpart(bot_user_id);
    if contains_word(body, localpart) {
        return true;
    }
    !bot_user_id.is_empty()
        && !formatted_body.is_empty()
        && formatted_body.contains(&format!("matrix.to/#/{}", bot_user_id))
}

/// Pure `_strip_mention`: exact user ID, then `@localpart` word token, then
/// spacing normalization. Bare localpart words are never stripped.
pub fn strip_mention(body: &str, bot_user_id: &str) -> String {
    let without_id = if bot_user_id.is_empty() {
        body.to_string()
    } else {
        body.replace(bot_user_id, "")
    };
    let localpart = user_localpart(bot_user_id);
    let without_token = if localpart.is_empty() {
        without_id
    } else {
        strip_at_localpart(&without_id, &format!("@{}", localpart))
    };
    normalize_mention_spacing(&without_token)
}

/// Inputs to the shared mention / room gate (`_resolve_message_context`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MentionAuthFacts {
    pub bot_user_id: String,
    pub body: String,
    pub formatted_body: String,
    /// MSC3952 `m.mentions.user_ids`.
    pub mention_user_ids: Vec<String>,
    /// Host-injected `_resolve_room_identity` classification (`<=2` members).
    pub is_dm: bool,
    pub room_id: String,
    /// `MATRIX_ALLOWED_ROOMS` (empty = no whitelist).
    pub allowed_rooms: Vec<String>,
    /// `MATRIX_FREE_RESPONSE_ROOMS`.
    pub free_rooms: Vec<String>,
    /// Default true.
    pub require_mention: bool,
    /// Default false.
    pub thread_require_mention: bool,
    /// The relates-to root belongs to a bot-started thread.
    pub in_bot_thread: bool,
    /// Host-injected `_is_authorized_user` result (fail closed when false).
    pub sender_authorized: bool,
    pub guard_verdict: ProfileGuardVerdict,
}

/// Mention / room-gate disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MentionAuthVerdict {
    Admitted,
    DroppedGuard,
    DroppedUnauthorizedSender,
    DroppedRoomNotAllowed,
    DroppedNoMention,
    DroppedThreadNoMention,
}

/// Typed mention decision; `stripped_body` is the prompt text after mention
/// removal (unchanged when the gate does not require a mention).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MentionAuthDecision {
    pub verdict: MentionAuthVerdict,
    pub is_mentioned: bool,
    pub stripped_body: String,
    pub guard: ProfileGuardVerdict,
}

/// Pure projection of `_resolve_message_context`'s gate order: fail-closed guard
/// → sender authz → non-DM room whitelist → require_mention →
/// thread_require_mention. A leading `/` bypasses the mention rung exactly as
/// the Python `body.startswith("/")` check does.
pub fn decide_mention_auth(facts: &MentionAuthFacts) -> MentionAuthDecision {
    let is_mentioned = is_bot_mentioned(
        &facts.body,
        &facts.formatted_body,
        &facts.mention_user_ids,
        &facts.bot_user_id,
    );
    let stripped = if is_mentioned && facts.require_mention {
        strip_mention(&facts.body, &facts.bot_user_id)
    } else {
        facts.body.clone()
    };
    let verdict = if facts.guard_verdict != ProfileGuardVerdict::Bound {
        MentionAuthVerdict::DroppedGuard
    } else if !facts.sender_authorized {
        MentionAuthVerdict::DroppedUnauthorizedSender
    } else if !facts.is_dm
        && !facts.allowed_rooms.is_empty()
        && !facts
            .allowed_rooms
            .iter()
            .any(|room| room == &facts.room_id)
    {
        MentionAuthVerdict::DroppedRoomNotAllowed
    } else if !facts.is_dm {
        let is_free = facts.free_rooms.iter().any(|room| room == &facts.room_id);
        if facts.require_mention
            && !is_free
            && !facts.in_bot_thread
            && !is_mentioned
            && !facts.body.starts_with(COMMAND_PREFIX)
        {
            MentionAuthVerdict::DroppedNoMention
        } else if facts.thread_require_mention && facts.in_bot_thread && !is_free && !is_mentioned {
            MentionAuthVerdict::DroppedThreadNoMention
        } else {
            MentionAuthVerdict::Admitted
        }
    } else {
        MentionAuthVerdict::Admitted
    };
    MentionAuthDecision {
        verdict,
        is_mentioned,
        stripped_body: stripped,
        guard: facts.guard_verdict,
    }
}

// ---------------------------------------------------------------------------
// D. Thread / reply identity
// ---------------------------------------------------------------------------

/// Return `(quoted_text, author_mxid)` from the inline reply fallback, mirroring
/// `_extract_reply_fallback` / `_MATRIX_REPLY_FALLBACK_PILL_RE`.
fn extract_reply_fallback(body: &str) -> (Option<String>, Option<String>) {
    if !body.starts_with("> ") {
        return (None, None);
    }
    let mut quoted: Vec<String> = Vec::new();
    let mut author: Option<String> = None;
    for line in body.split('\n') {
        if !line.starts_with("> ") {
            break;
        }
        let raw = &line[2..];
        let trimmed = raw.trim_start();
        let mut content = raw.to_string();
        if author.is_none() && trimmed.starts_with("<@") {
            if let Some(pos) = trimmed.find('>') {
                // The regex group is `(@[^>]+)` — the leading `@` is part of the MXID.
                author = Some(trimmed[1..pos].to_string());
                content = trimmed[pos + 1..].trim_start().to_string();
            }
        }
        quoted.push(content);
    }
    let joined = quoted.join("\n");
    let text = if joined.trim().is_empty() {
        None
    } else {
        Some(joined.trim().to_string())
    };
    (text, author)
}

/// Mirror `_strip_reply_fallback`: drop the `> quote` block and the blank
/// separator, keep the reply. Quote-only bodies are returned unchanged.
fn strip_reply_fallback(body: &str) -> String {
    if !body.starts_with("> ") {
        return body.to_string();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut past_fallback = false;
    for line in body.split('\n') {
        if !past_fallback {
            if line.starts_with("> ") || line == ">" {
                continue;
            }
            past_fallback = true;
            if line.is_empty() {
                continue;
            }
        }
        kept.push(line);
    }
    if kept.is_empty() {
        body.to_string()
    } else {
        kept.join("\n")
    }
}

/// Inputs to thread-root and reply-target resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadIdentityFacts {
    /// `m.relates_to.rel_type`.
    pub rel_type: String,
    /// `m.relates_to.event_id` (the real thread root).
    pub relates_event_id: String,
    /// `m.relates_to.m.in_reply_to.event_id`.
    pub in_reply_to_event_id: String,
    /// Current (possibly fallback-prefixed) body.
    pub body: String,
    pub is_dm: bool,
    pub is_mentioned: bool,
    /// `auto` / `room` / `thread`; default `auto`.
    pub session_scope: String,
    /// Default true.
    pub auto_thread: bool,
    /// Default false.
    pub dm_auto_thread: bool,
    /// Default false.
    pub dm_mention_threads: bool,
    /// This event's ID, used as a synthetic thread root.
    pub event_id: String,
}

/// Typed thread/reply identity decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadIdentityDecision {
    pub thread_id: Option<String>,
    pub synthetic_thread: bool,
    pub reply_to_message_id: Option<String>,
    pub reply_to_text: Option<String>,
    pub reply_to_author_id: Option<String>,
    pub stripped_body: String,
    /// Field names `_apply_relation_metadata` would emit, in deterministic order.
    pub relation_fields: Vec<String>,
}

/// Pure `_thread_root` + synthetic-thread policy + `_extract_reply_context`.
pub fn resolve_thread_identity(facts: &ThreadIdentityFacts) -> ThreadIdentityDecision {
    let mut thread_id = if facts.rel_type == "m.thread" && !facts.relates_event_id.is_empty() {
        Some(facts.relates_event_id.clone())
    } else {
        None
    };
    let mut synthetic = false;
    if thread_id.is_none() {
        let make_thread = if facts.is_dm {
            (facts.dm_mention_threads && facts.is_mentioned) || facts.dm_auto_thread
        } else {
            facts.session_scope == "thread" || (facts.session_scope != "room" && facts.auto_thread)
        };
        if make_thread {
            thread_id = Some(facts.event_id.clone());
            synthetic = true;
        }
    }
    let mut body = facts.body.clone();
    let (reply_to_message_id, reply_to_text, reply_to_author_id) =
        if !facts.in_reply_to_event_id.is_empty() {
            if body.starts_with("> ") {
                let (text, author) = extract_reply_fallback(&body);
                body = strip_reply_fallback(&body);
                (Some(facts.in_reply_to_event_id.clone()), text, author)
            } else {
                (Some(facts.in_reply_to_event_id.clone()), None, None)
            }
        } else {
            (None, None, None)
        };
    let mut relation_fields: Vec<String> = Vec::new();
    if reply_to_message_id.is_some() {
        relation_fields.push("m.in_reply_to".to_string());
    }
    if thread_id.is_some() {
        for field in ["rel_type", "event_id", "is_falling_back"] {
            relation_fields.push(field.to_string());
        }
        if reply_to_message_id.is_none() {
            relation_fields.push("m.in_reply_to".to_string());
        }
    }
    ThreadIdentityDecision {
        thread_id,
        synthetic_thread: synthetic,
        reply_to_message_id,
        reply_to_text,
        reply_to_author_id,
        stripped_body: body,
        relation_fields,
    }
}

// ---------------------------------------------------------------------------
// E. Media capability negotiation
// ---------------------------------------------------------------------------

fn extension_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(idx) => &name[idx..],
        None => "",
    }
}

/// `_looks_like_transport_filename`: a bare single-token filename with a known
/// media extension. `reject_spaces` mirrors the audio/video branch.
fn looks_like_transport_filename(text: &str, exts: &[&str], reject_spaces: bool) -> bool {
    let candidate = text.trim();
    if candidate.is_empty() || candidate.contains('\n') || candidate.ends_with('/') {
        return false;
    }
    if reject_spaces && candidate.chars().any(char::is_whitespace) {
        return false;
    }
    if candidate.contains('/') || candidate.contains('\\') {
        return false;
    }
    let ext = extension_of(candidate).to_lowercase();
    !ext.is_empty() && exts.contains(&ext.as_str())
}

/// Pure `_is_bare_media_filename` (an `m.image`/`m.audio`/`m.file`/`m.video`
/// body that is only the uploaded filename, not a caption).
pub fn is_bare_media_filename(msgtype: &str, body: &str) -> bool {
    if msgtype == "m.image" {
        looks_like_transport_filename(body, &MATRIX_IMAGE_EXTS, false)
    } else {
        ["m.audio", "m.file", "m.video"].contains(&msgtype)
            && looks_like_transport_filename(body, &MATRIX_MEDIA_EXTS, true)
    }
}

/// `_resolve_max_message_length`: `max(500, min(configured, 15000))`, with
/// `0` meaning unset (Python `None`/blank → the default).
pub fn resolve_max_message_length(configured: usize) -> usize {
    if configured == 0 {
        DEFAULT_MAX_MESSAGE_LENGTH
    } else {
        configured.clamp(MIN_MAX_MESSAGE_LENGTH, MAX_MESSAGE_LENGTH_CEILING)
    }
}

/// Inputs to Matrix media classification / outbound content capability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatrixMediaFacts {
    pub msgtype: String,
    /// `content.info.mimetype`.
    pub mimetype: String,
    /// `org.matrix.msc3245.voice` present (`voice_mention.has_voice_marker`).
    pub voice_marker: bool,
    /// Event body (caption or bare filename).
    pub body: String,
    /// `content.url` (encrypted media may carry it under `content.file.url`).
    pub url: String,
    pub size_bytes: u64,
    /// `MATRIX_MAX_MEDIA_BYTES`; `0` means the default.
    pub max_media_bytes: u64,
    /// `MATRIX_MAX_MESSAGE_LENGTH`; `0` means unset.
    pub configured_max_message_length: usize,
    /// `MATRIX_ALLOW_ROOM_MENTIONS` default false.
    pub allow_room_mentions: bool,
    /// Host-injected `_extract_outbound_mentions` result.
    pub outbound_mention_user_ids: Vec<String>,
    /// Host-injected `_has_outbound_room_mention` result.
    pub has_outbound_room_mention: bool,
}

/// Media classification disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatrixMediaVerdict {
    Photo,
    Voice,
    Audio,
    Video,
    Document,
    DroppedNonMxcUrl,
    DroppedOversized,
}

/// Typed media capability decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatrixMediaDecision {
    pub verdict: MatrixMediaVerdict,
    pub media_type: String,
    pub is_voice: bool,
    /// False when the body is only the transport filename.
    pub body_is_caption: bool,
    pub max_message_length: usize,
    /// `m.mentions` keys `_build_text_message_content` would emit, ordered.
    pub mention_fields: Vec<String>,
}

/// Pure `_classify_inbound_media` + MXC/size caps + outbound mention metadata.
pub fn decide_media(facts: &MatrixMediaFacts) -> MatrixMediaDecision {
    let max_media_bytes = if facts.max_media_bytes == 0 {
        DEFAULT_MAX_MEDIA_BYTES
    } else {
        facts.max_media_bytes
    };
    let fallback = |verdict| MatrixMediaDecision {
        verdict,
        media_type: String::new(),
        is_voice: false,
        body_is_caption: false,
        max_message_length: resolve_max_message_length(facts.configured_max_message_length),
        mention_fields: mention_fields(facts),
    };
    if !facts.url.is_empty() && !facts.url.starts_with("mxc://") {
        return fallback(MatrixMediaVerdict::DroppedNonMxcUrl);
    }
    if facts.size_bytes > 0 && facts.size_bytes > max_media_bytes {
        return fallback(MatrixMediaVerdict::DroppedOversized);
    }
    let (verdict, media_type, is_voice) = match facts.msgtype.as_str() {
        "m.image" => (
            MatrixMediaVerdict::Photo,
            if facts.mimetype.is_empty() {
                "image/png".to_string()
            } else {
                facts.mimetype.clone()
            },
            false,
        ),
        "m.audio" => (
            if facts.voice_marker {
                MatrixMediaVerdict::Voice
            } else {
                MatrixMediaVerdict::Audio
            },
            if facts.mimetype.is_empty() {
                "audio/ogg".to_string()
            } else {
                facts.mimetype.clone()
            },
            facts.voice_marker,
        ),
        "m.video" => (
            MatrixMediaVerdict::Video,
            if facts.mimetype.is_empty() {
                "video/mp4".to_string()
            } else {
                facts.mimetype.clone()
            },
            false,
        ),
        _ => (
            MatrixMediaVerdict::Document,
            if facts.mimetype.is_empty() {
                "application/octet-stream".to_string()
            } else {
                facts.mimetype.clone()
            },
            false,
        ),
    };
    MatrixMediaDecision {
        verdict,
        media_type,
        is_voice,
        body_is_caption: !is_bare_media_filename(&facts.msgtype, &facts.body),
        max_message_length: resolve_max_message_length(facts.configured_max_message_length),
        mention_fields: mention_fields(facts),
    }
}

fn mention_fields(facts: &MatrixMediaFacts) -> Vec<String> {
    let mut fields: Vec<String> = Vec::new();
    if !facts.outbound_mention_user_ids.is_empty() {
        fields.push("user_ids".to_string());
    }
    if facts.allow_room_mentions && facts.has_outbound_room_mention {
        fields.push("room".to_string());
    }
    fields
}

// ---------------------------------------------------------------------------
// F. Event dedupe / idempotency
// ---------------------------------------------------------------------------

/// Inputs to `_is_duplicate_event`'s bounded FIFO. `seen_event_ids` is supplied
/// in ARRIVAL order — that order is load-bearing for FIFO eviction, so it is
/// intentionally not sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatrixDedupeFacts {
    pub event_id: String,
    pub seen_event_ids: Vec<String>,
    /// `_processed_events.maxlen` (default 1000).
    pub capacity: usize,
}

/// Replay disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatrixDedupeVerdict {
    NoKey,
    Duplicate,
    Admitted,
}

/// Typed dedupe decision. `evicted` is the key the bounded FIFO would discard
/// when admitting this event at capacity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MatrixDedupeDecision {
    pub verdict: MatrixDedupeVerdict,
    pub key: Option<String>,
    pub evicted: Option<String>,
}

/// Pure `_is_duplicate_event` projection, including the eviction side effect.
pub fn decide_dedupe(facts: &MatrixDedupeFacts) -> MatrixDedupeDecision {
    if facts.event_id.is_empty() {
        return MatrixDedupeDecision {
            verdict: MatrixDedupeVerdict::NoKey,
            key: None,
            evicted: None,
        };
    }
    if facts
        .seen_event_ids
        .iter()
        .any(|seen| seen == &facts.event_id)
    {
        return MatrixDedupeDecision {
            verdict: MatrixDedupeVerdict::Duplicate,
            key: Some(facts.event_id.clone()),
            evicted: None,
        };
    }
    let capacity = if facts.capacity == 0 {
        SEEN_EVENT_MAX
    } else {
        facts.capacity
    };
    let evicted = if facts.seen_event_ids.len() >= capacity {
        facts.seen_event_ids.first().cloned()
    } else {
        None
    };
    MatrixDedupeDecision {
        verdict: MatrixDedupeVerdict::Admitted,
        key: Some(facts.event_id.clone()),
        evicted,
    }
}

// ---------------------------------------------------------------------------
// G. Outbound target resolution
// ---------------------------------------------------------------------------

/// Inputs to `_parse_send_target` + `_apply_relation_metadata` + the fail-closed
/// delivery-bot rule from `gateway/AGENTS.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendTargetFacts {
    /// Bare `!room` or `!room:$event` thread address.
    pub target_ref: String,
    pub reply_to_event_id: String,
    pub thread_id: String,
    /// Host-injected guard verdict (unbound/unserved/unknown = no delivery).
    pub guard_verdict: ProfileGuardVerdict,
}

/// Outbound target disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendTargetVerdict {
    Room,
    Thread,
    DroppedGuard,
    DroppedMalformedRef,
}

/// Typed send-target decision. `relation_fields` is the deterministic subset of
/// `m.relates_to` keys `_apply_relation_metadata` would set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SendTargetDecision {
    pub verdict: SendTargetVerdict,
    pub room_id: Option<String>,
    pub resolved_event_id: Option<String>,
    pub relation_fields: Vec<String>,
    pub guard: ProfileGuardVerdict,
}

/// Pure `_parse_send_target` (`rfind(":$")`, only when `split_idx > 0`) with the
/// fail-closed guard checked first. Bare `!room` refs use the generic rule.
pub fn resolve_send_target(facts: &SendTargetFacts) -> SendTargetDecision {
    let empty = SendTargetDecision {
        verdict: SendTargetVerdict::DroppedMalformedRef,
        room_id: None,
        resolved_event_id: None,
        relation_fields: Vec::new(),
        guard: facts.guard_verdict,
    };
    if facts.guard_verdict != ProfileGuardVerdict::Bound {
        return SendTargetDecision {
            verdict: SendTargetVerdict::DroppedGuard,
            ..empty
        };
    }
    let trimmed = facts.target_ref.trim();
    let (room_id, event_id) = match trimmed.rfind(":$") {
        Some(split) if split > 0 => (
            trimmed[..split].to_string(),
            // `_parse_send_target` slices `split_idx + 1`, keeping the `$` of `$event`.
            Some(trimmed[split + 1..].to_string()),
        ),
        _ if trimmed.starts_with('!') => (trimmed.to_string(), None),
        _ => return empty,
    };
    let mut relation_fields: Vec<String> = Vec::new();
    if !facts.reply_to_event_id.is_empty() {
        relation_fields.push("m.in_reply_to".to_string());
    }
    // NOTE: a `!room:$event` ref still arms `m.thread` at the LIVE layer (Python
    // `_parse_send_target` returns the event id as caller `thread_id`, then
    // `_apply_relation_metadata` arms `m.thread`); THIS pure layer stays byte-parity with
    // Python `_parse_send_target`, which on its own does not arm `relation_fields`.
    if !facts.thread_id.is_empty() {
        for field in ["rel_type", "event_id", "is_falling_back"] {
            relation_fields.push(field.to_string());
        }
        if facts.reply_to_event_id.is_empty() {
            relation_fields.push("m.in_reply_to".to_string());
        }
    }
    SendTargetDecision {
        verdict: if event_id.is_some() {
            SendTargetVerdict::Thread
        } else {
            SendTargetVerdict::Room
        },
        room_id: Some(room_id),
        resolved_event_id: event_id,
        relation_fields,
        guard: facts.guard_verdict,
    }
}

// ---------------------------------------------------------------------------
// Composed decision (one replayable wire shape)
// ---------------------------------------------------------------------------

/// Every injected fact bundle for one Matrix decision replay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatrixFacts {
    pub profile: ProfileGuardFacts,
    pub event: EventRouteFacts,
    pub command: CommandFacts,
    pub mention: MentionAuthFacts,
    pub thread: ThreadIdentityFacts,
    pub media: MatrixMediaFacts,
    pub dedupe: MatrixDedupeFacts,
    pub target: SendTargetFacts,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatrixVerdict {
    pub profile: ProfileGuardDecision,
    pub event: EventDecision,
    pub command: CommandDecision,
    pub mention: MentionAuthDecision,
    pub thread: ThreadIdentityDecision,
    pub media: MatrixMediaDecision,
    pub dedupe: MatrixDedupeDecision,
    pub target: SendTargetDecision,
}

/// Compose every pure decision. The profile guard is computed once and its
/// verdict is injected into the guard-sensitive sub-decisions, so an unbound
/// profile or unknown room fails closed everywhere with one consistent reason.
pub fn decide(facts: &MatrixFacts) -> MatrixVerdict {
    let guard = profile_guard(&facts.profile);
    MatrixVerdict {
        profile: guard.clone(),
        event: route_event(&EventRouteFacts {
            guard_verdict: guard.verdict,
            ..facts.event.clone()
        }),
        command: translate_command(&facts.command),
        mention: decide_mention_auth(&MentionAuthFacts {
            guard_verdict: guard.verdict,
            ..facts.mention.clone()
        }),
        thread: resolve_thread_identity(&facts.thread),
        media: decide_media(&facts.media),
        dedupe: decide_dedupe(&facts.dedupe),
        target: resolve_send_target(&SendTargetFacts {
            guard_verdict: guard.verdict,
            ..facts.target.clone()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_guard_fails_closed_on_unbound_unserved_foreign_and_unknown_room() {
        let base = ProfileGuardFacts {
            bound_profile: " default ".into(),
            served_profiles: vec!["default".into()],
            room_id: "!r:example.org".into(),
            room_known: true,
            first_party: true,
        };
        assert_eq!(profile_guard(&base).verdict, ProfileGuardVerdict::Bound);
        assert_eq!(profile_guard(&base).profile.as_deref(), Some("default"));
        let mut unbound = base.clone();
        unbound.bound_profile = "   ".into();
        assert_eq!(
            profile_guard(&unbound).verdict,
            ProfileGuardVerdict::DroppedUnbound
        );
        let mut unserved = base.clone();
        unserved.bound_profile = "alice".into();
        assert_eq!(
            profile_guard(&unserved).verdict,
            ProfileGuardVerdict::DroppedUnserved
        );
        let mut foreign = base.clone();
        foreign.first_party = false;
        assert_eq!(
            profile_guard(&foreign).verdict,
            ProfileGuardVerdict::DroppedForeignAdapter
        );
        let mut unknown = base;
        unknown.room_known = false;
        assert_eq!(
            profile_guard(&unknown).verdict,
            ProfileGuardVerdict::DroppedUnknownRoom
        );
    }

    #[test]
    fn event_routing_covers_every_family_and_guard() {
        let base = EventRouteFacts {
            event_type: "m.room.message".into(),
            msgtype: "m.text".into(),
            room_allowed: true,
            event_ts: 100.0,
            startup_ts: 0.0,
            guard_verdict: ProfileGuardVerdict::Bound,
            ..EventRouteFacts::default()
        };
        assert_eq!(route_event(&base).verdict, EventRouteVerdict::HandleText);
        let mut media = base.clone();
        media.msgtype = "m.image".into();
        assert_eq!(route_event(&media).verdict, EventRouteVerdict::HandleMedia);
        let mut redaction = base.clone();
        redaction.event_type = "m.room.redaction".into();
        assert_eq!(
            route_event(&redaction).verdict,
            EventRouteVerdict::DroppedRedaction
        );
        let mut react = base.clone();
        react.event_type = "m.reaction".into();
        assert_eq!(
            route_event(&react).verdict,
            EventRouteVerdict::HandleReaction
        );
        let mut edit = base.clone();
        edit.rel_type = "m.replace".into();
        assert_eq!(route_event(&edit).verdict, EventRouteVerdict::DroppedEdit);
        let mut old = base.clone();
        old.event_ts = 10.0;
        old.startup_ts = 100.0;
        assert_eq!(route_event(&old).verdict, EventRouteVerdict::DroppedOld);
        let mut guard = base;
        guard.guard_verdict = ProfileGuardVerdict::DroppedUnserved;
        assert_eq!(route_event(&guard).verdict, EventRouteVerdict::DroppedGuard);
    }

    #[test]
    fn command_translation_resolves_gateway_before_skill_and_preserves_tail() {
        let facts = CommandFacts {
            body: "!FAST_mode now please".into(),
            known_commands: vec!["fast-mode".into()],
            known_skills: vec!["/fast-mode".into()],
        };
        let decision = translate_command(&facts);
        assert_eq!(decision.verdict, CommandVerdict::Command);
        assert_eq!(decision.token.as_deref(), Some("fast-mode"));
        assert_eq!(decision.prompt, "/fast-mode now please");
        let unknown = CommandFacts {
            body: "!not_a_command hi".into(),
            ..CommandFacts::default()
        };
        assert_eq!(
            translate_command(&unknown).verdict,
            CommandVerdict::PlainText
        );
        assert_eq!(translate_command(&unknown).prompt, "!not_a_command hi");
    }

    #[test]
    fn mention_gate_is_authoritative_and_thread_require_mention_is_fail_closed() {
        let base = MentionAuthFacts {
            bot_user_id: "@hermes:example.org".into(),
            body: "please help".into(),
            mention_user_ids: vec!["@hermes:example.org".into()],
            guard_verdict: ProfileGuardVerdict::Bound,
            sender_authorized: true,
            ..MentionAuthFacts::default()
        };
        let admitted = decide_mention_auth(&base);
        assert!(admitted.is_mentioned);
        assert_eq!(admitted.verdict, MentionAuthVerdict::Admitted);
        let mut thread = base.clone();
        thread.mention_user_ids.clear();
        thread.in_bot_thread = true;
        thread.thread_require_mention = true;
        assert_eq!(
            decide_mention_auth(&thread).verdict,
            MentionAuthVerdict::DroppedThreadNoMention
        );
        let mut unauthorized = base;
        unauthorized.sender_authorized = false;
        assert_eq!(
            decide_mention_auth(&unauthorized).verdict,
            MentionAuthVerdict::DroppedUnauthorizedSender
        );
    }

    #[test]
    fn thread_identity_prefers_real_root_and_extracts_reply_pill() {
        let facts = ThreadIdentityFacts {
            rel_type: "m.thread".into(),
            relates_event_id: "$root".into(),
            in_reply_to_event_id: "$reply".into(),
            body: "> <@alice:example.org> quoted\n> more\n\nactual reply".into(),
            event_id: "$self".into(),
            ..ThreadIdentityFacts::default()
        };
        let decision = resolve_thread_identity(&facts);
        assert_eq!(decision.thread_id.as_deref(), Some("$root"));
        assert!(!decision.synthetic_thread);
        assert_eq!(
            decision.reply_to_author_id.as_deref(),
            Some("@alice:example.org")
        );
        assert_eq!(decision.reply_to_text.as_deref(), Some("quoted\nmore"));
        assert_eq!(decision.stripped_body, "actual reply");
    }

    #[test]
    fn media_classifies_voice_and_bare_filenames() {
        let voice = MatrixMediaFacts {
            msgtype: "m.audio".into(),
            voice_marker: true,
            body: "voice.ogg".into(),
            url: "mxc://example.org/abc".into(),
            ..MatrixMediaFacts::default()
        };
        let decision = decide_media(&voice);
        assert_eq!(decision.verdict, MatrixMediaVerdict::Voice);
        assert!(decision.is_voice);
        assert!(!decision.body_is_caption);
        let mut oversized = voice.clone();
        oversized.size_bytes = DEFAULT_MAX_MEDIA_BYTES + 1;
        assert_eq!(
            decision_max(&oversized),
            MatrixMediaVerdict::DroppedOversized
        );
        let mut image = MatrixMediaFacts {
            msgtype: "m.image".into(),
            body: "photo.png".into(),
            ..MatrixMediaFacts::default()
        };
        image.configured_max_message_length = 99_999;
        assert_eq!(decide_media(&image).max_message_length, 15_000);
        image.configured_max_message_length = 100;
        assert_eq!(decide_media(&image).max_message_length, 500);
    }

    fn decision_max(facts: &MatrixMediaFacts) -> MatrixMediaVerdict {
        decide_media(facts).verdict
    }

    #[test]
    fn dedupe_is_bounded_fifo_and_target_refuses_unbound_scope() {
        let dedupe = MatrixDedupeFacts {
            event_id: "$new".into(),
            seen_event_ids: vec!["$a".into(), "$b".into()],
            capacity: 2,
        };
        let decision = decide_dedupe(&dedupe);
        assert_eq!(decision.verdict, MatrixDedupeVerdict::Admitted);
        assert_eq!(decision.evicted.as_deref(), Some("$a"));
        let mut repeat = dedupe.clone();
        repeat.event_id = "$b".into();
        assert_eq!(
            decide_dedupe(&repeat).verdict,
            MatrixDedupeVerdict::Duplicate
        );
        let target = SendTargetFacts {
            target_ref: "!r:example.org:$evt".into(),
            guard_verdict: ProfileGuardVerdict::Bound,
            ..SendTargetFacts::default()
        };
        let decision = resolve_send_target(&target);
        assert_eq!(decision.verdict, SendTargetVerdict::Thread);
        assert_eq!(decision.resolved_event_id.as_deref(), Some("$evt"));
        let mut unbound = target;
        unbound.guard_verdict = ProfileGuardVerdict::DroppedUnbound;
        assert_eq!(
            resolve_send_target(&unbound).verdict,
            SendTargetVerdict::DroppedGuard
        );
    }
}
