//! F1 config-read-errors **pure helpers**: classification and user-copy decisions
//! for an existing `config.yaml` that could not be read or parsed, over injected facts.
//!
//! Rust port of the real pure helpers in `hermes_cli/config_read_errors.py`
//! (the fail-open module behind `config_backend` reads):
//!
//! * [`yaml_error_location`] — `_yaml_error_location`: `"line N"` (1-based) from a
//!   PyYAML problem/context mark, or `""`. The marks are injected as [`MarkFacts`].
//! * [`yaml_error_details`] — `_yaml_error_details`: the PyYAML `problem`, else the
//!   exception's first line, collapsed to single-line whitespace.
//! * [`read_error_fix`] — `_read_error_fix`: the permission fix versus the retry hint.
//! * [`format_config_parse_failure`] — `format_config_parse_failure`: the full user
//!   copy, with the distinct OSError ("could not be read") and YAML ("formatting
//!   error") branches and the injected fallback wording.
//! * [`refuse_overwrite`] — `_refuse_overwrite`: the fail-closed write refusal copy.
//! * [`refuse_failed_read`] — `_refuse_failed_read`: the OSError / `SystemExit` /
//!   bad-YAML refusal decision. `ConfigBackendUnavailable` is a `SystemExit`, so it
//!   takes the explicit backend-unavailable branch (`exc.code` is injected as
//!   [`ReadErrorFacts::system_exit_code`]); `except Exception` would miss it.
//! * [`read_error_verdict`] composes all of them over one [`ReadErrorFacts`].
//!
//! Deliberately NOT ported (impure): `_warn_config_parse_failure` (module state,
//! logger, stderr, `config_version`, `backup_config`), `_failure_version` and
//! `get_active_config_parse_failure` (file stats/digests, `get_config_path`),
//! `_backups_dir_display` (`display_hermes_home()`) — that last one's result is
//! injected as [`ReadErrorFacts::backups_display`]. `FailedConfigRead` is a dict
//! container, not a decision; its presence is injected as
//! [`ReadErrorFacts::failed_read`].
//!
//! No filesystem, process environment, clock, network or real secrets are read.
//! Fixtures: `migration/fixtures/config_read_errors.json` (generator
//! `migration/gen_config_read_errors_fixtures.py`).

use serde::{Deserialize, Serialize};

/// `hermes_cli.config_read_errors._PARSE_FAILURE_DEFAULTS_MSG`.
const PARSE_FAILURE_DEFAULTS_MSG: &str = "Hermes is running on default settings until it is fixed, so none of your saved settings are applied.";

/// `hermes_cli.config_read_errors._PARSE_FAILURE_FALLBACK_MSG["last-known-good"]`.
const FALLBACK_LAST_KNOWN_GOOD: &str = "Hermes is running on the settings it loaded before the edit until it is fixed, so recent changes are not applied.";

/// `hermes_cli.config_read_errors._PARSE_FAILURE_FALLBACK_MSG["last-known-good-backup"]`.
const FALLBACK_LAST_KNOWN_GOOD_BACKUP: &str = "Hermes is running on your last good settings until it is fixed, so recent changes are not applied.";

/// `hermes_cli.config_read_errors._PARSE_FAILURE_FALLBACK_MSG["refuse-write"]`.
const FALLBACK_REFUSE_WRITE: &str = "Nothing was written, so the existing file is preserved.";

/// `hermes_cli.config_read_errors._PARSE_FAILURE_REPAIR_MSG`.
const PARSE_FAILURE_REPAIR_MSG: &str =
    "Open it with `hermes config edit`, fix {where}, then run `hermes config check`.";

/// `hermes_cli.config_read_errors._FIX_PERMS`.
const FIX_PERMS: &str = "Fix the file permissions or move it aside first.";

/// The retry half of `hermes_cli.config_read_errors._read_error_fix`.
const RETRY_FIX: &str = "Try again; run `hermes config check` if it keeps failing.";

/// `hermes_cli.config_read_errors._FIX_YAML` (`{backups}` is injected).
const FIX_YAML_TEMPLATE: &str = "Fix it with `hermes config edit` and check with `hermes config check`, or copy the newest good file from {backups} over config.yaml.";

/// The Python exception *type* behind an injected read failure, reduced to the
/// only distinctions the real helpers test (`isinstance(exc, OSError)`,
/// `isinstance(exc, PermissionError)`, `isinstance(exc, SystemExit)`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadErrorKind {
    /// `PermissionError` — an `OSError` subclass, so it takes the read-error branch.
    PermissionError,
    /// `OSError` (EMFILE/EIO/sharing violation): the file is intact, not bad YAML.
    OSError,
    /// `SystemExit` — `ConfigBackendUnavailable`; carries an `exc.code`.
    SystemExit,
    /// Any YAML/parse/other exception: the formatting-error branch.
    #[default]
    ParseError,
}

impl ReadErrorKind {
    /// `isinstance(exc, OSError)` (true for `PermissionError` too).
    pub fn is_os_error(self) -> bool {
        matches!(self, Self::PermissionError | Self::OSError)
    }
}

/// The observable part of a PyYAML problem/context mark: presence (the Python
/// `or` short-circuits on a truthy mark) and its `line` attribute, when present.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarkFacts {
    /// Whether `getattr(exc, "<name>_mark", None)` is a truthy mark object.
    pub present: bool,
    /// `getattr(mark, "line", None)` — `line 1` is `line: 0` (1-based in Python).
    pub line: Option<i64>,
}

/// Every external fact the config-read-error decisions read, supplied by the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadErrorFacts {
    /// Injected `str(config_path)` shown in the user copy (never a real home).
    pub config_path: String,
    /// Injected `fallback` selector: `defaults`, `last-known-good`,
    /// `last-known-good-backup`, `refuse-write` or anything else (defaults wording).
    pub fallback: String,
    /// Injected Python exception type, reduced to [`ReadErrorKind`].
    pub error_kind: ReadErrorKind,
    /// Injected `str(exc)` — used when the exception has no truthy `problem`.
    pub message: String,
    /// Injected `str(exc.problem)` when truthy, else `None`.
    pub problem: Option<String>,
    /// Injected `exc.problem_mark`.
    pub problem_mark: MarkFacts,
    /// Injected `exc.context_mark`.
    pub context_mark: MarkFacts,
    /// Injected `str(exc.code)` for a `SystemExit` (empty for other kinds).
    pub system_exit_code: String,
    /// Injected result of `_backups_dir_display()` (which reads the home).
    pub backups_display: String,
    /// Whether `_refuse_failed_read` received a `FailedConfigRead`.
    pub failed_read: bool,
}

/// Which branch of `_refuse_failed_read` fired.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefusalKind {
    /// `data` was not a `FailedConfigRead`: the real helper returns without raising.
    #[default]
    None,
    /// `OSError`: `_refuse_overwrite(..., "could not be read", ...)`.
    ReadError,
    /// `SystemExit`: `ConfigBackendUnavailable`, with `exc.code` in the message.
    BackendUnavailable,
    /// Bad YAML: `_refuse_overwrite(..., "has a formatting error", ...)`.
    FormattingError,
}

/// The message `_refuse_failed_read` would raise, made value-based (no `RuntimeError`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RefusalVerdict {
    pub kind: RefusalKind,
    /// The `RuntimeError` text, or `""` when nothing would be raised.
    pub message: String,
}

/// Full verdict of the pure read-error decisions over one [`ReadErrorFacts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadErrorVerdict {
    /// `_yaml_error_location(exc)`.
    pub location: String,
    /// `_yaml_error_details(exc)`.
    pub details: String,
    /// `_read_error_fix(exc)` for an `OSError`, else `""` (the real YAML branch
    /// never calls it).
    pub fix: String,
    /// `format_config_parse_failure(path, exc, fallback=...)`.
    pub parse_failure_message: String,
    /// `_refuse_failed_read(path, data)` as a value.
    pub refusal: RefusalVerdict,
}

/// `_PARSE_FAILURE_FALLBACK_MSG.get(fallback, _PARSE_FAILURE_DEFAULTS_MSG)`.
fn fallback_message(fallback: &str) -> &'static str {
    match fallback {
        "last-known-good" => FALLBACK_LAST_KNOWN_GOOD,
        "last-known-good-backup" => FALLBACK_LAST_KNOWN_GOOD_BACKUP,
        "refuse-write" => FALLBACK_REFUSE_WRITE,
        _ => PARSE_FAILURE_DEFAULTS_MSG,
    }
}

/// Faithful port of `_yaml_error_location`: `problem_mark or context_mark`, then
/// `line + 1` when `line` is an int, else `""`. A truthy mark with no `line` wins
/// the `or` and yields `""` — it does not fall through to the context mark.
pub fn yaml_error_location(facts: &ReadErrorFacts) -> String {
    let mark = if facts.problem_mark.present {
        &facts.problem_mark
    } else if facts.context_mark.present {
        &facts.context_mark
    } else {
        return String::new();
    };
    match mark.line {
        Some(line) => format!("line {}", line + 1),
        None => String::new(),
    }
}

/// Faithful port of `_yaml_error_details`: `f"{problem}" if problem else str(exc)`,
/// then `" ".join(text.split())` (collapse every whitespace run, trim ends).
pub fn yaml_error_details(facts: &ReadErrorFacts) -> String {
    let text = match facts.problem.as_deref() {
        Some(problem) if !problem.is_empty() => problem,
        _ => facts.message.as_str(),
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Faithful port of `_read_error_fix`: `PermissionError` → permission fix, every
/// other exception → the retry hint. Kept as a static string: both branches are
/// constants, and no exception object is consulted beyond its injected type.
pub fn read_error_fix(facts: &ReadErrorFacts) -> &'static str {
    if facts.error_kind == ReadErrorKind::PermissionError {
        FIX_PERMS
    } else {
        RETRY_FIX
    }
}

/// Faithful port of `format_config_parse_failure`. The OSError branch reports an
/// intact-but-unreadable file (no `line N`, no repair hint); the other branch
/// reports a formatting error with the optional `at line N` and the repair hint.
pub fn format_config_parse_failure(facts: &ReadErrorFacts) -> String {
    let fallback_msg = fallback_message(&facts.fallback);
    if facts.error_kind.is_os_error() {
        format!(
            "Your settings file ({}) could not be read. {} {}",
            facts.config_path,
            fallback_msg,
            read_error_fix(facts)
        )
    } else {
        let where_ = yaml_error_location(facts);
        let at = if where_.is_empty() {
            String::new()
        } else {
            format!(" at {where_}")
        };
        let repair = PARSE_FAILURE_REPAIR_MSG.replace(
            "{where}",
            if where_.is_empty() {
                "the problem"
            } else {
                where_.as_str()
            },
        );
        format!(
            "Your settings file ({}) has a formatting error{}. {} {}",
            facts.config_path, at, fallback_msg, repair
        )
    }
}

/// Faithful port of `_refuse_overwrite`: the write that must not replace an
/// existing `config.yaml`. `reason` and `fix` are injected by the caller (in the
/// real module they come from `_refuse_failed_read`), as is the exception via
/// [`ReadErrorFacts`].
pub fn refuse_overwrite(
    config_path: &str,
    reason: &str,
    facts: &ReadErrorFacts,
    fix: &str,
) -> String {
    let where_ = yaml_error_location(facts);
    let at = if where_.is_empty() {
        String::new()
    } else {
        format!(" ({where_})")
    };
    format!(
        "Your settings file ({}) {}{}, so this change was not saved. {} Details: {}",
        config_path,
        reason,
        at,
        fix,
        yaml_error_details(facts)
    )
}

/// Faithful port of `_refuse_failed_read`: refuse to persist a fail-open fallback.
/// Only a read error is worth retrying; bad YAML needs an edit; a `SystemExit`
/// (`ConfigBackendUnavailable`) is surfaced with its injected `exc.code`.
pub fn refuse_failed_read(facts: &ReadErrorFacts) -> RefusalVerdict {
    if !facts.failed_read {
        return RefusalVerdict::default();
    }
    if facts.error_kind.is_os_error() {
        return RefusalVerdict {
            kind: RefusalKind::ReadError,
            message: refuse_overwrite(
                &facts.config_path,
                "could not be read",
                facts,
                read_error_fix(facts),
            ),
        };
    }
    if facts.error_kind == ReadErrorKind::SystemExit {
        return RefusalVerdict {
            kind: RefusalKind::BackendUnavailable,
            message: format!(
                "The config could not be read, so this change was not saved: {}",
                facts.system_exit_code
            ),
        };
    }
    let fix = FIX_YAML_TEMPLATE.replace("{backups}", &facts.backups_display);
    RefusalVerdict {
        kind: RefusalKind::FormattingError,
        message: refuse_overwrite(&facts.config_path, "has a formatting error", facts, &fix),
    }
}

/// Compose all of the above over one injected fact bundle.
pub fn read_error_verdict(facts: &ReadErrorFacts) -> ReadErrorVerdict {
    ReadErrorVerdict {
        location: yaml_error_location(facts),
        details: yaml_error_details(facts),
        fix: if facts.error_kind.is_os_error() {
            read_error_fix(facts).to_string()
        } else {
            String::new()
        },
        parse_failure_message: format_config_parse_failure(facts),
        refusal: refuse_failed_read(facts),
    }
}
