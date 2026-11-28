//! Pure decision core for **config writes + migrations** the Rust gateway must preserve.
//!
//! This is a decision core, *not* a config reader/writer and *not* a duplicate of the
//! `hermes_contracts::config_keys::CONFIG_KEYS` registry (that contract is read, never copied here).
//! Every verdict below is a verbatim mirror of a real Python fact-derivation over *injected* facts:
//!
//! * [`write_mode_decision`] — `hermes_cli/config.py::_omitted_config_paths` + `_write_config_state`:
//!   the recursive "would delete keys by omission" check that selects `atomic_config_write`
//!   (additive, fail-closed) over `atomic_config_replace` (full replace), and the first-12 `shown`
//!   truncation. The comment-preserving primitive is `utils.atomic_roundtrip_yaml_save`.
//! * [`read_guard_decision`] — `config.py::require_readable_config_before_write` +
//!   `config_read_errors.py::_refuse_failed_read` / `_refuse_overwrite`: the fail-closed guard that
//!   runs before every write (unreadable / unparseable / non-mapping file, a failed fallback, or a
//!   `ConfigBackendUnavailable` `SystemExit` — the latter sliced through by `except Exception`).
//!   `read_raw_config` / `load_config` only buy the caller a document; a `FailedConfigRead` marks it
//!   unusable for a write.
//! * [`dotted_path_decision`] — `config.py::_split_key_path` / `_greedy_literal_match` /
//!   `_phantom_sibling` / `_set_nested` (the `hermes config set` path, with phantom-sibling,
//!   list-index and scalar refusals) and `utils.atomic_roundtrip_yaml_update` (the keyed
//!   `Changes.set`/`unset` path: greedy literal navigation, no phantom check, `None` removes, no-op
//!   under a missing/scalar parent).
//! * [`env_route_decision`] — `config_env_routing.py::is_env_setting_key` and
//!   `config.py::_is_env_config_key` / `_is_secret_config_key` / `_is_secret_config_key` shape rules:
//!   secret names and bare `UPPER_SNAKE` (registered or not) go to `.env`, everything else to
//!   `config.yaml`, and a redacted display mask is refused as a credential write-back (#42727).
//! * [`migration_decision`] — `config_migrations.py::run_migrations` + `config.py::migrate_config`:
//!   the version-gated, strictly-ascending ladder, the support floor and newer-stamp gates, the
//!   legacy-key / stamp-independent step sets, stop-at-first-failure and the stamp computation.
//! * [`profile_scope_decision`] — `config_backend.py::_route` / `get_config_backend`: a path named
//!   `config.yaml` is the selected backend's per-profile user layer (home = its parent); any other
//!   name is an explicit file served by the file backend. An unavailable selected backend fails
//!   closed with `ConfigBackendUnavailable` (a `SystemExit`) instead of serving file defaults.
//!
//! Nothing here opens a file, mints randomness, reads a clock/env var/config, binds a profile
//! scope, or writes to `~/.hermes`. All values (documents, read state, mask classification, failing
//! steps, backend availability) arrive as injected facts. **No verdict echoes a secret value** —
//! only key names, path names, booleans, counts and reason codes.
//!
//! Fixtures: `migration/fixtures/gateway_config_writes.json` (generator
//! `migration/gen_gateway_config_writes_fixtures.py`, freshness guard
//! `migration/test_gateway_config_writes_parity.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `config.py::OMISSION_SHOW_LIMIT` — only the first twelve omitted paths are shown.
pub const OMISSION_SHOW_LIMIT: usize = 12;
/// `config_migrations.py::SUPPORT_FLOOR_VERSION`.
pub const SUPPORT_FLOOR_VERSION: i64 = 12;
/// `config_defaults.py::DEFAULT_CONFIG["_config_version"]`.
pub const LATEST_CONFIG_VERSION: i64 = 53;
/// `config_backend.py::CONFIG_FILENAME`.
pub const CONFIG_FILENAME: &str = "config.yaml";
/// `config_backend.py::BACKEND_ENV`.
pub const BACKEND_ENV: &str = "HERMES_CONFIG_BACKEND";
/// `config_env_routing.py::_ENV_SHAPE_RE.pattern`.
pub const ENV_SHAPE_RE: &str = "^[A-Z][A-Z0-9_]*$";
/// `config.py::_backend_for` — the only backend kinds this build provides.
pub const KNOWN_BACKENDS: [&str; 2] = ["file", "remote"];
/// `config.py::_KEY_RE` (a backend kind is one package name, never a dotted/relative path).
pub const BACKEND_KIND_RE: &str = "[a-z][a-z0-9_]{0,63}";

/// `config.py::_SECRET_CONFIG_KEYS` (exact last-segment names).
pub const SECRET_CONFIG_KEYS: [&str; 15] = [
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
/// `config.py::_SECRET_CONFIG_KEY_SUFFIXES`.
pub const SECRET_CONFIG_KEY_SUFFIXES: [&str; 6] = [
    "_api_key",
    "_token",
    "_secret",
    "_password",
    "_key",
    "_access_key",
];
/// `config.py::_NON_SECRET_KEY_SUFFIXES` (the `.env`-routed shape exceptions).
pub const NON_SECRET_KEY_SUFFIXES: [&str; 6] =
    ["_url", "_host", "_user", "_id", "_domain", "_scheme"];
/// `config.py::_is_env_config_key`'s `endswith` tuple.
pub const ENV_CONFIG_KEY_SUFFIXES: [&str; 3] = ["_API_KEY", "_TOKEN", "_SECRET"];
/// `config.py::_is_env_config_key`'s `startswith` prefix.
pub const ENV_CONFIG_KEY_PREFIX: &str = "TERMINAL_SSH";
/// `config.py::_ENV_CONFIG_KEYS`.
pub const ENV_CONFIG_KEYS: [&str; 30] = [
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

/// `config_migrations.py::MIGRATIONS` target versions, strictly ascending (one step per version).
pub const MIGRATION_STEPS: [i64; 32] = [
    12, 13, 14, 16, 17, 21, 23, 25, 29, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45,
    46, 47, 48, 49, 50, 51, 52, 53,
];
/// `config_migrations.py::LEGACY_KEY_STEPS`.
pub const LEGACY_KEY_STEPS: [i64; 14] = [12, 14, 16, 17, 29, 33, 38, 39, 42, 43, 46, 50, 51, 52];
/// `config_migrations.py::STAMP_INDEPENDENT_STEPS`.
pub const STAMP_INDEPENDENT_STEPS: [i64; 2] = [46, 50];

// --------------------------------------------------------------------------- #
// Typed injected facts (one bundle; no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigWriteFacts {
    // add-vs-replace + fail-closed deletion guard
    #[serde(default)]
    pub wm_existing: Value,
    #[serde(default)]
    pub wm_proposed: Value,
    #[serde(default)]
    pub wm_allow_omissions: bool,
    #[serde(default)]
    pub wm_creating: bool,

    // pre-write fail-closed read guard
    /// One of `missing`, `empty`, `mapping`, `unreadable_stat`, `unreadable_read`, `parse_error`,
    /// `non_mapping`, `failed_read`.
    #[serde(default)]
    pub gr_state: String,
    /// The non-mapping root's Python type name (`list`, `str`, ...) for `non_mapping`.
    #[serde(default)]
    pub gr_root_type: String,
    /// A bypass worker's frozen snapshot exists (the guard reads the snapshot, not the file).
    #[serde(default)]
    pub gr_worker_snapshot: bool,
    /// For `failed_read`: `oserror`, `system_exit` (`ConfigBackendUnavailable`) or `parse`.
    #[serde(default)]
    pub gr_failed_kind: String,
    #[serde(default)]
    pub gr_permission_error: bool,

    // dotted-path set/unset validation
    #[serde(default)]
    pub dp_doc: Value,
    #[serde(default)]
    pub dp_path: String,
    /// `true` = set, `false` = unset/remove.
    #[serde(default)]
    pub dp_set: bool,
    /// `cli` = `_set_nested` / `_unset_nested`; `keyed` = `atomic_roundtrip_yaml_update`.
    #[serde(default)]
    pub dp_via: String,
    #[serde(default)]
    pub dp_value: Value,

    // env-vs-yaml routing (never a value — only classifications)
    #[serde(default)]
    pub er_key: String,
    #[serde(default)]
    pub er_registered: bool,
    /// `OPTIONAL_ENV_VARS[key.upper()]["password"] is True`.
    #[serde(default)]
    pub er_meta_password: bool,
    /// `_is_password_name(key)`.
    #[serde(default)]
    pub er_password_name: bool,
    /// `is_redacted_credential_value(value)` (shapes on).
    #[serde(default)]
    pub er_value_is_mask: bool,
    /// `is_redacted_credential_value(value, shapes=False)` — marker words only.
    #[serde(default)]
    pub er_value_is_marker: bool,
    /// A password-shape value equals a mask Hermes showed for a stored secret.
    #[serde(default)]
    pub er_mask_matches_stored: bool,

    // version-gated migration chain
    #[serde(default)]
    pub mg_current_ver: i64,
    #[serde(default)]
    pub mg_latest_ver: i64,
    #[serde(default)]
    pub mg_explicit_version: bool,
    /// Target versions whose step raises when run (injected).
    #[serde(default)]
    pub mg_failing_steps: Vec<i64>,
    #[serde(default)]
    pub mg_stop_at_failure: bool,

    // profile scope of the write target
    #[serde(default)]
    pub ps_path: String,
    #[serde(default)]
    pub ps_backend_kind: String,
    #[serde(default)]
    pub ps_backend_available: bool,
}

impl ConfigWriteFacts {
    /// Tolerate missing / differently-typed fields exactly like the Python defaults do.
    pub fn from_value(raw: &Value) -> Self {
        serde_json::from_value(raw.clone()).unwrap_or_default()
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WriteModeVerdict {
    pub mode: String,
    pub primitive: String,
    pub refused: bool,
    pub refusal: String,
    pub omitted_paths: Vec<String>,
    pub shown: String,
    pub extra_content_appended: bool,
    pub proceed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReadGuardVerdict {
    pub proceed: bool,
    pub source: String,
    pub refusal: String,
    pub fix_hint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DottedPathVerdict {
    pub valid: bool,
    pub refusal: String,
    pub segments: Vec<String>,
    pub leaf_key: String,
    pub greedy_hops: i64,
    pub created_mappings: Vec<String>,
    pub changed: bool,
    pub removed: bool,
    pub shadowed: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvRouteVerdict {
    pub destination: String,
    pub reason: String,
    pub refusal: String,
    pub env_name: String,
    pub credential_name: bool,
    pub drop_yaml_copy: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MigrationVerdict {
    pub floor_refused: bool,
    pub newer_stamp: bool,
    pub warnings: Vec<String>,
    pub steps_run: Vec<i64>,
    pub failed_step: Option<i64>,
    pub stamp_to: Option<i64>,
    pub persist_stamp: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileScopeVerdict {
    pub is_user_layer: bool,
    pub backend_used: String,
    pub home: String,
    pub destination_kind: String,
    pub profile_scoped: bool,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigWriteVerdict {
    WriteMode(WriteModeVerdict),
    ReadGuard(ReadGuardVerdict),
    DottedPath(DottedPathVerdict),
    EnvRoute(EnvRouteVerdict),
    Migration(MigrationVerdict),
    ProfileScope(ProfileScopeVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions: add-vs-replace + fail-closed deletion guard
// --------------------------------------------------------------------------- #

/// `config.py::_omitted_config_paths` — mapping paths *proposed* would delete from *existing*,
/// depth-first in *existing*'s insertion order (the round-trip writer recurses through mappings, so
/// a partial `plugins: {...}` payload cannot erase siblings). A non-empty mapping replaced by a
/// scalar/list is itself reported at the mapping path.
pub fn omitted_paths(existing: &Value, proposed: &Value) -> Vec<String> {
    let mut out = Vec::new();
    omitted_rec(existing, proposed, &mut Vec::new(), &mut out);
    out
}

fn omitted_rec(
    existing: &Value,
    proposed: &Value,
    prefix: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    let Some(old_map) = existing.as_object() else {
        return;
    };
    for (key, old_value) in old_map {
        prefix.push(key.clone());
        match proposed.get(key) {
            None => out.push(prefix.join(".")),
            Some(new_value) => {
                if old_value.is_object() {
                    if new_value.is_object() {
                        omitted_rec(old_value, new_value, prefix, out);
                    } else if !old_value.as_object().is_some_and(|m| m.is_empty()) {
                        out.push(prefix.join("."));
                    }
                }
            }
        }
        prefix.pop();
    }
}

fn shown_omissions(omitted: &[String]) -> String {
    let mut shown = omitted
        .iter()
        .take(OMISSION_SHOW_LIMIT)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if omitted.len() > OMISSION_SHOW_LIMIT {
        shown.push_str(&format!(", +{} more", omitted.len() - OMISSION_SHOW_LIMIT));
    }
    shown
}

/// `_write_config_state`: additive (`atomic_config_write`) refuses any omission; full replace
/// (`atomic_config_replace`) deliberately deletes them. Both use the comment-preserving save.
pub fn write_mode_decision(facts: &ConfigWriteFacts) -> WriteModeVerdict {
    let omitted = omitted_paths(&facts.wm_existing, &facts.wm_proposed);
    let refused = !facts.wm_allow_omissions && !omitted.is_empty();
    WriteModeVerdict {
        mode: if facts.wm_allow_omissions {
            "replace"
        } else {
            "additive"
        }
        .to_owned(),
        primitive: "atomic_roundtrip_yaml_save".to_owned(),
        refused,
        refusal: if refused { "omitted_paths" } else { "" }.to_owned(),
        shown: shown_omissions(&omitted),
        omitted_paths: omitted,
        extra_content_appended: facts.wm_creating,
        proceed: !refused,
    }
}

// --------------------------------------------------------------------------- #
// Pure decision: fail-closed pre-write read guard
// --------------------------------------------------------------------------- #

/// `require_readable_config_before_write` + `_refuse_failed_read`. A missing/empty file reads as
/// `{}`; an unreadable, unparseable or non-mapping file refuses the write; a `FailedConfigRead`
/// fallback refuses with its underlying error; `ConfigBackendUnavailable` (a `SystemExit`) refuses
/// with no fix hint (an `except Exception` caller would otherwise serve defaults).
pub fn read_guard_decision(facts: &ConfigWriteFacts) -> ReadGuardVerdict {
    let out = |proceed: bool, source: &str, refusal: &str, fix_hint: &str| ReadGuardVerdict {
        proceed,
        source: source.to_owned(),
        refusal: refusal.to_owned(),
        fix_hint: fix_hint.to_owned(),
    };
    if facts.gr_worker_snapshot {
        return out(true, "snapshot", "", "");
    }
    match facts.gr_state.as_str() {
        "missing" => out(true, "missing", "", ""),
        "empty" => out(true, "empty", "", ""),
        "mapping" => out(true, "mapping", "", ""),
        "unreadable_stat" => out(false, "unreadable_stat", "cannot be accessed", "perms"),
        "unreadable_read" => out(false, "unreadable_read", "cannot be read", "perms"),
        "parse_error" => out(false, "parse_error", "has a formatting error", "yaml"),
        "non_mapping" => out(
            false,
            "non_mapping",
            &format!(
                "must start with settings names, but its top level is a {}",
                facts.gr_root_type
            ),
            "yaml",
        ),
        "failed_read" => match facts.gr_failed_kind.as_str() {
            "oserror" => out(
                false,
                "failed_read",
                "could not be read",
                if facts.gr_permission_error {
                    "perms"
                } else {
                    "retry"
                },
            ),
            "system_exit" => out(false, "failed_read", "backend_unavailable", ""),
            _ => out(false, "failed_read", "has a formatting error", "yaml"),
        },
        _ => out(false, facts.gr_state.as_str(), "unknown_config_state", ""),
    }
}

// --------------------------------------------------------------------------- #
// Pure decision: dotted-path set/unset validation
// --------------------------------------------------------------------------- #

/// `config.py::_split_key_path`: split on dots, `\.` is a literal dot inside one segment.
fn split_key_path(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '.' {
            current.push('.');
            i += 2;
            continue;
        }
        if chars[i] == '.' {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(chars[i]);
        }
        i += 1;
    }
    parts.push(current);
    parts
}

/// `config.py::_greedy_literal_match`: longest existing literal dotted key wins over blind split.
fn greedy_literal_match(container: &Value, parts: &[String]) -> Option<(String, usize)> {
    let map = container.as_object()?;
    if parts.is_empty() {
        return None;
    }
    for n in (1..=parts.len()).rev() {
        let candidate = parts[..n].join(".");
        if map.contains_key(&candidate) {
            return Some((candidate, n));
        }
    }
    None
}

/// `config.py::_phantom_sibling`: a literal dotted key a new intermediate mapping would shadow.
fn phantom_sibling(container: &Value, part: &str) -> Option<String> {
    let map = container.as_object()?;
    let prefix = format!("{part}.");
    map.keys().find(|k| k.starts_with(&prefix)).cloned()
}

#[derive(Default)]
struct DottedSim {
    leaf_key: String,
    greedy_hops: i64,
    created_mappings: Vec<String>,
    changed: bool,
    removed: bool,
    shadowed: String,
}

/// Simulate `_set_nested` on a mutable document (CLI set path). Refusals are the Python exceptions.
fn cli_set_sim(
    current: &mut Value,
    parts: &[String],
    i: usize,
    value: &Value,
    sim: &mut DottedSim,
) -> Result<(), String> {
    if i >= parts.len() {
        return Ok(());
    }
    let remaining = &parts[i..];
    let at_leaf = remaining.len() == 1;
    if current.is_array() {
        let part = &remaining[0];
        let idx: usize = part
            .parse()
            .map_err(|_| "non_numeric_list_index".to_owned())?;
        let arr = current.as_array_mut().expect("checked array");
        if idx >= arr.len() {
            return Err("list_index_out_of_range".to_owned());
        }
        if at_leaf {
            arr[idx] = value.clone();
            sim.leaf_key = part.clone();
            sim.changed = true;
            return Ok(());
        }
        cli_set_sim(&mut arr[idx], parts, i + 1, value, sim)
    } else if current.is_object() {
        if let Some((key, consumed)) = greedy_literal_match(current, remaining) {
            if consumed > 1 {
                sim.greedy_hops += 1;
            }
            if i + consumed == parts.len() {
                sim.leaf_key = key.clone();
                sim.changed = true;
                current
                    .as_object_mut()
                    .expect("checked object")
                    .insert(key, value.clone());
                return Ok(());
            }
            let child = current
                .as_object_mut()
                .expect("checked object")
                .get_mut(&key)
                .expect("greedy match found the key");
            if !child.is_object() && !child.is_array() {
                *child = Value::Object(Default::default());
                sim.created_mappings.push(key);
            }
            cli_set_sim(child, parts, i + consumed, value, sim)
        } else {
            let part = &remaining[0];
            if at_leaf {
                sim.leaf_key = part.clone();
                sim.changed = true;
                current
                    .as_object_mut()
                    .expect("checked object")
                    .insert(part.clone(), value.clone());
                return Ok(());
            }
            if let Some(shadowed) = phantom_sibling(current, part) {
                sim.shadowed = shadowed;
                return Err("phantom_sibling".to_owned());
            }
            let map = current.as_object_mut().expect("checked object");
            if !map.contains_key(part) {
                map.insert(part.clone(), Value::Object(Default::default()));
                sim.created_mappings.push(part.clone());
            }
            let child = map.get_mut(part).expect("present or just inserted");
            cli_set_sim(child, parts, i + 1, value, sim)
        }
    } else {
        Err("navigate_into_scalar".to_owned())
    }
}

/// Simulate `_unset_nested` / `_locate_nested` (CLI unset path): greedy literal navigation, no
/// creation, a missing/scalar/out-of-range hop is a plain `False` (no exception).
fn cli_unset_sim(current: &Value, parts: &[String], i: usize, sim: &mut DottedSim) {
    if i >= parts.len() {
        return;
    }
    let remaining = &parts[i..];
    if current.is_array() {
        let Ok(idx) = remaining[0].parse::<usize>() else {
            return;
        };
        let arr = current.as_array().expect("checked array");
        if idx >= arr.len() {
            return;
        }
        if i + 1 == parts.len() {
            sim.leaf_key = remaining[0].clone();
            sim.removed = true; // the leaf exists (we just checked the index)
            sim.changed = true;
        } else {
            cli_unset_sim(&arr[idx], parts, i + 1, sim);
        }
    } else if let Some(map) = current.as_object() {
        if let Some((key, consumed)) = greedy_literal_match(current, remaining) {
            if consumed > 1 {
                sim.greedy_hops += 1;
            }
            if i + consumed == parts.len() {
                sim.leaf_key = key;
                sim.removed = map.contains_key(&sim.leaf_key);
                sim.changed = sim.removed;
            } else if let Some(child) = map.get(&key) {
                cli_unset_sim(child, parts, i + consumed, sim);
            }
        }
    }
}

/// Simulate `utils.atomic_roundtrip_yaml_update` (keyed `Changes.set`/`unset`). Every hop is a
/// comment-preserving mapping; no phantom-sibling check; `None` removes and is a no-op under a
/// missing/scalar parent; a list at a hop is replaced by a fresh mapping on set.
fn keyed_sim(
    current: &mut Value,
    parts: &[String],
    i: usize,
    set: bool,
    value: &Value,
    sim: &mut DottedSim,
) {
    if i >= parts.len() {
        return;
    }
    let remaining = &parts[i..];
    let (seg, consumed) =
        greedy_literal_match(current, remaining).unwrap_or_else(|| (remaining[0].clone(), 1));
    if consumed > 1 {
        sim.greedy_hops += 1;
    }
    if i + consumed == parts.len() {
        sim.leaf_key = seg.clone();
        if let Some(map) = current.as_object_mut() {
            if set {
                sim.changed = true;
                map.insert(seg, value.clone());
            } else {
                sim.removed = map.remove(&seg).is_some();
                sim.changed = sim.removed;
            }
        }
        return;
    }
    let is_map = current.as_object().is_some_and(|m| m.contains_key(&seg))
        && current.get(&seg).is_some_and(Value::is_object);
    if !is_map {
        if !set {
            return; // value is None under a missing/scalar parent: nothing to remove
        }
        if let Some(map) = current.as_object_mut() {
            map.insert(seg.clone(), Value::Object(Default::default()));
            sim.created_mappings.push(seg.clone());
        }
    }
    if let Some(child) = current.as_object_mut().and_then(|m| m.get_mut(&seg)) {
        keyed_sim(child, parts, i + consumed, set, value, sim);
    }
}

/// The dotted-path validation verdict. `via="cli"` mirrors `_set_nested`/`_unset_nested`;
/// `via="keyed"` mirrors `atomic_roundtrip_yaml_update` (the keyed writer seam).
pub fn dotted_path_decision(facts: &ConfigWriteFacts) -> DottedPathVerdict {
    let segments = split_key_path(&facts.dp_path);
    let mut doc = facts.dp_doc.clone();
    if !doc.is_object() {
        doc = Value::Object(Default::default());
    }
    let mut sim = DottedSim::default();
    let refusal = if facts.dp_via == "cli" {
        if facts.dp_set {
            cli_set_sim(&mut doc, &segments, 0, &facts.dp_value, &mut sim).err()
        } else {
            cli_unset_sim(&doc, &segments, 0, &mut sim);
            None
        }
    } else {
        keyed_sim(
            &mut doc,
            &segments,
            0,
            facts.dp_set,
            &facts.dp_value,
            &mut sim,
        );
        None
    };
    DottedPathVerdict {
        valid: refusal.is_none(),
        refusal: refusal.unwrap_or_default(),
        segments,
        leaf_key: sim.leaf_key,
        greedy_hops: sim.greedy_hops,
        created_mappings: sim.created_mappings,
        changed: sim.changed,
        removed: sim.removed,
        shadowed: sim.shadowed,
    }
}

// --------------------------------------------------------------------------- #
// Pure decision: env-vs-yaml routing
// --------------------------------------------------------------------------- #

/// `config.py::_is_env_config_key` (credential-shaped bare names routed via the lifecycle).
pub fn is_env_config_key(key: &str) -> bool {
    if key.contains('.') {
        return false;
    }
    let upper = key.to_uppercase();
    ENV_CONFIG_KEYS.contains(&upper.as_str())
        || ENV_CONFIG_KEY_SUFFIXES.iter().any(|s| upper.ends_with(s))
        || upper.starts_with(ENV_CONFIG_KEY_PREFIX)
}

/// `config.py::_is_secret_config_key` (leaf-name based, with non-secret env exceptions).
pub fn is_secret_config_key(key: &str) -> bool {
    let leaf = key
        .rsplit('.')
        .next()
        .unwrap_or(key)
        .to_lowercase()
        .replace('-', "_");
    if is_env_config_key(key) {
        !NON_SECRET_KEY_SUFFIXES.iter().any(|s| leaf.ends_with(s))
    } else {
        SECRET_CONFIG_KEYS.contains(&leaf.as_str())
            || SECRET_CONFIG_KEY_SUFFIXES.iter().any(|s| leaf.ends_with(s))
    }
}

/// `config_env_routing.py::_ENV_SHAPE_RE`: case-sensitive bare `UPPER_SNAKE`.
pub fn is_upper_snake(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// `config_env_routing.py::is_env_setting_key` + the credential-shape rule + the redaction guard.
/// Never echoes a value — only the uppercased env name and a refusal reason code.
pub fn env_route_decision(facts: &ConfigWriteFacts) -> EnvRouteVerdict {
    let key = &facts.er_key;
    let upper = key.to_uppercase();
    let env_config_key = is_env_config_key(key);
    let credential = is_secret_config_key(key) || facts.er_meta_password;
    let env_setting = !key.contains('.') && (is_upper_snake(key) || facts.er_registered);
    let to_env = credential || env_config_key || env_setting;

    let reason = if credential {
        "secret_name"
    } else if env_config_key {
        "env_config_key"
    } else if is_upper_snake(key) {
        "upper_snake_shape"
    } else if facts.er_registered {
        "registered_name"
    } else {
        "yaml_key"
    };

    // `config_credential_values._is_mask_write_back` + `refuse_redacted_config_sets`: a provider
    // credential refuses any redaction-mask shape; a password refuses only marker words or a mask
    // Hermes actually showed for the stored secret (so a real `Hello...2026` password survives).
    let may_be_mask = facts.er_value_is_mask
        || (facts.er_password_name && facts.er_mask_matches_stored)
        || facts.er_value_is_marker;
    let mask_write_back = if !facts.er_password_name {
        facts.er_value_is_mask
    } else if facts.er_value_is_marker {
        true
    } else {
        facts.er_mask_matches_stored
    };
    let refused = to_env && credential && may_be_mask && mask_write_back;

    EnvRouteVerdict {
        destination: if to_env { "dotenv" } else { "yaml" }.to_owned(),
        reason: reason.to_owned(),
        refusal: if refused { "redacted_mask" } else { "" }.to_owned(),
        env_name: if to_env { upper } else { String::new() },
        credential_name: credential,
        drop_yaml_copy: to_env,
    }
}

// --------------------------------------------------------------------------- #
// Pure decision: version-gated migration chain
// --------------------------------------------------------------------------- #

/// `config_migrations.run_migrations` + `config.migrate_config`: floor/newer gates, the
/// strictly-ascending ladder gated on the *initial* version, legacy-key / stamp-independent steps,
/// stop-at-first-failure and the stamp the caller persists.
pub fn migration_decision(facts: &ConfigWriteFacts) -> MigrationVerdict {
    let current = facts.mg_current_ver;
    let latest = facts.mg_latest_ver;
    let floor_refused =
        facts.mg_explicit_version && current < SUPPORT_FLOOR_VERSION && current < latest;
    let newer_stamp = facts.mg_explicit_version && current > latest;
    let mut warnings = Vec::new();
    if newer_stamp {
        warnings.push("newer_stamp".to_owned());
    } else if floor_refused {
        warnings.push("support_floor".to_owned());
    }

    let mut steps_run = Vec::new();
    let mut failed_step: Option<i64> = None;
    if !floor_refused && !newer_stamp {
        let unversioned = !facts.mg_explicit_version;
        for target in MIGRATION_STEPS {
            let due = current < target || STAMP_INDEPENDENT_STEPS.contains(&target);
            if !due || (unversioned && !LEGACY_KEY_STEPS.contains(&target)) {
                continue;
            }
            steps_run.push(target);
            if facts.mg_failing_steps.contains(&target) {
                if failed_step.is_none() {
                    failed_step = Some(target);
                }
                if facts.mg_stop_at_failure {
                    break;
                }
            }
        }
    }

    let stamp_to = match failed_step {
        None => Some(latest),
        Some(failed) => {
            if facts.mg_explicit_version {
                Some(current.max(failed - 1))
            } else {
                None // an unversioned file that failed stays unversioned
            }
        }
    };
    let persist_stamp =
        stamp_to.is_some_and(|stamp| current < stamp) && !floor_refused && !newer_stamp;

    MigrationVerdict {
        floor_refused,
        newer_stamp,
        warnings,
        steps_run,
        failed_step,
        stamp_to,
        persist_stamp,
    }
}

// --------------------------------------------------------------------------- #
// Pure decision: profile scope of the write target
// --------------------------------------------------------------------------- #

/// `config_backend._route` + `get_config_backend`: `config.yaml` is the selected backend's
/// per-profile user layer (home = its parent); any other filename is an explicit file served by the
/// file backend on that exact path. A selected backend this build lacks is a fail-closed
/// `ConfigBackendUnavailable` (`SystemExit`), not a silent file-backend fallback.
pub fn profile_scope_decision(facts: &ConfigWriteFacts) -> ProfileScopeVerdict {
    let path = std::path::Path::new(&facts.ps_path);
    let is_user_layer = path.file_name().and_then(|n| n.to_str()) == Some(CONFIG_FILENAME);
    let home = path
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or_default()
        .to_owned();
    let unavailable = is_user_layer && !facts.ps_backend_available;
    // An explicit file is served by `_ExplicitFile` (a `FileBackend`), whatever is selected.
    let backend_used = if is_user_layer {
        facts.ps_backend_kind.clone()
    } else {
        "file".to_owned()
    };
    ProfileScopeVerdict {
        is_user_layer,
        backend_used,
        home,
        destination_kind: if !is_user_layer || facts.ps_backend_kind == "file" {
            "file_path"
        } else {
            "backend_name"
        }
        .to_owned(),
        profile_scoped: is_user_layer && !unavailable,
        refusal: if unavailable {
            "backend_unavailable"
        } else {
            ""
        }
        .to_owned(),
    }
}

// --------------------------------------------------------------------------- #
// One kind -> one verdict
// --------------------------------------------------------------------------- #

/// One kind → one verdict. `None` for an unknown kind (the caller rejects it).
pub fn decide(facts: &ConfigWriteFacts, kind: &str) -> Option<ConfigWriteVerdict> {
    match kind {
        "write_mode" => Some(ConfigWriteVerdict::WriteMode(write_mode_decision(facts))),
        "read_guard" => Some(ConfigWriteVerdict::ReadGuard(read_guard_decision(facts))),
        "dotted_path" => Some(ConfigWriteVerdict::DottedPath(dotted_path_decision(facts))),
        "env_route" => Some(ConfigWriteVerdict::EnvRoute(env_route_decision(facts))),
        "migration" => Some(ConfigWriteVerdict::Migration(migration_decision(facts))),
        "profile_scope" => Some(ConfigWriteVerdict::ProfileScope(profile_scope_decision(
            facts,
        ))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn additive_write_refuses_a_nested_omission() {
        let facts = ConfigWriteFacts::from_value(&json!({
            "wm_existing": {"plugins": {"a": 1, "b": 2}, "model": "x"},
            "wm_proposed": {"plugins": {"a": 1}, "model": "y"},
        }));
        let verdict = write_mode_decision(&facts);
        assert!(verdict.refused);
        assert_eq!(verdict.omitted_paths, vec!["plugins.b"]);
        assert_eq!(verdict.mode, "additive");
    }

    #[test]
    fn replace_accepts_the_same_omission() {
        let facts = ConfigWriteFacts::from_value(&json!({
            "wm_existing": {"plugins": {"a": 1, "b": 2}},
            "wm_proposed": {"plugins": {"a": 1}},
            "wm_allow_omissions": true,
        }));
        let verdict = write_mode_decision(&facts);
        assert!(!verdict.refused);
        assert_eq!(verdict.mode, "replace");
    }

    #[test]
    fn unreadable_file_fails_closed() {
        let facts = ConfigWriteFacts::from_value(&json!({"gr_state": "unreadable_stat"}));
        assert_eq!(read_guard_decision(&facts).refusal, "cannot be accessed");
        let unavailable = ConfigWriteFacts::from_value(&json!({
            "gr_state": "failed_read", "gr_failed_kind": "system_exit"
        }));
        assert_eq!(
            read_guard_decision(&unavailable).refusal,
            "backend_unavailable"
        );
    }

    #[test]
    fn phantom_sibling_refuses_a_cli_set() {
        let facts = ConfigWriteFacts::from_value(&json!({
            "dp_doc": {"models": {"grok-4.6": {"x": 1}}},
            "dp_path": "models.grok-4.new",
            "dp_set": true,
            "dp_via": "cli",
            "dp_value": 1,
        }));
        let verdict = dotted_path_decision(&facts);
        assert!(!verdict.valid);
        assert_eq!(verdict.refusal, "phantom_sibling");
    }

    #[test]
    fn keyed_writer_has_no_phantom_check() {
        let facts = ConfigWriteFacts::from_value(&json!({
            "dp_doc": {"models": {"grok-4.6": {"x": 1}}},
            "dp_path": "models.grok-4.new",
            "dp_set": true,
            "dp_via": "keyed",
            "dp_value": 1,
        }));
        assert!(dotted_path_decision(&facts).valid);
    }

    #[test]
    fn secret_and_upper_snake_route_to_dotenv() {
        let secret = ConfigWriteFacts::from_value(&json!({"er_key": "OPENAI_API_KEY"}));
        assert_eq!(env_route_decision(&secret).destination, "dotenv");
        let setting = ConfigWriteFacts::from_value(&json!({"er_key": "HERMES_TIMEZONE"}));
        assert_eq!(env_route_decision(&setting).reason, "upper_snake_shape");
        let yaml = ConfigWriteFacts::from_value(&json!({"er_key": "display.skin"}));
        assert_eq!(env_route_decision(&yaml).destination, "yaml");
    }

    #[test]
    fn below_floor_config_is_left_untouched() {
        let facts = ConfigWriteFacts::from_value(&json!({
            "mg_current_ver": 5, "mg_latest_ver": 53, "mg_explicit_version": true
        }));
        let verdict = migration_decision(&facts);
        assert!(verdict.floor_refused);
        assert!(verdict.steps_run.is_empty());
        assert!(!verdict.persist_stamp);
    }

    #[test]
    fn migration_stops_at_the_first_failing_step() {
        let facts = ConfigWriteFacts::from_value(&json!({
            "mg_current_ver": 40, "mg_latest_ver": 53, "mg_explicit_version": true,
            "mg_failing_steps": [44], "mg_stop_at_failure": true
        }));
        let verdict = migration_decision(&facts);
        assert_eq!(verdict.failed_step, Some(44));
        assert_eq!(verdict.stamp_to, Some(43));
        assert!(verdict.steps_run.ends_with(&[44]));
    }

    #[test]
    fn non_config_file_is_not_a_profile_user_layer() {
        let facts = ConfigWriteFacts::from_value(&json!({"ps_path": "/tmp/import.yaml"}));
        let verdict = profile_scope_decision(&facts);
        assert!(!verdict.is_user_layer);
        assert_eq!(verdict.backend_used, "file");
        let user = ConfigWriteFacts::from_value(&json!({
            "ps_path": "/home/u/.hermes/profiles/work/config.yaml",
            "ps_backend_kind": "remote", "ps_backend_available": true
        }));
        let user_verdict = profile_scope_decision(&user);
        assert!(user_verdict.profile_scoped);
        assert_eq!(user_verdict.home, "/home/u/.hermes/profiles/work");
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&ConfigWriteFacts::default(), "not_a_kind").is_none());
    }
}
