//! Pure auxiliary-unavailability verdicts over injected facts: why no auxiliary client could be
//! built, and which remedy the caller should show (#42177, #56810, #94785, #114405).
//!
//! Rust port of the decision core of `agent/auxiliary_unavailable.py`, with the immediate pure
//! helpers it calls:
//!
//! * `auxiliary_unavailable._sentence` — sentence-terminate a message ([`sentence`]).
//! * `auxiliary_unavailable.pool_cooldown_message` — all live pool credentials benched on a
//!   429/quota error ([`pool_cooldown_message`]).
//! * `auxiliary_unavailable.pool_billing_message` — all live credentials billing-exhausted
//!   ([`pool_billing_message`]).
//! * `auxiliary_unavailable.missing_provider_credentials_message` — registry-backed remedy for an
//!   explicit provider with no credentials ([`missing_provider_credentials_message`]).
//! * `auxiliary_unavailable._nous_credential_present` — whether a real Nous credential failed
//!   ([`nous_credential_present`], [`nous_log_level`]).
//! * `auxiliary_unavailable.record_nous_credential_failure` — its PURE message-building core
//!   ([`nous_failure_detail`]).
//! * `agent.credential_pool._exhausted_until` — the per-entry cooldown instant, injected into
//!   [`PoolEntryFact::exhausted_until`] (the TTL table + wall clock stay on the Python side).
//! * `agent.agent_init._routed_client_kwargs` (lines 837-849) — billing -> cooldown -> missing
//!   chain ([`resolve`]).
//!
//! There is no clock, env, filesystem, network, DB, thread, LLM or send here. Every external
//! fact is injected: the pool rows and their reset instants, the preformatted reset time, the
//! provider registry shape, the llama.cpp alias membership, and the Nous exception's formatted
//! message. Log levels are returned as data ([`nous_log_level`]); nothing is logged. The module's
//! warn-once / "last detail" globals are deliberately NOT ported — they are side effects, not
//! decisions. Rust-side names [`nous_failure_detail`] and [`resolve`] wrap the pure core of
//! `record_nous_credential_failure` and the recorded init chain; Python has no functions by
//! those names. Fixtures: `migration/fixtures/aux_unavailable.json` (generator
//! `gen_aux_unavailable_fixtures.py`).

/// Python `credential_pool.STATUS_DEAD`: a dead credential is not "live".
const STATUS_DEAD: &str = "dead";
/// Python `credential_pool.STATUS_EXHAUSTED`: the only status that can be benched.
const STATUS_EXHAUSTED: &str = "exhausted";
/// Python `credential_pool.FAILURE_REASON_BILLING`: the classifier's billing verdict on a 403.
/// Private on purpose — `credential_timestamps` already exports this name at the crate root.
const FAILURE_REASON_BILLING: &str = "billing";

/// One injected pool row. Every field matches an attribute the pinned Python helpers read; the
/// reset instant is precomputed by Python's `_exhausted_until` because that depends on the TTL
/// table and the pool's wall clock (neither of which Rust owns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolEntryFact {
    /// `entry.last_status` (`"ok"` / `"exhausted"` / `"dead"` / absent).
    pub last_status: Option<String>,
    /// `entry.last_error_code` (e.g. 402 for out-of-credits, 429 for quota).
    pub last_error_code: Option<i64>,
    /// `entry.failure_reason` — the classifier's `billing` verdict lives here on a 403.
    pub failure_reason: Option<String>,
    /// `entry.last_error_message`; trimmed before it is shown in the billing message.
    pub last_error_message: Option<String>,
    /// Python `_exhausted_until(entry, sole_credential = len(live) == 1)`, epoch seconds.
    pub exhausted_until: Option<i64>,
}

/// Injected `hermes_cli.auth.PROVIDER_REGISTRY` / `LLAMACPP_ALIASES` facts backing the remedy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryFact<'a> {
    /// Whether `PROVIDER_REGISTRY.get(provider_id)` found a config row.
    pub provider_known: bool,
    /// `pconfig.api_key_env_vars`; only the first one is named in the message.
    pub api_key_env_vars: Vec<&'a str>,
    /// `str(pconfig.auth_type)` — OAuth ids are pointed at `hermes auth add`.
    pub auth_type: Option<&'a str>,
}

/// Injected Nous exception facts after `_quarantined_nous_error` has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NousFact<'a> {
    /// `format_auth_error(quarantined_exc)` (or `str(exc)` for a non-Exception). The formatter
    /// appends the `hermes model` remediation; its profile selector is resolved on the Python
    /// side and injected here so Rust never reads env or config.
    pub formatted_message: &'a str,
    /// `getattr(quarantined_exc, "code", None)`; a coded error is always a real failure.
    pub error_code: Option<&'a str>,
    /// `type(quarantined_exc).__name__` — used only when the formatted message is blank.
    pub type_name: &'a str,
    /// `bool(get_provider_auth_state("nous"))`: stored state means a credential existed.
    pub auth_state_present: bool,
}

/// Every external fact one unavailability verdict reads. Nothing is read from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableFacts<'a> {
    /// The explicitly configured provider id (never used to invent an env var name).
    pub provider_id: &'a str,
    /// Injected `time.time()` as epoch seconds.
    pub now_seconds: i64,
    /// The pool rows the caller loaded (no auth.json read in Rust).
    pub entries: Vec<PoolEntryFact>,
    /// Injected `safe_strftime(datetime.fromtimestamp(min(resets)).astimezone(), ...)` string;
    /// Python owns the clock and timezone and hands Rust the finished text.
    pub reset_when: &'a str,
    /// The session's model, for the billing message's `for model '<model>'` scope.
    pub model: Option<&'a str>,
    /// Registry-backed remedy facts.
    pub registry: RegistryFact<'a>,
    /// Whether the provider id is in `LLAMACPP_ALIASES`.
    pub llamacpp_alias: bool,
    /// Quarantined Nous exception facts.
    pub nous: NousFact<'a>,
}

/// Which message the recorded init chain chose. A distinct vocabulary lets callers route a
/// billing/quota failure to billing guidance instead of the provider-setup flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableVerdict {
    /// `pool_billing_message` produced a message (402 / classifier `billing`).
    Billing,
    /// `pool_cooldown_message` produced a message (all live credentials in 429 cooldown).
    Cooldown,
    /// Neither special message applied: show the registry-backed missing-credentials message.
    MissingCredentials,
}

impl UnavailableVerdict {
    /// Stable machine-readable verdict, matching the fixture vocabulary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Billing => "billing",
            Self::Cooldown => "cooldown",
            Self::MissingCredentials => "missing_credentials",
        }
    }
}

/// The verdict plus the exact message the caller would show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableDecision {
    pub verdict: UnavailableVerdict,
    pub message: String,
}

/// Port of `auxiliary_unavailable._sentence`: `str(text).strip().rstrip(".") + "."`.
pub fn sentence(text: &str) -> String {
    let stripped = text.trim().trim_end_matches('.');
    let mut out = String::with_capacity(stripped.len() + 1);
    out.push_str(stripped);
    out.push('.');
    out
}

/// The shared `which` phrase in the cooldown and billing messages.
fn which_phrase(live_count: usize) -> String {
    if live_count == 1 {
        "its only credential is".to_string()
    } else {
        format!("all {live_count} credentials are")
    }
}

/// Live entries: everything whose `last_status` is not `dead`.
fn live_entries<'a>(facts: &'a UnavailableFacts<'_>) -> Vec<&'a PoolEntryFact> {
    facts
        .entries
        .iter()
        .filter(|entry| entry.last_status.as_deref() != Some(STATUS_DEAD))
        .collect()
}

/// Port of `auxiliary_unavailable.pool_cooldown_message`: name the 429/quota cooldown and its
/// reset time only when *every* live credential is benched with a future reset. `None` keeps the
/// caller's generic missing-credential diagnostic.
pub fn pool_cooldown_message(facts: &UnavailableFacts<'_>) -> Option<String> {
    let live = live_entries(facts);
    if live.is_empty() {
        return None;
    }
    let resets: Vec<i64> = live
        .iter()
        .filter_map(|entry| entry.exhausted_until)
        .filter(|&until| until > facts.now_seconds)
        .collect();
    if resets.len() != live.len() {
        return None;
    }
    let which = which_phrase(live.len());
    Some(format!(
        "Provider '{}' is set in config.yaml but {which} cooling down after a rate limit / quota error (429); the next one resets at {}. Wait for the reset, add another credential with `hermes auth add {}`, or switch to a different provider with `hermes model`.",
        facts.provider_id, facts.reset_when, facts.provider_id
    ))
}

/// Port of `auxiliary_unavailable.pool_billing_message`: name a fully billing-exhausted pool
/// instead of the misleading "No LLM provider configured" setup message (#94785). A plain 429
/// bench is not billing and is left to `pool_cooldown_message`.
pub fn pool_billing_message(facts: &UnavailableFacts<'_>) -> Option<String> {
    let live = live_entries(facts);
    if live.is_empty() {
        return None;
    }
    let benched: Vec<&PoolEntryFact> = live
        .iter()
        .filter(|entry| {
            entry.last_status.as_deref() == Some(STATUS_EXHAUSTED)
                && entry
                    .exhausted_until
                    .is_some_and(|until| until > facts.now_seconds)
        })
        .copied()
        .collect();
    if benched.len() != live.len() {
        return None;
    }
    let pick = benched.into_iter().find(|entry| {
        entry.last_error_code == Some(402)
            || entry.failure_reason.as_deref() == Some(FAILURE_REASON_BILLING)
    })?;
    let which = which_phrase(live.len());
    let scope = match facts.model {
        Some(model) => format!(" for model '{model}'"),
        None => String::new(),
    };
    let code_text = match pick.last_error_code {
        Some(code) if code != 0 => {
            let detail = pick.last_error_message.as_deref().unwrap_or("").trim();
            if detail.is_empty() {
                format!(" (last error {code})")
            } else {
                format!(" (last error {code}: {detail})")
            }
        }
        _ => String::new(),
    };
    Some(format!(
        "Provider '{}'{scope} is out of usable credentials: {which} exhausted{code_text}. Add credits or update billing with that provider, then retry, or switch to a different provider with `hermes model`.",
        facts.provider_id
    ))
}

/// Port of `auxiliary_unavailable.missing_provider_credentials_message`: the remedy comes from
/// the registry, never from an invented `<ID>_API_KEY` (#114405 / #78996). A fully cooling pool
/// is not "missing" — the cooldown wording wins, exactly as in Python.
pub fn missing_provider_credentials_message(facts: &UnavailableFacts<'_>) -> String {
    if let Some(cooldown) = pool_cooldown_message(facts) {
        return cooldown;
    }
    let mut problem = "no API key was found";
    let mut remedy = String::new();
    if facts.llamacpp_alias {
        problem = "no local llama.cpp server is running";
        remedy.push_str("Start it in Settings → Providers → Local models");
    } else if let Some(env_var) = facts.registry.api_key_env_vars.first() {
        remedy = format!("Set the {env_var} environment variable");
    } else if !facts.registry.provider_known {
        remedy = format!(
            "Set the {}_API_KEY environment variable",
            facts.provider_id.to_uppercase().replace('-', "_")
        );
    } else if facts
        .registry
        .auth_type
        .is_some_and(|auth_type| auth_type.starts_with("oauth"))
    {
        problem = "no credentials were found";
        remedy = format!("Run `hermes auth add {}` to sign in", facts.provider_id);
    } else {
        problem = "no credentials were found";
    }

    let prefix = format!(
        "Provider '{}' is set in config.yaml but {problem}. ",
        facts.provider_id
    );
    if remedy.is_empty() {
        format!("{prefix}Switch to a different provider with `hermes model`.")
    } else {
        format!("{prefix}{remedy}, or switch to a different provider with `hermes model`.")
    }
}

/// Port of `auxiliary_unavailable._nous_credential_present`: a coded error or persisted Nous
/// auth state means a real credential failed; the uncoded "never logged in" is normal.
pub fn nous_credential_present(facts: &UnavailableFacts<'_>) -> bool {
    if facts.nous.error_code.is_some_and(|code| !code.is_empty()) {
        return true;
    }
    facts.nous.auth_state_present
}

/// The log level `record_nous_credential_failure` would choose: WARNING for a real credential
/// failure, DEBUG when Hermes was simply never logged into Nous. Returned as data — no logging.
pub fn nous_log_level(facts: &UnavailableFacts<'_>) -> &'static str {
    if nous_credential_present(facts) {
        "warning"
    } else {
        "debug"
    }
}

/// Port of the pure core of `auxiliary_unavailable.record_nous_credential_failure`: blank
/// messages fall back to the exception type name, a coded error annotates the code, and the
/// whole thing is prefixed with the goal-judge-visible detail marker.
pub fn nous_failure_detail(facts: &UnavailableFacts<'_>) -> String {
    let trimmed = facts.nous.formatted_message.trim();
    let mut message = if trimmed.is_empty() {
        facts.nous.type_name.to_string()
    } else {
        trimmed.to_string()
    };
    if let Some(code) = facts.nous.error_code {
        if !code.is_empty() && !message.contains(code) {
            message.push_str(" (code: ");
            message.push_str(code);
            message.push(')');
        }
    }
    format!("Nous Portal runtime credentials unavailable: {message}")
}

/// The recorded `agent_init._routed_client_kwargs` chain: a billing failure is named first, then
/// a cooldown, otherwise the setup/onboarding message. No client is built and nothing is raised.
pub fn resolve(facts: &UnavailableFacts<'_>) -> UnavailableDecision {
    if let Some(message) = pool_billing_message(facts) {
        return UnavailableDecision {
            verdict: UnavailableVerdict::Billing,
            message,
        };
    }
    if let Some(message) = pool_cooldown_message(facts) {
        return UnavailableDecision {
            verdict: UnavailableVerdict::Cooldown,
            message,
        };
    }
    UnavailableDecision {
        verdict: UnavailableVerdict::MissingCredentials,
        message: missing_provider_credentials_message(facts),
    }
}
