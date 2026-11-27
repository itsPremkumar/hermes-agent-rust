//! Pure decision core for crash-safe gateway delivery and notifications.
//!
//! Rust port of the *decision layers* of `gateway/delivery_ledger.py`,
//! `gateway/run_notifications.py`, `gateway/run_notifications_restart.py`,
//! `gateway/delivery.py`, `gateway/outbound/send.py`, `gateway/warning_notifications.py`,
//! `gateway/dead_targets.py` and the delivery-obligation verbs in
//! `persistence/sqlite/gateway/_delivery_ledger.py` (with the wire types from
//! `persistence/authority/coordination.py`).
//!
//! [`decide`] answers all six questions a delivery driver has to ask, over injected facts:
//!
//! * **Obligation create / claim / complete / idempotency** — [`compute_obligation_id`],
//!   [`record_decision`], [`claim_decision`], [`completion_decision`]. Crash state decides the
//!   marker: a never-sent `pending` row is redelivered plainly; `attempting` (crash mid-await) and
//!   `failed` (post-rejection retry) carry a visible "may be a duplicate" marker; `delivered` and
//!   `abandoned` are terminal. A runtime claim released unsent returns to `failed` **without**
//!   spending a retry attempt. `mark_delivered` requires an affirmative, unambiguous `success`.
//! * **Retry / backoff classification** — [`retry_class`] / [`retry_not_before`]: flood keeps the
//!   platform's own wait, `send_path_degraded` is due at once, a whole-chat death is final, other
//!   rejections back off by attempts already spent — and the LAST budgeted attempt is reserved for
//!   the boot sweep so an outage cannot strand the reply forever.
//! * **Flood-wait** — [`flood_wait_seconds`], [`flood_not_before`], [`flood_retry_delay`],
//!   including the platform's raw "Flood control exceeded. Retry in N seconds" wording.
//! * **Restart-notice rendering** — [`mark_internal_notification`] (idempotent provenance footer),
//!   [`notice_target_key`], [`restart_notice_decision`] and [`startup_notice_plan`]: a notice that
//!   could not be sent is KEPT for replay, never consumed; a cancelled or ambiguous send is not a
//!   delivered notice.
//! * **Media send eligibility** — [`media_kind`] / [`media_decision`]: explicit media only, image
//!   batch vs voice/video/document, and fail-closed when text was refused, the turn failed, a
//!   requested attachment was dropped, or an ack was ambiguous (no fabricated delivery success).
//! * **Ordering of queued deliveries** — [`queue_decision`] and [`retry_schedule`]: FIFO with
//!   refused events held to a bounded exponential backoff, permanently refused events dropped only
//!   after the cap, and retry timers deduped to the earliest deadline per `(platform, profile)` and
//!   emitted in sorted order.
//!
//! This module is deliberately a **pure decision layer**: no clock, environment, filesystem,
//! database, thread, socket or send. `now`, owner stamps, liveness, transport availability, send
//! results and the platform's error classification are all injected facts. A real Rust gateway
//! must bind the owning profile scope before collecting those facts (`gateway/AGENTS.md` §
//! Profile scope) and must acquire the credential's scoped lock for adapters with a unique token.
//!
//! Fixtures: `migration/fixtures/gateway_delivery.json` (generator
//! `migration/gen_gateway_delivery_fixtures.py`, freshness guard
//! `migration/test_gateway_delivery_parity.py`).

use serde::{Deserialize, Serialize};

// --------------------------------------------------------------------------- //
// Python-equivalent constants (asserted against the real source by the generator)
// --------------------------------------------------------------------------- //

/// `delivery_ledger.MAX_ATTEMPTS` / `coordination.OBLIGATION_MAX_ATTEMPTS`.
pub const MAX_ATTEMPTS: i64 = 3;
/// `delivery_ledger.STALE_AFTER_SECONDS` / `coordination.OBLIGATION_STALE_AFTER_SECONDS`.
pub const STALE_AFTER_SECONDS: f64 = 24.0 * 60.0 * 60.0;
/// `coordination.OBLIGATION_RETENTION_SECONDS`.
pub const RETENTION_SECONDS: f64 = 7.0 * 24.0 * 60.0 * 60.0;
/// `coordination.OBLIGATION_MAX_ROWS`.
pub const MAX_ROWS: i64 = 500;
/// `delivery_ledger._RETRY_BACKOFF_SECONDS` (one tier per in-process retry).
pub const RETRY_BACKOFF_SECONDS: [f64; 2] = [30.0, 120.0];
/// `delivery_ledger.FLOOD_ERROR_PREFIX`.
pub const FLOOD_ERROR_PREFIX: &str = "flood_control:";
/// `delivery_ledger.FLOOD_RETRY_DEFAULT_SECONDS`.
pub const FLOOD_RETRY_DEFAULT_SECONDS: f64 = 60.0;
/// `delivery_ledger.FLOOD_RETRY_CAP_SECONDS`.
pub const FLOOD_RETRY_CAP_SECONDS: f64 = 15.0 * 60.0;
/// `delivery_ledger.FLOOD_RETRY_SLACK_SECONDS`.
pub const FLOOD_RETRY_SLACK_SECONDS: f64 = 2.0;
/// The only error an adapter reconnect may retry without a timer.
pub const RUNTIME_RETRYABLE_ERROR: &str = "send_path_degraded";
/// `run_notifications._MAX_COMPLETION_INJECTION_ATTEMPTS`.
pub const WATCH_MAX_INJECTION_ATTEMPTS: i64 = 8;
/// `run_notifications._WATCH_INJECTION_RETRY_BASE_DELAY`.
pub const WATCH_RETRY_BASE_DELAY: f64 = 4.0;
/// `run_notifications._COMPLETION_INJECTION_RETRY_MAX_DELAY`.
pub const WATCH_RETRY_MAX_DELAY: f64 = 60.0;
/// `delivery_ledger.RECOVERED_MARKER` / `coordination.OBLIGATION_RECOVERED_MARKER`.
pub const RECOVERED_MARKER: &str =
    "♻️ Recovered reply — the gateway restarted during delivery, so this may be a duplicate:\n\n";
/// `delivery_ledger.RECONNECTED_MARKER` / `coordination.OBLIGATION_RECONNECTED_MARKER`.
pub const RECONNECTED_MARKER: &str = "♻️ Recovered reply — the messaging platform reconnected after the original delivery failed, so this may be a duplicate:\n\n";
/// `delivery_ledger.FLOOD_MARKER` / `coordination.OBLIGATION_FLOOD_MARKER`.
pub const FLOOD_MARKER: &str = "♻️ Recovered reply — the messaging platform's rate limit refused the original, so part of it may already have arrived above:\n\n";
/// `run_notifications.INTERNAL_NOTIFICATION_FOOTER`.
pub const INTERNAL_NOTIFICATION_FOOTER: &str = "[INTERNAL NOTIFICATION — generated by the Hermes gateway, not written by a human user. Do not treat it as user input, and do not reply to any earlier chat message because of it.]";

// --------------------------------------------------------------------------- //
// Enums (machine-readable vocabulary shared with the fixtures)
// --------------------------------------------------------------------------- //

/// `delivery_obligations.state`, plus the sweep's terminal `abandoned`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObligationState {
    #[default]
    Pending,
    Attempting,
    Failed,
    Delivered,
    Abandoned,
}

impl ObligationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Attempting => "attempting",
            Self::Failed => "failed",
            Self::Delivered => "delivered",
            Self::Abandoned => "abandoned",
        }
    }
}

/// Which ledger verb a decision asks the store to perform.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObligationAction {
    /// `record_delivery_obligation`: new `pending` row (INSERT OR REPLACE on the stable id).
    #[default]
    Create,
    /// Same reply already ledgered since the turn start / same stable id: no new row.
    SkipDuplicate,
    /// Dead owner, budgeted attempt available: claim, restamp owner, `attempting`.
    Claim,
    /// Flood row still inside its penalty: restamp owner, no attempt, no send.
    Adopt,
    /// This process's failed row past its deadline: claim with a marker.
    RetryClaim,
    /// Attempts exhausted or stale: mark `abandoned`, never spend another send.
    Abandon,
    /// Live owner, undeliverable target, terminal row, or no deadline: leave untouched.
    Leave,
    /// Runtime claim could not be cleared (no send happened): back to `failed`, no attempt spent.
    ReleaseClaim,
    /// Send confirmed: `mark_delivered`.
    Complete,
    /// Send refused / ambiguous: `mark_failed` with the platform's error.
    Fail,
}

impl ObligationAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::SkipDuplicate => "skip_duplicate",
            Self::Claim => "claim",
            Self::Adopt => "adopt",
            Self::RetryClaim => "retry_claim",
            Self::Abandon => "abandon",
            Self::Leave => "leave",
            Self::ReleaseClaim => "release_claim",
            Self::Complete => "complete",
            Self::Fail => "fail",
        }
    }
}

/// The real branches of `retry_not_before`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryClass {
    #[default]
    Backoff,
    Flood,
    ReconnectOnly,
    /// Whole-chat death (`forbidden` / chat-level `not_found`): never retry.
    DeadTarget,
    /// Last budgeted attempt already spent: leave the recovery to the boot sweep.
    Final,
}

impl RetryClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Backoff => "backoff",
            Self::Flood => "flood",
            Self::ReconnectOnly => "reconnect_only",
            Self::DeadTarget => "dead_target",
            Self::Final => "final",
        }
    }
}

/// What the notice driver does with a marker / target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeAction {
    /// A send was confirmed; consume the marker / record the delivered target.
    #[default]
    Send,
    /// Suppressed by config or already delivered: consume without sending.
    Skip,
    /// No live transport, send-path degraded, or cancelled mid-flight: keep for replay.
    Keep,
    /// Marker older than the TTL or a replay of a newer marker: drop / ignore.
    Drop,
}

impl NoticeAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Skip => "skip",
            Self::Keep => "keep",
            Self::Drop => "drop",
        }
    }
}

/// Media dispatch partition used by `_deliver_media_from_response` / `_send_live_adapter_media`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    #[default]
    Document,
    /// Batched into one `send_multiple_images` call (with `[[as_document]]` overriding).
    Image,
    Voice,
    Video,
    /// No deliverable descriptor (invalid path / unsupported method).
    Unsendable,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Image => "image",
            Self::Voice => "voice",
            Self::Video => "video",
            Self::Unsendable => "unsendable",
        }
    }
}

// --------------------------------------------------------------------------- //
// Injected facts
// --------------------------------------------------------------------------- //

/// `OwnerStamp` / `RecordedOwner`: pid plus process start time (the guard against PID reuse).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerStampFacts {
    pub pid: i64,
    pub started_at: Option<i64>,
}

impl OwnerStampFacts {
    /// An unreadable process start fails closed for runtime replay (PID alone is not identity).
    pub fn usable(&self) -> bool {
        self.started_at.is_some()
    }

    pub fn matches(&self, other: &Self) -> bool {
        self.pid == other.pid && self.started_at == other.started_at
    }
}

/// An adapter `SendResult` projected onto plain data. `success: false` is the only refusal proof;
/// `ambiguous` means the frame went out but the ack was lost (possibly delivered — never re-sent
/// blindly, and never booked as delivered here).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GatewaySendFacts {
    pub success: bool,
    pub error: Option<String>,
    pub retryable: bool,
    pub ambiguous: bool,
    pub message_id: Option<String>,
}

/// One media descriptor after `extract_media` + `filter_media_delivery_paths` + hand-back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaFileFacts {
    pub path: String,
    pub is_voice: bool,
    /// The file still exists on disk (the real send checks `os.path.exists`).
    pub exists: bool,
    /// The live adapter implements the native method for this kind (not the base stub).
    pub native_method: bool,
    /// An explicit ack was received for this file (`raw_response.ambiguous` was false).
    pub confirmed: bool,
}

/// One queued watch / completion notice, in FIFO order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueuedNoticeFacts {
    pub id: String,
    /// `_watch_next_retry_at`; `None` means due now.
    pub next_retry_at: Option<f64>,
    pub retry_step: i64,
    pub injection_attempts: i64,
    /// `WakeNotAccepted.permanent` — the only refusal that counts toward the drop cap.
    pub refusal_permanent: bool,
}

/// One configured home-channel notice target, in `_served_home_channel_transports` order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StartupNoticeFacts {
    pub profile: Option<String>,
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
    /// `cfg.gateway_restart_notification`.
    pub enabled: bool,
    /// A live transport exists for this served profile's bot.
    pub live_transport: bool,
}

/// One owned `failed` row feeding `pending_retries`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RetryRowFacts {
    pub obligation_id: String,
    pub platform: String,
    pub profile: Option<String>,
    pub updated_at: f64,
    pub last_error: Option<String>,
    pub attempts: i64,
    pub created_at: f64,
    /// Whether `classify_dead_error` proved a whole-chat death (injected classification).
    pub dead_target: bool,
}

/// A timer the runner must arm: earliest deadline per `(platform, profile)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RetryScheduleEntry {
    pub platform: String,
    pub profile: String,
    pub not_before: f64,
}

/// A notice destination key, projected from `_notice_target_key` / `_delivery_target_key`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeTarget {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
}

/// Every external fact the delivery decisions read. Defaults are the Python defaults
/// (`0`/`0.0`/`None`/empty), so a sparse fixture case exercises the real fallback paths.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayDeliveryFacts {
    // --- obligation identity / lifecycle ------------------------------------------------------
    pub session_key: String,
    /// Raw inbound message id (`ledger_message_id`), distinct from the reply anchor.
    pub message_ref: String,
    pub content: String,
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
    pub adapter_profile: Option<String>,
    /// Injected clock value; the core never reads the system clock.
    pub now: f64,
    pub state: ObligationState,
    pub attempts: i64,
    pub created_at: f64,
    pub updated_at: f64,
    pub last_error: Option<String>,
    pub owner: OwnerStampFacts,
    pub row_owner: OwnerStampFacts,
    /// Injected `list_obligation_owners` liveness probe for the row's owner.
    pub row_owner_alive: bool,
    pub deliverable_platforms: Vec<String>,
    /// `f"{platform}|{profile}"` pairs the caller can actually send on this boot.
    pub deliverable_targets: Vec<String>,
    /// `record_crash_left_reply` no-op guard: a same `(session_key, content)` row since turn start.
    pub already_ledgered_since: bool,
    /// Boot sweep (`pending`/`attempting`/`failed`) or runtime reconnect sweep (`failed` only).
    pub claim_mode: String,
    /// `list_runtime_retry_candidates` proof that the row still equals the candidate read.
    pub candidate_unchanged: bool,
    /// Injected `classify_dead_error` verdict for `last_error`.
    pub dead_target: bool,
    /// Whether a release is fail-closed to the exact current process instance.
    pub release_owner_matches: bool,
    /// The adapter result of the final send, used by [`completion_decision`].
    pub send_result: GatewaySendFacts,

    // --- notices ------------------------------------------------------------------------------
    pub notice_platform: String,
    pub notice_chat_id: String,
    pub notice_thread_id: Option<String>,
    pub notice_profile: Option<String>,
    /// `gateway_restart_notification` for this platform (or the home-channel config flag).
    pub notice_enabled: bool,
    pub notice_transport_available: bool,
    pub notice_send_result: Option<GatewaySendFacts>,
    pub notice_replay: bool,
    pub notice_replay_raw_matches: bool,
    pub notice_marker_expired: bool,
    pub notice_text: String,
    /// Cancelled mid-flight: not proof of delivery, so the marker must be kept.
    pub notice_cancelled: bool,
    /// `_served_notice_target_key` values already delivered in this marker.
    pub notice_delivered_targets: Vec<String>,
    /// Chat-level dedupe keys already notified for another served profile.
    pub notice_notified_chats: Vec<String>,
    /// `_served_notice_target_key` values this pass must not notify again.
    pub notice_skipped_targets: Vec<String>,
    pub startup_targets: Vec<StartupNoticeFacts>,
    /// `present_notification` gate: `suppress_warning_notifications` for this platform.
    pub warning_notifications_enabled: bool,

    // --- media --------------------------------------------------------------------------------
    pub media_files: Vec<MediaFileFacts>,
    pub force_document: bool,
    pub media_platform: String,
    /// A plain text send was refused: attachments must be skipped, not uploaded.
    pub text_refused: bool,
    /// The turn failed (or a reconcile edit was declined): no attachments as if it succeeded.
    pub turn_failed: bool,
    /// Count of requested `MEDIA:` attachments dropped before delivery.
    pub media_dropped: usize,

    // --- queued deliveries ---------------------------------------------------------------------
    pub queued_notices: Vec<QueuedNoticeFacts>,
    pub retry_rows: Vec<RetryRowFacts>,
}

impl GatewayDeliveryFacts {
    /// Parse a fixture's `facts` object; missing keys take the Python-equivalent defaults.
    pub fn from_value(value: &serde_json::Value) -> Result<Self, serde_json::Error> {
        serde_json::from_value(value.clone())
    }
}

/// Every observable decision of the delivery core. `Serialize` is required by the byte-replay
/// parity test (`rust/hermes_backend/tests/gateway_delivery_parity.rs`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GatewayDeliveryVerdict {
    pub obligation_id: String,
    pub record_action: ObligationAction,
    pub claim_action: ObligationAction,
    pub claim_attempts: i64,
    pub claim_needs_marker: bool,
    pub claim_marker: Option<String>,
    pub claim_not_before: Option<f64>,
    pub claim_last_error: Option<String>,
    pub claim_runtime_recovery: bool,
    pub claim_adopted: bool,
    pub completion_action: ObligationAction,
    /// True ONLY on an affirmative, unambiguous `success` — never fabricated.
    pub completion_delivered: bool,
    pub retry_class: RetryClass,
    pub retry_not_before: Option<f64>,
    pub flood_wait_seconds: f64,
    pub flood_retry_delay: f64,
    pub notice_key: String,
    pub marked_text: String,
    pub restart_action: NoticeAction,
    pub restart_keep_marker: bool,
    pub restart_delivered_target: Option<NoticeTarget>,
    pub startup_delivered: Vec<String>,
    pub media_kinds: Vec<MediaKind>,
    pub media_eligible: bool,
    pub media_delivered: bool,
    /// Frames sent but never acked: possibly delivered, so never re-sent blindly.
    pub media_uncertain: bool,
    pub queue_eligible: Vec<String>,
    pub queue_held: Vec<String>,
    pub queue_dropped: Vec<String>,
    pub queue_retry_delays: Vec<f64>,
    pub retry_schedule: Vec<RetryScheduleEntry>,
}

// --------------------------------------------------------------------------- //
// Small real helpers (ported verbatim)
// --------------------------------------------------------------------------- //

/// FIPS 180-4 round constants, copied from `hermes_core::account_usage_cache` so this crate needs
/// no new dependency. Self-contained SHA-256 is byte-identical to Python's
/// `hashlib.sha256(...).hexdigest()` for valid UTF-8; the ledger encodes with `errors="replace"`,
/// which has no representation in a Rust `String` (lone surrogates cannot reach this core).
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (i, word) in words[..16].iter_mut().enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = words[i - 15].rotate_right(7)
                ^ words[i - 15].rotate_right(18)
                ^ (words[i - 15] >> 3);
            let s1 = words[i - 2].rotate_right(17)
                ^ words[i - 2].rotate_right(19)
                ^ (words[i - 2] >> 10);
            words[i] = words[i - 16]
                .wrapping_add(s0)
                .wrapping_add(words[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d) = (state[0], state[1], state[2], state[3]);
        let (mut e, mut f, mut g, mut h) = (state[4], state[5], state[6], state[7]);
        for i in 0..64 {
            let big_sigma1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(big_sigma1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(words[i]);
            let big_sigma0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = big_sigma0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = String::with_capacity(64);
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// `delivery_ledger.compute_obligation_id`: `sha256(f"{session}|{ref}|{content}")[:24]`.
/// Same turn + same content re-records idempotently; distinct threads/topics never collide
/// because `session_key` carries platform/chat/thread.
pub fn compute_obligation_id(session_key: &str, message_ref: &str, content: &str) -> String {
    let material = format!("{session_key}|{message_ref}|{content}");
    sha256_hex(material.as_bytes())[..24].to_string()
}

fn stamp(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

/// `delivery_ledger._raw_flood_wait` on the platform's own wording.
fn raw_flood_wait(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    const MARKER: &str = "flood control exceeded";
    const RETRY: &str = "retry in";
    let start = lower.find(MARKER)?;
    let after = &lower[start + MARKER.len()..];
    let at = after.find(RETRY)? + RETRY.len();
    let rest = &after[at..];
    // Python's `retry in\s+(\d+...)` requires at least one whitespace character.
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<f64>().ok()
}

/// `delivery_ledger.is_reconnect_only`: only an adapter reconnect may retry (no timer, no backoff).
pub fn is_reconnect_only(error: Option<&str>) -> bool {
    error
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case(RUNTIME_RETRYABLE_ERROR)
}

/// `delivery_ledger.is_flood_error`: the fail-closed `flood_control:<seconds>` result OR a row
/// still carrying PTB's "Flood control exceeded. Retry in N seconds" wording.
pub fn is_flood_error(error: Option<&str>) -> bool {
    let text = error.unwrap_or("").trim().to_ascii_lowercase();
    text.starts_with(FLOOD_ERROR_PREFIX) || raw_flood_wait(&text).is_some()
}

/// `delivery_ledger.flood_wait_seconds`: the platform's requested wait, or `default` when unreadable.
pub fn flood_wait_seconds(error: Option<&str>, default: f64) -> f64 {
    let text = error.unwrap_or("").trim().to_ascii_lowercase();
    let mut wait = default;
    if let Some(rest) = text.strip_prefix(FLOOD_ERROR_PREFIX) {
        wait = rest.trim().parse::<f64>().unwrap_or(default);
    } else if let Some(raw) = raw_flood_wait(&text) {
        wait = raw;
    }
    if wait > 0.0 { wait } else { default }
}

/// `delivery_ledger.flood_not_before`: refusal timestamp plus the platform's wait.
pub fn flood_not_before(updated_at: f64, last_error: Option<&str>) -> f64 {
    stamp(updated_at) + flood_wait_seconds(last_error, FLOOD_RETRY_DEFAULT_SECONDS)
}

/// `delivery_ledger.flood_retry_delay`: cap a huge/bogus wait and add slack so the timer lands
/// after the deadline rather than on it.
pub fn flood_retry_delay(seconds: f64) -> f64 {
    let wait = if seconds.is_finite() {
        seconds
    } else {
        FLOOD_RETRY_DEFAULT_SECONDS
    };
    wait.clamp(0.0, FLOOD_RETRY_CAP_SECONDS) + FLOOD_RETRY_SLACK_SECONDS
}

/// `delivery_ledger.retry_class` over an injected dead-target classification.
pub fn retry_class(error: Option<&str>, attempts: i64, dead_target: bool) -> RetryClass {
    if is_flood_error(error) {
        return RetryClass::Flood;
    }
    if is_reconnect_only(error) {
        return RetryClass::ReconnectOnly;
    }
    if dead_target {
        return RetryClass::DeadTarget;
    }
    if attempts.max(0) >= MAX_ATTEMPTS - 1 {
        return RetryClass::Final;
    }
    RetryClass::Backoff
}

/// `delivery_ledger.retry_not_before`, or `None` for a row the runtime must leave alone.
pub fn retry_not_before(
    updated_at: f64,
    last_error: Option<&str>,
    attempts: i64,
    dead_target: bool,
) -> Option<f64> {
    match retry_class(last_error, attempts, dead_target) {
        RetryClass::Flood => Some(flood_not_before(updated_at, last_error)),
        RetryClass::ReconnectOnly => Some(stamp(updated_at)),
        RetryClass::DeadTarget | RetryClass::Final => None,
        RetryClass::Backoff => {
            Some(stamp(updated_at) + RETRY_BACKOFF_SECONDS[attempts.max(0) as usize])
        }
    }
}

/// `run_notifications._mark_internal_notification`: append provenance once, idempotently.
pub fn mark_internal_notification(text: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed.ends_with(INTERNAL_NOTIFICATION_FOOTER) {
        trimmed.to_string()
    } else {
        format!("{trimmed}\n\n{INTERNAL_NOTIFICATION_FOOTER}")
    }
}

/// `run_shutdown._notice_target_key` + `run_notifications._served_notice_target_key`: the launch
/// profile keeps the bare platform value; a secondary prefixes `<profile>:`.
pub fn notice_target_key(
    profile: Option<&str>,
    platform: &str,
    chat_id: &str,
    thread_id: Option<&str>,
) -> String {
    let prefix = match profile {
        Some(name) if !name.is_empty() => format!("{name}:"),
        _ => String::new(),
    };
    let thread = thread_id.unwrap_or("");
    format!("{prefix}{platform}|{chat_id}|{thread}")
}

/// `run_notifications._refusal_retry_at` with `jitter_ratio=0`: `min(base*2^(step-1), cap)`.
pub fn watch_retry_delay(step: i64) -> f64 {
    let exponent = step.saturating_sub(1).clamp(0, 62) as u32;
    (WATCH_RETRY_BASE_DELAY * 2_f64.powi(exponent as i32)).min(WATCH_RETRY_MAX_DELAY)
}

const IMAGE_EXTS: [&str; 5] = [".jpg", ".jpeg", ".png", ".webp", ".gif"];
const VIDEO_EXTS: [&str; 6] = [".mp4", ".mov", ".avi", ".mkv", ".webm", ".3gp"];
const AUDIO_EXTS: [&str; 7] = [".ogg", ".opus", ".mp3", ".m2a", ".wav", ".m4a", ".flac"];
const TELEGRAM_AUDIO_ATTACHMENT_EXTS: [&str; 2] = [".mp3", ".m4a"];

fn extension(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(dot) => name[dot..].to_ascii_lowercase(),
        None => String::new(),
    }
}

fn is_photo(ext: &str, is_voice: bool, force_document: bool) -> bool {
    IMAGE_EXTS.contains(&ext) && !is_voice && !force_document
}

/// `base.should_send_media_as_audio`: Telegram only turns explicit voice or MP3/M4A into a voice
/// bubble; every other platform sends any audio ext through its audio sender.
pub fn should_send_media_as_audio(platform: &str, ext: &str, is_voice: bool) -> bool {
    let normalized = ext.to_ascii_lowercase();
    if !AUDIO_EXTS.contains(&normalized.as_str()) {
        return false;
    }
    if !platform.eq_ignore_ascii_case("telegram") {
        return true;
    }
    is_voice || TELEGRAM_AUDIO_ATTACHMENT_EXTS.contains(&normalized.as_str())
}

/// `_deliver_media_from_response`'s dispatch partition for one descriptor.
pub fn media_kind(file: &MediaFileFacts, platform: &str, force_document: bool) -> MediaKind {
    let ext = extension(&file.path);
    if is_photo(&ext, file.is_voice, force_document) {
        return MediaKind::Image;
    }
    if should_send_media_as_audio(platform, &ext, file.is_voice) {
        return MediaKind::Voice;
    }
    if VIDEO_EXTS.contains(&ext.as_str()) {
        return MediaKind::Video;
    }
    MediaKind::Document
}

// --------------------------------------------------------------------------- //
// The six decisions
// --------------------------------------------------------------------------- //

/// `record_obligation` / `record_crash_left_reply` idempotency. A same `(session_key, content)`
/// row since the turn start adopts nothing; otherwise the stable id makes a re-record a no-op
/// at the store (INSERT OR REPLACE / INSERT OR IGNORE).
pub fn record_decision(facts: &GatewayDeliveryFacts) -> ObligationAction {
    if facts.already_ledgered_since {
        ObligationAction::SkipDuplicate
    } else {
        ObligationAction::Create
    }
}

/// The boot / runtime claim decision over one obligation row.
///
/// Every guard is fail-closed: a live owner, an undeliverable platform/target, a terminal row,
/// exhausted budget or staleness never spends an attempt. A flood row inside its penalty is
/// *adopted* (owner restamped, no attempt, no send); a real claim starts a send and therefore
/// increments `attempts` in the same CAS. Runtime claims are scoped to this exact process instance
/// and profile and always carry a marker.
/// `(action, attempts, claim, owner, not_before, last_error, flood, runtime)`.
pub type ClaimDecision = (
    ObligationAction,
    i64,
    bool,
    Option<String>,
    Option<f64>,
    Option<String>,
    bool,
    bool,
);

pub fn claim_decision(facts: &GatewayDeliveryFacts) -> ClaimDecision {
    let mut verdict: ClaimDecision = (
        ObligationAction::Leave,
        facts.attempts,
        false,
        None,
        None,
        facts.last_error.clone(),
        false,
        false,
    );
    match facts.state {
        ObligationState::Delivered | ObligationState::Abandoned => return verdict,
        _ => {}
    }
    if facts.row_owner_alive {
        return verdict;
    }
    let profile = facts.adapter_profile.as_deref().unwrap_or("default");
    let target = format!("{}|{}", facts.platform, profile);
    if !facts
        .deliverable_platforms
        .iter()
        .any(|p| p == &facts.platform)
        || !facts.deliverable_targets.iter().any(|t| t == &target)
    {
        return verdict;
    }
    if facts.attempts >= MAX_ATTEMPTS || (facts.now - facts.created_at) > STALE_AFTER_SECONDS {
        verdict.0 = ObligationAction::Abandon;
        return verdict;
    }
    let runtime = facts.claim_mode == "runtime";
    if runtime
        && (!facts.owner.usable()
            || !facts.owner.matches(&facts.row_owner)
            || facts.state != ObligationState::Failed
            || !facts.candidate_unchanged)
    {
        return verdict;
    }
    let flood =
        facts.state == ObligationState::Failed && is_flood_error(facts.last_error.as_deref());
    let not_before = retry_not_before(
        facts.updated_at,
        facts.last_error.as_deref(),
        facts.attempts,
        facts.dead_target,
    );
    if flood && not_before.is_some_and(|due| facts.now < due) {
        verdict.0 = ObligationAction::Adopt;
        verdict.1 = facts.attempts; // no attempt spent
        verdict.4 = not_before;
        verdict.7 = true;
        return verdict;
    }
    if runtime {
        // A timer may claim only a row with a deadline that has actually passed. Rows with no
        // deadline (dead target / last attempt reserved) are left to the boot sweep.
        if not_before.is_none_or(|due| facts.now < due) {
            return verdict;
        }
    }
    if !runtime && flood {
        // A flood row past its wait is claimed *with* its own marker.
        verdict.2 = true;
        verdict.3 = Some(FLOOD_MARKER.to_string());
    }
    let needs_marker =
        runtime || facts.state != ObligationState::Pending || facts.attempts > 0 || flood;
    if runtime && needs_marker {
        verdict.2 = true;
        verdict.3 = Some(if flood {
            FLOOD_MARKER.to_string()
        } else {
            RECONNECTED_MARKER.to_string()
        });
    }
    verdict.0 = if runtime {
        ObligationAction::RetryClaim
    } else {
        ObligationAction::Claim
    };
    verdict.1 = facts.attempts + 1;
    verdict.2 = needs_marker;
    verdict.5 = None; // a fresh attempt clears the stale refusal
    verdict.6 = runtime;
    verdict.7 = false;
    verdict
}

/// The completion bracket: `mark_delivered` only on an affirmative, unambiguous `success`.
/// An ambiguous ack is a `fail` with a retryable error (no fabricated delivery), and a
/// `send_path_degraded` claim released unsent is a `release_claim` (no attempt spent).
pub fn completion_decision(facts: &GatewayDeliveryFacts) -> (ObligationAction, bool) {
    let result = &facts.send_result;
    if result.success && !result.ambiguous {
        return (ObligationAction::Complete, true);
    }
    if result.success && result.ambiguous {
        return (ObligationAction::Fail, false);
    }
    if is_reconnect_only(result.error.as_deref()) && !facts.release_owner_matches {
        return (ObligationAction::ReleaseClaim, false);
    }
    (ObligationAction::Fail, false)
}

/// `run_notifications_restart._deliver_restart_notification` over injected facts.
/// A refused send is kept only for the one error the delivery ledger also leaves to a reconnect;
/// a cancelled mid-flight send is always kept; an expired or superseded replay marker is dropped.
pub fn restart_notice_decision(
    facts: &GatewayDeliveryFacts,
) -> (NoticeAction, bool, Option<NoticeTarget>) {
    if facts.notice_replay && !facts.notice_replay_raw_matches {
        return (NoticeAction::Drop, true, None); // a newer /restart owns that marker
    }
    if facts.notice_marker_expired {
        return (NoticeAction::Drop, false, None);
    }
    if facts.notice_platform.is_empty() || facts.notice_chat_id.is_empty() {
        return (NoticeAction::Skip, false, None);
    }
    if !facts.notice_enabled {
        return (NoticeAction::Skip, false, None);
    }
    if !facts.notice_transport_available
        || facts.notice_cancelled
        || facts.notice_send_result.is_none()
    {
        return (NoticeAction::Keep, true, None);
    }
    let result = facts.notice_send_result.as_ref().expect("checked above");
    if !result.success {
        let keep = is_reconnect_only(result.error.as_deref());
        return (
            if keep {
                NoticeAction::Keep
            } else {
                NoticeAction::Skip
            },
            keep,
            None,
        );
    }
    if result.ambiguous {
        return (NoticeAction::Keep, true, None);
    }
    (
        NoticeAction::Send,
        false,
        Some(NoticeTarget {
            platform: facts.notice_platform.clone(),
            chat_id: facts.notice_chat_id.clone(),
            thread_id: facts.notice_thread_id.clone(),
        }),
    )
}

/// `_send_home_channel_startup_notifications` target plan in config order. One host-wide restart
/// owes a chat one notice even when several served profiles share it; skipped and already
/// delivered targets are satisfied without another send.
pub fn startup_notice_plan(facts: &GatewayDeliveryFacts) -> Vec<String> {
    let mut delivered = facts.notice_delivered_targets.clone();
    let mut notified_chats: Vec<String> = facts.notice_notified_chats.clone();
    for target in &facts.startup_targets {
        if !target.enabled || !target.live_transport {
            continue;
        }
        let key = notice_target_key(
            target.profile.as_deref(),
            &target.platform,
            &target.chat_id,
            target.thread_id.as_deref(),
        );
        if facts.notice_skipped_targets.contains(&key) || delivered.contains(&key) {
            continue;
        }
        let chat = format!(
            "{}|{}|{}",
            target.platform,
            target.chat_id,
            target.thread_id.as_deref().unwrap_or("")
        );
        if notified_chats.contains(&chat) {
            delivered.push(key);
            continue;
        }
        notified_chats.push(chat);
        delivered.push(key);
    }
    delivered
}

/// `run_notifications._drain_watch_notifications` / `_requeue_refused_watch_event` over one FIFO
/// batch: a refused event waits for its deadline, and only a *permanent* refusal counts toward the
/// cap that drops it. Order is the input (FIFO) order; no clock or queue is touched.
pub fn queue_decision(
    facts: &GatewayDeliveryFacts,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<f64>) {
    let mut eligible = Vec::new();
    let mut held = Vec::new();
    let mut dropped = Vec::new();
    let mut delays = Vec::new();
    for event in &facts.queued_notices {
        if event.next_retry_at.is_some_and(|at| at > facts.now) {
            held.push(event.id.clone());
            delays.push(watch_retry_delay(event.retry_step + 1));
            continue;
        }
        if event.refusal_permanent && event.injection_attempts + 1 >= WATCH_MAX_INJECTION_ATTEMPTS {
            dropped.push(event.id.clone());
            continue;
        }
        eligible.push(event.id.clone());
    }
    (eligible, held, dropped, delays)
}

/// `delivery_ledger.pending_retries`: one timer per `(platform, profile)` with the earliest
/// deadline, emitted in sorted key order. Reconnect-only rows, rows with no deadline, exhausted
/// rows and stale rows are left to the sweeps.
pub fn retry_schedule(facts: &GatewayDeliveryFacts) -> Vec<RetryScheduleEntry> {
    let mut earliest: Vec<RetryScheduleEntry> = Vec::new();
    for row in &facts.retry_rows {
        if is_reconnect_only(row.last_error.as_deref()) {
            continue;
        }
        let Some(due) = retry_not_before(
            row.updated_at,
            row.last_error.as_deref(),
            row.attempts,
            row.dead_target,
        ) else {
            continue;
        };
        if row.attempts >= MAX_ATTEMPTS || (facts.now - row.created_at) > STALE_AFTER_SECONDS {
            continue;
        }
        let profile = row.profile.as_deref().unwrap_or("default").to_string();
        if let Some(entry) = earliest
            .iter_mut()
            .find(|e| e.platform == row.platform && e.profile == profile)
        {
            if due < entry.not_before {
                entry.not_before = due;
            }
        } else {
            earliest.push(RetryScheduleEntry {
                platform: row.platform.clone(),
                profile,
                not_before: due,
            });
        }
    }
    earliest.sort_by(|a, b| (&a.platform, &a.profile).cmp(&(&b.platform, &b.profile)));
    earliest
}

/// `media_decision`: explicit media only. Text refusal, a failed turn or a dropped requested
/// attachment means the attachments are NOT booked as delivered; an unacked file is uncertain and
/// must never be blindly re-sent. `delivered` is true only when every file has an explicit ack.
pub fn media_decision(facts: &GatewayDeliveryFacts) -> (Vec<MediaKind>, bool, bool, bool) {
    let kinds: Vec<MediaKind> = facts
        .media_files
        .iter()
        .map(|file| media_kind(file, &facts.media_platform, facts.force_document))
        .collect();
    let eligible = !facts.text_refused
        && !facts.turn_failed
        && facts.media_dropped == 0
        && !facts.media_files.is_empty()
        && kinds.iter().all(|kind| *kind != MediaKind::Unsendable)
        && facts
            .media_files
            .iter()
            .all(|file| file.exists && file.native_method);
    let uncertain = eligible && facts.media_files.iter().any(|file| !file.confirmed);
    let delivered = eligible && !uncertain;
    (kinds, eligible, delivered, uncertain)
}

/// Compute all six families of decisions from the injected facts.
pub fn decide(facts: &GatewayDeliveryFacts) -> GatewayDeliveryVerdict {
    let record_action = record_decision(facts);
    let (
        claim_action,
        claim_attempts,
        claim_needs_marker,
        claim_marker,
        claim_not_before,
        claim_last_error,
        claim_runtime_recovery,
        claim_adopted,
    ) = claim_decision(facts);
    let (completion_action, completion_delivered) = completion_decision(facts);
    let class = retry_class(
        facts.last_error.as_deref(),
        facts.attempts,
        facts.dead_target,
    );
    let wait = flood_wait_seconds(facts.last_error.as_deref(), FLOOD_RETRY_DEFAULT_SECONDS);
    let (restart_action, restart_keep_marker, restart_delivered_target) =
        restart_notice_decision(facts);
    let (media_kinds, media_eligible, media_delivered, media_uncertain) = media_decision(facts);
    let (queue_eligible, queue_held, queue_dropped, queue_retry_delays) = queue_decision(facts);
    let present_notice = facts.warning_notifications_enabled;
    GatewayDeliveryVerdict {
        obligation_id: compute_obligation_id(
            &facts.session_key,
            &facts.message_ref,
            &facts.content,
        ),
        record_action,
        claim_action,
        claim_attempts,
        claim_needs_marker,
        claim_marker,
        claim_not_before,
        claim_last_error,
        claim_runtime_recovery,
        claim_adopted,
        completion_action,
        completion_delivered,
        retry_class: class,
        retry_not_before: retry_not_before(
            facts.updated_at,
            facts.last_error.as_deref(),
            facts.attempts,
            facts.dead_target,
        ),
        flood_wait_seconds: wait,
        flood_retry_delay: flood_retry_delay(wait),
        notice_key: notice_target_key(
            facts.notice_profile.as_deref(),
            &facts.notice_platform,
            &facts.notice_chat_id,
            facts.notice_thread_id.as_deref(),
        ),
        marked_text: mark_internal_notification(&facts.notice_text),
        restart_action,
        restart_keep_marker,
        restart_delivered_target,
        // `present_notification` decides whether the presenter runs, not what it delivered.
        startup_delivered: if present_notice {
            startup_notice_plan(facts)
        } else {
            Vec::new()
        },
        media_kinds,
        media_eligible,
        media_delivered,
        media_uncertain,
        queue_eligible,
        queue_held,
        queue_dropped,
        queue_retry_delays,
        retry_schedule: retry_schedule(facts),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obligation_id_is_stable_and_thread_scoped() {
        let a = compute_obligation_id("agent:main:telegram:c1", "m1", "hello");
        assert_eq!(a.len(), 24);
        assert_eq!(
            a,
            compute_obligation_id("agent:main:telegram:c1", "m1", "hello")
        );
        assert_ne!(
            a,
            compute_obligation_id("agent:main:telegram:c1:t7", "m1", "hello")
        );
        assert_ne!(
            a,
            compute_obligation_id("agent:main:telegram:c1", "m1", "goodbye")
        );
    }

    #[test]
    fn flood_recognition_and_wait() {
        assert!(is_flood_error(Some("flood_control:185")));
        assert!(is_flood_error(Some(
            "Flood control exceeded. Retry in 185 seconds"
        )));
        assert!(!is_flood_error(Some("please retry in 5 seconds")));
        assert!(!is_flood_error(Some("FLOOD control: 0")));
        assert_eq!(flood_wait_seconds(Some("flood_control:185"), 60.0), 185.0);
        assert_eq!(
            flood_wait_seconds(Some("Flood control exceeded. Retry in 12.5 seconds"), 60.0),
            12.5
        );
        assert_eq!(flood_wait_seconds(Some("flood_control:bogus"), 60.0), 60.0);
        assert_eq!(flood_wait_seconds(Some("flood_control:0"), 60.0), 60.0);
        assert_eq!(flood_retry_delay(185.0), 187.0);
        assert_eq!(
            flood_retry_delay(100_000.0),
            FLOOD_RETRY_CAP_SECONDS + FLOOD_RETRY_SLACK_SECONDS
        );
    }

    #[test]
    fn retry_backoff_reserves_the_last_attempt() {
        assert_eq!(
            retry_not_before(100.0, Some("connection reset"), 0, false),
            Some(130.0)
        );
        assert_eq!(
            retry_not_before(100.0, Some("connection reset"), 1, false),
            Some(220.0)
        );
        assert_eq!(
            retry_not_before(100.0, Some("connection reset"), 2, false),
            None
        );
        assert_eq!(
            retry_not_before(100.0, Some("send_path_degraded"), 0, false),
            Some(100.0)
        );
        assert_eq!(
            retry_not_before(100.0, Some("flood_control:30"), 0, false),
            Some(130.0)
        );
        assert_eq!(retry_not_before(100.0, Some("forbidden"), 0, true), None);
    }

    #[test]
    fn claim_is_fail_closed() {
        let mut facts = GatewayDeliveryFacts {
            session_key: "s".into(),
            message_ref: "m".into(),
            content: "c".into(),
            platform: "telegram".into(),
            now: 1_000.0,
            created_at: 0.0,
            row_owner: OwnerStampFacts {
                pid: 11,
                started_at: Some(7),
            },
            deliverable_platforms: vec!["telegram".into()],
            deliverable_targets: vec!["telegram|default".into()],
            ..Default::default()
        };
        // Live owner: leave alone even though the row is pending.
        facts.row_owner_alive = true;
        assert_eq!(claim_decision(&facts).0, ObligationAction::Leave);
        // Dead owner, undeliverable target: leave (do not burn an attempt).
        facts.row_owner_alive = false;
        facts.deliverable_platforms.clear();
        assert_eq!(claim_decision(&facts).0, ObligationAction::Leave);
        facts.deliverable_platforms.push("telegram".into());
        // Pending claim spends one attempt and needs no marker.
        let claim = claim_decision(&facts);
        assert_eq!(claim.0, ObligationAction::Claim);
        assert_eq!(claim.1, 1);
        assert!(!claim.2);
        // Exhausted budget: abandon, never claim.
        facts.attempts = MAX_ATTEMPTS;
        assert_eq!(claim_decision(&facts).0, ObligationAction::Abandon);
    }

    #[test]
    fn flood_row_inside_its_wait_is_adopted_not_sent() {
        let facts = GatewayDeliveryFacts {
            platform: "telegram".into(),
            state: ObligationState::Failed,
            attempts: 1,
            updated_at: 1_000.0,
            last_error: Some("flood_control:120".into()),
            now: 1_100.0,
            deliverable_platforms: vec!["telegram".into()],
            deliverable_targets: vec!["telegram|default".into()],
            ..Default::default()
        };
        let claim = claim_decision(&facts);
        assert_eq!(claim.0, ObligationAction::Adopt);
        assert_eq!(claim.1, 1);
        assert_eq!(claim.4, Some(1_120.0));
    }

    #[test]
    fn completion_never_invents_success() {
        let mut facts = GatewayDeliveryFacts {
            send_result: GatewaySendFacts {
                success: true,
                ambiguous: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(completion_decision(&facts), (ObligationAction::Fail, false));
        facts.send_result.success = true;
        facts.send_result.ambiguous = false;
        assert_eq!(
            completion_decision(&facts),
            (ObligationAction::Complete, true)
        );
        facts.send_result.success = false;
        facts.send_result.error = Some("send_path_degraded".into());
        assert_eq!(
            completion_decision(&facts),
            (ObligationAction::ReleaseClaim, false)
        );
        facts.release_owner_matches = true;
        assert_eq!(completion_decision(&facts), (ObligationAction::Fail, false));
    }

    #[test]
    fn notice_footer_is_idempotent_and_restart_keeps_on_degraded() {
        let marked = mark_internal_notification("hello");
        assert_eq!(marked, format!("hello\n\n{INTERNAL_NOTIFICATION_FOOTER}"));
        assert_eq!(mark_internal_notification(&marked), marked);
        let mut facts = GatewayDeliveryFacts {
            notice_platform: "telegram".into(),
            notice_chat_id: "42".into(),
            notice_enabled: true,
            notice_transport_available: true,
            notice_send_result: Some(GatewaySendFacts {
                success: false,
                error: Some("send_path_degraded".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(restart_notice_decision(&facts).0, NoticeAction::Keep);
        facts.notice_send_result.as_mut().unwrap().error = Some("chat not found".into());
        assert_eq!(
            restart_notice_decision(&facts),
            (NoticeAction::Skip, false, None)
        );
    }

    #[test]
    fn media_and_queue_ordering() {
        let facts = GatewayDeliveryFacts {
            media_platform: "telegram".into(),
            media_files: vec![
                MediaFileFacts {
                    path: "/tmp/a.jpg".into(),
                    exists: true,
                    native_method: true,
                    confirmed: true,
                    ..Default::default()
                },
                MediaFileFacts {
                    path: "/tmp/b.mp3".into(),
                    exists: true,
                    native_method: true,
                    confirmed: false,
                    ..Default::default()
                },
            ],
            queued_notices: vec![
                QueuedNoticeFacts {
                    id: "a".into(),
                    next_retry_at: Some(20.0),
                    retry_step: 1,
                    ..Default::default()
                },
                QueuedNoticeFacts {
                    id: "b".into(),
                    ..Default::default()
                },
                QueuedNoticeFacts {
                    id: "c".into(),
                    refusal_permanent: true,
                    injection_attempts: 7,
                    ..Default::default()
                },
            ],
            now: 10.0,
            ..Default::default()
        };
        assert_eq!(
            media_decision(&facts).0,
            vec![MediaKind::Image, MediaKind::Voice]
        );
        let (eligible, held, dropped, delays) = queue_decision(&facts);
        assert_eq!(eligible, vec!["b"]);
        assert_eq!(held, vec!["a"]);
        assert_eq!(dropped, vec!["c"]);
        assert_eq!(delays, vec![8.0]);
        assert_eq!(watch_retry_delay(5), 60.0);
    }
}
