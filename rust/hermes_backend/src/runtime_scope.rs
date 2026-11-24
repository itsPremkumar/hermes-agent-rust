//! F8 runtime scope — pure scope-binding and guard decisions.
//!
//! Source of truth: `agent/runtime_scope.py`. That module is the one place that
//! turns a `Scope` into profile state, and most of it is deliberately
//! side-effectful (a `ContextVar`, `hermes_home_key`'s filesystem resolve,
//! `.env` loading, terminal-policy construction). No filesystem, environment,
//! clock, network, thread or real-secret access exists here: every observation
//! is supplied as an injected [`ScopeFacts`] value.
//!
//! Honest mapping to the real helpers:
//! * [`same_home`] mirrors `_same_home`: equality of two `hermes_home_key`
//!   results. The normalization (`expanduser` / `resolve` / `normcase`) is
//!   performed by `hermes_constants.hermes_home_key` in Python and is injected
//!   here as an opaque key — nothing is resolved or statted in this crate.
//! * [`identity`] mirrors `_identity`: the exact five-field tuple
//!   `(tenant, agent, actor, owner, can_administer)` compared by the guard.
//!   Turn-only fields (session, turn, fence) are deliberately NOT part of it,
//!   so two turns of the same scope compare equal.
//! * [`refuse_inside_hosted`] mirrors the decision core of
//!   `_refuse_inside_hosted`: an unbound or local scope allows the change; a
//!   hosted scope allows it only when the `unless` scope has the same
//!   five-field identity (a turn of itself), otherwise it is refused.
//! * [`scope_for_profile`] mirrors `scope_for_profile`: after the guard,
//!   re-enter the bound scope when its home matches, else bind a fresh local
//!   scope for the requested home.
//! * [`legacy_switch`] mirrors `legacy_switch`: pass through when nothing is
//!   bound or the call names the bound profile, refuse inside a hosted scope,
//!   otherwise bind a whole new local scope. `get_process_hermes_home()` (an
//!   env read) is injected as the target key.
//! * [`owns_bound_scope`] mirrors `owns_bound_scope`: the requested home must
//!   be non-null, a scope must be bound and local, and its home must match.
//! * [`bind_scope_selection`] mirrors the pure part of `bind_state`: its
//!   `unless=scope` guard, the "keep the current hosted turn" selection, and
//!   the `home() is None` branch (a hosted scope binds no home, secrets or
//!   terminal policy). Secret hydration and terminal-policy construction are
//!   side effects and stay Python-owned.
//! * [`claim_fence`] mirrors `claim_fence`: the `(owner_epoch, generation)`
//!   pair from a claimed `session_admissions` row. Python's `Fence` validates
//!   both ints as positive; the pure port reports rejection as `None` instead
//!   of raising, so no caller has to panic on bad injected data.
//!
//! The mutating context managers (`bind_state`, `bind_turn`,
//! `bind_profile_scope`, `bind_terminal_policy`) are context-state changes and
//! are intentionally not ported. Fixtures: `migration/gen_runtime_scope_fixtures.py`;
//! replay: `rust/hermes_backend/tests/runtime_scope_parity.rs`.

#![forbid(unsafe_code)]

/// An actor or owner, with the kind that makes Python's frozen dataclasses
/// compare by type as well as value (`Principal("x") != System("x")`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Party {
    /// `"principal"`, `"system"` or `"group"`.
    pub kind: String,
    /// `Principal.id`, `System.reason` or `Group.id` (an opaque identifier).
    pub value: String,
}

/// The five identity fields of a `Scope` / `TurnScope`, plus the derived
/// properties the decisions read. Turn-only fields are not part of identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeIdentity {
    pub tenant: String,
    /// The raw agent string (a home path on a local install).
    pub agent: String,
    /// Injected `hermes_home_key(agent)`; used only by [`same_home`].
    pub agent_key: String,
    pub actor: Party,
    pub owner: Party,
    pub can_administer: bool,
    /// `Scope.tenant == LOCAL_TENANT`.
    pub is_local: bool,
    /// Python `isinstance(scope, TurnScope)`.
    pub is_turn: bool,
}

/// Every observation the scope decisions need, supplied by the embedding host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeFacts {
    /// Injected `current_scope()` answer.
    pub current: Option<ScopeIdentity>,
    /// Injected `hermes_home_key(home)` for the profile being requested.
    pub target_home_key: String,
    /// The `scope` offered to `bind_state`'s `unless=` guard, and the scope it
    /// would bind. (The guard in `scope_for_profile` / `legacy_switch` passes
    /// no `unless`, represented by `None` at the call site.)
    pub unless: ScopeIdentity,
    /// `row["owner_epoch"]` of a claimed session-admissions row.
    pub owner_epoch: i64,
    /// `row["generation"]` of a claimed session-admissions row.
    pub generation: i64,
}

/// Stable names for every decision outcome. `Allowed` ... `RefusedHosted` are
/// the hosted-scope guard; the rest are the binding/selection and ownership
/// outcomes of the real helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeVerdict {
    /// The guard allows the change (unbound, local, or same identity turn).
    Allowed,
    /// A hosted scope may not change whom it acts for.
    RefusedHosted,
    /// Re-enter the bound scope: its home matches the requested profile.
    ReenterBound,
    /// Bind a fresh local scope for the requested home.
    BindLocal,
    /// Bind a hosted scope: no home, secrets or terminal policy are installed.
    BindHosted,
    /// Keep the current hosted turn as the bound scope (also no home/secrets).
    KeepHostedTurn,
    /// Legacy setter: no scope bound, or it already names the bound profile.
    PassThrough,
    /// The home owns the bound local scope.
    OwnsScope,
    /// The home does not own the bound local scope.
    NotOwned,
}

impl ScopeVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::RefusedHosted => "refused_hosted",
            Self::ReenterBound => "reenter_bound",
            Self::BindLocal => "bind_local",
            Self::BindHosted => "bind_hosted",
            Self::KeepHostedTurn => "keep_hosted_turn",
            Self::PassThrough => "pass_through",
            Self::OwnsScope => "owns_scope",
            Self::NotOwned => "not_owned",
        }
    }

    /// True when the hosted-scope guard would raise `ScopeSwitchRefused`.
    pub fn is_refused(self) -> bool {
        self == Self::RefusedHosted
    }
}

/// Pure port of `_same_home`: compare two already-normalized home keys.
/// `hermes_home_key`'s `resolve()` / `normcase()` work is an injected fact.
pub fn same_home(a_key: &str, b_key: &str) -> bool {
    a_key == b_key
}

/// Pure port of `_identity`: the five fields the hosted guard compares.
/// Two turns of one scope are identity-equal (turn fields are excluded).
pub fn identity(scope: &ScopeIdentity) -> (String, String, Party, Party, bool) {
    (
        scope.tenant.clone(),
        scope.agent.clone(),
        scope.actor.clone(),
        scope.owner.clone(),
        scope.can_administer,
    )
}

/// Pure decision core of `_refuse_inside_hosted`. `unless` models the
/// keyword-only argument: a hosted turn of the same scope is the sole
/// exception that may rebind itself.
pub fn refuse_inside_hosted(facts: &ScopeFacts, unless: Option<&ScopeIdentity>) -> ScopeVerdict {
    let current = match &facts.current {
        None => return ScopeVerdict::Allowed,
        Some(scope) => scope,
    };
    if current.is_local {
        return ScopeVerdict::Allowed;
    }
    if let Some(candidate) = unless {
        if identity(candidate) == identity(current) {
            return ScopeVerdict::Allowed;
        }
    }
    ScopeVerdict::RefusedHosted
}

/// Pure decision core of `scope_for_profile`: re-enter the bound scope when
/// its home matches the requested profile, otherwise bind a fresh local scope.
/// The real helper calls the guard without an `unless`.
pub fn scope_for_profile(facts: &ScopeFacts) -> ScopeVerdict {
    if refuse_inside_hosted(facts, None).is_refused() {
        return ScopeVerdict::RefusedHosted;
    }
    match &facts.current {
        Some(current) if same_home(&current.agent_key, &facts.target_home_key) => {
            ScopeVerdict::ReenterBound
        }
        _ => ScopeVerdict::BindLocal,
    }
}

/// Pure decision core of `legacy_switch`: pass through when no scope is bound
/// or the call already names the bound profile, refuse inside a hosted scope,
/// otherwise bind a whole new local scope. `home=None` (the process home) is
/// injected as `target_home_key` just like an explicit home.
pub fn legacy_switch(facts: &ScopeFacts) -> ScopeVerdict {
    let current = match &facts.current {
        None => return ScopeVerdict::PassThrough,
        Some(scope) => scope,
    };
    if refuse_inside_hosted(facts, None).is_refused() {
        return ScopeVerdict::RefusedHosted;
    }
    if same_home(&current.agent_key, &facts.target_home_key) {
        return ScopeVerdict::PassThrough;
    }
    ScopeVerdict::BindLocal
}

/// Pure port of `owns_bound_scope`. `home_key = None` is Python's `home=None`.
pub fn owns_bound_scope(facts: &ScopeFacts, home_key: Option<&str>) -> ScopeVerdict {
    match (&facts.current, home_key) {
        (Some(current), Some(key)) if current.is_local && same_home(&current.agent_key, key) => {
            ScopeVerdict::OwnsScope
        }
        _ => ScopeVerdict::NotOwned,
    }
}

/// Pure decision core of `bind_state`: its `unless=scope` guard, the "keep the
/// current hosted turn" selection, and whether the bound scope has a home.
/// A hosted scope (target or kept turn) binds no home, secrets or terminal
/// policy; secret hydration and terminal construction stay Python-owned.
pub fn bind_scope_selection(facts: &ScopeFacts) -> ScopeVerdict {
    if refuse_inside_hosted(facts, Some(&facts.unless)).is_refused() {
        return ScopeVerdict::RefusedHosted;
    }
    let keep_hosted_turn = facts
        .current
        .as_ref()
        .map(|current| current.is_turn && !current.is_local && !facts.unless.is_turn)
        .unwrap_or(false);
    if keep_hosted_turn {
        return ScopeVerdict::KeepHostedTurn;
    }
    if facts.unless.is_local {
        ScopeVerdict::BindLocal
    } else {
        ScopeVerdict::BindHosted
    }
}

/// A claimed turn's fence: the owner epoch and runtime generation stamped on
/// the `session_admissions` row. `None` models Python's `Fence` rejecting a
/// non-positive int with `ValueError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    pub epoch: i64,
    pub generation: i64,
}

/// Pure port of `claim_fence(row)`. Python raises `ValueError` for a
/// non-positive epoch/generation; the pure port returns `None` instead so no
/// caller has to unwind an exception.
pub fn claim_fence(facts: &ScopeFacts) -> Option<Fence> {
    if facts.owner_epoch < 1 || facts.generation < 1 {
        return None;
    }
    Some(Fence {
        epoch: facts.owner_epoch,
        generation: facts.generation,
    })
}
