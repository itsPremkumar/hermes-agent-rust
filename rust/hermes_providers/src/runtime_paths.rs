//! Pure runtime-path derivation / normalization decisions.
//!
//! Ported from the real Python source of truth behind the frozen
//! `hermes_cli/runtime_paths.py` facade: `pm.environments` (where that facade
//! re-exports from) and `hermes_constants::_hermes_root_of`. These are the
//! path decisions a launcher makes from *injected* home/root facts. Everything
//! here works on strings: no filesystem, environment, clock or network access,
//! and no hardcoded `~/.hermes` (HX001). Byte-parity fixtures live in
//! `migration/fixtures/runtime_paths.json`.
//!
//! ## Injected facts (the caller owns the impure seams)
//!
//! * [`PathFacts::native_home`] — the platform default Hermes home (normally
//!   `hermes_constants._get_platform_default_hermes_home()`; HX001 forbids
//!   reconstructing it here).
//! * [`PathFacts::home_override`] — the already-expanded effective home path,
//!   i.e. `get_hermes_home_override()` when set, else `HERMES_HOME`, else none.
//! * [`PathFacts::install_home_root`] — `pm.environments.dependency_home_root()`.
//! * [`PathFacts::install_key`] — `pm.environments.install_key(project_root)`,
//!   a 16-hex-char sha256 prefix. Hashing is deliberately NOT ported: it would
//!   need a new dependency or an unverifiable hand-rolled SHA-256, so the key
//!   is injected exactly as `EndpointFacts::nous_inference_override` injects
//!   the one impure env seam in `endpoint_resolve`.
//! * [`PathFacts::python_version`] — the version `site_packages` would read
//!   from `pyvenv.cfg` / `sys.version_info` on POSIX (unused on Windows).
//!
//! ## PARTIAL by design (not ported, because it is not pure)
//!
//! `activation_environment`, `selected_venv`, `committed_venv`, `store_root`,
//! `base_venv`, `owning_home_root`, `project_venv_dir` and `install_key` all
//! read files, the environment, a lock or the clock in Python. Only their
//! pure derivation/normalization seams are ported here; no filesystem-shaped
//! API is fabricated for them.

/// Platform whose `pathlib` lexical rules the injected strings follow.
///
/// Only affects the separator (`\` vs `/`) and the venv layout decision; no
/// host fact is read here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Platform {
    Windows,
    #[default]
    Posix,
}

impl Platform {
    /// Parse the fixture's platform tag.
    pub fn from_tag(tag: &str) -> Self {
        if tag.eq_ignore_ascii_case("win32") || tag.eq_ignore_ascii_case("windows") {
            Platform::Windows
        } else {
            Platform::Posix
        }
    }

    fn separator(self) -> char {
        match self {
            Platform::Windows => '\\',
            Platform::Posix => '/',
        }
    }
}

/// All injected facts the pure path decisions need. Nothing here is read from
/// the host; the caller binds the owning profile/home scope before filling it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathFacts {
    pub platform: Platform,
    /// `LOCALAPPDATA`. Only used on Windows; empty falls back to the user home.
    pub local_appdata: Option<String>,
    /// The user's home directory (injected, never `Path.home()` here).
    pub user_home: String,
    /// `HERMES_DATA_DIR_SUFFIX`, usually empty.
    pub data_dir_suffix: String,
    /// Injected platform default Hermes home (already resolved).
    pub native_home: String,
    /// Injected effective home path (already expanded), if any.
    pub home_override: Option<String>,
    /// Injected `dependency_home_root()` result.
    pub install_home_root: String,
    /// Injected `install_key(project_root)` result (16 hex chars).
    pub install_key: String,
    /// Injected venv path for the venv-layout helpers.
    pub venv: String,
    /// Injected interpreter version for POSIX `site_packages`.
    pub python_version: (u32, u32),
}

impl PathFacts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    pub fn with_venv(mut self, venv: impl Into<String>) -> Self {
        self.venv = venv.into();
        self
    }
}

/// The composed outcome of resolving a set of injected path facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathVerdict {
    pub platform_default_home: String,
    pub dependency_home_root: String,
    pub installs_root: String,
    pub install_state_dir: String,
    pub runtime_facts_path: String,
    pub activation_inputs_dir: String,
    pub venv_bin_dir: String,
    pub venv_python: String,
    pub site_packages: String,
}

// ---------------------------------------------------------------------------
// pathlib-shaped lexical helpers (no I/O; strings only)
// ---------------------------------------------------------------------------

/// `pathlib` lexical normalization: drop empty and `.` components, keep `..`,
/// emit the platform separator, and keep the drive/root anchor. Inputs are
/// already-resolved strings supplied by the caller, so `resolve()` is not
/// simulated here.
fn normalize(input: &str, platform: Platform) -> String {
    let win = platform == Platform::Windows;
    let bytes = input.as_bytes();
    let (anchor, rest) = if win {
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let rooted = bytes.get(2) == Some(&b'\\') || bytes.get(2) == Some(&b'/');
            if rooted {
                (format!("{}\\", &input[..2]), &input[3..])
            } else {
                (input[..2].to_string(), &input[2..])
            }
        } else if bytes.first() == Some(&b'\\') || bytes.first() == Some(&b'/') {
            ("\\".to_string(), input)
        } else {
            (String::new(), input)
        }
    } else if bytes.first() == Some(&b'/') {
        ("/".to_string(), input)
    } else {
        (String::new(), input)
    };

    let mut parts: Vec<&str> = Vec::new();
    for segment in rest.split(|c| c == '/' || (win && c == '\\')) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        parts.push(segment);
    }
    let joined = parts.join(if win { "\\" } else { "/" });
    format!("{anchor}{joined}")
}

/// `Path(base) / child`: an absolute child resets the base, a relative child
/// is appended. Both sides are normalized with [`normalize`] first.
fn join(base: &str, child: &str, platform: Platform) -> String {
    let child = normalize(child, platform);
    if child.is_empty() {
        return normalize(base, platform);
    }
    let absolute = match platform {
        Platform::Windows => child.starts_with('\\') || child.as_bytes().get(1) == Some(&b':'),
        Platform::Posix => child.starts_with('/'),
    };
    if absolute {
        return child;
    }
    let base = normalize(base, platform);
    if base.is_empty() {
        return child;
    }
    let sep = platform.separator();
    format!("{base}{sep}{child}")
}

/// Last component of an already-normalized path (`PurePath.name`).
fn last_component(path: &str, platform: Platform) -> String {
    let normalized = normalize(path, platform);
    normalized
        .rsplit(platform.separator())
        .next()
        .unwrap_or("")
        .to_string()
}

/// `PurePath.parent`, or `None` when there is no parent component.
fn parent_path(path: &str, platform: Platform) -> Option<String> {
    let normalized = normalize(path, platform);
    let index = normalized.rfind(platform.separator())?;
    if index == 0 {
        Some(normalized[..1].to_string())
    } else {
        Some(normalized[..index].to_string())
    }
}

// ---------------------------------------------------------------------------
// Ported pure helpers
// ---------------------------------------------------------------------------

/// `hermes_constants._platform_default_hermes_home`: the platform default home
/// from injected platform facts. The caller owns the HOME/LOCALAPPDATA reads.
pub fn platform_default_hermes_home(facts: &PathFacts) -> String {
    let suffix = format!("hermes{}", facts.data_dir_suffix);
    match facts.platform {
        Platform::Windows => {
            let appdata = facts.local_appdata.as_deref().unwrap_or("");
            let base = if appdata.trim().is_empty() {
                let local = join(&facts.user_home, "AppData", facts.platform);
                join(&local, "Local", facts.platform)
            } else {
                normalize(appdata, facts.platform)
            };
            join(&base, &suffix, facts.platform)
        }
        Platform::Posix => {
            let leaf = format!(".{suffix}");
            join(&facts.user_home, &leaf, facts.platform)
        }
    }
}

/// `hermes_constants._hermes_root_of`: native home, a custom root, or the
/// `<root>` above a `<root>/profiles/<name>` path. `env_path` is the already
/// resolved home path (or `None`); all comparisons are on injected strings.
pub fn hermes_root_of(native_home: &str, env_path: Option<&str>, platform: Platform) -> String {
    let Some(env_path) = env_path else {
        return normalize(native_home, platform);
    };
    let native = normalize(native_home, platform);
    let env = normalize(env_path, platform);
    if env == native || env.starts_with(&format!("{native}{}", platform.separator())) {
        return native;
    }
    if let Some(parent) = parent_path(&env, platform) {
        if last_component(&parent, platform) == "profiles" {
            return parent_path(&parent, platform).unwrap_or(parent);
        }
    }
    env
}

/// `pm.environments.dependency_home_root`: the injected effective home path
/// applied through the real `_hermes_root_of` decision.
pub fn dependency_home_root(facts: &PathFacts) -> String {
    hermes_root_of(
        &facts.native_home,
        facts.home_override.as_deref(),
        facts.platform,
    )
}

/// `pm.environments.installs_root`.
pub fn installs_root(facts: &PathFacts) -> String {
    join(&facts.install_home_root, "installs", facts.platform)
}

/// `pm.environments.install_state_dir` with the install key injected.
pub fn install_state_dir(facts: &PathFacts) -> String {
    join(&installs_root(facts), &facts.install_key, facts.platform)
}

/// `pm.environments.runtime_facts_path`.
pub fn runtime_facts_path(facts: &PathFacts) -> String {
    join(&install_state_dir(facts), "facts.json", facts.platform)
}

/// `pm.environments.activation_inputs_dir`.
pub fn activation_inputs_dir(facts: &PathFacts) -> String {
    join(&install_state_dir(facts), "inputs", facts.platform)
}

/// `pm.environments.venv_bin_dir` with `windows` injected (never `os.name`).
pub fn venv_bin_dir(venv: &str, platform: Platform) -> String {
    match platform {
        Platform::Windows => join(venv, "Scripts", platform),
        Platform::Posix => join(venv, "bin", platform),
    }
}

/// `pm.environments.venv_python` with `windows` injected.
pub fn venv_python(venv: &str, platform: Platform) -> String {
    let bin_dir = venv_bin_dir(venv, platform);
    let executable = if last_component(&bin_dir, platform) == "Scripts" {
        "python.exe"
    } else {
        "python"
    };
    join(&bin_dir, executable, platform)
}

/// `pm.environments.site_packages` with the version/version probe injected.
/// On Windows Python takes the fs-free `Lib/site-packages` branch; on POSIX
/// `venv_python_version(venv) or sys.version_info` becomes `python_version`.
pub fn site_packages(venv: &str, platform: Platform, python_version: (u32, u32)) -> String {
    match platform {
        Platform::Windows => join(venv, "Lib/site-packages", platform),
        Platform::Posix => {
            let leaf = format!(
                "lib/python{}.{}/site-packages",
                python_version.0, python_version.1
            );
            join(venv, &leaf, platform)
        }
    }
}

/// Compose every pure decision into one [`PathVerdict`].
pub fn resolve_paths(facts: &PathFacts) -> PathVerdict {
    PathVerdict {
        platform_default_home: platform_default_hermes_home(facts),
        dependency_home_root: dependency_home_root(facts),
        installs_root: installs_root(facts),
        install_state_dir: install_state_dir(facts),
        runtime_facts_path: runtime_facts_path(facts),
        activation_inputs_dir: activation_inputs_dir(facts),
        venv_bin_dir: venv_bin_dir(&facts.venv, facts.platform),
        venv_python: venv_python(&facts.venv, facts.platform),
        site_packages: site_packages(&facts.venv, facts.platform, facts.python_version),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_drops_redundant_segments_only() {
        assert_eq!(
            normalize("C:\\hh\\root\\.\\", Platform::Windows),
            "C:\\hh\\root"
        );
        assert_eq!(
            normalize("/hh/.venvs/build/", Platform::Posix),
            "/hh/.venvs/build"
        );
        assert_eq!(
            normalize("C:/hh/native", Platform::Windows),
            "C:\\hh\\native"
        );
    }

    #[test]
    fn absolute_child_resets_the_base() {
        assert_eq!(
            join("C:\\hh\\root", "D:\\other", Platform::Windows),
            "D:\\other"
        );
        assert_eq!(join("/hh/root", "/opt", Platform::Posix), "/opt");
    }

    #[test]
    fn verdict_composes_from_injected_facts_only() {
        let facts = PathFacts {
            platform: Platform::Windows,
            install_home_root: "C:\\hh\\root".to_string(),
            install_key: "0123456789abcdef".to_string(),
            venv: "C:\\hh\\venv".to_string(),
            ..PathFacts::new()
        };
        let verdict = resolve_paths(&facts);
        assert_eq!(
            verdict.runtime_facts_path,
            "C:\\hh\\root\\installs\\0123456789abcdef\\facts.json"
        );
        assert_eq!(verdict.venv_python, "C:\\hh\\venv\\Scripts\\python.exe");
    }
}
