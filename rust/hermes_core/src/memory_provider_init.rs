//! Pure memory-provider-init decisions over injected facts.
//!
//! `agent/agent_init_memory_provider.py` has exactly six real defs (found by grep, no invented
//! helpers): `_unavailable_warning_key` (:21-26), `_warn_once` (:29-37),
//! `_warn_memory_provider_unavailable` (:40-54), `resolve_memory_provider` (:57-89),
//! `_stored_transcript_kwargs` (:92-109) and `_memory_provider_init_kwargs` (:112-156). This module
//! ports the decision cores of the FIRST FIVE. Every fact is injected — no plugin import,
//! filesystem, home/env, config, session store, provider probe, logger or user sink read. Source
//! citations and the exact Python functions executed are in
//! `migration/gen_memory_provider_init_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`unavailable_warning_key`] — the `(hermes_home_key(get_hermes_home()), name, kind)` triple
//!   of `_unavailable_warning_key` (:21-26). Both impure lookups are injected as
//!   [`MemProviderFacts::home_key`].
//! * [`warn_once_decision`] — the once-per-(home, name, kind) guard of `_warn_once` (:29-37):
//!   emit and add when the key is absent, suppress when present. The log/sink writes are not
//!   performed; only the decision is reported.
//! * [`unavailable_warning_message`] — the exact user-facing string built by
//!   `_warn_memory_provider_unavailable` (:40-54), including Python `repr` of the name and the
//!   optional `" {reason}"` suffix. (The literal `~/.hermes/.env` text is a verbatim user-facing
//!   copy, not a path computation.)
//! * [`stored_transcript_kwargs`] — the `resumed` / `message_count` decision of
//!   `_stored_transcript_kwargs` (:92-109): a falsy `_session_db` yields `(false, 0)`; otherwise
//!   `resumed = count > 0 and latest assistant row id is not None`. The store-vs-DB read branch
//!   is collapsed into the injected `message_count` / `assistant_row_id` facts because both paths
//!   produce the same two values.
//! * [`resolve_memory_provider`] — the full branch order of `resolve_memory_provider` (:57-89):
//!   first load → parked notice (kind `parked`, early return) → once-only catalog recovery →
//!   installed-but-failed-load notice (kind `load`) → availability short-circuit →
//!   once-only `unavailable_reason()` probe and `unavailable` warning. Plugin load/dir/parked and
//!   `recover_at_startup` results are injected facts.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `_memory_provider_init_kwargs` (:112-156) is **not** duplicated here: its pure kwargs slice
//!   is already ported as `hermes_core::agent_init_params::memory_provider_kwargs` (which also
//!   embeds the small `resumed = message_count > 0 && assistant_row_id.is_some()` slice of
//!   `_stored_transcript_kwargs`). That overlap is confined to those two literals; the complete
//!   `_stored_transcript_kwargs` decision (including the falsy-DB guard) is distinct and ported
//!   here as [`stored_transcript_kwargs`].
//! * The process-global `_warned_unavailable_providers` set is not mutated. `warn_once_decision`
//!   reports emit/suppress over an injected [`MemProviderFacts::warned_keys`] snapshot, and
//!   `resolve_memory_provider` returns its own [`ResolveVerdict::warned_keys_after`] projection.
//! * `load_memory_provider`, `find_provider_dir`, `parked_provider_notice`, `recover_at_startup`,
//!   `provider.is_available()`, `provider.unavailable_reason()` and the `say`/logger sinks are all
//!   side effects; they are injected as booleans/strings and never executed. The load-failure
//!   notice is ported as a fixed message over the injected name.
//! * `py_repr_str` covers the quote choice, backslash, newline/tab/CR and C0/C1 controls. Exotic
//!   non-printable Unicode code points (Python's `\\u`/`\\U` escapes) are not represented; fixture
//!   names use ASCII/printable text where both renderings agree.

use serde_json::Value;

/// The real default of the `kind` parameter of `_unavailable_warning_key` / `_warn_once`.
pub const DEFAULT_KIND: &str = "unavailable";

/// The `(home_key, name, kind)` triple returned by `_unavailable_warning_key` (:21-26). A tuple so
/// it round-trips through the fixture's JSON array without an invented schema.
pub type WarningKey = (String, String, String);

/// Every read the five helpers make, injected as literal facts. Missing/wrong-typed keys take
/// literal defaults; no panicking parse is used on a production path.
#[derive(Debug, Clone, PartialEq)]
pub struct MemProviderFacts {
    /// Provider name passed to every real helper.
    pub name: String,
    /// Warning kind (`_unavailable_warning_key`'s `kind`, default `"unavailable"`).
    pub kind: String,
    /// Injected `hermes_home_key(get_hermes_home())` (:25).
    pub home_key: String,
    /// The current `_warned_unavailable_providers` snapshot (:18, :32, :81).
    pub warned_keys: Vec<WarningKey>,
    /// Message handed to `_warn_once` in its direct decision case (:29).
    pub message: String,
    /// `reason` handed to `_warn_memory_provider_unavailable` in its direct case (:40).
    pub reason: String,
    /// `bool(agent._session_db)` of `_stored_transcript_kwargs` (:99).
    pub db_present: bool,
    /// Injected store/DB `message_count` (:103-108).
    pub session_message_count: i64,
    /// Injected latest assistant row id (:105, :108); `None` when no such row exists.
    pub assistant_row_id: Option<i64>,
    /// Whether the first `load_memory_provider(name)` returned a provider (:61).
    pub first_load_available: bool,
    /// `parked_provider_notice(name)` (:63); empty string means falsy.
    pub parked_notice: String,
    /// Whether `find_provider_dir(name)` was truthy at :68 (before recovery).
    pub provider_dir_before: bool,
    /// Whether `recover_at_startup(name, say=say)` returned true (:72).
    pub recovered: bool,
    /// Whether the second `load_memory_provider(name)` returned a provider (:73).
    pub second_load_available: bool,
    /// Whether `find_provider_dir(name)` was truthy at :75 (after recovery).
    pub provider_dir_after: bool,
    /// Result of `provider.is_available()` (:79).
    pub provider_is_available: bool,
    /// Result of `provider.unavailable_reason()` (:85).
    pub unavailable_reason: String,
    /// Whether `provider.unavailable_reason()` raised (:84-87) — reason stays `""`.
    pub unavailable_reason_failed: bool,
}

impl MemProviderFacts {
    /// Parse a fixture row's `facts` object. Missing/wrong-typed keys take literal defaults.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| matches!(value.get(key), Some(Value::Bool(b)) if *b);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let keys = value
            .get("warned_keys")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let triple = item.as_array()?;
                        Some((
                            triple.first()?.as_str()?.to_string(),
                            triple.get(1)?.as_str()?.to_string(),
                            triple.get(2)?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            name: str_field("name"),
            kind: {
                let kind = str_field("kind");
                if kind.is_empty() {
                    DEFAULT_KIND.to_string()
                } else {
                    kind
                }
            },
            home_key: str_field("home_key"),
            warned_keys: keys,
            message: str_field("message"),
            reason: str_field("reason"),
            db_present: bool_field("db_present"),
            session_message_count: value
                .get("session_message_count")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            assistant_row_id: value.get("assistant_row_id").and_then(Value::as_i64),
            first_load_available: bool_field("first_load_available"),
            parked_notice: str_field("parked_notice"),
            provider_dir_before: bool_field("provider_dir_before"),
            recovered: bool_field("recovered"),
            second_load_available: bool_field("second_load_available"),
            provider_dir_after: bool_field("provider_dir_after"),
            provider_is_available: bool_field("provider_is_available"),
            unavailable_reason: str_field("unavailable_reason"),
            unavailable_reason_failed: bool_field("unavailable_reason_failed"),
        })
    }
}

/// The once-per-(home, name, kind) emit/suppress decision of `_warn_once` (:29-37).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct WarnDecision {
    /// `true` when the key was not yet warned (so the message would be logged/ handed to `say`).
    pub emitted: bool,
    /// The de-dup key that `_unavailable_warning_key` produced.
    pub key: WarningKey,
}

/// The `resumed` / `message_count` pair returned by `_stored_transcript_kwargs` (:92-109).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TranscriptKwargs {
    pub resumed: bool,
    pub message_count: i64,
}

/// What `resolve_memory_provider` returns (:57-89): the loaded provider or `None`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub enum ResolvedProvider {
    #[serde(rename = "provider")]
    Provider,
    #[serde(rename = "none")]
    None,
}

/// The full pure outcome of `resolve_memory_provider` over injected facts.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ResolveVerdict {
    pub resolved: ResolvedProvider,
    /// Messages handed to `say` by `_warn_once` during the call, in source order.
    pub emitted_messages: Vec<String>,
    /// The de-dup set after the call, sorted by `(home_key, name, kind)` for fixture stability.
    pub warned_keys_after: Vec<WarningKey>,
    /// Whether `provider.unavailable_reason()` was probed (:85) — skipped once already warned.
    pub reason_probed: bool,
    /// Whether `provider.is_available()` was probed (:79) — short-circuited when no provider.
    pub availability_probed: bool,
}

/// The full pure verdict over the injected memory-provider-init facts.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MemProviderVerdict {
    pub warning_key: WarningKey,
    pub warn_decision: WarnDecision,
    pub unavailable_message: String,
    pub transcript_kwargs: TranscriptKwargs,
    pub resolve: ResolveVerdict,
}

/// Python `repr()` of a string, for the `{name!r}` of `_warn_memory_provider_unavailable` (:49).
fn py_repr_str(value: &str) -> String {
    let has_single = value.contains('\'');
    let has_double = value.contains('"');
    let quote = if has_single && !has_double { '"' } else { '\'' };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `_unavailable_warning_key` (:21-26) with the impure home lookup injected as `facts.home_key`.
pub fn unavailable_warning_key(facts: &MemProviderFacts, name: &str, kind: &str) -> WarningKey {
    (facts.home_key.clone(), name.to_string(), kind.to_string())
}

/// The decision core of `_warn_once` (:29-37): emit and add when absent, suppress when present.
pub fn warn_once_decision(
    facts: &MemProviderFacts,
    name: &str,
    _message: &str,
    kind: &str,
) -> WarnDecision {
    // The message is never inspected by `_warn_once`: only the de-dup key controls emission.
    let key = unavailable_warning_key(facts, name, kind);
    WarnDecision {
        emitted: !facts.warned_keys.contains(&key),
        key,
    }
}

/// The exact message `_warn_memory_provider_unavailable` (:48-54) builds. `reason` is the
/// provider's `unavailable_reason()` hint; an empty string appends nothing.
pub fn unavailable_warning_message(name: &str, reason: &str) -> String {
    let mut message = format!(
        "⚠ Memory provider {} is selected but reports unavailable — external memory is disabled \
         for this session (built-in memory still works). Check the provider's credentials/config \
         with 'hermes memory status'. Note: systemd/gateway services do not inherit ~/.hermes/.env \
         automatically; set any required variables in the service environment.",
        py_repr_str(name)
    );
    if !reason.is_empty() {
        message.push(' ');
        message.push_str(reason);
    }
    message
}

/// The literal installed-but-failed-load notice of `resolve_memory_provider` (:76-78). It uses
/// raw `'{name}'` single quotes (an f-string insert), not `repr`.
fn load_failure_message(name: &str) -> String {
    format!(
        "⚠ Memory provider '{name}' is installed but failed to load, so external memory is off for \
         this session (built-in memory still works). The log names the error; `hermes memory status` \
         shows the plugin's state."
    )
}

/// The decision core of `_stored_transcript_kwargs` (:92-109).
pub fn stored_transcript_kwargs(facts: &MemProviderFacts) -> TranscriptKwargs {
    let count = if facts.db_present {
        facts.session_message_count
    } else {
        0
    };
    TranscriptKwargs {
        resumed: count > 0 && facts.assistant_row_id.is_some(),
        message_count: count,
    }
}

/// The decision core of `resolve_memory_provider` (:57-89) in the original branch order.
pub fn resolve_memory_provider(facts: &MemProviderFacts) -> ResolveVerdict {
    let name = facts.name.as_str();
    let mut warned: Vec<WarningKey> = facts.warned_keys.clone();
    let mut emitted: Vec<String> = Vec::new();
    let mut reason_probed = false;
    let mut availability_probed = false;

    // `provider = load_memory_provider(name)` (first load).
    let mut provider_present = facts.first_load_available;

    if !provider_present {
        // `parked = parked_provider_notice(name)`; truthy → warn and never re-install.
        if !facts.parked_notice.is_empty() {
            let key = unavailable_warning_key(facts, name, "parked");
            if !warned.contains(&key) {
                warned.push(key);
                emitted.push(facts.parked_notice.clone());
            }
            return ResolveVerdict {
                resolved: ResolvedProvider::None,
                emitted_messages: emitted,
                warned_keys_after: {
                    warned.sort();
                    warned
                },
                reason_probed,
                availability_probed,
            };
        }
        // `if find_provider_dir(name) is None:` — fetch from the catalog once.
        if !facts.provider_dir_before && facts.recovered {
            provider_present = facts.second_load_available;
        }
        // `if provider is None and find_provider_dir(name) is not None:` — installed but failing.
        if !provider_present && facts.provider_dir_after {
            let key = unavailable_warning_key(facts, name, "load");
            if !warned.contains(&key) {
                warned.push(key);
                emitted.push(load_failure_message(name));
            }
        }
    }

    // `if provider is None or provider.is_available(): return provider`.
    if !provider_present {
        return ResolveVerdict {
            resolved: ResolvedProvider::None,
            emitted_messages: emitted,
            warned_keys_after: {
                warned.sort();
                warned
            },
            reason_probed,
            availability_probed,
        };
    }
    availability_probed = true;
    if facts.provider_is_available {
        return ResolveVerdict {
            resolved: ResolvedProvider::Provider,
            emitted_messages: emitted,
            warned_keys_after: {
                warned.sort();
                warned
            },
            reason_probed,
            availability_probed,
        };
    }

    // `if _unavailable_warning_key(name) not in _warned_unavailable_providers:` — probe once.
    let key = unavailable_warning_key(facts, name, DEFAULT_KIND);
    if !warned.contains(&key) {
        reason_probed = true;
        let reason = if facts.unavailable_reason_failed {
            ""
        } else {
            facts.unavailable_reason.as_str()
        };
        warned.push(key);
        emitted.push(unavailable_warning_message(name, reason));
    }

    ResolveVerdict {
        resolved: ResolvedProvider::None,
        emitted_messages: emitted,
        warned_keys_after: {
            warned.sort();
            warned
        },
        reason_probed,
        availability_probed,
    }
}

/// The full pure memory-provider-init verdict, in the original source order.
pub fn mem_provider_verdict(facts: &MemProviderFacts) -> MemProviderVerdict {
    let name = facts.name.as_str();
    let kind = facts.kind.as_str();
    MemProviderVerdict {
        warning_key: unavailable_warning_key(facts, name, kind),
        warn_decision: warn_once_decision(facts, name, &facts.message, kind),
        // The direct `_warn_memory_provider_unavailable` case uses `reason` unconditionally;
        // `unavailable_reason_failed` only gates the probe inside `resolve_memory_provider`.
        unavailable_message: unavailable_warning_message(name, &facts.reason),
        transcript_kwargs: stored_transcript_kwargs(facts),
        resolve: resolve_memory_provider(facts),
    }
}
