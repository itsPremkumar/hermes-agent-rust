//! The cron tick's **pure selection loop**: which jobs are due, and what the dispatcher
//! should do with them — with every external fact injected.
//!
//! Rust port of the pure decision core of `cron/jobs.py`'s due scan
//! (`_get_due_jobs_locked` / `_evaluate_due_job`) and the dispatch layer's duplicate-delivery
//! guards (`cron.scheduler_tick` + `cron.scheduler._submit_with_guard`), building on
//! `hermes_core::cron_store` (the store) and `hermes_core::cron_model` (the scheduling math:
//! grace windows, lateness classification, cron next-run lattice — extended here with the
//! scan-only gates those pure functions cannot express). There is **no delivery, no
//! spawning and no process supervision in this slice**: the tick produces typed
//! [`DeliveryPlan`]s consumed by an injected [`DeliverySink`], whose production
//! implementation ([`FailClosedSink`]) refuses fail-closed because nothing is wired behind
//! it yet.
//!
//! Gate order per record mirrors `_evaluate_due_job`: terminal / disabled / half-paused
//! self-disable, the one-shot `run_claim` liveness guard, pending-slot restore (#107485),
//! missing-`next_run_at` recovery, the completed-occurrence ledger gate, the due gate, the
//! recurring fast-forward / catch-up verdict, one-shot grace retirement and the dispatch
//! limit, and finally the run-claim / `last_dispatch` / `pending_slot` stamps.
//!
//! # Deliberately NOT in this slice (documented, never faked)
//!
//! * Cross-process tick locks and fire fences (documented-semantic in `cron_store`).
//! * The timezone-shift repair, the stale-error re-arm and the stale-cron re-anchor — each
//!   compares wall clocks across offset migrations; the recorded scenarios never enter those
//!   states and porting them needs the wall-clock migration semantics they exist for.
//! * `dispatch_hold`/`store_health` outage windows (one-shot grace extension).
//! * The executions ledger: the completed-occurrence gate reads an injected
//!   [`LedgerRow`] slice — the Rust slice never opens `executions.db`.
//! * Delivery, agent runs, output capture: the sink receives the plan; nothing executes.

use std::collections::HashSet;

use hermes_core::cron_model::{CronError, CronJob, ScheduleKind, validate_job};
use hermes_core::cron_store::{
    JobRecord, JobStore, LedgerRow, StoreError, claim_is_live, classify_lateness_ms,
    completed_occurrence_seen, compute_grace_seconds, compute_next_run, count_missed_slots,
    job_catches_up, parse_iso, scheduled_instant,
};

/// The injected external state one tick reads. No clocks, no env, no process probes.
#[derive(Debug, Clone, Copy)]
pub struct TickState<'a> {
    /// `jobs._machine_id()` equivalent, stamped into `run_claim`/`pending_slot`.
    pub machine_id: &'a str,
    /// The profile's configured timezone name (compute_next_run's fallback zone).
    pub profile_zone: &'a str,
    /// `cron.catch_up_missed` (default true).
    pub catch_up_default: bool,
    /// One-shot run-claim TTL in ms (`_oneshot_run_claim_ttl_seconds`: 600s timeout x 3).
    pub run_claim_ttl_ms: i64,
    /// Completed execution rows the duplicate-delivery gate may consult.
    pub completed: &'a [LedgerRow],
    /// Job ids with a live in-process run (the scheduler's running-job registry).
    pub in_flight: &'a HashSet<String>,
}

/// One typed delivery plan: what the dispatcher would run for this occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryPlan {
    pub job_id: String,
    pub name: String,
    /// Canonical UTC scheduled instant (`cron.occurrences.scheduled_instant`), `None` for
    /// manual runs and naive instants (which carry no exact identity).
    pub scheduled_instant: Option<String>,
    /// `on_time` | `late` | `catch_up` (the persisted `last_dispatch.kind`).
    pub lateness: &'static str,
    /// A trigger run-now (the occurrence is "now", not the stored slot).
    pub manual: bool,
    pub prompt: String,
}

/// A dispatch-layer drop (`cron.scheduler._submit_with_guard`'s "already running").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchSkip {
    pub job_id: String,
    pub reason: &'static str,
}

/// A scan-layer skip (the record was evaluated and not selected). Diagnostic only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanSkip {
    pub job_id: String,
    pub reason: &'static str,
}

/// The outcome of one tick.
#[derive(Debug, Clone, Default)]
pub struct TickReport {
    /// Due plans in store order (the scan's due list).
    pub plans: Vec<DeliveryPlan>,
    /// Dispatch-layer drops (in-flight duplicates are skipped, never re-delivered).
    pub skipped: Vec<DispatchSkip>,
    /// Scan-layer evaluation skips (terminal/disabled/paused/suppressed), in store order.
    pub scan_skipped: Vec<ScanSkip>,
    /// Plans accepted by the sink.
    pub delivered: usize,
    /// Jobs whose `next_run_at` was advanced by the tick's pre-run advance.
    pub advanced: usize,
    /// Fail-closed sink rejections (never retried here).
    pub errors: Vec<String>,
}

/// Where delivery plans go. Production wiring is fail-closed; the replay variant records.
pub trait DeliverySink {
    fn deliver(&mut self, plan: &DeliveryPlan) -> Result<(), DeliveryError>;
}

/// Typed delivery failure. `NoBackend` is the production answer in this slice: nothing is
/// wired behind the sink, so every delivery refuses rather than pretending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryError {
    NoBackend(String),
    Rejected(String),
}

impl std::fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeliveryError::NoBackend(message) | DeliveryError::Rejected(message) => {
                write!(f, "{message}")
            }
        }
    }
}

/// Production sink: fails closed. There is no real delivery in this slice — never a fake
/// "delivered" success.
#[derive(Debug, Clone, Copy, Default)]
pub struct FailClosedSink;

impl DeliverySink for FailClosedSink {
    fn deliver(&mut self, _plan: &DeliveryPlan) -> Result<(), DeliveryError> {
        Err(DeliveryError::NoBackend(
            "cron delivery has no backend wired in this slice; refusing fail-closed".to_string(),
        ))
    }
}

/// Replay sink: records the plans a tick produced so tests can compare them against the
/// recorded Python outcomes.
#[derive(Debug, Clone, Default)]
pub struct RecordingSink {
    pub delivered: Vec<DeliveryPlan>,
    pub errors: Vec<String>,
    /// When set, every delivery fails with this message (fail-closed path exercise).
    pub fail_with: Option<String>,
}

impl DeliverySink for RecordingSink {
    fn deliver(&mut self, plan: &DeliveryPlan) -> Result<(), DeliveryError> {
        if let Some(message) = &self.fail_with {
            self.errors.push(message.clone());
            return Err(DeliveryError::Rejected(message.clone()));
        }
        self.delivered.push(plan.clone());
        Ok(())
    }
}

/// Validate a stored record's pure fields through `cron_model::validate_job` — the same
/// create-door checks the tick loop relies on having passed (cron expression, pinned zone,
/// grace knob). Exported for callers that want to refuse hand-edited records up front.
pub fn validate_job_record(record: &JobRecord) -> Result<(), CronError> {
    let schedule_text = match record.schedule_kind() {
        Some("cron") => record
            .schedule()
            .get("expr")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string(),
        Some("interval") | Some("once") => {
            // Opaque to the cron lattice: only the knobs are validated.
            format!("{} {}", record.schedule_kind().unwrap_or(""), record.id())
        }
        _ => String::new(),
    };
    let kind = match record.schedule_kind_enum() {
        Some(kind) => kind,
        None => {
            return Err(CronError::InvalidField(
                "schedule.kind must be once, interval, or cron".to_string(),
            ));
        }
    };
    let mut job = CronJob::new(record.id(), schedule_text, kind);
    job.timezone = record.timezone().map(str::to_string);
    job.grace_minutes = record.grace_minutes();
    job.catch_up = record.catch_up();
    if kind == ScheduleKind::Once {
        // A one-shot's "schedule" is an ISO instant, not a cron lattice.
        job.schedule = "0 0 31 2 *".to_string(); // any valid 5-field expr; opaque here
        job.schedule_kind = ScheduleKind::Once;
    }
    validate_job(&job)
}

/// Run one tick against the store: select due jobs, persist the scan's stamps and repairs,
/// advance the recurring schedules, and hand the delivery plans to the injected sink.
/// `advance` mirrors the tick loop's pre-run advance (`_advance_or_drop_recurring`).
pub fn run_tick(
    store: &mut JobStore,
    now_iso: &str,
    state: TickState<'_>,
    sink: &mut dyn DeliverySink,
    advance: bool,
) -> Result<TickReport, StoreError> {
    let Some(now) = parse_iso(now_iso) else {
        return Err(StoreError {
            kind: hermes_core::cron_store::StoreErrorKind::Refusal,
            message: format!("Invalid timestamp '{now_iso}'"),
        });
    };
    let now_ms = now.epoch_ms;
    let mut jobs = store.load(now_iso)?;
    let mut removed_ids: Vec<String> = Vec::new();
    let mut needs_save = false;
    removed_ids.extend(store.sweep_completed_oneshots(&mut jobs, now_iso));
    needs_save |= !removed_ids.is_empty();

    let snapshot = jobs.clone();
    let mut plans = Vec::new();
    let mut scan_skipped = Vec::new();

    for record in &snapshot {
        let job_id = record.id().to_string();
        if record.is_terminal() && !record.is_recoverable_error() {
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "terminal",
            });
            continue;
        }
        if !record.enabled() {
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "disabled",
            });
            continue;
        }
        if record.has_pause_marker() {
            // Self-heal enabled=true with pause markers: the operator believes the job is
            // frozen while the scheduler would still fire it. Pause must be authoritative.
            if let Some(raw) = find_record_mut(&mut jobs, &job_id) {
                raw.set("enabled", hermes_core::cron_store::Json::Bool(false));
                raw.set("state", hermes_core::cron_store::Json::str("paused"));
                if raw.get("paused_at").map(|v| v.is_null()).unwrap_or(true) {
                    raw.set("paused_at", hermes_core::cron_store::Json::str(now_iso));
                }
                if raw
                    .get("paused_reason")
                    .map(|v| v.is_null())
                    .unwrap_or(true)
                {
                    raw.set(
                        "paused_reason",
                        hermes_core::cron_store::Json::str(
                            "auto-disabled: enabled+paused contradiction",
                        ),
                    );
                }
            }
            needs_save = true;
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "self_disabled",
            });
            continue;
        }

        // `_evaluate_due_job` — one enabled, non-terminal candidate.
        if record.schedule_kind() == Some("once")
            && claim_is_live(record.get("run_claim"), now_ms, state.run_claim_ttl_ms)
        {
            // Another tick's live one-shot run claim — do NOT re-dispatch.
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "run_claim_live",
            });
            continue;
        }

        let mut job = record.clone();
        // Occurrence restore / recovery first: an unclaimed pending slot goes back on the
        // schedule ONCE; a missing next_run_at is recomputed when recoverable.
        let next_run = match restore_unclaimed_slot(&job, now_ms, state) {
            Some(slot) => {
                // Restored ONCE: the stamp is dropped here, so the slot then meets the
                // ordinary late / fast-forward policy like any other overdue instant.
                job.remove("pending_slot");
                job.set("next_run_at", hermes_core::cron_store::Json::str(&slot));
                {
                    let raw = find_record_mut(&mut jobs, &job_id);
                    if let Some(raw) = raw {
                        raw.set("next_run_at", hermes_core::cron_store::Json::str(&slot));
                        raw.remove("pending_slot");
                    }
                }
                needs_save = true;
                slot
            }
            None => match job.next_run_at().map(str::to_string) {
                Some(next) => next,
                None => match recover_missing_next_run(&job, now_iso, state) {
                    Some(fields) => {
                        for (key, value) in &fields {
                            job.set(key, value.clone());
                        }
                        persist_fields(
                            &mut jobs,
                            &job_id,
                            fields
                                .iter()
                                .map(|(key, value)| (key.as_str(), value.clone()))
                                .collect(),
                            &mut needs_save,
                        );
                        job.next_run_at().unwrap_or_default().to_string()
                    }
                    None => {
                        scan_skipped.push(ScanSkip {
                            job_id: job_id.clone(),
                            reason: "no_next_run",
                        });
                        continue;
                    }
                },
            },
        };
        let recurring = matches!(job.schedule_kind(), Some("cron" | "interval"));
        // Intentionally string-exact: trigger_job stamps the SAME isoformat into both
        // fields, and any rewrite of next_run_at invalidates the marker.
        let manual = job.get_str("manual_run_at") == Some(next_run.as_str());
        if !manual && completed_occurrence_seen(state.completed, &job_id, &next_run) {
            // The ledger already completed this occurrence: re-anchor recurring schedules
            // past it and never re-deliver.
            if recurring {
                if let Some(new_next) = compute_next_run(
                    job.schedule(),
                    Some(now_iso),
                    job.timezone(),
                    now_iso,
                    state.profile_zone,
                ) {
                    job.set("next_run_at", hermes_core::cron_store::Json::str(&new_next));
                    persist_fields(
                        &mut jobs,
                        &job_id,
                        vec![("next_run_at", hermes_core::cron_store::Json::str(&new_next))],
                        &mut needs_save,
                    );
                }
            }
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "completed_occurrence",
            });
            continue;
        }

        // The timezone-shift repair, stale-error re-arm and stale-cron re-anchor are not
        // ported (see the module docs); recorded scenarios never enter those states.
        let Some(slot) = parse_iso(&next_run) else {
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "unparseable_next_run",
            });
            continue;
        };
        if slot.epoch_ms > now_ms {
            scan_skipped.push(ScanSkip {
                job_id: job_id.clone(),
                reason: "not_due",
            });
            continue;
        }
        let lateness_ms = (now_ms - slot.epoch_ms).max(0);
        let grace_ms = compute_grace_seconds(
            job.schedule(),
            job.grace_minutes(),
            now_ms,
            state.profile_zone,
        );
        let lateness_class = classify_lateness_ms(lateness_ms, grace_ms);

        if recurring && !manual && lateness_ms > grace_ms {
            // `missed_runs.fast_forward_missed_recurring`: re-anchor the backlog, then fire
            // once now unless catch-up is off for this job.
            if let Some(new_next) = compute_next_run(
                job.schedule(),
                Some(now_iso),
                job.timezone(),
                now_iso,
                state.profile_zone,
            ) {
                job.set("next_run_at", hermes_core::cron_store::Json::str(&new_next));
                persist_fields(
                    &mut jobs,
                    &job_id,
                    vec![("next_run_at", hermes_core::cron_store::Json::str(&new_next))],
                    &mut needs_save,
                );
                let missed = count_missed_slots(
                    job.schedule(),
                    &next_run,
                    now_ms,
                    job.timezone(),
                    state.profile_zone,
                );
                let new_next_ms = parse_iso(&new_next).map(|instant| instant.epoch_ms);
                let catches_up = job_catches_up(&job, state.catch_up_default);
                if new_next_ms.is_some_and(|ms| ms > now_ms) && !catches_up {
                    scan_skipped.push(ScanSkip {
                        job_id: job_id.clone(),
                        reason: "catch_up_off",
                    });
                    continue;
                }
                let _ = missed; // the collapsed backlog is booked by the execution ledger
            }
        }

        if job.schedule_kind() == Some("once") && !manual {
            // `missed_runs.retire_expired_oneshot` + the dispatch-limit guard. The
            // dispatch_hold/store_health outage extensions are not ported: an unclaimed
            // one-shot's grace counts from its slot, exactly like a claimed one.
            let fire_claim_present = job
                .get("fire_claim")
                .map(|claim| !claim.is_null())
                .unwrap_or(false);
            let run_claim_present = job
                .get("run_claim")
                .map(|claim| !claim.is_null())
                .unwrap_or(false);
            let outage_claim = job
                .get("run_claim")
                .and_then(|claim| claim.get("outage"))
                .map(|outage| !outage.is_null())
                .unwrap_or(false)
                && !fire_claim_present;
            if lateness_ms > hermes_core::cron_store::ONESHOT_GRACE_SECONDS * 1000
                && !job_catches_up(&job, state.catch_up_default)
                && !outage_claim
            {
                // Due during an outage of its store: skipped, not missed — fire through on
                // recovery (the outage_claim branch above). Otherwise: an unclaimed
                // past-grace one-shot with catch-up off is retired with a diagnostic; a
                // claimed one may still have a run in flight elsewhere and is kept.
                if !run_claim_present && !fire_claim_present {
                    if let Some(raw_index) = jobs.iter().position(|job| job.id() == job_id) {
                        jobs.remove(raw_index);
                    }
                    removed_ids.push(job_id.clone());
                    needs_save = true;
                    scan_skipped.push(ScanSkip {
                        job_id: job_id.clone(),
                        reason: "retired_past_grace",
                    });
                    continue;
                }
                scan_skipped.push(ScanSkip {
                    job_id: job_id.clone(),
                    reason: "past_grace_claimed",
                });
                continue;
            }
            // `_oneshot_dispatch_limit_reached`: a finite one-shot whose tick died after the
            // dispatch claim (running set empty ⇒ stale) is removed, not re-fired.
            let times = job.repeat_times();
            if times.is_some_and(|times| times > 0) && job.repeat_completed() >= times.unwrap_or(0)
            {
                if state.in_flight.contains(&job_id) {
                    scan_skipped.push(ScanSkip {
                        job_id: job_id.clone(),
                        reason: "dispatch_limit_in_flight",
                    });
                    continue;
                }
                if let Some(raw_index) = jobs.iter().position(|job| job.id() == job_id) {
                    jobs.remove(raw_index);
                }
                removed_ids.push(job_id.clone());
                needs_save = true;
                scan_skipped.push(ScanSkip {
                    job_id: job_id.clone(),
                    reason: "dispatch_limit",
                });
                continue;
            }
            // Durably claim the one-shot for the DURATION of its run: a second scheduler
            // process must not re-dispatch while in flight; mark_job_run clears it.
            let mut claim = vec![
                (
                    "at".to_string(),
                    hermes_core::cron_store::Json::str(now_iso),
                ),
                (
                    "by".to_string(),
                    hermes_core::cron_store::Json::str(state.machine_id),
                ),
            ];
            if lateness_ms > hermes_core::cron_store::ONESHOT_GRACE_SECONDS * 1000 {
                // Only an outage lets a past-grace one-shot through: stamp it so the
                // recovery paths can tell.
                claim.push((
                    "outage".to_string(),
                    hermes_core::cron_store::Json::Bool(true),
                ));
            }
            let claim = hermes_core::cron_store::Json::Obj(claim);
            job.set("run_claim", claim.clone());
            persist_fields(
                &mut jobs,
                &job_id,
                vec![("run_claim", claim)],
                &mut needs_save,
            );
        }

        if recurring && !manual {
            // Missed-run visibility: persist scheduled-vs-actual timing so separate CLI
            // processes can show a late catch-up. The tick advances next_run_at past this
            // occurrence before any fire claim exists; the stamp survives a process death in
            // that window so the slot is restored, not lost.
            let lateness_seconds = lateness_ms as f64 / 1000.0;
            let dispatch_stamp = hermes_core::cron_store::Json::Obj(vec![
                (
                    "scheduled_at".to_string(),
                    hermes_core::cron_store::Json::str(&next_run),
                ),
                (
                    "dispatched_at".to_string(),
                    hermes_core::cron_store::Json::str(now_iso),
                ),
                (
                    "lateness_seconds".to_string(),
                    hermes_core::cron_store::Json::Float(round1(lateness_seconds)),
                ),
                (
                    "kind".to_string(),
                    hermes_core::cron_store::Json::str(lateness_class),
                ),
            ]);
            let pending_slot = hermes_core::cron_store::Json::Obj(vec![
                (
                    "scheduled_at".to_string(),
                    hermes_core::cron_store::Json::str(&next_run),
                ),
                (
                    "at".to_string(),
                    hermes_core::cron_store::Json::str(now_iso),
                ),
                (
                    "by".to_string(),
                    hermes_core::cron_store::Json::str(state.machine_id),
                ),
            ]);
            job.set("last_dispatch", dispatch_stamp.clone());
            job.set("pending_slot", pending_slot.clone());
            persist_fields(
                &mut jobs,
                &job_id,
                vec![
                    ("last_dispatch", dispatch_stamp),
                    ("pending_slot", pending_slot),
                ],
                &mut needs_save,
            );
        }

        plans.push(DeliveryPlan {
            job_id,
            name: job.name().to_string(),
            scheduled_instant: if manual {
                None
            } else {
                scheduled_instant(Some(&next_run))
            },
            lateness: lateness_class,
            manual,
            prompt: job.get_str("prompt").unwrap_or("").to_string(),
        });
    }

    if needs_save {
        let removed_refs: Vec<&str> = removed_ids.iter().map(String::as_str).collect();
        store.save(&jobs, &removed_refs, false, now_iso)?;
    }

    // `_advance_or_drop_recurring`: persist the recurring advance BEFORE any run so a crash
    // mid-run cannot re-fire (at-most-once). In-flight-suppressed jobs still advance: the
    // real tick advances the whole due set before dispatch.
    let advanced = if advance {
        let plan_ids: Vec<&str> = plans.iter().map(|plan| plan.job_id.as_str()).collect();
        store.advance_next_runs(&plan_ids, now_iso, state.profile_zone)?
    } else {
        0
    };

    // Dispatch layer (`_submit_with_guard`): a job whose run is still registered in this
    // process is skipped, never double-delivered.
    let mut report = TickReport {
        advanced,
        plans,
        ..TickReport::default()
    };
    for plan in &report.plans.clone() {
        if state.in_flight.contains(&plan.job_id) {
            report.skipped.push(DispatchSkip {
                job_id: plan.job_id.clone(),
                reason: "in_flight",
            });
            continue;
        }
        match sink.deliver(plan) {
            Ok(()) => report.delivered += 1,
            Err(error) => report.errors.push(error.to_string()),
        }
    }
    report.scan_skipped = scan_skipped;
    Ok(report)
}

/// `cron.occurrences.unclaimed_pending_slot` bounded: a pending stamp by THIS machine on a
/// job not running here was never claimed — restore it once. A stamp by another machine is
/// honoured while its claim may still be live (a second gateway mid-dispatch).
fn restore_unclaimed_slot(job: &JobRecord, now_ms: i64, state: TickState<'_>) -> Option<String> {
    let pending = job.get("pending_slot")?;
    let slot = pending
        .get("scheduled_at")
        .and_then(|value| value.as_str())?;
    if !matches!(job.schedule_kind(), Some("cron" | "interval")) {
        return None;
    }
    parse_iso(slot)?;
    if state.in_flight.contains(job.id()) {
        return None; // its queued worker will claim and clear the slot itself
    }
    let by_other_machine = pending
        .get("by")
        .and_then(|value| value.as_str())
        .map(|by| by != state.machine_id)
        .unwrap_or(true);
    if by_other_machine && claim_is_live(Some(pending), now_ms, FIRE_CLAIM_TTL_MS) {
        return None;
    }
    Some(slot.to_string())
}

/// `jobs._recover_missing_next_run` bounded: recompute and persist a missing
/// `next_run_at`; `None` when unrecoverable.
fn recover_missing_next_run(
    job: &JobRecord,
    now_iso: &str,
    state: TickState<'_>,
) -> Option<Vec<(String, hermes_core::cron_store::Json)>> {
    let mut fields = Vec::new();
    let recovered = if job.schedule_kind() == Some("once") && job.last_run_at().is_none() {
        // A small grace window covers jobs created just after their minute; once run, a
        // one-shot is never eligible again.
        let run_at = job
            .schedule()
            .get("run_at")
            .and_then(|value| value.as_str())?;
        let instant = parse_iso(run_at)?;
        let run_at_ms = match instant.offset_secs {
            Some(_) => instant.epoch_ms,
            None => {
                let zone = job.timezone().unwrap_or(state.profile_zone);
                let offset = hermes_core::cron_model::utc_offset_seconds(instant.epoch_ms, zone)
                    .unwrap_or(0);
                instant.epoch_ms - i64::from(offset) * 1000
            }
        };
        let now = parse_iso(now_iso)?;
        (now.epoch_ms - run_at_ms <= hermes_core::cron_store::ONESHOT_GRACE_SECONDS * 1000)
            .then(|| run_at.to_string())
    } else {
        compute_next_run(
            job.schedule(),
            Some(now_iso),
            job.timezone(),
            now_iso,
            state.profile_zone,
        )
    }?;
    fields.push((
        "next_run_at".to_string(),
        hermes_core::cron_store::Json::str(recovered),
    ));
    if job.is_recoverable_error() {
        // Re-armed wedged recurring jobs go back to `scheduled` (#127182).
        fields.push((
            "state".to_string(),
            hermes_core::cron_store::Json::str("scheduled"),
        ));
    }
    Some(fields)
}

/// Python `round(x, 1)` for the lateness stamp (whole-second clocks in the fixtures).
fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn find_record_mut<'a>(jobs: &'a mut [JobRecord], job_id: &str) -> Option<&'a mut JobRecord> {
    jobs.iter_mut().find(|job| job.id() == job_id)
}

fn persist_fields(
    jobs: &mut [JobRecord],
    job_id: &str,
    fields: Vec<(&str, hermes_core::cron_store::Json)>,
    needs_save: &mut bool,
) {
    let Some(raw) = find_record_mut(jobs, job_id) else {
        return;
    };
    for (key, value) in fields {
        raw.set(key, value);
    }
    *needs_save = true;
}

/// Fire-claim TTL in ms (`cron.constants.FIRE_CLAIM_TTL_SECONDS` = 300s).
const FIRE_CLAIM_TTL_MS: i64 = 300_000;

/// `scheduler_tick`'s idle-tick helper: the earliest future `next_run_at` among schedulable
/// records (enabled, non-paused, non-terminal, no queued run-now) — how a scheduler arms its
/// next tick timer. Pure: reads only the snapshot and the injected now.
pub fn next_wake_ms(jobs: &[JobRecord], now_ms: i64) -> Option<i64> {
    jobs.iter()
        .filter(|job| job.is_runnable() && !(job.is_terminal() && !job.is_recoverable_error()))
        .filter(|job| !job.extra_fire_queued())
        .filter_map(|job| job.next_run_at().and_then(parse_iso))
        .filter(|instant| instant.epoch_ms > now_ms)
        .map(|instant| instant.epoch_ms)
        .min()
}

// --- F8-Cron: pure delivery / occurrence state machine over injected facts --------------------
//
// Additive to the tick loop above. This is a DELIVERY STATE MACHINE ONLY: no scheduler, no timers,
// no wall-clock/env reads, no DB and no sends. Every external fact is injected. The Python source
// of truth for the gates is `cron.jobs.is_job_runnable` / `is_terminal_job` /
// `_is_recoverable_error_job`, `cron.occurrences.scheduled_instant` (exact occurrence identity),
// `cron.jobs._classify_dispatch_lateness` and `cron.unreachable_retry` (the bounded retry ladder).
// Fixtures: `migration/fixtures/cron_delivery.json` (generator `gen_cron_delivery_fixtures.py`).
//
// Deliberately NOT modelled here (documented, never faked): the cross-process tick/fire locks,
// the timezone-shift repair, execution-ledger writes, gateway adapter sends and the real retry
// timer. Profile scope is injected as the ticker-bound scope compared against a job's owning
// scope; a real Rust scheduler must bind that scope for the whole tick (see gateway/AGENTS.md).

/// One exact scheduled occurrence, selected by [`due_occurrences`] and consumed by
/// [`plan_delivery`]. `scheduled_instant` is the canonical UTC dedup key (`None` for naive or
/// off-schedule runs, which carry no exact identity). `profile` is the job-owning store scope;
/// empty means "the active/ticking profile".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub job_id: String,
    pub profile: String,
    pub scheduled_instant: Option<String>,
    pub due_ms: i64,
    pub lateness_ms: i64,
    pub grace_ms: i64,
    pub lateness: &'static str,
}

/// The external facts one delivery decision reads. No clocks, env, locks, DB or sends.
#[derive(Debug, Clone, Copy)]
pub struct DeliveryFacts<'a> {
    /// The profile scope bound to this tick (the owning store's home).
    pub active_profile: &'a str,
    /// Completed execution rows the duplicate-occurrence gate may consult (injected; the Rust
    /// slice never opens `executions.db`).
    pub completed: &'a [LedgerRow],
    /// Job ids with a live in-process run in this profile.
    pub in_flight: &'a HashSet<String>,
}

/// Why an occurrence was refused delivery. Fail-closed: no reason means deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliverySkipReason {
    Disabled,
    Paused,
    Terminal,
    ProfileScopeMismatch,
    DuplicateOccurrence,
    InFlight,
    MissingOccurrenceId,
}

impl DeliverySkipReason {
    /// Stable machine-readable reason (mirrors the Python skip diagnostics).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Paused => "paused",
            Self::Terminal => "terminal",
            Self::ProfileScopeMismatch => "profile_scope_mismatch",
            Self::DuplicateOccurrence => "duplicate_occurrence",
            Self::InFlight => "in_flight",
            Self::MissingOccurrenceId => "missing_occurrence_id",
        }
    }
}

/// Decide whether one occurrence may be delivered. `Ok(plan)` reuses the tick's [`DeliveryPlan`];
/// any refused gate returns `Err(reason)` so the caller never delivers on a missing/unknown fact.
///
/// Gate order mirrors the Python scan: enabled (`is_job_runnable`), pause marker, terminal state
/// (with the recoverable recurring-error exception), profile scope, exact occurrence identity,
/// completed-occurrence dedup (`cron.occurrences.completed_occurrence`) and the in-flight guard.
pub fn plan_delivery(
    job: &JobRecord,
    occurrence: &Occurrence,
    facts: DeliveryFacts<'_>,
) -> Result<DeliveryPlan, DeliverySkipReason> {
    if !job.enabled() {
        return Err(DeliverySkipReason::Disabled);
    }
    if job.has_pause_marker() {
        return Err(DeliverySkipReason::Paused);
    }
    if job.is_terminal() && !job.is_recoverable_error() {
        return Err(DeliverySkipReason::Terminal);
    }
    if !occurrence.profile.is_empty() && occurrence.profile != facts.active_profile {
        return Err(DeliverySkipReason::ProfileScopeMismatch);
    }
    let Some(id) = occurrence.scheduled_instant.as_deref() else {
        return Err(DeliverySkipReason::MissingOccurrenceId);
    };
    if completed_occurrence_seen(facts.completed, job.id(), id) {
        return Err(DeliverySkipReason::DuplicateOccurrence);
    }
    if facts.in_flight.contains(&occurrence.job_id) {
        return Err(DeliverySkipReason::InFlight);
    }
    Ok(DeliveryPlan {
        job_id: job.id().to_string(),
        name: job.name().to_string(),
        scheduled_instant: Some(id.to_string()),
        lateness: occurrence.lateness,
        manual: false,
        prompt: job.get_str("prompt").unwrap_or("").to_string(),
    })
}

/// Pure due-occurrence selection over `JobRecord`s. Uses the same `cron_store` helpers as the
/// tick (`parse_iso`, `classify_lateness_ms`, `job_catches_up`) plus the `JobRecord` state gates;
/// it never reads a clock or env — `now_ms` and `grace_ms` are injected. A job with no exact
/// identity (naive `next_run_at`) is still selected with `scheduled_instant = None`, so
/// [`plan_delivery`] can fail it closed. Output is sorted by `(profile, id, due_ms)` for
/// deterministic replay, matching `cron_model::classify_due`.
pub fn due_occurrences(jobs: &[JobRecord], now_ms: i64, grace_ms: i64) -> Vec<Occurrence> {
    let mut due = Vec::new();
    for job in jobs {
        if !job.is_runnable() || (job.is_terminal() && !job.is_recoverable_error()) {
            continue;
        }
        let Some(next) = job.next_run_at() else {
            continue;
        };
        let Some(instant) = parse_iso(next) else {
            continue;
        };
        if instant.epoch_ms > now_ms {
            continue;
        }
        let lateness_ms = now_ms.saturating_sub(instant.epoch_ms);
        let lateness = classify_lateness_ms(lateness_ms, grace_ms);
        // Python's `cron.catch_up_missed` default is true; an explicit per-job choice wins.
        if lateness == "catch_up" && !job_catches_up(job, true) {
            continue;
        }
        due.push(Occurrence {
            job_id: job.id().to_string(),
            profile: job.get_str("profile").unwrap_or("").to_string(),
            scheduled_instant: scheduled_instant(Some(next)),
            due_ms: instant.epoch_ms,
            lateness_ms,
            grace_ms,
            lateness,
        });
    }
    due.sort_by(|a, b| (&a.profile, &a.job_id, a.due_ms).cmp(&(&b.profile, &b.job_id, b.due_ms)));
    due
}

/// Retry classification of a failed delivery, from injected facts (never a clock or timer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryClass {
    None,
    /// A transient network/DNS failure with zero model calls: spend-neutral ladder re-run.
    TransientUnreachable,
    /// The bounded ladder is exhausted; wait for the schedule's own next occurrence.
    Exhausted,
}

/// Immutable occurrence delivery state. `delivered`/`failed` are mutually exclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccurrenceState {
    pub job_id: String,
    pub scheduled_instant: Option<String>,
    pub delivered: bool,
    pub failed: bool,
    pub retry_class: RetryClass,
    pub retry_attempt: usize,
}

/// The injected outcome of a delivery attempt plus the facts needed to classify a retry:
/// `transient_unreachable` mirrors `cron.unreachable_retry.is_model_unreachable_failure`,
/// `retry_applicable` mirrors its `_ladder_applies` (recurring, not paused, enabled), and
/// `retry_rungs` is the pinned Cowork ladder length (`RETRY_DELAYS_SECONDS` = 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryResult {
    pub delivered: bool,
    pub transient_unreachable: bool,
    pub retry_applicable: bool,
    pub retry_attempt: usize,
    pub retry_rungs: usize,
}

/// Apply one delivery result to an occurrence state, returning a new state. No side effects:
/// a real re-run timer, ledger write or adapter send is not part of this slice.
pub fn apply_delivery_result(state: &OccurrenceState, result: &DeliveryResult) -> OccurrenceState {
    let mut next = state.clone();
    next.delivered = result.delivered;
    next.failed = !result.delivered;
    if result.delivered {
        next.retry_class = RetryClass::None;
        next.retry_attempt = 0;
        return next;
    }
    if result.retry_applicable && result.retry_attempt < result.retry_rungs {
        next.retry_class = if result.transient_unreachable {
            RetryClass::TransientUnreachable
        } else {
            RetryClass::None
        };
        next.retry_attempt = if result.transient_unreachable {
            result.retry_attempt + 1
        } else {
            result.retry_attempt
        };
    } else if result.transient_unreachable && result.retry_applicable {
        next.retry_class = RetryClass::Exhausted;
        next.retry_attempt = result.retry_attempt;
    } else {
        next.retry_class = RetryClass::None;
        next.retry_attempt = result.retry_attempt;
    }
    next
}

// --- F8-Cron: pure tick engine over injected facts -------------------------------------------
//
// Additive composition of the delivery slice above into one pure tick evaluation. Given a single
// injected context (now, job snapshot, last-run ledger, bound profile scope and the other "now"
// facts), [`evaluate_tick`] selects due occurrences with [`due_occurrences`], runs each through
// the fail-closed gates of [`plan_delivery`], and detects last-run rows whose owning job is gone.
// [`apply_tick`] is the immutable ledger transition: consumed occurrences become last-run rows so
// a later tick dedups them through the completed-occurrence gate. There is no scheduler, timer,
// wall clock, env, network, DB or send here — a real Rust ticker must bind the owning profile
// scope for the whole tick (see `gateway/AGENTS.md` § Profile scope).
//
// Fixtures: `migration/fixtures/cron_tick.json` (generator `gen_cron_tick_fixtures.py`).

/// Everything one pure tick reads. Every field is injected; none is read from the environment.
#[derive(Debug, Clone)]
pub struct TickContext {
    /// Injected current instant (epoch ms). No clock read.
    pub now_ms: i64,
    /// The same instant as ISO text, stamped into newly consumed last-run rows.
    pub now_iso: String,
    /// The job snapshot to evaluate (literal store rows), never mutated by the tick.
    pub jobs: Vec<JobRecord>,
    /// Completed execution rows backing the duplicate gate and the last-run ledger.
    pub last_run: Vec<LedgerRow>,
    /// The ticker-bound profile scope compared against each job's owning scope.
    pub profile: String,
    /// Injected catch-up grace window in ms (no cadence/clock computation at tick time).
    pub grace_ms: i64,
    /// Job ids with a live in-process run in this profile.
    pub in_flight: HashSet<String>,
}

/// A due occurrence that failed a fail-closed delivery gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickSkip {
    pub job_id: String,
    pub reason: DeliverySkipReason,
}

/// The pure result of one tick.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickOutcome {
    /// Delivery plans for due occurrences that passed every gate, in the `(profile, job_id,
    /// due_ms)` order produced by [`due_occurrences`].
    pub plans: Vec<DeliveryPlan>,
    /// Due occurrences refused by [`plan_delivery`], in that same deterministic order.
    pub skipped: Vec<TickSkip>,
    /// Sorted, unique job ids present in the last-run ledger but absent from the job snapshot.
    pub orphans: Vec<String>,
}

/// Evaluate one tick purely over the injected context. Neither `ctx` nor the environment is
/// touched, and nothing is delivered — the plans are handed back to the caller.
pub fn evaluate_tick(ctx: &TickContext) -> TickOutcome {
    let due = due_occurrences(&ctx.jobs, ctx.now_ms, ctx.grace_ms);
    let facts = DeliveryFacts {
        active_profile: &ctx.profile,
        completed: &ctx.last_run,
        in_flight: &ctx.in_flight,
    };
    let mut plans = Vec::with_capacity(due.len());
    let mut skipped = Vec::new();
    for occurrence in due {
        let Some(job) = ctx.jobs.iter().find(|job| job.id() == occurrence.job_id) else {
            // `due_occurrences` only yields occurrences from `ctx.jobs`; fail closed otherwise.
            continue;
        };
        match plan_delivery(job, &occurrence, facts) {
            Ok(plan) => plans.push(plan),
            Err(reason) => skipped.push(TickSkip {
                job_id: occurrence.job_id,
                reason,
            }),
        }
    }
    let live_ids: HashSet<&str> = ctx.jobs.iter().map(|job| job.id()).collect();
    let mut orphans: Vec<String> = ctx
        .last_run
        .iter()
        .filter(|row| !live_ids.contains(row.job_id.as_str()))
        .map(|row| row.job_id.clone())
        .collect();
    orphans.sort();
    orphans.dedup();
    TickOutcome {
        plans,
        skipped,
        orphans,
    }
}

/// Apply an outcome as a pure immutable transition: every planned occurrence with an exact
/// identity is consumed into a new last-run row stamped at the injected `now_iso`, so a later
/// [`evaluate_tick`] dedups it via the completed-occurrence gate. The input context is unchanged.
/// Jobs are left untouched — no schedule advance, delivery, execution or ledger write happens in
/// this slice (a real scheduler would advance `next_run_at` and open `executions.db`).
pub fn apply_tick(ctx: &TickContext, outcome: &TickOutcome) -> TickContext {
    let mut next = ctx.clone();
    for plan in &outcome.plans {
        let Some(instant) = plan.scheduled_instant.as_deref() else {
            continue; // naive/manual occurrences carry no exact identity to ledger
        };
        let already_seen = next.last_run.iter().any(|row| {
            row.job_id == plan.job_id && row.scheduled_instant.as_deref() == Some(instant)
        });
        if already_seen {
            continue;
        }
        next.last_run.push(LedgerRow {
            job_id: plan.job_id.clone(),
            scheduled_instant: Some(instant.to_string()),
            claimed_at: Some(ctx.now_iso.clone()),
            finished_at: Some(ctx.now_iso.clone()),
        });
    }
    next.last_run.sort_by(|a, b| {
        (
            &a.job_id,
            a.scheduled_instant.as_deref(),
            a.claimed_at.as_deref(),
        )
            .cmp(&(
                &b.job_id,
                b.scheduled_instant.as_deref(),
                b.claimed_at.as_deref(),
            ))
    });
    next
}
