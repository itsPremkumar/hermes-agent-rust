//! Pure provider-profile helpers — the declarative, injected-fact half of
//! `providers/base.py::ProviderProfile` that the transport asks on the request
//! hot path. Ported from the base-class defaults and their resolution seams in
//! `agent/provider_route_hooks.py` (`model_api_mode`), `agent/turn_api_call.py`
//! (`_should_stream`) and `hermes_cli/model_normalize.py` (generic prefix/version
//! normalization). Byte-parity fixtures live in
//! `migration/fixtures/profile_helpers.json`.
//!
//! Everything here is pure: the caller injects the profile's facts as a
//! [`ProfileFacts`] value and no config, env, registry, catalog or network is
//! read. Header "facts" record presence and shape only — no secret value is
//! ever materialized into a request addition or a fixture.
//!
//! PARTIAL by design (not ported): live-catalog id repair via `api_key`,
//! `fetch_models`, `create_client`, host-based route probing, plugin-hook
//! memoization/sticky-failure policy, and real Authorization header values.
//! Full provider-alias catalog resolution is likewise left to the caller: the
//! injected provider name is already canonical (see fixture generator).

use serde_json::{Map, Value};

/// Generic model-id normalization flags, injected from the profile's declared
/// provider quirks. Order of application is fixed: deepseek → dot-to-hyphen →
/// lowercase → matching-prefix strip (mirrors `hermes_cli.model_normalize`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GenericRules {
    pub strip_provider_prefix: bool,
    pub deepseek: bool,
    pub dot_to_hyphen: bool,
    pub lowercase: bool,
}

/// Declarative facts about a provider profile, all supplied by the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileFacts {
    pub name: String,
    /// Static wire mode; defaults to `chat_completions` like the Python field.
    pub api_mode: String,
    /// Exact-id → api_mode per-model overrides (`api_mode_for_model`).
    pub model_api_modes: Vec<(String, String)>,
    /// Exact/bare-id → native id table (`normalize_model_id`).
    pub model_id_aliases: Vec<(String, String)>,
    /// `None` preserves transport defaults; only `Some(true)` opts an external process in.
    pub supports_streaming: Option<bool>,
    pub supports_vision: bool,
    pub supports_model_listing: bool,
    pub supports_prompt_cache_key: bool,
    pub supports_health_check: bool,
    /// `build_extra_body` template (an object; empty object = no additions).
    pub extra_body: Value,
    /// Empty = never inject a session id into `extra_body`.
    pub session_id_key: String,
    /// `reasoning_payload` template (object or null = no reasoning additions).
    pub reasoning_template: Value,
    /// Header name → shape (`bearer`, `literal:<value>`); values are never secrets.
    pub header_shapes: Vec<(String, String)>,
    /// First-user-turn attribution headers, added only on an attributed turn.
    pub attribution_shapes: Vec<(String, String)>,
    pub generic_rules: GenericRules,
}

impl ProfileFacts {
    /// Python's `ProviderProfile` defaults: default wire mode, streaming unset,
    /// no vision/cache-key, model listing and health check enabled.
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_string(),
            api_mode: "chat_completions".to_string(),
            model_api_modes: Vec::new(),
            model_id_aliases: Vec::new(),
            supports_streaming: None,
            supports_vision: false,
            supports_model_listing: true,
            supports_prompt_cache_key: false,
            supports_health_check: true,
            extra_body: Value::Object(Map::new()),
            session_id_key: String::new(),
            reasoning_template: Value::Null,
            header_shapes: Vec::new(),
            attribution_shapes: Vec::new(),
            generic_rules: GenericRules::default(),
        }
    }
}

impl Default for ProfileFacts {
    fn default() -> Self {
        Self::named("")
    }
}

/// `ProviderProfile.api_mode_for_model`: the per-model wire override, or `None`
/// to keep the profile's declared `api_mode`. `api_key` is deliberately absent
/// (the live-catalog consult it enables is out of scope and needs I/O).
pub fn api_mode_for_model<'a>(profile: &'a ProfileFacts, model: &str) -> Option<&'a str> {
    profile
        .model_api_modes
        .iter()
        .find(|(name, _)| name == model)
        .map(|(_, mode)| mode.as_str())
}

/// What resolution actually sends: the per-model answer, else the declared
/// `api_mode`, with an empty value falling back to `chat_completions`.
pub fn effective_api_mode<'a>(profile: &'a ProfileFacts, model: &str) -> &'a str {
    let mode = api_mode_for_model(profile, model).unwrap_or(profile.api_mode.as_str());
    if mode.is_empty() {
        "chat_completions"
    } else {
        mode
    }
}

/// `ProviderProfile.normalize_model_id`: the profile's own id-space answer.
/// Alias lookup uses the bare id after the first `/` (the repo's id-space
/// profiles repair the vendor-stripped name). `None` = use generic rules.
pub fn normalize_model_id(profile: &ProfileFacts, model: &str) -> Option<String> {
    let bare = model.split_once('/').map(|(_, rest)| rest).unwrap_or(model);
    profile
        .model_id_aliases
        .iter()
        .find(|(name, _)| name == bare)
        .map(|(_, id)| id.clone())
}

/// Pure mirror of `hermes_cli.model_normalize._normalize_provider_alias` for an
/// already-canonical name: trim + lowercase. Catalog alias expansion is the
/// caller's job (and the PARTIAL recorded in the fixture generator).
fn normalize_provider_alias(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// `hermes_cli.model_normalize._strip_matching_provider_prefix`: strip the
/// first `/` or `:` segment only when it names this provider (or a literal
/// `custom/` bucket), leaving other vendor-prefixed ids untouched.
fn strip_matching_provider_prefix(model: &str, target: &str) -> String {
    let cut = match (model.find('/'), model.find(':')) {
        (Some(slash), Some(colon)) => Some(slash.min(colon)),
        (Some(slash), None) => Some(slash),
        (None, Some(colon)) => Some(colon),
        (None, None) => None,
    };
    let Some(cut) = cut else {
        return model.to_string();
    };
    let prefix = &model[..cut];
    let remainder = &model[cut + 1..];
    if prefix.trim().is_empty() || remainder.trim().is_empty() {
        return model.to_string();
    }
    let target_norm = normalize_provider_alias(target);
    if target_norm == "custom" {
        return if prefix.trim().eq_ignore_ascii_case("custom") {
            remainder.trim().to_string()
        } else {
            model.to_string()
        };
    }
    let prefix_norm = normalize_provider_alias(prefix);
    if !prefix_norm.is_empty() && prefix_norm == target_norm {
        remainder.trim().to_string()
    } else {
        model.to_string()
    }
}

fn strip_vendor_prefix(model: &str) -> &str {
    match model.find('/') {
        Some(index) => &model[index + 1..],
        None => model,
    }
}

/// `_normalize_for_deepseek`: fold the two retired ids onto `deepseek-flash`,
/// pass everything else through lowercased (a shape-based allow-list would
/// swallow new ids — see the Python source's #107206 note).
fn deepseek_id(model: &str) -> String {
    let bare = strip_vendor_prefix(model).to_ascii_lowercase();
    match bare.as_str() {
        "deepseek-chat" | "deepseek-reasoner" => "deepseek-flash".to_string(),
        _ => bare,
    }
}

/// `_dots_to_hyphens`, reusing the Anthropic codec's model-name normalizer for
/// Claude-family ids (it strips only version dots there, exactly as this rule
/// does) and a plain replacement elsewhere.
fn dots_to_hyphens(model: &str) -> String {
    if model.to_ascii_lowercase().starts_with("claude-") {
        crate::anthropic::normalize_model_name(model, false)
    } else {
        model.replace('.', "-")
    }
}

/// Generic normalization applied when the profile has no id-space answer.
pub fn generic_model_id(profile: &ProfileFacts, model: &str) -> String {
    let name = model.trim();
    if name.is_empty() {
        return String::new();
    }
    let rules = profile.generic_rules;
    if rules.deepseek {
        let bare = strip_matching_provider_prefix(name, &profile.name);
        return if bare.contains('/') {
            bare
        } else {
            deepseek_id(&bare)
        };
    }
    if rules.dot_to_hyphen {
        let bare = strip_matching_provider_prefix(name, &profile.name);
        return if bare.contains('/') {
            bare
        } else {
            dots_to_hyphens(&bare)
        };
    }
    if rules.lowercase {
        return strip_matching_provider_prefix(name, &profile.name).to_ascii_lowercase();
    }
    if rules.strip_provider_prefix {
        let stripped = strip_matching_provider_prefix(name, &profile.name);
        if stripped == name && (name.starts_with("openai/") || name.starts_with("openai:")) {
            return name["openai/".len()..].to_string();
        }
        return stripped;
    }
    name.to_string()
}

/// Profile answer first, generic rules as the fallback (`normalize_model_for_provider`).
pub fn normalized_model_id(profile: &ProfileFacts, model: &str) -> String {
    normalize_model_id(profile, model).unwrap_or_else(|| generic_model_id(profile, model))
}

/// The raw None/False/True streaming fact, exposed so callers can implement the
/// rest of `_should_stream` (disable flags, transport consumers) themselves.
pub fn streaming_fact(profile: &ProfileFacts) -> Option<bool> {
    profile.supports_streaming
}

/// Profile-only part of `agent.turn_api_call._should_stream`: an explicit False
/// disables streaming everywhere, and an external-process provider must opt in
/// with True (None preserves the transport's non-streaming default there).
pub fn supports_streaming(profile: &ProfileFacts, external_process: bool) -> bool {
    match profile.supports_streaming {
        Some(false) => false,
        Some(true) => true,
        None => !external_process,
    }
}

pub fn supports_vision(profile: &ProfileFacts) -> bool {
    profile.supports_vision
}

pub fn supports_model_listing(profile: &ProfileFacts) -> bool {
    profile.supports_model_listing
}

pub fn supports_prompt_cache_key(profile: &ProfileFacts) -> bool {
    profile.supports_prompt_cache_key
}

pub fn supports_health_check(profile: &ProfileFacts) -> bool {
    profile.supports_health_check
}

/// `ProviderProfile.reasoning_payload`: the injected template overlaid with the
/// requested config, or `None` when there is no template, no request, or the
/// request disables reasoning.
pub fn reasoning_payload(profile: &ProfileFacts, config: Option<&Value>) -> Option<Value> {
    let template = profile.reasoning_template.as_object()?;
    if template.is_empty() {
        return None;
    }
    let config = config?;
    if config.get("enabled") == Some(&Value::Bool(false)) {
        return None;
    }
    let mut merged = template.clone();
    if let Some(fields) = config.as_object() {
        for (key, value) in fields {
            merged.insert(key.clone(), value.clone());
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(Value::Object(merged))
    }
}

/// `ProviderProfile.build_extra_body` with no session id.
pub fn build_extra_body(profile: &ProfileFacts) -> Value {
    build_extra_body_for_session(profile, None)
}

/// `build_extra_body` with a session id injected under the declared key (empty
/// key = no injection). The template is copied; the profile is never mutated.
pub fn build_extra_body_for_session(profile: &ProfileFacts, session_id: Option<&str>) -> Value {
    let mut body = profile.extra_body.as_object().cloned().unwrap_or_default();
    if let Some(id) = session_id {
        if !id.is_empty() && !profile.session_id_key.is_empty() {
            body.insert(
                profile.session_id_key.clone(),
                Value::String(id.to_string()),
            );
        }
    }
    Value::Object(body)
}

fn shape_map(facts: &[(String, String)]) -> Map<String, Value> {
    facts
        .iter()
        .map(|(name, shape)| (name.clone(), Value::String(shape.clone())))
        .collect()
}

/// `ProviderProfile.request_headers` for a non-attributed call.
pub fn request_headers(profile: &ProfileFacts) -> Value {
    request_headers_for_turn(profile, false)
}

/// Per-request header shapes, plus attribution headers on the first attempt of
/// a user turn. Only presence/shape is returned — never a token value.
pub fn request_headers_for_turn(profile: &ProfileFacts, user_initiated: bool) -> Value {
    let mut headers = shape_map(&profile.header_shapes);
    if user_initiated {
        headers.extend(shape_map(&profile.attribution_shapes));
    }
    Value::Object(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn python_defaults_are_preserved() {
        let profile = ProfileFacts::named("openai");
        assert_eq!(effective_api_mode(&profile, "gpt-5.4"), "chat_completions");
        assert_eq!(streaming_fact(&profile), None);
        assert!(supports_streaming(&profile, false));
        assert!(!supports_streaming(&profile, true));
        assert!(supports_model_listing(&profile));
        assert!(supports_health_check(&profile));
        assert!(!supports_vision(&profile));
        assert!(!supports_prompt_cache_key(&profile));
    }

    #[test]
    fn generic_rules_cover_prefix_and_version_repairs() {
        let mut profile = ProfileFacts::named("anthropic");
        profile.generic_rules.dot_to_hyphen = true;
        assert_eq!(
            generic_model_id(&profile, "claude-sonnet-4.6"),
            "claude-sonnet-4-6"
        );
        assert_eq!(
            generic_model_id(&profile, "anthropic/claude-sonnet-4.6"),
            "claude-sonnet-4-6"
        );
        profile.generic_rules = GenericRules {
            strip_provider_prefix: true,
            ..GenericRules::default()
        };
        // Prefix stripping only applies when the prefix matches the profile
        // name; a foreign provider prefix is preserved verbatim.
        assert_eq!(generic_model_id(&profile, "zai/glm-5.1"), "zai/glm-5.1");
    }

    #[test]
    fn request_additions_are_fact_driven_and_secret_free() {
        let mut profile = ProfileFacts::named("attributed");
        profile
            .header_shapes
            .push(("Authorization".into(), "bearer".into()));
        profile
            .attribution_shapes
            .push(("X-Attr".into(), "literal:user".into()));
        assert_eq!(
            request_headers(&profile),
            json!({"Authorization": "bearer"})
        );
        let attributed = request_headers_for_turn(&profile, true);
        assert_eq!(attributed["X-Attr"], json!("literal:user"));
        assert!(attributed.to_string().find("Bearer").is_none());
    }
}
