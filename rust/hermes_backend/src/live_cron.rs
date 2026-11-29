//! A REAL cron scheduler loop for the Rust backend, composed from the existing pure decision
//! cores instead of re-implementing them.
//!
//! Host-owned seams are explicit and injected; this module never reads the environment, opens
//! `jobs.json` on its own, opens `executions.db`, sends a notification or spawns a process:
//!
//! * The store is an [`Arc<CronStore>`] wrapping `hermes_core::cron_store::JobStore`; the host
//!   constructs it from its resolved profile home (`get_hermes_home()` in Python, the injected
//!   home here) and shares it with the ticker.
//! * The tick interval comes from `tokio::time::interval`. The wall clock is a defaulted closure
//!   (host can replace it with `with_clock`); no hidden clock read happens in the pure helpers.
//! * The per-home lock file guard is the injected `lock_held: bool`. This module does **not**
//!   touch the filesystem: the host acquires/releases the real `.tick.lock` and tells us.
//! * Profile scope is a required constructor argument. No environment is ever consulted; a
//!   missing home, a missing lock or an unbound scope makes `tick_admission` refuse the tick.
//! * The completed-occurrence ledger and the in-flight run set are injected closures (default
//!   empty), so the DB and the runtime registry stay host-owned.
//! * Delivery goes through [`CronSink`]. [`NoCronSink`] is the fail-closed production answer;
//!   [`RecordingSink`] is the in-memory test double. Nothing is retried: the occurrence is
//!   claimed durably **before** dispatch, giving at-most-once semantics.
//!
//! Decision order on every tick (installed at the real seams described in
//! `gateway_cron_lifecycle`'s module docs):
//!
//! 1. `gateway_cron_lifecycle::tick_admission` — a non-`admit` verdict never opens the store.
//! 2. `cron_runtime::evaluate_tick` (which runs `plan_delivery` internally) — fail-closed due
//!    selection for the bound profile.
//! 3. `gateway_cron_lifecycle::slot_claim_verdict` — per-plan fail-closed slot gate.
//! 4. `JobStore::claim_job_for_fire` — persists `fire_claim` and advances `next_run_at`
//!    **before** the sink is called (at-most-once).
//! 5. `CronSink::fire` — outside the store lock. Failures are logged, never retried here.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use hermes_core::cron_model::{CronJob, ScheduleKind};
use hermes_core::cron_store::{
    JobRecord, JobStore, Json, LedgerRow, claim_is_live, completed_occurrence_seen, format_iso,
    job_catches_up, parse_iso,
};

use crate::cron_runtime::{DeliveryPlan, TickContext, evaluate_tick};
use crate::gateway_cron_lifecycle::{
    MIN_GRACE_MS, SlotClaimFacts, TickAdmissionFacts, slot_claim_verdict, tick_admission,
};

/// Fire-claim TTL in ms (`cron.constants.FIRE_CLAIM_TTL_SECONDS` = 300s). Mirrored locally so
/// this module does not depend on a private constant of `hermes_core::cron_store`.
const FIRE_CLAIM_TTL_MS: i64 = 300_000;

/// Stable fail-closed message for the sink with no delivery backend wired behind it.
pub const NO_CRON_BACKEND: &str =
    "cron delivery has no backend wired in the Rust scheduler; refusing fail-closed";

// --- Store handle ---------------------------------------------------------------------------

/// Host-owned store handle with interior mutability. The mutex is held only for the synchronous
/// snapshot/claim section of a tick — never across an `await` — so a `std::sync::Mutex` is enough
/// and the ticker future stays `Send`.
#[derive(Debug)]
pub struct CronStore {
    inner: Mutex<JobStore>,
}

impl CronStore {
    /// Wrap a store the host built for its resolved profile home.
    pub fn new(store: JobStore) -> Self {
        Self {
            inner: Mutex::new(store),
        }
    }

    /// Run a synchronous critical section against the underlying store. Callers must not await
    /// inside `f`; the guard is released when this call returns.
    pub fn with<R>(&self, f: impl FnOnce(&mut JobStore) -> R) -> R {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut guard)
    }
}

// --- Sink -----------------------------------------------------------------------------------

/// Where an admitted occurrence goes. `Send + Sync` so a scheduler can be spawned on a tokio
/// runtime and shared across ticks.
#[allow(async_fn_in_trait)]
pub trait CronSink: Send + Sync {
    /// Deliver one fired job. `Err` is a fail-closed refusal; the scheduler logs and moves on.
    fn fire(&self, job: CronJob) -> impl Future<Output = Result<(), String>> + Send;
}

/// Production sink: no delivery backend is wired, so every fire refuses. Fail closed, never a
/// fake success.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCronSink;

impl CronSink for NoCronSink {
    #[allow(clippy::manual_async_fn)]
    fn fire(&self, _job: CronJob) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(NO_CRON_BACKEND.to_string()) }
    }
}

// A shared sink handle. Delegating through Arc keeps the caller's concrete sink type, so a host
// can spawn the ticker with a sink it still holds for inspection without needing a trait object
// (async fn in a trait is not dyn-compatible). Additive: no existing signature changes.
impl<T: CronSink + ?Sized> CronSink for Arc<T> {
    #[allow(clippy::manual_async_fn)]
    fn fire(&self, job: CronJob) -> impl Future<Output = Result<(), String>> + Send {
        async move { (**self).fire(job).await }
    }
}

/// In-memory sink for tests/replay. Interior mutability is required because `fire` takes
/// `&self`; no `await` happens while a lock is held.
#[derive(Debug, Default)]
pub struct RecordingSink {
    fired: Mutex<Vec<CronJob>>,
    failures: Mutex<Vec<(String, String)>>,
    /// When set, every delivery fails with this message (fail-closed path exercise).
    pub fail_with: Option<String>,
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// A sink that refuses every fire with the supplied message.
    pub fn with_failure(message: impl Into<String>) -> Self {
        Self {
            fail_with: Some(message.into()),
            ..Self::default()
        }
    }

    /// Snapshot of the jobs accepted so far, in fire order.
    pub fn fired_jobs(&self) -> Vec<CronJob> {
        self.fired
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Snapshot of `(job_id, error)` pairs from refused fires.
    pub fn recorded_failures(&self) -> Vec<(String, String)> {
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl CronSink for RecordingSink {
    #[allow(clippy::manual_async_fn)]
    fn fire(&self, job: CronJob) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            if let Some(message) = &self.fail_with {
                self.failures
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push((job.id.clone(), message.clone()));
                return Err(message.clone());
            }
            self.fired
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(job);
            Ok(())
        }
    }
}

// --- Pure policy helpers (no clock, env, fs, DB or send) ------------------------------------

/// Keep jobs owned by `profile`, plus unscoped ("active/ticking profile") jobs. A job carrying a
/// different explicit scope is never eligible for this ticker.
pub fn jobs_for_profile<'a>(jobs: &'a [JobRecord], profile: &str) -> Vec<&'a JobRecord> {
    jobs.iter()
        .filter(|job| match job.get_str("profile") {
            Some(owner) => owner.is_empty() || owner == profile,
            None => true,
        })
        .collect()
}

/// Pure due-job selection for one bound profile. Reuses `cron_runtime::due_occurrences` (and
/// therefore `plan_delivery`'s fail-closed gates) and returns the matching records in the
/// deterministic `(profile, id, due_ms)` order of that function.
pub fn select_due_jobs(
    jobs: &[JobRecord],
    now_ms: i64,
    grace_ms: i64,
    profile: &str,
) -> Vec<JobRecord> {
    let scoped: Vec<JobRecord> = jobs_for_profile(jobs, profile)
        .into_iter()
        .cloned()
        .collect();
    let due = crate::cron_runtime::due_occurrences(&scoped, now_ms, grace_ms);
    due.iter()
        .filter_map(|occurrence| {
            scoped
                .iter()
                .find(|job| job.id() == occurrence.job_id)
                .cloned()
        })
        .collect()
}

/// Build fail-closed admission facts for a tick from injected host facts only. An empty profile
/// or home, or an unheld lock, produces a verdict that refuses to open the store.
pub fn bound_admission_facts(
    profile_scope: &str,
    home: &str,
    lock_held: bool,
) -> TickAdmissionFacts {
    TickAdmissionFacts {
        profile_bound: !profile_scope.trim().is_empty(),
        bound_profile: profile_scope.to_string(),
        home: home.to_string(),
        home_matches_bound: true,
        lock_present: lock_held,
        lock_contended: false,
        headless: false,
        gateway_state: "ready".to_string(),
        has_agent_jobs: false,
        multiplex_active: false,
        other_gateway_owns_home: false,
        stale_code: false,
        estop_paused: false,
        can_dispatch: true,
        store_unwritable: false,
    }
}

/// The combined gate: admission is evaluated FIRST; a rejected tick never reaches a slot verdict,
/// and a non-claimable slot never reaches the sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchDecision {
    Fire,
    TickNotAdmitted(&'static str),
    SlotNotClaimable(&'static str),
}

/// Fold the two verdicts into one dispatch decision without side effects. This is the exact
/// ordering the live loop applies.
pub fn dispatch_decision(
    admission: &crate::gateway_cron_lifecycle::TickAdmissionVerdict,
    claim: &crate::gateway_cron_lifecycle::SlotClaimVerdict,
) -> DispatchDecision {
    if !admission.admit {
        return DispatchDecision::TickNotAdmitted(admission.decision);
    }
    if !claim.may_fire {
        return DispatchDecision::SlotNotClaimable(claim.decision);
    }
    DispatchDecision::Fire
}

/// Injected inputs the slot gate needs. Every field is a host fact; nothing here is read from the
/// environment or the filesystem.
#[derive(Debug, Clone, Copy)]
pub struct SlotFactInputs<'a> {
    pub machine_id: &'a str,
    pub now_ms: i64,
    pub completed: &'a [LedgerRow],
    pub in_flight: &'a HashSet<String>,
    pub catch_up_default: bool,
    pub store_unwritable: bool,
}

/// Derive `SlotClaimFacts` from one `DeliveryPlan` and its stored record. `advance_persisted` is
/// the host's promise that the store is writable and the claim call below persists the advance
/// before dispatch; it is never assumed when `store_unwritable` is set.
pub fn slot_facts_for_plan(
    record: &JobRecord,
    plan: &DeliveryPlan,
    inputs: SlotFactInputs<'_>,
) -> SlotClaimFacts {
    let pending = record.get("pending_slot").filter(|value| !value.is_null());
    let pending_by_this_machine = pending
        .and_then(|slot| slot.get("by"))
        .and_then(Json::as_str)
        .map(|by| by == inputs.machine_id)
        .unwrap_or(false);
    let pending_owner_live =
        pending.is_some_and(|slot| claim_is_live(Some(slot), inputs.now_ms, FIRE_CLAIM_TTL_MS));
    let exact_occurrence_id = plan.scheduled_instant.is_some();
    let completed_in_ledger = plan
        .scheduled_instant
        .as_deref()
        .map(|instant| completed_occurrence_seen(inputs.completed, &plan.job_id, instant))
        .unwrap_or(false);
    SlotClaimFacts {
        pending_slot_present: pending.is_some(),
        pending_owner_live,
        pending_by_this_machine,
        in_flight_here: inputs.in_flight.contains(&plan.job_id),
        completed_in_ledger,
        exact_occurrence_id,
        manual_run: plan.manual,
        recurring: matches!(record.schedule_kind(), Some("cron" | "interval")),
        advance_persisted: !inputs.store_unwritable,
        store_unwritable: inputs.store_unwritable,
        catch_up: job_catches_up(record, inputs.catch_up_default),
        within_grace: matches!(plan.lateness, "on_time" | "late"),
    }
}

/// Render one `DeliveryPlan` plus its (claimed) record as the `CronJob` handed to the sink.
///
/// The fired occurrence's canonical instant is carried in `next_run_ms` (epoch ms): re-render it
/// with `hermes_core::cron_store::format_iso(ms, 0)` when exact identity is needed. This keeps the
/// sink's public type (`CronJob`) free of a second occurrence-id field.
pub fn job_to_fire(record: &JobRecord, plan: &DeliveryPlan) -> CronJob {
    let schedule = match record.schedule_kind() {
        Some("cron") => record
            .schedule()
            .get("expr")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_string(),
        Some(kind) => kind.to_string(),
        None => String::new(),
    };
    let schedule_kind = match record.schedule_kind_enum() {
        Some(ScheduleKind::Once) => ScheduleKind::Once,
        Some(ScheduleKind::Interval) => ScheduleKind::Interval,
        Some(ScheduleKind::Cron) | None => ScheduleKind::Cron,
    };
    CronJob {
        id: plan.job_id.clone(),
        name: plan.name.clone(),
        schedule,
        schedule_kind,
        enabled: record.enabled(),
        timezone: record.timezone().map(str::to_string),
        last_run_ms: record.last_run_at().and_then(parse_iso).map(|i| i.epoch_ms),
        next_run_ms: plan
            .scheduled_instant
            .as_deref()
            .and_then(parse_iso)
            .map(|i| i.epoch_ms),
        delivery: record
            .get_str("deliver")
            .filter(|value| !value.trim().is_empty())
            .map(|value| vec![value.to_string()])
            .unwrap_or_default(),
        profile: record.get_str("profile").unwrap_or("").to_string(),
        state: record.get_str("state").unwrap_or("scheduled").to_string(),
        paused_at: record
            .get_str("paused_at")
            .and_then(parse_iso)
            .map(|i| i.epoch_ms),
        catch_up: record.catch_up(),
        grace_minutes: record.grace_minutes(),
    }
}

// --- Scheduler ------------------------------------------------------------------------------

static CLAIM_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_claim_token() -> String {
    format!(
        "rust-{}",
        CLAIM_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn system_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A live tokio cron ticker bound to one explicit profile scope.
///
/// All external facts have fail-closed defaults from [`CronScheduler::new`]: before the host
/// supplies a resolved home, a held lock and the other admission facts, every tick is refused
/// and the store is never opened.
pub struct CronScheduler {
    store: Arc<CronStore>,
    tick_interval: Duration,
    profile_scope: String,
    /// Injected per-home lock state. No filesystem read happens here.
    lock_held: bool,
    /// Host-injected admission facts (home, gateway state, dispatch health, ...).
    admission: TickAdmissionFacts,
    machine_id: String,
    profile_zone: String,
    grace_ms: i64,
    catch_up_default: bool,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    completed: Arc<dyn Fn() -> Vec<LedgerRow> + Send + Sync>,
    in_flight: Arc<dyn Fn() -> HashSet<String> + Send + Sync>,
}

impl CronScheduler {
    /// Bind the ticker to a store and an explicit profile scope. Nothing is read from env.
    pub fn new(store: Arc<CronStore>, tick_interval: Duration, profile_scope: String) -> Self {
        let admission = TickAdmissionFacts {
            profile_bound: !profile_scope.trim().is_empty(),
            bound_profile: profile_scope.clone(),
            ..TickAdmissionFacts::default()
        };
        // `home` stays empty: tick_admission refuses "home_literal" until the host binds it.
        Self {
            store,
            tick_interval,
            profile_scope,
            lock_held: false,
            admission,
            machine_id: "rust-backend".to_string(),
            profile_zone: "UTC".to_string(),
            grace_ms: MIN_GRACE_MS,
            catch_up_default: true,
            clock: Arc::new(system_clock_ms),
            completed: Arc::new(Vec::<LedgerRow>::new),
            in_flight: Arc::new(HashSet::<String>::new),
        }
    }

    /// Bind the resolved home (profile-aware on the host side). An empty or `~/.hermes`-literal
    /// home keeps the tick refused by `tick_admission`.
    pub fn with_home(mut self, home: impl Into<String>) -> Self {
        self.admission.home = home.into();
        self
    }

    /// Inject the per-home lock state. The host owns acquiring/releasing the real lock file.
    pub fn with_lock_held(mut self, lock_held: bool) -> Self {
        self.lock_held = lock_held;
        self
    }

    /// Replace the whole admission fact block (home, gateway state, drain/ESTOP flags, ...).
    /// The bound profile and lock state are still re-asserted from this scheduler at tick time.
    pub fn with_admission_facts(mut self, facts: TickAdmissionFacts) -> Self {
        self.admission = facts;
        self
    }

    pub fn with_machine_id(mut self, machine_id: impl Into<String>) -> Self {
        self.machine_id = machine_id.into();
        self
    }

    pub fn with_profile_zone(mut self, zone: impl Into<String>) -> Self {
        self.profile_zone = zone.into();
        self
    }

    pub fn with_grace_ms(mut self, grace_ms: i64) -> Self {
        self.grace_ms = grace_ms;
        self
    }

    pub fn with_catch_up_default(mut self, catch_up_default: bool) -> Self {
        self.catch_up_default = catch_up_default;
        self
    }

    /// Replace the wall clock (epoch ms). Host-owned seam; defaults to `SystemTime`.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Replace the completed-occurrence ledger source (host opens `executions.db`).
    pub fn with_completed(
        mut self,
        completed: impl Fn() -> Vec<LedgerRow> + Send + Sync + 'static,
    ) -> Self {
        self.completed = Arc::new(completed);
        self
    }

    /// Replace the in-flight run registry source (host runtime).
    pub fn with_in_flight(
        mut self,
        in_flight: impl Fn() -> HashSet<String> + Send + Sync + 'static,
    ) -> Self {
        self.in_flight = Arc::new(in_flight);
        self
    }

    pub fn profile_scope(&self) -> &str {
        &self.profile_scope
    }

    pub fn tick_interval(&self) -> Duration {
        self.tick_interval
    }

    /// Run forever on a `tokio::time::interval`. Missed ticks are skipped (no catch-up storm).
    pub async fn run<S: CronSink>(&self, sink: S) -> ! {
        let mut timer = tokio::time::interval(self.tick_interval);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            self.tick_once(&sink).await;
        }
    }

    /// Convenience: run with the fail-closed production sink (no delivery backend).
    pub async fn run_fail_closed(&self) -> ! {
        self.run(NoCronSink).await
    }

    /// Run exactly one admitted tick against `sink`. This is the public seam for hosts that own
    /// their own cancellable loop (see `gateway_cron_api::CronRuntime`): `run` never returns and
    /// therefore cannot be stopped. The full admission -> claim -> dispatch pipeline is shared.
    pub async fn tick<S: CronSink>(&self, sink: &S) {
        self.tick_once(sink).await;
    }

    /// One tick: admission -> pure evaluation -> per-slot claim verdict -> durable claim ->
    /// dispatch. The store lock is released before the sink is awaited.
    async fn tick_once<S: CronSink>(&self, sink: &S) {
        let now_ms = (self.clock)();
        let now_iso = format_iso(now_ms, 0);

        // Re-assert the explicit profile scope and injected lock state on every tick. No env.
        let mut facts = self.admission.clone();
        facts.profile_bound = !self.profile_scope.trim().is_empty();
        facts.bound_profile = self.profile_scope.clone();
        facts.lock_present = self.lock_held;
        let admission = tick_admission(&facts);
        if !admission.admit {
            // Fail closed: do not even open the store, never advance or deliver.
            return;
        }

        let completed = (self.completed)();
        let in_flight = (self.in_flight)();

        let to_fire: Vec<CronJob> = self.store.with(|store| {
            let jobs = match store.load(&now_iso) {
                Ok(jobs) => jobs,
                Err(error) => {
                    tracing::warn!(%error, "cron tick: store load failed; refusing this tick");
                    return Vec::new();
                }
            };
            let ctx = TickContext {
                now_ms,
                now_iso: now_iso.clone(),
                jobs: jobs.clone(),
                last_run: completed.clone(),
                profile: self.profile_scope.clone(),
                grace_ms: self.grace_ms,
                in_flight: in_flight.clone(),
            };
            let outcome = evaluate_tick(&ctx);
            let mut to_fire = Vec::new();
            for plan in outcome.plans {
                let Some(record) = jobs.iter().find(|job| job.id() == plan.job_id) else {
                    continue;
                };
                let slot_facts = slot_facts_for_plan(
                    record,
                    &plan,
                    SlotFactInputs {
                        machine_id: &self.machine_id,
                        now_ms,
                        completed: &completed,
                        in_flight: &in_flight,
                        catch_up_default: self.catch_up_default,
                        store_unwritable: self.admission.store_unwritable,
                    },
                );
                if !slot_claim_verdict(&slot_facts).may_fire {
                    continue;
                }
                // Mark the occurrence claimed BEFORE dispatch. claim_job_for_fire persists the
                // fire claim and advances next_run_at in one save; a crash mid-run cannot re-fire.
                let token = next_claim_token();
                let claimed = match store.claim_job_for_fire(
                    &plan.job_id,
                    &now_iso,
                    &self.machine_id,
                    &token,
                    &completed,
                    &self.profile_zone,
                ) {
                    Ok(Some(claimed)) => claimed,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(job_id = %plan.job_id, %error, "cron claim failed");
                        continue;
                    }
                };
                to_fire.push(job_to_fire(&claimed, &plan));
            }
            to_fire
        });

        // Dispatch outside the store lock. No retry: the slot was already consumed.
        for job in to_fire {
            let job_id = job.id.clone();
            if let Err(error) = sink.fire(job).await {
                tracing::warn!(job_id = %job_id, %error, "cron delivery refused fail-closed");
            }
        }
    }
}
