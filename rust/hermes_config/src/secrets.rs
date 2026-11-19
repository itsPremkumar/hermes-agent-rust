//! Secrets precedence ladder — the Rust port of `env_loader._bootstrap_env`
//! (the pure, read-only definition of "what `load_hermes_dotenv` would
//! publish"), plus the `${VAR}` / `${VAR:-default}` interpolation pass.
//!
//! Ladder (application order, later layers override per their flag):
//! 1. baseline = process environment (shell exports);
//! 2. `<home>/.env` — override=True (beats stale shell exports);
//! 3. `<home>/.op.env` — gap-fill only (override=False), skipped when
//!    `OP_SERVICE_ACCOUNT_TOKEN` is already in the environment;
//! 4. project `.env` (explicit path) — gap-fill when a user .env exists,
//!    override otherwise;
//! 5. managed (administrator) `.env` — override=True, applied LAST, so a
//!    managed literal beats every user layer for its keys.
//!
//! Launch-only keys (`HERMES_HOME`, `HERMES_MANAGED_DIR`) can never be set
//! from a dotenv layer ([`is_launch_only_env_key`]).

use std::collections::BTreeMap;

use crate::env_file::{Assignment, parse_dotenv_assignments};

/// Keys only the launch environment may set (env_loader.py:499-501).
pub fn is_launch_only_env_key(name: &str) -> bool {
    name == "HERMES_HOME" || name == "HERMES_MANAGED_DIR"
}

/// One dotenv layer: raw file text (`None` = absent/unreadable) + override flag.
pub struct Layer {
    pub text: Option<String>,
    pub managed: bool,
    pub project: bool,
}

/// Expand `${VAR}` / `${VAR:-default}` against `lookup`, mirroring
/// `dotenv.variables.parse_variables` (braced references only). A `None`
/// lookup value resolves to `""` exactly like `Variable.resolve` (bare-key
/// shadowing); an absent name uses the default (or `""`).
pub fn expand_env_refs(value: &str, lookup: &BTreeMap<String, Option<String>>) -> String {
    let b = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut cursor = 0usize;
    while cursor < b.len() {
        if b[cursor] == b'$' && b.get(cursor + 1) == Some(&b'{') {
            let mut p = cursor + 2;
            let name_start = p;
            while p < b.len() && b[p] != b'}' && b[p] != b':' {
                p += 1;
            }
            let name = &value[name_start..p];
            let mut default: Option<&str> = None;
            if b.get(p) == Some(&b':') && b.get(p + 1) == Some(&b'-') {
                let d_start = p + 2;
                let mut d = d_start;
                while d < b.len() && b[d] != b'}' {
                    d += 1;
                }
                if b.get(d) == Some(&b'}') {
                    default = Some(&value[d_start..d]);
                    p = d;
                }
            }
            if b.get(p) == Some(&b'}') {
                let resolved = match lookup.get(name) {
                    Some(Some(v)) => v.clone(),
                    // Bare-key shadowing: `Variable.resolve` maps None → "".
                    Some(None) => String::new(),
                    None => default.unwrap_or("").to_string(),
                };
                out.push_str(&resolved);
                cursor = p + 1;
                continue;
            }
        }
        let ch = value[cursor..].chars().next().expect("in-bounds char");
        out.push(ch);
        cursor += ch.len_utf8();
    }
    out
}

/// Port of `_resolve_dotenv_assignments`: expand each assignment against
/// `lookup_env` plus this file's earlier lines. Under `override` the file's
/// earlier lines win (even a bare-key `None` shadows the environment);
/// otherwise the environment wins over the file's own earlier lines.
pub fn resolve_assignments(
    assignments: &[Assignment],
    lookup_env: &BTreeMap<String, String>,
    override_flag: bool,
) -> Vec<(String, Option<String>)> {
    let mut resolved: Vec<(String, Option<String>)> = Vec::new();
    for (name, raw) in assignments {
        let mut value = raw.clone();
        if raw.is_some() {
            // {**lookup_env, **resolved} under override; {**resolved,
            // **lookup_env} otherwise — including None entries.
            let mut lookup: BTreeMap<String, Option<String>> = lookup_env
                .iter()
                .map(|(k, v)| (k.clone(), Some(v.clone())))
                .collect();
            for (k, v) in &resolved {
                if override_flag {
                    lookup.insert(k.clone(), v.clone());
                } else {
                    lookup.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            value = Some(expand_env_refs(raw.as_deref().unwrap_or(""), &lookup));
        }
        if let Some(entry) = resolved.iter_mut().find(|(k, _)| k == name) {
            entry.1 = value;
        } else {
            resolved.push((name.clone(), value));
        }
    }
    resolved
}

/// Port of `_bootstrap_env`: the layered ladder over an explicit baseline
/// (never the process env — profile identity stays explicit).
///
/// `user_env_exists` controls the project layer's override flag exactly like
/// `not user_env.exists()`; `op_token_present` skips the `.op.env` layer when
/// `OP_SERVICE_ACCOUNT_TOKEN` is already in the baseline.
pub fn resolve_env_ladder(
    baseline: &BTreeMap<String, String>,
    home_env: Option<String>,
    op_env: Option<String>,
    project_env: Option<String>,
    user_env_exists: bool,
    managed_env: Option<String>,
) -> BTreeMap<String, String> {
    let mut env = baseline.clone();
    let mut layers: Vec<(String, bool)> = Vec::new();
    if let Some(text) = home_env {
        layers.push((text, true));
    }
    if baseline
        .get("OP_SERVICE_ACCOUNT_TOKEN")
        .map(String::as_str)
        .unwrap_or("")
        .is_empty()
    {
        if let Some(text) = op_env {
            layers.push((text, false));
        }
    }
    if let Some(text) = project_env {
        layers.push((text, !user_env_exists));
    }
    if let Some(text) = managed_env {
        layers.push((text, true)); // managed wins for its keys: applied last
    }
    for (text, override_flag) in layers {
        let assignments = parse_dotenv_assignments(&text);
        let resolved = resolve_assignments(&assignments, &env, override_flag);
        for (name, value) in resolved {
            if let Some(v) = value {
                if override_flag || !env.contains_key(&name) {
                    env.insert(name, v);
                }
            }
        }
    }
    env
}
