//! F8 session lifecycle **pure decisions** over injected facts.
//!
//! The plan names `agent/runtime_session_lifecycle.py`. The real pure decisions live in:
//!
//! * [`lifecycle_verdict`] — `agent/runtime_session_lifecycle.py::end_session` (the
//!   session-end stamp) and `gateway/run_agent_cache.py::_evict_cached_agent` (pending
//!   sentinel / mid-turn defer / plain soft release / commit-then-release at a boundary).
//! * [`memory_flush_allowed`] — `gateway/run_agent_cache.py::_commit_memory_before_soft_evict`:
//!   a MemoryProvider is enough on its own, the context engine only ends a session at a
//!   real boundary.
//! * [`release_scope_for`] — `gateway/run_agent_cache.py::_run_release_in_profile_scope`:
//!   under multiplexing a release with an unbound scope, or one running under a foreign
//!   profile's home, must enter the OWNING profile's scope. The owner home is injected as
//!   already resolved (`current_home_matches_owner`); this helper never reads `os.environ`,
//!   a clock, a store, the filesystem or the process table.
//! * [`transcript_caught_up`] — `gateway/agent_cache_pressure.py::transcript_persistence_caught_up`.
//! * [`title_source_valid`] / [`title_result_ok`] — `agent/runtime_session_lifecycle.py`
//!   `set_auto_title` / `set_session_title_source` / `_title_result` (fail closed on an
//!   invalid source or a result carrying `error`).
//!
//! This is a decision core only. It never ends a session, evicts an agent, flushes memory,
//! binds a scope or writes to disk — the caller binds the owning profile's scope first and
//! performs the chosen transition. Fixtures: `migration/fixtures/session_lifecycle.json`
//! (generator `migration/gen_session_lifecycle_fixtures.py`).

/// The release path chosen for a session or a cached agent. Mirrors the outcome vocabulary
/// of `end_session` and `_evict_cached_agent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleVerdict {
    /// `end_session` stamped the row; the session is over.
    End,
    /// Plain evict: release clients, keep terminal sandbox / browser / background processes.
    SoftRelease,
    /// Boundary evict: commit `on_session_end` memory first, then soft release.
    CommitRelease,
    /// Mid-turn with `release_after_turn`: release when the turn's running slot clears.
    Defer,
    /// No agent (or pending sentinel), or a mid-turn agent with nowhere to register a defer.
    Skip,
}

impl LifecycleVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::End => "end",
            Self::SoftRelease => "soft_release",
            Self::CommitRelease => "commit_release",
            Self::Defer => "defer",
            Self::Skip => "skip",
        }
    }
}

/// Whether a release runs under its current scope or must enter the owning profile's scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeBinding {
    /// Enter the owning profile's scope before running the release.
    EnterOwner,
    /// Keep the caller's current scope (`nullcontext`).
    KeepCurrent,
}

impl ScopeBinding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnterOwner => "enter_owner",
            Self::KeepCurrent => "keep_current",
        }
    }
}

/// Every fact the pure lifecycle decisions read. No field is derived from the environment,
/// a config file, a store, a clock or the process table — the caller supplies them all, and
/// binds the owning profile's scope before collecting them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleFacts {
    // ── release path ────────────────────────────────────────────────────────────────
    /// An explicit `end_session` was requested; wins over every eviction path.
    pub ending: bool,
    /// The evicted cache entry yielded a real agent (not `None`).
    pub has_agent: bool,
    /// The entry held `_AGENT_PENDING_SENTINEL`, which is never torn down.
    pub pending_sentinel: bool,
    /// `id(agent)` is in `_running_agent_ids()` — its client/sandbox are in use.
    pub mid_turn: bool,
    /// Defer a mid-turn release until the running slot clears.
    pub release_after_turn: bool,
    /// A session state exists to register a deferred agent in.
    pub has_session_state: bool,
    /// Boundary evict (reset / compress): commit `on_session_end` before releasing.
    pub commit_memory: bool,

    // ── memory-flush eligibility ───────────────────────────────────────────────────
    /// The agent exposes `commit_memory_session`.
    pub can_commit_memory: bool,
    /// The agent has a `_memory_manager`.
    pub has_memory_provider: bool,
    /// The agent has a `context_compressor`.
    pub has_context_engine: bool,
    /// This is a real session boundary (reset / compress), not a resource-only evict.
    pub boundary: bool,

    // ── profile scope binding ───────────────────────────────────────────────────────
    /// Multiplexing is active, so an unbound release would hit the launch profile.
    pub multiplex_active: bool,
    /// `current_secret_scope()` is not `None`.
    pub current_scope_bound: bool,
    /// A session key is present (so a home mismatch is meaningful).
    pub session_key_present: bool,
    /// The current home already is the owner's (`hermes_home_key` equality).
    pub current_home_matches_owner: bool,

    // ── transcript persistence ──────────────────────────────────────────────────────
    /// `_session_messages` is a list (unknown shapes are not caught up).
    pub messages_is_list: bool,
    /// `_last_flushed_db_idx`, advanced only on a fully successful write.
    pub flushed_db_idx: Option<i64>,
    /// `len(_session_messages)`.
    pub message_count: i64,

    // ── title lifecycle ─────────────────────────────────────────────────────────────
    /// The title source being validated (`derived` / `llm` / `user`).
    pub source: String,
    /// `set_auto_title` (only `derived` / `llm`) vs `set_session_title_source`.
    pub automatic: bool,
    /// The `_title_result` carried an `error` key.
    pub error: bool,
}

/// The state-transition verdict of `end_session` / `_evict_cached_agent` over the injected
/// release facts. Source order: explicit end; no agent or pending sentinel; mid-turn defer;
/// commit-then-release at a boundary; plain soft release.
pub fn lifecycle_verdict(facts: &LifecycleFacts) -> LifecycleVerdict {
    if facts.ending {
        return LifecycleVerdict::End;
    }
    if !facts.has_agent || facts.pending_sentinel {
        return LifecycleVerdict::Skip;
    }
    if facts.mid_turn {
        return if facts.release_after_turn && facts.has_session_state {
            LifecycleVerdict::Defer
        } else {
            LifecycleVerdict::Skip
        };
    }
    if facts.commit_memory {
        LifecycleVerdict::CommitRelease
    } else {
        LifecycleVerdict::SoftRelease
    }
}

/// `_commit_memory_before_soft_evict`: whether end-of-session memory should be committed
/// before a soft release. An agent without `commit_memory_session` cannot flush; a
/// MemoryProvider is sufficient, while the context engine only ends a session at a boundary.
pub fn memory_flush_allowed(facts: &LifecycleFacts) -> bool {
    if !facts.has_agent || !facts.can_commit_memory {
        return false;
    }
    let has_provider = facts.has_memory_provider;
    let has_engine = facts.boundary && facts.has_context_engine;
    has_provider || has_engine
}

/// `_run_release_in_profile_scope`: whether the caller must enter the owning profile's
/// scope before the release. With multiplexing off the caller's scope already is the
/// owner's. Under multiplexing an unbound thread scope, or a request turn running under a
/// foreign profile's home, must be swapped. No home is derived here — only the injected
/// comparison result is read.
pub fn release_scope_for(facts: &LifecycleFacts) -> ScopeBinding {
    if !facts.multiplex_active {
        return ScopeBinding::KeepCurrent;
    }
    if !facts.current_scope_bound {
        return ScopeBinding::EnterOwner;
    }
    if facts.session_key_present && !facts.current_home_matches_owner {
        return ScopeBinding::EnterOwner;
    }
    ScopeBinding::KeepCurrent
}

/// `transcript_persistence_caught_up`: true only when the live transcript is fully on disk
/// (`_last_flushed_db_idx >= len(_session_messages)`). Unknown shapes are not caught up.
pub fn transcript_caught_up(facts: &LifecycleFacts) -> bool {
    facts.messages_is_list
        && matches!(facts.flushed_db_idx, Some(flushed) if flushed >= facts.message_count)
}

/// `set_auto_title` / `set_session_title_source`: automatic titles accept only `derived` /
/// `llm`; an explicit source also accepts `user`. Anything else fails closed (ValueError).
pub fn title_source_valid(facts: &LifecycleFacts) -> bool {
    let source = facts.source.as_str();
    if facts.automatic {
        matches!(source, "derived" | "llm")
    } else {
        matches!(source, "user" | "derived" | "llm")
    }
}

/// `RuntimeSessionLifecycleMixin._title_result`: a result carrying `error` is rejected.
pub fn title_result_ok(facts: &LifecycleFacts) -> bool {
    !facts.error
}
