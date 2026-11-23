//! F8 voice-turn-route **pure core**: voice route targeting, context fit, reasoning shaping,
//! session-view shaping and the begin-turn routing verdict — with every external fact injected.
//!
//! Rust port of the pinned facts recorded in `migration/fixtures/voice_route.json` (generator:
//! `migration/gen_voice_route_fixtures.py`). This module never reads the user's config, a model
//! catalog, a clock, an env var or a credential; it opens no socket, starts no audio device and
//! calls no model. It is a decision core only, so the Python reference can be verified
//! byte-for-byte before any side effect is wired.
//!
//! The helpers mirror `agent/voice_turn_route.py`:
//!
//! * [`route_target`] mirrors `_route_target` — the entry to bind, or `None` when the slot follows
//!   the main model. The two fact-supplying calls it makes in Python
//!   (`_get_aux_model_for_provider`, `expand_direct_api_alias`) are injected as
//!   [`VoiceFacts::aux_model_for_provider`] / `expanded_provider` / `expanded_base_url`.
//! * [`fits`] mirrors `_fits` — the injected `threshold_tokens` / `estimated_tokens` stand in for
//!   the compressor threshold and `estimate_request_tokens_rough`.
//! * [`lowest_effort`] mirrors `_lowest_effort` — the static knowledge about which reasoning wire
//!   refuses a disable is injected as `reasoning_floor_known` / `codex_resolved_effort` /
//!   `mandatory_thinking`.
//! * [`voice_reasoning`] mirrors `_voice_reasoning` — a thinking-OFF config becomes the lowest
//!   valid level where OFF is not an option.
//! * [`session_own_fields`] mirrors `_SessionRuntimeView.__init__` — what a surface reports as the
//!   SESSION's own runtime mid voice turn (the voice route is never reported as the chat setting).
//! * [`decide_voice_route`] is the pure decision core of `begin_voice_turn_route`: unmarked,
//!   no-route-no-effort, effort-only, bound, or a bind-failed / context-too-large fallback.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! Route binding, credential-pool commitment, prompt-identity rewrite, warning emission and the
//! end-of-turn restore all remain in the impure caller. This slice ports only the pure decisions:
//! which route a voice turn would take, whether it fits, the reasoning config it would install,
//! the session view it would report and the verdict it would reach. There is no real audio input,
//! `GPT-Live` delegation, TTS/STT, clock or network anywhere in this module.

use serde_json::{Map, Value};

/// `agent/voice_turn_route.py::TASK` — the auxiliary task name for the voice route.
pub const TASK: &str = "voice_chat";
/// `agent/auxiliary_reasoning_floor.py::REASONING_FLOOR_EFFORT`.
pub const REASONING_FLOOR_EFFORT: &str = "low";
/// Reason emitted when `bind_route_entry` refused the voice provider.
pub const REASON_PROVIDER_NOT_CONFIGURED: &str = "provider not configured";
/// Reason emitted when the voice model's context cannot hold the request.
pub const REASON_CONTEXT_TOO_LARGE: &str = "the conversation is larger than its context window";

/// The pure verdict of one marked voice turn at bind time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceVerdict {
    /// The turn was not marked (`_voice_turn_pending` was false): no route work happened.
    Unmarked,
    /// No target and no configured effort: the main model runs the turn unchanged.
    NoRouteNoEffort,
    /// No target, but an effort was configured: only the reasoning config is reshaped.
    EffortOnly,
    /// The voice route was bound (and, when configured, its reasoning config shaped).
    Bound,
    /// Bind failed; the turn falls back to the main model with a one-time warning.
    FallbackProviderNotConfigured,
    /// The request does not fit the voice model's compressor threshold; main model instead.
    FallbackContextTooLarge,
}

impl VoiceVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            VoiceVerdict::Unmarked => "unmarked",
            VoiceVerdict::NoRouteNoEffort => "no_route_no_effort",
            VoiceVerdict::EffortOnly => "effort_only",
            VoiceVerdict::Bound => "bound",
            VoiceVerdict::FallbackProviderNotConfigured => "fallback_provider_not_configured",
            VoiceVerdict::FallbackContextTooLarge => "fallback_context_too_large",
        }
    }
}

/// A parsed reasoning effort config (`hermes_constants.parse_reasoning_effort` output shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningConfig {
    pub enabled: bool,
    /// The wire level; absent for `{"enabled": False}`.
    pub effort: Option<String>,
}

/// The entry the pure core resolved for the voice turn (the three routing fields of the target
/// dict; the impure caller merges the rest of the auxiliary config through unchanged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRouteTarget {
    pub provider: String,
    pub model: String,
    pub base_url: String,
}

/// One pure voice-turn decision plus the data the impure caller needs to act on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceDecision {
    pub verdict: VoiceVerdict,
    /// The target that was attempted, when a route entry was resolved.
    pub target: Option<VoiceRouteTarget>,
    /// Human reason for a fallback; empty on every non-fallback verdict.
    pub reason: String,
    /// The reasoning config to install; `None` when no effort was configured or a fallback happened.
    pub reasoning_config: Option<ReasoningConfig>,
    /// Whether the caller should return `agent._cached_system_prompt or system_prompt`.
    pub use_cached_prompt: bool,
}

/// Every fact the pure helpers need, supplied by the caller. No field is read from the process
/// environment, a config file, a model catalog, an audio device or a clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceFacts {
    // `begin_voice_turn_route`
    /// `getattr(agent, "_voice_turn_pending", False)`.
    pub voice_turn_pending: bool,
    /// Whether `agent._cached_system_prompt` exists (the caller's `or system_prompt` fallback).
    pub has_cached_prompt: bool,
    /// The parsed `auxiliary.voice_chat.reasoning_effort` config.
    pub effort: Option<ReasoningConfig>,
    /// Whether `bind_route_entry` succeeded (returned a non-`None` route).
    pub bind_ok: bool,

    // `_route_target` inputs (config + the two injected fact-supplying call results)
    pub cfg_provider: String,
    pub cfg_model: String,
    pub cfg_base_url: String,
    pub agent_provider: String,
    pub agent_model: String,
    /// Unused by the decision core; carried so callers can bind the injected base URL verbatim.
    pub agent_base_url: String,
    /// Injected result of `_get_aux_model_for_provider(provider, prefer_fast=True)`.
    pub aux_model_for_provider: String,
    /// Injected result of `expand_direct_api_alias(provider, base_url or None)`.
    pub expanded_provider: String,
    pub expanded_base_url: String,

    // `_fits` inputs
    /// `agent.context_compressor.threshold_tokens or 0`.
    pub threshold_tokens: i64,
    /// Injected result of `estimate_request_tokens_rough(messages, system_prompt, tools)`.
    pub estimated_tokens: i64,

    // `_lowest_effort` inputs
    pub api_mode: String,
    /// Whether `known_reasoning_floor(off, provider, base_url, model, TASK) is not off`.
    pub reasoning_floor_known: bool,
    /// Injected first element of `_resolve_reasoning` on the Codex Responses route.
    pub codex_resolved_effort: Option<String>,
    /// Injected `_model_matches(model, _MANDATORY_THINKING_CLAUDE_SUBSTRINGS)`.
    pub mandatory_thinking: bool,
}

impl Default for VoiceFacts {
    fn default() -> Self {
        Self {
            voice_turn_pending: true,
            has_cached_prompt: false,
            effort: None,
            bind_ok: true,
            cfg_provider: "auto".to_string(),
            cfg_model: String::new(),
            cfg_base_url: String::new(),
            agent_provider: "openai".to_string(),
            agent_model: "gpt-main".to_string(),
            agent_base_url: String::new(),
            aux_model_for_provider: "gpt-4.1-mini".to_string(),
            expanded_provider: "openai".to_string(),
            expanded_base_url: String::new(),
            threshold_tokens: 0,
            estimated_tokens: 0,
            api_mode: "chat_completions".to_string(),
            reasoning_floor_known: false,
            codex_resolved_effort: None,
            mandatory_thinking: false,
        }
    }
}

/// `agent/voice_turn_route.py::_route_target` — the entry to bind, or `None` when the slot
/// follows the main model (`auto` + no model). The injected expansion results are authoritative
/// when non-empty; a caller that has not computed them falls back to the resolved provider/base.
pub fn route_target(facts: &VoiceFacts) -> Option<VoiceRouteTarget> {
    let mut provider = facts.cfg_provider.trim().to_lowercase();
    let cfg_model = facts.cfg_model.trim().to_string();
    let base_url = facts.cfg_base_url.trim().to_string();

    if provider.is_empty() || provider == "auto" || provider == "main" {
        if !base_url.is_empty() {
            provider = "custom".to_string();
        } else if !cfg_model.is_empty() {
            provider = facts.agent_provider.trim().to_lowercase();
        } else {
            return None;
        }
    }

    let model = if cfg_model.is_empty() {
        facts.aux_model_for_provider.trim().to_string()
    } else {
        cfg_model
    };
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    // Source order: the Python compares `provider` to `str(agent.provider or "").lower()`
    // (lower-cased, NOT stripped) and `model` to `agent.model` verbatim.
    if base_url.is_empty()
        && provider == facts.agent_provider.to_lowercase()
        && model == facts.agent_model
    {
        return None;
    }

    Some(VoiceRouteTarget {
        provider: if facts.expanded_provider.is_empty() {
            provider
        } else {
            facts.expanded_provider.clone()
        },
        model,
        base_url: if facts.expanded_base_url.is_empty() {
            base_url
        } else {
            facts.expanded_base_url.clone()
        },
    })
}

/// `agent/voice_turn_route.py::_fits` — a zero threshold means "no limit"; otherwise the
/// request must be strictly under the voice model's compressor threshold.
pub fn fits(facts: &VoiceFacts) -> bool {
    if facts.threshold_tokens == 0 {
        return true;
    }
    facts.estimated_tokens < facts.threshold_tokens
}

/// `agent/voice_turn_route.py::_lowest_effort` — the weakest enabled level the active route
/// accepts when reasoning cannot be switched OFF, else `None`. Static knowledge only.
pub fn lowest_effort(facts: &VoiceFacts) -> Option<String> {
    if facts.reasoning_floor_known {
        return Some(REASONING_FLOOR_EFFORT.to_string());
    }
    match facts.api_mode.as_str() {
        "codex_responses" => match facts.codex_resolved_effort.as_deref() {
            None | Some("none") => None,
            Some(other) => Some(other.to_string()),
        },
        "anthropic_messages" => {
            if facts.mandatory_thinking {
                Some(REASONING_FLOOR_EFFORT.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `agent/voice_turn_route.py::_voice_reasoning` — a thinking-OFF config becomes the lowest
/// valid level where OFF is not an option; any other config is returned unchanged.
pub fn voice_reasoning(facts: &VoiceFacts, effort: &ReasoningConfig) -> ReasoningConfig {
    if effort.enabled {
        return effort.clone();
    }
    match lowest_effort(facts) {
        Some(lowest) if !lowest.is_empty() => ReasoningConfig {
            enabled: true,
            effort: Some(lowest),
        },
        _ => effort.clone(),
    }
}

/// JSON shape of a parsed reasoning config (`{"enabled": ..., "effort": ...}`).
pub fn reasoning_config_value(config: &ReasoningConfig) -> Value {
    let mut map = Map::new();
    map.insert("enabled".to_string(), Value::Bool(config.enabled));
    if let Some(effort) = &config.effort {
        map.insert("effort".to_string(), Value::String(effort.clone()));
    }
    Value::Object(map)
}

/// Inverse of [`reasoning_config_value`]; `None` for anything that is not a parsed config.
pub fn reasoning_config_from_value(value: &Value) -> Option<ReasoningConfig> {
    let enabled = value.get("enabled")?.as_bool()?;
    let effort = value
        .get("effort")
        .and_then(Value::as_str)
        .filter(|level| !level.is_empty())
        .map(str::to_string);
    Some(ReasoningConfig { enabled, effort })
}

/// `agent/voice_turn_route.py::_SessionRuntimeView.__init__` — the session's own model/provider/
/// base URL/API mode (plus the Anthropic base URL alias and the given reasoning config), never
/// the live voice route's. Missing snapshot keys are simply absent from the result.
pub fn session_own_fields(
    snapshot: &Map<String, Value>,
    reasoning_config: Option<&ReasoningConfig>,
) -> Map<String, Value> {
    let mut own = Map::new();
    for name in [
        "model",
        "provider",
        "requested_provider",
        "base_url",
        "api_mode",
    ] {
        if let Some(value) = snapshot.get(name) {
            own.insert(name.to_string(), value.clone());
        }
    }
    if let Some(value) = snapshot.get("anthropic_base_url") {
        own.insert("_anthropic_base_url".to_string(), value.clone());
    }
    own.insert(
        "reasoning_config".to_string(),
        reasoning_config
            .map(reasoning_config_value)
            .unwrap_or(Value::Null),
    );
    own
}

/// Pure decision core of `agent/voice_turn_route.py::begin_voice_turn_route` (source lines
/// 137-173). The fallback branch returns before the effort is applied, exactly as the source
/// does; the bound and effort-only branches install the shaped reasoning config.
pub fn decide_voice_route(facts: &VoiceFacts) -> VoiceDecision {
    if !facts.voice_turn_pending {
        return VoiceDecision {
            verdict: VoiceVerdict::Unmarked,
            target: None,
            reason: String::new(),
            reasoning_config: None,
            use_cached_prompt: false,
        };
    }

    let target = route_target(facts);
    let effort = facts.effort.clone();
    if target.is_none() && effort.is_none() {
        return VoiceDecision {
            verdict: VoiceVerdict::NoRouteNoEffort,
            target: None,
            reason: String::new(),
            reasoning_config: None,
            use_cached_prompt: false,
        };
    }

    let mut reason = String::new();
    let mut verdict = VoiceVerdict::EffortOnly;
    if target.is_some() {
        if !facts.bind_ok {
            reason = REASON_PROVIDER_NOT_CONFIGURED.to_string();
            verdict = VoiceVerdict::FallbackProviderNotConfigured;
        } else if !fits(facts) {
            reason = REASON_CONTEXT_TOO_LARGE.to_string();
            verdict = VoiceVerdict::FallbackContextTooLarge;
        } else {
            verdict = VoiceVerdict::Bound;
        }
    }

    let reasoning_config = if reason.is_empty() {
        effort.as_ref().map(|config| voice_reasoning(facts, config))
    } else {
        None
    };

    VoiceDecision {
        verdict,
        target,
        reason,
        reasoning_config,
        use_cached_prompt: facts.has_cached_prompt,
    }
}
