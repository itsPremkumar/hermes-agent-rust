//! F1 config-env-routing **pure helpers**: the bare-name → `.env` routing rule and
//! the stale-copy lifecycle decision, over injected facts only.
//!
//! Rust port of the decision cores of `hermes_cli/config_env_routing.py`:
//!
//! * [`is_registered_env_name`] — membership in `OPTIONAL_ENV_VARS` /
//!   `_EXTRA_ENV_KEYS` (both injected as name sets) or a `setup_hidden_env` suffix
//!   match (injected suffix table, port of
//!   `hermes_cli/setup_hidden_env.py::is_setup_hidden_env`).
//! * [`is_env_setting_key`] — the routing rule itself: a dotted key is never
//!   routed; a bare key is routed when it matches `_ENV_SHAPE_RE`
//!   (`^[A-Z][A-Z0-9_]*$`, case-sensitive) OR its uppercased form is registered.
//! * [`stale_config_copies`] — the pure decision inside the impure writer
//!   `_drop_config_yaml_copies`: which of `{key, key.upper()}` top-level
//!   `config.yaml` copies are stale. For an already-uppercase key that set has a
//!   single member, so a lowercase copy is deliberately NOT removed.
//!
//! The verdict also records the canonical name (`key.upper()`) that all three
//! impure wrappers (`save_env_setting` / `remove_env_setting` / `read_env_setting`)
//! pass to their env seams. Those wrappers write `.env`, rewrite `config.yaml` or
//! print a stale-copy note, so they are intentionally NOT ported here: this module
//! touches no filesystem, process environment, clock, network or real secrets.
//! Fixtures: `migration/fixtures/env_routing.json` (generator
//! `migration/gen_env_routing_fixtures.py`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Every external fact the routing decisions read. The registry tables, the hidden
/// suffix list and the observed `config.yaml` key set are supplied by the caller;
/// nothing is loaded from a file or from process-global state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvRoutingFacts {
    /// The bare (undotted or dotted) key as typed by the user.
    pub key: String,
    /// Injected `hermes_cli.config.OPTIONAL_ENV_VARS` names.
    pub optional_env_names: BTreeSet<String>,
    /// Injected `hermes_cli.config._EXTRA_ENV_KEYS` names.
    pub extra_env_names: BTreeSet<String>,
    /// Injected `setup_hidden_env.SETUP_HIDDEN_ENV_SUFFIXES`.
    pub setup_hidden_suffixes: Vec<String>,
    /// Injected top-level `config.yaml` keys (names only, never values).
    pub config_yaml_keys: BTreeSet<String>,
}

/// The full verdict of the pure routing pipeline over [`EnvRoutingFacts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvRoutingVerdict {
    /// `is_registered_env_name(key.upper())` over the injected registries.
    pub registered: bool,
    /// `_ENV_SHAPE_RE.match(key)` — `^[A-Z][A-Z0-9_]*$`, case-sensitive.
    pub matches_env_shape: bool,
    /// `is_env_setting_key(key)` — the final `.env` routing decision.
    pub is_env_setting_key: bool,
    /// Canonical name (`key.upper()`) used by every impure wrapper.
    pub env_name: String,
    /// Sorted names from `{key, key.upper()}` found in the injected config keys.
    pub stale_config_copies: Vec<String>,
    /// True when `_drop_config_yaml_copies` would rewrite `config.yaml`.
    pub would_drop_config_copy: bool,
}

/// Port of `hermes_cli.setup_hidden_env.is_setup_hidden_env` with its suffix table
/// injected. Python's `str.endswith(())` is false, so an empty table matches nothing.
pub fn is_setup_hidden_env(name: &str, suffixes: &[String]) -> bool {
    suffixes.iter().any(|suffix| name.ends_with(suffix))
}

/// Port of `hermes_cli.config_env_routing.is_registered_env_name` — the imported
/// registries and the hidden-suffix predicate are replaced by [`EnvRoutingFacts`].
pub fn is_registered_env_name(name: &str, facts: &EnvRoutingFacts) -> bool {
    facts.optional_env_names.contains(name)
        || facts.extra_env_names.contains(name)
        || is_setup_hidden_env(name, &facts.setup_hidden_suffixes)
}

/// Port of `_ENV_SHAPE_RE.match(key)` for `^[A-Z][A-Z0-9_]*$`.
///
/// Python's `$` also matches immediately before a single trailing newline, so
/// `"FOO\n"` matches while `"FOO\n\n"` and `"FOO\r\n"` do not; that is why exactly
/// one trailing `\n` is stripped before the ASCII scan.
pub fn matches_env_shape(key: &str) -> bool {
    let body = key.strip_suffix('\n').unwrap_or(key);
    let mut bytes = body.bytes();
    if !matches!(bytes.next(), Some(b'A'..=b'Z')) {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Port of `hermes_cli.config_env_routing.is_env_setting_key`: dotted keys stay in
/// `config.yaml`; bare `UPPER_SNAKE` names and registered names typed in any case
/// route to `.env`.
pub fn is_env_setting_key(key: &str, facts: &EnvRoutingFacts) -> bool {
    if key.contains('.') {
        return false;
    }
    matches_env_shape(key) || is_registered_env_name(&key.to_uppercase(), facts)
}

/// The pure decision of `hermes_cli.config_env_routing._drop_config_yaml_copies`:
/// the intersection of the injected config keys with `{key, key.upper()}`, sorted
/// for deterministic replay (Python builds a set, which has no stable order).
pub fn stale_config_copies(key: &str, facts: &EnvRoutingFacts) -> Vec<String> {
    let candidates: BTreeSet<String> = [key.to_string(), key.to_uppercase()].into_iter().collect();
    facts
        .config_yaml_keys
        .iter()
        .filter(|name| candidates.contains(name.as_str()))
        .cloned()
        .collect()
}

/// Compose the full routing verdict over [`EnvRoutingFacts`].
pub fn env_routing_verdict(facts: &EnvRoutingFacts) -> EnvRoutingVerdict {
    let env_name = facts.key.to_uppercase();
    let stale = stale_config_copies(&facts.key, facts);
    let would_drop = !stale.is_empty();
    EnvRoutingVerdict {
        registered: is_registered_env_name(&env_name, facts),
        matches_env_shape: matches_env_shape(&facts.key),
        is_env_setting_key: is_env_setting_key(&facts.key, facts),
        env_name,
        stale_config_copies: stale,
        would_drop_config_copy: would_drop,
    }
}
