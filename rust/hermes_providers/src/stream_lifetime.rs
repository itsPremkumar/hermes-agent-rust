//! Pure stream max-lifetime decisions — the Rust port of
//! `agent/stream_max_lifetime.py` (`resolve_stream_max_lifetime`, `StreamLifetime`).
//!
//! The stale-stream detector bounds the gap BETWEEN chunks and resets on every
//! chunk, so a stream that trickles chunks forever is never cut. This module
//! decides the *total* lifetime cap instead: every input is injected (config
//! value, stale timeout, clock, attempt), so no real clock, config, env or I/O
//! is ever read. Verified byte-for-byte against
//! `migration/fixtures/stream_lifetime.json`.

/// The `agent.stream_max_lifetime` config value, typed the way the Python loader
/// reads it (`isinstance(value, (int, float)) and not isinstance(value, bool)`,
/// stream_max_lifetime.py:29). Only numeric non-bool values take effect; every
/// other shape falls back to the documented default (off).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConfigValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    /// Any non-numeric config value (string, list, ...).
    Str,
    Null,
}

impl ConfigValue {
    /// Python's `configured` extraction: numeric (non-bool) becomes a float,
    /// anything else leaves the default `0.0` (off).
    pub fn configured_secs(self) -> f64 {
        match self {
            ConfigValue::Int(n) => n as f64,
            ConfigValue::Float(x) => x,
            _ => 0.0,
        }
    }
}

/// Injected facts for `resolve_stream_max_lifetime` (stream_max_lifetime.py:20-37).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamLifetimeFacts {
    pub configured: ConfigValue,
    pub stale_timeout_secs: Option<f64>,
}

/// Pure port of `resolve_stream_max_lifetime`'s decision tail.
///
/// `0.0` when the cap is disabled (non-positive or non-finite configured value);
/// otherwise the configured cap, floored at a finite stale timeout so the cap
/// can never cut a stream the stale detector would still be waiting on.
pub fn resolve_stream_max_lifetime(facts: &StreamLifetimeFacts) -> f64 {
    let configured = facts.configured.configured_secs();
    if configured <= 0.0 || !configured.is_finite() {
        return 0.0;
    }
    if let Some(stale) = facts.stale_timeout_secs {
        if stale.is_finite() {
            return configured.max(stale);
        }
    }
    configured
}

/// A `StreamLifetime` clock's state (`cap`, `attempt`, `started` in
/// stream_max_lifetime.py:56-59). Python seeds `started` from `time.time()`; here
/// every clock value is injected, so constructing a state reads no real clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamLifetimeState {
    pub cap_secs: f64,
    pub attempt: Option<i64>,
    pub started_secs: f64,
}

impl StreamLifetimeState {
    pub fn new(cap_secs: f64) -> Self {
        Self {
            cap_secs,
            attempt: None,
            started_secs: 0.0,
        }
    }
}

/// The outcome vocabulary of `StreamLifetime.exceeded`
/// (stream_max_lifetime.py:61-73). The first three all correspond to Python's
/// `None` return; `Exceeded` corresponds to the returned elapsed float.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LifetimeVerdict {
    /// `not self.cap` (cap off): Python returns `None`, state unchanged.
    Disabled,
    /// `attempt != self.attempt`: timer restarted, Python returns `None`.
    NewAttempt,
    /// `elapsed <= cap`: still within the cap, Python returns `None`.
    WithinCap,
    /// `elapsed > cap`: Python returns `elapsed` and re-arms `started` to `now`.
    Exceeded { elapsed_secs: f64 },
}

impl LifetimeVerdict {
    /// The value Python's `StreamLifetime.exceeded` actually returns: `None`
    /// for every non-kill branch, the elapsed seconds for a cap kill.
    pub fn elapsed(self) -> Option<f64> {
        match self {
            LifetimeVerdict::Exceeded { elapsed_secs } => Some(elapsed_secs),
            _ => None,
        }
    }
}

/// Pure port of `StreamLifetime.exceeded`. `now_secs` is injected, `started_secs`
/// comes from `state`; no clock is read. Returns the verdict together with the
/// post-call state (Python mutates `attempt` / `started` in place).
pub fn exceeded(
    mut state: StreamLifetimeState,
    attempt: Option<i64>,
    now_secs: f64,
) -> (LifetimeVerdict, StreamLifetimeState) {
    if state.cap_secs == 0.0 {
        return (LifetimeVerdict::Disabled, state);
    }
    if attempt != state.attempt {
        state.attempt = attempt;
        state.started_secs = now_secs;
        return (LifetimeVerdict::NewAttempt, state);
    }
    let elapsed_secs = now_secs - state.started_secs;
    if elapsed_secs <= state.cap_secs {
        return (LifetimeVerdict::WithinCap, state);
    }
    state.started_secs = now_secs;
    (LifetimeVerdict::Exceeded { elapsed_secs }, state)
}
