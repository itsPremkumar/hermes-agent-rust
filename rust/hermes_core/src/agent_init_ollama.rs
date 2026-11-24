//! Pure init-time local-server (Ollama) `num_ctx` decisions and compressor clamp.
//!
//! Port of the CPU-bound decision layer of `agent/agent_init_ollama.py`:
//!
//! * [`configure_ollama_num_ctx`] — the real `_configure_ollama_num_ctx`
//!   (`agent_init_ollama.py:10-48`): config override → local-server probe → VRAM cap → log source.
//! * [`clamp_compressor_to_ollama_num_ctx`] — the real
//!   `_clamp_compressor_to_ollama_num_ctx` (`:51-68`): whether the compressor window is reset to the
//!   served `num_ctx`.
//!
//! Every read is injected. `is_local_server`, `query_ollama_num_ctx`, the logger and the compressor's
//! `update_model` are side-effecting boundaries and enter as [`OllamaFacts`] fields; the observable
//! decisions (including which log branch fires and which source label is used) leave as
//! [`OllamaVerdict`]. No filesystem, environment, clock, network, config, LLM or agent read happens
//! here. Source citations are in each field's doc comment and in
//! `migration/gen_agent_init_ollama_fixtures.py`.
//!
//! # Partial — what is intentionally NOT ported
//!
//! The side effects themselves are absent: the `/api/show` HTTP probe, its disk cache, the three
//! `_ra()` log calls' delivery, and `context_compressor.update_model(...)`. Their *arguments* are
//! injected or reported, not executed. A `None` probe result is injected as `detected_num_ctx = 0`
//! because `if _detected and _detected > 0` treats both identically. Python's `int()` accepts exotic
//! inputs (unicode digits, `1_000`); the fixtures use plain decimal strings, signed integers,
//! floats and bools, which `py_int` covers exactly.

use serde_json::Value;

/// The source label in the `num_ctx` info log (`agent_init_ollama.py:47`): chosen by
/// `_override is not None`, *not* by where the final value came from. An invalid override followed
/// by a successful probe still reports `ConfigOverride`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumCtxSource {
    ConfigOverride,
    OllamaProbe,
}

impl NumCtxSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConfigOverride => "model.ollama_num_ctx",
            Self::OllamaProbe => "model max from Ollama /api/show",
        }
    }
}

/// Every read the two helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct OllamaFacts {
    /// `_model_cfg.get("ollama_num_ctx")` (`:14`): `None` covers a missing key, a non-dict
    /// `_model_cfg`, and an explicit `null`. Any other JSON value is passed through `int()` (`:17`).
    pub override_value: Option<Value>,
    /// `is_local_server(agent.base_url, agent.provider)` (`:20`) — the endpoint classification.
    pub is_local_server: bool,
    /// `isinstance(agent.api_key, str)` (`:23`) — a callable Entra token provider is not a string.
    pub api_key_is_string: bool,
    /// `agent.api_key` (`:23`) when it is a string; otherwise irrelevant (coerced to `""`).
    pub api_key: String,
    /// `query_ollama_num_ctx(...)` result (`:24-26`), with Python `None` injected as `0`.
    pub detected_num_ctx: i64,
    /// Whether the probe raised (`:27-28`), which takes the debug branch instead of accepting a value.
    pub detection_raises: bool,
    /// `_config_context_length` (`:33`); `None`/`0` are both injected as `0` (falsy).
    pub config_context_length: i64,
    /// `agent.quiet_mode` (`:42`) — gates the `num_ctx` info log only.
    pub quiet_mode: bool,
    /// `getattr(agent.context_compressor, "context_length", 0) or 0` (`:59`).
    pub compressor_context_length: i64,
    /// `agent.base_url` — passed to the injected probe and to `update_model` (`:24`, `:66`).
    pub base_url: String,
    /// `agent.provider` — passed to the injected local-server check and `update_model` (`:20`, `:67`).
    pub provider: String,
    /// `agent.model` — passed to the injected probe and `update_model` (`:24`, `:66`).
    pub model: String,
    /// `agent.api_mode` — passed to `update_model` (`:68`); it does not change either decision.
    pub api_mode: String,
}

impl OllamaFacts {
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
            override_value: value
                .get("override")
                .filter(|item| !item.is_null())
                .cloned(),
            is_local_server: bool_field("is_local_server"),
            api_key_is_string: bool_field("api_key_is_string"),
            api_key: str_field("api_key"),
            detected_num_ctx: int_field("detected_num_ctx"),
            detection_raises: bool_field("detection_raises"),
            config_context_length: int_field("config_context_length"),
            quiet_mode: bool_field("quiet_mode"),
            compressor_context_length: int_field("compressor_context_length"),
            base_url: str_field("base_url"),
            provider: str_field("provider"),
            model: str_field("model"),
            api_mode: str_field("api_mode"),
        })
    }
}

/// `int(_override)` (`agent_init_ollama.py:17`) over the injected JSON literal.
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|number| number.trunc() as i64)),
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Observable output of the real `_configure_ollama_num_ctx` (`:10-48`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumCtxDecision {
    /// Final `agent._ollama_num_ctx` (`:13`, `:17`, `:26`, `:41`).
    pub num_ctx: Option<i64>,
    /// The `Invalid ollama_num_ctx config value: %r` debug branch (`:18-19`).
    pub invalid_override_logged: bool,
    /// The probe branch was entered: `num_ctx is None and is_local_server(...)` (`:20`).
    pub detection_attempted: bool,
    /// The key handed to `query_ollama_num_ctx` (`:23-24`): `""` for a callable or empty key.
    pub detection_api_key: Option<String>,
    /// The probe returned a positive value and set `num_ctx` (`:25-26`).
    pub detection_accepted: bool,
    /// The `Local server num_ctx detection failed: %s` debug branch (`:27-28`).
    pub detection_failed_logged: bool,
    /// The `Ollama num_ctx capped: %d -> %d ...` info branch (`:37-41`).
    pub cap_applied: bool,
    /// The pre-cap value (`:38`), present iff `cap_applied`.
    pub cap_from: Option<i64>,
    /// `_config_context_length`, the cap target (`:33`, `:41`).
    pub cap_to: i64,
    /// The `Local server num_ctx: will request %d tokens (%s)` info branch (`:42-48`).
    pub info_logged: bool,
    /// The `(... %s)` label (`:47`), present iff `info_logged`.
    pub info_source: Option<NumCtxSource>,
}

/// Observable output of the real `_clamp_compressor_to_ollama_num_ctx` (`:51-68`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClampDecision {
    /// `context_compressor.update_model(...)` was called (`:65-68`).
    pub applied: bool,
    /// The old compressor window (`:59`).
    pub from: i64,
    /// The requested window (`:66`); `0` when no update was made.
    pub to: i64,
}

/// Both init-time decisions in source order, as the caller would observe them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaVerdict {
    pub num_ctx: NumCtxDecision,
    pub clamp: ClampDecision,
}

/// The decision half of `_configure_ollama_num_ctx` (`:10-48`) over injected facts.
pub fn configure_ollama_num_ctx(facts: &OllamaFacts) -> NumCtxDecision {
    // :13-19 — an explicit override is parsed once; a bad value logs and leaves num_ctx unset.
    let mut num_ctx = None;
    let override_present = facts.override_value.is_some();
    let parsed_override = facts.override_value.as_ref().and_then(py_int);
    let invalid_override_logged = override_present && parsed_override.is_none();
    if let Some(value) = parsed_override {
        num_ctx = Some(value);
    }

    // :20-28 — only an unset num_ctx on a local server triggers the injected /api/show probe.
    let detection_attempted = num_ctx.is_none() && facts.is_local_server;
    let detection_api_key = detection_attempted.then(|| {
        if facts.api_key_is_string {
            facts.api_key.clone()
        } else {
            String::new()
        }
    });
    let mut detection_accepted = false;
    let mut detection_failed_logged = false;
    if detection_attempted {
        if facts.detection_raises {
            detection_failed_logged = true;
        } else if facts.detected_num_ctx > 0 {
            num_ctx = Some(facts.detected_num_ctx);
            detection_accepted = true;
        }
    }

    // :31-41 — cap an auto-detected value to model.context_length; never cap an explicit override.
    let cap_to = facts.config_context_length;
    let cap_from =
        num_ctx.filter(|value| *value != 0 && cap_to != 0 && !override_present && *value > cap_to);
    let cap_applied = cap_from.is_some();
    if cap_from.is_some() {
        num_ctx = Some(cap_to);
    }

    // :42-48 — the log's source label keys off override *presence*, not the winning value.
    let info_logged = num_ctx.is_some_and(|value| value != 0) && !facts.quiet_mode;
    let info_source = if info_logged {
        Some(if override_present {
            NumCtxSource::ConfigOverride
        } else {
            NumCtxSource::OllamaProbe
        })
    } else {
        None
    };

    NumCtxDecision {
        num_ctx,
        invalid_override_logged,
        detection_attempted,
        detection_api_key,
        detection_accepted,
        detection_failed_logged,
        cap_applied,
        cap_from,
        cap_to,
        info_logged,
        info_source,
    }
}

/// The decision half of `_clamp_compressor_to_ollama_num_ctx` (`:51-68`).
pub fn clamp_compressor_to_ollama_num_ctx(
    facts: &OllamaFacts,
    num_ctx: Option<i64>,
) -> ClampDecision {
    let window = facts.compressor_context_length;
    let applied = matches!(num_ctx, Some(value) if value > 0 && window > 0 && value < window);
    ClampDecision {
        applied,
        from: window,
        // Python only passes a `context_length` to update_model when the clamp applies.
        to: if applied { num_ctx.unwrap_or(0) } else { 0 },
    }
}

/// Run both init-time decisions in the real call order (configure, then clamp).
pub fn ollama_verdict(facts: &OllamaFacts) -> OllamaVerdict {
    let num_ctx = configure_ollama_num_ctx(facts);
    let clamp = clamp_compressor_to_ollama_num_ctx(facts, num_ctx.num_ctx);
    OllamaVerdict { num_ctx, clamp }
}
