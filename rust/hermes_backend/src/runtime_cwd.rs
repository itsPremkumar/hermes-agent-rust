//! F8 runtime-cwd — pure working-directory resolution and guard decisions.
//!
//! Source of truth: `agent/runtime_cwd.py`. That module is the single reader of
//! the transport that carries `terminal.cwd` into a turn. Most of it is
//! deliberately side-effectful (a `ContextVar`, `os.getcwd()`, `Path.is_dir()`,
//! `Path.resolve()`); this crate ports only the *decisions* those observations
//! feed, with every observation supplied as an injected [`CwdFacts`] value.
//! No filesystem, environment, clock, network or process state is read here.
//!
//! Honest mapping to the real helpers:
//! * [`declared_session_cwd`] mirrors `scoped_session_cwd()` (`_UNSET` → `""`,
//!   otherwise `str(value).strip()`) and the `(cwd or "").strip()` normalization
//!   performed by `set_session_cwd`.
//! * [`scoped_terminal_cwd`] mirrors the `scope_terminal_cwd().strip()` applied
//!   inside `_resolve_configured_cwd`; the scope itself (per-profile terminal
//!   environment or the process-environment fallback) is injected, never read.
//! * [`resolve_configured_cwd_verdict`] mirrors the full source order of
//!   `_resolve_configured_cwd`: a session override first (validated as a real
//!   directory by the injected `session_dir_exists`), a set-but-missing override
//!   that is final only when `override_is_final`, then `TERMINAL_CWD` validated
//!   the same way, then no configured directory at all.
//! * [`agent_cwd_verdict`] / [`agent_cwd_path`] mirror `resolve_agent_cwd()`:
//!   the configured directory, else the injected launch directory.
//! * [`context_cwd_verdict`] / [`context_cwd_path`] mirror
//!   `resolve_context_cwd()`: the configured directory with a final override,
//!   or no directory (the caller then falls back to the launch dir itself).
//! * [`install_tree_verdict`] / [`is_install_tree`] mirror `_is_install_tree`:
//!   the resolved path is the package root or sits inside it. Both `resolve()`
//!   results are injected as component lists, so no path is statted here.
//!
//! The mutating helpers (`set_session_cwd`, `clear_session_cwd`,
//! `reset_session_cwd`) are context-state changes and are intentionally not
//! ported. Fixtures: `migration/gen_runtime_cwd_fixtures.py`; replay:
//! `rust/hermes_backend/tests/runtime_cwd_parity.rs`.

#![forbid(unsafe_code)]

/// Every observation the cwd decisions need. Path values are component lists
/// (the real `Path.parts` after `expanduser()` / `resolve()`), so containment
/// and equality stay byte-exact without a path library or filesystem access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdFacts {
    /// Whether the session ContextVar still holds the `_UNSET` sentinel.
    pub session_cwd_unset: bool,
    /// Declared session cwd before `str(value).strip()` (injected).
    pub session_cwd_raw: String,
    /// Injected `Path.is_dir()` answer for the trimmed session override.
    pub session_dir_exists: bool,
    /// `Path(raw).expanduser().parts` for the session override when it exists.
    pub session_dir_parts: Vec<String>,
    /// Injected `scope_terminal_cwd()` answer (already profile-scoped).
    pub terminal_cwd_raw: String,
    /// Injected `Path.is_dir()` answer for the trimmed `TERMINAL_CWD`.
    pub terminal_dir_exists: bool,
    /// `Path(raw).expanduser().parts` for `TERMINAL_CWD` when it exists.
    pub terminal_dir_parts: Vec<String>,
    /// Injected `Path(os.getcwd()).parts` used by `resolve_agent_cwd`.
    pub launch_dir_parts: Vec<String>,
    /// Injected `p.resolve().parts` handed to `_is_install_tree`.
    pub resolved_path_parts: Vec<String>,
    /// Injected `_PACKAGE_ROOT.parts` (the checkout root).
    pub package_root_parts: Vec<String>,
}

/// Stable names for every real outcome. The first group is the resolution
/// source of `_resolve_configured_cwd` / its two public callers; `LaunchDir` is
/// the `resolve_agent_cwd` fallback; the last two are the install-tree guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CwdVerdict {
    SessionOverride,
    SessionOverrideMissingFinal,
    TerminalCwd,
    Unresolved,
    LaunchDir,
    InstallTree,
    OutsideInstallTree,
}

impl CwdVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionOverride => "session_override",
            Self::SessionOverrideMissingFinal => "session_override_missing_final",
            Self::TerminalCwd => "terminal_cwd",
            Self::Unresolved => "unresolved",
            Self::LaunchDir => "launch_dir",
            Self::InstallTree => "install_tree",
            Self::OutsideInstallTree => "outside_install_tree",
        }
    }

    /// True when an actual configured directory was selected (not a fallback
    /// and not a "no directory" / guard outcome).
    pub fn is_configured(self) -> bool {
        matches!(self, Self::SessionOverride | Self::TerminalCwd)
    }
}

/// `scoped_session_cwd()` plus the `(cwd or "").strip()` normalization that
/// `set_session_cwd` performs when it pins the ContextVar.
pub fn declared_session_cwd(facts: &CwdFacts) -> String {
    if facts.session_cwd_unset {
        return String::new();
    }
    facts.session_cwd_raw.trim().to_string()
}

/// The `scope_terminal_cwd().strip()` applied by `_resolve_configured_cwd`.
/// The scope binding itself is an injected fact, never read from the process.
pub fn scoped_terminal_cwd(facts: &CwdFacts) -> String {
    facts.terminal_cwd_raw.trim().to_string()
}

/// Pure port of `_resolve_configured_cwd`'s decision, in source order: session
/// override, then `TERMINAL_CWD`, then nothing. A set-but-missing override is
/// only final when `override_is_final`; a launch-artifact caller may skip the
/// override while still honoring the active profile's `TERMINAL_CWD`.
pub fn resolve_configured_cwd_verdict(
    facts: &CwdFacts,
    override_is_final: bool,
    include_session_override: bool,
) -> CwdVerdict {
    if include_session_override {
        let declared = declared_session_cwd(facts);
        if !declared.is_empty() {
            if facts.session_dir_exists {
                return CwdVerdict::SessionOverride;
            }
            if override_is_final {
                return CwdVerdict::SessionOverrideMissingFinal;
            }
        }
    }
    if !scoped_terminal_cwd(facts).is_empty() && facts.terminal_dir_exists {
        return CwdVerdict::TerminalCwd;
    }
    CwdVerdict::Unresolved
}

/// `_resolve_configured_cwd(override_is_final=False, ...)` as used by
/// `resolve_agent_cwd`: an existing session override or `TERMINAL_CWD` wins,
/// a missing override is not final.
pub fn configured_cwd_verdict(facts: &CwdFacts) -> CwdVerdict {
    resolve_configured_cwd_verdict(facts, false, true)
}

/// The configured path components, or `None` when no configured directory was
/// resolved. Mirrors the `Path | None` returned by `_resolve_configured_cwd`.
pub fn configured_cwd_path(facts: &CwdFacts) -> Option<&[String]> {
    match configured_cwd_verdict(facts) {
        CwdVerdict::SessionOverride => Some(&facts.session_dir_parts),
        CwdVerdict::TerminalCwd => Some(&facts.terminal_dir_parts),
        _ => None,
    }
}

/// `resolve_agent_cwd()`: configured cwd, else the launch directory. The
/// `os.getcwd()` `OSError` on a deleted cwd is a side effect and stays with the
/// Python caller; only the injected fallback path is reported here.
pub fn agent_cwd_verdict(facts: &CwdFacts) -> CwdVerdict {
    match configured_cwd_verdict(facts) {
        CwdVerdict::Unresolved => CwdVerdict::LaunchDir,
        other => other,
    }
}

/// Same decision as [`agent_cwd_verdict`], returning the selected components.
pub fn agent_cwd_path(facts: &CwdFacts) -> &[String] {
    match configured_cwd_verdict(facts) {
        CwdVerdict::SessionOverride => &facts.session_dir_parts,
        CwdVerdict::TerminalCwd => &facts.terminal_dir_parts,
        _ => &facts.launch_dir_parts,
    }
}

/// `resolve_context_cwd(*, include_session_override)`: the override is final,
/// so a set-but-missing session cwd yields no configured directory (the caller
/// then falls back to the launch dir under its own policy).
pub fn context_cwd_verdict(facts: &CwdFacts, include_session_override: bool) -> CwdVerdict {
    resolve_configured_cwd_verdict(facts, true, include_session_override)
}

/// Same decision as [`context_cwd_verdict`], returning `None` when there is no
/// configured directory. An existing configured path is honored verbatim —
/// including the Hermes source tree, which is a legitimate workspace.
pub fn context_cwd_path(facts: &CwdFacts, include_session_override: bool) -> Option<&[String]> {
    match context_cwd_verdict(facts, include_session_override) {
        CwdVerdict::SessionOverride => Some(&facts.session_dir_parts),
        CwdVerdict::TerminalCwd => Some(&facts.terminal_dir_parts),
        _ => None,
    }
}

/// Pure port of `_is_install_tree`: `p == _PACKAGE_ROOT or _PACKAGE_ROOT in
/// p.parents`. Both resolved paths are injected component lists; containment is
/// a prefix test, so a sibling sharing a string prefix (`/srv/hermes-old`) is
/// correctly outside while the root and its descendants are inside.
pub fn install_tree_verdict(facts: &CwdFacts) -> CwdVerdict {
    let root = &facts.package_root_parts;
    let path = &facts.resolved_path_parts;
    let inside = !root.is_empty()
        && path.len() >= root.len()
        && path
            .iter()
            .zip(root)
            .all(|(part, root_part)| part == root_part);
    if inside {
        CwdVerdict::InstallTree
    } else {
        CwdVerdict::OutsideInstallTree
    }
}

/// Boolean form of [`install_tree_verdict`] for guard call sites.
pub fn is_install_tree(facts: &CwdFacts) -> bool {
    install_tree_verdict(facts) == CwdVerdict::InstallTree
}
