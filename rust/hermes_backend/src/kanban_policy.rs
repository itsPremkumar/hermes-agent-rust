//! F8 Kanban **pure policy core**: board/task eligibility, ownership/reclaim and resume
//! decisions over injected facts.
//!
//! Rust port of the decision cores of three pinned Python siblings:
//!
//! * [`board_arg_verdict`] / [`board_switch_verdict`] / [`normalize_board_slug`] —
//!   `hermes_cli/kanban_boards.py::_board_slug_arg` / `_cmd_boards_switch` and
//!   `hermes_cli/kanban_db.py::_normalize_board_slug`. The board is the hard boundary: a slug
//!   names exactly one board, an archived board has a tombstone and is never switched to.
//! * [`owner_reclaim_paused`] / [`owner_attempt_provably_over`] / [`bound_interpreter_gone`] /
//!   [`owner_reclaim_blocked`] / [`owner_reclaim_blocked_after_kill`] —
//!   `hermes_cli/kanban_owner_recovery.py`. These are canonical admission fences: missing or
//!   ambiguous evidence always pauses the generic reclaim paths. Worker liveness is the
//!   `(worker_pid, started_at)` fingerprint, never a bare PID, so a recycled number cannot end
//!   an attempt.
//! * [`resume_verdict`] / [`dispatcher_owned_run`] / [`resume_refusal_message`] —
//!   `hermes_cli/kanban_resume_guard.py::kanban_resume_refusal` / `_dispatcher_owned_run`. A
//!   worker transcript may only resume when the dispatcher still owns the task; it fails open for
//!   every store that cannot classify, and a positive provenance match always refuses.
//!
//! This module is deliberately a **pure decision layer**: no threads, sleeps, clocks, environment,
//! filesystem, network, database or sends. Board existence, process liveness, birth fingerprints,
//! the clock, the store's provenance answer and the dispatcher env are all injected facts. A real
//! Rust caller must bind the owning profile scope before collecting them (see `cron/AGENTS.md`).
//!
//! Fixtures: `migration/fixtures/kanban_policy.json` (generator
//! `migration/gen_kanban_policy_fixtures.py`).

/// The marker a dispatcher wrote when it spawned a worker but could not verify its start time.
/// A live pid carrying this fingerprint keeps the claim (`kanban_db_dispatch.py`).
pub const UNVERIFIED_WORKER_FINGERPRINT: &str = "unverified";
/// Default `kanban_db.DEFAULT_CLAIM_HEARTBEAT_MAX_STALE_SECONDS` (one hour).
pub const DEFAULT_CLAIM_HEARTBEAT_MAX_STALE_SECONDS: i64 = 60 * 60;

/// Every external fact the Kanban decisions read. No field is derived from the environment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KanbanFacts {
    // --- board (hermes_cli/kanban_boards.py / kanban_db.py) ---------------------------------
    /// `args.slug` for the board subcommand.
    pub slug: Option<String>,
    /// `_board_slug_arg`'s `must_exist` flag (create/switch pass `False`, rename pass `True`).
    pub must_exist: bool,
    /// `kanban_db.board_exists(normed)`.
    pub board_exists: bool,
    /// `kanban_db.read_board_metadata(normed).get("archived")` — a tombstone board.
    pub board_archived: bool,

    // --- owner receipt / canonical admission ------------------------------------------------
    /// `_owner_receipt` found a parsed `owner_admitted` payload for the current run.
    pub has_owner_receipt: bool,
    /// `admission.status` from the owner ledger (`terminal`/`queued`/`unknown`/`started`/...).
    pub admission_status: Option<String>,
    /// `admission.outcome` from the owner ledger (`interrupted`/`completed`/...).
    pub admission_outcome: Option<String>,
    /// `receipt['pid']` — the owner process number (a bare number is never enough).
    pub receipt_pid: Option<i64>,
    /// `receipt['birth']` — the owner's recorded start-time fingerprint.
    pub receipt_birth: Option<f64>,
    /// `worker_birth(psutil.Process(receipt['pid']))` at decision time.
    pub receipt_current_birth: Option<f64>,
    /// `kanban_db._pid_alive(receipt_pid)` (zombie-aware).
    pub receipt_pid_alive: bool,

    // --- worker_lost event (owner_attempt_note) --------------------------------------------
    /// The newest `worker_lost` run event's `reason`, if the run recorded one.
    pub worker_lost_reason: Option<String>,

    // --- worker_bound event -----------------------------------------------------------------
    /// The current run wrote a `worker_bound` event.
    pub has_worker_bound: bool,
    /// The bound interpreter's pid and start-time fingerprint.
    pub bound_pid: Option<i64>,
    pub bound_started_at: Option<String>,
    /// `_pid_alive(bound_pid)`.
    pub bound_pid_alive: bool,
    /// The interpreter's current `(pid, started_at)` fingerprint (or the live process' birth).
    pub bound_current_fingerprint: Option<String>,
    /// The bound event's `claim_lock`, compared to the task's current lock by the exit-code rule.
    pub bound_claim_lock: Option<String>,

    // --- task row / claim -------------------------------------------------------------------
    /// `tasks.claim_lock` — `None` renders as Python's `"None"` in `reclaim_error`.
    pub claim_lock: Option<String>,
    /// `tasks.claim_expires` as epoch seconds.
    pub claim_expires: Option<i64>,
    /// `tasks.worker_pid` and `tasks.worker_started_at` (the spawn fingerprint).
    pub worker_pid: Option<i64>,
    pub worker_started_at: Option<String>,
    pub worker_pid_alive: bool,
    pub worker_current_fingerprint: Option<String>,
    /// The newest `spawned` run event's pid / fingerprint / liveness.
    pub spawned_pid: Option<i64>,
    pub spawned_started_at: Option<String>,
    pub spawned_pid_alive: bool,
    pub spawned_current_fingerprint: Option<String>,
    /// `tasks.last_heartbeat_at` as epoch seconds.
    pub last_heartbeat_at: Option<i64>,
    /// `int(time.time())` — injected, never read from a clock here.
    pub now: i64,
    /// The stale-heartbeat TTL applied to a lapsed claim.
    pub claim_heartbeat_max_stale_s: i64,
    /// `_host_local_lock(claim_lock)`: only this host's claims may be judged.
    pub host_local_lock: bool,

    // --- reclaim path context ---------------------------------------------------------------
    /// `owner_reclaim_blocked(..., crash_sweep=True)` — the crash sweep owns bound interpreters.
    pub crash_sweep: bool,
    /// `owner_reclaim_blocked_after_kill`'s `signalled` flag: signalling a bound interpreter
    /// takes it down too, so a live-but-about-to-die interpreter must not keep the claim.
    pub signalled: bool,

    // --- managed_run_exit_code --------------------------------------------------------------
    /// The newest `worker_result` event's fields.
    pub worker_result_exit_code: Option<i32>,
    pub worker_result_pid: Option<i64>,
    pub worker_result_claim_lock: Option<String>,

    // --- resume guard (hermes_cli/kanban_resume_guard.py) -----------------------------------
    /// The session id being resumed; empty means "no resume target".
    pub session_id: String,
    /// The `HERMES_KANBAN_TASK` session env value (`None` = unset).
    pub dispatcher_task_env: Option<String>,
    /// The store can classify provenance (has `is_kanban_owned_session` or a persistence handle).
    pub probe_available: bool,
    /// The provenance probe raised (deliberate fail-open boundary).
    pub probe_raises: bool,
    /// The store's strict answer. Only `Some(true)` is a positive match.
    pub session_kanban_owned: Option<bool>,
}

/// Outcome of `kanban_db._normalize_board_slug`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlugVerdict {
    /// The lower-cased, stripped, validated slug.
    Valid(String),
    /// Empty after stripping (invalid for a named board action).
    Empty,
    /// Failed the `^[a-z0-9][a-z0-9\\-_]{0,63}$` check.
    Invalid,
}

impl SlugVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Valid(_) => "valid",
            Self::Empty => "empty",
            Self::Invalid => "invalid",
        }
    }
}

/// Port of `kanban_db._normalize_board_slug`: lower + strip, then validate the slug grammar.
/// The regex is expressed as a byte check so no dependency is added.
pub fn normalize_board_slug(slug: Option<&str>) -> SlugVerdict {
    let Some(raw) = slug else {
        return SlugVerdict::Empty;
    };
    let normalized = raw.trim().to_lowercase();
    if normalized.is_empty() {
        return SlugVerdict::Empty;
    }
    let bytes = normalized.as_bytes();
    if bytes.len() > 64 || !bytes[0].is_ascii_alphanumeric() {
        return SlugVerdict::Invalid;
    }
    if bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        SlugVerdict::Valid(normalized)
    } else {
        SlugVerdict::Invalid
    }
}

/// The `(slug, rc)` decision of `_board_slug_arg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardArgVerdict {
    /// `(normed, 0)` — the action may proceed against this board.
    Use,
    /// `(None, 2)` — the slug failed validation or is required but empty.
    Invalid,
    /// `(None, 2)` — a slug is required and none was given.
    Required,
    /// `(None, 1)` — `must_exist` and the named board is absent.
    Missing,
}

impl BoardArgVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Use => "use",
            Self::Invalid => "invalid",
            Self::Required => "required",
            Self::Missing => "missing",
        }
    }
}

/// The return code `_err` produced for each refusal (`_err` defaults to 1).
pub fn board_arg_rc(verdict: BoardArgVerdict) -> i32 {
    match verdict {
        BoardArgVerdict::Use => 0,
        BoardArgVerdict::Invalid | BoardArgVerdict::Required => 2,
        BoardArgVerdict::Missing => 1,
    }
}

/// The outcome of `_cmd_boards_switch` after its slug argument has been accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardSwitchVerdict {
    /// The slug was empty or invalid: `_board_slug_arg` returned `(None, 2)`.
    BadSlug,
    /// The board is live: `set_current_board` is called and the action returns 0.
    Allowed,
    /// An archived board has a tombstone `board.json`; pinning `current` at a dead slug (#43243).
    Archived,
    /// The board vanished between argument validation and the switch.
    Missing,
}

impl BoardSwitchVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadSlug => "bad_slug",
            Self::Allowed => "allowed",
            Self::Archived => "archived",
            Self::Missing => "missing",
        }
    }
}

/// The return code `_cmd_boards_switch` produced for each outcome.
pub fn board_switch_rc(verdict: BoardSwitchVerdict) -> i32 {
    match verdict {
        BoardSwitchVerdict::BadSlug => 2,
        BoardSwitchVerdict::Allowed => 0,
        BoardSwitchVerdict::Archived | BoardSwitchVerdict::Missing => 1,
    }
}

/// The two-level owner reclaim gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReclaimVerdict {
    /// A reclaim path may act on the task.
    Allowed,
    /// A canonical admission may still be in flight: leave the task alone.
    Blocked,
}

impl ReclaimVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Blocked => "blocked",
        }
    }
}

/// Why `kanban_resume_refusal` allowed a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeAllowReason {
    /// No session id was supplied.
    NoSession,
    /// The process itself holds `HERMES_KANBAN_TASK` (the supervised continuation).
    DispatcherOwned,
    /// The store cannot classify kanban provenance at all.
    NoClassifier,
    /// The provenance probe failed (deliberate fail-open boundary).
    ProbeError,
    /// The store answered anything other than the strict `True`.
    NotKanbanOwned,
}

impl ResumeAllowReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::DispatcherOwned => "dispatcher_owned",
            Self::NoClassifier => "no_classifier",
            Self::ProbeError => "probe_error",
            Self::NotKanbanOwned => "not_kanban_owned",
        }
    }
}

/// The decision of `kanban_resume_refusal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeVerdict {
    /// The resume may proceed; the reason names which fail-open / exemption branch applied.
    Allow(ResumeAllowReason),
    /// A Kanban worker transcript would become a write-capable ordinary session.
    Refuse { message: String },
}

impl ResumeVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow(_) => "allow",
            Self::Refuse { .. } => "refuse",
        }
    }
}

/// The umbrella decision returned by every top-level port in this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KanbanVerdict {
    BoardArg(BoardArgVerdict),
    BoardSwitch(BoardSwitchVerdict),
    Reclaim(ReclaimVerdict),
    Resume(ResumeVerdict),
}

impl KanbanVerdict {
    /// Stable machine-readable decision label (the inner verdict's own spelling, matching the
    /// recorded Python-side vocabulary).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BoardArg(v) => v.as_str(),
            Self::BoardSwitch(v) => v.as_str(),
            Self::Reclaim(v) => v.as_str(),
            Self::Resume(v) => v.as_str(),
        }
    }
}

/// Port of `_board_slug_arg`: the `(slug, rc)` decision for a `boards` subcommand.
pub fn board_arg_verdict(facts: &KanbanFacts) -> KanbanVerdict {
    let verdict = match normalize_board_slug(facts.slug.as_deref()) {
        SlugVerdict::Invalid => BoardArgVerdict::Invalid,
        SlugVerdict::Empty if facts.must_exist => BoardArgVerdict::Missing,
        SlugVerdict::Empty => BoardArgVerdict::Required,
        SlugVerdict::Valid(_) => {
            if facts.must_exist && !facts.board_exists {
                BoardArgVerdict::Missing
            } else {
                BoardArgVerdict::Use
            }
        }
    };
    KanbanVerdict::BoardArg(verdict)
}

/// Port of `_cmd_boards_switch` after its slug argument validated.
pub fn board_switch_verdict(facts: &KanbanFacts) -> KanbanVerdict {
    match board_arg_verdict(facts) {
        KanbanVerdict::BoardArg(BoardArgVerdict::Use) => {}
        KanbanVerdict::BoardArg(BoardArgVerdict::Missing) => {
            return KanbanVerdict::BoardSwitch(BoardSwitchVerdict::Missing);
        }
        // An invalid or empty slug is a `(None, 2)` argument error, not a board state.
        _ => return KanbanVerdict::BoardSwitch(BoardSwitchVerdict::BadSlug),
    }
    let verdict = if !facts.board_exists {
        BoardSwitchVerdict::Missing
    } else if facts.board_archived {
        BoardSwitchVerdict::Archived
    } else {
        BoardSwitchVerdict::Allowed
    };
    KanbanVerdict::BoardSwitch(verdict)
}

/// Port of `kanban_db_dispatch._pid_recycled`: a live pid is not the fingerprinted worker.
///
/// `started_at == None` (legacy row) is never recycled; the `unverified` marker always is; a
/// string fingerprint is compared to the injected current one. A pid we cannot fingerprint is
/// foreign, so signalling it would hit a stranger.
pub fn pid_recycled(
    pid: Option<i64>,
    started_at: Option<&str>,
    current_fingerprint: Option<&str>,
) -> bool {
    if started_at.is_none() || pid.is_none_or(|value| value == 0) {
        return false;
    }
    let fingerprint = started_at.unwrap_or_default();
    if fingerprint == UNVERIFIED_WORKER_FINGERPRINT {
        return true;
    }
    match current_fingerprint {
        Some(current) => current != fingerprint,
        None => true,
    }
}

/// Port of `kanban_db_dispatch._worker_alive`: liveness is `(pid, started_at)`, not bare PID.
pub fn worker_alive(
    pid: Option<i64>,
    started_at: Option<&str>,
    pid_alive: bool,
    current_fingerprint: Option<&str>,
) -> bool {
    if !pid_alive {
        return false;
    }
    if started_at == Some(UNVERIFIED_WORKER_FINGERPRINT) {
        return true;
    }
    !pid_recycled(pid, started_at, current_fingerprint)
}

/// Whether the current owner receipt names a process whose birth no longer matches.
///
/// A missing pid, a missing recorded birth or an unreadable current birth is an exception in the
/// Python `try`, which it treats as "still paused" — i.e. `true` here.
fn owner_birth_changed(facts: &KanbanFacts) -> bool {
    match (
        facts.receipt_pid,
        facts.receipt_birth,
        facts.receipt_current_birth,
    ) {
        (Some(_), Some(recorded), Some(current)) => recorded != current,
        _ => true,
    }
}

/// Port of `kanban_owner_recovery.owner_reclaim_paused`.
///
/// A missing receipt (a plain dispatcher worker) is unambiguous and never pauses. A settlement
/// that may still be in flight (`queued`/`unknown`), an unreadable admission, or an owner whose
/// `(pid, birth)` changed all pause the generic reclaim paths. A `terminal` admission pauses only
/// when its outcome is `interrupted`.
pub fn owner_reclaim_paused(facts: &KanbanFacts) -> bool {
    if !facts.has_owner_receipt {
        return false;
    }
    match facts.admission_status.as_deref() {
        None => true,
        Some("terminal") => facts.admission_outcome.as_deref() == Some("interrupted"),
        Some("queued") | Some("unknown") => true,
        Some(_) => owner_birth_changed(facts),
    }
}

/// Port of `kanban_owner_recovery._owner_process_gone`.
///
/// An absent pid (or an exited zombie) is proof of death; a live pid whose recorded `birth`
/// differs is a recycled number and is also proof. A live pid we cannot compare is never proof.
pub fn owner_process_gone(facts: &KanbanFacts) -> bool {
    if facts.receipt_pid.is_none() {
        return false;
    }
    if !facts.receipt_pid_alive {
        return true;
    }
    match (facts.receipt_birth, facts.receipt_current_birth) {
        (Some(recorded), Some(current)) => recorded != current,
        _ => false,
    }
}

/// Every worker pid recorded for the current run, with its `(pid, started_at)` liveness.
fn run_workers_live(facts: &KanbanFacts) -> (bool, usize) {
    let mut count = 0usize;
    for (pid, fingerprint, alive, current) in [
        (
            facts.worker_pid,
            facts.worker_started_at.as_deref(),
            facts.worker_pid_alive,
            facts.worker_current_fingerprint.as_deref(),
        ),
        (
            facts.spawned_pid,
            facts.spawned_started_at.as_deref(),
            facts.spawned_pid_alive,
            facts.spawned_current_fingerprint.as_deref(),
        ),
        (
            facts.bound_pid,
            facts.bound_started_at.as_deref(),
            facts.bound_pid_alive,
            facts.bound_current_fingerprint.as_deref(),
        ),
    ] {
        if pid.is_none_or(|value| value == 0) {
            continue;
        }
        count += 1;
        if worker_alive(pid, fingerprint, alive, current) {
            return (true, count);
        }
    }
    (false, count)
}

/// Port of `kanban_owner_recovery.bound_interpreter_gone`.
pub fn bound_interpreter_gone(facts: &KanbanFacts) -> bool {
    if !facts.has_worker_bound {
        return false;
    }
    !worker_alive(
        facts.bound_pid,
        facts.bound_started_at.as_deref(),
        facts.bound_pid_alive,
        facts.bound_current_fingerprint.as_deref(),
    )
}

/// Port of `kanban_owner_recovery.owner_attempt_provably_over`.
///
/// Missing evidence is never proof: no receipt, a bound interpreter (the crash sweep's to book),
/// a foreign-host claim, any live `(pid, started_at)` worker, a live claim or a fresh heartbeat all
/// keep the pause. Only a settled admission with recorded dead pids, or a lapsed claim with no
/// recent heartbeat and a settled admission or a dead owner, proves the attempt is over.
pub fn owner_attempt_provably_over(facts: &KanbanFacts) -> bool {
    if facts.has_worker_bound || !facts.has_owner_receipt || !facts.host_local_lock {
        return false;
    }
    let (any_live, pid_count) = run_workers_live(facts);
    if any_live {
        return false;
    }
    let settled = facts.admission_status.as_deref() == Some("terminal");
    if settled && pid_count > 0 {
        return true;
    }
    let expires = facts.claim_expires.unwrap_or(i64::MAX);
    if expires >= facts.now {
        return false;
    }
    if let Some(heartbeat) = facts.last_heartbeat_at {
        if facts.now - heartbeat <= facts.claim_heartbeat_max_stale_s {
            return false;
        }
    }
    settled || (pid_count > 0 && owner_process_gone(facts))
}

/// Port of `kanban_owner_recovery.owner_reclaim_blocked`.
pub fn owner_reclaim_blocked(facts: &KanbanFacts) -> KanbanVerdict {
    let blocked = owner_reclaim_paused(facts)
        && !(facts.crash_sweep && bound_interpreter_gone(facts))
        && !owner_attempt_provably_over(facts);
    KanbanVerdict::Reclaim(if blocked {
        ReclaimVerdict::Blocked
    } else {
        ReclaimVerdict::Allowed
    })
}

/// Port of `kanban_owner_recovery.owner_reclaim_blocked_after_kill`: the under-lock re-check
/// passes `signalled` as `crash_sweep`, because a local signal takes the bound interpreter down.
pub fn owner_reclaim_blocked_after_kill(facts: &KanbanFacts) -> KanbanVerdict {
    let mut rechecked = facts.clone();
    rechecked.crash_sweep = facts.signalled;
    owner_reclaim_blocked(&rechecked)
}

/// Port of `kanban_owner_recovery.owner_attempt_note` (the one clause naming how the attempt
/// ended), or an empty string when the owner recorded nothing.
pub fn owner_attempt_note(facts: &KanbanFacts) -> String {
    if let Some(reason) = facts.worker_lost_reason.as_deref() {
        if !reason.is_empty() {
            let clipped: String = reason.chars().take(80).collect();
            return format!("managed worker lost: {clipped}");
        }
    }
    if !facts.has_owner_receipt {
        return String::new();
    }
    if facts.admission_status.as_deref() == Some("terminal") {
        let outcome = facts
            .admission_outcome
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or("terminal");
        return format!("owner admission settled {outcome}");
    }
    String::new()
}

/// Port of `kanban_owner_recovery.reclaim_error`: a stale-lock booking names the owner's own
/// record of how the attempt ended when it has one.
pub fn reclaim_error(facts: &KanbanFacts) -> String {
    let lock = facts.claim_lock.as_deref().unwrap_or("None");
    let note = owner_attempt_note(facts);
    if note.is_empty() {
        format!("stale_lock={lock}")
    } else {
        format!("stale_lock={lock} [{note}]")
    }
}

/// Port of `kanban_owner_recovery.managed_run_exit_code`: the authority's `worker_result` speaks
/// for the current run only under the same claim and from a pid of this run.
pub fn managed_run_exit_code(facts: &KanbanFacts) -> Option<i32> {
    let exit_code = facts.worker_result_exit_code?;
    if facts.worker_result_claim_lock.as_deref() != facts.claim_lock.as_deref() {
        return None;
    }
    let result_pid = facts.worker_result_pid?;
    let mut pids = vec![facts.worker_pid?];
    if facts.bound_claim_lock.as_deref() == facts.claim_lock.as_deref() {
        if let Some(pid) = facts.bound_pid {
            pids.push(pid);
        }
    }
    pids.contains(&result_pid).then_some(exit_code)
}

/// Port of `kanban_resume_guard._dispatcher_owned_run`: a non-empty `HERMES_KANBAN_TASK` env is
/// the dispatcher's ownership grant, so the run is the one supervised continuation allowed to
/// resume a worker transcript.
pub fn dispatcher_owned_run(task_env: Option<&str>) -> bool {
    task_env.is_some_and(|value| !value.trim().is_empty())
}

/// The English `cli.resume.kanban_owned` catalog message, formatted with the session id.
/// The catalog layer is injected by the caller; this is the pure formatting of its one variant.
pub fn resume_refusal_message(session_id: &str) -> String {
    format!(
        concat!(
            "⛔ Session {session_id} is a Kanban worker transcript. Resuming it here would create a writer ",
            "the Kanban board cannot observe or supervise — retry or unblock the card on the board ",
            "instead, so the dispatcher owns the next run."
        ),
        session_id = session_id
    )
}

/// Port of `kanban_resume_refusal`: human-readable refusal when a Kanban-owned session would be
/// resumed as an ordinary write-capable session, or `None` when the resume may proceed.
///
/// It fails open only for a store that cannot classify at all (a probe error must never block an
/// ordinary session). A positive kanban-provenance match always refuses; every other store answer
/// is treated as unclassified.
pub fn resume_verdict(facts: &KanbanFacts) -> KanbanVerdict {
    let allow = if facts.session_id.is_empty() {
        Some(ResumeAllowReason::NoSession)
    } else if dispatcher_owned_run(facts.dispatcher_task_env.as_deref()) {
        Some(ResumeAllowReason::DispatcherOwned)
    } else if !facts.probe_available {
        Some(ResumeAllowReason::NoClassifier)
    } else if facts.probe_raises {
        Some(ResumeAllowReason::ProbeError)
    } else if facts.session_kanban_owned != Some(true) {
        Some(ResumeAllowReason::NotKanbanOwned)
    } else {
        None
    };
    match allow {
        Some(reason) => KanbanVerdict::Resume(ResumeVerdict::Allow(reason)),
        None => KanbanVerdict::Resume(ResumeVerdict::Refuse {
            message: resume_refusal_message(&facts.session_id),
        }),
    }
}
