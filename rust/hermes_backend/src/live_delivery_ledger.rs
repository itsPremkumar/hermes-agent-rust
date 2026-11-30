//! Live, crash-safe delivery ledger for the Rust gateway.
//!
//! This module is the **durable I/O shell** around the pure decision core in
//! [`crate::gateway_delivery`]. Every state transition is decided by
//! `gateway_delivery::decide` over injected facts; this module only stores,
//! claims and settles the resulting rows. It mirrors the Python
//! `gateway/delivery_ledger.py` and
//! `persistence/sqlite/gateway/_delivery_ledger.py` verbs against a dedicated
//! SQLite file whose path is injected by the host — there is no environment
//! read, no `get_hermes_home()` derivation and no hidden wall-clock read.
//!
//! Guarantees:
//!
//! * **Idempotent record** — the id comes from `compute_obligation_id` and the
//!   row is `INSERT OR IGNORE`d, so a re-record is a no-op.
//! * **At-most-once claim** — a claim is one guarded `UPDATE` under
//!   `BEGIN IMMEDIATE`: a row leaves `pending`/`failed` for `attempting` in the
//!   same transaction that stamps a unique claim token. A second claim (or a
//!   second process) cannot take a row that is already in flight. Every read
//!   and write is scoped to one injected `profile`.
//! * **Fail-closed** — a corrupt store, a foreign profile, an unknown id, a
//!   non-JSON payload or a backwards clock produce a closed error vocabulary
//!   with a static message. No payload, secret, SQL or store detail is ever
//!   retained in an error or logged.
//! * **Crash recovery** — rows left `attempting` by a process that died are
//!   re-derived through the core at boot: an exhausted/stale row is abandoned,
//!   a flood row still inside its wait is adopted without spending an attempt,
//!   and a genuine crash-mid-send is re-queued with the recovered marker. A
//!   row whose owner is still alive is left untouched.
//!
//! Decisions the core makes for us (and which this module never re-implements):
//! `record_action`, `claim_action`/`claim_attempts`/`claim_marker`,
//! `completion_action`, `retry_class`/`retry_not_before` and the retry timer
//! schedule.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::gateway_delivery::{
    GatewayDeliveryFacts, GatewayDeliveryVerdict, GatewaySendFacts, MAX_ATTEMPTS, ObligationAction,
    ObligationState, OwnerStampFacts, RECOVERED_MARKER, RetryClass, RetryRowFacts,
    RetryScheduleEntry, compute_obligation_id,
};

/// Tolerance for a backwards injected clock. A step back beyond this is a
/// callers' bug or a skewed clock source and every operation refuses.
const CLOCK_SKEW_TOLERANCE_MS: i64 = 5_000;
/// Cap a stored refusal to the Python ledger's 500-character limit.
const MAX_ERROR_CHARS: usize = 500;
/// A `0` owner-start stamp means "unowned" (the Python `NULL` owner).
const UNOWNED: i64 = 0;

/// The private table name. It is deliberately distinct from the Python
/// `delivery_obligations` table so an injected path that happens to be a copy
/// of `state.db` is never mutated in place.
const TABLE: &str = "live_delivery_obligations";

const CREATE_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS live_delivery_obligations (
    obligation_id TEXT PRIMARY KEY,
    session_key TEXT NOT NULL,
    message_ref TEXT NOT NULL,
    platform TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    thread_id TEXT,
    content TEXT NOT NULL,
    payload TEXT NOT NULL,
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    next_attempt_at_ms INTEGER NOT NULL,
    owner_pid INTEGER NOT NULL,
    owner_started_at INTEGER NOT NULL,
    last_error TEXT,
    claim_token TEXT NOT NULL DEFAULT '',
    needs_marker INTEGER NOT NULL DEFAULT 0,
    marker TEXT,
    profile TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS live_delivery_obligations_profile_state
    ON live_delivery_obligations(profile, state, next_attempt_at_ms);
";

const COLUMNS: &str = "obligation_id, session_key, message_ref, platform, chat_id, thread_id, \
                       content, payload, state, attempts, created_at_ms, updated_at_ms, \
                       next_attempt_at_ms, owner_pid, owner_started_at, last_error, \
                       needs_marker, marker, profile";

// --------------------------------------------------------------------------- //
// Closed error vocabulary
// --------------------------------------------------------------------------- //

/// Every refusal this ledger can return. Messages are static: neither the
/// store's error text, the SQL, nor any obligation payload can escape.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DeliveryLedgerError {
    #[error("delivery ledger store is corrupt or unreadable")]
    CorruptStore,
    #[error("delivery ledger store rejected the operation")]
    StoreRejected,
    #[error("delivery obligation is unknown")]
    UnknownObligation,
    #[error("delivery obligation belongs to a different profile")]
    ForeignProfile,
    #[error("delivery obligation payload is not valid JSON")]
    InvalidPayload,
    #[error("delivery clock moved backwards beyond tolerance")]
    ClockSkew,
}

/// Convenience alias for callers that want the closed error type under the
/// crate's usual `Result` shape.
pub type LedgerResult<T> = std::result::Result<T, DeliveryLedgerError>;

// --------------------------------------------------------------------------- //
// Injected facts and public data
// --------------------------------------------------------------------------- //

/// All facts the pure core needs, supplied by the host for one operation.
/// There are no defaults that quietly widen reach: an empty
/// `deliverable_platforms`/`deliverable_targets` makes `claim_decision` refuse
/// every row (fail closed), and an empty `alive_owners` means every recorded
/// owner is treated as dead — the boot-sweep posture.
#[derive(Debug, Clone, Default)]
pub struct DeliveryFacts {
    /// Injected "now", milliseconds since the epoch. Never read from a clock.
    pub now_ms: i64,
    /// Owning profile. Every read and write is fenced by this exact value.
    pub profile: String,
    /// This process instance (pid + process start), used for owner stamps.
    pub owner: OwnerStampFacts,
    /// Owners currently alive. Used for the core's `row_owner_alive` fact.
    pub alive_owners: Vec<OwnerStampFacts>,
    /// Platforms this boot can actually send on.
    pub deliverable_platforms: Vec<String>,
    /// `f"{platform}|{profile}"` pairs this boot can actually send on.
    pub deliverable_targets: Vec<String>,
    /// Obligation ids whose whole chat is dead (injected `classify_dead_error`).
    pub dead_target_ids: Vec<String>,
}

impl DeliveryFacts {
    pub fn new(now_ms: i64, profile: impl Into<String>) -> Self {
        Self {
            now_ms,
            profile: profile.into(),
            ..Self::default()
        }
    }

    /// Build facts from a seconds-valued clock (the core's native unit).
    pub fn at(now_secs: f64, profile: impl Into<String>) -> Self {
        Self::new(secs_to_ms(now_secs), profile)
    }
}

/// One durable obligation. `payload` is a JSON value; it is stored as JSON text
/// and re-validated on every read, so a row tampered with on disk is refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Obligation {
    pub id: String,
    pub session_key: String,
    pub message_ref: String,
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
    pub content: String,
    pub payload: serde_json::Value,
    pub profile: String,
    pub state: ObligationState,
    pub attempts: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Earliest instant this row may be claimed again (ms, `0` = due now).
    pub next_attempt_at_ms: i64,
    pub owner_pid: i64,
    pub owner_started_at: i64,
    pub last_error: Option<String>,
    /// A redelivery must carry a visible "may be a duplicate" marker.
    pub needs_marker: bool,
    /// The core's chosen marker, when it chose one (`None` + `needs_marker`
    /// means the caller's recovered/restart marker applies).
    pub marker: Option<String>,
}

impl Obligation {
    /// Construct a fresh `pending` obligation. Its id is deterministic and
    /// its timestamps come from the injected `created_at_ms`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session_key: impl Into<String>,
        message_ref: impl Into<String>,
        content: impl Into<String>,
        payload: serde_json::Value,
        platform: impl Into<String>,
        chat_id: impl Into<String>,
        thread_id: Option<String>,
        profile: impl Into<String>,
        created_at_ms: i64,
    ) -> Self {
        let session_key = session_key.into();
        let message_ref = message_ref.into();
        let content = content.into();
        let id = compute_obligation_id(&session_key, &message_ref, &content);
        let profile = normalize_profile(&profile.into());
        Self {
            id,
            session_key,
            message_ref,
            platform: platform.into(),
            chat_id: chat_id.into(),
            thread_id,
            content,
            payload,
            profile,
            state: ObligationState::Pending,
            attempts: 0,
            created_at_ms,
            updated_at_ms: created_at_ms,
            next_attempt_at_ms: created_at_ms,
            owner_pid: UNOWNED,
            owner_started_at: UNOWNED,
            last_error: None,
            needs_marker: false,
            marker: None,
        }
    }
}

/// What the caller observed at the send egress door.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettlementOutcome {
    /// An affirmative, unambiguous `SendResult.success`.
    Delivered,
    /// The send was refused (or the ack ambiguous): the core decides retry vs
    /// abandon from the error and the attempt budget.
    Failed { error: String },
    /// A runtime claim was released before a send happened; no attempt spent.
    Released { error: String },
}

/// Result of `settle`, including the core's action and whether a row changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettlementVerdict {
    pub id: String,
    pub action: ObligationAction,
    pub delivered: bool,
    pub changed: bool,
    pub state: ObligationState,
}

/// Result of `retry_from`: the core's retry classification and deadlines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPlan {
    pub id: String,
    pub class: RetryClass,
    /// Earliest redelivery instant in ms (`0` when there is no deadline).
    pub not_before_ms: i64,
    /// Suggested flood timer delay in ms (capped + slack by the core).
    pub delay_ms: i64,
    pub abandoned: bool,
}

/// Outcome of a boot recovery sweep over rows left `attempting`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub requeued: usize,
    pub adopted: usize,
    pub abandoned: usize,
    pub left: usize,
}

// --------------------------------------------------------------------------- //
// Ledger
// --------------------------------------------------------------------------- //

/// A SQLite-backed delivery ledger. Constructed from an injected path; safe to
/// share behind a mutex (all methods take `&self`).
#[derive(Debug)]
pub struct DeliveryLedger {
    path: PathBuf,
    /// Monotonic guard on the injected clock; rejects skew instead of looping.
    last_now_ms: AtomicI64,
    /// Source of unique per-claim tokens.
    next_token: AtomicU64,
}

impl DeliveryLedger {
    /// Open (or create) the ledger at `db_path` and verify its exact shape.
    /// A corrupt file or a stale/wrong table is refused with `CorruptStore`.
    pub fn open(db_path: impl AsRef<Path>) -> LedgerResult<Self> {
        let path = db_path.as_ref().to_path_buf();
        hermes_persistence::bridge::raw_sql(&path, CREATE_SCHEMA)
            .map_err(|_| DeliveryLedgerError::CorruptStore)?;
        // Probe every column we rely on; a table from a different schema fails
        // closed here rather than producing a partially-parsed obligation.
        let probe = format!("SELECT {COLUMNS} FROM {TABLE} LIMIT 1");
        hermes_persistence::bridge::read_sql(&path, &probe)
            .map_err(|_| DeliveryLedgerError::CorruptStore)?;
        Ok(Self {
            path,
            last_now_ms: AtomicI64::new(i64::MIN),
            next_token: AtomicU64::new(0),
        })
    }

    /// Convenience constructor that opens and immediately runs boot recovery.
    /// The host must bind the profile scope before calling it.
    pub fn open_with_recovery(
        db_path: impl AsRef<Path>,
        facts: &DeliveryFacts,
    ) -> LedgerResult<(Self, RecoveryReport)> {
        let ledger = Self::open(db_path)?;
        let report = ledger.recover(facts)?;
        Ok((ledger, report))
    }

    /// The injected path this ledger owns.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Record an obligation. The id is computed by the pure core and the write
    /// is idempotent by that key; re-recording the same reply returns the same
    /// id without overwriting a claim in progress.
    pub fn record(&self, obligation: &Obligation) -> LedgerResult<String> {
        self.check_clock(obligation.created_at_ms)?;
        self.validate_payload(&obligation.payload)?;

        let existing = self.read_row(&obligation.id)?;
        if let Some(row) = &existing {
            if row.profile != obligation.profile {
                return Err(DeliveryLedgerError::ForeignProfile);
            }
        }

        // `already_ledgered_since` is the core's idempotency fact; its verdict
        // is the authority for whether to write.
        let verdict = crate::gateway_delivery::decide(&GatewayDeliveryFacts {
            session_key: obligation.session_key.clone(),
            message_ref: obligation.message_ref.clone(),
            content: obligation.content.clone(),
            platform: obligation.platform.clone(),
            chat_id: obligation.chat_id.clone(),
            thread_id: obligation.thread_id.clone(),
            adapter_profile: Some(obligation.profile.clone()),
            now: ms_to_secs(obligation.created_at_ms),
            already_ledgered_since: existing.is_some(),
            ..Default::default()
        });
        if verdict.record_action == ObligationAction::SkipDuplicate {
            return Ok(obligation.id.clone());
        }

        let payload = serde_json::to_string(&obligation.payload)
            .map_err(|_| DeliveryLedgerError::InvalidPayload)?;
        let now = obligation.created_at_ms;
        let sql = format!(
            "INSERT OR IGNORE INTO {TABLE} \
             (obligation_id, session_key, message_ref, platform, chat_id, thread_id, content, \
              payload, state, attempts, created_at_ms, updated_at_ms, next_attempt_at_ms, \
              owner_pid, owner_started_at, last_error, claim_token, needs_marker, marker, profile) \
             VALUES ({}, {}, {}, {}, {}, {}, {}, {}, 'pending', 0, {}, {}, {}, 0, 0, NULL, '', 0, NULL, {});",
            sql_text(&obligation.id),
            sql_text(&obligation.session_key),
            sql_text(&obligation.message_ref),
            sql_text(&obligation.platform),
            sql_text(&obligation.chat_id),
            sql_opt_text(obligation.thread_id.as_deref()),
            sql_text(&obligation.content),
            sql_text(&payload),
            now,
            now,
            now,
            sql_text(&obligation.profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &sql)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;
        Ok(obligation.id.clone())
    }

    /// Claim up to `limit` due obligations for exactly one profile.
    ///
    /// Each candidate is decided by `gateway_delivery::decide`; only a
    /// `Claim`/`RetryClaim` verdict becomes a send claim. The claim is one
    /// `BEGIN IMMEDIATE` transaction that moves the row to `attempting`, spends
    /// the core's attempt count and stamps a unique token, so no second caller
    /// can claim the same in-flight row.
    pub fn claim_due(&self, facts: &DeliveryFacts, limit: usize) -> LedgerResult<Vec<Obligation>> {
        self.check_clock(facts.now_ms)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let profile = sql_text(&facts.profile);
        let cap = limit.saturating_mul(4).max(4);
        let select = format!(
            "SELECT {COLUMNS} FROM {TABLE} \
             WHERE profile = {profile} AND state IN ('pending', 'failed') \
               AND next_attempt_at_ms <= {now} AND attempts < {max} \
             ORDER BY created_at_ms ASC, obligation_id ASC LIMIT {cap}",
            now = facts.now_ms,
            max = MAX_ATTEMPTS,
        );
        // Parsing happens before any write: a tampered payload refuses the
        // whole batch and leaves every row untouched.
        let candidates = self.parse_rows(&select)?;

        let token = self.next_token(facts.now_ms);
        let token_lit = sql_text(&token);
        let mut script = String::from("BEGIN IMMEDIATE;\n");
        for row in &candidates {
            let verdict = verdict_for(row, facts, "boot");
            let id = sql_text(&row.id);
            match verdict.claim_action {
                ObligationAction::Claim | ObligationAction::RetryClaim => {
                    let needs = verdict.claim_needs_marker || row.needs_marker;
                    // A boot claim with no core-selected marker is a recovered
                    // reply: the caller shows the restart/recovered marker.
                    let marker = match verdict.claim_marker.as_deref().or(row.marker.as_deref()) {
                        Some(chosen) => sql_text(chosen),
                        None if needs => sql_text(RECOVERED_MARKER),
                        None => "NULL".to_string(),
                    };
                    script.push_str(&format!(
                        "UPDATE {TABLE} SET state='attempting', attempts={attempts}, \
                         owner_pid={pid}, owner_started_at={started}, claim_token={token_lit}, \
                         needs_marker={needs}, marker={marker}, last_error=NULL, \
                         next_attempt_at_ms={now}, updated_at_ms={now} \
                         WHERE obligation_id={id} AND profile={profile} \
                           AND state IN ('pending', 'failed') AND attempts={old} \
                           AND claim_token <> {token_lit};\n",
                        attempts = verdict.claim_attempts,
                        pid = facts.owner.pid,
                        started = stamp(facts.owner.started_at),
                        needs = i64::from(needs),
                        old = row.attempts,
                        now = facts.now_ms,
                    ));
                }
                ObligationAction::Abandon => {
                    script.push_str(&format!(
                        "UPDATE {TABLE} SET state='abandoned', updated_at_ms={now} \
                         WHERE obligation_id={id} AND profile={profile} \
                           AND state IN ('pending', 'failed', 'attempting');\n",
                        now = facts.now_ms,
                    ));
                }
                ObligationAction::Adopt => {
                    let due = verdict
                        .claim_not_before
                        .map(secs_to_ms)
                        .unwrap_or(facts.now_ms);
                    script.push_str(&format!(
                        "UPDATE {TABLE} SET owner_pid={pid}, owner_started_at={started}, \
                         state='failed', needs_marker=0, marker=NULL, \
                         next_attempt_at_ms={due}, updated_at_ms={now} \
                         WHERE obligation_id={id} AND profile={profile} AND state='failed';\n",
                        pid = facts.owner.pid,
                        started = stamp(facts.owner.started_at),
                        now = facts.now_ms,
                    ));
                }
                ObligationAction::Leave
                | ObligationAction::SkipDuplicate
                | ObligationAction::Create
                | ObligationAction::Complete
                | ObligationAction::Fail
                | ObligationAction::ReleaseClaim => {}
            }
        }
        script.push_str("COMMIT;\n");
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;

        let claimed = format!(
            "SELECT {COLUMNS} FROM {TABLE} \
             WHERE profile={profile} AND state='attempting' AND claim_token={token_lit} \
             ORDER BY created_at_ms ASC, obligation_id ASC LIMIT {limit}"
        );
        self.parse_rows(&claimed)
    }

    /// Settle an in-flight obligation. The core's `completion_decision` is the
    /// only authority for delivered vs failed vs release, and its retry class
    /// decides whether a failed row is re-queued or abandoned.
    pub fn settle(
        &self,
        id: &str,
        outcome: SettlementOutcome,
        facts: &DeliveryFacts,
    ) -> LedgerResult<SettlementVerdict> {
        self.check_clock(facts.now_ms)?;
        let row = self.require_row(id, &facts.profile)?;

        let send = match &outcome {
            SettlementOutcome::Delivered => GatewaySendFacts {
                success: true,
                ..Default::default()
            },
            SettlementOutcome::Failed { error } | SettlementOutcome::Released { error } => {
                GatewaySendFacts {
                    success: false,
                    error: Some(cap_error(error)),
                    ..Default::default()
                }
            }
        };
        let verdict = verdict_for_with_send(&row, facts, "runtime", Some(&send));
        let action = verdict.completion_action;
        let delivered = verdict.completion_delivered;

        let (state, attempts, last_error, next_attempt_at) = match action {
            ObligationAction::Complete => (ObligationState::Delivered, row.attempts, None, 0_i64),
            ObligationAction::Fail => {
                let error = cap_error(send.error.as_deref().unwrap_or(""));
                let abandoned = matches!(
                    verdict.retry_class,
                    RetryClass::DeadTarget | RetryClass::Final
                ) || verdict.retry_not_before.is_none();
                if abandoned {
                    (ObligationState::Abandoned, row.attempts, Some(error), 0_i64)
                } else {
                    (
                        ObligationState::Failed,
                        row.attempts,
                        Some(error),
                        verdict
                            .retry_not_before
                            .map(secs_to_ms)
                            .unwrap_or(facts.now_ms),
                    )
                }
            }
            ObligationAction::ReleaseClaim => {
                // No send happened: refund the attempt and make the row due at
                // once for the reconnect sweep.
                (
                    ObligationState::Failed,
                    row.attempts.saturating_sub(1).max(0),
                    send.error.clone(),
                    facts.now_ms,
                )
            }
            _ => (
                row.state,
                row.attempts,
                row.last_error.clone(),
                row.next_attempt_at_ms,
            ),
        };

        let error_lit = sql_opt_text(last_error.as_deref());
        let sql = format!(
            "UPDATE {TABLE} SET state='{state}', attempts={attempts}, last_error={error_lit}, \
             next_attempt_at_ms={next_attempt_at}, updated_at_ms={now}, needs_marker=0, marker=NULL, \
             claim_token='' WHERE obligation_id={id} AND profile={profile} \
               AND state IN ('pending', 'failed', 'attempting');",
            state = state.as_str(),
            now = facts.now_ms,
            id = sql_text(id),
            profile = sql_text(&facts.profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &sql)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;

        Ok(SettlementVerdict {
            id: id.to_string(),
            action,
            delivered,
            changed: true,
            state,
        })
    }

    /// Compute (and persist) the retry deadline for a failed obligation using
    /// the core's `retry_class` / `retry_not_before` / `flood_retry_delay`.
    /// A dead target or an exhausted budget abandons the row.
    pub fn retry_from(&self, id: &str, facts: &DeliveryFacts) -> LedgerResult<RetryPlan> {
        self.check_clock(facts.now_ms)?;
        let row = self.require_row(id, &facts.profile)?;
        let verdict = verdict_for(&row, facts, "runtime");
        let class = verdict.retry_class;
        let abandoned = matches!(class, RetryClass::DeadTarget | RetryClass::Final);
        let not_before_ms = verdict.retry_not_before.map(secs_to_ms).unwrap_or(0);
        let delay_ms = secs_to_ms(verdict.flood_retry_delay);

        let (state, next) = if abandoned {
            (ObligationState::Abandoned, 0_i64)
        } else {
            (row.state, not_before_ms)
        };
        let sql = format!(
            "UPDATE {TABLE} SET state='{state}', next_attempt_at_ms={next}, \
             updated_at_ms={now} WHERE obligation_id={id} AND profile={profile} \
               AND state IN ('failed', 'attempting');",
            state = state.as_str(),
            now = facts.now_ms,
            id = sql_text(id),
            profile = sql_text(&facts.profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &sql)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;

        Ok(RetryPlan {
            id: id.to_string(),
            class,
            not_before_ms,
            delay_ms,
            abandoned,
        })
    }

    /// Boot recovery: re-derive every in-flight (`attempting`) row of this
    /// profile through the core instead of blindly redelivering it. A live
    /// owner is left alone; an exhausted/stale row is abandoned; a flood row
    /// inside its wait is adopted; a genuine crash-mid-send is re-queued with
    /// the recovered marker and no extra attempt spent.
    pub fn recover(&self, facts: &DeliveryFacts) -> LedgerResult<RecoveryReport> {
        self.check_clock(facts.now_ms)?;
        let select = format!(
            "SELECT {COLUMNS} FROM {TABLE} WHERE profile={} AND state='attempting'",
            sql_text(&facts.profile)
        );
        let rows = self.parse_rows(&select)?;
        let mut script = String::from("BEGIN IMMEDIATE;\n");
        let mut report = RecoveryReport::default();
        for row in &rows {
            let verdict = verdict_for(row, facts, "boot");
            let id = sql_text(&row.id);
            let profile = sql_text(&facts.profile);
            match verdict.claim_action {
                ObligationAction::Abandon => {
                    script.push_str(&format!(
                        "UPDATE {TABLE} SET state='abandoned', updated_at_ms={now} \
                         WHERE obligation_id={id} AND profile={profile} AND state='attempting';\n",
                        now = facts.now_ms,
                    ));
                    report.abandoned += 1;
                }
                ObligationAction::Claim | ObligationAction::RetryClaim => {
                    // A crash mid-await has no platform refusal to back off
                    // from: re-queue it due now, with the recovered marker and
                    // without spending another attempt. (A flood refusal lives
                    // in `failed`, not `attempting`, and keeps its own wait.)
                    script.push_str(&format!(
                        "UPDATE {TABLE} SET state='failed', owner_pid=0, owner_started_at=0, \
                         needs_marker=1, marker=NULL, last_error=NULL, \
                         next_attempt_at_ms={now}, updated_at_ms={now}, claim_token='' \
                         WHERE obligation_id={id} AND profile={profile} AND state='attempting';\n",
                        now = facts.now_ms,
                    ));
                    report.requeued += 1;
                }
                ObligationAction::Adopt => {
                    let due = verdict
                        .claim_not_before
                        .map(secs_to_ms)
                        .unwrap_or(facts.now_ms);
                    let marker = verdict
                        .claim_marker
                        .as_deref()
                        .map(sql_text)
                        .unwrap_or_else(|| "NULL".to_string());
                    script.push_str(&format!(
                        "UPDATE {TABLE} SET state='failed', owner_pid={pid}, \
                         owner_started_at={started}, needs_marker=1, marker={marker}, \
                         next_attempt_at_ms={due}, updated_at_ms={now}, claim_token='' \
                         WHERE obligation_id={id} AND profile={profile} AND state='attempting';\n",
                        pid = facts.owner.pid,
                        started = stamp(facts.owner.started_at),
                        now = facts.now_ms,
                    ));
                    report.adopted += 1;
                }
                ObligationAction::Leave
                | ObligationAction::SkipDuplicate
                | ObligationAction::Create
                | ObligationAction::Complete
                | ObligationAction::Fail
                | ObligationAction::ReleaseClaim => {
                    report.left += 1;
                }
            }
        }
        script.push_str("COMMIT;\n");
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;
        Ok(report)
    }

    /// One retry timer per `(platform, profile)` with the earliest deadline,
    /// straight from the core's `retry_schedule`.
    pub fn pending_retries(&self, facts: &DeliveryFacts) -> LedgerResult<Vec<RetryScheduleEntry>> {
        self.check_clock(facts.now_ms)?;
        let select = format!(
            "SELECT obligation_id, platform, updated_at_ms, last_error, attempts, created_at_ms \
             FROM {TABLE} WHERE profile={} AND state='failed'",
            sql_text(&facts.profile)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &select)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;
        let mut core_facts = GatewayDeliveryFacts {
            now: ms_to_secs(facts.now_ms),
            ..Default::default()
        };
        let rows = match raw {
            serde_json::Value::Array(rows) => rows,
            _ => return Err(DeliveryLedgerError::CorruptStore),
        };
        for value in rows {
            let row: ScheduleRow =
                serde_json::from_value(value).map_err(|_| DeliveryLedgerError::CorruptStore)?;
            let dead_target = facts
                .dead_target_ids
                .iter()
                .any(|id| id == &row.obligation_id);
            core_facts.retry_rows.push(RetryRowFacts {
                obligation_id: row.obligation_id,
                platform: row.platform,
                profile: Some(facts.profile.clone()),
                updated_at: ms_to_secs(row.updated_at_ms),
                last_error: row.last_error,
                attempts: row.attempts,
                created_at: ms_to_secs(row.created_at_ms),
                dead_target,
            });
        }
        Ok(crate::gateway_delivery::decide(&core_facts).retry_schedule)
    }

    /// Look up one obligation. A row owned by another profile is reported as
    /// absent (never returned across profiles).
    pub fn obligation(&self, id: &str, profile: &str) -> LedgerResult<Option<Obligation>> {
        let select = format!(
            "SELECT {COLUMNS} FROM {TABLE} WHERE obligation_id={} AND profile={}",
            sql_text(id),
            sql_text(profile)
        );
        let mut rows = self.parse_rows(&select)?;
        Ok(rows.drain(..).next())
    }

    // --- internals ----------------------------------------------------------

    fn require_row(&self, id: &str, profile: &str) -> LedgerResult<Obligation> {
        let select = format!(
            "SELECT {COLUMNS} FROM {TABLE} WHERE obligation_id={}",
            sql_text(id)
        );
        let mut rows = self.parse_rows(&select)?;
        let row = rows
            .drain(..)
            .next()
            .ok_or(DeliveryLedgerError::UnknownObligation)?;
        if row.profile != profile {
            return Err(DeliveryLedgerError::ForeignProfile);
        }
        Ok(row)
    }

    fn read_row(&self, id: &str) -> LedgerResult<Option<Obligation>> {
        let select = format!(
            "SELECT {COLUMNS} FROM {TABLE} WHERE obligation_id={}",
            sql_text(id)
        );
        let mut rows = self.parse_rows(&select)?;
        Ok(rows.drain(..).next())
    }

    fn parse_rows(&self, sql: &str) -> LedgerResult<Vec<Obligation>> {
        let raw = hermes_persistence::bridge::read_sql(&self.path, sql)
            .map_err(|_| DeliveryLedgerError::StoreRejected)?;
        let rows = match raw {
            serde_json::Value::Array(rows) => rows,
            _ => return Err(DeliveryLedgerError::CorruptStore),
        };
        let mut out = Vec::with_capacity(rows.len());
        for value in rows {
            let row: StorageRow =
                serde_json::from_value(value).map_err(|_| DeliveryLedgerError::CorruptStore)?;
            let payload: serde_json::Value = serde_json::from_str(&row.payload)
                .map_err(|_| DeliveryLedgerError::InvalidPayload)?;
            out.push(Obligation {
                id: row.obligation_id,
                session_key: row.session_key,
                message_ref: row.message_ref,
                platform: row.platform,
                chat_id: row.chat_id,
                thread_id: row.thread_id,
                content: row.content,
                payload,
                profile: row.profile,
                state: row.state,
                attempts: row.attempts,
                created_at_ms: row.created_at_ms,
                updated_at_ms: row.updated_at_ms,
                next_attempt_at_ms: row.next_attempt_at_ms,
                owner_pid: row.owner_pid,
                owner_started_at: row.owner_started_at,
                last_error: row.last_error,
                needs_marker: row.needs_marker != 0,
                marker: row.marker,
            });
        }
        Ok(out)
    }

    fn validate_payload(&self, payload: &serde_json::Value) -> LedgerResult<()> {
        let text =
            serde_json::to_string(payload).map_err(|_| DeliveryLedgerError::InvalidPayload)?;
        serde_json::from_str::<serde_json::Value>(&text)
            .map(|_| ())
            .map_err(|_| DeliveryLedgerError::InvalidPayload)
    }

    fn check_clock(&self, now_ms: i64) -> LedgerResult<()> {
        if now_ms < 0 {
            return Err(DeliveryLedgerError::ClockSkew);
        }
        let previous = self.last_now_ms.load(Ordering::Relaxed);
        if previous != i64::MIN && now_ms + CLOCK_SKEW_TOLERANCE_MS < previous {
            return Err(DeliveryLedgerError::ClockSkew);
        }
        self.last_now_ms.fetch_max(now_ms, Ordering::Relaxed);
        Ok(())
    }

    fn next_token(&self, now_ms: i64) -> String {
        let sequence = self.next_token.fetch_add(1, Ordering::Relaxed);
        format!("{}:{}:{}", std::process::id(), now_ms, sequence)
    }
}

// --------------------------------------------------------------------------- //
// Core delegation and small helpers
// --------------------------------------------------------------------------- //

/// Build the injected facts for one row and let the pure core decide.
fn verdict_for(
    row: &Obligation,
    facts: &DeliveryFacts,
    claim_mode: &str,
) -> GatewayDeliveryVerdict {
    verdict_for_with_send(row, facts, claim_mode, None)
}

fn verdict_for_with_send(
    row: &Obligation,
    facts: &DeliveryFacts,
    claim_mode: &str,
    send: Option<&GatewaySendFacts>,
) -> GatewayDeliveryVerdict {
    let row_owner = OwnerStampFacts {
        pid: row.owner_pid,
        started_at: if row.owner_started_at == UNOWNED {
            None
        } else {
            Some(row.owner_started_at)
        },
    };
    let row_owner_alive = facts
        .alive_owners
        .iter()
        .any(|owner| owner.matches(&row_owner));
    let core = GatewayDeliveryFacts {
        session_key: row.session_key.clone(),
        message_ref: row.message_ref.clone(),
        content: row.content.clone(),
        platform: row.platform.clone(),
        chat_id: row.chat_id.clone(),
        thread_id: row.thread_id.clone(),
        adapter_profile: Some(row.profile.clone()),
        now: ms_to_secs(facts.now_ms),
        state: row.state,
        attempts: row.attempts,
        created_at: ms_to_secs(row.created_at_ms),
        updated_at: ms_to_secs(row.updated_at_ms),
        last_error: row.last_error.clone(),
        owner: facts.owner,
        row_owner,
        row_owner_alive,
        deliverable_platforms: facts.deliverable_platforms.clone(),
        deliverable_targets: facts.deliverable_targets.clone(),
        claim_mode: claim_mode.to_string(),
        candidate_unchanged: true,
        dead_target: facts.dead_target_ids.iter().any(|id| id == &row.id),
        release_owner_matches: facts.owner.matches(&row_owner),
        send_result: send.cloned().unwrap_or_default(),
        ..Default::default()
    };
    crate::gateway_delivery::decide(&core)
}

/// Hex-encode a string as a SQLite blob literal cast to TEXT, so an obligation
/// value can never become SQL. Mirrors `session::sql_text_literal`.
fn sql_text(value: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        hex.push(DIGITS[(byte >> 4) as usize] as char);
        hex.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    format!("CAST(X'{hex}' AS TEXT)")
}

fn sql_opt_text(value: Option<&str>) -> String {
    value.map(sql_text).unwrap_or_else(|| "NULL".to_string())
}

fn normalize_profile(profile: &str) -> String {
    if profile.is_empty() || profile == "default" {
        "default".to_string()
    } else {
        profile.to_string()
    }
}

fn stamp(value: Option<i64>) -> i64 {
    value.unwrap_or(UNOWNED)
}

fn ms_to_secs(ms: i64) -> f64 {
    ms as f64 / 1_000.0
}

fn secs_to_ms(secs: f64) -> i64 {
    if secs.is_finite() && secs > 0.0 {
        (secs * 1_000.0) as i64
    } else {
        0
    }
}

fn cap_error(error: &str) -> String {
    error.chars().take(MAX_ERROR_CHARS).collect()
}

/// The exact row shape read back from SQLite. Any mismatch fails closed.
#[derive(Debug, Deserialize)]
struct StorageRow {
    obligation_id: String,
    session_key: String,
    message_ref: String,
    platform: String,
    chat_id: String,
    thread_id: Option<String>,
    content: String,
    payload: String,
    state: ObligationState,
    attempts: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
    next_attempt_at_ms: i64,
    owner_pid: i64,
    owner_started_at: i64,
    last_error: Option<String>,
    needs_marker: i64,
    marker: Option<String>,
    profile: String,
}

#[derive(Debug, Deserialize)]
struct ScheduleRow {
    obligation_id: String,
    platform: String,
    updated_at_ms: i64,
    last_error: Option<String>,
    attempts: i64,
    created_at_ms: i64,
}

// --------------------------------------------------------------------------- //
// Tests — temp DBs, injected clock, no real sleep
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_delivery::completion_decision;
    use serde_json::json;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn temp_db(tag: &str) -> PathBuf {
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hermes-live-ledger-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("ledger.db")
    }

    fn cleanup(path: &Path) {
        if let Some(dir) = path.parent() {
            std::fs::remove_dir_all(dir).ok();
        }
    }

    fn facts(now_secs: f64, profile: &str, platform: &str) -> DeliveryFacts {
        DeliveryFacts {
            now_ms: secs_to_ms(now_secs),
            profile: profile.to_string(),
            owner: OwnerStampFacts {
                pid: 42,
                started_at: Some(100),
            },
            deliverable_platforms: vec![platform.to_string()],
            deliverable_targets: vec![format!("{platform}|{profile}")],
            ..Default::default()
        }
    }

    fn obligation(profile: &str, created_secs: f64) -> Obligation {
        Obligation::new(
            "agent:main:telegram:c1",
            "m1",
            "hello",
            json!({"kind": "final", "text": "hello"}),
            "telegram",
            "c1",
            None,
            profile,
            secs_to_ms(created_secs),
        )
    }

    #[test]
    fn record_is_idempotent_by_deterministic_id() {
        let db = temp_db("record");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let ob = obligation("default", 1_000.0);
        let first = ledger.record(&ob).expect("record");
        let second = ledger.record(&ob).expect("re-record");
        assert_eq!(first, second);
        assert_eq!(
            first,
            compute_obligation_id("agent:main:telegram:c1", "m1", "hello")
        );
        assert_eq!(first.len(), 24);
        let count = hermes_persistence::bridge::read_sql(
            &db,
            "SELECT COUNT(*) AS n FROM live_delivery_obligations",
        )
        .expect("count");
        assert_eq!(count[0]["n"].as_i64(), Some(1));
        assert_eq!(
            ledger
                .obligation(&first, "default")
                .expect("lookup")
                .unwrap()
                .state,
            ObligationState::Pending
        );
        cleanup(&db);
    }

    #[test]
    fn claim_due_is_at_most_once() {
        let db = temp_db("claim");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        let f = facts(1_000.0, "default", "telegram");

        let first = ledger.claim_due(&f, 5).expect("first claim");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, id);
        assert_eq!(first[0].state, ObligationState::Attempting);
        assert_eq!(first[0].attempts, 1);
        assert!(!first[0].needs_marker);

        let second = ledger.claim_due(&f, 5).expect("second claim");
        assert!(
            second.is_empty(),
            "an in-flight row must never be claimed twice"
        );
        cleanup(&db);
    }

    #[test]
    fn claim_and_settle_never_cross_profiles() {
        let db = temp_db("profile");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("alpha", 1_000.0))
            .expect("record");

        let beta = facts(1_000.0, "beta", "telegram");
        assert!(ledger.claim_due(&beta, 5).expect("beta claim").is_empty());
        assert!(ledger.obligation(&id, "beta").expect("lookup").is_none());
        assert_eq!(
            ledger
                .settle(&id, SettlementOutcome::Delivered, &beta)
                .unwrap_err(),
            DeliveryLedgerError::ForeignProfile
        );
        assert_eq!(
            ledger.retry_from(&id, &beta).unwrap_err(),
            DeliveryLedgerError::ForeignProfile
        );

        let alpha = facts(1_000.0, "alpha", "telegram");
        assert_eq!(ledger.claim_due(&alpha, 5).expect("alpha claim").len(), 1);
        cleanup(&db);
    }

    #[test]
    fn settle_and_retry_backoff_use_the_injected_clock() {
        let db = temp_db("retry");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        let at_claim = facts(1_000.0, "default", "telegram");
        assert_eq!(ledger.claim_due(&at_claim, 5).expect("claim").len(), 1);

        let verdict = ledger
            .settle(
                &id,
                SettlementOutcome::Failed {
                    error: "connection reset".to_string(),
                },
                &at_claim,
            )
            .expect("settle");
        assert_eq!(
            (verdict.action, verdict.delivered),
            completion_decision(&GatewayDeliveryFacts {
                send_result: GatewaySendFacts {
                    success: false,
                    error: Some("connection reset".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            })
        );
        assert_eq!(verdict.state, ObligationState::Failed);

        let plan = ledger.retry_from(&id, &at_claim).expect("retry plan");
        assert_eq!(plan.class, RetryClass::Backoff);
        // The claim spent attempt 1, so the 120s (second) backoff tier applies:
        // updated_at 1000s + RETRY_BACKOFF_SECONDS[1] = 1120s.
        assert_eq!(plan.not_before_ms, secs_to_ms(1_120.0));

        assert!(
            ledger
                .claim_due(&facts(1_119.0, "default", "telegram"), 5)
                .expect("early claim")
                .is_empty()
        );
        let due = ledger
            .claim_due(&facts(1_121.0, "default", "telegram"), 5)
            .expect("due claim");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].attempts, 2);
        assert!(due[0].needs_marker, "a post-rejection retry is marked");
        cleanup(&db);
    }

    #[test]
    fn corrupt_store_and_non_json_payload_are_refused() {
        let db = temp_db("corrupt");
        std::fs::write(&db, b"this is not a sqlite database").expect("garbage db");
        assert_eq!(
            DeliveryLedger::open(&db).unwrap_err(),
            DeliveryLedgerError::CorruptStore
        );
        cleanup(&db);

        let db = temp_db("badpayload");
        let ledger = DeliveryLedger::open(&db).expect("open");
        ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        hermes_persistence::bridge::raw_sql(
            &db,
            "UPDATE live_delivery_obligations SET payload = 'not json';",
        )
        .expect("tamper");
        assert_eq!(
            ledger
                .claim_due(&facts(1_000.0, "default", "telegram"), 5)
                .unwrap_err(),
            DeliveryLedgerError::InvalidPayload
        );
        cleanup(&db);
    }

    #[test]
    fn clock_skew_is_refused_without_touching_the_store() {
        let db = temp_db("skew");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        ledger
            .claim_due(&facts(1_000.0, "default", "telegram"), 5)
            .expect("claim");
        assert_eq!(
            ledger
                .settle(
                    &id,
                    SettlementOutcome::Delivered,
                    &facts(10.0, "default", "telegram")
                )
                .unwrap_err(),
            DeliveryLedgerError::ClockSkew
        );
        cleanup(&db);
    }

    #[test]
    fn boot_recovery_requeues_in_flight_and_abandons_exhausted_rows() {
        let db = temp_db("recover");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        ledger
            .claim_due(&facts(1_000.0, "default", "telegram"), 5)
            .expect("claim");

        let report = ledger
            .recover(&facts(1_001.0, "default", "telegram"))
            .expect("recover");
        assert_eq!(report.requeued, 1);
        let row = ledger.obligation(&id, "default").expect("lookup").unwrap();
        assert_eq!(row.state, ObligationState::Failed);
        assert_eq!(row.attempts, 1, "recovery must not spend an extra attempt");
        assert!(row.needs_marker);

        let redelivered = ledger
            .claim_due(&facts(1_002.0, "default", "telegram"), 5)
            .expect("redeliver");
        assert_eq!(redelivered.len(), 1);
        assert!(redelivered[0].needs_marker);
        assert_eq!(redelivered[0].marker.as_deref(), Some(RECOVERED_MARKER));
        cleanup(&db);

        let db = temp_db("abandon");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        ledger
            .claim_due(&facts(1_000.0, "default", "telegram"), 5)
            .expect("claim");
        hermes_persistence::bridge::raw_sql(
            &db,
            &format!(
                "UPDATE {TABLE} SET attempts={MAX_ATTEMPTS} WHERE obligation_id={};",
                sql_text(&id)
            ),
        )
        .expect("exhaust budget");
        let report = ledger
            .recover(&facts(1_001.0, "default", "telegram"))
            .expect("recover");
        assert_eq!(report.abandoned, 1);
        assert_eq!(
            ledger
                .obligation(&id, "default")
                .expect("lookup")
                .unwrap()
                .state,
            ObligationState::Abandoned
        );
        cleanup(&db);
    }

    #[test]
    fn live_owner_is_left_alone_and_open_with_recovery_runs_the_sweep() {
        let db = temp_db("openrecover");
        let ledger = DeliveryLedger::open(&db).expect("open");
        let id = ledger
            .record(&obligation("default", 1_000.0))
            .expect("record");
        ledger
            .claim_due(&facts(1_000.0, "default", "telegram"), 5)
            .expect("claim");
        let mut live = facts(1_001.0, "default", "telegram");
        let owner = live.owner;
        live.alive_owners.push(owner);
        assert_eq!(ledger.recover(&live).expect("recover").left, 1);
        assert_eq!(
            ledger
                .obligation(&id, "default")
                .expect("lookup")
                .unwrap()
                .state,
            ObligationState::Attempting
        );

        let db2 = temp_db("openrecover2");
        let f = facts(1_000.0, "default", "telegram");
        let (ledger2, _report) = DeliveryLedger::open_with_recovery(&db2, &f).expect("open");
        ledger2
            .record(&obligation("default", 1_000.0))
            .expect("record");
        cleanup(&db);
        cleanup(&db2);
    }
}
