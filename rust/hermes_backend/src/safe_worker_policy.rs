//! F8 safe-worker policy — pure validation / eligibility / read decisions.
//!
//! PARTIAL by design: this module freezes only the pure decision surface of
//! `agent/safe_worker_policy.py` (historically `hermes_cli/env_loader.py` — see
//! `hermes_agent/compat/required_names.py`). That module is a one-shot,
//! process-global binding of an immutable worker snapshot, not a sandbox and not
//! a public launch switch. It contains **no** subprocess-spawn, environment
//! scrubbing or secret handling helper: those live in its *consumers*
//! (`agent/managed_worker.py`, `cron/scheduler_worker_env.py`) and stay
//! Python-owned. This crate reports only what those pure decisions would be.
//!
//! Honest mapping to the real helpers (all side effects are injected facts):
//! * `bind_verdict` mirrors `_bind_safe_worker_policy`, `_bind_worker_config`
//!   and `_bind`: the boolean-field guard, the "a bypass needs one flag" guard,
//!   the config-object guard, the `json.dumps(..., allow_nan=False)` guard, the
//!   one-shot `_policy is not None` guard and the `_RUNTIME_IMPORTS ∩ sys.modules`
//!   guard — in the exact source order. The lock, `os.getpid()`, `sys.modules`
//!   and the config payload are injected; nothing is read or emitted here.
//! * `current_policy_verdict` mirrors `_current_policy`'s fork guard
//!   (`_policy.pid != os.getpid()` → RuntimeError). Both pids are injected.
//! * `safe_worker_enabled` mirrors `safe_worker_enabled()` plus its
//!   `_current_policy()` fork guard: a cross-fork policy is unreadable and
//!   therefore reports disabled (fail closed) rather than leaking parent state.
//! * `has_config_snapshot` mirrors `worker_config_snapshot() is not None`, with
//!   the same fork guard. The config payload is opaque and never returned.
//!
//! Python's dynamic type checks are modelled with injected `FlagValue` /
//! `ConfigShape` facts so the real TypeError branches remain representable in
//! Rust's type system. No new dependency, no `unwrap`/`expect` in production
//! paths. Fixtures: `migration/gen_safe_worker_policy_fixtures.py`; replay:
//! `rust/hermes_backend/tests/safe_worker_policy_parity.rs`.

#![forbid(unsafe_code)]

/// The real `_RUNTIME_IMPORTS` set. A bind attempted after any of these modules
/// is in `sys.modules` is refused by `_bind`.
pub const RUNTIME_IMPORTS: &[&str] = &[
    "run_agent",
    "model_tools",
    "hermes_cli.config",
    "hermes_cli.env_loader",
    "hermes_cli.plugins",
    "providers",
    "agent.agent_init",
];

/// Which real entry point requested the bind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindKind {
    /// `_bind_safe_worker_policy` — troubleshooting/bypass worker; applies the
    /// flag guards and stores `ignore_user_config=True`.
    Bypass,
    /// `_bind_worker_config` — ordinary managed worker; stores `(False, False)`
    /// and never inspects the flags.
    Ordinary,
}

impl BindKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bypass => "bypass",
            Self::Ordinary => "ordinary",
        }
    }
}

/// A flag with its Python runtime type preserved, so `type(x) is not bool` is
/// representable. `_bind_worker_config` never inspects these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagValue {
    Bool(bool),
    NonBool,
}

/// `type(config) is dict` — the only config shape `_bind` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigShape {
    Object,
    NonObject,
}

/// Every input to the four decisions. Numeric pids are injected integers; no
/// clock, process, environment, filesystem, network or secret value is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerFacts {
    pub bind_kind: BindKind,
    pub requested_safe_mode: FlagValue,
    pub requested_ignore_user_config: FlagValue,
    pub config_shape: ConfigShape,
    /// Whether `json.dumps(config, allow_nan=False)` succeeds (false models a
    /// NaN/Infinity float in the injected config → Python ValueError).
    pub config_serializable: bool,
    /// `_policy is not None` at bind time.
    pub policy_already_bound: bool,
    /// Module names present in the injected `sys.modules` view. Only members of
    /// [`RUNTIME_IMPORTS`] block a bind; unrelated names are inert.
    pub imported_runtime_modules: Vec<String>,

    /// `_policy is not None` at read time.
    pub policy_in_effect: bool,
    /// `safe_mode` stored in the bound policy record.
    pub policy_safe_mode: bool,
    /// `_policy.pid` stored in the bound policy record.
    pub policy_pid: i64,
    /// Injected `os.getpid()` at read time.
    pub current_pid: i64,
}

/// Stable names for every Python outcome. The first two are accepted binds;
/// `Readable` is the non-error `_current_policy()` outcome; the rest are the
/// real TypeError / ValueError / RuntimeError branches, never invented states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerVerdict {
    BoundOrdinary,
    BoundBypass,
    Readable,
    InvalidFlagType,
    InvalidConfigType,
    NonFiniteConfig,
    BypassNeedsFlag,
    AlreadyBound,
    RuntimeImportsPresent,
    CrossFork,
}

impl WorkerVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BoundOrdinary => "bound_ordinary",
            Self::BoundBypass => "bound_bypass",
            Self::Readable => "readable",
            Self::InvalidFlagType => "invalid_flag_type",
            Self::InvalidConfigType => "invalid_config_type",
            Self::NonFiniteConfig => "non_finite_config",
            Self::BypassNeedsFlag => "bypass_needs_flag",
            Self::AlreadyBound => "already_bound",
            Self::RuntimeImportsPresent => "runtime_imports_present",
            Self::CrossFork => "cross_fork",
        }
    }

    /// True for an accepted bind or a successful read; false for every error.
    pub fn is_allowed(self) -> bool {
        matches!(
            self,
            Self::BoundOrdinary | Self::BoundBypass | Self::Readable
        )
    }
}

fn bool_value(value: FlagValue) -> bool {
    matches!(value, FlagValue::Bool(true))
}

fn is_typed_bool(value: FlagValue) -> bool {
    matches!(value, FlagValue::Bool(_))
}

/// Pure port of the `_bind*` guards, in the source's exact order.
pub fn bind_verdict(facts: &WorkerFacts) -> WorkerVerdict {
    if facts.bind_kind == BindKind::Bypass {
        let typed_safe = is_typed_bool(facts.requested_safe_mode);
        let typed_ignore = is_typed_bool(facts.requested_ignore_user_config);
        if !typed_safe || !typed_ignore {
            return WorkerVerdict::InvalidFlagType;
        }
        let safe = bool_value(facts.requested_safe_mode);
        let ignore = bool_value(facts.requested_ignore_user_config);
        if !(safe || ignore) {
            return WorkerVerdict::BypassNeedsFlag;
        }
    }
    if facts.config_shape != ConfigShape::Object {
        return WorkerVerdict::InvalidConfigType;
    }
    if !facts.config_serializable {
        return WorkerVerdict::NonFiniteConfig;
    }
    if facts.policy_already_bound {
        return WorkerVerdict::AlreadyBound;
    }
    if facts
        .imported_runtime_modules
        .iter()
        .any(|name| RUNTIME_IMPORTS.contains(&name.as_str()))
    {
        return WorkerVerdict::RuntimeImportsPresent;
    }
    match facts.bind_kind {
        BindKind::Ordinary => WorkerVerdict::BoundOrdinary,
        BindKind::Bypass => WorkerVerdict::BoundBypass,
    }
}

/// Pure port of `_current_policy()`: the only failure is a cross-fork record.
pub fn current_policy_verdict(facts: &WorkerFacts) -> WorkerVerdict {
    if facts.policy_in_effect && facts.policy_pid != facts.current_pid {
        WorkerVerdict::CrossFork
    } else {
        WorkerVerdict::Readable
    }
}

/// `safe_worker_enabled()` with its `_current_policy()` fork guard folded in.
/// A cross-fork record is unreadable, so this fails closed to `false`.
pub fn safe_worker_enabled(facts: &WorkerFacts) -> bool {
    current_policy_verdict(facts) == WorkerVerdict::Readable
        && facts.policy_in_effect
        && facts.policy_safe_mode
}

/// `worker_config_snapshot() is not None` with the same fork guard. The config
/// payload itself is injected and never read or emitted by this crate.
pub fn has_config_snapshot(facts: &WorkerFacts) -> bool {
    current_policy_verdict(facts) == WorkerVerdict::Readable && facts.policy_in_effect
}
