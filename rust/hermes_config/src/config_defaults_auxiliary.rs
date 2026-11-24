//! F1 config-defaults-auxiliary **pure helpers**: default auxiliary-task model blocks
//! and `**extra` override decisions over injected facts.
//!
//! Rust port of the sole real helper in `hermes_cli/config_defaults_auxiliary.py`:
//!
//! * [`aux_block`] — `_aux(timeout, *, reasoning_effort=True, **extra)`: build the
//!   standard per-task model block, conditionally append the `reasoning_effort` key,
//!   then overlay the injected `extra` keys (which may override any standard key
//!   except the positional `timeout` and the named `reasoning_effort`, exactly as
//!   Python's `**extra` binding rules forbid).
//! * [`aux_defaults_verdict`] — composes [`aux_block`] over one [`AuxDefaultsFacts`]
//!   bundle; the produced block is the verdict.
//!
//! The standard block shape, key order and the "omit `reasoning_effort` when falsy"
//! rule are copied from the pinned source (the same factory that produces the
//! `DEFAULT_CONFIG["auxiliary"]` task blocks in `hermes_cli/config_defaults.py`).
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads or logs. The timeout, the reasoning flag and the `extra`
//! overlay are all injected facts. Fixtures: `migration/fixtures/config_defaults_auxiliary.json`
//! (generator `migration/gen_config_defaults_auxiliary_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Every external fact the auxiliary-default decisions read. Nothing is derived from
/// process-global state: `timeout` is the value the caller passed positionally (kept
/// as [`Value`] because the Python factory assigns it verbatim with no coercion),
/// `reasoning_effort` is the keyword-only append flag and `extra` is the injected
/// `**extra` overlay mapping.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuxDefaultsFacts {
    /// The positional `timeout` argument of `_aux` (e.g. `120`, `30`, `900`).
    pub timeout: Value,
    /// The keyword-only `reasoning_effort` flag. Python uses truthiness; every real
    /// caller in `config_defaults.py` passes a `bool`, so that is the modelled shape.
    pub reasoning_effort: bool,
    /// The injected `**extra` keyword mapping overlaid after the standard keys.
    pub extra: Value,
}

/// The verdict of the pure auxiliary-default pipeline over [`AuxDefaultsFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuxDefaultsVerdict {
    /// The full block returned by `_aux(timeout, reasoning_effort=..., **extra)`:
    /// standard defaults, optional `reasoning_effort`, then the `extra` overrides.
    pub block: Value,
}

/// Port of `hermes_cli.config_defaults_auxiliary._aux`: build the standard auxiliary
/// task model block, append `reasoning_effort` when the flag is set, then overlay the
/// `extra` mapping. Non-mapping `extra` values are ignored (Python's `**extra` can
/// only ever be a keyword mapping, so this is the lossless no-op for malformed input).
pub fn aux_block(timeout: &Value, reasoning_effort: bool, extra: &Value) -> Value {
    let mut block = Map::new();
    block.insert("provider".to_string(), Value::String("auto".to_string()));
    block.insert("model".to_string(), Value::String(String::new()));
    block.insert("base_url".to_string(), Value::String(String::new()));
    block.insert("api_key".to_string(), Value::String(String::new()));
    block.insert("timeout".to_string(), timeout.clone());
    block.insert("extra_body".to_string(), Value::Object(Map::new()));
    if reasoning_effort {
        block.insert("reasoning_effort".to_string(), Value::String(String::new()));
    }
    if let Some(fields) = extra.as_object() {
        for (key, value) in fields {
            block.insert(key.clone(), value.clone());
        }
    }
    Value::Object(block)
}

/// Compose the auxiliary-default helper over one injected fact bundle.
pub fn aux_defaults_verdict(facts: &AuxDefaultsFacts) -> AuxDefaultsVerdict {
    AuxDefaultsVerdict {
        block: aux_block(&facts.timeout, facts.reasoning_effort, &facts.extra),
    }
}
