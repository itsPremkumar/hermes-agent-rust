//! F1 config-worker-save **pure helpers**: save-eligibility and persisted-payload
//! decisions over injected facts, mirroring `hermes_cli/config_worker_save.py`.
//!
//! * [`schema_default_branch`] — `_schema_default_branch`: a bypass worker freezes the
//!   schema, so branches still equal to `DEFAULT_CONFIG` were never operator choices
//!   and must not count as deletions.
//! * [`frozen_for_deletion`] — `_frozen_for_deletion` with its policy and `DEFAULT_CONFIG`
//!   reads replaced by injected facts (`policy is None` and `ignore_user_config=False`
//!   both leave the snapshot untouched).
//! * [`three_way`] / [`three_way_with_frozen`] — `_three_way`. The Python
//!   `_SAME_AS_BASE` sentinel is represented by [`three_way`] (frozen defaults to
//!   `base`); [`three_way_with_frozen`] passes an explicit operator-owned mapping,
//!   exactly like `frozen_map.get(key, {})` in the recursive Python call.
//! * [`merge_partial_save`] — `hermes_cli.config._merge_partial_save` (composed with
//!   `config_effective::deep_merge`), the ordinary `merge_existing` payload.
//! * [`save_verdict`] — `rebase_for_save`: frozen worker → three-way rebase; else
//!   `merge_existing` with a non-empty live raw → partial merge; else the caller's
//!   config verbatim.
//!
//! All external facts (worker snapshot, `load_config()` base, policy flag,
//! `DEFAULT_CONFIG`, live raw file and `merge_existing`) are injected. No filesystem,
//! env, clock, network or real secrets are read. Log-only warnings are not part of
//! any return value. Fixtures: `migration/fixtures/config_worker_save.json`
//! (generator `migration/gen_config_worker_save_fixtures.py`).

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config_effective::deep_merge;

/// The injected inputs to `rebase_for_save` and its frozen-snapshot decision.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveFacts {
    /// Injected `agent.safe_worker_policy` snapshot; `None` = ordinary (non-worker) process.
    pub worker_snapshot: Option<Value>,
    /// Injected `load_config()` result — the merged base the frozen worker loaded.
    pub base: Value,
    /// Injected `ignore_user_config` of the current policy; `false` when no policy is bound.
    pub ignore_user_config: bool,
    /// Injected `DEFAULT_CONFIG`, used only for bypass-worker snapshot narrowing.
    pub defaults: Value,
    /// The caller's desired config (the `config` argument of `save_config`).
    pub config: Value,
    /// The live file's raw content; empty/`None` becomes `{}` on the worker path.
    pub live_raw: Value,
    /// `save_config`'s `merge_existing` flag for the ordinary path.
    pub merge_existing: bool,
}

/// Which branch of `rebase_for_save` decided the persisted payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavePath {
    /// A frozen worker: edits rebased onto the live file with a three-way merge.
    WorkerThreeWay,
    /// Ordinary process with `merge_existing` and a non-empty live raw file.
    MergePartial,
    /// No rebase: the caller's config is persisted verbatim.
    #[default]
    AsIs,
}

/// The persisted payload plus the eligibility decision behind it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveVerdict {
    pub path: SavePath,
    pub payload: Value,
    /// Operator-owned snapshot after bypass narrowing; `None` off the worker path.
    pub frozen: Option<Value>,
}

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`,
/// `null` are falsy). Mirrors the `live_raw or {}` / `merge_existing and live_raw`
/// guards of `rebase_for_save`.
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

/// `_schema_default_branch`: *snapshot* without branches still at their schema default.
pub fn schema_default_branch(snapshot: &Value, defaults: &Value) -> Value {
    let (Some(snapshot_map), Some(defaults_map)) = (snapshot.as_object(), defaults.as_object())
    else {
        return snapshot.clone();
    };
    let mut kept = Map::new();
    for (key, value) in snapshot_map {
        let Some(default) = defaults_map.get(key) else {
            kept.insert(key.clone(), value.clone());
            continue;
        };
        if value == default {
            continue;
        }
        if value.is_object() && default.is_object() {
            let nested = schema_default_branch(value, default);
            if nested.as_object().is_some_and(|fields| !fields.is_empty()) {
                kept.insert(key.clone(), nested);
            }
        } else {
            kept.insert(key.clone(), value.clone());
        }
    }
    Value::Object(kept)
}

/// `_frozen_for_deletion` with the policy read and `DEFAULT_CONFIG` import injected.
pub fn frozen_for_deletion(snapshot: &Value, ignore_user_config: bool, defaults: &Value) -> Value {
    if !ignore_user_config {
        return snapshot.clone();
    }
    schema_default_branch(snapshot, defaults)
}

/// The three-way merge core. `frozen = None` is the Python `_SAME_AS_BASE` sentinel
/// (frozen starts as `base`); recursive calls always pass explicit `{}`-defaults.
fn three_way_inner(live: &Value, desired: &Value, base: &Value, frozen: Option<&Value>) -> Value {
    let frozen: Cow<'_, Value> = match frozen {
        Some(value) => Cow::Borrowed(value),
        None => Cow::Owned(base.clone()),
    };
    if desired == base {
        return live.clone();
    }

    let empty_frozen_map = Map::new();
    let empty_frozen_value = Value::Object(Map::new());
    let null = Value::Null;

    if let (Some(desired_map), Some(base_map), Some(live_map)) =
        (desired.as_object(), base.as_object(), live.as_object())
    {
        let frozen_map = frozen.as_ref().as_object().unwrap_or(&empty_frozen_map);
        let mut merged = live_map.clone();
        for (key, value) in desired_map {
            let Some(base_value) = base_map.get(key) else {
                merged.insert(key.clone(), value.clone());
                continue;
            };
            if value == base_value {
                continue;
            }
            let observed = live_map.get(key).unwrap_or(&null);
            let from_base;
            let current = if (base_value.is_object() && !observed.is_object())
                || (base_value.is_array() && !observed.is_array())
            {
                if live_map.contains_key(key) || frozen_map.contains_key(key) {
                    continue; // concurrently deleted/replaced live branch: live wins
                }
                from_base = base_value.clone(); // default-only branch
                &from_base
            } else {
                observed
            };
            let child_frozen = frozen_map.get(key).unwrap_or(&empty_frozen_value);
            let next = three_way_inner(current, value, base_value, Some(child_frozen));
            merged.insert(key.clone(), next);
        }
        return Value::Object(merged);
    }

    if let (Some(desired_list), Some(base_list), Some(live_list)) =
        (desired.as_array(), base.as_array(), live.as_array())
    {
        let removed: Vec<&Value> = base_list
            .iter()
            .filter(|item| !desired_list.contains(item))
            .collect();
        let kept: Vec<Value> = live_list
            .iter()
            .filter(|item| !removed.contains(item))
            .cloned()
            .collect();
        let mut result = kept.clone();
        for item in desired_list {
            if !base_list.contains(item) && !kept.contains(item) {
                result.push(item.clone());
            }
        }
        return Value::Array(result);
    }

    desired.clone()
}

/// `_three_way(live, desired, base)` with Python's `_SAME_AS_BASE` frozen sentinel.
pub fn three_way(live: &Value, desired: &Value, base: &Value) -> Value {
    three_way_inner(live, desired, base, None)
}

/// `_three_way(live, desired, base, frozen=...)` with an explicit operator-owned map.
pub fn three_way_with_frozen(live: &Value, desired: &Value, base: &Value, frozen: &Value) -> Value {
    three_way_inner(live, desired, base, Some(frozen))
}

/// `hermes_cli.config._merge_partial_save`: omitted sections are preserved; shared
/// dict sections deep-merge so one nested key can change without dropping siblings.
pub fn merge_partial_save(raw: &Value, override_value: &Value) -> Value {
    let mut result = override_value.as_object().cloned().unwrap_or_default();
    let Some(raw_map) = raw.as_object() else {
        return Value::Object(result);
    };
    for (key, value) in raw_map {
        match result.get(key) {
            Some(existing) if existing.is_object() && value.is_object() => {
                let merged = deep_merge(value, existing);
                result.insert(key.clone(), merged);
            }
            Some(_) => {}
            None => {
                result.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(result)
}

/// `rebase_for_save` over injected facts: decide what `save_config` persists.
pub fn save_verdict(facts: &SaveFacts) -> SaveVerdict {
    if let Some(snapshot) = &facts.worker_snapshot {
        let frozen = frozen_for_deletion(snapshot, facts.ignore_user_config, &facts.defaults);
        let live = if py_truthy(&facts.live_raw) {
            facts.live_raw.clone()
        } else {
            Value::Object(Map::new())
        };
        SaveVerdict {
            path: SavePath::WorkerThreeWay,
            payload: three_way_with_frozen(&live, &facts.config, &facts.base, &frozen),
            frozen: Some(frozen),
        }
    } else if facts.merge_existing && py_truthy(&facts.live_raw) {
        SaveVerdict {
            path: SavePath::MergePartial,
            payload: merge_partial_save(&facts.live_raw, &facts.config),
            frozen: None,
        }
    } else {
        SaveVerdict {
            path: SavePath::AsIs,
            payload: facts.config.clone(),
            frozen: None,
        }
    }
}
