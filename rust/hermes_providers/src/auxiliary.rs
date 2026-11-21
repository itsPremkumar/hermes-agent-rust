//! Pure auxiliary-task route resolution and request funnel shapes (F3-Aux).
//!
//! A side-effect-free port of the *shape* of Hermes' auxiliary routing for side
//! tasks (curator, vision, embeddings, title, session_search, compression, ...).
//! Every external fact is caller-supplied: the config is an injected `Value`,
//! messages/tools are injected values, and the only I/O seam is the
//! [`AuxTransport`] trait — [`NoAuxTransport`] fails closed (no completion is
//! ever produced) and [`SinkAuxTransport`] replays pre-recorded responses.
//! There are no env reads, no filesystem reads, no clock calls and no network.
//!
//! Python owners: `agent/auxiliary_client.py` (`_resolve_task_provider_model`,
//! `_resolve_auto_route`, `_build_call_kwargs`, `_prepare_aux_request`),
//! `agent/auxiliary_task_config.py` (the `auxiliary.<task>` read-time cascade),
//! `hermes_cli/config_defaults.py` (the per-task block shape). Real fallback
//! chains, credential pools, live HTTP and LLM calls are deliberately out of
//! scope. Fixture parity lives in `tests/auxiliary_parity.rs`.

#![forbid(unsafe_code)]

use std::cell::Cell;

use serde_json::{Map, Value, json};

/// Task names mirrored from the `auxiliary:` blocks in
/// `hermes_cli/config_defaults.py`. `Other` carries any plugin-defined task
/// name verbatim so config lookup stays total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuxTask {
    Curator,
    Vision,
    Embeddings,
    Title,
    SessionSearch,
    Compression,
    Approval,
    Review,
    MemoryQueryRewrite,
    ProfileDescriber,
    GoalJudge,
    GroupRouter,
    Monitor,
    Other(String),
}

impl AuxTask {
    /// Parse a wire/task name. `title` and `title_generation` alias [`Self::Title`];
    /// `embedding` and `embeddings` alias [`Self::Embeddings`].
    pub fn parse(name: &str) -> Self {
        match name.trim() {
            "curator" => Self::Curator,
            "vision" => Self::Vision,
            "embedding" | "embeddings" => Self::Embeddings,
            "title" | "title_generation" => Self::Title,
            "session_search" => Self::SessionSearch,
            "compression" => Self::Compression,
            "approval" => Self::Approval,
            "review" => Self::Review,
            "memory_query_rewrite" => Self::MemoryQueryRewrite,
            "profile_describer" => Self::ProfileDescriber,
            "goal_judge" => Self::GoalJudge,
            "group_router" => Self::GroupRouter,
            "monitor" => Self::Monitor,
            other => Self::Other(other.to_string()),
        }
    }

    /// Canonical `auxiliary.<task>` config key (round-trips through [`Self::parse`]).
    pub fn as_str(&self) -> &str {
        match self {
            Self::Curator => "curator",
            Self::Vision => "vision",
            Self::Embeddings => "embeddings",
            Self::Title => "title_generation",
            Self::SessionSearch => "session_search",
            Self::Compression => "compression",
            Self::Approval => "approval",
            Self::Review => "review",
            Self::MemoryQueryRewrite => "memory_query_rewrite",
            Self::ProfileDescriber => "profile_describer",
            Self::GoalJudge => "goal_judge",
            Self::GroupRouter => "group_router",
            Self::Monitor => "monitor",
            Self::Other(name) => name,
        }
    }
}

/// Which rung of the precedence cascade supplied a route field. Ordered so
/// `.max()` yields the highest participating rung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RouteSource {
    Unresolved = 0,
    MainModel = 1,
    AuxDefault = 2,
    TaskOverride = 3,
}

impl RouteSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unresolved => "unresolved",
            Self::MainModel => "main_model",
            Self::AuxDefault => "aux_default",
            Self::TaskOverride => "task_override",
        }
    }
}

/// The resolved route for one auxiliary task. `None` fields mean the cascade
/// had no usable value — callers must fail closed rather than guess.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxRoute {
    pub task: AuxTask,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub source: RouteSource,
}

impl AuxRoute {
    /// Deterministic record (insertion-ordered) for byte-exact fixture replay.
    pub fn to_value(&self) -> Value {
        json!({
            "task": self.task.as_str(),
            "provider": self.provider,
            "model": self.model,
            "base_url": self.base_url,
            "source": self.source.as_str(),
        })
    }
}

/// A usable config value: trimmed, non-empty, and — for provider/model — not
/// the `"auto"` sentinel that Python treats as "inherit the main model".
fn meaningful(value: Option<&Value>, allow_auto: bool) -> Option<String> {
    let text = value?.as_str()?.trim();
    if text.is_empty() || (allow_auto && text.eq_ignore_ascii_case("auto")) {
        return None;
    }
    Some(text.to_string())
}

/// First meaningful value for `key` across the ordered rungs.
fn pick(
    blocks: &[(Option<&Value>, RouteSource)],
    key: &str,
    allow_auto: bool,
) -> (Option<String>, Option<RouteSource>) {
    for (block, source) in blocks {
        if let Some(value) = block.and_then(|block| block.get(key)) {
            if let Some(text) = meaningful(Some(value), allow_auto) {
                return (Some(text), Some(*source));
            }
        }
    }
    (None, None)
}

/// Resolve the route for `task` with pure precedence:
///
/// `auxiliary.<task>.*` > `auxiliary.default.*` (or top-level `auxiliary.*`)
/// > `model.*` (the main model). No env, filesystem or clock reads.
pub fn resolve_aux_route(task: AuxTask, injected_config: &Value) -> AuxRoute {
    let aux = injected_config.get("auxiliary").filter(|v| v.is_object());
    let task_block = aux.and_then(|aux| aux.get(task.as_str()));
    let default_block = aux
        .and_then(|aux| aux.get("default"))
        .filter(|v| v.is_object())
        .or(aux);
    let main = injected_config.get("model").filter(|v| v.is_object());

    let blocks = [
        (task_block, RouteSource::TaskOverride),
        (default_block, RouteSource::AuxDefault),
        (main, RouteSource::MainModel),
    ];
    let (provider, provider_source) = pick(&blocks, "provider", true);
    let (model, model_source) = pick(&blocks, "model", true);
    let (base_url, base_source) = pick(&blocks, "base_url", false);

    let source = [provider_source, model_source, base_source]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(RouteSource::Unresolved);

    AuxRoute {
        task,
        provider,
        model,
        base_url,
        source,
    }
}

/// Build the canonical request funnel record from injected facts only.
///
/// Wire fields (`model`, `messages`, `tools`) mirror
/// `agent.auxiliary_client._build_call_kwargs`; the route facts (`task`,
/// `source`, `provider`, `base_url`) mirror the route info `_prepare_aux_request`
/// publishes alongside the kwargs. Key order is fixed for byte-exact replay.
pub fn build_aux_request(
    task: AuxTask,
    messages: &Value,
    tools: &Value,
    route: &AuxRoute,
) -> Value {
    let mut record = Map::new();
    record.insert("task".to_string(), Value::String(task.as_str().to_string()));
    record.insert(
        "source".to_string(),
        Value::String(route.source.as_str().to_string()),
    );
    record.insert(
        "provider".to_string(),
        route.provider.clone().map_or(Value::Null, Value::String),
    );
    record.insert(
        "model".to_string(),
        route.model.clone().map_or(Value::Null, Value::String),
    );
    record.insert(
        "base_url".to_string(),
        route.base_url.clone().map_or(Value::Null, Value::String),
    );
    record.insert("messages".to_string(), messages.clone());
    record.insert(
        "tools".to_string(),
        if tools.is_array() {
            tools.clone()
        } else {
            Value::Array(Vec::new())
        },
    );
    Value::Object(record)
}

/// An injected completion result: status plus body, never produced by I/O here.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxResponse {
    pub status: u16,
    pub body: Value,
}

/// Typed result of one auxiliary completion attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum AuxCompletion {
    Success { text: String },
    Failed,
}

impl AuxCompletion {
    /// Deterministic record for byte-exact fixture replay.
    pub fn to_value(&self) -> Value {
        match self {
            Self::Success { text } => json!({"kind": "success", "text": text}),
            Self::Failed => json!({"kind": "failed"}),
        }
    }
}

/// Interpret an injected responses body the way
/// `agent.auxiliary_client._validate_llm_response` reads a chat completion.
pub fn parse_aux_completion(response: &AuxResponse) -> AuxCompletion {
    if response.status != 200 {
        return AuxCompletion::Failed;
    }
    let Some(text) = response
        .body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    else {
        return AuxCompletion::Failed;
    };
    AuxCompletion::Success {
        text: text.to_string(),
    }
}

/// The only external-fact seam. Implementations never perform real I/O.
pub trait AuxTransport {
    fn complete(&self, route: &AuxRoute, request: &Value) -> AuxCompletion;
}

/// Fail-closed default: no transport, so no completion is ever produced.
pub struct NoAuxTransport;

impl AuxTransport for NoAuxTransport {
    fn complete(&self, _route: &AuxRoute, _request: &Value) -> AuxCompletion {
        AuxCompletion::Failed
    }
}

/// Replays a queue of pre-recorded responses (one per `complete`). Once
/// exhausted it fails closed just like [`NoAuxTransport`].
pub struct SinkAuxTransport {
    responses: Vec<AuxResponse>,
    next: Cell<usize>,
}

impl SinkAuxTransport {
    pub fn new(responses: Vec<AuxResponse>) -> Self {
        Self {
            responses,
            next: Cell::new(0),
        }
    }

    pub fn once(response: AuxResponse) -> Self {
        Self::new(vec![response])
    }
}

impl AuxTransport for SinkAuxTransport {
    fn complete(&self, _route: &AuxRoute, _request: &Value) -> AuxCompletion {
        let index = self.next.get();
        self.next.set(index.saturating_add(1));
        match self.responses.get(index) {
            Some(response) => parse_aux_completion(response),
            None => AuxCompletion::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_names_round_trip() {
        assert_eq!(
            AuxTask::parse("title_generation").as_str(),
            "title_generation"
        );
        assert_eq!(AuxTask::parse("  title ").as_str(), "title_generation");
        assert_eq!(AuxTask::parse("embedding").as_str(), "embeddings");
        assert_eq!(
            AuxTask::parse("custom.task"),
            AuxTask::Other("custom.task".to_string())
        );
    }

    #[test]
    fn cascade_precedence_and_fail_closed() {
        let config = json!({
            "auxiliary": {
                "default": {"provider": "gemini", "model": "gemini-flash"},
                "vision": {"model": "vision-small"}
            },
            "model": {"provider": "openai", "model": "gpt-main"}
        });
        let route = resolve_aux_route(AuxTask::Vision, &config);
        assert_eq!(route.provider.as_deref(), Some("gemini"));
        assert_eq!(route.model.as_deref(), Some("vision-small"));
        assert_eq!(route.source, RouteSource::TaskOverride);

        let empty = resolve_aux_route(AuxTask::Curator, &json!({}));
        assert_eq!(empty.source, RouteSource::Unresolved);
        assert_eq!(empty.provider, None);
    }

    #[test]
    fn sink_replays_and_no_transport_fails_closed() {
        let route = resolve_aux_route(AuxTask::Compression, &json!({}));
        let request = build_aux_request(
            AuxTask::Compression,
            &json!([{"role": "user", "content": "x"}]),
            &json!([]),
            &route,
        );
        assert_eq!(
            NoAuxTransport.complete(&route, &request),
            AuxCompletion::Failed
        );

        let sink = SinkAuxTransport::once(AuxResponse {
            status: 200,
            body: json!({"choices": [{"message": {"content": "ok"}}]}),
        });
        assert_eq!(
            sink.complete(&route, &request),
            AuxCompletion::Success {
                text: "ok".to_string()
            }
        );
        assert_eq!(sink.complete(&route, &request), AuxCompletion::Failed);
    }
}
