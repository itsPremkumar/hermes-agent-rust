//! Pure Rust port of the F4 search-policy layer — eligibility, query-policy and
//! result-filter decisions over injected facts.
//!
//! The named source module `agent/search_policy.py` contains only the shared
//! `SEARCH_PRUNE_DIR_NAMES` frozenset. The real pure decision helpers live in
//! `tools/file_operations_search.py`, whose module docstring states that its
//! module-level helpers are I/O-free. Every helper below is a verbatim port of
//! one of those helpers (line citations included), with the host-dependent leaves
//! injected as facts:
//!
//! * [`SEARCH_PRUNE_DIR_NAMES`] / [`is_pruned_dir_name`] — `agent/search_policy.py:15-34`.
//! * [`macos_protected_search_exclusions`] — `_macos_protected_search_exclusions` (`:27-51`);
//!   cwd/home/platform are injected and paths are POSIX-normalized lexically (no fs access).
//! * [`posix_roots`] (`:499-502`), [`find_literal_path_expressions`] (`:505-513`),
//!   [`hidden_prune_expr`] (`:757-762`), [`prune_glob_args`] — `SearchMixin._search_prune_glob_args`
//!   (`:866-875`) with the shell-quoting leaf injected as pure single-quote escaping.
//! * [`split_tool_diagnostics`] (`:140-157`), [`omitted_diagnostic_count`] (`:188-190`),
//!   [`is_permission_only_error`] (`:193-200`), [`extract_unreadable_paths`] (`:203-217`),
//!   [`compact_unreadable_paths`] (`:220-223`), [`skipped_unreadable_warning`] (`:226-231`),
//!   [`split_find_output`] (`:293-306`), [`find_exit_verdict`] (`:309-343`),
//!   [`pattern_has_regex_newline`] (`:384-388`), [`is_line_oriented_newline_error`] (`:391-393`).
//!
//! `evaluate_search_policy` is the documented composition of those real helpers
//! (there is no Python function by that name); it exists solely to give the FFI
//! boundary one `SearchPolicyFacts` -> `SearchPolicyVerdict` call. Nothing here
//! duplicates the BM25 core in [`crate::tool_search`] or the schema validation in
//! [`crate::tool_search_validation`]. No env, fs, clock, network, lock, config or
//! LLM read; no new dependency.

use self::SearchPolicyKind::{Failed, Partial, Proceed, Prune};

/// Shared directory-pruning policy (`agent/search_policy.py:15-34`). The same
/// set is used by context discovery and broad search probes.
pub const SEARCH_PRUNE_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "venv",
    ".venv",
    "site-packages",
    "dist-packages",
    "vendor",
    "third_party",
    "build",
    "dist",
    "target",
    "out",
    "coverage",
    ".next",
    ".turbo",
    ".parcel-cache",
    ".nuxt",
    ".svelte-kit",
    ".archive",
    "__pycache__",
    ".cache",
    ".Trash",
    ".tox",
    ".nox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".npm",
    ".yarn",
    ".pnpm-store",
    ".gradle",
    ".m2",
    ".nuget",
    "backups",
    "backup",
    ".backups",
];

/// macOS TCC-protected home dirs (`file_operations_search.py:22-24`).
const PROTECTED_DIRS: [&str; 7] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library",
    "Movies",
    "Music",
    "Pictures",
];

/// `file_operations_search.py:288-290`.
const FIND_MODIFIED_ORDER_ERROR: &str = "Exact modification-time order requires GNU find with \
                                         -printf support; install ripgrep 14+ or use \
                                         order='discovery'.";

/// `_PERMISSION_SEARCH_HINT` (`file_operations_search.py:255`).
const PERMISSION_SEARCH_HINT: &str = "Nothing matched in the readable part of the search scope.";

/// The real outcome vocabulary of the composed search-policy decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchPolicyKind {
    /// Search may proceed unchanged.
    Proceed,
    /// Broad root: prune the named protected descendants before recursing.
    Prune,
    /// Usable results exist, but unreadable paths were skipped.
    Partial,
    /// No usable result: report the error and stop.
    Failed,
}

impl SearchPolicyKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Proceed => "proceed",
            Self::Prune => "prune",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}

/// One search-policy verdict. Mirrors the recorded Python dict exactly:
/// `find_exit_verdict` fills `kind`/`error`/`warning`/`skipped_paths`/
/// `skipped_omitted`/`total_count` (leaving `exclusions`/`glob_args` empty);
/// `evaluate_search_policy` fills `exclusions`/`glob_args` on non-terminal paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPolicyVerdict {
    pub kind: SearchPolicyKind,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub skipped_paths: Vec<String>,
    pub skipped_omitted: usize,
    pub total_count: usize,
    pub exclusions: Vec<String>,
    pub glob_args: Option<String>,
}

impl SearchPolicyVerdict {
    pub fn as_str(&self) -> &'static str {
        self.kind.as_str()
    }
}

fn terminal_error(message: String) -> SearchPolicyVerdict {
    SearchPolicyVerdict {
        kind: Failed,
        error: Some(message),
        warning: None,
        skipped_paths: Vec::new(),
        skipped_omitted: 0,
        total_count: 0,
        exclusions: Vec::new(),
        glob_args: None,
    }
}

fn terminal_partial(warning: String, skipped_paths: Vec<String>) -> SearchPolicyVerdict {
    SearchPolicyVerdict {
        kind: Partial,
        error: None,
        warning: Some(warning),
        skipped_paths,
        skipped_omitted: 0,
        total_count: 0,
        exclusions: Vec::new(),
        glob_args: None,
    }
}

/// All injected facts a search-policy decision needs. Built from a closed JSON
/// dict by the parity harness; never populated from the live environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPolicyFacts {
    pub path: String,
    pub cwd: String,
    pub home: String,
    pub platform: String,
    pub broad_root: bool,
    pub roots: Vec<String>,
    pub exit_code: i32,
    pub raw_files: Vec<String>,
    pub find_diagnostics: Vec<String>,
    pub fetch_limit: usize,
    pub order: String,
    pub output: String,
    pub diagnostics: String,
    pub pattern: String,
    pub prune_names: Vec<String>,
}

impl SearchPolicyFacts {
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        let get_str = |key: &str| value.get(key)?.as_str().map(str::to_string);
        let get_list = |key: &str| -> Option<Vec<String>> {
            value
                .get(key)?
                .as_array()?
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect()
        };
        Some(Self {
            path: get_str("path")?,
            cwd: get_str("cwd")?,
            home: get_str("home")?,
            platform: get_str("platform")?,
            broad_root: value.get("broad_root")?.as_bool()?,
            roots: get_list("roots")?,
            exit_code: value.get("exit_code")?.as_i64()? as i32,
            raw_files: get_list("raw_files")?,
            find_diagnostics: get_list("find_diagnostics")?,
            fetch_limit: value.get("fetch_limit")?.as_u64()? as usize,
            order: get_str("order")?,
            output: get_str("output")?,
            diagnostics: get_str("diagnostics")?,
            pattern: get_str("pattern")?,
            prune_names: get_list("prune_names")?,
        })
    }
}

/// `SEARCH_PRUNE_DIR_NAMES` membership (case-sensitive, exactly like the frozenset).
pub fn is_pruned_dir_name(name: &str) -> bool {
    SEARCH_PRUNE_DIR_NAMES.contains(&name)
}

/// Pure shell single-quoting leaf of `_escape_shell_arg` (`file_operations.py:558-580`).
/// The `_bash_safe_path` translation is a no-op for the policy's literal dir names.
fn shell_single_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

/// Port of `SearchMixin._search_prune_glob_args` (`file_operations_search.py:866-875`).
/// Both the bare and `**/` forms are emitted because rg globs are root-relative.
pub fn prune_glob_args() -> String {
    let mut names: Vec<&str> = SEARCH_PRUNE_DIR_NAMES.to_vec();
    names.sort_unstable();
    let mut globs: Vec<String> = Vec::with_capacity(names.len() * 4);
    for dirname in names {
        for prefix in ["", "**/"] {
            globs.push("--glob".to_string());
            globs.push(shell_single_quote(&format!("!{prefix}{dirname}/**")));
        }
    }
    globs.join(" ")
}

/// Lexical `posixpath.normpath` — no filesystem access.
fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let leading = path.chars().take_while(|c| *c == '/').count();
    let absolute = leading > 0;
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let can_pop = parts.last().is_some_and(|last| *last != "..");
                if can_pop {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let prefix = if leading == 2 {
        "//"
    } else if absolute {
        "/"
    } else {
        ""
    };
    let body = parts.join("/");
    if body.is_empty() {
        if absolute {
            prefix.to_string()
        } else {
            ".".to_string()
        }
    } else {
        format!("{prefix}{body}")
    }
}

/// POSIX `PurePath.relative_to`-style parts, or `None` when `child` is not under `root`.
fn relative_parts<'a>(child: &'a str, root: &str) -> Option<Vec<&'a str>> {
    if child == root {
        return Some(Vec::new());
    }
    let prefix = if root == "/" {
        "/".to_string()
    } else {
        format!("{root}/")
    };
    let rest = child.strip_prefix(&prefix)?;
    if rest.is_empty() {
        Some(Vec::new())
    } else {
        Some(rest.split('/').collect())
    }
}

/// Port of `_macos_protected_search_exclusions` (`file_operations_search.py:27-51`).
/// cwd/home/platform are injected; paths are treated as POSIX paths lexically.
pub fn macos_protected_search_exclusions(
    path: &str,
    cwd: &str,
    home: &str,
    platform: &str,
) -> Vec<String> {
    if platform != "darwin" {
        return Vec::new();
    }
    let raw_root = if path.starts_with('/') {
        path.to_string()
    } else if path.is_empty() {
        cwd.to_string()
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), path)
    };
    let root = posix_normpath(&raw_root);
    let home_path = posix_normpath(home);
    let mut exclusions = Vec::new();
    for dirname in PROTECTED_DIRS {
        let child = posix_normpath(&format!("{}/{}", home_path.trim_end_matches('/'), dirname));
        if let Some(relative) = relative_parts(&child, &root) {
            if !relative.is_empty() {
                exclusions.push(relative.join("/"));
            }
        }
    }
    exclusions
}

/// Port of `_posix_roots` (`file_operations_search.py:499-502`), platform injected.
pub fn posix_roots(roots: &[String], platform: &str) -> bool {
    platform == "darwin"
        && roots.iter().all(|root| {
            let bytes = root.as_bytes();
            let drive_shaped = bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/');
            !drive_shaped && !root.contains('\\')
        })
}

/// Port of `_find_literal_path_expressions` (`file_operations_search.py:505-513`).
pub fn find_literal_path_expressions(roots: &[String]) -> Vec<String> {
    roots
        .iter()
        .map(|root| {
            let mut escaped = String::with_capacity(root.len());
            for ch in root.chars() {
                if matches!(ch, '*' | '?' | '[' | ']') {
                    escaped.push('\\');
                }
                escaped.push(ch);
            }
            escaped
        })
        .collect()
}

/// Port of `SearchMixin._hidden_prune_expr` (`file_operations_search.py:757-762`).
pub fn hidden_prune_expr(q_roots: &[String]) -> String {
    let exemptions: String = q_roots
        .iter()
        .map(|root| format!(" ! -path {root}"))
        .collect();
    format!("\\( -type d -name '.*'{exemptions} \\) -prune")
}

/// Shape test of `_SEARCH_OUTPUT_RE` (`file_operations_search.py:137`), applied
/// to one newline-free line (Python `re.match` per line).
fn is_search_output_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut start = 0usize;
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        start = 2;
    }
    if start < bytes.len() {
        let first = bytes[start] as char;
        if !first.is_whitespace() && first != ':' {
            for index in start + 1..bytes.len() {
                if matches!(bytes[index], b':' | b'-')
                    && index + 1 < bytes.len()
                    && bytes[index + 1].is_ascii_digit()
                {
                    return true;
                }
            }
        }
    }
    // `^[^\s:][^\s]*$`: one whitespace-free token whose first char is not ':'.
    let mut chars = line.chars();
    match chars.next() {
        Some(first) if !first.is_whitespace() && first != ':' => {
            chars.all(|ch| !ch.is_whitespace())
        }
        _ => false,
    }
}

/// Port of `_split_tool_diagnostics` (`file_operations_search.py:140-157`).
pub fn split_tool_diagnostics(output: &str) -> (String, String) {
    let mut diagnostics: Vec<&str> = Vec::new();
    let mut payload: Vec<&str> = Vec::new();
    for line in output.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let leading = line.trim_start();
        if leading.starts_with("rg: ")
            || leading.starts_with("grep: ")
            || leading.starts_with("find: ")
        {
            diagnostics.push(line);
        } else if line == "--" || is_search_output_line(line) {
            payload.push(line);
        } else {
            diagnostics.push(line);
        }
    }
    (diagnostics.join("\n"), payload.join("\n"))
}

/// Optional `(os error N)` suffix of `_PERMISSION_DENIED_RE`.
fn is_os_error_suffix(rem: &str) -> bool {
    if rem.is_empty() {
        return true;
    }
    match rem
        .strip_prefix(" (os error ")
        .and_then(|inner| inner.strip_suffix(')'))
    {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// Full-match port of `_PERMISSION_DENIED_RE` (`file_operations_search.py:169-171`).
/// Returns `(tool, path)`; the lazy `<path>.+?` takes the first `": "` that lets
/// the remainder match, exactly like Python's regex.
fn parse_permission_denied(line: &str) -> Option<(String, String)> {
    let (tool, rest) = line
        .strip_prefix("rg: ")
        .map(|r| ("rg", r))
        .or_else(|| line.strip_prefix("grep: ").map(|r| ("grep", r)))
        .or_else(|| line.strip_prefix("find: ").map(|r| ("find", r)))?;
    let mut search_from = 0usize;
    while let Some(relative) = rest[search_from..].find(": ") {
        let index = search_from + relative;
        let candidate = &rest[..index];
        if candidate.is_empty() {
            search_from = index + 2;
            continue;
        }
        let mut tail = &rest[index + 2..];
        if let Some(io) = tail.strip_prefix("IO error for operation on ") {
            match io.find(": ") {
                Some(position) => tail = &io[position + 2..],
                None => {
                    search_from = index + 2;
                    continue;
                }
            }
        }
        if let Some(rem) = tail.strip_prefix("Permission denied") {
            if is_os_error_suffix(rem) {
                return Some((tool.to_string(), candidate.to_string()));
            }
        }
        search_from = index + 2;
    }
    None
}

/// Match of `_OMITTED_DIAGNOSTICS_RE` (`file_operations_search.py:181`), on a
/// stripped line. Returns the omitted-line count.
fn omitted_line_count(stripped: &str) -> Option<usize> {
    let digits = stripped
        .strip_prefix("rg: ... ")?
        .strip_suffix(" more diagnostic line(s) omitted")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

/// Port of `_omitted_diagnostic_count` (`file_operations_search.py:188-190`).
pub fn omitted_diagnostic_count(diagnostics: &str) -> usize {
    diagnostics
        .lines()
        .filter_map(|line| omitted_line_count(line.trim()))
        .sum()
}

/// Port of `_is_permission_only_error` (`file_operations_search.py:193-200`).
pub fn is_permission_only_error(diagnostics: &str) -> bool {
    let lines: Vec<&str> = diagnostics
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && omitted_line_count(line).is_none())
        .collect();
    !lines.is_empty()
        && lines
            .iter()
            .all(|line| parse_permission_denied(line).is_some())
}

/// Strip the ASCII or typographic quotes `_FIND_QUOTES_RE` removes from a find path.
fn strip_find_quotes(path: &str) -> &str {
    let mut out = path;
    if let Some(first) = out.chars().next() {
        if first == '\'' || first == '\u{2018}' {
            out = &out[first.len_utf8()..];
        }
    }
    if let Some(last) = out.chars().next_back() {
        if last == '\'' || last == '\u{2019}' {
            out = &out[..out.len() - last.len_utf8()];
        }
    }
    out
}

/// Port of `_extract_unreadable_paths` (`file_operations_search.py:203-217`).
pub fn extract_unreadable_paths(diagnostics: &str) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for line in diagnostics.lines() {
        let Some((tool, path)) = parse_permission_denied(line.trim()) else {
            continue;
        };
        let path = if tool == "find" {
            strip_find_quotes(path.trim())
        } else {
            path.trim()
        };
        if !path.is_empty() && !paths.iter().any(|seen| seen.as_str() == path) {
            paths.push(path.to_string());
        }
    }
    paths
}

/// Port of `_compact_unreadable_paths` (`file_operations_search.py:220-223`).
pub fn compact_unreadable_paths(paths: &[String], keep: usize, omitted: usize) -> String {
    let shown_count = keep.min(paths.len());
    let shown = paths[..shown_count].join(", ");
    let extra = paths.len().saturating_sub(keep) + omitted;
    if extra > 0 {
        format!("{shown} (+{extra} more)")
    } else {
        shown
    }
}

/// Port of `_skipped_unreadable_warning` (`file_operations_search.py:226-231`).
pub fn skipped_unreadable_warning(paths: &[String], omitted: usize) -> String {
    let count = paths.len() + omitted;
    format!(
        "Skipped {count} unreadable path(s) with restricted permissions: {}. Results may be \
         incomplete; fix permissions or run as a user that can read them to include them.",
        compact_unreadable_paths(paths, 3, omitted)
    )
}

/// Port of `_split_find_output` (`file_operations_search.py:293-306`).
pub fn split_find_output(stdout: &str, order: &str) -> (Vec<String>, Vec<String>) {
    let mut raw_files = Vec::new();
    let mut diagnostics = Vec::new();
    for line in stdout.lines() {
        if line.starts_with("find: ") {
            diagnostics.push(line.to_string());
        } else if order == "modified" {
            if let Some((first, rest)) = line.split_once(' ') {
                let digits = first.replace('.', "");
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    raw_files.push(rest.to_string());
                }
            }
        } else if !line.is_empty() {
            raw_files.push(line.to_string());
        }
    }
    (raw_files, diagnostics)
}

/// Port of `_find_exit_verdict` (`file_operations_search.py:309-343`).
/// Mirrors Python's `(terminal result or None, warning)` tuple.
pub fn find_exit_verdict(
    exit_code: i32,
    raw_files: &[String],
    diagnostics: &[String],
    fetch_limit: usize,
    order: &str,
) -> (Option<SearchPolicyVerdict>, Option<String>) {
    let bounded_sigpipe = exit_code == 141 && raw_files.len() >= fetch_limit;
    if !matches!(exit_code, 0 | 1 | 124) && !bounded_sigpipe {
        let message = if order == "modified" {
            FIND_MODIFIED_ORDER_ERROR
        } else {
            "File search failed while running bounded find traversal."
        };
        return (Some(terminal_error(message.to_string())), None);
    }

    let diagnostic_text = diagnostics.join("\n");
    let skipped = extract_unreadable_paths(&diagnostic_text);
    let warning = if skipped.is_empty() {
        None
    } else {
        Some(skipped_unreadable_warning(&skipped, 0))
    };
    if exit_code != 1 {
        return (None, warning);
    }

    if raw_files.is_empty() && is_permission_only_error(&diagnostic_text) {
        let prefix = warning.unwrap_or_default();
        return (
            Some(terminal_partial(
                format!("{prefix} {PERMISSION_SEARCH_HINT}"),
                skipped,
            )),
            None,
        );
    }
    if raw_files.is_empty() {
        if order == "modified" {
            return (
                Some(terminal_error(FIND_MODIFIED_ORDER_ERROR.to_string())),
                None,
            );
        }
        let detail = diagnostics
            .first()
            .map(|first| format!(": {first}"))
            .unwrap_or_else(|| ".".to_string());
        return (
            Some(terminal_error(format!(
                "File search failed while running bounded find traversal{detail}"
            ))),
            None,
        );
    }

    let other = diagnostics.iter().find_map(|line| {
        let trimmed = line.trim();
        if !trimmed.is_empty() && parse_permission_denied(trimmed).is_none() {
            Some(trimmed)
        } else {
            None
        }
    });
    if let Some(other) = other {
        let mut message =
            format!("Some paths could not be read: {other}. Results may be incomplete.");
        if let Some(warning) = warning {
            message.push(' ');
            message.push_str(&warning);
        }
        return (None, Some(message));
    }
    (
        None,
        Some(warning.unwrap_or_else(|| {
            "find traversal skipped one or more unreadable paths (restricted \
             permissions); results are partial."
                .to_string()
        })),
    )
}

/// Port of `_pattern_has_regex_newline` (`file_operations_search.py:384-388`).
/// Implemented without lookbehind: a `\n` escape matches when the contiguous
/// backslash run immediately before the `n` has odd length.
pub fn pattern_has_regex_newline(pattern: &str) -> bool {
    if pattern.contains('\n') {
        return true;
    }
    let bytes = pattern.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'n' {
            continue;
        }
        let mut start = index;
        while start > 0 && bytes[start - 1] == b'\\' {
            start -= 1;
        }
        let run = index - start;
        if run >= 1 && run % 2 == 1 {
            return true;
        }
    }
    false
}

/// Port of `_is_line_oriented_newline_error` (`file_operations_search.py:391-393`).
pub fn is_line_oriented_newline_error(error: Option<&str>) -> bool {
    error.is_some_and(|text| {
        text.contains("literal \"\\n\" is not allowed") && text.contains("--multiline")
    })
}

/// Composed F4 decision over injected facts. This is the one piece with no
/// single Python counterpart: it calls the real leaf ports above in the same
/// order the caller does (result-filter verdict, then eligibility, then query
/// policy) and stops at the first terminal decision.
pub fn evaluate_search_policy(facts: &SearchPolicyFacts) -> SearchPolicyVerdict {
    let (terminal, extra_warning) = find_exit_verdict(
        facts.exit_code,
        &facts.raw_files,
        &facts.find_diagnostics,
        facts.fetch_limit,
        &facts.order,
    );
    if let Some(verdict) = terminal {
        return verdict;
    }

    let exclusions = if facts.broad_root {
        macos_protected_search_exclusions(&facts.path, &facts.cwd, &facts.home, &facts.platform)
    } else {
        Vec::new()
    };
    let glob_args = prune_glob_args();
    if !exclusions.is_empty() {
        return SearchPolicyVerdict {
            kind: Prune,
            error: None,
            warning: extra_warning,
            skipped_paths: Vec::new(),
            skipped_omitted: 0,
            total_count: 0,
            exclusions,
            glob_args: Some(glob_args),
        };
    }
    if let Some(warning) = extra_warning {
        return SearchPolicyVerdict {
            kind: Partial,
            error: None,
            warning: Some(warning),
            skipped_paths: Vec::new(),
            skipped_omitted: 0,
            total_count: 0,
            exclusions: Vec::new(),
            glob_args: Some(glob_args),
        };
    }
    SearchPolicyVerdict {
        kind: Proceed,
        error: None,
        warning: None,
        skipped_paths: Vec::new(),
        skipped_omitted: 0,
        total_count: 0,
        exclusions: Vec::new(),
        glob_args: Some(glob_args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_policy_and_globs_are_stable() {
        assert!(is_pruned_dir_name(".git"));
        assert!(is_pruned_dir_name("node_modules"));
        assert!(!is_pruned_dir_name(".Git"));
        let globs = prune_glob_args();
        assert!(globs.contains("--glob '!.git/**'"));
        assert!(globs.contains("--glob '!**/.git/**'"));
    }

    #[test]
    fn diagnostics_classification() {
        let (diagnostics, payload) = split_tool_diagnostics(
            "rg: /a: Permission denied (os error 13)\nsrc/app.py:12:needle\n--\n",
        );
        assert!(diagnostics.contains("Permission denied"));
        assert_eq!(payload, "src/app.py:12:needle\n--");
        assert!(is_permission_only_error(
            "rg: /a: Permission denied (os error 13)"
        ));
        assert_eq!(
            extract_unreadable_paths("find: '/d': Permission denied"),
            vec!["/d".to_string()]
        );
    }

    #[test]
    fn newline_policy() {
        assert!(pattern_has_regex_newline("a\\nb"));
        assert!(!pattern_has_regex_newline("a\\\\nb"));
        assert!(is_line_oriented_newline_error(Some(
            "error: literal \"\\n\" is not allowed; use --multiline"
        )));
    }
}
