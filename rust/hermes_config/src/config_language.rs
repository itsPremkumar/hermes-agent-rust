//! F1 config-language **pure helpers**: language-id normalization, supported-set
//! composition and `display.language` validation verdicts over injected facts.
//!
//! Rust port of the decision cores behind `hermes_cli/config_language.py`:
//!
//! * [`resolve_display_language`] — the pure part of
//!   `hermes_cli.config_language.resolve_display_language`: `discover_plugins()` and
//!   `reset_language_cache()` are impure setup steps, so the languages they would
//!   make visible are injected as [`LangFacts::layered`]; the actual decision is
//!   `agent.i18n.resolve_language_id`.
//! * [`display_language_error`] — the refusal text of
//!   `hermes_cli.config_language.display_language_error` (empty value = auto-detect,
//!   always accepted).
//! * [`normalize_language_id`], [`supported_languages`], [`resolve_language_id`]
//!   and [`normalize_language`] — the real pure helpers those two compose:
//!   `agent.i18n_layers.normalize_language_id`, `agent.i18n.supported_languages`,
//!   `agent.i18n.resolve_language_id` and `agent.i18n._normalize_lang`.
//!
//! The bundled language set and the natural-alias table are static data copied from
//! `agent/i18n.py` (the pinned source); the live overlay/pack languages are injected.
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, plugins or logs. Fixtures: `migration/fixtures/config_language.json`
//! (generator `migration/gen_config_language_fixtures.py`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `hermes_cli.config_language.DISPLAY_LANGUAGE_KEY`.
pub const DISPLAY_LANGUAGE_KEY: &str = "display.language";

/// `agent.i18n.DEFAULT_LANGUAGE`.
pub const DEFAULT_LANGUAGE: &str = "en";

/// `agent.i18n.SUPPORTED_LANGUAGES` (bundled catalogs only).
pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "en", "zh", "zh-hant", "ja", "de", "es", "fr", "tr", "uk", "af", "ko", "it", "ga", "pt", "ru",
    "hu", "ar",
];

/// `agent.i18n._LANGUAGE_ALIASES` (natural names and regional tags).
const LANGUAGE_ALIASES: &[(&str, &str)] = &[
    ("english", "en"),
    ("en-us", "en"),
    ("en-gb", "en"),
    ("chinese", "zh"),
    ("mandarin", "zh"),
    ("zh-cn", "zh"),
    ("zh-hans", "zh"),
    ("zh-sg", "zh"),
    ("traditional-chinese", "zh-hant"),
    ("traditional_chinese", "zh-hant"),
    ("zh-tw", "zh-hant"),
    ("zh-hk", "zh-hant"),
    ("zh-mo", "zh-hant"),
    ("japanese", "ja"),
    ("jp", "ja"),
    ("ja-jp", "ja"),
    ("german", "de"),
    ("deutsch", "de"),
    ("de-de", "de"),
    ("de-at", "de"),
    ("de-ch", "de"),
    ("spanish", "es"),
    ("español", "es"),
    ("espanol", "es"),
    ("es-es", "es"),
    ("es-mx", "es"),
    ("es-ar", "es"),
    ("french", "fr"),
    ("français", "fr"),
    ("france", "fr"),
    ("fr-fr", "fr"),
    ("fr-be", "fr"),
    ("fr-ca", "fr"),
    ("fr-ch", "fr"),
    ("ukrainian", "uk"),
    ("ukrainisch", "uk"),
    ("українська", "uk"),
    ("uk-ua", "uk"),
    ("ua", "uk"),
    ("turkish", "tr"),
    ("türkçe", "tr"),
    ("tr-tr", "tr"),
    ("afrikaans", "af"),
    ("af-za", "af"),
    ("korean", "ko"),
    ("한국어", "ko"),
    ("ko-kr", "ko"),
    ("italian", "it"),
    ("italiano", "it"),
    ("it-it", "it"),
    ("it-ch", "it"),
    ("irish", "ga"),
    ("gaeilge", "ga"),
    ("ga-ie", "ga"),
    ("portuguese", "pt"),
    ("português", "pt"),
    ("portugues", "pt"),
    ("pt-pt", "pt"),
    ("pt-br", "pt"),
    ("brazilian", "pt"),
    ("brasileiro", "pt"),
    ("russian", "ru"),
    ("русский", "ru"),
    ("ru-ru", "ru"),
    ("hungarian", "hu"),
    ("magyar", "hu"),
    ("hu-hu", "hu"),
    ("arabic", "ar"),
    ("العربية", "ar"),
    ("ar-sa", "ar"),
    ("ar-eg", "ar"),
    ("ar-ae", "ar"),
    ("ar-ma", "ar"),
    ("ar-dz", "ar"),
];

/// Every external fact the language decisions read. [`LangFacts::layered`] stands in
/// for `i18n_layers.layered_languages(home)` (profile overlay ∪ loaded plugin packs),
/// which is the only impure input in the Python originals.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LangFacts {
    /// The value passed to `hermes config set display.language <VALUE>`. Non-string
    /// values are kept so the Python `isinstance(value, str)` guard can be exercised.
    pub value: Value,
    /// Language ids supplied by layers above the bundled catalogs.
    pub layered: Vec<String>,
}

/// The full verdict of the pure `display.language` validation over [`LangFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LangVerdict {
    /// `supported_languages()`: bundled ∪ layered, `en` first then sorted.
    pub supported: Vec<String>,
    /// `i18n_layers.normalize_language_id(value)`.
    pub normalized: String,
    /// `resolve_display_language(value)` — canonical id or `None` when unsupported.
    pub canonical: Option<String>,
    /// `i18n._normalize_lang(value)` — canonical id or the default (`en`).
    pub effective: String,
    /// `display_language_error(value)` — user-facing refusal, `None` when acceptable.
    pub error: Option<String>,
}

/// Python `str(value)` for the scalar shapes a config value can take.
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

/// Python `repr(value)` for the `{value!r}` slot of the refusal message.
fn py_repr(value: &Value) -> String {
    let Value::String(text) = value else {
        return py_str(value);
    };
    // Python picks double quotes only when the text has a single quote and no double
    // quote, so that it can avoid escaping.
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `agent.i18n_layers.normalize_language_id`: lowercase, `_` → `-`, trimmed; non-strings
/// normalize to the empty string (the Python `isinstance(value, str)` guard).
pub fn normalize_language_id(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim().to_lowercase().replace('_', "-"),
        _ => String::new(),
    }
}

/// `agent.i18n.supported_languages`: bundled ∪ layered ids, `en` first then sorted.
/// `layered` is the injected output of `i18n_layers.layered_languages(home)`.
pub fn supported_languages(layered: &BTreeSet<String>) -> Vec<String> {
    let mut langs: BTreeSet<String> = SUPPORTED_LANGUAGES
        .iter()
        .map(|id| (*id).to_string())
        .collect();
    langs.extend(layered.iter().cloned());
    langs.remove(DEFAULT_LANGUAGE);
    let mut result = Vec::with_capacity(langs.len() + 1);
    result.push(DEFAULT_LANGUAGE.to_string());
    result.extend(langs);
    result
}

/// `agent.i18n.resolve_language_id`: exact id, then natural alias, then bare base
/// subtag (region suffix stripped); `None` when no layer supplies the language.
pub fn resolve_language_id(value: &Value, supported: &[String]) -> Option<String> {
    let key = normalize_language_id(value);
    if key.is_empty() {
        return None;
    }
    if supported.iter().any(|id| id == &key) {
        return Some(key);
    }
    if let Some(entry) = LANGUAGE_ALIASES
        .iter()
        .find(|entry| entry.0 == key.as_str())
    {
        let alias = entry.1;
        if supported.iter().any(|id| id.as_str() == alias) {
            return Some(alias.to_string());
        }
    }
    let base = key.split_once('-').map_or(key.as_str(), |(head, _)| head);
    if supported.iter().any(|id| id.as_str() == base) {
        Some(base.to_string())
    } else {
        None
    }
}

/// Pure part of `hermes_cli.config_language.resolve_display_language`: plugin
/// discovery and cache reset are injected facts, the decision is the i18n resolver.
pub fn resolve_display_language(value: &Value, supported: &[String]) -> Option<String> {
    resolve_language_id(value, supported)
}

/// `agent.i18n._normalize_lang`: canonical id, else `DEFAULT_LANGUAGE`.
pub fn normalize_language(value: &Value, supported: &[String]) -> String {
    resolve_language_id(value, supported).unwrap_or_else(|| DEFAULT_LANGUAGE.to_string())
}

/// `hermes_cli.config_language.display_language_error`: empty (auto-detect) and any
/// resolvable language are accepted; everything else gets the install hint.
pub fn display_language_error(value: &Value, supported: &[String]) -> Option<String> {
    if py_str(value).trim().is_empty() || resolve_display_language(value, supported).is_some() {
        return None;
    }
    Some(format!(
        "✗ Unknown language {} for {}. Available: {}.\n  Install a language pack plugin (hermes plugins install <pack>) or drop <HERMES_HOME>/locales/<id>.yaml to add one.",
        py_repr(value),
        DISPLAY_LANGUAGE_KEY,
        supported.join(", ")
    ))
}

/// Compose every pure language helper over one injected fact bundle.
pub fn language_verdict(facts: &LangFacts) -> LangVerdict {
    let layered: BTreeSet<String> = facts.layered.iter().cloned().collect();
    let supported = supported_languages(&layered);
    LangVerdict {
        canonical: resolve_display_language(&facts.value, &supported),
        error: display_language_error(&facts.value, &supported),
        effective: normalize_language(&facts.value, &supported),
        normalized: normalize_language_id(&facts.value),
        supported,
    }
}
