//! Live PROFILE + SECRET SCOPE binding for the Rust backend.
//!
//! The pure decision core (`gateway_profile_scope`) is inert on its own: every fact is
//! injected, so nothing stops a host from reading a second profile's `config.yaml` or
//! `state.db` while leaving the launch profile's scope installed. This module is the
//! live seam that turns one decision into one bound home. It resolves an explicit
//! profile from a caller-supplied query/descriptor, enumerates the real profile dirs
//! under an injected root, and hands back paths that belong to exactly that profile.
//!
//! # Invariants
//!
//! * The root home is INJECTED by the caller (`new(root)`). This module never calls
//!   `Config::from_env`, never reads `HERMES_HOME`, and never hardcodes `~/.hermes`.
//! * `Default` is fail-closed: an unbound binder/scope resolves nothing, including
//!   `resolve(None)`. There is no implicit launch fallback.
//! * An explicit but invalid/unknown/tombstoned/parked name is an `Err`; it never
//!   falls back to the default (launch) profile. On every refusal the error carries
//!   only a fixed reason code, never a home path, a profile name or a secret value.
//! * Only the directory enumeration and `symlink_metadata` probes below touch the
//!   filesystem. This module never opens a DB, never parses a config file, and never
//!   reads a `.env`; the caller opens the stores from the returned path bundle.
//! * Symlinked *profile directories* are refused (they could escape the injected
//!   root). Symlinked identity *markers* still count, matching the pure core.
//! * `strip_foreign_credentials` judges a caller-INJECTED `serde_json::Value` with the
//!   pure `gateway_config_writes::is_secret_config_key` predicate. It reads no file;
//!   the `profile` / `owner_profile` strings inside that value are injected ownership
//!   facts, not conclusions drawn from the filesystem or the process environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::gateway_config_writes::is_secret_config_key;
use crate::gateway_profile_scope::{
    DEFAULT_PROFILE, GatewayResolveFacts, IDENTITY_MARKERS, MarkerFact, ProfileDirFact,
    TOMBSTONE_DIR, normalize_profile_name, resolve_profile,
};

/// Directory holding named profiles under the injected root.
const PROFILES_DIR: &str = "profiles";
/// The `gateway.parked` marker file in a named profile home.
const PARKED_MARKER: &str = "gateway.parked";
const CONFIG_FILE: &str = "config.yaml";
const STATE_DB_FILE: &str = "state.db";
const SESSIONS_DIR: &str = "sessions";
const SECRETS_FILE: &str = ".env";
/// Deeply nested injected config values are dropped rather than cloned unchecked:
/// an entity we cannot inspect is never a safe place to leave a credential.
const MAX_STRIP_DEPTH: usize = 32;

/// Closed error vocabulary for scope binding. No variant carries a value, so an
/// error can never echo a rejected profile name, a home path or a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScopeError {
    #[error("profile scope refused: invalid profile name")]
    InvalidName,
    #[error("profile scope refused: unknown profile")]
    UnknownProfile,
    #[error("profile scope refused: profile is tombstoned")]
    Tombstoned,
    #[error("profile scope refused: profile is parked")]
    Parked,
    #[error("profile scope refused: no scope is bound for this read")]
    Unscoped,
    #[error("profile scope refused: cross-profile access denied")]
    CrossProfile,
    #[error("profile scope refused: profile is unbound")]
    Unbound,
}

/// Resolver bound to one caller-injected root home. `default()` is fail-closed.
#[derive(Debug, Clone, Default)]
pub struct ProfileBinder {
    root: Option<PathBuf>,
}

impl ProfileBinder {
    /// Bind to a caller-supplied home (the `get_hermes_home` equivalent). No I/O and
    /// no environment access happens here; `resolve` is the first filesystem step.
    pub fn new(root: PathBuf) -> Self {
        Self { root: Some(root) }
    }

    /// The injected root, if one was supplied. `None` means fail-closed.
    pub fn home_root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Resolve one explicit profile request into a bound home.
    ///
    /// `None` means the launch profile (the injected root itself), never `~/.hermes`.
    /// `Some(name)` must be a live named profile with an identity marker; an invalid,
    /// unknown, tombstoned or parked name is refused with no default fallback.
    pub fn resolve(&self, explicit: Option<&str>) -> Result<BoundProfile, ScopeError> {
        let root = self.root.as_deref().ok_or(ScopeError::Unbound)?;
        let requested = explicit.unwrap_or(DEFAULT_PROFILE);
        let canon = normalize_profile_name(requested);

        // The binder IS the scope installer, so the requested profile is injected as
        // the scope owner and the caller is the bound owner. `multiplex_active` is on
        // so no read can borrow the launch profile's process environment; `unscoped`
        // is off because this call performs the binding. The pure core still decides
        // name validity, liveness, tombstone and parked status.
        let facts = GatewayResolveFacts {
            multiplex_active: true,
            requested_profile: requested.to_string(),
            launch_home: root.to_string_lossy().into_owned(),
            named_dirs: enumerate_named_dirs(root),
            bound_scope_profile: canon.clone(),
            caller_profile: None,
            inherited_profiles: Vec::new(),
            unscoped: false,
            requested_key: String::new(),
            key_in_scope: true,
        };
        let verdict = resolve_profile(&facts);
        if !verdict.is_served() {
            return Err(verdict_to_error(verdict.verdict));
        }
        if verdict.home.is_empty() {
            return Err(ScopeError::Unbound);
        }
        let profile_id = canon.ok_or(ScopeError::InvalidName)?;

        if profile_id == DEFAULT_PROFILE {
            return Ok(BoundProfile {
                home: root.to_path_buf(),
                profile_id,
            });
        }
        // `bind_named` was granted. Rebuild the path from the injected PathBuf rather
        // than trusting the pure core's '/' formatted string, so Windows separators
        // and the exact injected root survive unchanged.
        Ok(BoundProfile {
            home: root.join(PROFILES_DIR).join(&profile_id),
            profile_id,
        })
    }

    /// Resolve and return paths only. Never opens a config file or a DB.
    pub fn bind_store_bundle(&self, explicit: Option<&str>) -> Result<StoreBundle, ScopeError> {
        Ok(self.resolve(explicit)?.bind_store_bundle())
    }
}

/// Installed live profile scope. Wraps one [`ProfileBinder`]; `default()` is unbound.
#[derive(Debug, Clone, Default)]
pub struct ProfileScope {
    binder: ProfileBinder,
}

impl ProfileScope {
    pub fn new(root: PathBuf) -> Self {
        Self {
            binder: ProfileBinder::new(root),
        }
    }

    pub fn home_root(&self) -> Option<&Path> {
        self.binder.home_root()
    }

    /// Bind the requested profile. A successful result is the scope owner stamp the
    /// host installs before any config/store read for that activity.
    pub fn resolve(&self, explicit: Option<&str>) -> Result<BoundProfile, ScopeError> {
        self.binder.resolve(explicit)
    }

    /// Resolve and return paths only. Never opens a config file or a DB.
    pub fn bind_store_bundle(&self, explicit: Option<&str>) -> Result<StoreBundle, ScopeError> {
        self.binder.bind_store_bundle(explicit)
    }
}

/// One resolved profile: its exact home and the id whose scope is now installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundProfile {
    pub home: PathBuf,
    pub profile_id: String,
}

impl BoundProfile {
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// This profile's config file, derived only from its bound home.
    pub fn config_path(&self) -> PathBuf {
        self.home.join(CONFIG_FILE)
    }

    /// This profile's session store, derived only from its bound home.
    pub fn state_db_path(&self) -> PathBuf {
        self.home.join(STATE_DB_FILE)
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.home.join(SESSIONS_DIR)
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.home.join(SECRETS_FILE)
    }

    /// Paths only. The caller opens the config and the session store; this module
    /// never creates, reads or writes either one, and never embeds a live handle.
    pub fn bind_store_bundle(&self) -> StoreBundle {
        StoreBundle {
            home: self.home.clone(),
            config_path: self.config_path(),
            state_db_path: self.state_db_path(),
            sessions_dir: self.sessions_dir(),
            secrets_path: self.secrets_path(),
        }
    }

    /// Remove secret-shaped keys whose injected owner is not this profile.
    ///
    /// The `config` value is supplied by the caller (for example a merged config
    /// projected into a request); nothing is read from disk here. Ownership is an
    /// injected fact: a `profile` / `owner_profile` string at the current object
    /// level (inherited by children) must equal this profile's id. With no owner
    /// marker, only the launch/default profile may keep secrets; a named profile
    /// with an absent or malformed owner marker is stripped. Secret shape comes
    /// from the pure `gateway_config_writes::is_secret_config_key` predicate, so
    /// non-secret settings such as `model` or `*_URL` are preserved.
    pub fn strip_foreign_credentials(&self, config: &Value) -> Value {
        strip_value(config, self.profile_id.as_str(), None, 0)
    }
}

/// Path bundle handed to the caller. No file handles, no credentials, no side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreBundle {
    pub home: PathBuf,
    pub config_path: PathBuf,
    pub state_db_path: PathBuf,
    pub sessions_dir: PathBuf,
    pub secrets_path: PathBuf,
}

/// Read `<root>/profiles` and build one injected fact per real named directory.
/// A missing or unreadable profiles root yields no named profiles (fail closed for
/// an explicit request; `default` still resolves to the injected root itself).
fn enumerate_named_dirs(root: &Path) -> Vec<ProfileDirFact> {
    let profiles_root = root.join(PROFILES_DIR);
    let Ok(entries) = std::fs::read_dir(&profiles_root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Symlinked profile dirs could point at a different home: refuse them.
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == TOMBSTONE_DIR {
            continue;
        }
        let home = entry.path();
        let mut markers = BTreeMap::new();
        for marker in IDENTITY_MARKERS {
            let path = home.join(marker);
            let is_symlink = std::fs::symlink_metadata(&path)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            let is_file = std::fs::metadata(&path)
                .map(|meta| meta.is_file())
                .unwrap_or(false);
            markers.insert(
                marker.to_string(),
                MarkerFact {
                    is_file,
                    is_symlink,
                },
            );
        }
        let tombstoned =
            std::fs::symlink_metadata(profiles_root.join(TOMBSTONE_DIR).join(&name)).is_ok();
        let parked = std::fs::symlink_metadata(home.join(PARKED_MARKER)).is_ok();
        dirs.push(ProfileDirFact {
            name,
            is_dir: true,
            markers,
            tombstoned,
            // `gateway.standalone` lives in config.yaml, which this module must not
            // read. Inject false; the host applies standalone policy when serving.
            standalone: false,
            parked,
        });
    }
    dirs
}

/// Map a refused pure verdict to the closed error vocabulary. No verdict value is
/// ever carried into the error text.
fn verdict_to_error(verdict: &'static str) -> ScopeError {
    match verdict {
        "invalid_name" => ScopeError::InvalidName,
        "unknown_profile" => ScopeError::UnknownProfile,
        "tombstoned" => ScopeError::Tombstoned,
        "parked" => ScopeError::Parked,
        "unscoped_denied" => ScopeError::Unscoped,
        "cross_profile_denied" => ScopeError::CrossProfile,
        _ => ScopeError::Unbound,
    }
}

fn strip_value(value: &Value, bound: &str, inherited_owner: Option<&str>, depth: usize) -> Value {
    if depth > MAX_STRIP_DEPTH {
        return Value::Null;
    }
    match value {
        Value::Object(object) => {
            let owner = match object
                .get("profile")
                .or_else(|| object.get("owner_profile"))
            {
                Some(Value::String(raw)) => Some(normalize_profile_name(raw).unwrap_or_default()),
                Some(_) => Some(String::new()),
                None => inherited_owner.map(str::to_string),
            };
            let mut out = Map::new();
            for (key, child) in object {
                if is_secret_config_key(key) && !owner_matches(owner.as_deref(), bound) {
                    continue;
                }
                out.insert(
                    key.clone(),
                    strip_value(child, bound, owner.as_deref(), depth + 1),
                );
            }
            Value::Object(out)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|child| strip_value(child, bound, inherited_owner, depth + 1))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn owner_matches(owner: Option<&str>, bound: &str) -> bool {
    match owner {
        Some(name) => name == bound,
        // No owner marker: only the launch home's own config may keep its secrets.
        None => bound == DEFAULT_PROFILE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_HOME: AtomicUsize = AtomicUsize::new(0);

    fn temp_home(tag: &str) -> PathBuf {
        let n = NEXT_HOME.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!(
            "hermes-live-profile-scope-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("temp home");
        home
    }

    fn named_profile(home: &Path, name: &str) -> PathBuf {
        let dir = home.join(PROFILES_DIR).join(name);
        std::fs::create_dir_all(&dir).expect("profile dir");
        std::fs::write(dir.join(".env"), "MODEL=x\n").expect("identity marker");
        dir
    }

    #[test]
    fn default_is_fail_closed() {
        assert_eq!(
            ProfileBinder::default().resolve(None),
            Err(ScopeError::Unbound)
        );
        assert_eq!(
            ProfileScope::default().resolve(Some("alice")),
            Err(ScopeError::Unbound)
        );
    }

    #[test]
    fn default_resolves_to_the_injected_root() {
        let home = temp_home("default");
        let binder = ProfileBinder::new(home.clone());
        let bound = binder.resolve(None).expect("default binds");
        assert_eq!(bound.home, home);
        assert_eq!(bound.profile_id, DEFAULT_PROFILE);
        assert_eq!(bound.config_path(), home.join(CONFIG_FILE));
        assert_eq!(bound.state_db_path(), home.join(STATE_DB_FILE));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn named_profile_with_identity_is_accepted() {
        let home = temp_home("named");
        let expected = named_profile(&home, "alice");
        let bound = ProfileBinder::new(home.clone())
            .resolve(Some("alice"))
            .expect("live named profile binds");
        assert_eq!(bound.home, expected);
        assert_eq!(bound.profile_id, "alice");
        assert_eq!(bound.config_path(), expected.join(CONFIG_FILE));
        assert_eq!(bound.state_db_path(), expected.join(STATE_DB_FILE));
        assert_eq!(
            bound.bind_store_bundle().state_db_path,
            expected.join(STATE_DB_FILE)
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn unknown_and_markerless_profiles_are_rejected() {
        let home = temp_home("unknown");
        let binder = ProfileBinder::new(home.clone());
        assert_eq!(
            binder.resolve(Some("ghost")),
            Err(ScopeError::UnknownProfile)
        );
        let markerless = home.join(PROFILES_DIR).join("markerless");
        std::fs::create_dir_all(&markerless).expect("dir");
        std::fs::create_dir_all(markerless.join("config.yaml")).expect("dir named config.yaml");
        assert_eq!(
            binder.resolve(Some("markerless")),
            Err(ScopeError::UnknownProfile)
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn malformed_names_never_fall_back_to_default() {
        let home = temp_home("malformed");
        named_profile(&home, "alice");
        let binder = ProfileBinder::new(home.clone());
        for bad in ["", "  ", "Bad Name", "../alice", "a/b", "x!"] {
            assert_eq!(
                binder.resolve(Some(bad)),
                Err(ScopeError::InvalidName),
                "bad name must not resolve: {bad:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tombstoned_and_parked_profiles_are_refused() {
        let home = temp_home("gated");
        let alice = named_profile(&home, "alice");
        let bob = named_profile(&home, "bob");
        let deleted = home.join(PROFILES_DIR).join(TOMBSTONE_DIR);
        std::fs::create_dir_all(&deleted).expect("tombstone dir");
        // Key the tombstone off the alice profile's own directory name so the
        // fixture proves the gate is driven by the named profile, not a literal.
        std::fs::write(
            deleted.join(alice.file_name().expect("alice dir name")),
            "x",
        )
        .expect("tombstone");
        std::fs::write(bob.join(PARKED_MARKER), "x").expect("parked marker");
        let binder = ProfileBinder::new(home.clone());
        assert_eq!(binder.resolve(Some("alice")), Err(ScopeError::Tombstoned));
        assert_eq!(binder.resolve(Some("bob")), Err(ScopeError::Parked));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn two_profiles_are_path_isolated() {
        let home = temp_home("isolated");
        let alice = named_profile(&home, "alice");
        let bob = named_profile(&home, "bob");
        let binder = ProfileBinder::new(home.clone());
        let a = binder.resolve(Some("alice")).expect("alice");
        let b = binder.resolve(Some("bob")).expect("bob");
        assert_eq!(a.home, alice);
        assert_eq!(b.home, bob);
        assert_ne!(a.home, b.home);
        assert_ne!(a.state_db_path(), b.state_db_path());
        assert_ne!(a.config_path(), b.config_path());
        assert!(!a.home.to_string_lossy().contains("bob"));
        assert!(!b.home.to_string_lossy().contains("alice"));
        assert_eq!(a.home.parent(), b.home.parent());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn foreign_credentials_are_stripped_from_injected_config() {
        let home = temp_home("secrets");
        named_profile(&home, "alice");
        let bound = ProfileBinder::new(home.clone())
            .resolve(Some("alice"))
            .expect("alice");
        let config = json!({
            "profile": "bob",
            "model": "gpt-4o-mini",
            "api_key": "sk-foreign-secret",
            "OPENAI_API_KEY": "sk-foreign-env-secret",
            "providers": {
                "openai": {"api_key": "sk-nested-secret", "base_url": "https://example.invalid"}
            }
        });
        let stripped = bound.strip_foreign_credentials(&config);
        assert_eq!(stripped["model"], json!("gpt-4o-mini"));
        assert_eq!(stripped["profile"], json!("bob"));
        assert!(stripped.get("api_key").is_none());
        assert!(stripped.get("OPENAI_API_KEY").is_none());
        assert!(stripped["providers"]["openai"].get("api_key").is_none());
        assert_eq!(
            stripped["providers"]["openai"]["base_url"],
            json!("https://example.invalid")
        );
        let own = json!({
            "profile": "alice",
            "api_key": "sk-own-secret",
            "nested": [{"token": "own-token"}]
        });
        let kept = bound.strip_foreign_credentials(&own);
        assert_eq!(kept["api_key"], json!("sk-own-secret"));
        assert_eq!(kept["nested"][0]["token"], json!("own-token"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn errors_never_echo_the_rejected_name_or_a_secret() {
        let home = temp_home("no-secret-error");
        let binder = ProfileBinder::new(home.clone());
        let secret = "sk-very-secret-value";
        for error in [
            binder.resolve(Some("Bad Name")).unwrap_err(),
            binder.resolve(Some(secret)).unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(!message.contains(secret), "error leaked a value: {message}");
            assert!(!message.contains("C:"), "error leaked a path: {message}");
            assert!(!message.contains('/'), "error leaked a path: {message}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
