//! Pure API-request assembly decisions (F4 / turn loop, Loop-A).
//!
//! Port of the CPU-bound decision layer of `agent/turn_api_request.py` — the copy-on-write
//! per-request header set, the tool-schema override, the Codex preflight gate, the OpenRouter
//! empty-response cache bypass, the one-shot user-turn attribution headers, the LLM-middleware
//! fallback and the MoA prepared-request attachment. Every fact is injected — no filesystem,
//! environment, clock, config, lock, agent, network or LLM read. Source citations are in each
//! doc comment and in `migration/gen_api_request_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`apply_extra_header`] — the real named pure helper `_set_extra_header`
//!   (`agent/turn_api_request.py:36-40`). Its `api_kwargs` argument is represented by the ordered
//!   `extra_headers` pairs the caller supplies; the Python body's
//!   `dict(api_kwargs.get("extra_headers") or {})` is reproduced as a fresh, ordered copy.
//! * [`build_request_decision`] — the pure decision slices of `build_request_payload`
//!   (`:113-179`), `_apply_user_turn_request_headers` (`:43-57`) and the tail of
//!   `build_api_request` (`:206-222`). The branch order and literals are byte-faithful.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! `build_request_payload` / `build_api_request` are side-effecting orchestration: stream
//! delivery reset, reasoning-echo re-application, prompt-cache re-decoration, image stripping,
//! tool observation, `agent._build_api_kwargs`, `sanitize_outbound_kwargs`, the transport
//! preflight call, the middleware call, hook firing, the debug dump and the `route_answer`
//! registry lookup. None of those is reconstructed here: their observable decisions enter as
//! [`ApiRequestFacts`] fields and their side-effect products (payload, trace, result dict) are
//! deliberately absent. The `HERMES_DUMP_REQUESTS` debug branch (`:206-207`) is an environment
//! read and is likewise outside this pure layer.

use serde_json::Value;

/// The real `ApiRequestBuild.action` literal (`turn_api_request.py:24-33`, `:177`, `:222`): every
/// build falls through to the caller; the dataclass never returns another action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiRequestAction {
    Fallthrough,
}

impl ApiRequestAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fallthrough => "fallthrough",
        }
    }
}

/// The pure output of one attempt's request assembly over injected facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRequestVerdict {
    /// Always `"fallthrough"` — `ApiRequestBuild.action` (:24-33, :177, :222).
    pub action: ApiRequestAction,
    /// Final `api_kwargs["extra_headers"]` in insertion order after the OpenRouter (`:155-157`)
    /// and user-turn (`:43-57`) copy-on-write header sets.
    pub extra_headers: Vec<(String, String)>,
    /// `tools_for_api == agent.tools` (:139): when false, `_build_api_kwargs` receives the explicit
    /// `tools_for_api` override (:141-142).
    pub pass_tools_override: bool,
    /// `agent.api_mode == "codex_responses"` (:146): whether the transport preflight runs.
    pub codex_preflight: bool,
    /// `drop_replay_item_ids(agent.base_url)` (:150), observed only when preflight runs.
    pub drop_replay_item_ids: bool,
    /// `agent._is_codex_backend()` (:151), observed only when preflight runs.
    pub sanitize_harmony_tokens: bool,
    /// `agent._empty_content_retries > 0 and agent._is_openrouter_url()` (:155-157).
    pub openrouter_cache_bypass: bool,
    /// `getattr(agent, "_is_user_initiated_turn", False)` (:49-51): this build consumed the flag.
    pub consumed_user_turn_flag: bool,
    /// The middleware raised (:158-173), so `dict(api_kwargs)` / `[]` were rebound.
    pub middleware_fallback: bool,
    /// `_moa_prepared_request is not None and agent.provider == "moa"` (`:213`) and the live
    /// client consumes it (`:214`): `api_kwargs["_moa_prepared_request"]` was attached (:215).
    pub attach_moa_prepared_request: bool,
}

/// Every read the request-assembly decisions make, injected as literal facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRequestFacts {
    /// `agent.provider or ""` (:54, :213).
    pub provider: String,
    /// `agent.api_mode` (:146) — compared to the literal `"codex_responses"`.
    pub api_mode: String,
    /// `agent.base_url or ""` (:55, :150).
    pub base_url: String,
    /// `agent.model or ""` (:56).
    pub model: String,
    /// `api_kwargs.get("extra_headers") or {}` before the request-local sets (:38), in insertion
    /// order. Python dicts preserve order; a repeated key keeps its first position.
    pub base_extra_headers: Vec<(String, String)>,
    /// `tools_for_api == agent.tools` (:139) — the tool-schema decision.
    pub tools_for_api_is_agent_tools: Option<bool>,
    /// `agent._empty_content_retries` (:155).
    pub empty_content_retries: i64,
    /// `agent._is_openrouter_url()` (:155).
    pub is_openrouter_url: bool,
    /// `drops_replay_item_ids(agent.base_url)` (:150).
    pub drops_replay_item_ids: bool,
    /// `agent._is_codex_backend()` (:151).
    pub is_codex_backend: bool,
    /// `getattr(agent, "_is_user_initiated_turn", False)` (:49).
    pub is_user_initiated_turn: bool,
    /// `route_answer("request_headers", ...)` (`:53-57`), in dict insertion order. The registry
    /// lookup is a side effect and is injected as these entries.
    pub request_headers: Vec<(String, String)>,
    /// Whether `apply_llm_request_middleware` returned a payload (:158-169) instead of raising.
    pub middleware_succeeded: bool,
    /// `_moa_prepared_request is not None` (:213).
    pub moa_prepared_request_present: bool,
    /// `_moa_client_consumes_prepared_request(agent.client)` (:214) — re-read live client.
    pub moa_client_consumes_prepared_request: bool,
}

/// Parse an ordered JSON array of `[key, value]` pairs into a header list. Malformed entries are
/// skipped rather than panicking; this is the only conversion from the fixture representation.
fn pairs_field(value: &Value, key: &str) -> Vec<(String, String)> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|pair| {
                    let pair = pair.as_array()?;
                    let name = pair.first()?.as_str()?.to_string();
                    let entry = pair.get(1)?.as_str()?.to_string();
                    Some((name, entry))
                })
                .collect()
        })
        .unwrap_or_default()
}

impl ApiRequestFacts {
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
            provider: str_field("provider"),
            api_mode: str_field("api_mode"),
            base_url: str_field("base_url"),
            model: str_field("model"),
            base_extra_headers: pairs_field(value, "base_extra_headers"),
            tools_for_api_is_agent_tools: value
                .get("tools_for_api_is_agent_tools")
                .and_then(Value::as_bool),
            empty_content_retries: int_field("empty_content_retries"),
            is_openrouter_url: bool_field("is_openrouter_url"),
            drops_replay_item_ids: bool_field("drops_replay_item_ids"),
            is_codex_backend: bool_field("is_codex_backend"),
            is_user_initiated_turn: bool_field("is_user_initiated_turn"),
            request_headers: pairs_field(value, "request_headers"),
            middleware_succeeded: bool_field("middleware_succeeded"),
            moa_prepared_request_present: bool_field("moa_prepared_request_present"),
            moa_client_consumes_prepared_request: bool_field(
                "moa_client_consumes_prepared_request",
            ),
        })
    }
}

/// Copy-on-write header set — faithful to the real `_set_extra_header`
/// (`turn_api_request.py:36-40`). Python's `dict(api_kwargs.get("extra_headers") or {})` becomes a
/// fresh ordered copy of `headers`; assigning an existing key keeps its position, a new key is
/// appended. The input slice is never mutated, matching the "dict may be shared with transport
/// defaults" rationale.
pub fn apply_extra_header(
    headers: &[(String, String)],
    key: &str,
    value: &str,
) -> Vec<(String, String)> {
    let mut updated = headers.to_vec();
    if let Some(index) = updated.iter().position(|(name, _)| name == key) {
        updated[index].1 = value.to_string();
    } else {
        updated.push((key.to_string(), value.to_string()));
    }
    updated
}

/// The pure request-assembly decision over injected facts, in the original source order.
///
/// Branch order matters where two header sets touch the same key: the OpenRouter cache bypass
/// (`:155-157`) is applied before the user-turn attribution headers (`:43-57`), exactly as in
/// `build_request_payload` (:157 follows :155).
pub fn build_request_decision(facts: &ApiRequestFacts) -> ApiRequestVerdict {
    // :139-142 — tool-schema override for a fallback/per-attempt tool list.
    let pass_tools_override = facts.tools_for_api_is_agent_tools == Some(false);

    // :146-152 — Codex preflight: the two kwargs are meaningful only on that route.
    let codex_preflight = facts.api_mode == "codex_responses";
    let drop_replay_item_ids = codex_preflight && facts.drops_replay_item_ids;
    let sanitize_harmony_tokens = codex_preflight && facts.is_codex_backend;

    // :155-157 — an empty-response retry must bypass OpenRouter's replay cache.
    let openrouter_cache_bypass = facts.empty_content_retries > 0 && facts.is_openrouter_url;
    let mut extra_headers = facts.base_extra_headers.clone();
    if openrouter_cache_bypass {
        extra_headers = apply_extra_header(&extra_headers, "X-OpenRouter-Cache", "false");
    }

    // :43-57 — the one-shot turn flag is consumed even if the route returns no headers.
    let consumed_user_turn_flag = facts.is_user_initiated_turn;
    if consumed_user_turn_flag {
        for (key, value) in &facts.request_headers {
            extra_headers = apply_extra_header(&extra_headers, key, value);
        }
    }

    // :158-173 — middleware failure keeps the unmodified payload and an empty trace.
    let middleware_fallback = !facts.middleware_succeeded;

    // :206-222 — the MoA handshake key is added last, after middleware/hooks/debug dumps.
    let attach_moa_prepared_request = facts.moa_prepared_request_present
        && facts.provider == "moa"
        && facts.moa_client_consumes_prepared_request;

    ApiRequestVerdict {
        action: ApiRequestAction::Fallthrough,
        extra_headers,
        pass_tools_override,
        codex_preflight,
        drop_replay_item_ids,
        sanitize_harmony_tokens,
        openrouter_cache_bypass,
        consumed_user_turn_flag,
        middleware_fallback,
        attach_moa_prepared_request,
    }
}
