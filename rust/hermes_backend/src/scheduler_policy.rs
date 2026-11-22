//! Pure scheduler preflight / authority / ownership / liveness decisions over injected facts.
//!
//! Rust port of the *decision cores* of four `cron/scheduler_*.py` siblings:
//!
//! * [`preflight_verdict`] — `cron/scheduler_preflight.py::_cron_preflight_enabled` and
//!   `_preflight_job_config` (the fixed provider-key → skills → delivery gate order, first
//!   non-empty reason wins, fail-open when the check raises). The three leaf checks do real I/O
//!   (auth resolution, `skill_view`, gateway config), so their *results* are injected as facts.
//! * [`authority_verdict`] / [`may_lift_pause`] — `cron/scheduler_authority.py`: the admission
//!   authority of `run_canonical_job` (`CronExecutionUnknown` on an identity conflict) and
//!   `reconcile_pending` (a live firer owns the row, `missing`/`unknown` recovery states, terminal
//!   receipts), plus the `_pause_identity` / `_lift_pause` pause-release gate.
//! * [`ownership_verdict`] / [`claim_owner_is_dead`] / [`record_serves_profile`] —
//!   `cron/scheduler_ownership.py`: `owns_cron_tick_for`, `live_gateway_ticking`, the
//!   `_claim_owner_is_dead` stamp parser and the `record_serves_profile` served-set check.
//! * [`liveness_classify`] — `cron/scheduler_liveness.py`: the two edges of injected idle time
//!   used by `_inactivity_watchdog_loop` (`idle >= limit` fires) and `ExecutionProgressStamper.tick`
//!   (`idle >= cadence` stops stamping).
//!
//! This module is deliberately a **pure decision layer**: no threads, sleeps, clocks, environment,
//! filesystem, network, database or sends. Path resolution, PID liveness, host identity and the
//! three I/O-bound preflight checks are all injected facts. A real Rust scheduler must bind the
//! owning profile scope before collecting those facts (see `gateway/AGENTS.md` § Profile scope).
//!
//! Fixtures: `migration/fixtures/scheduler_policy.json` (generator
//! `migration/gen_scheduler_policy_fixtures.py`).

/// The recovery status of an admitted fire, from `cron.recover`'s `state['status']`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecoveryStatus {
    /// No admission journal exists yet: this worker may submit a new fire.
    #[default]
    NoJournal,
    /// The owner holds no admission — a definite non-admission.
    Missing,
    /// Admitted and queued; observe it through the recovered receipt.
    Queued,
    /// Admitted and started; observe it through the recovered receipt.
    Started,
    /// A verified terminal receipt is available.
    Terminal,
    /// The owner could not prove admission; never re-execute automatically.
    Unknown,
}

impl RecoveryStatus {
    /// Stable machine-readable status string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoJournal => "no_journal",
            Self::Missing => "missing",
            Self::Queued => "queued",
            Self::Started => "started",
            Self::Terminal => "terminal",
            Self::Unknown => "unknown",
        }
    }
}

/// The exact pause a recovery uncertainty caused (`scheduler_authority._pause_identity`).
///
/// `None` means `_pause_identity` returned `True` (there was no pause to identify).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauseIdentity {
    pub paused_at: Option<String>,
    pub reason: Option<String>,
}

/// Every external fact the four decisions read. No field is derived from the environment.
#[derive(Debug, Clone, Default)]
pub struct SchedulerFacts {
    // --- preflight (cron/scheduler_preflight.py) --------------------------------------------
    /// `_cron_preflight_enabled(cfg)`: preflight is on unless `cron.preflight` is literally false.
    pub preflight_enabled: bool,
    /// Injected `_preflight_check_provider_key` result (`None` = check passed / failed open).
    pub provider_key_reason: Option<String>,
    /// Injected `_preflight_check_skills` result.
    pub skills_reason: Option<String>,
    /// Injected `_preflight_check_delivery` result.
    pub delivery_reason: Option<String>,

    // --- authority (cron/scheduler_authority.py) --------------------------------------------
    /// `journal.exists()` for this fire's admission journal.
    pub journal_exists: bool,
    /// `record['params'] == params` for an existing journal (a mismatch is an identity conflict).
    pub journal_params_match: bool,
    /// `execution_owner_live(request_id, job_id)` — the firer still owns the ledger row.
    pub firer_owner_live: bool,
    /// `state['status']` from `cron.recover`.
    pub recovery_status: RecoveryStatus,
    /// `_pause_identity` of the pause recorded on this fire's journal, if any.
    pub recorded_pause: Option<PauseIdentity>,
    /// The job's current `state`, compared by `_lift_pause`.
    pub job_state: String,
    /// The job's current `paused_at`, compared by `_lift_pause`.
    pub job_paused_at: Option<String>,
    /// The job's current `paused_reason`, compared by `_lift_pause`.
    pub job_paused_reason: Option<String>,

    // --- ownership (cron/scheduler_ownership.py) --------------------------------------------
    /// `gateway.status.owns_gateway_runtime_lock()` — this process is the host gateway.
    pub is_host_gateway: bool,
    /// `serves_profile(home)` — this process's cron ticker ticks this home.
    pub serves_home: bool,
    /// `gateway.status.is_gateway_runtime_lock_active()`.
    pub runtime_lock_active: bool,
    /// `get_running_pid(cleanup_stale=False)` and the status record's `pid`.
    pub holder_pid: Option<i64>,
    pub record_pid: Option<i64>,
    /// `gateway.status.runtime_status_is_stale(record)`.
    pub record_stale: bool,
    /// The path-dependent part of `record_serves_profile`: does the record's home name this home?
    /// (Python resolves this with `_same_hermes_home`; injected here so no path/env read happens.)
    pub record_home_matches_target: bool,
    /// The runtime-status record's `served_profiles` list (empty when absent or not a list).
    pub served_profiles: Vec<String>,
    /// `_profile_label_for_home(home)` — the label a served-set entry must contain.
    pub target_profile_label: Option<String>,
    /// The claim's `by` stamp (`host:pid[:token]`), if any.
    pub claim_owner: Option<String>,
    /// `socket.gethostname()` — injected so no host fact is read here.
    pub this_host: String,
    /// `gateway.status._pid_exists(pid)` for the claim owner's pid.
    pub claim_owner_pid_live: bool,

    // --- liveness (cron/scheduler_liveness.py) ----------------------------------------------
    /// Idle seconds after `AwakeIdleMeter.measure` (host sleep already removed).
    pub measured_idle_s: f64,
    /// `_cron_inactivity_seconds()` watchdog limit; `0.0` means unlimited.
    pub watchdog_limit_s: f64,
    /// `ExecutionProgressStamper` cadence (`every_seconds`); `0.0` disables stamping.
    pub stamp_every_s: f64,
    /// The run's `future_done()` — a finished run is never interrupted by the watchdog.
    pub future_done: bool,
    /// The watchdog/stamper stop event — a stopped watcher never fires.
    pub stopped: bool,
}

/// Which preflight gate produced a blocking reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightCheck {
    ProviderKey,
    Skills,
    Delivery,
}

impl PreflightCheck {
    /// The Python helper's diagnostic name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderKey => "provider_key",
            Self::Skills => "skills",
            Self::Delivery => "delivery",
        }
    }
}

/// The pure pre-dispatch verdict, mirroring `_preflight_or_block` + `_preflight_job_config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightVerdict {
    /// Preflight passes (or is disabled): the job may run.
    Allow,
    /// `cron.preflight` is false — the checks are deferred, not failed.
    Defer,
    /// An affirmative misconfiguration verdict: refuse before any LLM call (`blocked_config`).
    Skip {
        check: PreflightCheck,
        reason: String,
    },
}

impl PreflightVerdict {
    /// Stable machine-readable verdict string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Defer => "defer",
            Self::Skip { .. } => "skip",
        }
    }
}

/// Decide pre-dispatch admissibility.
///
/// `_cron_preflight_enabled` is checked first: when off, `_preflight_or_block` never calls
/// `_preflight_job_config`, so no gate can block ([`PreflightVerdict::Defer`]). Otherwise the
/// first non-empty reason in the real gate order (provider key, skills, delivery) blocks;
/// `_preflight_job_config`'s `if reason:` treats an empty string as a pass.
pub fn preflight_verdict(facts: &SchedulerFacts) -> PreflightVerdict {
    if !facts.preflight_enabled {
        return PreflightVerdict::Defer;
    }
    for (check, reason) in [
        (PreflightCheck::ProviderKey, &facts.provider_key_reason),
        (PreflightCheck::Skills, &facts.skills_reason),
        (PreflightCheck::Delivery, &facts.delivery_reason),
    ] {
        let Some(reason) = reason else {
            continue;
        };
        if reason.is_empty() {
            continue;
        }
        return PreflightVerdict::Skip {
            check,
            reason: reason.clone(),
        };
    }
    PreflightVerdict::Allow
}

/// The fire-admission authority verdict, mirroring `run_canonical_job` / `reconcile_pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityVerdict {
    /// This worker may submit, observe or book the fire.
    Act,
    /// A live firer still owns the row — acting now would duplicate its side effects.
    Defer,
    /// `CronExecutionUnknown`: an identity conflict or unproven admission; never book as failed
    /// or re-fire.
    Unknown,
}

impl AuthorityVerdict {
    /// Stable machine-readable verdict string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Act => "act",
            Self::Defer => "defer",
            Self::Unknown => "unknown",
        }
    }
}

/// Decide whether this worker may act on a fire, from injected admission facts.
///
/// Faithful to the real control flow: an existing journal whose params differ is a
/// `CronExecutionUnknown` identity conflict; a live firer is left alone; without a journal a new
/// fire is submitted; with one, `missing` books a definite non-admission, `queued`/`started`/
/// `terminal` receipts are observed, and `unknown` stays unproven.
pub fn authority_verdict(facts: &SchedulerFacts) -> AuthorityVerdict {
    if facts.journal_exists && !facts.journal_params_match {
        return AuthorityVerdict::Unknown;
    }
    if facts.firer_owner_live {
        return AuthorityVerdict::Defer;
    }
    match facts.recovery_status {
        RecoveryStatus::NoJournal
        | RecoveryStatus::Missing
        | RecoveryStatus::Queued
        | RecoveryStatus::Started
        | RecoveryStatus::Terminal => AuthorityVerdict::Act,
        RecoveryStatus::Unknown => AuthorityVerdict::Unknown,
    }
}

/// Whether a terminal receipt may lift the recorded pause (`scheduler_authority._lift_pause`).
///
/// A verified receipt resolves the uncertainty only when the job is still held by *exactly* that
/// pause — an operator's own pause/resume is never touched.
pub fn may_lift_pause(facts: &SchedulerFacts) -> bool {
    let Some(pause) = &facts.recorded_pause else {
        return false;
    };
    facts.job_state == "paused"
        && facts.job_paused_at == pause.paused_at
        && facts.job_paused_reason == pause.reason
}

/// The ownership verdict, mirroring `owns_cron_tick_for` / `live_gateway_ticking` and the
/// `_claim_owner_is_dead` lease-steal gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipVerdict {
    /// This process is the host gateway AND ticks this home — act as owner.
    Own,
    /// Another live host gateway ticks this home — stand down, never steal.
    OtherLive,
    /// The claim owner is on this host and provably gone — the lease may be stolen.
    Steal,
    /// Ownership or death is unproven — fail closed and wait.
    Wait,
}

impl OwnershipVerdict {
    /// Stable machine-readable verdict string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::OtherLive => "other_live",
            Self::Steal => "steal",
            Self::Wait => "wait",
        }
    }
}

/// Port of `scheduler_ownership._claim_owner_is_dead`: only a proven local death shortens a claim.
///
/// `by` is stamped `host:pid[:token]`; a foreign host, a non-numeric pid, an absent claim or a
/// liveness-probe failure (injected as `owner_pid_live = true`) all answer `false`.
pub fn claim_owner_is_dead(
    claim_owner: Option<&str>,
    this_host: &str,
    owner_pid_live: bool,
) -> bool {
    let Some(owner) = claim_owner else {
        return false;
    };
    let parts: Vec<&str> = owner.split(':').collect();
    if parts.len() < 2 || parts[1].is_empty() {
        return false;
    }
    if !parts[1].bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if parts[0] != this_host {
        return false;
    }
    !owner_pid_live
}

/// Port of `scheduler_ownership.record_serves_profile` with its path helpers injected.
///
/// A record that names this home is authoritative; otherwise the home's profile label must appear
/// in the published `served_profiles` set. A non-dict record, a missing served list and an
/// unlabelled home all fail closed.
pub fn record_serves_profile(
    record_home_matches_target: bool,
    served_profiles: &[String],
    target_profile_label: Option<&str>,
) -> bool {
    if record_home_matches_target {
        return true;
    }
    let Some(label) = target_profile_label else {
        return false;
    };
    served_profiles.iter().any(|served| served == label)
}

/// Decide cron ownership for a home from injected facts.
///
/// `Own` is `owns_cron_tick_for` (host gateway lock AND ticked home). `OtherLive` is
/// `live_gateway_ticking` (not our lock, an active lock whose holder pid matches its fresh status
/// record, and that record's served set covers the home). `Steal` is a proven-dead local claim
/// owner. Every unproven case is `Wait` — "ownership claims are certainties, never guesses".
pub fn ownership_verdict(facts: &SchedulerFacts) -> OwnershipVerdict {
    if facts.is_host_gateway && facts.serves_home {
        return OwnershipVerdict::Own;
    }
    let holder_matches = facts
        .holder_pid
        .zip(facts.record_pid)
        .is_some_and(|(holder, record)| holder == record);
    if !facts.is_host_gateway
        && facts.runtime_lock_active
        && holder_matches
        && !facts.record_stale
        && record_serves_profile(
            facts.record_home_matches_target,
            &facts.served_profiles,
            facts.target_profile_label.as_deref(),
        )
    {
        return OwnershipVerdict::OtherLive;
    }
    if claim_owner_is_dead(
        facts.claim_owner.as_deref(),
        &facts.this_host,
        facts.claim_owner_pid_live,
    ) {
        return OwnershipVerdict::Steal;
    }
    OwnershipVerdict::Wait
}

/// Liveness class from injected idle time, mirroring the two edges of `scheduler_liveness.py`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessClass {
    /// Idle below the stamping cadence: progress stamps keep the run live.
    Alive,
    /// Idle past the stamping cadence but below the watchdog limit: stamps stop, ledger goes quiet.
    Stalled,
    /// Idle past the watchdog limit: `_inactivity_watchdog_loop` fires and interrupts the run.
    Dead,
}

impl LivenessClass {
    /// Stable machine-readable class string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::Stalled => "stalled",
            Self::Dead => "dead",
        }
    }
}

/// Classify a running job as alive / stalled / dead without clocks, events or a thread.
///
/// A finished run (`future_done`) or a stopped watcher is never interrupted (`Alive`). A zero
/// watchdog limit means unlimited (`_cron_inactivity_seconds`), so no `Dead` verdict is possible.
/// The watchdog threshold is checked before the stamping cadence, matching the larger limit.
pub fn liveness_classify(facts: &SchedulerFacts) -> LivenessClass {
    if facts.future_done || facts.stopped {
        return LivenessClass::Alive;
    }
    if facts.watchdog_limit_s > 0.0 && facts.measured_idle_s >= facts.watchdog_limit_s {
        return LivenessClass::Dead;
    }
    if facts.stamp_every_s > 0.0 && facts.measured_idle_s >= facts.stamp_every_s {
        return LivenessClass::Stalled;
    }
    LivenessClass::Alive
}
