//! F8 secret scope — a pure, injected-facts state machine port of the
//! fail-closed decision path in `agent/secret_scope.py::get_secret`.
//!
//! The multiplexing gateway serves many profiles from one process. A profile's
//! credentials are installed in a context-local scope; a read with no scope
//! while multiplexing is active MUST fail closed (`UnscopedSecretError`) rather
//! than fall back to `os.environ`, which holds the launch profile's values.
//! Isolation is BETWEEN profiles, and children inherit the parent's scope via
//! `copy_context()` — represented here as the injected [`ScopeFacts`].
//!
//! # Purity contract
//!
//! No environment reads, no filesystem I/O, no clock, no threads, no real
//! secret values. Every fact (including the opaque key names and profile
//! stamps) is supplied by the caller. Nothing in this module can resolve a
//! credential from `os.environ`: there is no such code path to take.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Environment/file loading (`load_env_file`, `build_profile_secret_scope`),
//!   the `_GLOBAL_ENV_*` allowlist, `hermes_constants` home pinning, and the
//!   contextvar/Token mechanics stay Python-owned. The machine reports the
//!   decision and whether an injected key is present; it never produces a
//!   value (fixtures use opaque fact strings, never real secrets).
//! * Python's `get_secret` does NOT raise when a foreign-home scope is bound on
//!   a key *hit* — it returns the value from that mapping; `serves_routed_profile`
//!   only suppresses the `os.environ` fallback on a miss. The pure machine is
//!   strictly fail-closed: any read whose caller differs from the bound profile
//!   and is not an inherited child yields [`ScopeVerdict::CrossProfileDenied`].
//!   This strips the last path by which one profile's scope could serve another.
//! * A bound-scope miss under single-profile semantics is where Python would
//!   read `os.environ` (a `.env` overlay, not a blindfold). Since no env is
//!   modelled, that path is reported as [`ScopeVerdict::MultiplexInactive`]:
//!   "single-profile env fallback applies in Python; not modelled here".
//! * A child's `UnscopedSecretError` is a spawn-site bug, never grounds for an
//!   env fallback. [`child_scope`] copies the parent's facts so the child keeps
//!   the scope; a parent with no scope still yields `Unscoped` for its child.

/// All inputs to a scope decision, supplied by the embedding host as facts.
///
/// Every string is an opaque identifier (a profile stamp or a key name), never
/// a secret value. `None` for `bound_profile` means "no scope installed"
/// (Python `_bound_secrets() is None`); `caller_profile = None` means "no
/// explicit caller stamp" — the installed scope is then authoritative.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeFacts {
    /// Effective `is_multiplex_active()`: the process flag OR the contextvar.
    pub multiplex_active: bool,
    /// Profile whose secret mapping is installed (`profile_home` stamp).
    pub bound_profile: Option<String>,
    /// Profile the reading task serves, if stamped.
    pub caller_profile: Option<String>,
    /// Caller stamps whose inherited scope may be read (copy_context children).
    pub inherited_profiles: Vec<String>,
    /// Opaque key names the installed scope can satisfy; no values.
    pub available_keys: Vec<String>,
}

impl ScopeFacts {
    /// An unbound, single-profile, unscoped state.
    pub fn new() -> Self {
        Self::default()
    }
}

/// The four outcomes of scope resolution, in the order Python checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeVerdict {
    /// A scope is installed for this caller (or an inherited child). Its
    /// mapping is authoritative: a hit yields the value, a miss yields Python's
    /// `default`. Neither reads `os.environ`.
    Granted,
    /// Multiplexing is active and no scope is installed. Python raises
    /// `UnscopedSecretError` here; fail closed, never `os.getenv`.
    Unscoped,
    /// A scope is installed for a different profile and the caller did not
    /// inherit it. Never read another profile's scope, never fall back to env.
    CrossProfileDenied,
    /// No scope guard is armed (multiplexing inactive, or a bound-scope miss in
    /// single-profile mode). Python would take its `os.environ` path; the pure
    /// machine reports the mode and performs no env read.
    MultiplexInactive,
}

impl ScopeVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Unscoped => "unscoped",
            Self::CrossProfileDenied => "cross_profile_denied",
            Self::MultiplexInactive => "multiplex_inactive",
        }
    }
}

/// Is the requested opaque key present in the installed scope's fact set?
/// No scope installed means no key can be present.
pub fn scope_has_key(facts: &ScopeFacts, requested_key: &str) -> bool {
    facts.bound_profile.is_some()
        && facts
            .available_keys
            .iter()
            .any(|key| key.as_str() == requested_key)
}

fn scope_authorized(facts: &ScopeFacts, bound: &str) -> bool {
    match &facts.caller_profile {
        // No caller stamp: the installed scope is the active profile's.
        None => true,
        Some(caller) => {
            bound == caller.as_str()
                || facts
                    .inherited_profiles
                    .iter()
                    .any(|profile| profile.as_str() == caller.as_str())
        }
    }
}

/// Resolve the full decision: verdict plus whether the key was in the scope.
///
/// The boolean is `true` only on [`ScopeVerdict::Granted`] with a key hit; all
/// denied/unscoped/unmodelled paths report `false` so a caller can never treat
/// a foreign or absent scope as a source of key material.
pub fn resolve_key(facts: &ScopeFacts, requested_key: &str) -> (ScopeVerdict, bool) {
    if let Some(bound) = &facts.bound_profile {
        if !scope_authorized(facts, bound) {
            return (ScopeVerdict::CrossProfileDenied, false);
        }
        if scope_has_key(facts, requested_key) {
            return (ScopeVerdict::Granted, true);
        }
        // Bound-scope miss: under multiplex Python returns the caller's default
        // (never env); in single-profile mode it would read os.environ. The
        // pure machine reports the latter as the unmodelled path.
        if facts.multiplex_active {
            return (ScopeVerdict::Granted, false);
        }
        return (ScopeVerdict::MultiplexInactive, false);
    }
    // No scope installed: arm the fail-closed guard only when multiplexing is
    // active. There is deliberately no os.getenv branch on either path.
    if facts.multiplex_active {
        (ScopeVerdict::Unscoped, false)
    } else {
        (ScopeVerdict::MultiplexInactive, false)
    }
}

/// The verdict alone, for callers that only need the decision.
pub fn resolve_scope(facts: &ScopeFacts, requested_key: &str) -> ScopeVerdict {
    resolve_key(facts, requested_key).0
}

/// Pure transition for `set_multiplex_active(active)`: sets the deployment flag
/// and leaves the installed scope untouched. Python's companion home-pinning
/// side effect is deployment I/O and is not modelled here.
pub fn set_multiplex_active(state: &ScopeFacts, active: bool) -> ScopeFacts {
    let mut next = state.clone();
    next.multiplex_active = active;
    next
}

/// Pure transition for binding a profile's scope (Python `bind_profile_scope` /
/// `set_secret_scope`): installing a scope makes that profile the active caller
/// and replaces the whole mapping; any prior inherited authorization is
/// dropped so a foreign binding cannot inherit the previous profile's rights.
pub fn bind_profile(state: &ScopeFacts, profile: &str, keys: &[String]) -> ScopeFacts {
    let mut next = state.clone();
    next.bound_profile = Some(profile.to_string());
    next.caller_profile = Some(profile.to_string());
    next.inherited_profiles = Vec::new();
    next.available_keys = keys.to_vec();
    next
}

/// Pure `copy_context()` inheritance: a child keeps the parent's bound scope,
/// keys and multiplex flag, serves the parent's caller profile, and records
/// that caller as an inherited stamp. The child therefore keeps reading the
/// parent's scope (no spurious `UnscopedSecretError`) while a child stamped
/// with a different profile is denied as cross-profile.
pub fn child_scope(parent: &ScopeFacts) -> ScopeFacts {
    let mut child = parent.clone();
    let caller = parent
        .caller_profile
        .clone()
        .or_else(|| parent.bound_profile.clone());
    child.caller_profile = caller.clone();
    if let Some(caller) = caller {
        if !child.inherited_profiles.iter().any(|p| p == &caller) {
            child.inherited_profiles.push(caller);
        }
    }
    child
}
