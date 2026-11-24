//! F1 config-model-section **pure helpers**: model/provider config normalization and
//! validation decisions over injected dictionaries.
//!
//! Rust port of the real, side-effect-free helpers in the `model:`-section canon
//! family. The module that owns the canon, `hermes_cli/config_model_section.py`,
//! defines exactly one function — `_normalize_root_model_keys` — and that helper is
//! already ported in [`crate::config_effective::normalize_root_model_keys`]. This
//! module therefore ports the **distinct** real helpers the canon imports and uses:
//!
//! * `hermes_cli/config_providers.py::_canonical_api_mode` —
//!   [`canonical_api_mode`]
//! * `hermes_cli/config_providers.py::stringify_provider_map` —
//!   [`stringify_provider_map`]
//! * `hermes_cli/config_providers.py::find_provider_entry` — [`find_provider_entry`]
//! * `hermes_cli/config_providers.py::_pick_provider_base_url` —
//!   [`provider_base_url`]
//! * `hermes_cli/config_providers.py::_normalize_provider_models` —
//!   [`normalize_provider_models`]
//! * `hermes_cli/config_providers.py::is_provider_enabled` —
//!   [`is_provider_enabled`]
//! * `hermes_cli/config_providers.py::_coerce_ssl_verify` — [`coerce_ssl_verify`]
//! * `hermes_cli/config_providers.py::normalize_extra_headers` —
//!   [`normalize_extra_headers`]
//! * `hermes_cli/config.py::split_model_config_default` —
//!   [`split_model_config_default`]
//!
//! Log-only warnings (`_warn_once_per_provider`, invalid-URL notices) are not part of
//! any return value and are intentionally dropped, exactly as in `config_effective`.
//! The URL shape check is a pure string check; no network or filesystem is touched.
//! Every fact (provider map, raw values, raw model default) is injected via
//! [`ModelSectionFacts`]. Fixtures: `migration/fixtures/config_model_section.json`
//! (generator `migration/gen_config_model_section_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Every external fact the model-section decisions read. Nothing is derived from
/// process-global state — each field is the already-parsed config value a caller
/// would pass to the corresponding Python helper.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelSectionFacts {
    /// Raw `api_mode` (or `transport`) value for [`canonical_api_mode`].
    pub api_mode: Value,
    /// The `providers:` mapping for [`stringify_provider_map`] / [`find_provider_entry`].
    pub providers: Value,
    /// Provider key to look up inside `providers`.
    pub provider_key: Value,
    /// A `providers.<name>` entry for [`provider_base_url`].
    pub entry: Value,
    /// Raw `models` value for [`normalize_provider_models`].
    pub models: Value,
    /// A `providers.<name>` block for [`is_provider_enabled`].
    pub provider_cfg: Value,
    /// Raw `ssl_verify` value for [`coerce_ssl_verify`].
    pub ssl_verify: Value,
    /// Raw `extra_headers` value for [`normalize_extra_headers`].
    pub extra_headers: Value,
    /// Raw `model.default` / `model.model` value for [`split_model_config_default`].
    pub raw_default: Value,
}

/// The full verdict of the pure model-section helpers over [`ModelSectionFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelSectionVerdict {
    /// Canonical transport name for the injected api-mode spelling.
    pub canonical_api_mode: String,
    /// `providers:` mapping with every key coerced to a string.
    pub stringified_providers: Value,
    /// Stored key of the matching provider entry (`null` when absent).
    pub found_key: Value,
    /// Matching provider entry (`null` when absent).
    pub found_entry: Value,
    /// First usable address of the injected entry, or `""`.
    pub base_url: String,
    /// Normalized `models` mapping.
    pub models: Value,
    /// Whether the legacy discovered-catalog sentinel was present.
    pub models_discovered: bool,
    /// Whether the injected provider block is enabled.
    pub provider_enabled: bool,
    /// Tri-state `ssl_verify` verdict.
    pub ssl_verify: Option<bool>,
    /// String-valued extra headers (values may be credentials — never log them).
    pub extra_headers: Value,
    /// Canonical model id from the raw default.
    pub split_model: String,
    /// Provider paired with the raw default (empty for a scalar default).
    pub split_provider: String,
}

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`,
/// `null` are falsy).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str(value)` for the scalar shapes config keys use.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value)
            .unwrap_or_default()
            .replace('"', "'"),
    }
}

/// Python `str(value or "")` — falsy values (including `None`) become `""`.
fn py_str_or_empty(value: &Value) -> String {
    if py_truthy(value) {
        py_str(value)
    } else {
        String::new()
    }
}

/// `hermes_cli.config_providers.coerce_provider_id` (a three-line scalar coercion,
/// kept local so this module needs no re-export from `config_effective`).
fn coerce_id(value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    py_str(value).trim().to_string()
}

/// `hermes_cli.config_providers._API_MODE_ALIASES`: alias spellings → canonical
/// transport names (table-driven; unknown spellings pass through stripped).
const API_MODE_ALIASES: [(&str, &str); 13] = [
    ("openai", "chat_completions"),
    ("openai_chat", "chat_completions"),
    ("openai-chat", "chat_completions"),
    ("chat-completions", "chat_completions"),
    ("chatcompletions", "chat_completions"),
    ("responses", "codex_responses"),
    ("openai_responses", "codex_responses"),
    ("openai-responses", "codex_responses"),
    ("anthropic", "anthropic_messages"),
    ("anthropic-messages", "anthropic_messages"),
    ("messages", "anthropic_messages"),
    ("bedrock", "bedrock_converse"),
    ("bedrock-converse", "bedrock_converse"),
];

/// `hermes_cli.config_providers._canonical_api_mode`: map alias spellings to the
/// canonical transport name; unknown spellings pass through stripped.
pub fn canonical_api_mode(api_mode: &Value) -> String {
    let cleaned = py_str(api_mode).trim().to_string();
    let lowered = cleaned.to_lowercase();
    for (alias, canonical) in API_MODE_ALIASES {
        if alias == lowered {
            return canonical.to_string();
        }
    }
    cleaned
}

/// `hermes_cli.config_providers.stringify_provider_map`: copy a `providers:`
/// mapping so keys are strings (an unquoted YAML `2070:` loads as an int).
pub fn stringify_provider_map(providers: &Value) -> Value {
    let Some(fields) = providers.as_object() else {
        return Value::Object(Map::new());
    };
    let mut out = Map::new();
    for (stored, value) in fields {
        let key = coerce_id(&Value::String(stored.clone()));
        if !key.is_empty() {
            out.insert(key, value.clone());
        }
    }
    Value::Object(out)
}

/// `hermes_cli.config_providers.find_provider_entry`: `(stored_key, entry)`
/// matching `key` by string identity (exact hit, then insertion-order scan).
pub fn find_provider_entry(providers: &Value, key: &Value) -> (Value, Value) {
    let Some(fields) = providers.as_object() else {
        return (Value::Null, Value::Null);
    };
    let want = coerce_id(key);
    if want.is_empty() {
        return (Value::Null, Value::Null);
    }
    if let Some(exact) = fields.get(&want) {
        if exact.is_object() {
            return (Value::String(want), exact.clone());
        }
    }
    for (stored, entry) in fields {
        if coerce_id(&Value::String(stored.clone())) == want && entry.is_object() {
            return (Value::String(stored.clone()), entry.clone());
        }
    }
    (Value::Null, Value::Null)
}

/// Python `re.search(r"\{[^}]+\}", candidate)` — an unresolved `${ENV_VAR}` or
/// `{region}` placeholder, accepted unvalidated by `_pick_provider_base_url`.
fn has_placeholder(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'}' {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() {
                return true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

/// Minimal, pure stand-in for `urlparse(candidate)`'s "has scheme and netloc"
/// test (no `url` crate — no new dependencies). Unmatched IPv6 brackets make
/// Python's `urlparse` raise `ValueError`, which the original treats as invalid.
fn url_has_scheme_and_netloc(candidate: &str) -> bool {
    let Some(pos) = candidate.find("://") else {
        return false;
    };
    let scheme = &candidate[..pos];
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
    {
        return false;
    }
    let rest = &candidate[pos + 3..];
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return false;
    }
    let opens = host.matches('[').count();
    let closes = host.matches(']').count();
    !(opens != closes || (opens > 0 && host.find('[') > host.find(']')))
}

/// `hermes_cli.config_providers._pick_provider_base_url`: first usable URL among
/// `base_url`/`url`/`api`, or `""`. The invalid-URL log warning is dropped.
pub fn provider_base_url(entry: &Value) -> String {
    for url_key in ["base_url", "url", "api"] {
        let Some(raw) = entry.get(url_key).and_then(Value::as_str) else {
            continue;
        };
        let candidate = raw.trim();
        if candidate.is_empty() {
            continue;
        }
        if has_placeholder(candidate) || url_has_scheme_and_netloc(candidate) {
            return candidate.to_string();
        }
    }
    String::new()
}

/// `hermes_cli.config_providers._normalize_provider_models`: normalize a raw
/// `models` value to `(models_dict, discovered_flag)`. The legacy
/// `__discovered_model_catalog__` sentinel is stripped; a plain list of ids or
/// `[{id: ...}]` rows is converted so `/model` does not show (0) models.
pub fn normalize_provider_models(models: &Value) -> (Value, bool) {
    if let Some(fields) = models.as_object() {
        if !fields.is_empty() {
            let mut copy = fields.clone();
            let discovered = matches!(
                copy.remove("__discovered_model_catalog__"),
                Some(Value::Bool(true))
            );
            copy.remove("__explicit_model_allowlist__");
            return (Value::Object(copy), discovered);
        }
    }
    if let Some(items) = models.as_array() {
        if !items.is_empty() {
            let mut normalized = Map::new();
            for item in items {
                if let Some(text) = item.as_str() {
                    if !text.trim().is_empty() {
                        normalized.insert(text.trim().to_string(), Value::Object(Map::new()));
                    }
                    continue;
                }
                let Some(fields) = item.as_object() else {
                    continue;
                };
                let id = fields
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        fields
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                let Some(id) = id else {
                    continue;
                };
                let mut row = Map::new();
                for (key, value) in fields {
                    if key != "id" && key != "name" {
                        row.insert(key.clone(), value.clone());
                    }
                }
                normalized.insert(id.to_string(), Value::Object(row));
            }
            return (Value::Object(normalized), false);
        }
    }
    (Value::Object(Map::new()), false)
}

const FALSE_WORDS: [&str; 4] = ["false", "0", "no", "off"];
const TRUE_WORDS: [&str; 4] = ["true", "1", "yes", "on"];

/// `hermes_cli.config_providers.is_provider_enabled`: default `true`; only an
/// explicit `enabled: false` hides a `providers.<name>` block.
pub fn is_provider_enabled(provider_cfg: &Value) -> bool {
    let Some(fields) = provider_cfg.as_object() else {
        return true;
    };
    let default_flag = Value::Bool(true);
    let flag = fields.get("enabled").unwrap_or(&default_flag);
    match flag {
        Value::Bool(flag) => *flag,
        Value::String(text) => {
            let lowered = text.trim().to_lowercase();
            !FALSE_WORDS.contains(&lowered.as_str())
        }
        _ => py_truthy(flag),
    }
}

/// `hermes_cli.config_providers._coerce_ssl_verify`: tri-state bool from a YAML
/// bool or one of the accepted true/false spellings.
pub fn coerce_ssl_verify(value: &Value) -> Option<bool> {
    match value {
        Value::Null => None,
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => {
            let lowered = text.trim().to_lowercase();
            if FALSE_WORDS.contains(&lowered.as_str()) {
                Some(false)
            } else if TRUE_WORDS.contains(&lowered.as_str()) {
                Some(true)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `hermes_cli.config_providers.normalize_extra_headers`: normalize a raw
/// `extra_headers` value into a `dict[str, str]` (null values dropped).
pub fn normalize_extra_headers(extra_headers: &Value) -> Value {
    let Some(fields) = extra_headers.as_object() else {
        return Value::Object(Map::new());
    };
    if fields.is_empty() {
        return Value::Object(Map::new());
    }
    let mut out = Map::new();
    for (key, value) in fields {
        if !value.is_null() {
            out.insert(key.clone(), Value::String(py_str(value)));
        }
    }
    Value::Object(out)
}

/// `hermes_cli.config.py::split_model_config_default`: canonicalize
/// `model.default` / `model.model` → `(model, provider)`; a dict value pairs the
/// model string with the provider it must be routed through.
pub fn split_model_config_default(raw_default: &Value) -> (String, String) {
    if let Some(fields) = raw_default.as_object() {
        let provider = fields
            .get("provider")
            .map_or_else(String::new, |v| py_str_or_empty(v).trim().to_string());
        let model = fields
            .get("model")
            .filter(|v| py_truthy(v))
            .or_else(|| fields.get("default").filter(|v| py_truthy(v)));
        let model = model.map_or_else(String::new, py_str_or_empty);
        (model.trim().to_string(), provider)
    } else {
        (
            py_str_or_empty(raw_default).trim().to_string(),
            String::new(),
        )
    }
}

/// Compose every pure model-section helper over one injected fact bundle.
pub fn model_section_verdict(facts: &ModelSectionFacts) -> ModelSectionVerdict {
    let (found_key, found_entry) = find_provider_entry(&facts.providers, &facts.provider_key);
    let (models, models_discovered) = normalize_provider_models(&facts.models);
    let (split_model, split_provider) = split_model_config_default(&facts.raw_default);
    ModelSectionVerdict {
        canonical_api_mode: canonical_api_mode(&facts.api_mode),
        stringified_providers: stringify_provider_map(&facts.providers),
        found_key,
        found_entry,
        base_url: provider_base_url(&facts.entry),
        models,
        models_discovered,
        provider_enabled: is_provider_enabled(&facts.provider_cfg),
        ssl_verify: coerce_ssl_verify(&facts.ssl_verify),
        extra_headers: normalize_extra_headers(&facts.extra_headers),
        split_model,
        split_provider,
    }
}
