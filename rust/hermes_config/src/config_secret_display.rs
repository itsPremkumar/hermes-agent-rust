//! F1 config-secret-display **pure helpers**: the display-time masking decisions of
//! `hermes_cli/config_secret_display.py`, over injected facts only.
//!
//! Rust port of the two real functions in that module and the pure helpers they
//! import:
//!
//! * [`maskable_secret_text`] — port of `_maskable_secret_text`: which scalar
//!   values have display text worth masking (numbers count, booleans do not).
//! * [`mask_secret`] — port of `agent.redact.mask_secret` at the config-display
//!   call site: head/tail masking, a short-value placeholder and stripping of
//!   display-control bytes so a mask never emits multiline/invisible bytes.
//! * [`is_secret_config_key`] / [`is_env_config_key`] / [`is_env_placeholder`] —
//!   ports of `hermes_cli.config._is_secret_config_key`, `_is_env_config_key`
//!   and the `_ENV_PLACEHOLDER_RE.match` decision.
//! * [`redact_config_value`] — port of the composed structural redaction walk
//!   over a dict/list value; [`display_verdict`] composes it over [`DisplayFacts`].
//!
//! Everything impure stays OUT: `config get`'s `_redact_enabled` / `raw` gates,
//! `redact_key` (colour-aware), and all file/env/clock/network reads. This
//! module reads no filesystem, process environment, clock, network or real
//! secret; fixture values are placeholders. Fixtures:
//! `migration/fixtures/config_secret_display.json` (generator
//! `migration/gen_config_secret_display_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Every external fact the display decisions read: the config value to walk and
/// the initial recursion depth (the `_depth` argument of `redact_config_value`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayFacts {
    /// Injected config value. Fixture values are placeholders, never credentials.
    pub value: Value,
    /// Initial `_depth` of the bounded recursive walk (normally 0).
    pub depth: u32,
}

/// The composed verdict of the display-masking pipeline over [`DisplayFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayVerdict {
    /// Deep copy of the injected value with credential-shaped keys masked.
    pub redacted: Value,
}

/// Port of `_maskable_secret_text`: display text of a scalar under a secret key,
/// or an empty string. YAML/`config set` coerce all-digit values to numbers, so
/// numbers count too; booleans are excluded before the numeric check.
pub fn maskable_secret_text(value: &Value) -> String {
    match value {
        Value::Bool(_) => String::new(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

fn is_display_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{00}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
    )
}

/// Port of `agent.redact.mask_secret` with the defaults used at the config-display
/// call site (`head=4`, `tail=4`, `floor=12`, `placeholder="***"`, `empty=""`).
/// Control bytes are stripped first, so the visible head/tail cannot corrupt
/// display output; a value short enough after stripping gets only `***`.
pub fn mask_secret(value: &str) -> String {
    let cleaned: Vec<char> = value
        .chars()
        .filter(|ch| !is_display_control(*ch))
        .collect();
    if cleaned.is_empty() {
        return String::new();
    }
    if cleaned.len() < 12 {
        return "***".to_string();
    }
    let head: String = cleaned[..4].iter().collect();
    let tail: String = cleaned[cleaned.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

/// Port of `_ENV_PLACEHOLDER_RE` (`^\$\{[A-Za-z_][A-Za-z0-9_]*\}$`): a `${NAME}`
/// reference is not a credential and must be displayed verbatim.
pub fn is_env_placeholder(text: &str) -> bool {
    let Some(inner) = text
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    let mut chars = inner.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Exact-match key names whose value is a credential. Suffix-only matching
/// would mask `token_count`, so these stay exact.
const SECRET_CONFIG_KEYS: [&str; 15] = [
    "api_key",
    "apikey",
    "key",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "authorization",
    "private_key",
    "bearer",
    "jwt",
];
const SECRET_CONFIG_KEY_SUFFIXES: [&str; 6] = [
    "_api_key",
    "_token",
    "_secret",
    "_password",
    "_key",
    "_access_key",
];
const NON_SECRET_KEY_SUFFIXES: [&str; 6] = ["_url", "_host", "_user", "_id", "_domain", "_scheme"];

/// Keys `hermes config set` routes to `.env`. Env-routed keys are credentials by
/// default, with a few documented non-secret exceptions.
const ENV_CONFIG_KEYS: [&str; 30] = [
    "OPENROUTER_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "VOICE_TOOLS_OPENAI_KEY",
    "EXA_API_KEY",
    "PARALLEL_API_KEY",
    "FIRECRAWL_API_KEY",
    "FIRECRAWL_API_URL",
    "FIRECRAWL_GATEWAY_URL",
    "TOOL_GATEWAY_URL",
    "CONNECTOR_GATEWAY_URL",
    "TOOL_GATEWAY_DOMAIN",
    "TOOL_GATEWAY_SCHEME",
    "TOOL_GATEWAY_USER_TOKEN",
    "TAVILY_API_KEY",
    "PERPLEXITY_API_KEY",
    "API_SERVER_KEY",
    "BROWSERBASE_API_KEY",
    "BROWSERBASE_PROJECT_ID",
    "BROWSER_USE_API_KEY",
    "FAL_KEY",
    "TELEGRAM_BOT_TOKEN",
    "DISCORD_BOT_TOKEN",
    "TERMINAL_SSH_HOST",
    "TERMINAL_SSH_USER",
    "TERMINAL_SSH_KEY",
    "SUDO_PASSWORD",
    "SLACK_BOT_TOKEN",
    "SLACK_APP_TOKEN",
    "GITHUB_TOKEN",
];

/// Port of `_is_env_config_key`: dotted keys are not env keys; bare uppercase
/// env names are, by exact membership, a credential suffix or `TERMINAL_SSH*`.
pub fn is_env_config_key(key: &str) -> bool {
    if key.contains('.') {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    ENV_CONFIG_KEYS.contains(&upper.as_str())
        || ["_API_KEY", "_TOKEN", "_SECRET"]
            .iter()
            .any(|suffix| upper.ends_with(suffix))
        || upper.starts_with("TERMINAL_SSH")
}

/// Port of `_is_secret_config_key`: decide from the LAST segment, folding header
/// names (`X-API-Key`) to snake_case. Env-routed keys invert the test — only
/// their explicit non-secret suffixes stay visible.
pub fn is_secret_config_key(key: &str) -> bool {
    let leaf = key
        .rsplit('.')
        .next()
        .unwrap_or(key)
        .to_ascii_lowercase()
        .replace('-', "_");
    if is_env_config_key(key) {
        return !NON_SECRET_KEY_SUFFIXES
            .iter()
            .any(|suffix| leaf.ends_with(suffix));
    }
    SECRET_CONFIG_KEYS.contains(&leaf.as_str())
        || SECRET_CONFIG_KEY_SUFFIXES
            .iter()
            .any(|suffix| leaf.ends_with(suffix))
}

const MAX_DISPLAY_DEPTH: u32 = 20;

/// Port of `redact_config_value`: a structural copy of `value` with
/// credential-shaped keys masked. Recursion is bounded by `_depth > 20` (the
/// Python guard against pathological/cyclic configs), which leaves the value
/// untouched past that point.
pub fn redact_config_value(value: &Value, depth: u32) -> Value {
    if depth > MAX_DISPLAY_DEPTH {
        return value.clone();
    }
    match value {
        Value::Object(entries) => {
            let mut masked = Map::new();
            for (key, inner) in entries {
                let text = maskable_secret_text(inner);
                let should_mask =
                    is_secret_config_key(key) && !text.is_empty() && !is_env_placeholder(&text);
                let displayed = if should_mask {
                    Value::String(mask_secret(&text))
                } else {
                    redact_config_value(inner, depth + 1)
                };
                masked.insert(key.clone(), displayed);
            }
            Value::Object(masked)
        }
        Value::Array(rows) => Value::Array(
            rows.iter()
                .map(|row| redact_config_value(row, depth + 1))
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Compose the full display-masking verdict over [`DisplayFacts`].
pub fn display_verdict(facts: &DisplayFacts) -> DisplayVerdict {
    DisplayVerdict {
        redacted: redact_config_value(&facts.value, facts.depth),
    }
}
