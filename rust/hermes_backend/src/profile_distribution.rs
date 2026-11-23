//! F8-profile-distribution — pure, injected-facts ports of the decisions that
//! surround sharing a Hermes profile as a git distribution.
//!
//! Every input lives in [`DistributionFacts`]: the source string, the manifest's
//! version requirement, the current Hermes version, a single relative path under
//! evaluation (with the answers of the pure `profiles.py` privacy predicates
//! injected alongside it), the user-owned exclusion set, the allowlist shape and
//! the `.env` requirements. There is no filesystem access, no git/network call,
//! no clock read and no environment lookup anywhere in this module.
//!
//! # What is ported, from where
//!
//! * `hermes_cli/profile_distribution.py::_looks_like_git_url` — source-kind
//!   verdict ([`looks_like_git_url`]) and `_GITHUB_SHORTHAND_RE`.
//! * `hermes_cli/profile_distribution.py::_parse_semver` and
//!   `check_hermes_requires` — version parsing and the bare-version-means-`>=`
//!   compatibility verdict ([`parse_semver`], [`hermes_requires_verdict`]).
//! * `hermes_cli/profile_distribution.py::_is_installer_owned_path` — which
//!   paths a distribution never writes ([`is_installer_owned_path`]).
//! * `hermes_cli/profile_distribution.py::_owned_entries` — the per-entry
//!   include/exclude decision for legacy and explicit-allowlist manifests
//!   ([`owned_entry_included`]).
//! * `hermes_cli/profile_distribution.py::_merges_per_root` — merge-vs-replace
//!   for an owned root ([`merges_per_root`]).
//! * `hermes_cli/profile_distribution.py::_env_template_from_manifest` — the
//!   secret-free `.env.template` body generated from `env_requirements`
//!   ([`env_template`]).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * All git staging/clone, symlink guards, `shutil`/`os` writes, cron-store
//!   merging and manifest YAML I/O stay Python-owned. `os`/fs answers
//!   (`src.is_dir()`, `src.exists()`, `_is_container`) and the credential-path
//!   classification (`profile_path_is_private`,
//!   `profile_path_contains_private_store`) are injected facts, so no credential
//!   path table or secret value is carried into this crate.
//! * The GitHub shorthand regex uses Unicode `\\w`; the port accepts ASCII word
//!   characters only. Python `int()` also accepts underscores inside numeric
//!   parts; [`parse_semver`] does not. Neither difference is reachable from the
//!   recorded distribution manifests.

/// Manifest filename (`hermes_cli.profile_distribution.MANIFEST_FILENAME`).
pub const MANIFEST_FILENAME: &str = "distribution.yaml";
/// `.env.template` is installed as this file, never over a real `.env`.
pub const ENV_TEMPLATE_FILENAME: &str = ".env.template";
pub const ENV_EXAMPLE_FILENAME: &str = ".env.EXAMPLE";
/// `hermes_cli.profile_distribution.DEFAULT_DIST_OWNED`.
pub const DEFAULT_DIST_OWNED: [&str; 6] = [
    "SOUL.md",
    "config.yaml",
    "mcp.json",
    "skills",
    "cron",
    MANIFEST_FILENAME,
];
/// `hermes_cli.profile_distribution._CRON_STORE_REL` — the one runtime cron store.
pub const CRON_STORE_REL: [&str; 2] = ["cron", "jobs.json"];

/// One `env_requires` entry, scrubbed to the fields `.env.template` generation
/// reads. `default` is an opaque injected string, never a live secret.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvRequirementFact {
    pub name: String,
    pub description: String,
    pub required: bool,
    pub default: Option<String>,
}

/// All inputs to a distribution decision, supplied by the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DistributionFacts {
    /// Raw distribution source (git URL or local directory).
    pub source: String,
    /// Manifest `hermes_requires` spec (`""` = no requirement).
    pub hermes_requires: String,
    /// Injected `get_version_info().base_version`.
    pub current_version: String,
    /// Relative path under evaluation, already split/normalized.
    pub path_parts: Vec<String>,
    /// Injected `profile_path_is_private(path_parts)` answer.
    pub path_is_private: bool,
    /// Injected `profile_path_contains_private_store(path_parts)` answer.
    pub path_contains_private_store: bool,
    /// Injected `src.is_dir()` answer.
    pub path_is_dir: bool,
    /// Injected `_is_container(src, path_parts)` answer.
    pub path_is_container: bool,
    /// Injected `USER_OWNED_EXCLUDE` root names.
    pub user_owned_exclude: Vec<String>,
    /// Whether the manifest declares a non-empty normalized `distribution_owned`
    /// allowlist (explicit mode) rather than using the legacy whole-payload mode.
    pub distribution_owned_present: bool,
    /// Injected `src.exists()` answer for an explicit-allowlist entry.
    pub entry_present: bool,
    /// Manifest `env_requires`, in declaration order.
    pub env_requires: Vec<EnvRequirementFact>,
}

/// Verdict of `check_hermes_requires`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistributionVerdict {
    /// Empty spec — Python returns immediately.
    NotRequired,
    /// The comparison held.
    Satisfied,
    /// The comparison failed — Python raises `DistributionError`.
    Unsatisfied,
    /// A version string could not be parsed — Python raises `DistributionError`.
    UnparseableVersion,
}

impl DistributionVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Satisfied => "satisfied",
            Self::Unsatisfied => "unsatisfied",
            Self::UnparseableVersion => "unparseable_version",
        }
    }
}

/// The six operators in `_VERSION_OPS`, in `_VERSION_OP_RE` alternation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionOp {
    Ge,
    Le,
    Eq,
    Ne,
    Gt,
    Lt,
}

impl VersionOp {
    /// `_VERSION_OP_RE.match(spec)` plus its bare-version `>=` fallback.
    fn parse(spec: &str) -> (Self, &str) {
        for (token, op) in [
            (">=", Self::Ge),
            ("<=", Self::Le),
            ("==", Self::Eq),
            ("!=", Self::Ne),
            (">", Self::Gt),
            ("<", Self::Lt),
        ] {
            if let Some(rest) = spec.strip_prefix(token) {
                let rest = rest.trim();
                if !rest.is_empty() {
                    return (op, rest);
                }
            }
        }
        (Self::Ge, spec)
    }

    fn satisfied(self, current: (i64, i64, i64), target: (i64, i64, i64)) -> bool {
        match self {
            Self::Ge => current >= target,
            Self::Le => current <= target,
            Self::Eq => current == target,
            Self::Ne => current != target,
            Self::Gt => current > target,
            Self::Lt => current < target,
        }
    }

    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ge => ">=",
            Self::Le => "<=",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Gt => ">",
            Self::Lt => "<",
        }
    }
}

/// `hermes_cli.profile_distribution._looks_like_git_url`: any http(s) URL is a
/// git repo; shorthand `github.com/<owner>/<repo>[/]` is accepted too.
pub fn looks_like_git_url(facts: &DistributionFacts) -> bool {
    let source = facts.source.trim();
    source.ends_with(".git")
        || source.starts_with("git@")
        || source.starts_with("ssh://")
        || source.starts_with("git://")
        || source.starts_with("http://")
        || source.starts_with("https://")
        || github_shorthand(source)
}

/// `_GITHUB_SHORTHAND_RE` without a regex dependency: two `[\w.-]+` segments,
/// an optional trailing slash, nothing else. `\\w` is approximated as ASCII.
fn github_shorthand(source: &str) -> bool {
    let rest = match source.strip_prefix("github.com/") {
        Some(rest) => rest,
        None => return false,
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (owner, repo) = match rest.split_once('/') {
        Some(segments) => segments,
        None => return false,
    };
    !owner.is_empty() && !repo.is_empty() && is_repo_segment(owner) && is_repo_segment(repo)
}

fn is_repo_segment(segment: &str) -> bool {
    segment
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-')
}

/// `_parse_semver`: `major.minor.patch`, with pre-release/build metadata and a
/// leading `v` stripped, missing components defaulted to zero. `None` is the
/// port's equivalent of Python's `DistributionError`.
pub fn parse_semver(value: &str) -> Option<(i64, i64, i64)> {
    let stripped = value.trim().trim_start_matches('v');
    let head = stripped.split(['-', '+']).next()?;
    let mut parts: Vec<&str> = head.split('.').collect();
    while parts.len() < 3 {
        parts.push("0");
    }
    Some((py_int(parts[0])?, py_int(parts[1])?, py_int(parts[2])?))
}

/// Python `int()` on a version component: trim surrounding whitespace, accept
/// one optional sign. Underscores inside digits are not supported.
fn py_int(part: &str) -> Option<i64> {
    let part = part.trim();
    let part = part.strip_prefix('+').unwrap_or(part);
    if part.is_empty() {
        return None;
    }
    part.parse::<i64>().ok()
}

/// `check_hermes_requires` as a pure verdict: a bare version means `>=`.
pub fn hermes_requires_verdict(facts: &DistributionFacts) -> DistributionVerdict {
    let spec = facts.hermes_requires.trim();
    if spec.is_empty() {
        return DistributionVerdict::NotRequired;
    }
    let (op, target) = VersionOp::parse(spec);
    let current = match parse_semver(&facts.current_version) {
        Some(parsed) => parsed,
        None => return DistributionVerdict::UnparseableVersion,
    };
    let target = match parse_semver(target) {
        Some(parsed) => parsed,
        None => return DistributionVerdict::UnparseableVersion,
    };
    if op.satisfied(current, target) {
        DistributionVerdict::Satisfied
    } else {
        DistributionVerdict::Unsatisfied
    }
}

/// `_is_installer_owned_path`: credential stores (injected answer) and runtime
/// state nested under distribution-owned roots are never written.
pub fn is_installer_owned_path(facts: &DistributionFacts) -> bool {
    if facts.path_is_private {
        return true;
    }
    let parts = &facts.path_parts;
    if parts.len() < 2 {
        return false;
    }
    if parts[0] == "cron" {
        return parts[1] != CRON_STORE_REL[1];
    }
    parts[0] == "skills" && parts.len() == 2 && parts[1].starts_with('.')
}

/// The per-entry decision of `_owned_entries`: a user-owned root is excluded,
/// installer-owned paths are excluded, and explicit-allowlist entries must exist.
pub fn owned_entry_included(facts: &DistributionFacts) -> bool {
    if facts.distribution_owned_present && !facts.entry_present {
        return false;
    }
    let root = facts.path_parts.first().map_or("", String::as_str);
    if facts
        .user_owned_exclude
        .iter()
        .any(|excluded| excluded == root)
    {
        return false;
    }
    !is_installer_owned_path(facts)
}

/// `_merges_per_root`: top-level owned dirs, category containers and ancestors
/// of credential stores merge per authored root; everything else is replaced.
pub fn merges_per_root(facts: &DistributionFacts) -> bool {
    facts.path_is_dir
        && (facts.path_parts.len() == 1
            || facts.path_is_container
            || facts.path_contains_private_store)
}

/// `_env_template_from_manifest`: a secret-free `.env.template` body. Required
/// variables are live lines; optional ones are commented out.
pub fn env_template(facts: &DistributionFacts) -> String {
    let mut lines = vec![
        "# Environment variables required by this Hermes distribution.".to_string(),
        "# Copy to `.env` and fill in your own values before running.".to_string(),
        String::new(),
    ];
    for req in &facts.env_requires {
        if !req.description.is_empty() {
            lines.push(format!("# {}", req.description));
        }
        let default = req.default.as_deref().unwrap_or("");
        if req.required {
            lines.push("# (required)".to_string());
            lines.push(format!("{}={}", req.name, default));
        } else {
            lines.push("# (optional)".to_string());
            lines.push(format!("# {}={}", req.name, default));
        }
        lines.push(String::new());
    }
    format!("{}\n", lines.join("\n").trim_end())
}
