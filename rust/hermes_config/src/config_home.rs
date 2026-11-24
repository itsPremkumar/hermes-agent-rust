//! F1 config-home **pure helpers**: home-path derivation and storage-validation
//! decisions over injected facts only.
//!
//! Rust port of the decision cores of `hermes_cli/config_home.py`:
//!
//! * [`directory_links`] — the pure core of `_directory_links`: the symlink
//!   components of a path in root→leaf order. The only fs call in Python
//!   (`Path.is_symlink`) becomes an injected set of path strings.
//! * [`operator_owned_links`] — direct port of `_operator_owned_links`: a link is
//!   operator-owned only when it *is* the home or lives *under* it. Aliased parents
//!   above the home (`/tmp` → `/private/tmp`, `/var` → `/private/var`) are excluded
//!   because they say nothing about who owns the home's permissions.
//! * [`would_secure_directory`] / [`unavailable_link`] / [`ensure_directory_verdict`]
//!   — the pure gates around the impure `_ensure_directory`: the fail-closed refusal
//!   on an unavailable symlink/mount, then the `secure && !operator_owned` decision.
//! * [`required_subdirs`] — the managed/unmanaged skeleton derivation inside
//!   `initialize_home` (`("cron", "sessions", "logs", "memories")` when managed,
//!   else the injected `subdirs`), plus the create/secure/umask/SOUL decisions
//!   composed by [`home_verdict`].
//! * [`config_load_issue_verdict`] — the `isinstance(exc, (HomeInitializationError,
//!   OSError))` classification of `config_load_issue`, driven by an injected
//!   exception *kind* (a Python type name) and message.
//!
//! No filesystem, process environment, clock, network or real secrets are touched.
//! In particular, no home path is hardcoded (HX001): every path in [`HomeFacts`] is
//! supplied by the caller. The impure wrappers (`_ensure_directory`,
//! `initialize_home`) are intentionally not ported — they create directories,
//! chmod and change the umask.
//! Fixtures: `migration/fixtures/config_home.json` (generator
//! `migration/gen_config_home_fixtures.py`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Every external fact the home decisions read, supplied by the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeFacts {
    /// Directory `_ensure_directory` is asked to initialize.
    pub path: String,
    /// Home root that bounds the operator-owned symlink set.
    pub home: String,
    /// Injected `initialize_home(subdirs)` names (unused when managed).
    pub subdirs: Vec<String>,
    /// Injected `is_managed()` result.
    pub managed: bool,
    /// Injected `create` argument of `_ensure_directory`.
    pub create: bool,
    /// Injected `secure` argument of `_ensure_directory`.
    pub secure: bool,
    /// Canonical paths that `Path.is_symlink()` would answer true for.
    pub symlinks: BTreeSet<String>,
    /// Canonical paths that `Path.is_dir()` would answer true for.
    pub available_dirs: BTreeSet<String>,
    /// Python exception type name passed to `config_load_issue`.
    pub exception_kind: String,
    /// Placeholder message on that exception (never a real error or secret).
    pub exception_message: String,
}

/// Pure outcome of `_ensure_directory`'s validation gates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnsureVerdict {
    /// Symlink components of `path`, root→leaf.
    pub links: Vec<String>,
    /// The subset of `links` at or under the home.
    pub operator_owned_links: Vec<String>,
    /// First symlink whose target is unavailable (fail-closed), if any.
    pub unavailable_link: Option<String>,
    /// Whether `_secure_dir(path)` would be called.
    pub would_secure: bool,
    /// Whether `make_user_dir(path, ...)` would be called.
    pub would_create: bool,
    /// Whether `create=false` hit a missing required directory.
    pub missing_required_dir: bool,
    /// Whether the real helper would raise `HomeInitializationError`.
    pub failed: bool,
    /// `""`, `"unavailable_link"` or `"missing_required_dir"`.
    pub failure: String,
}

/// The `ConfigIssue` `config_load_issue` would emit, made value-based.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IssueVerdict {
    pub severity: String,
    pub message: String,
    pub hint: String,
    pub is_storage: bool,
}

/// Composed `initialize_home` skeleton + config-load classification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeVerdict {
    /// `("cron", "sessions", "logs", "memories")` when managed, else `subdirs`.
    pub required_subdirs: Vec<String>,
    pub managed: bool,
    pub home_create: bool,
    pub home_secure: bool,
    pub subdir_create: bool,
    pub subdir_secure: bool,
    pub curator_created: bool,
    pub curator_secured: bool,
    pub umask_0007_set: bool,
    pub ensures_default_soul_md: bool,
    pub issue: IssueVerdict,
}

/// Canonical (platform-independent) spelling of an injected path string.
fn canonical(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let trimmed = replaced.trim_end_matches('/');
    if trimmed.is_empty() && replaced.starts_with('/') {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `(*reversed(path.parents), path)` in canonical form, root→leaf.
fn ordered_components(path: &str) -> Vec<String> {
    let path = canonical(path);
    if path == "/" {
        return vec![path];
    }
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let absolute = path.starts_with('/');
    let mut ordered = Vec::with_capacity(parts.len() + 1);
    if absolute {
        ordered.push("/".to_string());
    }
    for index in 1..parts.len() {
        let joined = parts[..index].join("/");
        ordered.push(if absolute {
            format!("/{joined}")
        } else {
            joined
        });
    }
    ordered.push(path);
    ordered
}

/// True when `home` is a *proper* ancestor of `link` (Python `home in link.parents`).
fn proper_ancestor(home: &str, link: &str) -> bool {
    let home = canonical(home);
    let link = canonical(link);
    if home == link || home.starts_with('/') != link.starts_with('/') {
        return false;
    }
    let home_parts: Vec<&str> = home.split('/').filter(|part| !part.is_empty()).collect();
    let link_parts: Vec<&str> = link.split('/').filter(|part| !part.is_empty()).collect();
    home_parts.len() < link_parts.len() && link_parts.starts_with(&home_parts)
}

/// Port of `hermes_cli.config_home._directory_links` with `is_symlink` injected.
pub fn directory_links(path: &str, symlinks: &BTreeSet<String>) -> Vec<String> {
    ordered_components(path)
        .into_iter()
        .filter(|part| symlinks.contains(&canonical(part)))
        .collect()
}

/// Port of `hermes_cli.config_home._operator_owned_links`.
pub fn operator_owned_links(links: &[String], home: &str) -> Vec<String> {
    links
        .iter()
        .filter(|link| canonical(link) == canonical(home) || proper_ancestor(home, link))
        .cloned()
        .collect()
}

/// The first symlink in `links` whose mount/target is unavailable, if any —
/// the fail-closed `if not link.is_dir(): raise FileNotFoundError` gate in
/// `_ensure_directory`, with `is_dir` injected.
pub fn unavailable_link(links: &[String], available_dirs: &BTreeSet<String>) -> Option<String> {
    links
        .iter()
        .find(|link| !available_dirs.contains(&canonical(link)))
        .cloned()
}

/// The pure `secure and not _operator_owned_links(links, home)` gate in
/// `_ensure_directory`.
pub fn would_secure_directory(secure: bool, links: &[String], home: &str) -> bool {
    secure && operator_owned_links(links, home).is_empty()
}

/// Compose the `_ensure_directory` gates in Python's exact order: an unavailable
/// link refuses before create/secure; a missing directory refuses before secure.
pub fn ensure_directory_verdict(facts: &HomeFacts) -> EnsureVerdict {
    let links = directory_links(&facts.path, &facts.symlinks);
    let owned = operator_owned_links(&links, &facts.home);
    if let Some(link) = unavailable_link(&links, &facts.available_dirs) {
        return EnsureVerdict {
            links,
            operator_owned_links: owned,
            unavailable_link: Some(link),
            failed: true,
            failure: "unavailable_link".to_string(),
            ..EnsureVerdict::default()
        };
    }
    if !facts.create && !facts.available_dirs.contains(&canonical(&facts.path)) {
        return EnsureVerdict {
            links,
            operator_owned_links: owned,
            missing_required_dir: true,
            failed: true,
            failure: "missing_required_dir".to_string(),
            ..EnsureVerdict::default()
        };
    }
    EnsureVerdict {
        links: links.clone(),
        operator_owned_links: owned,
        would_create: facts.create,
        would_secure: would_secure_directory(facts.secure, &links, &facts.home),
        ..EnsureVerdict::default()
    }
}

/// The `required = ("cron", "sessions", "logs", "memories") if managed else subdirs`
/// derivation in `initialize_home`, in the real tuple's order.
pub fn required_subdirs(managed: bool, subdirs: &[String]) -> Vec<String> {
    if managed {
        ["cron", "sessions", "logs", "memories"]
            .iter()
            .map(|name| (*name).to_string())
            .collect()
    } else {
        subdirs.to_vec()
    }
}

/// Name-based mirror of `isinstance(exc, (HomeInitializationError, OSError))` for
/// the exception kinds representable in fixtures (the common `OSError` subclasses).
fn is_storage_exception(kind: &str) -> bool {
    matches!(
        kind,
        "HomeInitializationError"
            | "OSError"
            | "EnvironmentError"
            | "IOError"
            | "WindowsError"
            | "FileNotFoundError"
            | "PermissionError"
            | "FileExistsError"
            | "NotADirectoryError"
            | "IsADirectoryError"
            | "BlockingIOError"
            | "ChildProcessError"
            | "ConnectionError"
            | "BrokenPipeError"
            | "ConnectionAbortedError"
            | "ConnectionRefusedError"
            | "ConnectionResetError"
            | "InterruptedError"
            | "ProcessLookupError"
            | "TimeoutError"
    )
}

/// Port of `hermes_cli.config_home.config_load_issue`'s classification: storage
/// failures become a "Hermes storage is unavailable" issue; everything else the
/// generic "Could not load config.yaml" issue. A new `ConfigIssue` is always
/// `severity="error"` in that helper.
pub fn config_load_issue_verdict(exc_kind: &str, message: &str) -> IssueVerdict {
    let is_storage = is_storage_exception(exc_kind);
    let (message, hint) = if is_storage {
        (
            format!("Hermes storage is unavailable: {message}"),
            "Check the reported path, link target, mount and permissions; keep config.yaml unchanged.".to_string(),
        )
    } else {
        (
            "Could not load config.yaml".to_string(),
            "Run 'hermes setup' to create a valid config".to_string(),
        )
    };
    IssueVerdict {
        severity: "error".to_string(),
        message,
        hint,
        is_storage,
    }
}

/// Compose the `initialize_home` skeleton decisions and the load-issue classification.
pub fn home_verdict(facts: &HomeFacts) -> HomeVerdict {
    let managed = facts.managed;
    HomeVerdict {
        required_subdirs: required_subdirs(managed, &facts.subdirs),
        managed,
        home_create: !managed,
        home_secure: !managed,
        subdir_create: !managed,
        subdir_secure: !managed,
        curator_created: managed,
        curator_secured: false,
        umask_0007_set: managed,
        ensures_default_soul_md: true,
        issue: config_load_issue_verdict(&facts.exception_kind, &facts.exception_message),
    }
}
