//! F8 gateway multiplexing — pure route / profile-selection / isolation decisions.
//!
//! Ported by inspection from the REAL pure helpers (no API is invented):
//!
//! * `hermes_cli/gateway_runtime_multiplex.py`:
//!   `multiplexer_root_for`, `implied_host_root`, `multiplexer_serves_home`.
//! * `hermes_cli/gateway_multiplex_mode.py`:
//!   `host_serves_named_profile`, `settled_explicit_flag`.
//! * `hermes_cli/profiles.py::normalize_profile_name`.
//!
//! Every fact is injected via [`MultiplexFacts`]; this module never reads the
//! environment, filesystem, clock, network or any process global. In particular
//! the explicit multiplex flag is a fact about the DEFAULT home's config — it is
//! never inferred from `os.environ`, which under multiplex holds the launch
//! profile's values (HX002/HX004/HX005).
//!
//! # Isolation invariant
//!
//! [`cross_profile_allowed`] is `multiplexer_serves_home(home) is not None`: the
//! default host may serve/deliver into a named profile ONLY when the host's own
//! boot policy says it serves that home. A `gateway.standalone: true` secondary,
//! an unserved profile, or a home that is not a named profile is denied — so a
//! launch-profile default can never leak into (or deliver as) another profile.
//!
//! # PARTIAL — what stays Python-owned
//!
//! Path derivation (`named_profile_home`, `home.parent.parent`), config/env reads
//! (`explicit_multiplex_flag`, `profile_is_standalone`) and the `gateway_state.json`
//! read (`read_runtime_status`) are impure leaves. The embedding host supplies
//! their results as facts; nothing here performs those reads.

/// All inputs to a multiplex decision, supplied by the embedding host as facts.
///
/// No field is derived from a process global. `route_root` is the result of
/// `multiplexer_root_for(home)` (an opaque path string), not something recomputed
/// here, so cross-platform path handling stays outside this pure layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiplexFacts {
    /// `multiplexer_root_for(home)`: `Some(root)` when *home* is a named profile
    /// under a multiplexer root, `None` otherwise (also the `root == home` guard).
    pub route_root: Option<String>,
    /// `profile_is_standalone(home)` — the secondary's `gateway.standalone: true`.
    /// The default profile is never standalone; that is guaranteed by the host.
    pub home_standalone: bool,
    /// `explicit_multiplex_flag(default_home)` from the DEFAULT home's config only.
    /// `None` = unset or the retired `false` (boot settles it like unset);
    /// `Some(true)` = an explicit, final opt-in.
    pub explicit_multiplex_flag: Option<bool>,
    /// Recorded `served_profiles` from `gateway_state.json`. `None` = no valid
    /// record (missing file or a non-list value in Python); `Some(list)` = the
    /// recorded served set.
    pub recorded_served_profiles: Option<Vec<String>>,
    /// `home.name`, used for normalized membership in the recorded served set.
    pub home_name: String,
}

impl MultiplexFacts {
    /// An empty fact bundle; every decision fails closed (no route, no delivery).
    pub fn new() -> Self {
        Self::default()
    }
}

/// The outcome vocabulary of the multiplex routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiplexVerdict {
    /// `multiplexer_root_for(home)` returned `None`: not a named profile.
    NotNamedProfile,
    /// `host_serves_named_profile` is `False`: a standalone secondary opts out;
    /// no multiplexer (default or otherwise) serves this home.
    StandaloneOptOut,
    /// Explicit `true` on the default settles the boot verdict: the host serves
    /// this home (`multiplexer_serves_home` resolves a root without a record).
    ServedByHost,
    /// Verdict unset/retired-false; the home was found in the recorded
    /// `served_profiles` set (`multiplexer_serves_home` resolves a root).
    RecordedServed,
    /// Verdict unset/retired-false; no valid record or the home was not in the
    /// recorded served set (`multiplexer_serves_home` returns `None`).
    RecordedNotServed,
}

impl MultiplexVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotNamedProfile => "not_named_profile",
            Self::StandaloneOptOut => "standalone_opt_out",
            Self::ServedByHost => "served_by_host",
            Self::RecordedServed => "recorded_served",
            Self::RecordedNotServed => "recorded_not_served",
        }
    }

    /// Does this verdict mean a multiplexer actually serves the home?
    pub fn serves(self) -> bool {
        matches!(self, Self::ServedByHost | Self::RecordedServed)
    }
}

/// Pure `gateway_multiplex_mode::settled_explicit_flag`: an explicit `true` is
/// final; the retired `false` and an unset value settle exactly like unset.
pub fn settled_explicit_flag(value: Option<bool>) -> Option<bool> {
    match value {
        Some(true) => Some(true),
        _ => None,
    }
}

/// Pure `profiles::normalize_profile_name`: strip; `default` matched
/// case-insensitively; every other name lowercased. An empty/blank name fails
/// closed (Python raises `ValueError`; there is no valid route for it).
pub fn normalize_multiplex_name(name: &str) -> Option<String> {
    let stripped = name.trim();
    if stripped.is_empty() {
        return None;
    }
    let lower = stripped.to_lowercase();
    if lower == "default" {
        return Some("default".to_string());
    }
    Some(lower)
}

/// Pure `gateway_multiplex_mode::host_serves_named_profile`:
/// `Some(false)` for a standalone secondary, else [`settled_explicit_flag`].
pub fn host_serves_named_profile(facts: &MultiplexFacts) -> Option<bool> {
    if facts.home_standalone {
        return Some(false);
    }
    settled_explicit_flag(facts.explicit_multiplex_flag)
}

/// The normalized recorded-served-set membership test from
/// `multiplexer_serves_home` (`normalize_profile_name(home.name) in names`).
fn recorded_serves(facts: &MultiplexFacts) -> bool {
    let Some(served) = &facts.recorded_served_profiles else {
        return false;
    };
    let Some(name) = normalize_multiplex_name(&facts.home_name) else {
        return false;
    };
    served
        .iter()
        .filter_map(|entry| normalize_multiplex_name(entry))
        .any(|candidate| candidate == name)
}

/// Route verdict with its reason — the full outcome of
/// `gateway_runtime_multiplex::multiplexer_serves_home(home)` over injected facts.
pub fn route_verdict(facts: &MultiplexFacts) -> MultiplexVerdict {
    if facts.route_root.is_none() {
        return MultiplexVerdict::NotNamedProfile;
    }
    match host_serves_named_profile(facts) {
        Some(false) => MultiplexVerdict::StandaloneOptOut,
        Some(true) => MultiplexVerdict::ServedByHost,
        None => {
            if recorded_serves(facts) {
                MultiplexVerdict::RecordedServed
            } else {
                MultiplexVerdict::RecordedNotServed
            }
        }
    }
}

/// The root whose multiplexer serves this home — the return value of
/// `multiplexer_serves_home` (a root path or `None`). This is the route a client
/// must start when no gateway currently runs.
pub fn route_root(facts: &MultiplexFacts) -> Option<&str> {
    if route_verdict(facts).serves() {
        facts.route_root.as_deref()
    } else {
        None
    }
}

/// Pure `gateway_runtime_multiplex::implied_host_root(home)`:
/// the root whose gateway must serve a named profile when nothing records a
/// verdict. A standalone secondary (`host_serves_named_profile is False`) returns
/// `None` — it keeps its own daemon and is never folded into the default host;
/// any other verdict (including the unsettled `None`) implies the root. The
/// recorded served set is deliberately not consulted by this helper.
pub fn profile_for_route(facts: &MultiplexFacts) -> Option<&str> {
    facts.route_root.as_ref()?;
    if host_serves_named_profile(facts) == Some(false) {
        return None;
    }
    facts.route_root.as_deref()
}

/// Isolation verdict: may the default host multiplexer serve/deliver into this
/// home? True only when `multiplexer_serves_home` resolves a root. A standalone
/// secondary, an unserved profile, or a non-named home is denied — no
/// default-profile leak and no cross-profile delivery.
pub fn cross_profile_allowed(facts: &MultiplexFacts) -> bool {
    route_verdict(facts).serves()
}
