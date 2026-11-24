//! F1 config-runtime-keys **pure helpers**: the runtime-key / default-decision
//! layer of `hermes_cli/config_runtime_keys.py`, ported over injected facts.
//!
//! Rust ports of the side-effect-free decision cores of that module and the two
//! pure helpers it delegates to:
//!
//! * [`covered`] — `config_runtime_keys._covered`: a key matches a path when it is
//!   the path itself or sits below it (`path + "."` prefix).
//! * [`in_default_config`] — `config_runtime_keys._in_default_config`: walk a
//!   dot-separated path through a `DEFAULT_CONFIG` mapping; non-mapping nodes stop
//!   the walk. The real module reads the global `DEFAULT_CONFIG`; here the mapping is
//!   injected as [`RuntimeKeyFacts::default_config`].
//! * [`plugin_declared_config_keys`] — the pure filtering core of
//!   `config_runtime_keys.plugin_declared_config_keys`: declared `config_keys` that
//!   `DEFAULT_CONFIG` already defines are ignored. Manifest discovery, plugin gating
//!   and the memory-provider selection (`_active_manifests`,
//!   `_selected_memory_provider_manifest`) are impure and are injected as
//!   [`RuntimeKeyFacts::active_plugin_config_keys`].
//! * [`is_preset_field_path`] — `hermes_cli/moa_config.py::is_preset_field_path`:
//!   only a preset's own read fields and its aggregator slot fields qualify.
//! * [`selection_config_keys`] —
//!   `tools/tool_backend_helpers.py::selection_config_keys`, computed from its own
//!   static selection tables (no I/O).
//! * [`is_runtime_read_key`] / [`runtime_key_verdict`] —
//!   `config_runtime_keys.is_runtime_read_key`, the OR of the four owner decisions.
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads or logs. Log-only warnings emitted by the Python originals
//! are not part of any return value and are intentionally dropped.
//! Fixtures: `migration/fixtures/config_runtime_keys.json` (generator
//! `migration/gen_config_runtime_keys_fixtures.py`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Core-owned keys read at runtime but absent from `DEFAULT_CONFIG` (ported from
/// `config_runtime_keys.CORE_RUNTIME_KEYS`), paired with their reader for reference.
pub const CORE_RUNTIME_KEYS: &[(&str, &str)] = &[
    (
        "computer_use.backend",
        "plugins/computer_use/__init__.py configured_backend_name() (unset = cua)",
    ),
    (
        "dashboard.kanban",
        "plugins/kanban/dashboard/plugin_api.py (bundled dashboard tab preferences)",
    ),
];

/// `moa_config._FLAT_PRESET_KEYS`: fields `_normalize_preset` reads under any preset.
const FLAT_PRESET_KEYS: &[&str] = &[
    "reference_models",
    "aggregator",
    "reference_temperature",
    "aggregator_temperature",
    "reference_timeout",
    "degraded_reference_policy",
    "fanout",
    "enabled",
];

/// `moa_config._AGGREGATOR_SLOT_FIELDS`: accepted under `...aggregator.<field>`.
const AGGREGATOR_SLOT_FIELDS: &[&str] = &["provider", "model", "reasoning_effort"];

/// `tool_backend_helpers._SELECTION_NAME_KEYS`: provider-selection key per category.
const SELECTION_NAME_KEYS: &[(&str, &[&str])] = &[
    ("browser", &["cloud_provider"]),
    ("web", &["backend"]),
    ("image_gen", &["provider", "backend", "cloud_provider"]),
    ("video_gen", &["provider", "backend", "cloud_provider"]),
    ("tts", &["provider", "backend", "cloud_provider"]),
    ("stt", &["provider", "backend", "cloud_provider"]),
];

/// `tool_backend_helpers._EXTRA_SELECTION_KEYS`: per-capability selection keys.
const EXTRA_SELECTION_KEYS: &[(&str, &[&str])] = &[("web", &["search_backend", "extract_backend"])];

/// Every external fact the runtime-key decisions read. Nothing is derived from
/// process-global state: `default_config` is the injected `DEFAULT_CONFIG` mapping and
/// `active_plugin_config_keys` are the `config_keys` of the active plugins, gathered
/// by the loader's impure discovery/gating before this pure layer runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeKeyFacts {
    /// The split key being validated (the schema walk already refused it).
    pub parts: Vec<String>,
    /// Injected `DEFAULT_CONFIG` mapping used to ignore already-schema'd paths.
    pub default_config: Value,
    /// `config_keys` declared by the active plugins (before DEFAULT_CONFIG filtering).
    pub active_plugin_config_keys: Vec<String>,
}

/// The full verdict of the pure runtime-key decision over [`RuntimeKeyFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeKeyVerdict {
    /// `".".join(parts)` — the dotted form the three path-owner decisions use.
    pub dotted: String,
    /// `moa_config.is_preset_field_path(parts)`.
    pub is_preset_field: bool,
    /// Dotted key is one of `selection_config_keys()`.
    pub in_selection_keys: bool,
    /// Dotted key is at or below a [`CORE_RUNTIME_KEYS`] path.
    pub in_core_runtime_keys: bool,
    /// `in_default_config(default_config, dotted)`.
    pub in_default_config: bool,
    /// Declared plugin keys kept after dropping DEFAULT_CONFIG paths (sorted, unique).
    pub plugin_declared_config_keys: Vec<String>,
    /// Dotted key is at or below a kept plugin-declared path.
    pub in_plugin_declared: bool,
    /// Final `is_runtime_read_key` verdict (the OR of the four owner decisions).
    pub is_runtime_read_key: bool,
}

/// `config_runtime_keys._covered`: exact path or `path + "."` prefix match.
pub fn covered(key: &str, paths: &[String]) -> bool {
    paths.iter().any(|path| {
        let path = path.as_str();
        key == path || key.starts_with(format!("{path}.").as_str())
    })
}

/// `config_runtime_keys._in_default_config` over an injected `DEFAULT_CONFIG`: each
/// dot-separated segment must exist in a mapping node; a scalar node stops the walk.
pub fn in_default_config(default_config: &Value, path: &str) -> bool {
    let mut node = default_config;
    for segment in path.split('.') {
        match node.as_object().and_then(|fields| fields.get(segment)) {
            Some(next) => node = next,
            None => return false,
        }
    }
    true
}

/// `hermes_cli/moa_config.py::is_preset_field_path`: a `moa.presets.<name>.<field>`
/// path (4 segments) or `...aggregator.<slot field>` (5 segments), with a non-blank,
/// unpadded preset name.
pub fn is_preset_field_path(parts: &[String]) -> bool {
    if parts.len() != 4 && parts.len() != 5 {
        return false;
    }
    if parts[0].as_str() != "moa" || parts[1].as_str() != "presets" {
        return false;
    }
    let field = parts[3].as_str();
    if !FLAT_PRESET_KEYS.contains(&field) {
        return false;
    }
    let name = parts[2].as_str();
    if name.is_empty() || name.trim() != name {
        return false;
    }
    parts.len() == 4
        || (field == "aggregator" && AGGREGATOR_SLOT_FIELDS.contains(&parts[4].as_str()))
}

/// `tools/tool_backend_helpers.py::selection_config_keys`, computed from the static
/// selection tables. Returned sorted and unique (the Python original is a frozenset).
pub fn selection_config_keys() -> Vec<String> {
    let mut keys = BTreeSet::new();
    for (section, names) in SELECTION_NAME_KEYS {
        keys.insert(format!("{section}.use_gateway"));
        for &name in *names {
            keys.insert(format!("{section}.{name}"));
        }
        for (extra_section, extras) in EXTRA_SELECTION_KEYS {
            if *extra_section == *section {
                for &extra in *extras {
                    keys.insert(format!("{section}.{extra}"));
                }
            }
        }
    }
    keys.into_iter().collect()
}

fn core_runtime_key_paths() -> Vec<String> {
    CORE_RUNTIME_KEYS
        .iter()
        .map(|(path, _)| (*path).to_string())
        .collect()
}

/// The pure filtering core of `config_runtime_keys.plugin_declared_config_keys`:
/// declared paths already defined by `DEFAULT_CONFIG` are ignored. Returned sorted
/// and unique (the Python original is a frozenset).
pub fn plugin_declared_config_keys(
    default_config: &Value,
    active_declared: &[String],
) -> Vec<String> {
    let mut keys = BTreeSet::new();
    for path in active_declared {
        if !in_default_config(default_config, path) {
            keys.insert(path.clone());
        }
    }
    keys.into_iter().collect()
}

fn decide(parts: &[String], default_config: &Value, active: &[String]) -> RuntimeKeyVerdict {
    let dotted = parts.join(".");
    let is_preset_field = is_preset_field_path(parts);
    let in_selection_keys = covered(&dotted, &selection_config_keys());
    let in_core_runtime_keys = covered(&dotted, &core_runtime_key_paths());
    let plugin_keys = plugin_declared_config_keys(default_config, active);
    let in_plugin_declared = covered(&dotted, &plugin_keys);
    let default_config_has_path = in_default_config(default_config, &dotted);
    RuntimeKeyVerdict {
        dotted,
        is_preset_field,
        in_selection_keys,
        in_core_runtime_keys,
        in_default_config: default_config_has_path,
        plugin_declared_config_keys: plugin_keys,
        in_plugin_declared,
        is_runtime_read_key: is_preset_field
            || in_selection_keys
            || in_core_runtime_keys
            || in_plugin_declared,
    }
}

/// `config_runtime_keys.is_runtime_read_key` over injected facts.
pub fn is_runtime_read_key(
    parts: &[String],
    default_config: &Value,
    active_plugin_config_keys: &[String],
) -> bool {
    decide(parts, default_config, active_plugin_config_keys).is_runtime_read_key
}

/// Compose every pure runtime-key helper over one injected fact bundle.
pub fn runtime_key_verdict(facts: &RuntimeKeyFacts) -> RuntimeKeyVerdict {
    decide(
        &facts.parts,
        &facts.default_config,
        &facts.active_plugin_config_keys,
    )
}
