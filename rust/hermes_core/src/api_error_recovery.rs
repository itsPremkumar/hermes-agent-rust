//! Pure API-error recovery decisions (F4-Loop / Loop-B).
//!
//! Port of the CPU-bound decision layer of `agent/turn_api_error.py` — the classification and
//! recover/retry/abort verdicts that decide what the retry loop does after a model call raises.
//! Every fact is injected — no filesystem, environment, clock, sleep, config, lock, agent,
//! network or LLM read. Source citations are in each doc comment. This module deliberately does
//! NOT port the side-effecting orchestration of `handle_api_error` / `settle_unrecovered_error`
//! (spinner, hooks, credential refresh, fallback activation, sleeps, result construction): those
//! outcomes enter as injected facts exactly as the auto-recovery ladder injects its wait result.
//!
//! # What is ported (with source citations)
//!
//! * [`is_local_validation_error`] — the real named pure helper `_is_local_validation_error`
//!   (`agent/turn_api_error.py:242-255`), with the stream-parse predicate it calls
//!   (`agent/api_error_summary.py:37-40`).
//! * [`retryable_client_reason`] — membership in `RETRYABLE_CLIENT_REASONS`
//!   (`agent/error_classifier.py:897-901`).
//! * [`is_client_error`] — the inlined classification in `settle_unrecovered_error`
//!   (`turn_api_error.py:296-322`): `shrink_spent`, `reasoning_spent` (`route_visit` from
//!   `agent/route_verdicts.py:70-73`) and the non-retryable-client fallback.
//! * [`attempts_made`] / [`settle_retry_count`] — `:376` and `:377-380` (free-tier cooldown bump).
//! * [`fallback_eligible`] — the fallback gate at `:351-352`.
//! * [`settle_action`] — the pure branch structure of `settle_unrecovered_error` (`:324-444`):
//!   client-error branch, max-retries branch (primary recovery → fallback → auto-recovery ladder →
//!   terminal) and the interruptible-backoff branch. The real `action` vocabulary is the four
//!   strings returned by `_verdict("continue"|"break"|"return"|"fallthrough")` in that function.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! There is no Python helper named `settle_action`, `is_client_error`, `attempts_made` or
//! `fallback_eligible`: each is the pure slice of the real `settle_unrecovered_error` body named
//! after its local variable, inlined with the same rules rather than inventing a new rule. The
//! side-effect outcomes (stale-credential refresh, fallback activation, primary transport
//! recovery, the auto-recovery ladder's dict, the backoff sleep's interrupt/redirect result) are
//! injected booleans / an injected verdict, so no side effect is reproduced or faked here.

use serde_json::Value;

/// The real `action` vocabulary of `ApiErrorVerdict.action` / `UnrecoveredErrorVerdict.action`
/// (`agent/turn_api_error.py:34-50, 258-268`), i.e. every string passed to `_verdict(...)` at
/// `:117-239` and `:324-444`. `Fallthrough` is the backoff branch; `Continue` retries the call,
/// `Break` leaves the retry loop for fallback/redirect, `Return` emits a terminal result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryVerdict {
    Continue,
    Break,
    Return,
    Fallthrough,
}

impl RecoveryVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Break => "break",
            Self::Return => "return",
            Self::Fallthrough => "fallthrough",
        }
    }
}

/// The exception family of the injected API error, standing in for the real `isinstance` checks
/// in `_is_local_validation_error` (`:248-255`). `Value`/`Type` are the plain `ValueError` /
/// `TypeError`; `UnicodeEncode`, `JsonDecode` and `Ssl` are the explicit exclusions at `:250`;
/// `Other` is any exception that passes neither `isinstance(api_error, (ValueError, TypeError))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiErrorKind {
    Value,
    Type,
    UnicodeEncode,
    JsonDecode,
    Ssl,
    Other,
}

impl ApiErrorKind {
    fn from_fixture_str(value: &str) -> Self {
        match value {
            "value" => Self::Value,
            "type" => Self::Type,
            "unicode" => Self::UnicodeEncode,
            "json" => Self::JsonDecode,
            "ssl" => Self::Ssl,
            _ => Self::Other,
        }
    }

    /// `isinstance(api_error, (ValueError, TypeError))` (`:248`), including the subclasses that
    /// the next line explicitly rules out.
    fn is_value_or_type_family(self) -> bool {
        matches!(
            self,
            Self::Value | Self::Type | Self::UnicodeEncode | Self::JsonDecode | Self::Ssl
        )
    }
}

/// All reads the pure decision layer makes, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiErrorFacts {
    // `_is_local_validation_error` inputs.
    /// Exception family (`isinstance` result family).
    pub error_kind: ApiErrorKind,
    /// `str(api_error).lower()` (`:252`) — lowercasing happens at the injection site.
    pub error_text_lower: String,
    /// `is_provider_stream_parse_error(api_error)` (`api_error_summary.py:37-40`).
    pub provider_stream_parse_error: bool,

    // `settle_unrecovered_error` classification inputs (`:296-322`).
    /// `classified.reason.value`.
    pub classified_reason: String,
    pub classified_retryable: bool,
    pub classified_should_compress: bool,
    pub classified_should_fallback: bool,
    /// `getattr(_retry, "image_shrink_retry_attempted", False)` (`:302-304`).
    pub image_shrink_retry_attempted: bool,
    /// `getattr(_retry, "reasoning_mandatory_retry_visit", None)` (`:309-312`).
    pub reasoning_mandatory_retry_visit: Option<i64>,
    /// `route_visit(agent)` (`route_verdicts.py:70-73`), the comparison operand at `:311`.
    pub route_visit: i64,
    pub is_context_length_error: bool,

    // Attempt state (`:157, 376-380`).
    pub retry_count: i64,
    pub max_retries: i64,
    pub compression_attempts: i64,
    pub is_rate_limited: bool,
    /// `free_tier_cooldown_ends_turn(agent, api_error, _base)` (`:377`).
    pub free_tier_cooldown_ends_turn: bool,

    // Outcomes of the side-effecting branches, injected (see module docs).
    /// Stale-credential refresh branch (`:332-346`) succeeded → retry with `retry_count = 0`.
    pub stale_refresh_succeeded: bool,
    /// `agent._has_pending_fallback()` (`:355`, `:395`).
    pub has_pending_fallback: bool,
    /// `agent._try_activate_fallback(...)` (`:359`, `:398`) succeeded.
    pub fallback_activation_succeeded: bool,
    /// `agent._try_recover_primary_transport(...)` (`:384-386`) succeeded.
    pub primary_recovery_succeeded: bool,
    /// `auto_recover_after_exhaustion(...)` (`:406-414`): its `{"action": ...}` or `None`.
    pub ladder_action: Option<RecoveryVerdict>,
    /// `interruptible_backoff_sleep(...)` (`:431-439`) returned a non-`None` abort result.
    pub interrupted: bool,
    /// `_retry.restart_with_redirected_messages` (`:440-443`).
    pub redirect_pending: bool,
}

impl ApiErrorFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let int_field = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Some(Self {
            error_kind: ApiErrorKind::from_fixture_str(&str_field("error_kind")),
            error_text_lower: str_field("error_text_lower"),
            provider_stream_parse_error: bool_field("provider_stream_parse_error"),
            classified_reason: str_field("classified_reason"),
            classified_retryable: bool_field("classified_retryable"),
            classified_should_compress: bool_field("classified_should_compress"),
            classified_should_fallback: bool_field("classified_should_fallback"),
            image_shrink_retry_attempted: bool_field("image_shrink_retry_attempted"),
            reasoning_mandatory_retry_visit: value
                .get("reasoning_mandatory_retry_visit")
                .and_then(Value::as_i64),
            route_visit: int_field("route_visit"),
            is_context_length_error: bool_field("is_context_length_error"),
            retry_count: int_field("retry_count"),
            max_retries: int_field("max_retries"),
            compression_attempts: int_field("compression_attempts"),
            is_rate_limited: bool_field("is_rate_limited"),
            free_tier_cooldown_ends_turn: bool_field("free_tier_cooldown_ends_turn"),
            stale_refresh_succeeded: bool_field("stale_refresh_succeeded"),
            has_pending_fallback: bool_field("has_pending_fallback"),
            fallback_activation_succeeded: bool_field("fallback_activation_succeeded"),
            primary_recovery_succeeded: bool_field("primary_recovery_succeeded"),
            ladder_action: value.get("ladder_action").and_then(Value::as_str).and_then(
                |s| match s {
                    "continue" => Some(RecoveryVerdict::Continue),
                    "break" => Some(RecoveryVerdict::Break),
                    "return" => Some(RecoveryVerdict::Return),
                    "fallthrough" => Some(RecoveryVerdict::Fallthrough),
                    _ => None,
                },
            ),
            interrupted: bool_field("interrupted"),
            redirect_pending: bool_field("redirect_pending"),
        })
    }
}

/// `_is_local_validation_error` (`turn_api_error.py:242-255`), faithful to its branch order.
pub fn is_local_validation_error(facts: &ApiErrorFacts) -> bool {
    // :248 — ValueError/TypeError (and the subclasses ruled out on the next line) only.
    if !facts.error_kind.is_value_or_type_family() {
        return false;
    }
    // :250 — UnicodeEncodeError / JSONDecodeError / SSLError are explicitly not local bugs.
    if matches!(
        facts.error_kind,
        ApiErrorKind::UnicodeEncode | ApiErrorKind::JsonDecode | ApiErrorKind::Ssl
    ) {
        return false;
    }
    // :253 — a corrupted provider SSE chunk (jiter) is transient, not a local bug.
    if facts.provider_stream_parse_error {
        return false;
    }
    // :255 — "'NoneType' object is not iterable" TypeErrors are upstream shape mismatches.
    !(facts.error_kind == ApiErrorKind::Type
        && facts.error_text_lower.contains("nonetype")
        && facts.error_text_lower.contains("not iterable"))
}

/// Membership in `RETRYABLE_CLIENT_REASONS` (`error_classifier.py:897-901`). These reasons keep
/// retrying with backoff even when they also carry `should_fallback`.
pub fn retryable_client_reason(reason: &str) -> bool {
    matches!(
        reason,
        "rate_limit"
            | "upstream_rate_limit"
            | "overloaded"
            | "context_overflow"
            | "payload_too_large"
            | "long_context_tier"
            | "thinking_signature"
    )
}

/// `shrink_spent` (`turn_api_error.py:302-304`): the image shrink rung was already spent.
fn shrink_spent(facts: &ApiErrorFacts) -> bool {
    facts.classified_reason == "image_too_large" && facts.image_shrink_retry_attempted
}

/// `reasoning_spent` (`turn_api_error.py:309-312`): the reasoning-disable rung was spent on this
/// route visit, so replaying the identical request cannot help.
fn reasoning_spent(facts: &ApiErrorFacts) -> bool {
    facts.classified_reason == "reasoning_mandatory"
        && facts.reasoning_mandatory_retry_visit == Some(facts.route_visit)
}

/// The `is_client_error` classification inlined at `turn_api_error.py:296-322`.
pub fn is_client_error(facts: &ApiErrorFacts) -> bool {
    let non_retryable_client = !facts.classified_retryable
        && !facts.classified_should_compress
        && !retryable_client_reason(&facts.classified_reason);
    (is_local_validation_error(facts)
        || shrink_spent(facts)
        || reasoning_spent(facts)
        || non_retryable_client)
        && !facts.is_context_length_error
}

/// `attempts_made = min(retry_count, max_retries)` (`turn_api_error.py:376`), computed before the
/// free-tier cooldown bump and used by the max-retries terminal result (`:417`).
pub fn attempts_made(retry_count: i64, max_retries: i64) -> i64 {
    retry_count.min(max_retries)
}

/// The free-tier cooldown bump (`turn_api_error.py:377-380`): an attended free-tier session ends
/// its attempt cycle early, so the effective `retry_count` becomes `max_retries`.
pub fn settle_retry_count(facts: &ApiErrorFacts) -> i64 {
    if facts.is_rate_limited
        && facts.retry_count < facts.max_retries
        && facts.free_tier_cooldown_ends_turn
    {
        facts.max_retries
    } else {
        facts.retry_count
    }
}

/// The fallback gate at `turn_api_error.py:351-352` (`_unclassified_local` at `:351`). The
/// max-retries fallback branch (`:395`) does NOT use this gate — only the client branch does.
pub fn fallback_eligible(facts: &ApiErrorFacts) -> bool {
    let unclassified_local =
        is_local_validation_error(facts) && facts.classified_reason == "unknown";
    facts.classified_should_fallback
        || unclassified_local
        || shrink_spent(facts)
        || reasoning_spent(facts)
}

/// Rebound retry-loop locals plus the action, returned by [`settle_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryOutcome {
    pub verdict: RecoveryVerdict,
    /// `min(retry_count, max_retries)` from `:376` (for the terminal result copy).
    pub attempts_made: i64,
    /// The rebound `retry_count`.
    pub retry_count: i64,
    /// The rebound `compression_attempts` (zeroed only on fallback activation).
    pub compression_attempts: i64,
}

/// Pure branch structure of `settle_unrecovered_error` (`turn_api_error.py:324-444`). Side-effect
/// outcomes are injected on [`ApiErrorFacts`]; no branch here performs a side effect.
pub fn settle_action(facts: &ApiErrorFacts) -> RecoveryOutcome {
    let made = attempts_made(facts.retry_count, facts.max_retries);

    // :324-372 — local validation / non-retryable client errors. The free-tier bump at :374
    // lives in the other arm, so this branch rebinds retry_count only on its explicit resets.
    if is_client_error(facts) {
        if facts.stale_refresh_succeeded {
            // :340-346 — stale-credential self-heal, one retry on the same provider.
            return RecoveryOutcome {
                verdict: RecoveryVerdict::Continue,
                attempts_made: made,
                retry_count: 0,
                compression_attempts: facts.compression_attempts,
            };
        }
        if fallback_eligible(facts)
            && facts.has_pending_fallback
            && facts.fallback_activation_succeeded
        {
            // :358-364 — `retry_count = compression_attempts = 0`, break to the restart handler.
            return RecoveryOutcome {
                verdict: RecoveryVerdict::Break,
                attempts_made: made,
                retry_count: 0,
                compression_attempts: 0,
            };
        }
        // :365-372 — terminal non-retryable client error.
        return RecoveryOutcome {
            verdict: RecoveryVerdict::Return,
            attempts_made: made,
            retry_count: facts.retry_count,
            compression_attempts: facts.compression_attempts,
        };
    }

    // :374-380 — attended free-tier cooldown ends this attempt cycle before the exhaustion test.
    let retry = settle_retry_count(facts);

    // :381-422 — max-retries exhaustion.
    if retry >= facts.max_retries {
        if facts.primary_recovery_succeeded {
            // :384-394 — rebuild the primary client once, fresh attempt cycle.
            return RecoveryOutcome {
                verdict: RecoveryVerdict::Continue,
                attempts_made: made,
                retry_count: 0,
                compression_attempts: facts.compression_attempts,
            };
        }
        if facts.has_pending_fallback && facts.fallback_activation_succeeded {
            // :395-403 — fallback before the auto-recovery ladder.
            return RecoveryOutcome {
                verdict: RecoveryVerdict::Break,
                attempts_made: made,
                retry_count: 0,
                compression_attempts: 0,
            };
        }
        if let Some(action) = facts.ladder_action {
            // :406-414 — the ladder's own action; "continue" resets the retry counter.
            let next_retry = if action == RecoveryVerdict::Continue {
                0
            } else {
                retry
            };
            return RecoveryOutcome {
                verdict: action,
                attempts_made: made,
                retry_count: next_retry,
                compression_attempts: facts.compression_attempts,
            };
        }
        // :415-422 — terminal max-retries result.
        return RecoveryOutcome {
            verdict: RecoveryVerdict::Return,
            attempts_made: made,
            retry_count: retry,
            compression_attempts: facts.compression_attempts,
        };
    }

    // :424-444 — interruptible backoff; redirect is preserved ahead of the stale request.
    if facts.interrupted {
        return RecoveryOutcome {
            verdict: RecoveryVerdict::Return,
            attempts_made: made,
            retry_count: retry,
            compression_attempts: facts.compression_attempts,
        };
    }
    if facts.redirect_pending {
        return RecoveryOutcome {
            verdict: RecoveryVerdict::Break,
            attempts_made: made,
            retry_count: retry,
            compression_attempts: facts.compression_attempts,
        };
    }
    RecoveryOutcome {
        verdict: RecoveryVerdict::Fallthrough,
        attempts_made: made,
        retry_count: retry,
        compression_attempts: facts.compression_attempts,
    }
}
