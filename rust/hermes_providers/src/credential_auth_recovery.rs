//! Pure credential auth-failure recovery decisions (F3 credential-auth-recovery).
//!
//! Side-effect-free port of the *decision* half of
//! `agent/credential_auth_recovery.py` (`nous_pool_refreshed_this_turn`,
//! `_episode`, `_entry_for`, `_retry_after_backoff`, `recover_auth_failure`) and
//! of `agent/agent_runtime_helpers.py::_is_entitlement_403`.
//!
//! The Python originals are stateful/impure: they read a monotonic clock, sleep
//! in 200 ms slices, log, call `pool.try_refresh_matching` (a refresh POST),
//! sync from the auth store and swap the agent's credential. Every one of those
//! leaves is an *injected fact* or a recorded outcome here. There is no clock,
//! sleep, logger, env, filesystem, network or token material in this module;
//! [`AuthRecoveryFacts`] carries the whole world and [`recover_auth_failure`]
//! returns a pure [`AuthRecoveryVerdict`]. The caller owns the per-turn episode
//! map, the clock and the actual I/O, and persists `verdict.episode` under the
//! resolved entry key.
//!
//! Deliberately out of scope: the refresh HTTP POST, the auth-store sync and
//! credential swap side effects, activity touching and interrupt checks. Fixture
//! parity lives in `tests/credential_auth_recovery_parity.rs`.

/// Backoff waits for a Nous 401 on a still-valid key (Python
/// `TRANSIENT_AUTH_BACKOFF_S`).
pub const TRANSIENT_AUTH_BACKOFF_S: &[f64] = &[5.0, 15.0, 30.0];
/// `agent/credential_auth_recovery.py::_MAX_AUTH_REFRESH_ATTEMPTS`.
pub const MAX_AUTH_REFRESH_ATTEMPTS: i64 = 2;
/// `agent/credential_auth_recovery.py::_EPISODE_IDLE_S`.
pub const EPISODE_IDLE_S: f64 = 120.0;
/// `agent/credential_auth_recovery.py::_ACTIVITY_TOUCH_S` (reported for parity).
pub const ACTIVITY_TOUCH_S: f64 = 30.0;

/// Per-turn auth-failure episode state for one `(provider, entry_id)` key
/// (Python `_episode`'s dict).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EpisodeState {
    pub refreshes: i64,
    pub waits: i64,
    /// Injected monotonic time of the last failure; `None` = no episode yet.
    pub last_s: Option<f64>,
}

impl EpisodeState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// True when a new episode must start (Python `_episode`'s
/// `episode is None or now - episode["last"] > _EPISODE_IDLE_S`).
pub fn episode_is_stale(now_s: f64, last_s: Option<f64>) -> bool {
    last_s.is_none_or(|last| now_s - last > EPISODE_IDLE_S)
}

/// Pure `_episode`: reset counters on an idle episode, always touch `last`.
pub fn advance_episode(episode: &EpisodeState, now_s: f64) -> EpisodeState {
    let mut next = if episode_is_stale(now_s, episode.last_s) {
        EpisodeState::new()
    } else {
        *episode
    };
    next.last_s = Some(now_s);
    next
}

/// `(provider, entry_id, refreshes)` rows from the agent's per-turn refresh-count map.
/// Only the provider and refreshes fields matter to `nous_pool_refreshed_this_turn`.
pub type RefreshCounts = [(String, String, i64)];

/// Pure `nous_pool_refreshed_this_turn`: did this turn spend the forced Nous
/// refresh? The singleton path must not re-POST when this is true.
pub fn nous_pool_refreshed_this_turn(counts: &RefreshCounts) -> bool {
    counts
        .iter()
        .any(|(provider, _entry_id, refreshes)| provider == "nous" && *refreshes != 0)
}

/// One injected pool row: only the fields `_entry_for` and the refresh path
/// inspect. Empty strings are treated as absent, like Python falsy values.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolEntryFacts {
    pub id: Option<String>,
    pub runtime_api_key: Option<String>,
}

/// Pure `_entry_for`: prefer the row with `credential_id`, then fall back to
/// the row whose `runtime_api_key` equals `api_key_hint`.
pub fn entry_for(
    entries: &[PoolEntryFacts],
    credential_id: Option<&str>,
    api_key_hint: Option<&str>,
) -> Option<usize> {
    let by_id = credential_id.filter(|id| !id.is_empty()).and_then(|id| {
        entries
            .iter()
            .position(|entry| entry.id.as_deref() == Some(id))
    });
    if by_id.is_some() {
        return by_id;
    }
    api_key_hint.filter(|key| !key.is_empty()).and_then(|key| {
        entries
            .iter()
            .position(|entry| entry.runtime_api_key.as_deref() == Some(key))
    })
}

/// Pure decision inside `_retry_after_backoff`: give up once the backoff
/// schedule is exhausted, otherwise report the wait and the bumped step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackoffDecision {
    GiveUp,
    Retry { wait_s: f64, next_waits: i64 },
}

pub fn backoff_decision(waits: i64, schedule: &[f64]) -> BackoffDecision {
    let step = usize::try_from(waits).unwrap_or(usize::MAX);
    match schedule.get(step) {
        Some(&wait_s) => BackoffDecision::Retry {
            wait_s,
            next_waits: waits.saturating_add(1),
        },
        None => BackoffDecision::GiveUp,
    }
}

/// Injected facts for `agent_runtime_helpers.py::_is_entitlement_403`.
/// `error_context` values are caller-stringified `(key, value)` pairs for the
/// four keys Python inspects (`message`, `reason`, `code`, `error`).
#[derive(Debug, Clone, Copy)]
pub struct EntitlementFacts<'a> {
    /// `agent._is_entitlement_failure(error_context, status_code)`.
    pub entitlement_failure: bool,
    pub status_code: Option<i64>,
    pub error_context: &'a [(&'a str, &'a str)],
    pub provider: &'a str,
    pub api_mode: &'a str,
}

/// Pure `_is_entitlement_403`: an entitlement 403 looks like an auth failure but
/// refresh cannot fix it. The xAI stale-token signals stay refreshable.
pub fn is_entitlement_403(facts: &EntitlementFacts<'_>) -> bool {
    if facts.entitlement_failure {
        return true;
    }
    if facts.status_code != Some(403) {
        return false;
    }
    let mut haystack = String::new();
    for key in ["message", "reason", "code", "error"] {
        if let Some((_, value)) = facts.error_context.iter().find(|(k, _)| *k == key) {
            haystack.push_str(&value.to_lowercase());
            haystack.push(' ');
        }
    }
    if haystack.contains("oauth authentication is currently not allowed for this organization") {
        return true;
    }
    if facts.provider == "anthropic" && facts.api_mode == "anthropic_messages" {
        return true;
    }
    if facts.provider == "xai-oauth" {
        return !(haystack.contains("[wke=unauthenticated:")
            || haystack.contains("oauth2 access token could not be validated"));
    }
    false
}

/// Outcome of the injected `pool.try_refresh_matching(...)` call and the
/// subsequent `agent._swap_credential(refreshed)` call.
pub struct RefreshOutcome {
    /// `None` = refresh failed (Python returns `None`).
    pub refreshed: Option<PoolEntryFacts>,
    /// `agent._swap_credential(...) is not False`.
    pub swap_succeeds: bool,
}

/// All facts the recovery decision reads. Nothing here is fetched or measured.
pub struct AuthRecoveryFacts<'a> {
    /// Carries `status_code`, provider, api_mode and the error context.
    pub entitlement: EntitlementFacts<'a>,
    pub has_retried_429: bool,
    pub api_key_hint: Option<&'a str>,
    pub credential_id: Option<&'a str>,
    pub entries: &'a [PoolEntryFacts],
    /// Episode for the credential that supplied the failing key. The caller
    /// persists `verdict.episode` back under the resolved entry key.
    pub episode: EpisodeState,
    pub now_s: f64,
    pub refresh: RefreshOutcome,
    /// `rotate_and_swap(401, "auth refresh failed")` outcome.
    pub rotate_and_swap_succeeds: bool,
    /// `_interruptible_wait(agent, wait)` outcome: false when interrupted.
    pub wait_completed: bool,
}

impl AuthRecoveryFacts<'_> {
    pub fn status_code(&self) -> Option<i64> {
        self.entitlement.status_code
    }
}

/// Which branch of the Python decision tree produced the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPath {
    EntitlementSkipped,
    BackoffGiveUp,
    BackoffInterrupted,
    BackoffSwapFailed,
    BackoffRetry,
    RotateAndSwap,
    RotateDeclined,
    RefreshCapExceeded,
    SwapFailed,
    RefreshedAndSwapped,
}

impl RecoveryPath {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EntitlementSkipped => "entitlement_skipped",
            Self::BackoffGiveUp => "backoff_give_up",
            Self::BackoffInterrupted => "backoff_interrupted",
            Self::BackoffSwapFailed => "backoff_swap_failed",
            Self::BackoffRetry => "backoff_retry",
            Self::RotateAndSwap => "rotate_and_swap",
            Self::RotateDeclined => "rotate_declined",
            Self::RefreshCapExceeded => "refresh_cap_exceeded",
            Self::SwapFailed => "swap_failed",
            Self::RefreshedAndSwapped => "refreshed_and_swapped",
        }
    }
}

/// Pure result of one auth-failure recovery decision.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthRecoveryVerdict {
    /// Python's first return value: retry the request now?
    pub retry: bool,
    /// Python's second return value, threaded through unchanged except for the
    /// rotate-and-swap path (which returns `(True, False)`).
    pub has_retried_429: bool,
    pub path: RecoveryPath,
    /// Post-decision episode state for the caller to persist.
    pub episode: EpisodeState,
    /// Backoff wait to sleep before retrying, when the path is a backoff retry.
    pub wait_s: Option<f64>,
    // Observational flags, mirroring what the real functions were seen to call.
    pub refresh_attempted: bool,
    pub rotate_attempted: bool,
    pub wait_attempted: bool,
    pub swap_attempted: bool,
}

fn make_verdict(
    facts: &AuthRecoveryFacts<'_>,
    episode: EpisodeState,
    retry: bool,
    path: RecoveryPath,
) -> AuthRecoveryVerdict {
    AuthRecoveryVerdict {
        retry,
        has_retried_429: facts.has_retried_429,
        path,
        episode,
        wait_s: None,
        refresh_attempted: false,
        rotate_attempted: false,
        wait_attempted: false,
        swap_attempted: false,
    }
}

/// Pure `_retry_after_backoff`: wait out a server-side 401 on a valid key, then
/// adopt whatever the store holds (never re-POST). `resolved_id` is the
/// `entry_id` the caller passed in; the wait/swap outcomes are injected.
fn backoff_verdict(
    facts: &AuthRecoveryFacts<'_>,
    episode: &mut EpisodeState,
    resolved_id: Option<&str>,
) -> AuthRecoveryVerdict {
    match backoff_decision(episode.waits, TRANSIENT_AUTH_BACKOFF_S) {
        BackoffDecision::GiveUp => {
            make_verdict(facts, *episode, false, RecoveryPath::BackoffGiveUp)
        }
        BackoffDecision::Retry { wait_s, next_waits } => {
            episode.waits = next_waits;
            let mut out = make_verdict(facts, *episode, false, RecoveryPath::BackoffRetry);
            out.wait_attempted = true;
            out.wait_s = Some(wait_s);
            if !facts.wait_completed {
                out.path = RecoveryPath::BackoffInterrupted;
                return out;
            }
            // A peer may have rotated meanwhile: `_entry_for(pool, credential_id
            // or entry_id, failed_key)` then `_swap_credential(synced entry)`.
            let adopt_id = facts
                .credential_id
                .filter(|id| !id.is_empty())
                .or(resolved_id);
            if entry_for(facts.entries, adopt_id, facts.api_key_hint).is_some() {
                out.swap_attempted = true;
                if !facts.refresh.swap_succeeds {
                    out.path = RecoveryPath::BackoffSwapFailed;
                    return out;
                }
            }
            out.retry = true;
            out
        }
    }
}

/// Pure `recover_auth_failure`: the full branch decision for a 401/403 on the
/// dispatched credential. Entitlement failures fail fast; one Nous 401 episode
/// redeems the refresh token at most once and then backs off; a dead grant
/// fails fast through rotation.
pub fn recover_auth_failure(facts: &AuthRecoveryFacts<'_>) -> AuthRecoveryVerdict {
    let status = facts.status_code();

    if is_entitlement_403(&facts.entitlement) {
        return make_verdict(
            facts,
            facts.episode,
            false,
            RecoveryPath::EntitlementSkipped,
        );
    }

    let provider = facts.entitlement.provider;
    let nous = provider == "nous" && status == Some(401);
    let mut episode = facts.episode;
    // Python's local `entry_id`: the entry that supplied the failing key.
    let mut entry_id: Option<&str> = None;

    if nous {
        let entry_index = entry_for(facts.entries, facts.credential_id, facts.api_key_hint);
        entry_id = entry_index
            .and_then(|index| facts.entries[index].id.as_deref())
            .or(facts.credential_id.filter(|id| !id.is_empty()));
        episode = advance_episode(&episode, facts.now_s);
        if episode.refreshes >= 1 {
            // The one forced refresh of this episode already happened: never
            // re-redeem the grant, just back off and adopt the store's key.
            return backoff_verdict(facts, &mut episode, entry_id);
        }
    }

    let Some(refreshed) = facts.refresh.refreshed.as_ref() else {
        // Refresh failed; rotate (the failed entry is already exhausted).
        let mut out = make_verdict(
            facts,
            episode,
            facts.rotate_and_swap_succeeds,
            if facts.rotate_and_swap_succeeds {
                RecoveryPath::RotateAndSwap
            } else {
                RecoveryPath::RotateDeclined
            },
        );
        out.refresh_attempted = true;
        out.rotate_attempted = true;
        if facts.rotate_and_swap_succeeds {
            // Python returns `(True, False)` on this branch.
            out.has_retried_429 = false;
        }
        return out;
    };

    let refreshed_id = refreshed.id.as_deref();
    if nous {
        episode = advance_episode(&episode, facts.now_s);
        episode.refreshes = episode.refreshes.saturating_add(1);
        let same_bearer = facts
            .api_key_hint
            .filter(|hint| !hint.is_empty())
            .is_some_and(|hint| refreshed.runtime_api_key.as_deref() == Some(hint));
        if same_bearer {
            // The "refresh" handed back the bearer that just failed: replaying
            // it at once is the 1.5 s give-up, so back off instead.
            let mut out = backoff_verdict(facts, &mut episode, refreshed_id.or(entry_id));
            out.refresh_attempted = true;
            return out;
        }
    } else if refreshed_id.is_some() {
        // `try_refresh_matching()` reports success even when upstream keeps
        // rejecting; cap same-entry refreshes so a single-entry pool falls
        // through to fallback.
        episode = advance_episode(&episode, facts.now_s);
        episode.refreshes = episode.refreshes.saturating_add(1);
        if episode.refreshes > MAX_AUTH_REFRESH_ATTEMPTS {
            let mut out = make_verdict(facts, episode, false, RecoveryPath::RefreshCapExceeded);
            out.refresh_attempted = true;
            return out;
        }
    }

    let mut out = make_verdict(facts, episode, true, RecoveryPath::RefreshedAndSwapped);
    out.refresh_attempted = true;
    out.swap_attempted = true;
    if !facts.refresh.swap_succeeds {
        out.retry = false;
        out.path = RecoveryPath::SwapFailed;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, key: &str) -> PoolEntryFacts {
        PoolEntryFacts {
            id: Some(id.to_string()),
            runtime_api_key: Some(key.to_string()),
        }
    }

    fn facts<'a>(
        entitlement: EntitlementFacts<'a>,
        entries: &'a [PoolEntryFacts],
        refreshed: Option<PoolEntryFacts>,
    ) -> AuthRecoveryFacts<'a> {
        AuthRecoveryFacts {
            entitlement,
            has_retried_429: false,
            api_key_hint: None,
            credential_id: None,
            entries,
            episode: EpisodeState::new(),
            now_s: 100.0,
            refresh: RefreshOutcome {
                refreshed,
                swap_succeeds: true,
            },
            rotate_and_swap_succeeds: false,
            wait_completed: true,
        }
    }

    #[test]
    fn episode_idle_resets_and_touches() {
        assert!(episode_is_stale(200.0, None));
        assert!(!episode_is_stale(200.0, Some(100.0)));
        assert!(episode_is_stale(200.0, Some(10.0)));
        let old = EpisodeState {
            refreshes: 2,
            waits: 1,
            last_s: Some(10.0),
        };
        assert_eq!(
            advance_episode(&old, 200.0),
            EpisodeState {
                refreshes: 0,
                waits: 0,
                last_s: Some(200.0),
            }
        );
    }

    #[test]
    fn backoff_is_bounded() {
        assert_eq!(
            backoff_decision(0, TRANSIENT_AUTH_BACKOFF_S),
            BackoffDecision::Retry {
                wait_s: 5.0,
                next_waits: 1,
            }
        );
        assert_eq!(
            backoff_decision(3, TRANSIENT_AUTH_BACKOFF_S),
            BackoffDecision::GiveUp
        );
    }

    #[test]
    fn nous_one_refresh_then_backoff() {
        let entries = [entry("e1", "key-old")];
        let ctx: [(&str, &str); 1] = [("message", "authentication required")];
        let base = EntitlementFacts {
            entitlement_failure: false,
            status_code: Some(401),
            error_context: &ctx,
            provider: "nous",
            api_mode: "chat_completions",
        };

        let mut first = facts(base, &entries, Some(entry("e1", "key-new")));
        first.api_key_hint = Some("key-old");
        first.credential_id = Some("e1");
        first.now_s = 100.0;
        let out = recover_auth_failure(&first);
        assert!(out.retry, "{:?}", out.path);
        assert_eq!(out.path, RecoveryPath::RefreshedAndSwapped);
        assert_eq!(out.episode.refreshes, 1);

        let mut second = facts(base, &entries, Some(entry("e1", "key-new")));
        second.api_key_hint = Some("key-old");
        second.credential_id = Some("e1");
        second.episode = out.episode;
        let out = recover_auth_failure(&second);
        assert!(out.retry, "{:?}", out.path);
        assert_eq!(out.path, RecoveryPath::BackoffRetry);
        assert!(!out.refresh_attempted);
        assert_eq!(out.wait_s, Some(5.0));
        assert_eq!(out.episode.waits, 1);
    }

    #[test]
    fn entitlement_short_circuits_refresh() {
        let ctx: [(&str, &str); 1] = [("message", "not allowed")];
        let f = facts(
            EntitlementFacts {
                entitlement_failure: true,
                status_code: Some(401),
                error_context: &ctx,
                provider: "nous",
                api_mode: "chat_completions",
            },
            &[],
            None,
        );
        let out = recover_auth_failure(&f);
        assert!(!out.retry);
        assert!(!out.refresh_attempted);
        assert_eq!(out.path, RecoveryPath::EntitlementSkipped);
    }
}
