// Live single-writer seam for config.yaml + .env.
//
// The pure cores in `gateway_config_writes` decide *whether* a write is allowed; this module is the
// orchestration that fuses those decisions into one fail-closed write. It owns no file I/O: every
// read, YAML write and .env write is an injected, host-owned closure. The only path material this
// module derives is `root.join(...)` from the injected root home and the injected profile id; it
// never reads the process environment, resolves `~/.hermes`, mints randomness or reads a clock.
//
// Single-writer contract:
// - validate the whole patch first (sorted keys) before any write, so an unknown or invalid key can
//   never be silently dropped into a partial success;
// - fail-closed omission via `write_mode_decision` over the current document and the proposed merge;
// - secret-shaped keys route to the injected env setter only, never into the YAML bytes;
// - one atomic YAML write of a comment-preserving merge produced by `hermes_config::yaml_edit`.
//
// No outcome or error variant carries a submitted value: errors carry fixed reason codes and, where
// useful, key *names* only. Closure error strings are deliberately dropped rather than forwarded.
//
// Host ownership (deliberately NOT here): resolving the injected root from the served request scope,
// binding/checking the profile secret scope, reconciling stale config.yaml copies, provider
// credential lifecycle, and the actual atomic file swap. `config.set` RPC wiring is owned by the
// parent session, which adds `pub mod live_config_writer;` to lib.rs.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::gateway_config_writes::{
    ConfigWriteFacts, dotted_path_decision, env_route_decision, is_env_config_key,
    is_secret_config_key, profile_scope_decision, read_guard_decision, write_mode_decision,
};
use crate::session_meta::is_valid_profile_name;

const CONFIG_FILE: &str = "config.yaml";
const PROFILES_DIR: &str = "profiles";
const DEFAULT_PROFILE: &str = "default";
const MAX_KEY_BYTES: usize = 128;
const MAX_VALUE_BYTES: usize = 8192;
const MAP_ENTRY_LIMIT: usize = 256;
const MAX_KEY_SEGMENTS: usize = 16;

// Host-owned seams. Every one is injected; this module never opens a file or touches the env.
// `config_read` returns raw YAML bytes (the host reads through its config backend). `yaml_write`
// receives the fully merged, comment-preserving document and is responsible for the atomic swap.
// `env_set` receives (env name, secret value, bound profile) and owns the .env write policy.
pub type ConfigReadSeam = Box<dyn Fn(&Path) -> Result<String, String> + Send + Sync>;
pub type YamlWriteSeam = Box<dyn Fn(&Path, &[u8]) -> Result<(), String> + Send + Sync>;
pub type EnvSetSeam = Box<dyn Fn(&str, &str, &str) -> Result<(), String> + Send + Sync>;
pub type SecretPredicate = Box<dyn Fn(&str) -> bool + Send + Sync>;

// Derive the config path from only the injected root and profile. A named profile is validated
// first, so `..`, separators and control characters can never redirect the write. `None` is a
// fail-closed refusal, never a fallback to the launch profile's file.
pub fn config_path_for(root: &Path, profile: &str) -> Option<PathBuf> {
    if profile.is_empty() || profile.len() > 64 {
        return None;
    }
    if profile == DEFAULT_PROFILE {
        return Some(root.join(CONFIG_FILE));
    }
    if !is_valid_profile_name(profile) {
        return None;
    }
    Some(root.join(PROFILES_DIR).join(profile).join(CONFIG_FILE))
}

// Derived only from the injected root and profile; no .env path is ever hard-coded to a home.
pub fn secrets_path_for(root: &Path, profile: &str) -> Option<PathBuf> {
    if profile.is_empty() || profile.len() > 64 {
        return None;
    }
    if profile == DEFAULT_PROFILE {
        return Some(root.join(".env"));
    }
    if !is_valid_profile_name(profile) {
        return None;
    }
    Some(root.join(PROFILES_DIR).join(profile).join(".env"))
}

// Validation refusals. No variant carries a submitted value; `Omitted` carries only key names, and
// `UnknownKey` / `InvalidValue` carry only the rejected key name plus a fixed reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyRefusal {
    UnboundProfile,
    ProfileMismatch,
    ProfileScope,
    InvalidPatch,
    EmptyPatch,
    UnknownKey(String),
    InvalidValue(String),
    Path(String),
    Omitted(String),
    ReadGuard(String),
    StaleRead,
    SecretNeedsStringValue,
    YamlMerge,
}

impl ApplyRefusal {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::UnboundProfile => "config write refused: unbound profile",
            Self::ProfileMismatch => "config write refused: profile mismatch",
            Self::ProfileScope => "config write refused: profile scope unavailable",
            Self::InvalidPatch => "config write refused: patch must be a mapping",
            Self::EmptyPatch => "config write refused: empty patch",
            Self::UnknownKey(_) => "config write refused: unknown key",
            Self::InvalidValue(_) => "config write refused: invalid value",
            Self::Path(reason) if reason == "phantom_sibling" => {
                "config write refused: path shadows a literal sibling"
            }
            Self::Path(reason) if reason == "navigate_into_scalar" => {
                "config write refused: path navigates into a scalar"
            }
            Self::Path(_) => "config write refused: invalid key path",
            Self::Omitted(_) => "config write refused: write would delete omitted keys",
            Self::ReadGuard(_) => "config write refused: current config is not usable",
            Self::StaleRead => "config write refused: current config changed since read",
            Self::SecretNeedsStringValue => "config write refused: secret value must be a string",
            Self::YamlMerge => "config write refused: yaml merge failed verification",
        }
    }
}

// Write failures are reported by seam class only. The underlying closure error (which may contain
// a credential) is deliberately dropped, so a failure can be logged verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyFailure {
    Read,
    EnvWrite,
    YamlWrite,
}

impl ApplyFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Read => "config write failed: current config could not be read",
            Self::EnvWrite => "config write failed: secret .env write failed",
            Self::YamlWrite => "config write failed: config.yaml write failed",
        }
    }
}

// Value-free result of one patch. Key names are reported; submitted values never are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied {
        profile: String,
        yaml_keys: Vec<String>,
        env_keys: Vec<String>,
        at_ms: i64,
    },
    NoOp {
        profile: String,
        at_ms: i64,
    },
    Refused(ApplyRefusal),
    Failed(ApplyFailure),
}

impl ApplyOutcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Applied { .. } | Self::NoOp { .. })
    }

    // Safe projection for a JSON-RPC result. Only key names and fixed reason codes are emitted.
    pub fn to_value(&self) -> Value {
        match self {
            Self::Applied {
                profile,
                yaml_keys,
                env_keys,
                at_ms,
            } => json!({
                "ok": true,
                "profile": profile,
                "yaml_keys": yaml_keys,
                "env_keys": env_keys,
                "file": CONFIG_FILE,
                "at_ms": at_ms,
                "secrets": "<redacted>",
            }),
            Self::NoOp { profile, at_ms } => json!({
                "ok": true,
                "profile": profile,
                "yaml_keys": [],
                "env_keys": [],
                "at_ms": at_ms,
            }),
            Self::Refused(refusal) => json!({
                "ok": false,
                "error": refusal.reason(),
            }),
            Self::Failed(failure) => json!({
                "ok": false,
                "error": failure.reason(),
            }),
        }
    }
}

// All facts a patch needs. `current_config` is the host's already-read snapshot; pass
// `Value::Null` to opt out of the stale-read guard and use the injected `config_read` as the single
// authority. `clock_ms` is injected (no clock read in this module) and only stamps the outcome.
pub struct ConfigWriterFacts {
    pub root: PathBuf,
    pub bound_profile: String,
    pub allowed_keys: Vec<String>,
    pub secret_predicate: SecretPredicate,
    pub current_config: Value,
    pub config_read: ConfigReadSeam,
    pub env_set: EnvSetSeam,
    pub yaml_write: YamlWriteSeam,
    pub clock_ms: i64,
}

// Host-owned binding: one injected root home, one injected profile and one injected YAML writer.
// No I/O happens in the constructor; `into_facts` moves the writer into the per-call facts bundle.
pub struct ConfigWriter {
    root: PathBuf,
    profile: String,
    yaml_write: YamlWriteSeam,
}

impl ConfigWriter {
    pub fn new(root: PathBuf, profile: String, yaml_write: YamlWriteSeam) -> Self {
        Self {
            root,
            profile,
            yaml_write,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn config_path(&self) -> Option<PathBuf> {
        config_path_for(&self.root, &self.profile)
    }

    pub fn secrets_path(&self) -> Option<PathBuf> {
        secrets_path_for(&self.root, &self.profile)
    }

    pub fn yaml_writer(&self) -> &YamlWriteSeam {
        &self.yaml_write
    }

    // Move this binding's writer into a complete facts bundle. The remaining seams and policy
    // inputs are supplied by the host; nothing here is derived from the environment.
    #[allow(clippy::too_many_arguments)]
    pub fn into_facts(
        self,
        allowed_keys: Vec<String>,
        secret_predicate: SecretPredicate,
        current_config: Value,
        config_read: ConfigReadSeam,
        env_set: EnvSetSeam,
        clock_ms: i64,
    ) -> ConfigWriterFacts {
        ConfigWriterFacts {
            root: self.root,
            bound_profile: self.profile,
            allowed_keys,
            secret_predicate,
            current_config,
            config_read,
            env_set,
            yaml_write: self.yaml_write,
            clock_ms,
        }
    }

    // Convenience wrapper: refuses a writer bound to a different (or empty) profile before the
    // free function runs. Callers should pass facts produced by `into_facts` for this binding.
    pub fn apply_patch(&self, patch: &Value, facts: &ConfigWriterFacts) -> ApplyOutcome {
        if self.profile.is_empty() || facts.bound_profile.is_empty() {
            return ApplyOutcome::Refused(ApplyRefusal::UnboundProfile);
        }
        if self.profile != facts.bound_profile {
            return ApplyOutcome::Refused(ApplyRefusal::ProfileMismatch);
        }
        apply_patch(patch, facts)
    }
}

// Value policy: null and control-bearing strings are refused (a null is an unset, which this
// single-writer slice does not support); arrays/objects are allowed only when every leaf is safe.
// No value is ever copied into a refusal.
fn value_is_allowed(value: &Value, depth: usize) -> bool {
    if depth > MAX_KEY_SEGMENTS {
        return false;
    }
    match value {
        Value::Null => false,
        Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => text.len() <= MAX_VALUE_BYTES && !text.chars().any(char::is_control),
        Value::Array(items) => {
            items.len() <= MAP_ENTRY_LIMIT && items.iter().all(|v| value_is_allowed(v, depth + 1))
        }
        Value::Object(map) => {
            map.len() <= MAP_ENTRY_LIMIT
                && map.iter().all(|(key, v)| {
                    !key.is_empty()
                        && key.len() <= MAX_KEY_BYTES
                        && !key.chars().any(char::is_control)
                        && value_is_allowed(v, depth + 1)
                })
        }
    }
}

// An allowed key is a registered dotted path, a registered section prefix of it, or a top-level
// section that owns the registered path. An empty registry refuses everything (fail closed).
fn key_is_allowed(key: &str, allowed: &[String]) -> bool {
    if key.is_empty()
        || key.len() > MAX_KEY_BYTES
        || key.contains('\\')
        || key.split('.').count() > MAX_KEY_SEGMENTS
        || key
            .split('.')
            .any(|seg| seg.is_empty() || seg.chars().any(char::is_control))
    {
        return false;
    }
    allowed.iter().any(|entry| {
        entry == key
            || key.starts_with(&format!("{entry}."))
            || entry.starts_with(&format!("{key}."))
    })
}

fn parse_current(text: &str) -> Option<Value> {
    hermes_config::yaml_scan::scan(text)
        .ok()
        .map(|node| node.data.to_json())
}

// Insert one dotted path into a partial document. Refuses (without touching the map) when a hop is
// not a mapping, so a scalar cannot be silently replaced by a fabricated nested object.
fn insert_dotted(root: &mut Map<String, Value>, segments: &[&str], value: Value) -> bool {
    if segments.is_empty() {
        return false;
    }
    let mut cursor = root;
    for segment in &segments[..segments.len() - 1] {
        let entry = cursor
            .entry((*segment).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            return false;
        }
        cursor = match entry.as_object_mut() {
            Some(map) => map,
            None => return false,
        };
    }
    let _ = cursor.insert(segments[segments.len() - 1].to_string(), value);
    true
}

// Build the proposed full document: every existing key survives, new top-level keys are appended
// in the sorted order of `targets` so the rendered bytes are deterministic.
fn merge_sorted(current: &Value, targets: &[(String, Value)]) -> Value {
    let mut out: Map<String, Value> = current.as_object().cloned().unwrap_or_default();
    for (key, value) in targets {
        let segments: Vec<&str> = key.split('.').collect();
        if out.contains_key(key) {
            // A literal dotted key already exists: update it in place (greedy-literal parity).
            let _ = out.insert(key.clone(), value.clone());
        } else if !insert_dotted(&mut out, &segments, value.clone()) {
            // Validation has already refused this path; do not fabricate a document.
            return current.clone();
        }
    }
    Value::Object(out)
}

// One patch, one decision pass, then the write pass. Validation of *all* entries completes before
// either seam is called, so an unknown/invalid key can never leave a partial write behind.
pub fn apply_patch(patch: &Value, facts: &ConfigWriterFacts) -> ApplyOutcome {
    let profile = facts.bound_profile.as_str();
    if profile.is_empty() {
        return ApplyOutcome::Refused(ApplyRefusal::UnboundProfile);
    }
    let path = match config_path_for(&facts.root, profile) {
        Some(path) => path,
        None => return ApplyOutcome::Refused(ApplyRefusal::UnboundProfile),
    };
    let Some(object) = patch.as_object() else {
        return ApplyOutcome::Refused(ApplyRefusal::InvalidPatch);
    };
    if object.is_empty() {
        return ApplyOutcome::Refused(ApplyRefusal::EmptyPatch);
    }

    // Read the current config through the injected closure; the raw text is the base for the
    // comment-preserving merge. The closure error text is dropped, never echoed.
    let text = match (facts.config_read)(&path) {
        Ok(text) => text,
        Err(_) => return ApplyOutcome::Failed(ApplyFailure::Read),
    };
    let current = match parse_current(&text) {
        Some(current) => current,
        None => {
            return ApplyOutcome::Refused(ApplyRefusal::ReadGuard(
                "current config is not valid YAML".to_string(),
            ));
        }
    };
    if !facts.current_config.is_null() && facts.current_config != current {
        return ApplyOutcome::Refused(ApplyRefusal::StaleRead);
    }

    let gr_state = if text.trim().is_empty() {
        "empty"
    } else if current.is_object() {
        "mapping"
    } else {
        "non_mapping"
    };
    let guard_facts = ConfigWriteFacts {
        gr_state: gr_state.to_string(),
        gr_root_type: (if current.is_array() {
            "list"
        } else if current.is_string() {
            "str"
        } else {
            ""
        })
        .to_string(),
        ..Default::default()
    };
    if !read_guard_decision(&guard_facts).proceed {
        return ApplyOutcome::Refused(ApplyRefusal::ReadGuard(
            "current config is not a mapping".to_string(),
        ));
    }

    let scope_facts = ConfigWriteFacts {
        ps_path: path.to_string_lossy().into_owned(),
        ps_backend_kind: "file".to_string(),
        ps_backend_available: true,
        ..Default::default()
    };
    let scope = profile_scope_decision(&scope_facts);
    if !scope.profile_scoped || !scope.refusal.is_empty() {
        return ApplyOutcome::Refused(ApplyRefusal::ProfileScope);
    }

    // Deterministic validation order: serde_json is built with `preserve_order`, so iterate sorted
    // keys rather than trusting the request's insertion order.
    let mut entries: Vec<(String, Value)> =
        object.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut yaml_targets: Vec<(String, Value)> = Vec::new();
    let mut env_targets: Vec<(String, String)> = Vec::new();

    for (key, value) in entries {
        if !key_is_allowed(&key, &facts.allowed_keys) {
            return ApplyOutcome::Refused(ApplyRefusal::UnknownKey(key));
        }
        if !value_is_allowed(&value, 0) {
            return ApplyOutcome::Refused(ApplyRefusal::InvalidValue(key));
        }

        let path_facts = ConfigWriteFacts {
            dp_doc: current.clone(),
            dp_path: key.clone(),
            dp_set: true,
            dp_via: "cli".to_string(),
            dp_value: value.clone(),
            ..Default::default()
        };
        let verdict = dotted_path_decision(&path_facts);
        if !verdict.valid {
            return ApplyOutcome::Refused(ApplyRefusal::Path(verdict.refusal));
        }

        let secret = (facts.secret_predicate)(&key) || is_secret_config_key(&key);
        let route_facts = ConfigWriteFacts {
            er_key: key.clone(),
            er_registered: is_env_config_key(&key),
            er_password_name: secret,
            ..Default::default()
        };
        let route = env_route_decision(&route_facts);

        if secret || route.destination == "dotenv" {
            let Value::String(value_text) = value else {
                return ApplyOutcome::Refused(ApplyRefusal::SecretNeedsStringValue);
            };
            let env_name = if route.env_name.is_empty() {
                key
            } else {
                route.env_name
            };
            env_targets.push((env_name, value_text));
        } else {
            yaml_targets.push((key, value));
        }
    }

    // Fail-closed omission guard: the proposed document must not delete any existing mapping path.
    let proposed = merge_sorted(&current, &yaml_targets);
    let mode_facts = ConfigWriteFacts {
        wm_existing: current.clone(),
        wm_proposed: proposed.clone(),
        wm_allow_omissions: false,
        ..Default::default()
    };
    let mode = write_mode_decision(&mode_facts);
    if mode.refused {
        return ApplyOutcome::Refused(ApplyRefusal::Omitted(mode.shown));
    }
    if yaml_targets.is_empty() && env_targets.is_empty() {
        return ApplyOutcome::NoOp {
            profile: profile.to_string(),
            at_ms: facts.clock_ms,
        };
    }

    // YAML first: a failed config write leaves .env untouched. The host's writer owns atomicity.
    let yaml_keys: Vec<String> = yaml_targets.iter().map(|(k, _)| k.clone()).collect();
    if !yaml_targets.is_empty() {
        let rendered = match hermes_config::yaml_edit::merge_roundtrip_text(&text, &proposed) {
            Ok(rendered) => rendered,
            Err(_) => return ApplyOutcome::Refused(ApplyRefusal::YamlMerge),
        };
        if (facts.yaml_write)(&path, rendered.as_bytes()).is_err() {
            return ApplyOutcome::Failed(ApplyFailure::YamlWrite);
        }
    }
    let mut env_keys = Vec::new();
    for (name, value_text) in env_targets {
        if (facts.env_set)(&name, &value_text, profile).is_err() {
            return ApplyOutcome::Failed(ApplyFailure::EnvWrite);
        }
        env_keys.push(name);
    }

    ApplyOutcome::Applied {
        profile: profile.to_string(),
        yaml_keys,
        env_keys,
        at_ms: facts.clock_ms,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    const ROOT: &str = "injected-home";
    const SECRET: &str = "sk-OPAQUE-DO-NOT-ECHO-7731";

    #[derive(Default)]
    struct Recorder {
        yaml_path: Arc<Mutex<Option<PathBuf>>>,
        yaml_bytes: Arc<Mutex<Vec<u8>>>,
        yaml_calls: Arc<Mutex<usize>>,
        yaml_error: Arc<Mutex<Option<String>>>,
        env_calls: Arc<Mutex<Vec<(String, String, String)>>>,
        env_error: Arc<Mutex<Option<String>>>,
    }

    fn make_facts(
        profile: &str,
        text: &str,
        allowed: &[&str],
        secret: bool,
        rec: &Recorder,
    ) -> ConfigWriterFacts {
        let root = PathBuf::from(ROOT);
        let current = parse_current(text).unwrap_or(Value::Null);
        let read_text = text.to_string();

        let config_read: ConfigReadSeam = Box::new(move |_| Ok(read_text.clone()));
        let path_slot = rec.yaml_path.clone();
        let bytes_slot = rec.yaml_bytes.clone();
        let calls_slot = rec.yaml_calls.clone();
        let error_slot = rec.yaml_error.clone();
        let yaml_write: YamlWriteSeam = Box::new(move |path, bytes| {
            *path_slot.lock().expect("lock path") = Some(path.to_path_buf());
            *bytes_slot.lock().expect("lock bytes") = bytes.to_vec();
            *calls_slot.lock().expect("lock calls") += 1;
            match error_slot.lock().expect("lock error").clone() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        });

        let env_slot = rec.env_calls.clone();
        let env_err_slot = rec.env_error.clone();
        let env_set: EnvSetSeam = Box::new(move |name, value, profile| {
            env_slot.lock().expect("lock env").push((
                name.to_string(),
                value.to_string(),
                profile.to_string(),
            ));
            match env_err_slot.lock().expect("lock env error").clone() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        });

        ConfigWriterFacts {
            root,
            bound_profile: profile.to_string(),
            allowed_keys: allowed.iter().map(|k| (*k).to_string()).collect(),
            secret_predicate: Box::new(move |_| secret),
            current_config: current,
            config_read,
            env_set,
            yaml_write,
            clock_ms: 42,
        }
    }

    fn text() -> &'static str {
        "# keep me\nmodel: old\nagent:\n  max_turns: 7\n"
    }

    fn rendered(rec: &Recorder) -> String {
        String::from_utf8(rec.yaml_bytes.lock().expect("bytes").clone()).expect("utf8")
    }

    #[test]
    fn allowed_set_applied_with_comment_preserving_bytes() {
        let rec = Recorder::default();
        let facts = make_facts("default", text(), &["model", "agent"], false, &rec);
        let outcome = apply_patch(&json!({"model": "rust"}), &facts);

        assert!(outcome.is_ok(), "{outcome:?}");
        let bytes = rendered(&rec);
        assert!(bytes.contains("# keep me"), "comment must survive: {bytes}");
        assert!(bytes.contains("model: rust"), "value must land: {bytes}");
        assert!(bytes.contains("max_turns: 7"), "siblings survive: {bytes}");
        assert_eq!(*rec.yaml_calls.lock().expect("calls"), 1);
        assert_eq!(
            rec.yaml_path.lock().expect("path").clone(),
            Some(PathBuf::from(ROOT).join("config.yaml"))
        );
    }

    #[test]
    fn unknown_key_is_refused_not_dropped_into_success() {
        let rec = Recorder::default();
        let facts = make_facts("default", text(), &["model"], false, &rec);
        let outcome = apply_patch(&json!({"surprise": "x"}), &facts);

        assert_eq!(
            outcome,
            ApplyOutcome::Refused(ApplyRefusal::UnknownKey("surprise".to_string()))
        );
        assert_eq!(*rec.yaml_calls.lock().expect("calls"), 0);
        assert!(rec.env_calls.lock().expect("env").is_empty());
    }

    #[test]
    fn invalid_value_is_refused() {
        let rec = Recorder::default();
        let facts = make_facts("default", text(), &["model"], false, &rec);
        let outcome = apply_patch(&json!({"model": "line\nbreak"}), &facts);

        assert_eq!(
            outcome,
            ApplyOutcome::Refused(ApplyRefusal::InvalidValue("model".to_string()))
        );
        assert_eq!(*rec.yaml_calls.lock().expect("calls"), 0);

        let outcome = apply_patch(&json!({"model": null}), &facts);
        assert_eq!(
            outcome,
            ApplyOutcome::Refused(ApplyRefusal::InvalidValue("model".to_string()))
        );
    }

    #[test]
    fn secret_routes_to_env_and_never_to_yaml() {
        let rec = Recorder::default();
        let facts = make_facts("default", text(), &["MY_TOKEN"], true, &rec);
        let outcome = apply_patch(&json!({"MY_TOKEN": SECRET}), &facts);

        let ApplyOutcome::Applied {
            env_keys,
            yaml_keys,
            ..
        } = &outcome
        else {
            panic!("secret patch must apply: {outcome:?}");
        };
        assert!(yaml_keys.is_empty(), "no secret may reach yaml");
        assert_eq!(env_keys, &vec!["MY_TOKEN".to_string()]);
        assert_eq!(
            *rec.yaml_calls.lock().expect("calls"),
            0,
            "no yaml write at all"
        );
        let calls = rec.env_calls.lock().expect("env").clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            (
                "MY_TOKEN".to_string(),
                SECRET.to_string(),
                "default".to_string()
            )
        );
    }

    #[test]
    fn unbound_profile_is_refused_before_any_read() {
        let rec = Recorder::default();
        let facts = make_facts("", text(), &["model"], false, &rec);
        let outcome = apply_patch(&json!({"model": "x"}), &facts);
        assert_eq!(outcome, ApplyOutcome::Refused(ApplyRefusal::UnboundProfile));
        assert_eq!(*rec.yaml_calls.lock().expect("calls"), 0);

        let facts = make_facts("../escape", text(), &["model"], false, &rec);
        let outcome = apply_patch(&json!({"model": "x"}), &facts);
        assert_eq!(outcome, ApplyOutcome::Refused(ApplyRefusal::UnboundProfile));
    }

    #[test]
    fn write_failure_propagates_by_seam_class() {
        let rec = Recorder::default();
        *rec.yaml_error.lock().expect("error") = Some("disk on fire".to_string());
        let facts = make_facts("default", text(), &["model"], false, &rec);
        let outcome = apply_patch(&json!({"model": "x"}), &facts);
        assert_eq!(outcome, ApplyOutcome::Failed(ApplyFailure::YamlWrite));
        assert!(!outcome.is_ok());

        let rec = Recorder::default();
        *rec.env_error.lock().expect("error") = Some("env on fire".to_string());
        let facts = make_facts("default", text(), &["MY_TOKEN"], true, &rec);
        let outcome = apply_patch(&json!({"MY_TOKEN": SECRET}), &facts);
        assert_eq!(outcome, ApplyOutcome::Failed(ApplyFailure::EnvWrite));
    }

    #[test]
    fn no_secret_value_ever_appears_in_an_outcome_or_error() {
        let rec = Recorder::default();
        *rec.env_error.lock().expect("error") = Some(format!("failed to write {SECRET}"));
        let facts = make_facts("default", text(), &["MY_TOKEN"], true, &rec);
        let outcome = apply_patch(&json!({"MY_TOKEN": SECRET}), &facts);

        let rendered = format!("{outcome:?}");
        assert!(!rendered.contains(SECRET), "debug echo: {rendered}");
        let value = outcome.to_value().to_string();
        assert!(!value.contains(SECRET), "json echo: {value}");

        let outcome = apply_patch(&json!({"MY_TOKEN": 123}), &facts);
        let rendered = format!("{outcome:?}");
        assert!(!rendered.contains("123"), "numeric secret must not echo");
    }

    #[test]
    fn deterministic_key_order_regardless_of_request_order() {
        let text = "# keep me\nmodel: old\n";
        let rec_a = Recorder::default();
        let facts_a = make_facts(
            "default",
            text,
            &["model", "agent", "display"],
            false,
            &rec_a,
        );
        let outcome_a = apply_patch(
            &json!({"display": "d", "agent": "a", "model": "m"}),
            &facts_a,
        );
        assert!(outcome_a.is_ok());
        let ApplyOutcome::Applied { yaml_keys, .. } = &outcome_a else {
            panic!("expected applied");
        };
        assert_eq!(yaml_keys, &vec!["agent", "display", "model"]);

        let rec_b = Recorder::default();
        let facts_b = make_facts(
            "default",
            text,
            &["model", "agent", "display"],
            false,
            &rec_b,
        );
        let outcome_b = apply_patch(
            &json!({"model": "m", "display": "d", "agent": "a"}),
            &facts_b,
        );
        assert!(outcome_b.is_ok());
        assert_eq!(rendered(&rec_a), rendered(&rec_b));
    }

    #[test]
    fn omission_that_would_delete_nested_keys_is_refused() {
        let rec = Recorder::default();
        let facts = make_facts("default", text(), &["agent"], false, &rec);
        // Replacing the `agent` mapping with a scalar would erase `agent.max_turns`.
        let outcome = apply_patch(&json!({"agent": "flat"}), &facts);

        assert!(matches!(
            outcome,
            ApplyOutcome::Refused(ApplyRefusal::Omitted(_))
        ));
        assert_eq!(*rec.yaml_calls.lock().expect("calls"), 0);
    }

    #[test]
    fn writer_binding_refuses_a_foreign_profile() {
        let rec = Recorder::default();
        let facts = make_facts("work", text(), &["model"], false, &rec);
        let writer = ConfigWriter::new(
            PathBuf::from(ROOT),
            "default".to_string(),
            Box::new(move |_, _| Ok(())),
        );
        let outcome = writer.apply_patch(&json!({"model": "x"}), &facts);
        assert_eq!(
            outcome,
            ApplyOutcome::Refused(ApplyRefusal::ProfileMismatch)
        );
    }
}
