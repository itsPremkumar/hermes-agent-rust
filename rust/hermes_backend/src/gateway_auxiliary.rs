// F3-Aux: pure decision core for AUXILIARY CLIENTS / FALLBACK CHAINS.
//
// Rust port of the deterministic decisions pinned in
// `migration/fixtures/gateway_auxiliary.json` (generator:
// `migration/gen_gateway_auxiliary_fixtures.py`, which reads the real Python
// sources through `ast` and mirrors them). Sources:
// `agent/auxiliary_client.py` (task/model resolution, configured/main/discovery
// fallback chains, timeout/concurrency caps, same-provider retry gate,
// discovery gate), `agent/auxiliary_error_policy.py` (fallback labels),
// `agent/auxiliary_health.py` (quarantine TTL, profile-scoped health key),
// `agent/auxiliary_task_config.py` (route keys), `hermes_cli/config_effective.py`
// (no DEFAULT_CONFIG merge; fail_closed), `hermes_cli/config_providers.py`
// (api-mode aliases) and `agent/model_metadata.py` (context floor).
//
// Purity contract: no env, filesystem, clock, catalog, config, store, socket,
// network, thread or secret read. Every observation arrives through
// `AuxiliaryFacts`; credentials are opaque presence/auth-type facts and no
// verdict field carries a key, token or error body. Ordering is deterministic:
// entries are sorted by (order, provider, model), deduplicated and capped.
//
// Reuse, not duplication: the api-mode -> Relay operation table comes from
// `hermes_providers::relay::relay_operation_name`. The endpoint host predicate
// in `hermes_providers::endpoint_resolve` is read by the generator's freshness
// assert but the mirrored suffix rule stays local so replay is byte-exact.
//
// PARTIAL - what stays Python-owned: key_env expansion, direct-api/moa alias
// unwrapping, client caching, semaphores, the real HTTP ladder, the
// contextvar profile binding and the regex error classifier. Those produce the
// injected facts; this module only decides.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// Source-pinned defaults (see the fixture generator's ast asserts).
pub const DEFAULT_AUX_TIMEOUT: f64 = 30.0;
pub const COMPRESSION_TIMEOUT_FLOOR: f64 = 300.0;
pub const NO_PROGRESS_DEFAULT: f64 = 60.0;
pub const CEILING_FLOOR: f64 = 600.0;
pub const CEILING_MULTIPLIER: f64 = 4.0;
pub const DEFAULT_TRANSIENT_RETRIES: i64 = 2;
pub const TRANSIENT_RETRIES_MAX: i64 = 6;
pub const UNHEALTHY_TTL_SECONDS: i64 = 600;
pub const MINIMUM_CONTEXT_LENGTH: i64 = 64000;
pub const FAST_MODEL_TASKS: [&str; 1] = ["title_generation"];
pub const TIMEOUT_NO_RETRY_TASKS: [&str; 3] = ["vision", "title_generation", "compression"];
pub const LOCAL_SERVER_ALIASES: [&str; 5] =
    ["ollama", "vllm", "llamacpp", "llama.cpp", "llama-cpp"];
pub const SPECIAL_RELAY_PLATFORMS: [&str; 4] = ["relay", "local", "api_server", "webhook"];

fn default_true() -> bool {
    true
}

// One opaque credential row. No token or key value is ever present.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CredentialFact {
    pub provider: String,
    pub auth_type: String,
    pub present: bool,
    pub valid: bool,
}

// One injected fallback candidate (configured chain, main chain or discovery row).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ChainEntryFact {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_mode: String,
    pub order: i64,
    pub available: bool,
    pub cooling_down: bool,
    pub unhealthy: bool,
    #[serde(default = "default_true")]
    pub credential_present: bool,
    #[serde(default = "default_true")]
    pub context_ok: bool,
}

// The effective `auxiliary.<task>` block (already layered by the host through
// `config_effective.load_user_config_effective` and `auxiliary_task_config`).
// Numeric knobs are kept as raw JSON so a JSON bool (Python treats bool as an
// int) is rejected exactly as `_coerce_positive_timeout` rejects it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct TaskConfigFacts {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_mode: String,
    pub timeout: Value,
    pub no_progress_timeout: Value,
    pub max_concurrency: Value,
    pub transient_retries: Value,
    pub prefer_fast_model: bool,
    pub fast_model: String,
    pub fallback_chain: Vec<ChainEntryFact>,
}

// An already-classified failure signal. The regex classifier stays host-side.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FailureFacts {
    pub reason: String,
    pub retryable: bool,
    pub should_fallback: bool,
    pub should_rotate_credential: bool,
    pub transport: String,
    pub quota_exhausted: bool,
    pub rung_spent: bool,
    pub hook_declines_fallback: bool,
    pub message: String,
}

// Relay funnel facts, including whether the auxiliary call context is bound.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RelayFacts {
    pub relay_url_set: bool,
    pub allow_direct_platforms: bool,
    pub platform: String,
    pub fronted_platforms: Vec<String>,
    pub context_bound: bool,
    pub attempt_count: i64,
}

// Every input to one auxiliary-client decision, supplied by the host.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct AuxiliaryFacts {
    pub task: String,
    // Injected profile-scope binding. False fails closed before any selection.
    pub profile_bound: bool,
    pub requested_provider: String,
    pub requested_model: String,
    pub requested_base_url: String,
    // The main agent's provider gates the built-in discovery chain.
    pub main_provider: String,
    pub task_config: TaskConfigFacts,
    pub explicit_timeout: Value,
    pub credentials: Vec<CredentialFact>,
    pub main_chain: Vec<ChainEntryFact>,
    pub candidates: Vec<ChainEntryFact>,
    pub failure: FailureFacts,
    pub relay: RelayFacts,
    pub fallback_limit: i64,
}

// Why one fallback candidate was passed over.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SkipFact {
    pub label: String,
    pub reason: String,
}

// Timeout / budget caps for the selected auxiliary call.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SequenceVerdict {
    pub effective_timeout: f64,
    pub no_progress_timeout: f64,
    pub max_concurrency: Option<i64>,
    pub transient_retries: i64,
    pub stream_ceiling: f64,
}

// Relay funnel verdict plus the bound call role.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RelayVerdict {
    pub decision: String,
    pub operation: String,
    pub call_role: String,
}

// The complete typed verdict. Field order mirrors the Python mirror exactly.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AuxiliaryVerdict {
    pub verdict: String,
    pub reason: String,
    pub task_class: String,
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_mode: String,
    pub auth_mode: String,
    pub selected_label: String,
    pub fallback_order: Vec<String>,
    pub skips: Vec<SkipFact>,
    pub sequence: SequenceVerdict,
    pub relay: RelayVerdict,
    pub same_provider_retry: bool,
    pub fail_closed: bool,
}

// Pure value coercion. A JSON bool is never a valid positive timeout/limit.
fn positive_f64(raw: &Value) -> Option<f64> {
    match raw {
        Value::Number(number) => {
            let value = number.as_f64()?;
            (value > 0.0).then_some(value)
        }
        Value::String(text) => {
            let value = text.trim().parse::<f64>().ok()?;
            (value > 0.0).then_some(value)
        }
        _ => None,
    }
}

fn positive_i64(raw: &Value) -> Option<i64> {
    match raw {
        Value::Number(number) => {
            let value = number
                .as_i64()
                .or_else(|| number.as_f64().map(|number| number as i64))?;
            (value > 0).then_some(value)
        }
        Value::String(text) => {
            let value = text.trim().parse::<i64>().ok()?;
            (value > 0).then_some(value)
        }
        _ => None,
    }
}

fn signed_i64(raw: &Value) -> Option<i64> {
    match raw {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|number| number as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

// Port of `config_providers._canonical_api_mode` on the source-pinned alias table.
pub fn canonical_mode(raw: &str) -> String {
    let cleaned = raw.trim();
    let mapped = match cleaned.to_lowercase().as_str() {
        "openai" | "openai_chat" | "openai-chat" | "chat-completions" | "chatcompletions" => {
            "chat_completions"
        }
        "responses" | "openai_responses" | "openai-responses" => "codex_responses",
        "anthropic" | "anthropic-messages" | "messages" => "anthropic_messages",
        "bedrock" | "bedrock-converse" => "bedrock_converse",
        _ => return cleaned.to_string(),
    };
    mapped.to_string()
}

// Port of `_normalize_chain_label` (the alias table is source-pinned).
pub fn normalize_provider(raw: &str) -> String {
    let value = raw.trim().to_lowercase();
    match value.as_str() {
        "custom" | "local/custom" => "local/custom".to_string(),
        "codex" => "openai-codex".to_string(),
        _ => value,
    }
}

fn is_local_alias(value: &str) -> bool {
    LOCAL_SERVER_ALIASES.contains(&value)
}

// Task classification from `_get_aux_model_for_provider`,
// `_task_prefers_fast_model`, `_get_task_max_concurrency` and
// `_should_skip_same_provider_retry`.
pub fn task_class(facts: &AuxiliaryFacts) -> &'static str {
    let task = facts.task.trim().to_lowercase();
    if task == "compression" {
        "compression"
    } else if task == "vision" {
        "vision"
    } else if task == "moa_reference" || task == "moa_aggregator" {
        "moa"
    } else if FAST_MODEL_TASKS.contains(&task.as_str()) && facts.task_config.prefer_fast_model {
        "fast"
    } else if TIMEOUT_NO_RETRY_TASKS.contains(&task.as_str()) {
        "critical"
    } else {
        "general"
    }
}

fn endpoint_speaks_anthropic_messages(base_url: &str) -> bool {
    let lowered = base_url.trim().to_lowercase();
    let normalized = lowered.trim_end_matches('/');
    if normalized.ends_with("/anthropic") || normalized.ends_with("/anthropic/v1") {
        return true;
    }
    // The exact-host codec stays in hermes_providers; the injected base URL is
    // already normalized by the host, so only the source-pinned suffix rules run.
    lowered.contains("api.anthropic.com")
        || (lowered.contains("api.kimi.com") && lowered.contains("/coding"))
}

// Port of `_resolve_task_provider_model` over already effective task config.
fn resolve_route(facts: &AuxiliaryFacts) -> (String, String, String, String) {
    let cfg = &facts.task_config;
    let cfg_provider = cfg.provider.trim();
    let cfg_model = cfg.model.trim();
    let cfg_base_url = cfg.base_url.trim();
    let mut api_mode = canonical_mode(&cfg.api_mode);
    let requested_provider = facts.requested_provider.trim();
    let mut requested_model = facts.requested_model.trim();
    let requested_base_url = facts.requested_base_url.trim();
    if requested_model.to_lowercase() == "auto" {
        requested_model = "";
    }
    let mut cfg_model = cfg_model;
    if cfg_model.to_lowercase() == "auto" {
        cfg_model = "";
    }
    let mut model = if requested_model.is_empty() {
        cfg_model.to_string()
    } else {
        requested_model.to_string()
    };
    // A fast-model task with no pinned model uses the already-resolved fast pick.
    if model.is_empty() && task_class(facts) == "fast" {
        model = cfg.fast_model.trim().to_string();
    }

    let req = requested_provider.to_lowercase();
    let cfg_name = cfg_provider.to_lowercase();
    let (mut provider, mut base_url) = if !req.is_empty() && req != "auto" {
        (
            requested_provider.to_string(),
            requested_base_url.to_string(),
        )
    } else if !cfg_name.is_empty() && cfg_name != "auto" {
        (
            cfg_provider.to_string(),
            if requested_base_url.is_empty() {
                cfg_base_url.to_string()
            } else {
                requested_base_url.to_string()
            },
        )
    } else {
        ("auto".to_string(), requested_base_url.to_string())
    };

    // An explicit provider without a base URL adopts the task's configured
    // endpoint when the configured provider is absent or the same (#58515).
    let provider_name = provider.trim().to_lowercase();
    if provider_name != "auto"
        && !provider_name.is_empty()
        && base_url.is_empty()
        && !cfg_base_url.is_empty()
        && (cfg_name.is_empty() || cfg_name == provider_name)
    {
        base_url = cfg_base_url.to_string();
    }
    if !base_url.is_empty()
        && (provider_name.is_empty()
            || provider_name == "auto"
            || provider_name == "custom"
            || provider_name.starts_with("custom:")
            || is_local_alias(&provider_name))
    {
        provider = "custom".to_string();
    }
    if api_mode.is_empty() {
        api_mode = if endpoint_speaks_anthropic_messages(&base_url) {
            "anthropic_messages".to_string()
        } else {
            "chat_completions".to_string()
        };
    }
    (provider.trim().to_string(), model, base_url, api_mode)
}

// Opaque credential lookup: no secret value is read or emitted.
fn auth_mode(facts: &AuxiliaryFacts, provider: &str) -> (String, String) {
    let wanted = provider.trim().to_lowercase();
    let cred = facts
        .credentials
        .iter()
        .find(|row| row.provider.trim().to_lowercase() == wanted);
    let present = cred.is_some_and(|row| row.present && row.valid);
    let auth_type = cred
        .map(|row| row.auth_type.trim().to_lowercase())
        .unwrap_or_default();
    let mode = if matches!(
        wanted.as_str(),
        "vertex" | "google-vertex" | "vertex-ai" | "gcp-vertex" | "vertexai"
    ) || auth_type == "vertex"
    {
        "vertex"
    } else if auth_type == "aws_sdk" || wanted == "bedrock" {
        "aws"
    } else if matches!(
        auth_type.as_str(),
        "oauth" | "oauth_device_code" | "oauth_external" | "oauth_external_unmanaged"
    ) {
        "oauth"
    } else if auth_type == "external_process" {
        "external_process"
    } else if matches!(auth_type.as_str(), "" | "api_key" | "plugin-defined") {
        "api_key"
    } else {
        "none"
    };
    if !present {
        return ("none".to_string(), "missing_credentials".to_string());
    }
    if mode == "none" {
        return ("none".to_string(), "unsupported_auth_type".to_string());
    }
    (mode.to_string(), String::new())
}

// Port of the timeout / budget cap helpers.
pub fn timeout_caps(facts: &AuxiliaryFacts) -> SequenceVerdict {
    let cfg = &facts.task_config;
    let task = facts.task.trim().to_lowercase();
    let configured = positive_f64(&cfg.timeout);
    let effective = positive_f64(&facts.explicit_timeout)
        .or(configured)
        .unwrap_or(DEFAULT_AUX_TIMEOUT);
    let effective = if task == "compression" {
        effective.max(COMPRESSION_TIMEOUT_FLOOR)
    } else {
        effective
    };
    let no_progress = positive_f64(&cfg.no_progress_timeout).unwrap_or(NO_PROGRESS_DEFAULT);
    let max_concurrency = if task == "vision" {
        None
    } else {
        positive_i64(&cfg.max_concurrency)
    };
    let transient_retries = if cfg.transient_retries.is_null() || cfg.transient_retries.is_boolean()
    {
        DEFAULT_TRANSIENT_RETRIES
    } else {
        signed_i64(&cfg.transient_retries)
            .unwrap_or(DEFAULT_TRANSIENT_RETRIES)
            .clamp(0, TRANSIENT_RETRIES_MAX)
    };
    SequenceVerdict {
        effective_timeout: effective,
        no_progress_timeout: no_progress,
        max_concurrency,
        transient_retries,
        stream_ceiling: CEILING_FLOOR.max(CEILING_MULTIPLIER * effective),
    }
}

// The classified failure view used by the ladder decisions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailureView {
    pub reason: String,
    pub label: String,
    pub auth: bool,
    pub rotate: bool,
    pub retryable: bool,
    pub should_fallback: bool,
}

fn reason_label(reason: &str) -> Option<&'static str> {
    match reason {
        "auth" | "auth_permanent" => Some("auth error"),
        "billing" => Some("payment error"),
        "rate_limit" | "upstream_rate_limit" => Some("rate limit"),
        "model_not_found" => Some("model not found"),
        "model_entitlement" => Some("model incompatible with route"),
        "incomplete_response" => Some("invalid provider response"),
        "overloaded" => Some("provider overloaded"),
        "server_error" => Some("server error"),
        "long_context_tier" => Some("long context tier"),
        "timeout" => Some("request timed out"),
        _ => None,
    }
}

fn is_terminal_reason(reason: &str) -> bool {
    matches!(
        reason,
        "content_policy_blocked" | "data_policy_denied" | "guardrail_blocked"
    )
}

// Port of `auxiliary_error_policy.fallback_label` on an injected verdict.
pub fn classify_failure(facts: &AuxiliaryFacts) -> FailureView {
    let fail = &facts.failure;
    let reason = fail.reason.trim().to_lowercase();
    let label = if fail.hook_declines_fallback {
        String::new()
    } else if fail.quota_exhausted || reason == "billing" {
        "payment error".to_string()
    } else if reason == "timeout" {
        if fail.transport == "connection" {
            "connection error".to_string()
        } else {
            "request timed out".to_string()
        }
    } else if let Some(known) = reason_label(&reason) {
        known.to_string()
    } else if is_terminal_reason(&reason) || !(fail.retryable || fail.should_fallback) {
        String::new()
    } else {
        reason.replace('_', " ")
    };
    FailureView {
        auth: matches!(reason.as_str(), "auth" | "auth_permanent") && fail.should_rotate_credential,
        rotate: fail.should_rotate_credential,
        retryable: fail.retryable,
        should_fallback: fail.should_fallback && !label.is_empty(),
        reason,
        label,
    }
}

// Port of `_should_retry_same_provider` + `_should_skip_same_provider_retry`.
pub fn same_provider_retry(facts: &AuxiliaryFacts, fail: &FailureView) -> bool {
    if !fail.retryable {
        return false;
    }
    let task = facts.task.trim().to_lowercase();
    let no_progress = facts
        .failure
        .message
        .to_lowercase()
        .contains("no-progress timeout");
    !(TIMEOUT_NO_RETRY_TASKS.contains(&task.as_str()) && fail.reason == "timeout" && !no_progress)
}

struct CandidateCtx<'a> {
    fail: &'a FailureView,
    failed: &'a str,
    min_ctx: Option<i64>,
    seen_lanes: &'a mut BTreeSet<String>,
    rows: &'a mut Vec<(String, String, String)>,
    skips: &'a mut Vec<SkipFact>,
}

fn consider_candidate(
    entry: &ChainEntryFact,
    label: String,
    require_model: bool,
    ctx: &mut CandidateCtx<'_>,
) {
    let CandidateCtx {
        fail,
        failed,
        min_ctx,
        seen_lanes,
        rows,
        skips,
    } = ctx;
    let failed = *failed;
    let candidate = normalize_provider(&entry.provider);
    let model = entry.model.trim();
    if candidate.is_empty() || (require_model && model.is_empty()) {
        skips.push(SkipFact {
            label,
            reason: "missing_route".to_string(),
        });
        return;
    }
    let lane = format!("{candidate}/{model}").to_lowercase();
    if seen_lanes.contains(&lane) {
        skips.push(SkipFact {
            label,
            reason: "repeated_lane".to_string(),
        });
        return;
    }
    seen_lanes.insert(lane);
    let skip = |reason: &str, label: String, skips: &mut Vec<SkipFact>| {
        skips.push(SkipFact {
            label,
            reason: reason.to_string(),
        });
    };
    if fail.auth && candidate == failed {
        skip("same_provider_auth", label, skips);
        return;
    }
    if entry.unhealthy {
        skip("unhealthy", label, skips);
        return;
    }
    if entry.cooling_down {
        skip("cooling_down", label, skips);
        return;
    }
    if min_ctx.is_some() && !entry.context_ok {
        skip(
            "context_too_small",
            format!("{label} (context_too_small)"),
            skips,
        );
        return;
    }
    if !entry.credential_present {
        skip("missing_credentials", label, skips);
        return;
    }
    if !entry.available {
        skip("unavailable", label, skips);
        return;
    }
    rows.push((candidate, model.to_string(), label));
}

fn sorted_entries(entries: &[ChainEntryFact]) -> Vec<&ChainEntryFact> {
    let mut rows: Vec<&ChainEntryFact> = entries.iter().collect();
    rows.sort_by(|left, right| {
        left.order
            .cmp(&right.order)
            .then_with(|| {
                normalize_provider(&left.provider).cmp(&normalize_provider(&right.provider))
            })
            .then_with(|| {
                left.model
                    .trim()
                    .to_lowercase()
                    .cmp(&right.model.trim().to_lowercase())
            })
    });
    rows
}

// Port of `_try_configured_fallback_chain` + `_try_main_fallback_chain` +
// `_try_discovery_chain`: an ordered walk with explicit skip reasons.
pub fn fallback_walk(
    facts: &AuxiliaryFacts,
    provider: &str,
    fail: &FailureView,
) -> (Vec<String>, Vec<SkipFact>) {
    let is_auto = matches!(provider.trim().to_lowercase().as_str(), "" | "auto");
    let discovery_allowed = matches!(
        facts.main_provider.trim().to_lowercase().as_str(),
        "" | "auto"
    );
    let min_ctx = if facts.task.trim().to_lowercase() == "compression" {
        Some(MINIMUM_CONTEXT_LENGTH)
    } else {
        None
    };
    let failed = normalize_provider(provider);
    let mut rows: Vec<(String, String, String)> = Vec::new();
    let mut skips: Vec<SkipFact> = Vec::new();
    let mut seen_lanes: BTreeSet<String> = BTreeSet::new();

    let mut ctx = CandidateCtx {
        fail,
        failed: &failed,
        min_ctx,
        seen_lanes: &mut seen_lanes,
        rows: &mut rows,
        skips: &mut skips,
    };
    for (index, entry) in sorted_entries(&facts.task_config.fallback_chain)
        .into_iter()
        .enumerate()
    {
        let label = format!("fallback_chain[{index}]({})", entry.provider);
        consider_candidate(entry, label, false, &mut ctx);
    }
    for (index, entry) in facts.main_chain.iter().enumerate() {
        let label = format!("fallback_providers[{index}]({})", entry.provider);
        consider_candidate(entry, label, true, &mut ctx);
    }
    if discovery_allowed {
        for entry in sorted_entries(&facts.candidates) {
            let label = format!("discovery({})", entry.provider);
            consider_candidate(entry, label, false, &mut ctx);
        }
    } else if is_auto {
        skips.push(SkipFact {
            label: "discovery".to_string(),
            reason: "discovery_not_allowed".to_string(),
        });
    }

    // Sort by author order (already applied), dedupe by (provider, model), cap.
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut out: Vec<String> = Vec::new();
    let limit = facts.fallback_limit.max(0) as usize;
    if limit == 0 {
        return (out, skips);
    }
    for (provider, model, _label) in rows {
        let key = (provider.to_lowercase(), model.to_lowercase());
        if !seen.insert(key) {
            continue;
        }
        out.push(if model.is_empty() {
            provider
        } else {
            format!("{provider}/{model}")
        });
        if out.len() == limit {
            break;
        }
    }
    (out, skips)
}

// Auxiliary relay funnel: ownership, the reused codec operation and the
// bound-call role. An unbound context fails closed with no call role.
pub fn relay_decision(facts: &AuxiliaryFacts, api_mode: &str, provider: &str) -> RelayVerdict {
    let relay = &facts.relay;
    let platform = relay.platform.trim().to_lowercase();
    let mut owns = relay.relay_url_set
        && (!relay.allow_direct_platforms
            || relay
                .fronted_platforms
                .iter()
                .any(|value| value.trim().to_lowercase() == platform));
    if SPECIAL_RELAY_PLATFORMS.contains(&platform.as_str()) {
        owns = false;
    }
    // The operation table lives in hermes_providers; call it instead of
    // duplicating the api-mode -> operation mapping here.
    let operation = hermes_providers::relay::relay_operation_name(
        provider,
        Some(&json!({ "api_mode": api_mode })),
    );
    let task = if facts.task.is_empty() {
        "unknown"
    } else {
        facts.task.as_str()
    };
    if !relay.context_bound {
        return RelayVerdict {
            decision: "unbound_context".to_string(),
            operation,
            call_role: String::new(),
        };
    }
    let call_role = format!("auxiliary:{task}");
    let decision = if !owns {
        "direct_allowed"
    } else if hermes_providers::relay::relay_codec_class(api_mode).is_none() {
        "relay_operation_unavailable"
    } else {
        "relay_owns_platform"
    };
    RelayVerdict {
        decision: decision.to_string(),
        operation,
        call_role,
    }
}

fn refused(reason: &str, task_class: &str, sequence: SequenceVerdict) -> AuxiliaryVerdict {
    AuxiliaryVerdict {
        verdict: "refused".to_string(),
        reason: reason.to_string(),
        task_class: task_class.to_string(),
        provider: String::new(),
        model: String::new(),
        base_url: String::new(),
        api_mode: String::new(),
        auth_mode: "none".to_string(),
        selected_label: String::new(),
        fallback_order: Vec::new(),
        skips: Vec::new(),
        sequence,
        relay: RelayVerdict {
            decision: "unbound_context".to_string(),
            operation: String::new(),
            call_role: String::new(),
        },
        same_provider_retry: false,
        fail_closed: true,
    }
}

// The whole decision. No client is built, nothing is sent and no secret is read.
pub fn decide(facts: &AuxiliaryFacts) -> AuxiliaryVerdict {
    let class = task_class(facts);
    let sequence = timeout_caps(facts);
    // Fail closed before any selection: an auxiliary call outside a bound
    // profile scope must never reach a credential (profile-island invariant).
    if !facts.profile_bound {
        return refused("unbound_profile", class, sequence);
    }

    let (mut provider, mut model, base_url, mut api_mode) = resolve_route(facts);
    let (mut auth, auth_reason) = auth_mode(facts, &provider);
    let fail = classify_failure(facts);
    let retry = same_provider_retry(facts, &fail);
    let (order, skips) = fallback_walk(facts, &provider, &fail);

    let mut selected_label = "primary".to_string();
    if provider.is_empty() || provider == "auto" {
        if !matches!(
            facts.main_provider.trim().to_lowercase().as_str(),
            "" | "auto"
        ) {
            return refused("discovery_not_allowed", class, sequence);
        }
        let Some(head) = order.first() else {
            return refused("no_provider_available", class, sequence);
        };
        let mut parts = head.splitn(2, '/');
        provider = parts.next().unwrap_or("").to_string();
        model = parts.next().unwrap_or("").to_string();
        api_mode = canonical_mode(&api_mode);
        // The resolved concrete provider owns the credential, not the `auto` label.
        auth = auth_mode(facts, &provider).0;
        selected_label = format!("discovery({provider})");
    } else if !auth_reason.is_empty() {
        return refused(&auth_reason, class, sequence);
    }

    let relay = relay_decision(facts, &api_mode, &provider);
    let verdict = if fail.should_fallback && !order.is_empty() {
        "fallback"
    } else {
        "routed"
    };
    AuxiliaryVerdict {
        verdict: verdict.to_string(),
        reason: String::new(),
        task_class: class.to_string(),
        provider,
        model,
        base_url,
        api_mode,
        auth_mode: auth,
        selected_label,
        fallback_order: order,
        skips,
        sequence,
        relay,
        same_provider_retry: retry,
        fail_closed: false,
    }
}
