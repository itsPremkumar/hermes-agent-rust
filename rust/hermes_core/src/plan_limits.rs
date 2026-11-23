//! Pure usage-window plan-limit decisions and limit copy (F4).
//!
//! The CPU-bound, no-I/O layer of `agent/plan_limits.py`: the single "what a full allowance
//! blocks" rule, the credits step past a limit, and the copy every surface renders. Every
//! input is an injected fact (or an already-cached catalog dict); no filesystem, environment,
//! clock, config, network, lock, agent, portal cache or LLM call. Nothing switches a model.
//!
//! # What is ported (with source citations)
//!
//! * [`is_free`] — the pure suffix rule of `plan_limits.py::is_free` (`:106-117`): an empty id
//!   or a `:free` id is decided here; the catalog branch (`hermes_cli.models._is_model_free`,
//!   which reads cached data and fails closed) is injected as `catalog_free`.
//! * [`model_label`] — literal port of `plan_limits.py::model_label` (`:133-136`).
//! * [`blocking_gauge`] — literal port of `plan_limits.py::blocking_gauge` (`:141-149`) over
//!   injected gauge facts and the injected `free` / `top_tier` marks. `SCOPE_ALL` and
//!   `SCOPE_TOP_TIER` are the constants from `agent/usage_gauges.py:20-21`. Of several full
//!   gauges, `max(resets_at_ms or 0)` binds (Python's `max` keeps the first on ties).
//! * [`is_blocked`] — the `blocking_gauge(...) is not None` decision of
//!   `plan_limits.py::is_blocked` (`:163-165`); `free` / `top_tier` are injected because the
//!   real function derives them from the cached catalog via `is_free` / `is_top_tier`.
//! * [`credits_action`] — literal port of `plan_limits.py::credits_action` (`:232-239`): the
//!   one rule every surface's credits copy reads; an unknown balance counts as none.
//! * [`credits_option`] — literal port of `plan_limits.py::credits_option` (`:242-248`) over
//!   injected state facts (`None` while paused).
//! * [`portal_wording`] — literal port of `plan_limits.py::portal_wording` (`:289-294`).
//! * [`suggestion_phrase`] — literal port of `plan_limits.py::suggestion_phrase` (`:313-315`).
//! * [`next_steps_text`] — literal port of `plan_limits.py::next_steps_text` (`:318-336`).
//! * [`limit_next_steps_from_payload`] — literal port of
//!   `plan_limits.py::limit_next_steps_from_payload` (`:339-353`): the payload-to-hit parse
//!   (drop suggestions without a model, drop non-dict/empty credits) then `next_steps_text`.
//! * [`PlanLimitVerdict`] / [`limit_verdict`] — a typed rendering of the real `is_free` +
//!   `blocking_gauge` rule (`plan_limits.py:106-117,141-165`). There is no Python function by
//!   this name; it names the same three outcomes the rule already produces (free / still has
//!   room / blocked), so surfaces cannot disagree.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `is_top_tier` (`:120-130`), `_top_tier_mark` (`:159-160`) and `current_model_is_top_tier`
//!   (`:152-156`) call `hermes_cli.model_picker_usage.usage_levels` / the profile's cached
//!   pricing; the resulting tier mark is injected as the `top_tier` boolean.
//! * `suggest_models` (`:210-229`), `limit_hit` (`:251-284`), `_plan_usage`,
//!   `_portal_free_models`, `_fits_context`, `cached_pricing`, `_billed_elsewhere` and
//!   `chat_refusal_wording` (`:297-310`) depend on the cached catalog, the Portal cache, model
//!   metadata, live clocks or external duration formatters; only the pure decision/copy slices
//!   above are ported. The catalog-free suffix rule of `is_free` is ported; catalog-derived
//!   marks are injected.
//! * Python ints are unbounded; `purchased_micros` / `resets_at_ms` are `i64` here and
//!   `g.resets_at_ms or 0` maps to `unwrap_or(0)`.

use serde_json::Value;

/// `plan_limits.py:26`.
pub const PROVIDER: &str = "nous";
/// `plan_limits.py:31`.
pub const NOTE_FREE: &str = "free";
/// `plan_limits.py:32`.
pub const NOTE_INCLUDED: &str = "included";
/// `plan_limits.py:35`.
pub const USE_CREDITS: &str = "use_credits";
/// `plan_limits.py:36`.
pub const ADD_CREDITS: &str = "add_credits";
/// `plan_limits.py:37`.
pub const ADD_CREDITS_AND_KEEP_GOING: &str = "add_credits_and_keep_going";
/// `agent/usage_gauges.py:20`.
pub const SCOPE_ALL: &str = "all";
/// `agent/usage_gauges.py:21`.
pub const SCOPE_TOP_TIER: &str = "top_tier";

/// The gauge fields `plan_limits.py` reads from a `WindowGauge` (`.id`, `.scope`, `.full`,
/// `.resets_at_ms`).
#[derive(Debug, Clone, PartialEq)]
pub struct GaugeFact {
    pub id: String,
    pub scope: String,
    pub full: bool,
    pub resets_at_ms: Option<i64>,
}

impl GaugeFact {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.to_string(),
            scope: value.get("scope")?.as_str()?.to_string(),
            full: value.get("full").and_then(Value::as_bool).unwrap_or(false),
            resets_at_ms: value.get("resets_at_ms").and_then(Value::as_i64),
        })
    }
}

/// `ModelSuggestion` (`plan_limits.py:40-48`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSuggestionFact {
    pub model: String,
    pub label: String,
    pub note: String,
    pub provider: String,
}

impl ModelSuggestionFact {
    /// Mirrors the payload parse at `plan_limits.py:343-345`: a row without a model is dropped,
    /// a missing label falls back to the model, a missing note to [`NOTE_INCLUDED`].
    pub fn from_value(value: &Value) -> Option<Self> {
        let model = value.get("model")?.as_str()?;
        if model.is_empty() {
            return None;
        }
        Some(Self {
            model: model.to_string(),
            label: value
                .get("label")
                .and_then(Value::as_str)
                .filter(|label| !label.is_empty())
                .unwrap_or(model)
                .to_string(),
            note: value
                .get("note")
                .and_then(Value::as_str)
                .filter(|note| !note.is_empty())
                .unwrap_or(NOTE_INCLUDED)
                .to_string(),
            provider: value
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or(PROVIDER)
                .to_string(),
        })
    }

    pub fn to_payload(&self) -> Value {
        serde_json::json!({
            "model": self.model,
            "label": self.label,
            "note": self.note,
            "provider": self.provider,
        })
    }
}

/// `CreditsOption` (`plan_limits.py:51-59`). The action is one of [`USE_CREDITS`],
/// [`ADD_CREDITS`], [`ADD_CREDITS_AND_KEEP_GOING`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditsOption {
    pub action: String,
}

impl CreditsOption {
    pub fn to_payload(&self) -> Value {
        serde_json::json!({ "action": self.action })
    }
}

/// The fields of a `LimitHit` (`:62-80`) that the copy in [`next_steps_text`] reads.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitHitFact {
    pub suggestions: Vec<ModelSuggestionFact>,
    pub credits: Option<CreditsOption>,
}

impl LimitHitFact {
    /// Mirrors the payload parse at `plan_limits.py:343-350`.
    pub fn from_value(value: &Value) -> Self {
        let suggestions = value
            .get("suggestions")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(ModelSuggestionFact::from_value)
                    .collect()
            })
            .unwrap_or_default();
        let credits = value
            .get("credits")
            .and_then(Value::as_object)
            .and_then(|row| row.get("action"))
            .and_then(Value::as_str)
            .filter(|action| !action.is_empty())
            .map(|action| CreditsOption {
                action: action.to_string(),
            });
        Self {
            suggestions,
            credits,
        }
    }
}

/// Injected facts for the pure plan-limit decisions and copy. `free` / `top_tier` are the
/// catalog-derived marks the real functions compute from the cached catalog (see PARTIAL).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanLimitFacts {
    pub model: String,
    /// Injected result of the catalog-derived free branch of `is_free` (`:106-117`).
    pub catalog_free: bool,
    pub free: bool,
    pub top_tier: bool,
    pub gauges: Vec<GaugeFact>,
    pub paused: bool,
    pub keep_going_on_credits: Option<bool>,
    pub purchased_micros: Option<i64>,
    pub model_command: String,
    pub topup_command: Option<String>,
    pub portal: bool,
    pub markup: bool,
}

impl PlanLimitFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let topup_command = match value.get("topup_command") {
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => None,
            None => Some("/topup".to_string()),
        };
        Some(Self {
            model: value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            catalog_free: flag("catalog_free"),
            free: flag("free"),
            top_tier: flag("top_tier"),
            gauges: value
                .get("gauges")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().filter_map(GaugeFact::from_value).collect())
                .unwrap_or_default(),
            paused: flag("paused"),
            keep_going_on_credits: value.get("keep_going_on_credits").and_then(Value::as_bool),
            purchased_micros: value.get("purchased_micros").and_then(Value::as_i64),
            model_command: value
                .get("model_command")
                .and_then(Value::as_str)
                .unwrap_or("/model")
                .to_string(),
            topup_command,
            portal: flag("portal"),
            markup: flag("markup"),
        })
    }
}

/// Typed outcome of the single "what a full allowance blocks" rule (`plan_limits.py:106-117,
/// 141-165`). A Rust-side name for three outcomes the real rule already produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanLimitVerdict {
    /// `is_free` short-circuits: a free model is never blocked.
    Free,
    /// `blocking_gauge` returned None: the model still has included room.
    NotBlocked,
    /// A full gauge binds; the model works once it resets.
    Blocked {
        gauge_id: String,
        scope: String,
        resets_at_ms: Option<i64>,
    },
}

impl PlanLimitVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::NotBlocked => "not_blocked",
            Self::Blocked { .. } => "blocked",
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked { .. })
    }
}

/// The pure suffix rule of `is_free` (`plan_limits.py:106-117`). `catalog_free` is the injected
/// result of `hermes_cli.models._is_model_free(model, pricing)`; the real code fails closed to
/// `False` on a lookup error.
pub fn is_free(model: &str, catalog_free: bool) -> bool {
    if model.is_empty() {
        return false;
    }
    if model.ends_with(":free") {
        return true;
    }
    catalog_free
}

/// Literal port of `model_label` (`plan_limits.py:133-136`) over an injected cached catalog.
pub fn model_label(model: &str, pricing: &Value) -> String {
    let name = pricing
        .get(model)
        .and_then(|entry| entry.get("name"))
        .and_then(Value::as_str);
    match name {
        Some(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => model.to_string(),
    }
}

/// Literal port of `blocking_gauge` (`plan_limits.py:141-149`). `model` is unused by the real
/// function (kept for signature parity); `free` / `top_tier` are injected. `max` keeps the first
/// gauge on ties, matching Python.
pub fn blocking_gauge<'a>(
    _model: &str,
    gauges: &'a [GaugeFact],
    free: bool,
    top_tier: bool,
) -> Option<&'a GaugeFact> {
    if free {
        return None;
    }
    let mut best: Option<&GaugeFact> = None;
    let mut best_reset = 0_i64;
    for gauge in gauges {
        if !gauge.full {
            continue;
        }
        if !(gauge.scope == SCOPE_ALL || (gauge.scope == SCOPE_TOP_TIER && top_tier)) {
            continue;
        }
        let reset = gauge.resets_at_ms.unwrap_or(0);
        if best.is_none() || reset > best_reset {
            best = Some(gauge);
            best_reset = reset;
        }
    }
    best
}

/// The `blocking_gauge(...) is not None` decision of `is_blocked` (`plan_limits.py:163-165`).
pub fn is_blocked(model: &str, gauges: &[GaugeFact], free: bool, top_tier: bool) -> bool {
    blocking_gauge(model, gauges, free, top_tier).is_some()
}

/// Typed rendering of the one rule over injected facts.
pub fn limit_verdict(facts: &PlanLimitFacts) -> PlanLimitVerdict {
    if facts.free {
        return PlanLimitVerdict::Free;
    }
    match blocking_gauge(&facts.model, &facts.gauges, facts.free, facts.top_tier) {
        Some(gauge) => PlanLimitVerdict::Blocked {
            gauge_id: gauge.id.clone(),
            scope: gauge.scope.clone(),
            resets_at_ms: gauge.resets_at_ms,
        },
        None => PlanLimitVerdict::NotBlocked,
    }
}

/// Literal port of `credits_action` (`plan_limits.py:232-239`). `None` balance counts as zero.
pub fn credits_action(
    keep_going_on_credits: Option<bool>,
    purchased_micros: Option<i64>,
) -> &'static str {
    let has_balance = purchased_micros.unwrap_or(0) > 0;
    if keep_going_on_credits == Some(false) {
        if has_balance {
            USE_CREDITS
        } else {
            ADD_CREDITS_AND_KEEP_GOING
        }
    } else {
        ADD_CREDITS
    }
}

/// Literal port of `credits_option` (`plan_limits.py:242-248`) over injected state facts.
pub fn credits_option(
    paused: bool,
    keep_going_on_credits: Option<bool>,
    purchased_micros: Option<i64>,
) -> Option<CreditsOption> {
    if paused {
        return None;
    }
    Some(CreditsOption {
        action: credits_action(keep_going_on_credits, purchased_micros).to_string(),
    })
}

/// Literal port of `portal_wording` (`plan_limits.py:289-294`). Replacement order is preserved.
pub fn portal_wording(text: &str) -> String {
    text.replace(
        "turn on Keep going in /topup",
        "turn on Keep going in the Portal",
    )
    .replace("(turn on in /topup)", "(turn on in the Portal)")
    .replace("/topup to add credits", "add credits in the Portal")
    .replace("add credits in /topup", "add credits in the Portal")
}

/// Literal port of `suggestion_phrase` (`plan_limits.py:313-315`).
pub fn suggestion_phrase(suggestion: &ModelSuggestionFact) -> String {
    format!("{} ({})", suggestion.label, suggestion.note)
}

/// Literal port of `next_steps_text` (`plan_limits.py:318-336`).
pub fn next_steps_text(
    hit: &LimitHitFact,
    model_command: &str,
    topup_command: Option<&str>,
    portal: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    match hit.suggestions.first() {
        Some(first) => parts.push(format!(
            "Switch to {} with {}",
            suggestion_phrase(first),
            model_command
        )),
        None => parts.push(format!("Pick another model with {}", model_command)),
    }
    if let Some(credits) = &hit.credits {
        let where_ = if portal || topup_command.is_none_or(|command| command.is_empty()) {
            "the Portal".to_string()
        } else {
            topup_command.unwrap_or_default().to_string()
        };
        match credits.action.as_str() {
            USE_CREDITS => parts.push(format!("turn on Keep going in {where_} to use credits")),
            ADD_CREDITS_AND_KEEP_GOING => {
                parts.push(format!("add credits and turn on Keep going in {where_}"))
            }
            _ => parts.push(format!(
                "add credits {} {}",
                if where_ == "the Portal" { "in" } else { "with" },
                where_
            )),
        }
    }
    format!("{}.", parts.join(", or "))
}

/// Literal port of `limit_next_steps_from_payload` (`plan_limits.py:339-353`): parse the carried
/// payload into a hit, bold the commands for `markup`, then delegate to [`next_steps_text`].
pub fn limit_next_steps_from_payload(
    limit: &Value,
    model_command: &str,
    topup_command: Option<&str>,
    portal: bool,
    markup: bool,
) -> String {
    let hit = LimitHitFact::from_value(limit);
    if markup {
        let bold_command = format!("[bold]{model_command}[/]");
        let bold_topup = topup_command
            .filter(|command| !command.is_empty())
            .map(|command| format!("[bold]{command}[/]"));
        next_steps_text(&hit, &bold_command, bold_topup.as_deref(), portal)
    } else {
        next_steps_text(&hit, model_command, topup_command, portal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gauge(id: &str, scope: &str, full: bool, reset: Option<i64>) -> GaugeFact {
        GaugeFact {
            id: id.to_string(),
            scope: scope.to_string(),
            full,
            resets_at_ms: reset,
        }
    }

    #[test]
    fn the_one_rule_matches_the_real_rules() {
        let gauges = [
            gauge("day", SCOPE_ALL, true, Some(1_000)),
            gauge("week", SCOPE_ALL, true, Some(4_000)),
            gauge("top_tier", SCOPE_TOP_TIER, true, Some(4_000)),
        ];
        assert!(is_free("any/x:free", false));
        assert!(!is_free("", true));
        let bound = blocking_gauge("m", &gauges, false, false).expect("bound gauge");
        assert_eq!(bound.id, "week");
        assert_eq!(blocking_gauge("m", &gauges, true, false), None);
        assert!(is_blocked(
            "m",
            &[gauge("top_tier", SCOPE_TOP_TIER, true, None)],
            false,
            true
        ));
        assert!(!is_blocked(
            "m",
            &[gauge("top_tier", SCOPE_TOP_TIER, true, None)],
            false,
            false
        ));
    }

    #[test]
    fn credits_and_copy_keep_the_real_rules() {
        assert_eq!(credits_action(Some(false), Some(5)), USE_CREDITS);
        assert_eq!(
            credits_action(Some(false), None),
            ADD_CREDITS_AND_KEEP_GOING
        );
        assert_eq!(credits_action(None, Some(5)), ADD_CREDITS);
        assert_eq!(credits_option(true, Some(false), Some(5)), None);
        assert_eq!(
            credits_option(false, Some(false), Some(5)).map(|option| option.action),
            Some(USE_CREDITS.to_string())
        );
        assert_eq!(
            portal_wording("turn on Keep going in /topup · /topup to add credits"),
            "turn on Keep going in the Portal · add credits in the Portal"
        );
        let suggestion = ModelSuggestionFact {
            model: "m:free".to_string(),
            label: "Model Free".to_string(),
            note: NOTE_FREE.to_string(),
            provider: PROVIDER.to_string(),
        };
        assert_eq!(suggestion_phrase(&suggestion), "Model Free (free)");
        let hit = LimitHitFact {
            suggestions: vec![suggestion],
            credits: Some(CreditsOption {
                action: ADD_CREDITS.to_string(),
            }),
        };
        assert_eq!(
            next_steps_text(&hit, "/model", Some("/topup"), false),
            "Switch to Model Free (free) with /model, or add credits with /topup."
        );
    }
}
