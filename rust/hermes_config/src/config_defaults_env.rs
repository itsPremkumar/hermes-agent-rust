//! F1 config-defaults-env **pure helpers**: the entry-factory and optional-key
//! overlay decisions of `hermes_cli/config_defaults_env.py`.
//!
//! Rust port of the real (side-effect-free) helpers in that pinned Python module:
//!
//! * [`env_entry`] — `_env(description, prompt, **keys)`: the base `description`/
//!   `prompt` entry with an arbitrary keyword overlay (which may add `password`,
//!   `category`, `advanced`, `url`, `tools`, ...).
//! * [`category_entry`] — `_category(category, password, advanced)`'s `make(...)`
//!   closure: conditionally append `help`/`url`/`tools`, conditionally write
//!   `password` (only when it is not `None`), always write `category`, and write
//!   `advanced: true` only when the effective flag is truthy. A key that was
//!   *omitted* is Python's `_OMIT` sentinel; a key present with JSON `null` is an
//!   explicit `None`, which is a different decision for `url` and `password`.
//! * [`base_url_entry`] — `_base_url(name, prompt_name=None)`: the `*_BASE_URL`
//!   override entry built through the `_prov` factory with `url=None` and
//!   `password=False`.
//! * [`CATEGORY_FACTORIES`] — the five pre-built factories (`_prov`, `_tool`,
//!   `_msg`, `_skill`, `_setting`) that drive every entry in
//!   `DEFAULT_CONFIG["OPTIONAL_ENV_VARS"]`.
//!
//! `OptionalEnvVars` (the one-shot lazy dict) is deliberately **not** ported: its
//! `_ready()` uses a lock, thread-local state and a fill callback that may read
//! config, so it is not a pure helper. Only its output — the entries produced by
//! the factories above — is modelled here.
//!
//! This module is a **pure decision layer**: no filesystem, environment, clock,
//! network, threads or logs. Every input is an injected fact. Fixtures:
//! `migration/fixtures/config_defaults_env.json` (generator
//! `migration/gen_config_defaults_env_fixtures.py`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One of the five pre-built category factories of the Python module. `password`
/// is the factory's default: `None` means the factory was built with
/// `password=None`, so the `password` key is omitted unless the caller supplies one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategorySpec<'a> {
    /// Python factory name (`_prov`, `_tool`, ...).
    pub name: &'a str,
    /// `category` value the factory writes into every entry.
    pub category: &'a str,
    /// Keyword-only `password` default of the factory.
    pub password: Option<bool>,
    /// Keyword-only `advanced` default of the factory.
    pub advanced: bool,
}

/// `_prov = _category("provider", password=True, advanced=True)`.
pub const PROVIDER: CategorySpec<'static> = CategorySpec {
    name: "_prov",
    category: "provider",
    password: Some(true),
    advanced: true,
};
/// `_tool = _category("tool", password=True, advanced=False)`.
pub const TOOL: CategorySpec<'static> = CategorySpec {
    name: "_tool",
    category: "tool",
    password: Some(true),
    advanced: false,
};
/// `_msg = _category("messaging", password=False, advanced=False)`.
pub const MESSAGING: CategorySpec<'static> = CategorySpec {
    name: "_msg",
    category: "messaging",
    password: Some(false),
    advanced: false,
};
/// `_skill = _category("skill", password=True, advanced=True)`.
pub const SKILL: CategorySpec<'static> = CategorySpec {
    name: "_skill",
    category: "skill",
    password: Some(true),
    advanced: true,
};
/// `_setting = _category("setting", password=False, advanced=False)`.
pub const SETTING: CategorySpec<'static> = CategorySpec {
    name: "_setting",
    category: "setting",
    password: Some(false),
    advanced: false,
};

/// The five category factories, in the order they are defined in the Python module.
pub const CATEGORY_FACTORIES: [CategorySpec<'static>; 5] =
    [PROVIDER, TOOL, MESSAGING, SKILL, SETTING];

/// Every external fact the env-default decisions read. Nothing is derived from
/// process-global state. `make_args` uses presence to distinguish an omitted
/// argument (`_OMIT`) from an explicitly passed `None` (JSON `null`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvDefaultsFacts {
    /// Positional `description` argument of `_env` and of the category `make`.
    pub description: String,
    /// Positional `prompt` argument of `_env` and of the category `make`.
    pub prompt: String,
    /// `**keys` passed to `_env`; Python forbids `description`/`prompt` here.
    pub extra_keys: BTreeMap<String, Value>,
    /// `_category(category, ...)` — the `category` written into the entry.
    pub category: String,
    /// `_category(..., password, ...)` factory default (`None` = omit the key).
    pub category_password: Option<bool>,
    /// `_category(..., advanced)` factory default.
    pub category_advanced: bool,
    /// Explicitly supplied arguments to the category `make(...)`: absent means
    /// `_OMIT`, present `null` means an explicit `None`. Recognised keys are
    /// `url`, `help`, `tools`, `password` and `advanced`.
    pub make_args: BTreeMap<String, Value>,
    /// Positional `name` argument of `_base_url`.
    pub base_url_name: String,
    /// Positional `prompt_name` argument of `_base_url` (`None` = the default).
    pub base_url_prompt_name: Option<String>,
}

/// The full verdict of the pure env-default pipeline over [`EnvDefaultsFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvDefaultsVerdict {
    /// `_env(description, prompt, **extra_keys)`.
    pub env_entry: Value,
    /// Selected category factory applied to `make_args`.
    pub category_entry: Value,
    /// `_base_url(name, prompt_name)` (always the `_prov` factory).
    pub base_url_entry: Value,
}

/// Python truthiness, used only for the `advanced` flag where the real helper
/// does `if advanced:`. Real callers pass booleans; the other shapes follow
/// Python semantics for completeness.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// `hermes_cli.config_defaults_env._env`: base entry plus the `**keys` overlay.
/// As in Python, a duplicated key in `extra_keys` overwrites the base value.
pub fn env_entry(description: &str, prompt: &str, extra_keys: &BTreeMap<String, Value>) -> Value {
    let mut entry = Map::new();
    entry.insert(
        "description".to_string(),
        Value::String(description.to_string()),
    );
    entry.insert("prompt".to_string(), Value::String(prompt.to_string()));
    for (key, value) in extra_keys {
        entry.insert(key.clone(), value.clone());
    }
    Value::Object(entry)
}

/// The `make(...)` closure returned by `hermes_cli.config_defaults_env._category`.
///
/// `supplied` holds only the arguments the caller actually passed: `help`/`url`/
/// `tools` are written when present (even when their value is `null`), `password`
/// is written when it is not `null` (so an explicit `False` *is* written), and
/// `advanced` overrides the factory default only when supplied.
pub fn category_entry(
    category: &str,
    factory_password: Option<bool>,
    factory_advanced: bool,
    description: &str,
    prompt: &str,
    supplied: &BTreeMap<String, Value>,
) -> Value {
    let mut entry = Map::new();
    entry.insert(
        "description".to_string(),
        Value::String(description.to_string()),
    );
    entry.insert("prompt".to_string(), Value::String(prompt.to_string()));
    for key in ["help", "url", "tools"] {
        if let Some(value) = supplied.get(key) {
            entry.insert(key.to_string(), value.clone());
        }
    }
    let password = supplied
        .get("password")
        .cloned()
        .unwrap_or_else(|| factory_password.map(Value::Bool).unwrap_or(Value::Null));
    if !password.is_null() {
        entry.insert("password".to_string(), password);
    }
    entry.insert("category".to_string(), Value::String(category.to_string()));
    let advanced = supplied.get("advanced").map_or(factory_advanced, is_truthy);
    if advanced {
        entry.insert("advanced".to_string(), Value::Bool(true));
    }
    Value::Object(entry)
}

/// `hermes_cli.config_defaults_env._base_url`: a provider `*_BASE_URL` override
/// entry. The `url` positional argument is explicitly `None` and `password` is
/// explicitly `False`, both through the `_prov` factory.
pub fn base_url_entry(name: &str, prompt_name: Option<&str>) -> Value {
    let label = prompt_name.filter(|text| !text.is_empty()).unwrap_or(name);
    let description = format!("{name} base URL override");
    let prompt = format!("{label} base URL (leave empty for default)");
    let mut supplied = BTreeMap::new();
    supplied.insert("url".to_string(), Value::Null);
    supplied.insert("password".to_string(), Value::Bool(false));
    category_entry(
        PROVIDER.category,
        PROVIDER.password,
        PROVIDER.advanced,
        &description,
        &prompt,
        &supplied,
    )
}

/// Compose every pure helper over one injected fact bundle.
pub fn env_defaults_verdict(facts: &EnvDefaultsFacts) -> EnvDefaultsVerdict {
    EnvDefaultsVerdict {
        env_entry: env_entry(&facts.description, &facts.prompt, &facts.extra_keys),
        category_entry: category_entry(
            &facts.category,
            facts.category_password,
            facts.category_advanced,
            &facts.description,
            &facts.prompt,
            &facts.make_args,
        ),
        base_url_entry: base_url_entry(&facts.base_url_name, facts.base_url_prompt_name.as_deref()),
    }
}
