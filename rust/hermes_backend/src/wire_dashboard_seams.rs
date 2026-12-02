#![deny(warnings)]
#![forbid(unsafe_code)]

// Host-backed `WriteSeam` closures for `live_dashboard_rest::DashboardRest`.
//
// `live_dashboard_rest` owns route matching, auth, bound-profile checks, body-shape validation,
// fail-closed refusals and secret masking; it deliberately performs NO write and reads no host
// state. This module is the thin host layer the parent wires in: it builds the four real
// `WriteSeam`s (`config_write_seam`, `file_write_seam`, `cron_add_seam`, `mcp_register_seam`)
// from injected facts only. It adds no new decision core, reads no environment variable, no home
// directory, no wall clock and no ambient profile, and never fabricates a success.
//
// Scoping and fail-closed rules:
// - every seam is bound to one injected `profile`; a seam argument naming a different profile is
//   refused (`SeamError::Rejected`), never silently redirected;
// - config writes are bound to the injected `ConfigWriteService`; secret-shaped keys are routed
//   to the profile-scoped `.env`, NEVER to `config.yaml`, via `ConfigWriteService::apply_with_env`
//   (the `live_env_writer::EnvWriter` atomic `.env` writer); `apply_with_env` reuses
//   `gateway_config_writes`' `env_route_decision` / `is_secret_config_key` classification (the
//   same classification `live_config_writer::apply_patch` routes on); secret values are refused,
//   never echoed; env unset is profile-scoped and key-policy-checked; `.env` and `config.yaml`
//   writes are atomic (`hermes_config::yaml_edit::atomic_write` underneath);
// - no refusal carries a host string, path, key value or secret: typed `SeamError` only, mapping
//   `ConfigWriteError` / `CronApiError` / `EnvError` without forwarding their message text;
// - file writes are confined to `allowed_root`; the target is normalized and containment-checked
//   lexically and (where resolvable) against canonicalized symlink targets, any `..`/absolute
//   escape or NUL is refused, parents are created only inside `allowed_root`, and the write is
//   atomic (`hermes_config::yaml_edit::atomic_write`); nothing outside `allowed_root` is touched;
// - cron add is disabled without an injected `CronRuntime` (`cron_add_seam` is `None`, so
//   `DashboardRest` stays fail-closed 501) and refuses typed `SeamError::Unavailable` when the
//   runtime is not enabled; jobs are added only for the injected profile (`CronRuntime::add_job`
//   re-checks it); no job id, prompt or schedule secret is echoed in a refusal;
// - MCP register is fail-closed: `McpToolBridge` is immutable and has no runtime register path,
//   so `mcp_register_seam` always returns typed `SeamError::Unavailable`, never a fabricated
//   registration; an injected bridge does not add a registration path;
// - `root` and `allowed_root` are injected paths; nothing is resolved from env/home/clock.
//
// Inert until the parent adds `pub mod wire_dashboard_seams;` to lib.rs and calls `build_seams`.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::config_write_service::{ConfigWriteError, ConfigWriteService, EnvWriteRequest};
use crate::gateway_cron_api::{CronApiError, CronJobSpec, CronRuntime};
use crate::live_dashboard_rest::{SeamError, WriteSeam};
use crate::live_env_writer::{EnvError, EnvWriter, key_is_allowed};
use crate::mcp_tool_bridge::McpToolBridge;
use crate::session_meta::is_valid_profile_name;

// `//` comments only. No `///`/`//!`. No new dependencies.

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

// Everything `build_seams` needs. All host-owned; nothing is read from env/home/clock.
pub struct DashboardSeamsFacts {
    // Configuration root for the injected profile (config.yaml / profile-scoped `.env` live here).
    pub root: PathBuf,
    // The single bound profile every seam is scoped to. Must be non-empty and a valid name.
    pub profile: String,
    // Live, profile-scoped config writer; secrets route to `.env`, never `config.yaml`.
    pub config_write: ConfigWriteService,
    // Optional live cron runtime; cron add is disabled when absent.
    pub cron_runtime: Option<Arc<CronRuntime>>,
    // Optional constructed MCP bridge; MCP register refuses typed unavailable regardless.
    pub mcp_bridge: Option<Arc<McpToolBridge>>,
    // Filesystem root; file writes are refused unless the target stays under it.
    pub allowed_root: PathBuf,
}

// The four host-backed seams, ready to hand to `DashboardRest` / `build_dashboard_rest`.
pub struct DashboardSeams {
    pub config_write_seam: WriteSeam,
    pub file_write_seam: WriteSeam,
    // `None` when cron is disabled (no runtime injected); `DashboardRest` then refuses 501.
    pub cron_add_seam: Option<WriteSeam>,
    // Always present; refuses typed `SeamError::Unavailable`.
    pub mcp_register_seam: WriteSeam,
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

// Build the four `WriteSeam`s. Pure construction; no I/O, no env/home/clock read happens here.
pub fn build_seams(facts: DashboardSeamsFacts) -> DashboardSeams {
    let profile = facts.profile.clone();

    let config_write_seam = make_config_write_seam(
        facts.config_write.clone(),
        facts.root.clone(),
        profile.clone(),
    );
    let file_write_seam = make_file_write_seam(facts.allowed_root.clone(), profile.clone());
    let cron_add_seam = facts
        .cron_runtime
        .clone()
        .map(|runtime| make_cron_add_seam(runtime, profile.clone()));
    let mcp_register_seam = make_mcp_register_seam(facts.mcp_bridge.clone(), profile.clone());

    DashboardSeams {
        config_write_seam,
        file_write_seam,
        cron_add_seam,
        mcp_register_seam,
    }
}

// ---------------------------------------------------------------------------
// Profile scoping
// ---------------------------------------------------------------------------

// The injected profile must be non-empty and a valid profile name; a seam argument naming a
// different (or empty-but-mismatched) profile is refused. `DashboardRest` already enforces
// bound-profile matching; this is a second, fail-closed layer for direct seam callers.
fn scope_check(injected: &str, arg: &str) -> Result<(), SeamError> {
    if injected.trim().is_empty() || !profile_ok(injected) {
        return Err(SeamError::Rejected);
    }
    let arg = arg.trim();
    if !arg.is_empty() && arg != injected {
        return Err(SeamError::Rejected);
    }
    Ok(())
}

fn profile_ok(profile: &str) -> bool {
    // `default` passes; named profiles must satisfy `is_valid_profile_name`. `..`, separators
    // and control characters can never redirect a profile-scoped path.
    is_valid_profile_name(profile)
}

// ---------------------------------------------------------------------------
// 1. config_write_seam
// ---------------------------------------------------------------------------

fn make_config_write_seam(
    service: ConfigWriteService,
    root: PathBuf,
    profile: String,
) -> WriteSeam {
    Box::new(
        move |body: &Value, arg_profile: &str| -> Result<Value, SeamError> {
            scope_check(&profile, arg_profile)?;
            apply_config_write(&service, &root, &profile, body)
        },
    )
}

// Normalize every accepted dashboard config body into a list of dotted `(key, value)` entries.
// `{"key","value"}` (env set) and `{"key","path"}` + `"value"`, `{"config": {...}}`, and a flat
// patch object are accepted; `profile`/flag keys are skipped. A key with no value and no patch
// is treated as an unset and handled separately by `apply_config_write`.
fn extract_patch(body: &Value) -> Result<Vec<(String, Value)>, SeamError> {
    // Single-key env style (`key` or `path`, mirroring `apply_with_env`).
    let single_key = first_text(body, &["key", "path"]);
    if !single_key.is_empty() {
        if let Some(value) = body.get("value") {
            return Ok(vec![(single_key, value.clone())]);
        }
    }
    // `/api/config` + `/api/config/raw` patch.
    if let Some(Value::Object(config)) = body.get("config") {
        let mut out = Vec::with_capacity(config.len());
        for (key, value) in config {
            if key.trim().is_empty() {
                return Err(SeamError::Invalid);
            }
            out.push((key.clone(), value.clone()));
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    // Flat patch object (`/api/config/raw` without a `config` wrapper).
    if let Some(map) = body.as_object() {
        const SKIP: &[&str] = &[
            "profile", "key", "path", "value", "remove", "unset", "config", "filename", "name",
            "target",
        ];
        let mut out = Vec::new();
        for (key, value) in map {
            if SKIP.contains(&key.as_str()) {
                continue;
            }
            if key.trim().is_empty() {
                return Err(SeamError::Invalid);
            }
            out.push((key.clone(), value.clone()));
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    Err(SeamError::Invalid)
}

// A key-only, no-value request is an unset (DELETE /api/env `config_env_unset`, or a key-only
// `remove`/`unset` body). A key with a `value`, or any `{"config"}` patch, is a set, not an unset.
fn is_unset_request(body: &Value) -> bool {
    let has_key = !first_text(body, &["key", "path"]).is_empty();
    let has_value = body.get("value").is_some();
    let has_config = matches!(body.get("config"), Some(Value::Object(_)));
    has_key && !has_value && !has_config
}

fn apply_config_write(
    service: &ConfigWriteService,
    root: &Path,
    profile: &str,
    body: &Value,
) -> Result<Value, SeamError> {
    // Unset route: key-only, no value. `apply_with_env` refuses unsets, so route to the
    // profile-scoped `.env` writer with the same key policy. No secret value is involved.
    if is_unset_request(body) {
        return unset_env(root, profile, body);
    }

    let patch = extract_patch(body)?;
    if patch.is_empty() {
        return Err(SeamError::Invalid);
    }

    // Same shape `gateway_server` uses: each top-level entry is one comment-preserving write;
    // secret-shaped keys are routed to `.env`, never written into `config.yaml`, by
    // `apply_with_env`. Fail-closed: the first refusal aborts; nothing secret is echoed.
    let mut applied = Vec::with_capacity(patch.len());
    for (key, value) in patch {
        let request_body = json!({"key": key, "value": value});
        let request = EnvWriteRequest::new(request_body, profile.to_string());
        let result = service.apply_with_env(&request).map_err(map_config_error)?;
        applied.push(safe_applied(&result));
    }
    Ok(json!({"ok": true, "profile": profile, "applied": applied}))
}

// Reduce an `apply_with_env` result to safe, value-free fields (no host path, no secret).
fn safe_applied(result: &Value) -> Value {
    let key = result.get("key").and_then(Value::as_str).unwrap_or("");
    let file = result.get("file").and_then(Value::as_str).unwrap_or("");
    let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
    json!({"ok": ok, "key": key, "file": file})
}

fn unset_env(root: &Path, profile: &str, body: &Value) -> Result<Value, SeamError> {
    let key = first_text(body, &["key", "path"]);
    if key.is_empty() {
        return Err(SeamError::Invalid);
    }
    // Key policy is shared with `EnvWriter::set_secret`; a refused name never touches a file.
    if !key_is_allowed(&key) {
        return Err(SeamError::Rejected);
    }
    if !profile_ok(profile) {
        return Err(SeamError::Rejected);
    }
    let writer = EnvWriter::new(root.to_path_buf(), Some(profile.to_string()));
    writer.unset_secret(&key).map_err(map_env_error)?;
    Ok(json!({"ok": true, "key": key, "profile": profile, "file": ".env"}))
}

// Map typed config errors to a fixed `SeamError`, NEVER forwarding their message (which may name
// a path or carry value-shaped text). Secret refusals are `Rejected`; I/O is `Backend`.
fn map_config_error(error: ConfigWriteError) -> SeamError {
    match error {
        ConfigWriteError::SecretKeyRefused
        | ConfigWriteError::SecretValueRefused
        | ConfigWriteError::SecretMustUseEnv
        | ConfigWriteError::ProfileRefused => SeamError::Rejected,
        ConfigWriteError::Refused(_) => SeamError::Invalid,
        ConfigWriteError::Io(_) => SeamError::Backend,
    }
}

fn map_env_error(error: EnvError) -> SeamError {
    // `EnvError` variants carry key/profile strings and `hermes_config::env_file::EnvError`;
    // none is forwarded. Distinguish refusal from backend failure by class only.
    match error {
        EnvError::InvalidKey(_) | EnvError::InvalidValue(_) | EnvError::InvalidProfile(_) => {
            SeamError::Rejected
        }
        EnvError::Env(_) => SeamError::Backend,
    }
}

// ---------------------------------------------------------------------------
// 2. file_write_seam
// ---------------------------------------------------------------------------

fn make_file_write_seam(allowed_root: PathBuf, profile: String) -> WriteSeam {
    Box::new(
        move |body: &Value, arg_profile: &str| -> Result<Value, SeamError> {
            scope_check(&profile, arg_profile)?;
            file_write(&allowed_root, body)
        },
    )
}

const FILE_PATH_KEYS: &[&str] = &["path", "filename", "name", "target"];
const FILE_CONTENT_KEYS: &[&str] = &["content", "text", "data", "body"];

fn file_write(allowed_root: &Path, body: &Value) -> Result<Value, SeamError> {
    let raw = first_text(body, FILE_PATH_KEYS);
    if raw.is_empty() {
        return Err(SeamError::Invalid);
    }
    // Confine to `allowed_root`; traversal, absolute escape, symlink escape and NUL are refused.
    let target = resolve_under(allowed_root, &raw).ok_or(SeamError::Rejected)?;

    if wants_directory(body) {
        // Create a directory only under `allowed_root`.
        std::fs::create_dir_all(&target).map_err(|_| SeamError::Backend)?;
        return Ok(json!({"ok": true}));
    }

    // Content is written verbatim (no trimming); a missing/non-string content writes an empty file.
    let content = FILE_CONTENT_KEYS
        .iter()
        .find_map(|key| body.get(*key).and_then(Value::as_str))
        .unwrap_or("");

    // Create parents only inside `allowed_root`; `resolve_under` already proved containment.
    if let Some(parent) = target.parent() {
        if parent.starts_with(canonical_root(allowed_root)) || parent.starts_with(allowed_root) {
            std::fs::create_dir_all(parent).map_err(|_| SeamError::Backend)?;
        }
    }

    hermes_config::yaml_edit::atomic_write(&target, content).map_err(|_| SeamError::Backend)?;
    Ok(json!({"ok": true}))
}

fn wants_directory(body: &Value) -> bool {
    body.get("mkdir").and_then(Value::as_bool) == Some(true)
        || body.get("directory").and_then(Value::as_bool) == Some(true)
        || body.get("kind").and_then(Value::as_str) == Some("directory")
        || body.get("type").and_then(Value::as_str) == Some("directory")
}

// Normalize `.`/`..`/separators without touching the filesystem. `..` popping above root yields
// a path that no longer starts with root (caller refuses); `..` inside root is folded away.
fn normalize_abs(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::RootDir => out.push(comp.as_os_str()),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn canonical_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| normalize_abs(root))
}

// Strip the Windows verbatim prefix so containment compares location, not spelling.
// `std::fs::canonicalize` yields `\\?\C:\...` while an incoming request is usually a plain
// `C:\...`; both name the same place, but `Path::starts_with` compares `Component::Prefix`
// literally, so a verbatim root would never match a disk-path candidate (and vice versa).
fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if let Some(unc) = rest.strip_prefix(r"UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn is_under(root: &Path, path: &Path) -> bool {
    let root = strip_verbatim(root);
    let path = strip_verbatim(path);
    path == root || path.starts_with(&root)
}

// First existing ancestor (including `path`) resolved to its real canonical location.
fn canonical_existing(path: &Path) -> Option<PathBuf> {
    let mut cursor: Option<&Path> = Some(path);
    while let Some(current) = cursor {
        if let Ok(real) = std::fs::canonicalize(current) {
            return Some(real);
        }
        cursor = current.parent();
    }
    None
}

// Resolve `requested` (relative or absolute) under `root`, refusing any escape. Returns a
// contained normalized path or `None`. Never reads env/home; canonicalization is best-effort
// symlink-escape defense, not required for the lexical traversal refusal.
fn resolve_under(root: &Path, requested: &str) -> Option<PathBuf> {
    if requested.contains('\0') {
        return None;
    }
    let root_canon = canonical_root(root);
    let req = Path::new(requested);
    // Only unify separators on *relative* requests so a POSIX-shaped request cannot fool a
    // Windows host (mirrors `gateway_files::components`). An already-absolute request — notably
    // a verbatim `\\?\C:\...` from `canonicalize` — is taken verbatim: rewriting its `\` to `/`
    // destroys the `\\?\` prefix and turns a contained path into an uncontainable one.
    let candidate = if req.is_absolute() {
        normalize_abs(req)
    } else {
        let normalized = requested.replace('\\', "/");
        normalize_abs(&root_canon.join(Path::new(&normalized)))
    };
    if !is_under(&root_canon, &candidate) {
        return None;
    }
    // Symlink escape: any resolvable existing ancestor must itself live under `root`.
    if let Some(real) = canonical_existing(&candidate) {
        if !is_under(&root_canon, &real) {
            return None;
        }
    }
    Some(candidate)
}

// ---------------------------------------------------------------------------
// 3. cron_add_seam
// ---------------------------------------------------------------------------

fn make_cron_add_seam(runtime: Arc<CronRuntime>, profile: String) -> WriteSeam {
    Box::new(
        move |body: &Value, arg_profile: &str| -> Result<Value, SeamError> {
            scope_check(&profile, arg_profile)?;
            // Disabled runtime is fail-closed typed unavailable; `add_job` re-checks enabled + profile.
            if !runtime.is_enabled() {
                return Err(SeamError::Unavailable);
            }
            let spec = cron_spec_from_body(body)?;
            let id = runtime.add_job(&profile, spec).map_err(map_cron_error)?;
            Ok(json!({"ok": true, "id": id, "profile": profile}))
        },
    )
}

fn cron_spec_from_body(body: &Value) -> Result<CronJobSpec, SeamError> {
    let schedule = first_text(body, &["schedule"]);
    if schedule.is_empty() {
        // `create_cron_job` requires `schedule`; a blueprint body has no resolvable schedule.
        return Err(SeamError::Invalid);
    }
    let prompt = first_text(body, &["prompt"]);
    let script = opt_text(body, "script");
    let no_agent = body
        .get("no_agent")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // `CronRuntime::add_job` re-validates prompt-or-script; never fabricate a prompt.
    Ok(CronJobSpec {
        job_id: opt_text(body, "job_id"),
        name: opt_text(body, "name"),
        prompt,
        schedule,
        deliver: opt_text(body, "deliver"),
        script,
        no_agent,
        timezone: opt_text(body, "timezone"),
    })
}

// Map typed cron errors to `SeamError`, never forwarding their message strings.
fn map_cron_error(error: CronApiError) -> SeamError {
    match error {
        CronApiError::Disabled | CronApiError::MethodNotFound(_) => SeamError::Unavailable,
        CronApiError::UnboundProfile
        | CronApiError::UnknownProfile(_)
        | CronApiError::ForeignProfile { .. }
        | CronApiError::ForeignJob(_) => SeamError::Rejected,
        CronApiError::AlreadyRunning => SeamError::Conflict,
        CronApiError::InvalidParams(_) => SeamError::Invalid,
        CronApiError::Store(_) => SeamError::Backend,
    }
}

// ---------------------------------------------------------------------------
// 4. mcp_register_seam
// ---------------------------------------------------------------------------

fn make_mcp_register_seam(bridge: Option<Arc<McpToolBridge>>, profile: String) -> WriteSeam {
    Box::new(
        move |_body: &Value, arg_profile: &str| -> Result<Value, SeamError> {
            scope_check(&profile, arg_profile)?;
            // `McpToolBridge` is constructed from already-validated registrations and is immutable;
            // there is no runtime register/add path. A dashboard MCP register request cannot be
            // honored. Fail closed with a typed unavailable; never fabricate a registration.
            // An injected bridge does not create a registration path.
            let _ = bridge.is_some();
            Err(SeamError::Unavailable)
        },
    )
}

// ---------------------------------------------------------------------------
// Helpers (pure; no env/home/clock read)
// ---------------------------------------------------------------------------

fn first_text(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn opt_text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.trim().is_empty())
}

// ---------------------------------------------------------------------------
// Unit tests (temp dirs; no env/home/clock read in the code above)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wire-dashboard-seams-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn facts(root: PathBuf, profile: &str) -> DashboardSeamsFacts {
        DashboardSeamsFacts {
            root: root.clone(),
            profile: profile.to_string(),
            config_write: ConfigWriteService::new(root.clone()),
            cron_runtime: None,
            mcp_bridge: None,
            allowed_root: root,
        }
    }

    // 1. config secret -> env, never config.yaml; nothing secret in output.
    #[test]
    fn config_secret_routes_to_env_not_yaml() {
        let root = temp_dir("cfg-secret");
        let seams = build_seams(facts(root.clone(), "default"));
        let secret = "sk-LIVE-SECRET-9f3c";
        let result = (seams.config_write_seam)(
            &json!({"key": "OPENAI_API_KEY", "value": secret}),
            "default",
        );
        let value = result.expect("secret write");
        // No secret echoed in the result.
        let rendered = value.to_string();
        assert!(!rendered.contains(secret), "secret echoed: {rendered}");
        // Secret landed in profile `.env`, not `config.yaml`.
        let env_text = std::fs::read_to_string(root.join(".env")).expect(".env written");
        assert!(env_text.contains(secret), "secret must land in .env");
        assert!(
            !root.join("config.yaml").exists(),
            "secret write must not create config.yaml"
        );
    }

    // 1b. config secret inside a `{"config": {...}}` patch routes to env, not yaml.
    #[test]
    fn config_patch_secret_routes_to_env() {
        let root = temp_dir("cfg-patch-secret");
        let seams = build_seams(facts(root.clone(), "default"));
        let secret = "sk-PATCH-SECRET-1234";
        let value =
            (seams.config_write_seam)(&json!({"config": {"OPENAI_API_KEY": secret}}), "default")
                .expect("patch secret");
        assert!(!value.to_string().contains(secret));
        let env_text = std::fs::read_to_string(root.join(".env")).expect(".env written");
        assert!(env_text.contains(secret));
        assert!(!root.join("config.yaml").exists());
    }

    // 1c. non-secret config still does a comment-preserving atomic yaml write; profile-scoped.
    #[test]
    fn config_nonsecret_writes_yaml_scoped_to_profile() {
        let root = temp_dir("cfg-yaml");
        let home = root.join("profiles").join("work");
        std::fs::create_dir_all(&home).expect("profile home");
        std::fs::write(home.join("config.yaml"), "# keep\nmodel: old\n").expect("seed");
        let mut f = facts(root.clone(), "work");
        f.config_write = ConfigWriteService::new(home.clone());
        let seams = build_seams(f);
        (seams.config_write_seam)(&json!({"key": "model", "value": "rust"}), "work")
            .expect("yaml write");
        let text = std::fs::read_to_string(home.join("config.yaml")).expect("read");
        assert!(text.contains("model: rust"), "{text}");
        // `apply_with_env` writes config.yaml at the injected home; secret never lands here.
        assert!(text.contains("# keep"), "comment survives: {text}");
    }

    // 1d. profile mismatch refused; no write.
    #[test]
    fn config_profile_mismatch_refused() {
        let root = temp_dir("cfg-profile");
        let seams = build_seams(facts(root.clone(), "default"));
        let err =
            (seams.config_write_seam)(&json!({"key": "model", "value": "x"}), "other").unwrap_err();
        assert_eq!(err, SeamError::Rejected);
        assert!(!root.join("config.yaml").exists());
    }

    // 1e. no-secret-error: refused secret value never appears in the error.
    #[test]
    fn no_secret_error() {
        let root = temp_dir("cfg-nosecret");
        let seams = build_seams(facts(root.clone(), "default"));
        let secret = "sk-OPAQUE-DO-NOT-ECHO-7731";
        // lower-snake secret key is refused; value not echoed.
        let err = (seams.config_write_seam)(&json!({"key": "api_key", "value": secret}), "default")
            .unwrap_err();
        let rendered = format!("{err:?}");
        assert!(!rendered.contains(secret), "secret in error: {rendered}");
        assert!(!root.join(".env").exists() || !read_or_empty(root.join(".env")).contains(secret));
        // a control-character secret value is refused and never echoed.
        let bad = format!("{secret}\nleak");
        let err2 =
            (seams.config_write_seam)(&json!({"key": "OPENAI_API_KEY", "value": bad}), "default")
                .unwrap_err();
        let rendered2 = format!("{err2:?}");
        assert!(!rendered2.contains(secret));
    }

    fn read_or_empty(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    // 2. file write under allowed_root.
    #[test]
    fn file_write_under_root() {
        let root = temp_dir("file-root");
        let seams = build_seams(facts(root.clone(), "default"));
        let value = (seams.file_write_seam)(
            &json!({"path": "notes/hello.txt", "content": "hi there"}),
            "default",
        )
        .expect("write under root");
        assert_eq!(value, json!({"ok": true}));
        let written = std::fs::read_to_string(root.join("notes").join("hello.txt")).expect("read");
        assert_eq!(written, "hi there");
    }

    // 2b. absolute path under root allowed; absolute escape refused.
    // `resolve_under` now keeps an already-absolute (incl. verbatim `\\?\`) request intact and
    // `is_under` compares location rather than `Prefix::Disk` vs `Prefix::VerbatimDisk`, so an
    // absolute-under-root path is accepted on Windows too.
    #[test]
    fn file_absolute_under_root_only() {
        let root = temp_dir("file-abs");
        let canon = std::fs::canonicalize(&root).expect("canon");
        let seams = build_seams(facts(root.clone(), "default"));
        let abs = canon.join("a.txt").to_string_lossy().into_owned();
        (seams.file_write_seam)(&json!({"path": abs, "content": "x"}), "default")
            .expect("absolute under root");
        assert!(root.join("a.txt").exists());
        // absolute escape outside root refused.
        let outside = canon
            .parent()
            .unwrap()
            .join("escape.txt")
            .to_string_lossy()
            .into_owned();
        let err = (seams.file_write_seam)(&json!({"path": outside, "content": "x"}), "default")
            .unwrap_err();
        assert_eq!(err, SeamError::Rejected);
    }

    // 3. traversal refused.
    #[test]
    fn traversal_refused() {
        let root = temp_dir("file-traversal");
        let seams = build_seams(facts(root.clone(), "default"));
        let cases = [
            "../escape.txt",
            "a/../../escape.txt",
            "..\\escape.txt",
            "a\\..\\..\\escape.txt",
            "sub/../../../etc/passwd",
        ];
        for case in cases {
            let err = (seams.file_write_seam)(&json!({"path": case, "content": "x"}), "default")
                .unwrap_err();
            assert_eq!(err, SeamError::Rejected, "case {case}");
        }
        // nothing written outside root.
        assert!(!root.parent().unwrap().join("escape.txt").exists());
        // a `..` that stays inside root is folded and allowed.
        (seams.file_write_seam)(&json!({"path": "sub/../ok.txt", "content": "y"}), "default")
            .expect("inner dotdot folded");
        assert!(root.join("ok.txt").exists());
    }

    // 3b. traversal with profile arg mismatch refused.
    #[test]
    fn file_profile_mismatch_refused() {
        let root = temp_dir("file-profile");
        let seams = build_seams(facts(root.clone(), "default"));
        let err = (seams.file_write_seam)(&json!({"path": "x.txt", "content": "x"}), "other")
            .unwrap_err();
        assert_eq!(err, SeamError::Rejected);
        assert!(!root.join("x.txt").exists());
    }

    // 4. cron disabled without runtime.
    #[test]
    fn cron_disabled_without_runtime() {
        let root = temp_dir("cron-disabled");
        let seams = build_seams(facts(root, "default"));
        assert!(
            seams.cron_add_seam.is_none(),
            "cron seam disabled without runtime"
        );
    }

    // 5. MCP refuses typed unavailable.
    #[test]
    fn mcp_refused_typed_unavailable() {
        let root = temp_dir("mcp");
        let seams = build_seams(facts(root, "default"));
        let err = (seams.mcp_register_seam)(&json!({"name": "local"}), "default").unwrap_err();
        assert_eq!(err, SeamError::Unavailable);
        // still typed unavailable when a bridge is injected.
        let root2 = temp_dir("mcp2");
        let mut f = facts(root2, "default");
        f.mcp_bridge = Some(Arc::new(McpToolBridge::default()));
        let seams2 = build_seams(f);
        let err2 = (seams2.mcp_register_seam)(&json!({"name": "local"}), "default").unwrap_err();
        assert_eq!(err2, SeamError::Unavailable);
    }

    // MCP / cron profile mismatch refused.
    #[test]
    fn seam_profile_mismatch_refused() {
        let root = temp_dir("mismatch");
        let seams = build_seams(facts(root, "default"));
        let err = (seams.mcp_register_seam)(&json!({"name": "local"}), "other").unwrap_err();
        assert_eq!(err, SeamError::Rejected);
    }

    // `no-secret-error` also for file/cron/MCP: typed `SeamError`, no payload.
    #[test]
    fn seam_errors_are_payload_free() {
        let e = SeamError::Unavailable;
        let rendered = format!("{e:?} {}", e.detail());
        assert!(!rendered.contains("sk-"));
    }
}
