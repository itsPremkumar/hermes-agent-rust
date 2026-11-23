//! Pure adaptive-startup progress decisions over injected facts.
//!
//! Rust port of the *decision cores* in `hermes_cli/gateway_runtime_progress.py`:
//!
//! * [`ProgressCheck::Init`] — `StartRunway.__init__`: the `math.isfinite(timeout) and
//!   timeout > 0` gate, then the `deadline = now + timeout` / `cap = now +
//!   max(timeout, MAX_ADAPTIVE_TIMEOUT)` setup.
//! * [`ProgressCheck::Extend`] — `StartRunway.extend`: the sampling gate (`not adaptive`,
//!   nothing-to-wait-on, throttle) and the per-window progress classification that decides
//!   whether a pending gateway start's deadline moves forward.
//!
//! The two side-effecting helpers the real module calls — `_starting_owner_pid` (runtime lock
//! + PID record + process table) and `_cpu_seconds` (psutil) — are **injected facts** here.
//!
//! So are the monotonic clock, the previous sample time, the current deadline/cap and the open
//! window. This module is deliberately a pure decision layer: no threads, clock, environment,
//! filesystem, network, sockets or processes. In particular it never infers process identity
//! from argv or an ambient env var — a real caller binds the owning profile scope before
//! collecting the owner facts (see `gateway/AGENTS.md` § Profile scope).
//!
//! Naming note: the Python module exposes no functions named `progress_verdict`, `should_report`
//! or `progress_copy`. These are Rust-side renderings of the real control flow above:
//! [`progress_verdict`] classifies `extend`, [`should_report`] is the exact early-return gate
//! that decides whether `extend` takes a progress sample, and [`progress_copy`] renders the
//! verdict's stable machine copy (the same Rust-side rendering convention as
//! `gateway_tickets::TicketVerdict::as_str`).
//!
//! Fixtures: `migration/fixtures/gateway_progress.json` (generator
//! `migration/gen_gateway_progress_fixtures.py`).

/// `gateway_runtime_progress.MAX_ADAPTIVE_TIMEOUT` — hard ceiling on adaptive waiting.
pub const MAX_ADAPTIVE_TIMEOUT: f64 = 300.0;
/// `gateway_runtime_progress.PROGRESS_WINDOW_S` — CPU sampling window.
pub const PROGRESS_WINDOW_S: f64 = 15.0;
/// `gateway_runtime_progress._MIN_CPU_PER_WINDOW_S` — CPU accrued per window to count as progress.
pub const MIN_CPU_PER_WINDOW_S: f64 = 0.1;
/// `gateway_runtime_progress._LEAD_S` (`PROGRESS_WINDOW_S + 5.0`) — how far ahead a progressing
/// start keeps the deadline.
pub const LEAD_S: f64 = PROGRESS_WINDOW_S + 5.0;
/// `gateway_runtime_progress._SAMPLE_EVERY_S` — minimum age of a sample before another is due.
pub const SAMPLE_EVERY_S: f64 = 1.0;

/// Which `StartRunway` decision a [`ProgressFacts`] bundle feeds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProgressCheck {
    /// `StartRunway.__init__` validation and deadline/cap setup.
    #[default]
    Init,
    /// `StartRunway.extend` sampling gate and progress classification.
    Extend,
}

/// `StartRunway._window`: `(owner pid, when, cpu)` captured at the window's start.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProgressWindow {
    pub pid: i64,
    pub when: f64,
    pub cpu: f64,
}

/// Every external fact the two decisions read. No field is derived from the environment, a
/// clock, a filesystem, a process table, argv or a socket.
#[derive(Debug, Clone, Default)]
pub struct ProgressFacts {
    pub check: ProgressCheck,

    // --- `StartRunway.__init__` ---------------------------------------------------------------
    /// Whether the constructor received `timeout is None` (adaptive) vs an explicit value (hard).
    pub adaptive: bool,
    /// The resolved timeout (`default` when adaptive, else the explicit value). When
    /// `timeout_special` selected `inf`/`nan` in the generator this is the non-special stand-in.
    pub timeout: f64,

    // --- `StartRunway.extend` -----------------------------------------------------------------
    pub now: f64,
    pub sampled: f64,
    pub deadline: f64,
    pub cap: f64,
    /// `bool(homes)` — whether the caller is awaiting any start.
    pub has_homes: bool,
    /// `child is not None` — whether the caller spawned a child to await.
    pub has_child: bool,
    /// Injected `_starting_owner_pid(homes, child)`.
    pub owner_pid: Option<i64>,
    /// Injected `_cpu_seconds(owner_pid)` (`None` = gone / AccessDenied / no evidence).
    pub cpu_seconds: Option<f64>,
    /// The window before this `extend` call.
    pub window: Option<ProgressWindow>,
}

/// The real outcome vocabulary of the ported helpers.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressVerdict {
    /// `__init__` accepted the timeout: `(deadline, cap)` were set.
    Ready { deadline: f64, cap: f64 },
    /// `__init__` refused a non-finite or non-positive timeout (Python raises `ValueError`).
    InvalidTimeout,
    /// `extend`: explicit timeout — a hard deadline, never sampled or extended.
    HardDeadline,
    /// `extend`: no homes and no child — nothing to wait on, not a sample.
    NothingToWaitOn,
    /// `extend`: sample too recent and deadline not yet due — throttle, no sample taken.
    Throttled,
    /// `extend`: no owner, unreadable CPU, no window, or a new owner — fresh window, no claim.
    FreshWindow,
    /// `extend`: owner stable, window not elapsed yet — keep the deadline.
    Waiting,
    /// `extend`: window elapsed with enough CPU — deadline moved to `new_deadline`.
    Progressing { new_deadline: f64 },
    /// `extend`: window elapsed without enough CPU — deadline unchanged, window reset.
    Stalled,
}

impl ProgressVerdict {
    /// Stable machine-readable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ready { .. } => "ready",
            Self::InvalidTimeout => "invalid_timeout",
            Self::HardDeadline => "hard_deadline",
            Self::NothingToWaitOn => "nothing_to_wait_on",
            Self::Throttled => "throttled",
            Self::FreshWindow => "fresh_window",
            Self::Waiting => "waiting",
            Self::Progressing { .. } => "progressing",
            Self::Stalled => "stalled",
        }
    }
}

/// The `extend` sampling gate: `not self._adaptive or (not homes and child is None) or
/// throttled` returns the deadline without taking a progress sample. A deadline that is due is
/// never throttled.
pub fn should_report(facts: &ProgressFacts) -> bool {
    if !facts.adaptive {
        return false;
    }
    if !facts.has_homes && !facts.has_child {
        return false;
    }
    let throttled = facts.now - facts.sampled < SAMPLE_EVERY_S && facts.now < facts.deadline;
    !throttled
}

/// Port of `StartRunway.__init__` + `StartRunway.extend`, selected by [`ProgressFacts::check`].
pub fn progress_verdict(facts: &ProgressFacts) -> ProgressVerdict {
    match facts.check {
        ProgressCheck::Init => init_verdict(facts),
        ProgressCheck::Extend => extend_verdict(facts),
    }
}

/// `StartRunway.__init__`: `if not math.isfinite(timeout) or timeout <= 0: raise ValueError`
/// followed by `deadline = now + timeout`, `cap = now + max(timeout, MAX_ADAPTIVE_TIMEOUT)`.
fn init_verdict(facts: &ProgressFacts) -> ProgressVerdict {
    if !facts.timeout.is_finite() || facts.timeout <= 0.0 {
        return ProgressVerdict::InvalidTimeout;
    }
    ProgressVerdict::Ready {
        deadline: facts.now + facts.timeout,
        cap: facts.now + facts.timeout.max(MAX_ADAPTIVE_TIMEOUT),
    }
}

/// `StartRunway.extend` classification over injected facts, preserving the real check order.
fn extend_verdict(facts: &ProgressFacts) -> ProgressVerdict {
    if !should_report(facts) {
        return match (facts.adaptive, facts.has_homes || facts.has_child) {
            (false, _) => ProgressVerdict::HardDeadline,
            (true, false) => ProgressVerdict::NothingToWaitOn,
            (true, true) => ProgressVerdict::Throttled,
        };
    }

    // `cpu = _cpu_seconds(pid) if pid is not None else None`; a missing reading, missing window
    // or a new owner opens a fresh window and claims nothing.
    let (Some(pid), Some(cpu), Some(window)) = (facts.owner_pid, facts.cpu_seconds, facts.window)
    else {
        return ProgressVerdict::FreshWindow;
    };
    if window.pid != pid {
        return ProgressVerdict::FreshWindow;
    }
    if facts.now - window.when < PROGRESS_WINDOW_S {
        return ProgressVerdict::Waiting;
    }
    if cpu - window.cpu >= MIN_CPU_PER_WINDOW_S {
        let new_deadline = facts.cap.min(facts.deadline.max(facts.now + LEAD_S));
        ProgressVerdict::Progressing { new_deadline }
    } else {
        ProgressVerdict::Stalled
    }
}

/// Rust-side rendering of the verdict's stable machine copy. The Python module exposes no
/// human-facing copy function; this mirrors `TicketVerdict::as_str` in `gateway_tickets.rs`.
pub fn progress_copy(facts: &ProgressFacts) -> String {
    progress_verdict(facts).as_str().to_string()
}
