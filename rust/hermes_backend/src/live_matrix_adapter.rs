// Live, fail-closed MATRIX platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the MATRIX platform whose Python adapter lives at
// `plugins/platforms/matrix/adapter.py`. It is deliberately a shell, not a client:
//
// - Every decision is delegated to the pure core in `gateway_matrix.rs` (`decide`,
//   `profile_guard`, `resolve_send_target`, ...). Those helpers read no environment, socket,
//   clock, filesystem, process table or secret store; all facts are injected.
// - The impure edge is exactly ONE seam: `MatrixTransport`. The adapter only ever calls
//   `send_event`, `send_message`, `upload_media` or `join_room` on a transport the host
//   injected at construction. There is no default client and no fake success: with no
//   transport, every operation that would touch the wire refuses closed.
// - All config is injected through `MatrixConfig`. Nothing here derives a home, reads an
//   env var, opens a socket or resolves a profile from process globals. The host binds the
//   owning profile scope before constructing the adapter.
// - Room identity, member counts, DM classification, sender authorization, voice-park
//   state, reaction prompt registries and display names are impure leaves; their outcomes
//   arrive as facts in the config. This shell never guesses a delivery bot or a room.
//
// Field names mirror `plugins/platforms/matrix/adapter.py` and the composed `MatrixFacts`
// wire shape: `!command` translation, MSC3952 `m.mentions.user_ids`, `m.relates_to`
// thread/reply identity and `mxc://` media are all handled by the injected core.
//
// No emitted decision or error contains a raw room id, message body, user id, key,
// homeserver URL or config value: errors are a closed vocabulary of static sentences and
// raw identifiers are consumed only inside comparisons.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_matrix_adapter;` to `rust/hermes_backend/src/lib.rs`, then construct a
// `MatrixAdapter` with a real `MatrixTransport` from a Matrix sync branch.

#![deny(warnings)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::gateway_matrix::{
    CommandFacts, EventRouteVerdict, MAX_CONTENT_BYTES, MatrixDedupeFacts, MatrixDedupeVerdict,
    MatrixFacts, MatrixMediaFacts, MatrixMediaVerdict, MentionAuthFacts, MentionAuthVerdict,
    ProfileGuardFacts, ProfileGuardVerdict, SEEN_EVENT_MAX, SendTargetFacts, SendTargetVerdict,
    ThreadIdentityFacts, decide, decide_dedupe, decide_media, decide_mention_auth,
    normalize_profile, profile_guard, resolve_max_message_length, resolve_send_target,
    resolve_thread_identity,
};

// --------------------------------------------------------------------------- //
// Closed error / refusal vocabulary (never carries a secret, raw event or config)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MatrixError {
    #[error("matrix: no transport is bound")]
    NoTransport,
    #[error("matrix: upload exceeded the configured byte cap")]
    OversizedMedia,
    #[error("matrix: transport refused the operation")]
    TransportRefused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MatrixRefusal {
    #[error("refused: profile scope is unbound")]
    UnboundProfile,
    #[error("refused: profile is not served by this gateway")]
    UnservedProfile,
    #[error("refused: only a foreign adapter matched")]
    ForeignAdapter,
    #[error("refused: room identity is unknown")]
    UnknownRoom,
    #[error("refused: Matrix event is malformed")]
    MalformedEvent,
    #[error("refused: Matrix event is a duplicate")]
    DuplicateEvent,
    #[error("refused: event did not target this bot")]
    WrongBot,
    #[error("refused: sender is not authorized")]
    UnauthorizedSender,
    #[error("refused: room is not allowlisted")]
    RoomNotAllowed,
    #[error("refused: no bot mention in this room")]
    NoMention,
    #[error("refused: no bot mention inside a bot thread")]
    ThreadNoMention,
    #[error("refused: encrypted events are not supported")]
    EncryptionUnsupported,
    #[error("refused: event type has no inbound handler")]
    UnsupportedEvent,
    #[error("refused: event was redacted")]
    Redacted,
    #[error("refused: self-sent event is ignored")]
    SelfSender,
    #[error("refused: system or bridge sender is ignored")]
    SystemSender,
    #[error("refused: sender is ignored by configuration")]
    IgnoredSender,
    #[error("refused: event predates the startup grace window")]
    OldEvent,
    #[error("refused: edits are not handled")]
    EditIgnored,
    #[error("refused: notices are not processed")]
    NoticeIgnored,
    #[error("refused: inbound media URL is not mxc://")]
    NonMxcMedia,
    #[error("refused: inbound media exceeds the byte cap")]
    OversizedMedia,
    #[error("refused: no transport is bound")]
    MissingTransport,
    #[error("refused: transport failed the operation")]
    SendFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DispatchVerdict {
    #[error("matrix: message dispatched")]
    Admitted,
    #[error("refused: profile scope is unbound")]
    RefusedUnboundProfile,
    #[error("refused: profile stamp does not match the bound profile")]
    RefusedForeignProfile,
    #[error("refused: profile is not served by this gateway")]
    RefusedUnservedProfile,
    #[error("refused: room identity is unknown")]
    RefusedUnknownRoom,
    #[error("refused: room is not allowlisted")]
    RefusedRoomNotAllowed,
    #[error("refused: send target is malformed")]
    RefusedMalformedTarget,
    #[error("refused: no transport is bound")]
    RefusedNoTransport,
    #[error("refused: outbound media exceeds the byte cap")]
    RefusedOversizedMedia,
    #[error("refused: outbound text exceeds the configured length cap")]
    RefusedOversizedMessage,
    #[error("refused: transport failed the operation")]
    SendFailed,
}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected connection. No implementation opens a socket.
// --------------------------------------------------------------------------- //

pub trait MatrixTransport {
    // Send an already-validated non-message room event (m.reaction, m.room.redaction, ...).
    fn send_event(
        &self,
        room_id: &str,
        event_type: &str,
        content: &Value,
    ) -> Result<(), MatrixError>;
    // Send an already-validated `m.room.message` event body.
    fn send_message(&self, room_id: &str, content: &Value) -> Result<(), MatrixError>;
    // Upload one size-checked media payload; the transport owns the mxc upload.
    fn upload_media(&self, room_id: &str, media: &OutboundMedia) -> Result<(), MatrixError>;
    // Join a room after an authorized invite has been admitted.
    fn join_room(&self, room_id: &str) -> Result<(), MatrixError>;
}

// --------------------------------------------------------------------------- //
// Injected config
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixCaps {
    pub require_mention: bool,
    pub thread_require_mention: bool,
    pub process_notices: bool,
    pub allow_room_mentions: bool,
    pub auto_thread: bool,
    pub dm_auto_thread: bool,
    pub dm_mention_threads: bool,
    pub session_scope: String,
    // Host declaration only. The pure core never routes `m.room.encrypted` as plain text.
    pub encryption_supported: bool,
}

impl Default for MatrixCaps {
    fn default() -> Self {
        Self {
            require_mention: true,
            thread_require_mention: false,
            process_notices: false,
            allow_room_mentions: false,
            auto_thread: false,
            dm_auto_thread: false,
            dm_mention_threads: false,
            session_scope: "auto".to_string(),
            encryption_supported: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaLimits {
    // 0 selects the core default (100 MiB).
    pub max_media_bytes: u64,
    // 0 selects the core default/max-message-length ceiling (15_000).
    pub max_message_length: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatrixConfig {
    pub homeserver_url: String,
    pub bot_user_id: String,
    // Explicitly bound profile scope; empty is unbound, never a fallback to "default".
    pub profile: String,
    pub served_profiles: Vec<String>,
    // Host-resolved room identity: an unlisted room is unknown and fails closed.
    pub known_rooms: Vec<String>,
    pub dm_rooms: Vec<String>,
    pub allowed_rooms: Vec<String>,
    pub free_rooms: Vec<String>,
    pub bot_threads: Vec<String>,
    pub allowed_users: Vec<String>,
    // Already resolved from the owning profile's scoped secret store by the host.
    pub allow_all_users: bool,
    pub ignored_user_senders: Vec<String>,
    pub system_senders: Vec<String>,
    pub known_commands: Vec<String>,
    pub known_skills: Vec<String>,
    // False for a plugin/foreign adapter; the core refuses it.
    pub first_party: bool,
    pub caps: MatrixCaps,
    pub media_limits: MediaLimits,
    // Host-injected startup timestamp (seconds); 0 disables the grace check.
    pub startup_ts: f64,
}

// --------------------------------------------------------------------------- //
// Ingress shapes
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedMedia {
    pub msgtype: String,
    pub media_type: String,
    pub url: String,
    pub size_bytes: u64,
    pub is_voice: bool,
    pub body_is_caption: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedReaction {
    pub key: String,
    pub reacts_to_event_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressAdmission {
    pub room_id: String,
    pub event_id: String,
    pub sender: String,
    pub profile: String,
    pub thread_id: Option<String>,
    pub synthetic_thread: bool,
    pub reply_to_event_id: Option<String>,
    // Resolved `!command` token, if the stripped body carried a known command.
    pub command: Option<String>,
    // Prompt after mention/reply stripping AND command translation.
    pub prompt: String,
    // Prompt after mention/reply stripping, before command translation.
    pub stripped_body: String,
    pub msgtype: String,
    pub media: Option<AdmittedMedia>,
    pub reaction: Option<AdmittedReaction>,
}

// Short-lived, host-facing verdict: keeping Admit inline avoids an allocation on
// the hot ingress path and matches the existing pattern-match sites across crates.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit(IngressAdmission),
    Invite {
        room_id: String,
        is_direct: bool,
        inviter: String,
    },
    Ignored,
    Refused(MatrixRefusal),
}

// --------------------------------------------------------------------------- //
// Outbound shapes
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboundMedia {
    pub filename: String,
    pub mimetype: String,
    pub msgtype: String,
    pub data: Vec<u8>,
    pub caption: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboundMessage {
    // Bare `!room` or `!room:$event` thread address, parsed by the pure core.
    pub target: String,
    pub text: String,
    pub profile: String,
    pub thread_id: String,
    pub reply_to_event_id: String,
    // Empty means `m.room.message`; a non-message type routes through `send_event`.
    pub event_type: String,
    // `m.text` (default) or `m.notice`.
    pub msgtype: String,
    // Host-injected formatted body; when absent a minimal escaped HTML body is built.
    pub formatted_body: Option<String>,
    pub media: Option<OutboundMedia>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchResult {
    pub verdict: DispatchVerdict,
    pub sent: usize,
}

// --------------------------------------------------------------------------- //
// Pure extraction helpers (no I/O; raw values are only compared, never emitted)
// --------------------------------------------------------------------------- //

fn field_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

fn field_bool(value: &Value, key: &str) -> bool {
    value.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn field_u64(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(|v| v.as_u64()).unwrap_or(0)
}

fn contains_string(haystack: &[String], needle: &str) -> bool {
    !needle.is_empty() && haystack.iter().any(|entry| entry == needle)
}

fn guard_refusal(verdict: ProfileGuardVerdict) -> MatrixRefusal {
    match verdict {
        ProfileGuardVerdict::DroppedUnbound => MatrixRefusal::UnboundProfile,
        ProfileGuardVerdict::DroppedUnserved => MatrixRefusal::UnservedProfile,
        ProfileGuardVerdict::DroppedForeignAdapter => MatrixRefusal::ForeignAdapter,
        ProfileGuardVerdict::DroppedUnknownRoom => MatrixRefusal::UnknownRoom,
        ProfileGuardVerdict::Bound => MatrixRefusal::MalformedEvent,
    }
}

fn event_refusal(verdict: EventRouteVerdict) -> Option<MatrixRefusal> {
    match verdict {
        EventRouteVerdict::HandleText
        | EventRouteVerdict::HandleMedia
        | EventRouteVerdict::HandleReaction
        | EventRouteVerdict::HandleInvite => None,
        EventRouteVerdict::DroppedGuard => Some(MatrixRefusal::MalformedEvent),
        EventRouteVerdict::DroppedRedaction => Some(MatrixRefusal::Redacted),
        EventRouteVerdict::DroppedEncrypted => Some(MatrixRefusal::EncryptionUnsupported),
        EventRouteVerdict::DroppedNonInviteMember | EventRouteVerdict::DroppedUnsupported => {
            Some(MatrixRefusal::UnsupportedEvent)
        }
        EventRouteVerdict::DroppedSelf => Some(MatrixRefusal::WrongBot),
        EventRouteVerdict::DroppedSystemSender => Some(MatrixRefusal::SystemSender),
        EventRouteVerdict::DroppedIgnoredSender => Some(MatrixRefusal::IgnoredSender),
        EventRouteVerdict::DroppedRoom => Some(MatrixRefusal::RoomNotAllowed),
        EventRouteVerdict::DroppedDuplicate => Some(MatrixRefusal::DuplicateEvent),
        EventRouteVerdict::DroppedOld => Some(MatrixRefusal::OldEvent),
        EventRouteVerdict::DroppedEdit => Some(MatrixRefusal::EditIgnored),
        EventRouteVerdict::DroppedNotice => Some(MatrixRefusal::NoticeIgnored),
    }
}

fn mention_refusal(verdict: MentionAuthVerdict) -> Option<MatrixRefusal> {
    match verdict {
        MentionAuthVerdict::Admitted => None,
        MentionAuthVerdict::DroppedGuard => Some(MatrixRefusal::MalformedEvent),
        MentionAuthVerdict::DroppedUnauthorizedSender => Some(MatrixRefusal::UnauthorizedSender),
        MentionAuthVerdict::DroppedRoomNotAllowed => Some(MatrixRefusal::RoomNotAllowed),
        MentionAuthVerdict::DroppedNoMention => Some(MatrixRefusal::NoMention),
        MentionAuthVerdict::DroppedThreadNoMention => Some(MatrixRefusal::ThreadNoMention),
    }
}

fn media_refusal(verdict: MatrixMediaVerdict) -> Option<MatrixRefusal> {
    match verdict {
        MatrixMediaVerdict::DroppedNonMxcUrl => Some(MatrixRefusal::NonMxcMedia),
        MatrixMediaVerdict::DroppedOversized => Some(MatrixRefusal::OversizedMedia),
        MatrixMediaVerdict::Photo
        | MatrixMediaVerdict::Voice
        | MatrixMediaVerdict::Audio
        | MatrixMediaVerdict::Video
        | MatrixMediaVerdict::Document => None,
    }
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn outbound_mentions(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric()
                    || matches!(bytes[end], b'.' | b'_' | b'-' | b'='))
            {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b':' {
                let mut token_end = end + 1;
                while token_end < bytes.len()
                    && (bytes[token_end].is_ascii_alphanumeric()
                        || matches!(bytes[token_end], b'.' | b'-'))
                {
                    token_end += 1;
                }
                if token_end > end + 1 {
                    let id = text[start..token_end].to_string();
                    if !found.contains(&id) {
                        found.push(id);
                    }
                    i = token_end;
                    continue;
                }
            }
        }
        i += 1;
    }
    found
}

fn has_outbound_room_mention(text: &str) -> bool {
    for (idx, _) in text.match_indices("@room") {
        let before_ok = idx == 0
            || text[..idx]
                .chars()
                .last()
                .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_' && ch != '/');
        let after_ok = text[idx + "@room".len()..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric() && !matches!(ch, '_' | ':' | '.' | '-'));
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

pub struct MatrixAdapter {
    config: MatrixConfig,
    transport: Option<Rc<dyn MatrixTransport>>,
    seen: RefCell<VecDeque<String>>,
}

impl std::fmt::Debug for MatrixAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .field("seen_events", &self.seen.borrow().len())
            .finish_non_exhaustive()
    }
}

impl MatrixAdapter {
    // No transport: every action that would touch the wire refuses closed.
    pub fn new(config: MatrixConfig) -> Self {
        Self {
            config,
            transport: None,
            seen: RefCell::new(VecDeque::new()),
        }
    }

    pub fn with_transport(config: MatrixConfig, transport: Rc<dyn MatrixTransport>) -> Self {
        Self {
            config,
            transport: Some(transport),
            seen: RefCell::new(VecDeque::new()),
        }
    }

    pub fn profile(&self) -> &str {
        &self.config.profile
    }

    pub fn homeserver_url(&self) -> &str {
        &self.config.homeserver_url
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    fn guard_facts(&self, room_id: String, room_known: bool) -> ProfileGuardFacts {
        ProfileGuardFacts {
            bound_profile: self.config.profile.clone(),
            served_profiles: self.config.served_profiles.clone(),
            room_id,
            room_known,
            first_party: self.config.first_party,
        }
    }

    // Parse one Matrix room event into the composed core facts. Mention stripping and
    // reply-fallback stripping are precomputed so the final body can be fed to command
    // translation; `decide` then reproduces the same result from the injected facts.
    fn facts_for_event(&self, event: &Value) -> (MatrixFacts, String, String, String) {
        let event_type = field_str(event, "type").to_string();
        let event_id = field_str(event, "event_id").to_string();
        let room_id = field_str(event, "room_id").to_string();
        let sender = field_str(event, "sender").to_string();
        let content = event.get("content").filter(|value| value.is_object());
        let membership = content
            .map(|c| field_str(c, "membership").to_string())
            .unwrap_or_default();
        let body = content
            .map(|c| field_str(c, "body").to_string())
            .unwrap_or_default();
        let formatted_body = content
            .map(|c| field_str(c, "formatted_body").to_string())
            .unwrap_or_default();
        let msgtype = content
            .map(|c| field_str(c, "msgtype").to_string())
            .unwrap_or_default();
        let relates = content
            .and_then(|c| c.get("m.relates_to"))
            .filter(|value| value.is_object());
        let rel_type = relates
            .map(|r| field_str(r, "rel_type").to_string())
            .unwrap_or_default();
        let relates_event_id = relates
            .map(|r| field_str(r, "event_id").to_string())
            .unwrap_or_default();
        let in_reply_to_event_id = relates
            .and_then(|r| r.get("m.in_reply_to"))
            .map(|r| field_str(r, "event_id").to_string())
            .unwrap_or_default();
        let reaction_key = relates
            .map(|r| field_str(r, "key").to_string())
            .unwrap_or_default();
        let mention_user_ids = content
            .and_then(|c| c.get("m.mentions"))
            .and_then(|m| m.get("user_ids"))
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| id.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let info = content
            .and_then(|c| c.get("info"))
            .filter(|value| value.is_object());
        let mimetype = info
            .map(|i| field_str(i, "mimetype").to_string())
            .unwrap_or_default();
        let size_bytes = info.map(|i| field_u64(i, "size")).unwrap_or(0);
        let mut url = content
            .map(|c| field_str(c, "url").to_string())
            .unwrap_or_default();
        if url.is_empty() {
            url = content
                .and_then(|c| c.get("file"))
                .and_then(|f| f.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        let voice_marker = content
            .map(|c| c.get("org.matrix.msc3245.voice").is_some())
            .unwrap_or(false);
        let is_direct = content.map(|c| field_bool(c, "is_direct")).unwrap_or(false);
        let event_ts = event
            .get("origin_server_ts")
            .and_then(Value::as_f64)
            .map(|ms| ms / 1000.0)
            .unwrap_or(0.0);

        let is_dm = is_direct || contains_string(&self.config.dm_rooms, &room_id);
        let room_known = is_dm || contains_string(&self.config.known_rooms, &room_id);
        let room_allowed = self.config.allowed_rooms.is_empty()
            || is_dm
            || contains_string(&self.config.allowed_rooms, &room_id);
        let guard = profile_guard(&self.guard_facts(room_id.clone(), room_known));
        let sender_authorized =
            self.config.allow_all_users || contains_string(&self.config.allowed_users, &sender);
        let thread_id = if rel_type == "m.thread" && !relates_event_id.is_empty() {
            Some(relates_event_id.clone())
        } else {
            None
        };
        let in_bot_thread = thread_id
            .as_deref()
            .is_some_and(|root| contains_string(&self.config.bot_threads, root));

        let mention = decide_mention_auth(&MentionAuthFacts {
            bot_user_id: self.config.bot_user_id.clone(),
            body: body.clone(),
            formatted_body: formatted_body.clone(),
            mention_user_ids: mention_user_ids.clone(),
            is_dm,
            room_id: room_id.clone(),
            allowed_rooms: self.config.allowed_rooms.clone(),
            free_rooms: self.config.free_rooms.clone(),
            require_mention: self.config.caps.require_mention,
            thread_require_mention: self.config.caps.thread_require_mention,
            in_bot_thread,
            sender_authorized,
            guard_verdict: guard.verdict,
        });
        let thread_facts = ThreadIdentityFacts {
            rel_type: rel_type.clone(),
            relates_event_id: relates_event_id.clone(),
            in_reply_to_event_id: in_reply_to_event_id.clone(),
            body: mention.stripped_body.clone(),
            is_dm,
            is_mentioned: mention.is_mentioned,
            session_scope: self.config.caps.session_scope.clone(),
            auto_thread: self.config.caps.auto_thread,
            dm_auto_thread: self.config.caps.dm_auto_thread,
            dm_mention_threads: self.config.caps.dm_mention_threads,
            event_id: event_id.clone(),
        };
        let thread_decision = resolve_thread_identity(&thread_facts);
        let stripped_body = thread_decision.stripped_body.clone();

        let seen: Vec<String> = self.seen.borrow().iter().cloned().collect();
        let dedupe_facts = MatrixDedupeFacts {
            event_id: event_id.clone(),
            seen_event_ids: seen,
            capacity: SEEN_EVENT_MAX,
        };
        let dedupe = decide_dedupe(&dedupe_facts);

        let facts = MatrixFacts {
            profile: self.guard_facts(room_id.clone(), room_known),
            event: crate::gateway_matrix::EventRouteFacts {
                event_type,
                membership,
                msgtype: msgtype.clone(),
                rel_type,
                is_self_sender: sender == self.config.bot_user_id,
                is_system_sender: contains_string(&self.config.system_senders, &sender),
                sender_ignored: contains_string(&self.config.ignored_user_senders, &sender),
                room_allowed,
                is_duplicate: dedupe.verdict == MatrixDedupeVerdict::Duplicate,
                event_ts,
                startup_ts: self.config.startup_ts,
                process_notices: self.config.caps.process_notices,
                guard_verdict: guard.verdict,
            },
            command: CommandFacts {
                body: stripped_body.clone(),
                known_commands: self.config.known_commands.clone(),
                known_skills: self.config.known_skills.clone(),
            },
            mention: MentionAuthFacts {
                bot_user_id: self.config.bot_user_id.clone(),
                body,
                formatted_body,
                mention_user_ids,
                is_dm,
                room_id: room_id.clone(),
                allowed_rooms: self.config.allowed_rooms.clone(),
                free_rooms: self.config.free_rooms.clone(),
                require_mention: self.config.caps.require_mention,
                thread_require_mention: self.config.caps.thread_require_mention,
                in_bot_thread,
                sender_authorized,
                guard_verdict: guard.verdict,
            },
            thread: thread_facts,
            media: MatrixMediaFacts {
                msgtype,
                mimetype,
                voice_marker,
                body: content
                    .map(|c| field_str(c, "body").to_string())
                    .unwrap_or_default(),
                url,
                size_bytes,
                max_media_bytes: self.config.media_limits.max_media_bytes,
                configured_max_message_length: self.config.media_limits.max_message_length,
                allow_room_mentions: self.config.caps.allow_room_mentions,
                outbound_mention_user_ids: Vec::new(),
                has_outbound_room_mention: false,
            },
            dedupe: dedupe_facts,
            target: SendTargetFacts::default(),
        };
        (facts, room_id, sender, reaction_key)
    }

    // Parse, delegate every decision to the pure core, then execute only the side effects
    // the core admitted (a room join or, for egress, a send through the injected seam).
    pub fn handle_event(&self, event: &Value) -> IngressVerdict {
        if self.transport.is_none() {
            return IngressVerdict::Refused(MatrixRefusal::MissingTransport);
        }
        let (facts, room_id, sender, reaction_key) = self.facts_for_event(event);
        let guard_verdict = profile_guard(&facts.profile).verdict;
        if guard_verdict != ProfileGuardVerdict::Bound {
            return IngressVerdict::Refused(guard_refusal(guard_verdict));
        }
        let verdict = decide(&facts);
        let route = verdict.event.verdict;
        if let Some(refusal) = event_refusal(route) {
            return IngressVerdict::Refused(refusal);
        }
        if verdict.dedupe.verdict == MatrixDedupeVerdict::NoKey {
            return IngressVerdict::Refused(MatrixRefusal::MalformedEvent);
        }
        if verdict.dedupe.verdict == MatrixDedupeVerdict::Duplicate {
            return IngressVerdict::Refused(MatrixRefusal::DuplicateEvent);
        }
        if let Some(refusal) = mention_refusal(verdict.mention.verdict) {
            // Reaction and invite handlers gate only on identity + authorization; the
            // mention rung applies to room messages (text and media).
            if matches!(
                route,
                EventRouteVerdict::HandleText | EventRouteVerdict::HandleMedia
            ) {
                return IngressVerdict::Refused(refusal);
            }
        }
        if route == EventRouteVerdict::HandleMedia {
            if let Some(refusal) = media_refusal(verdict.media.verdict) {
                return IngressVerdict::Refused(refusal);
            }
        }
        if route != EventRouteVerdict::HandleText
            && route != EventRouteVerdict::HandleMedia
            && !sender_authorized(&facts)
        {
            return IngressVerdict::Refused(MatrixRefusal::UnauthorizedSender);
        }

        if route == EventRouteVerdict::HandleInvite {
            let transport = match self.transport.as_ref() {
                Some(transport) => transport,
                None => return IngressVerdict::Refused(MatrixRefusal::MissingTransport),
            };
            if transport.join_room(&room_id).is_err() {
                return IngressVerdict::Refused(MatrixRefusal::SendFailed);
            }
            return IngressVerdict::Invite {
                room_id,
                is_direct: facts.mention.is_dm,
                inviter: sender,
            };
        }

        // Admitted: mark the stable event key in the bounded FIFO (oldest evicted first).
        if let Some(key) = verdict.dedupe.key.as_deref() {
            let mut seen = self.seen.borrow_mut();
            if verdict.dedupe.evicted.is_some() {
                seen.pop_front();
            }
            seen.push_back(key.to_string());
        }

        let media = if route == EventRouteVerdict::HandleMedia {
            Some(AdmittedMedia {
                msgtype: facts.media.msgtype.clone(),
                media_type: verdict.media.media_type.clone(),
                url: facts.media.url.clone(),
                size_bytes: facts.media.size_bytes,
                is_voice: verdict.media.is_voice,
                body_is_caption: verdict.media.body_is_caption,
            })
        } else {
            None
        };
        let reaction = if route == EventRouteVerdict::HandleReaction {
            Some(AdmittedReaction {
                key: reaction_key,
                reacts_to_event_id: facts.thread.relates_event_id.clone(),
            })
        } else {
            None
        };

        IngressVerdict::Admit(IngressAdmission {
            room_id,
            event_id: facts.dedupe.event_id.clone(),
            sender,
            profile: verdict.profile.profile.unwrap_or_default(),
            thread_id: verdict.thread.thread_id,
            synthetic_thread: verdict.thread.synthetic_thread,
            reply_to_event_id: verdict.thread.reply_to_message_id,
            command: verdict.command.token,
            prompt: verdict.command.prompt,
            stripped_body: facts.command.body,
            msgtype: facts.media.msgtype,
            media,
            reaction,
        })
    }

    // Admission for egress happens BEFORE the transport is touched. The target is parsed
    // by the pure core; an unbound/cross profile, unknown room, malformed ref, oversized
    // payload or missing transport refuses closed.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        let target = resolve_send_target(&SendTargetFacts {
            target_ref: message.target.clone(),
            reply_to_event_id: message.reply_to_event_id.clone(),
            thread_id: message.thread_id.clone(),
            guard_verdict: ProfileGuardVerdict::Bound,
        });
        if target.verdict == SendTargetVerdict::DroppedGuard
            || target.verdict == SendTargetVerdict::DroppedMalformedRef
        {
            return DispatchResult {
                verdict: DispatchVerdict::RefusedMalformedTarget,
                sent: 0,
            };
        }
        let room_id = match target.room_id.as_deref() {
            Some(room) => room.to_string(),
            None => {
                return DispatchResult {
                    verdict: DispatchVerdict::RefusedMalformedTarget,
                    sent: 0,
                };
            }
        };
        // The guard runs with the REAL resolved room; no placeholder widens admission.
        let room_known = contains_string(&self.config.known_rooms, &room_id)
            || contains_string(&self.config.dm_rooms, &room_id);
        let guard = profile_guard(&self.guard_facts(room_id.clone(), room_known));
        if guard.verdict != ProfileGuardVerdict::Bound {
            let verdict = match guard.verdict {
                ProfileGuardVerdict::DroppedUnbound => DispatchVerdict::RefusedUnboundProfile,
                ProfileGuardVerdict::DroppedUnserved => DispatchVerdict::RefusedUnservedProfile,
                ProfileGuardVerdict::DroppedForeignAdapter => {
                    DispatchVerdict::RefusedForeignProfile
                }
                ProfileGuardVerdict::DroppedUnknownRoom => DispatchVerdict::RefusedUnknownRoom,
                ProfileGuardVerdict::Bound => DispatchVerdict::RefusedUnboundProfile,
            };
            return DispatchResult { verdict, sent: 0 };
        }
        let bound_profile = match guard.profile.as_deref() {
            Some(profile) => profile.to_string(),
            None => {
                return DispatchResult {
                    verdict: DispatchVerdict::RefusedUnboundProfile,
                    sent: 0,
                };
            }
        };
        let message_profile = match normalize_profile(&message.profile) {
            Some(profile) => profile,
            None => {
                return DispatchResult {
                    verdict: DispatchVerdict::RefusedUnboundProfile,
                    sent: 0,
                };
            }
        };
        if message_profile != bound_profile {
            return DispatchResult {
                verdict: DispatchVerdict::RefusedForeignProfile,
                sent: 0,
            };
        }
        let transport = match self.transport.as_ref() {
            Some(transport) => transport,
            None => {
                return DispatchResult {
                    verdict: DispatchVerdict::RefusedNoTransport,
                    sent: 0,
                };
            }
        };
        let is_dm = contains_string(&self.config.dm_rooms, &room_id);
        if !is_dm
            && !self.config.allowed_rooms.is_empty()
            && !contains_string(&self.config.allowed_rooms, &room_id)
        {
            return DispatchResult {
                verdict: DispatchVerdict::RefusedRoomNotAllowed,
                sent: 0,
            };
        }

        let max_media_bytes = if self.config.media_limits.max_media_bytes == 0 {
            crate::gateway_matrix::DEFAULT_MAX_MEDIA_BYTES
        } else {
            self.config.media_limits.max_media_bytes
        };

        if let Some(media) = message.media.as_ref() {
            if media.data.len() as u64 > max_media_bytes {
                return DispatchResult {
                    verdict: DispatchVerdict::RefusedOversizedMedia,
                    sent: 0,
                };
            }
            return match transport.upload_media(&room_id, media) {
                Ok(()) => DispatchResult {
                    verdict: DispatchVerdict::Admitted,
                    sent: 1,
                },
                Err(MatrixError::OversizedMedia) => DispatchResult {
                    verdict: DispatchVerdict::RefusedOversizedMedia,
                    sent: 0,
                },
                Err(_) => DispatchResult {
                    verdict: DispatchVerdict::SendFailed,
                    sent: 0,
                },
            };
        }

        let msgtype = if message.msgtype.trim().is_empty() {
            "m.text".to_string()
        } else {
            message.msgtype.clone()
        };
        let mentions = outbound_mentions(&message.text);
        let media_decision = decide_media(&MatrixMediaFacts {
            msgtype: msgtype.clone(),
            allow_room_mentions: self.config.caps.allow_room_mentions,
            outbound_mention_user_ids: mentions.clone(),
            has_outbound_room_mention: has_outbound_room_mention(&message.text),
            configured_max_message_length: self.config.media_limits.max_message_length,
            max_media_bytes: self.config.media_limits.max_media_bytes,
            ..MatrixMediaFacts::default()
        });
        let max_message_length =
            resolve_max_message_length(self.config.media_limits.max_message_length);
        if media_decision.max_message_length != max_message_length {
            return DispatchResult {
                verdict: DispatchVerdict::RefusedOversizedMessage,
                sent: 0,
            };
        }
        if message.text.len() > max_message_length {
            return DispatchResult {
                verdict: DispatchVerdict::RefusedOversizedMessage,
                sent: 0,
            };
        }

        let mut content = Map::new();
        content.insert("msgtype".to_string(), Value::String(msgtype));
        content.insert("body".to_string(), Value::String(message.text.clone()));
        let html = message.formatted_body.clone().unwrap_or_else(|| {
            format!(
                "<p>{}</p>",
                html_escape(&message.text).replace('\n', "<br/>")
            )
        });
        if !html.is_empty() && html != message.text {
            content.insert(
                "format".to_string(),
                Value::String("org.matrix.custom.html".to_string()),
            );
            content.insert("formatted_body".to_string(), Value::String(html));
        }

        for field in &media_decision.mention_fields {
            match field.as_str() {
                "user_ids" => {
                    let mut mentions_value = Map::new();
                    mentions_value.insert(
                        "user_ids".to_string(),
                        Value::Array(mentions.iter().cloned().map(Value::String).collect()),
                    );
                    content.insert("m.mentions".to_string(), Value::Object(mentions_value));
                }
                "room" => {
                    if !content.contains_key("m.mentions") {
                        content.insert("m.mentions".to_string(), Value::Object(Map::new()));
                    }
                    if let Some(Value::Object(map)) = content.get_mut("m.mentions") {
                        map.insert("room".to_string(), Value::Bool(true));
                    }
                }
                _ => {}
            }
        }

        let mut relates = Map::new();
        let fields = &target.relation_fields;
        let reply_to = if message.reply_to_event_id.is_empty() {
            None
        } else {
            Some(message.reply_to_event_id.clone())
        };
        if fields.iter().any(|field| field == "m.in_reply_to") {
            if let Some(event_id) = reply_to.as_deref() {
                let mut reply = Map::new();
                reply.insert("event_id".to_string(), Value::String(event_id.to_string()));
                relates.insert("m.in_reply_to".to_string(), Value::Object(reply));
            }
        }
        // `rel_type` is armed by an explicit `thread_id` (Python `_apply_relation_metadata`)
        // OR by a `!room:$event` target, whose event id `_parse_send_target` returns as the
        // caller `thread_id`. `resolve_send_target` itself stays byte-parity; arming is here.
        if fields.iter().any(|field| field == "rel_type") || target.resolved_event_id.is_some() {
            let root = if message.thread_id.is_empty() {
                target.resolved_event_id.clone().unwrap_or_default()
            } else {
                message.thread_id.clone()
            };
            relates.insert(
                "rel_type".to_string(),
                Value::String("m.thread".to_string()),
            );
            relates.insert("event_id".to_string(), Value::String(root.clone()));
            relates.insert("is_falling_back".to_string(), Value::Bool(true));
            if !relates.contains_key("m.in_reply_to") {
                let mut reply = Map::new();
                reply.insert("event_id".to_string(), Value::String(root));
                relates.insert("m.in_reply_to".to_string(), Value::Object(reply));
            }
        }
        if !relates.is_empty() {
            content.insert("m.relates_to".to_string(), Value::Object(relates));
        }

        if serde_json::to_vec(&Value::Object(content.clone()))
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX)
            > MAX_CONTENT_BYTES
        {
            content.remove("format");
            content.remove("formatted_body");
        }

        let payload = Value::Object(content);
        let outcome =
            if message.event_type.trim().is_empty() || message.event_type == "m.room.message" {
                transport.send_message(&room_id, &payload)
            } else {
                transport.send_event(&room_id, message.event_type.trim(), &payload)
            };
        match outcome {
            Ok(()) => DispatchResult {
                verdict: DispatchVerdict::Admitted,
                sent: 1,
            },
            Err(_) => DispatchResult {
                verdict: DispatchVerdict::SendFailed,
                sent: 0,
            },
        }
    }
}

// Authorization is a host-injected fact; the helper keeps the reaction/invite gate explicit.
fn sender_authorized(facts: &MatrixFacts) -> bool {
    facts.mention.sender_authorized
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[derive(Debug, Default)]
    struct FakeTransport {
        messages: RefCell<Vec<(String, Value)>>,
        events: RefCell<Vec<(String, String, Value)>>,
        uploads: RefCell<Vec<(String, OutboundMedia)>>,
        joins: RefCell<Vec<String>>,
        fail: bool,
    }

    impl FakeTransport {
        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::default()
            }
        }

        fn messages(&self) -> Vec<(String, Value)> {
            self.messages.borrow().clone()
        }

        fn events(&self) -> Vec<(String, String, Value)> {
            self.events.borrow().clone()
        }

        fn uploads(&self) -> Vec<(String, OutboundMedia)> {
            self.uploads.borrow().clone()
        }

        fn joins(&self) -> Vec<String> {
            self.joins.borrow().clone()
        }
    }

    impl MatrixTransport for FakeTransport {
        fn send_event(
            &self,
            room_id: &str,
            event_type: &str,
            content: &Value,
        ) -> Result<(), MatrixError> {
            if self.fail {
                return Err(MatrixError::TransportRefused);
            }
            self.events.borrow_mut().push((
                room_id.to_string(),
                event_type.to_string(),
                content.clone(),
            ));
            Ok(())
        }

        fn send_message(&self, room_id: &str, content: &Value) -> Result<(), MatrixError> {
            if self.fail {
                return Err(MatrixError::TransportRefused);
            }
            self.messages
                .borrow_mut()
                .push((room_id.to_string(), content.clone()));
            Ok(())
        }

        fn upload_media(&self, room_id: &str, media: &OutboundMedia) -> Result<(), MatrixError> {
            if self.fail {
                return Err(MatrixError::TransportRefused);
            }
            self.uploads
                .borrow_mut()
                .push((room_id.to_string(), media.clone()));
            Ok(())
        }

        fn join_room(&self, room_id: &str) -> Result<(), MatrixError> {
            if self.fail {
                return Err(MatrixError::TransportRefused);
            }
            self.joins.borrow_mut().push(room_id.to_string());
            Ok(())
        }
    }

    const ROOM: &str = "!room:example.test";
    const BOT: &str = "@hermes:example.test";
    const ALICE: &str = "@alice:example.test";

    fn config() -> MatrixConfig {
        MatrixConfig {
            homeserver_url: "https://matrix.example.test".to_string(),
            bot_user_id: BOT.to_string(),
            profile: "default".to_string(),
            served_profiles: vec!["default".to_string()],
            known_rooms: vec![ROOM.to_string()],
            dm_rooms: Vec::new(),
            allowed_rooms: vec![ROOM.to_string()],
            free_rooms: Vec::new(),
            bot_threads: Vec::new(),
            allowed_users: vec![ALICE.to_string()],
            allow_all_users: false,
            ignored_user_senders: Vec::new(),
            system_senders: Vec::new(),
            known_commands: vec!["help".to_string()],
            known_skills: vec!["/arxiv".to_string()],
            first_party: true,
            caps: MatrixCaps::default(),
            media_limits: MediaLimits {
                max_media_bytes: 1024,
                max_message_length: 0,
            },
            startup_ts: 0.0,
        }
    }

    fn adapter() -> (MatrixAdapter, Rc<FakeTransport>) {
        let transport = Rc::new(FakeTransport::default());
        let adapter = MatrixAdapter::with_transport(config(), transport.clone());
        (adapter, transport)
    }

    fn text_event(body: &str, sender: &str) -> Value {
        json!({
            "type": "m.room.message",
            "event_id": "$evt1",
            "room_id": ROOM,
            "sender": sender,
            "origin_server_ts": 1000,
            "content": {
                "msgtype": "m.text",
                "body": body,
                "m.mentions": {"user_ids": [BOT]}
            }
        })
    }

    fn admission(verdict: IngressVerdict) -> IngressAdmission {
        match verdict {
            IngressVerdict::Admit(admission) => admission,
            other => panic!("expected an admitted message, got {other:?}"),
        }
    }

    #[test]
    fn text_message_is_admitted_with_room_identity_and_stripped_body() {
        let (adapter, _) = adapter();
        let verdict = adapter.handle_event(&text_event("@hermes:example.test please help", ALICE));
        let admitted = admission(verdict);
        assert_eq!(admitted.room_id, ROOM);
        assert_eq!(admitted.event_id, "$evt1");
        assert_eq!(admitted.sender, ALICE);
        assert_eq!(admitted.profile, "default");
        assert_eq!(admitted.stripped_body, "please help");
        assert_eq!(admitted.prompt, "please help");
        assert_eq!(admitted.command, None);
        assert_eq!(admitted.thread_id, None);
    }

    #[test]
    fn known_bang_command_is_translated_after_stripping() {
        let (adapter, _) = adapter();
        let admitted =
            admission(adapter.handle_event(&text_event("@hermes:example.test !HELP me", ALICE)));
        assert_eq!(admitted.command.as_deref(), Some("help"));
        assert_eq!(admitted.stripped_body, "!HELP me");
        assert_eq!(admitted.prompt, "/help me");
    }

    #[test]
    fn reply_and_thread_identity_are_preserved() {
        let (adapter, _) = adapter();
        let event = json!({
            "type": "m.room.message",
            "event_id": "$evt2",
            "room_id": ROOM,
            "sender": ALICE,
            "content": {
                "msgtype": "m.text",
                "body": "> <@alice:example.test> quoted\n\nactual reply",
                "m.mentions": {"user_ids": [BOT]},
                "m.relates_to": {
                    "rel_type": "m.thread",
                    "event_id": "$root",
                    "m.in_reply_to": {"event_id": "$prev"}
                }
            }
        });
        let admitted = admission(adapter.handle_event(&event));
        assert_eq!(admitted.thread_id.as_deref(), Some("$root"));
        assert!(!admitted.synthetic_thread);
        assert_eq!(admitted.reply_to_event_id.as_deref(), Some("$prev"));
        assert_eq!(admitted.stripped_body, "actual reply");
    }

    #[test]
    fn reaction_is_admitted_with_key_and_target() {
        let (adapter, _) = adapter();
        let event = json!({
            "type": "m.reaction",
            "event_id": "$react",
            "room_id": ROOM,
            "sender": ALICE,
            "content": {
                "m.relates_to": {
                    "rel_type": "m.annotation",
                    "event_id": "$target",
                    "key": "✅"
                }
            }
        });
        let admitted = admission(adapter.handle_event(&event));
        let reaction = admitted.reaction.expect("reaction");
        assert_eq!(reaction.key, "✅");
        assert_eq!(reaction.reacts_to_event_id, "$target");
    }

    #[test]
    fn unauthorized_sender_is_refused() {
        let (adapter, _) = adapter();
        let verdict = adapter.handle_event(&text_event(
            "@hermes:example.test secret-body",
            "@mallory:example.test",
        ));
        assert_eq!(
            verdict,
            IngressVerdict::Refused(MatrixRefusal::UnauthorizedSender)
        );
    }

    #[test]
    fn wrong_bot_and_self_events_refuse_closed() {
        let (adapter, _) = adapter();
        // A message addressed only to a different bot opens no turn.
        let other_bot = json!({
            "type": "m.room.message",
            "event_id": "$other",
            "room_id": ROOM,
            "sender": ALICE,
            "content": {
                "msgtype": "m.text",
                "body": "@otherbot:example.test hello",
                "m.mentions": {"user_ids": ["@otherbot:example.test"]}
            }
        });
        assert_eq!(
            adapter.handle_event(&other_bot),
            IngressVerdict::Refused(MatrixRefusal::NoMention)
        );
        // The bot's own echo is dropped by the self-sender gate.
        assert_eq!(
            adapter.handle_event(&text_event("hello", BOT)),
            IngressVerdict::Refused(MatrixRefusal::WrongBot)
        );
    }

    #[test]
    fn media_byte_cap_is_enforced() {
        let (adapter, _) = adapter();
        let media_event = |id: &str, size: u64, url: &str| {
            json!({
                "type": "m.room.message",
                "event_id": id,
                "room_id": ROOM,
                "sender": ALICE,
                "content": {
                    "msgtype": "m.image",
                    "body": "photo.png",
                    "url": url,
                    "m.mentions": {"user_ids": [BOT]},
                    "info": {"size": size, "mimetype": "image/png"}
                }
            })
        };
        let admitted = admission(adapter.handle_event(&media_event(
            "$media-ok",
            512,
            "mxc://example.test/abc",
        )));
        let media = admitted.media.expect("media");
        assert_eq!(media.media_type, "image/png");
        assert_eq!(media.size_bytes, 512);
        assert!(!media.body_is_caption);
        assert_eq!(
            adapter.handle_event(&media_event("$media-big", 2048, "mxc://example.test/abc")),
            IngressVerdict::Refused(MatrixRefusal::OversizedMedia)
        );
        assert_eq!(
            adapter.handle_event(&media_event("$media-url", 512, "https://example.test/abc")),
            IngressVerdict::Refused(MatrixRefusal::NonMxcMedia)
        );
    }

    #[test]
    fn encryption_and_unknown_room_refuse_closed() {
        let (adapter, _) = adapter();
        let encrypted = json!({
            "type": "m.room.encrypted",
            "event_id": "$enc",
            "room_id": ROOM,
            "sender": ALICE,
            "content": {"algorithm": "m.megolm.v1.aes-sha2"}
        });
        assert_eq!(
            adapter.handle_event(&encrypted),
            IngressVerdict::Refused(MatrixRefusal::EncryptionUnsupported)
        );
        let unknown = json!({
            "type": "m.room.message",
            "event_id": "$unknown",
            "room_id": "!elsewhere:example.test",
            "sender": ALICE,
            "content": {"msgtype": "m.text", "body": "hi"}
        });
        assert_eq!(
            adapter.handle_event(&unknown),
            IngressVerdict::Refused(MatrixRefusal::UnknownRoom)
        );
    }

    #[test]
    fn authorized_invite_joins_through_the_transport() {
        let (adapter, transport) = adapter();
        let invite = json!({
            "type": "m.room.member",
            "event_id": "$invite",
            "room_id": ROOM,
            "sender": ALICE,
            "content": {"membership": "invite", "is_direct": true}
        });
        assert_eq!(
            adapter.handle_event(&invite),
            IngressVerdict::Invite {
                room_id: ROOM.to_string(),
                is_direct: true,
                inviter: ALICE.to_string(),
            }
        );
        assert_eq!(transport.joins(), vec![ROOM.to_string()]);
    }

    #[test]
    fn missing_transport_refuses_ingress_and_egress() {
        let adapter = MatrixAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(
            adapter.handle_event(&text_event("@hermes:example.test hi", ALICE)),
            IngressVerdict::Refused(MatrixRefusal::MissingTransport)
        );
        let message = OutboundMessage {
            target: ROOM.to_string(),
            text: "hi".to_string(),
            profile: "default".to_string(),
            ..OutboundMessage::default()
        };
        assert_eq!(
            adapter.dispatch(&message).verdict,
            DispatchVerdict::RefusedNoTransport
        );
    }

    #[test]
    fn unbound_and_cross_profile_refuse_closed() {
        let (adapter, _) = adapter();
        let mut foreign = OutboundMessage {
            target: ROOM.to_string(),
            text: "hi".to_string(),
            profile: "other".to_string(),
            ..OutboundMessage::default()
        };
        assert_eq!(
            adapter.dispatch(&foreign).verdict,
            DispatchVerdict::RefusedForeignProfile
        );
        foreign.profile = "   ".to_string();
        assert_eq!(
            adapter.dispatch(&foreign).verdict,
            DispatchVerdict::RefusedUnboundProfile
        );

        let mut unbound_config = config();
        unbound_config.profile = "  ".to_string();
        let unbound =
            MatrixAdapter::with_transport(unbound_config, Rc::new(FakeTransport::default()));
        assert_eq!(
            unbound.handle_event(&text_event("@hermes:example.test hi", ALICE)),
            IngressVerdict::Refused(MatrixRefusal::UnboundProfile)
        );
    }

    #[test]
    fn outbound_text_and_thread_target_route_through_transport() {
        let (adapter, transport) = adapter();
        let message = OutboundMessage {
            target: ROOM.to_string(),
            text: "hello".to_string(),
            profile: "default".to_string(),
            ..OutboundMessage::default()
        };
        let result = adapter.dispatch(&message);
        assert_eq!(result.verdict, DispatchVerdict::Admitted);
        assert_eq!(result.sent, 1);
        let messages = transport.messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, ROOM);
        assert_eq!(messages[0].1["msgtype"], "m.text");
        assert_eq!(messages[0].1["body"], "hello");

        let threaded = OutboundMessage {
            target: format!("{ROOM}:$root"),
            text: "reply".to_string(),
            profile: "default".to_string(),
            ..OutboundMessage::default()
        };
        assert_eq!(
            adapter.dispatch(&threaded).verdict,
            DispatchVerdict::Admitted
        );
        let messages = transport.messages();
        let relates = &messages[1].1["m.relates_to"];
        assert_eq!(relates["rel_type"], "m.thread");
        assert_eq!(relates["event_id"], "$root");
        assert_eq!(relates["is_falling_back"], true);
    }

    #[test]
    fn outbound_media_cap_and_non_message_events() {
        let (adapter, transport) = adapter();
        let oversized = OutboundMessage {
            target: ROOM.to_string(),
            text: String::new(),
            profile: "default".to_string(),
            media: Some(OutboundMedia {
                filename: "big.bin".to_string(),
                mimetype: "application/octet-stream".to_string(),
                msgtype: "m.file".to_string(),
                data: vec![0u8; 2048],
                caption: None,
            }),
            ..OutboundMessage::default()
        };
        assert_eq!(
            adapter.dispatch(&oversized).verdict,
            DispatchVerdict::RefusedOversizedMedia
        );
        assert!(transport.uploads().is_empty());

        let small_media = OutboundMedia {
            data: vec![0u8; 512],
            ..oversized.media.clone().expect("media")
        };
        let small = OutboundMessage {
            media: Some(small_media),
            ..oversized
        };
        assert_eq!(adapter.dispatch(&small).verdict, DispatchVerdict::Admitted);
        assert_eq!(transport.uploads().len(), 1);

        let reaction = OutboundMessage {
            target: ROOM.to_string(),
            text: "✅".to_string(),
            profile: "default".to_string(),
            event_type: "m.reaction".to_string(),
            ..OutboundMessage::default()
        };
        assert_eq!(
            adapter.dispatch(&reaction).verdict,
            DispatchVerdict::Admitted
        );
        let events = transport.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, "m.reaction");
    }

    #[test]
    fn transport_failure_and_duplicate_event_are_closed() {
        let transport = Rc::new(FakeTransport::failing());
        let failing_adapter = MatrixAdapter::with_transport(config(), transport);
        let message = OutboundMessage {
            target: ROOM.to_string(),
            text: "hi".to_string(),
            profile: "default".to_string(),
            ..OutboundMessage::default()
        };
        assert_eq!(
            failing_adapter.dispatch(&message).verdict,
            DispatchVerdict::SendFailed
        );

        let (healthy, _) = adapter();
        let event = text_event("@hermes:example.test hi", ALICE);
        assert!(matches!(
            healthy.handle_event(&event),
            IngressVerdict::Admit(_)
        ));
        assert_eq!(
            healthy.handle_event(&event),
            IngressVerdict::Refused(MatrixRefusal::DuplicateEvent)
        );
    }

    #[test]
    fn refusals_never_echo_raw_bodies_or_secrets() {
        let (adapter, _) = adapter();
        let secret = "s3cr3t-token-value";
        // `m.mentions` names another bot, never this one: MSC3952 mentions are authoritative,
        // so the bot is not mentioned and `require_mention` refuses. The refusal must not echo
        // the raw body, which carries the secret.
        let mut event = text_event(&format!("@otherbot:example.test {secret}"), ALICE);
        event["content"]["m.mentions"] = json!({"user_ids": ["@otherbot:example.test"]});
        let verdict = adapter.handle_event(&event);
        let text = format!("{verdict:?} ");
        match verdict {
            IngressVerdict::Refused(refusal) => {
                assert!(!refusal.to_string().contains(secret));
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(!text.contains(secret));
    }
}
