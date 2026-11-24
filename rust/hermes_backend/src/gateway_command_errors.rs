//! F8 gateway command errors — pure exception classification, next-step copy and exit-code
//! decisions over injected facts.
//!
//! Rust port of the real helpers in `hermes_cli/gateway_command_errors.py` (no API invented):
//!
//! * [`verb_for`] — `_verb_for`: the first `start` / `stop` / `restart` token of a
//!   `CalledProcessError.cmd`. A list or tuple is scanned as tokens; any other object is
//!   stringified and whitespace-split first.
//! * [`explain_service_failure`] — `explain_service_failure`: a `SystemctlUnavailableError`
//!   maps to the no-systemd next steps, a `CalledProcessError` to the systemd-failure guidance
//!   plus its `Details:` line, and any other exception to `None` (the caller re-raises).
//! * [`verdict`] / [`CmdErrVerdict::exit_code`] — the `gateway_command()` caller in
//!   `hermes_cli/gateway.py`: an explained failure prints the lines and calls `sys.exit(1)`;
//!   an unexplained one re-raises, so this layer sets no exit code.
//!
//! Deliberately a pure decision layer: the exception class, its `cmd`, `returncode` and
//! `str(exc)` are all injected facts. No exception object, process, environment, filesystem,
//! clock, network or socket is touched.
//!
//! Fixtures: `migration/fixtures/gateway_command_errors.json` (generator
//! `migration/gen_gateway_command_errors_fixtures.py`).

/// `gateway_command_errors._JOURNAL_HINT`.
pub const JOURNAL_HINT: &str = "journalctl --user -u hermes-gateway --since \"5 min ago\"";
/// `SystemctlUnavailableError`'s fixed `str(exc)`.
pub const SYSTEMCTL_UNAVAILABLE_MESSAGE: &str = "systemctl is not available on this system";

/// The exception classes the pinned Python helper classifies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CmdErrKind {
    /// Any exception that is neither known class; Python's helper returns `None`.
    #[default]
    Other,
    /// `SystemctlUnavailableError` (systemctl missing: Alpine, minimal containers, some WSL).
    SystemctlUnavailable,
    /// `subprocess.CalledProcessError` (systemctl exited non-zero).
    CalledProcess,
}

impl CmdErrKind {
    /// The fixture spelling (also a stable machine-readable code).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Other => "other",
            Self::SystemctlUnavailable => "systemctl_unavailable",
            Self::CalledProcess => "called_process_error",
        }
    }

    /// Parse an injected kind; unknown spellings fail closed to `Other` (Python's `None` path).
    pub fn from_wire(value: &str) -> Self {
        match value {
            "systemctl_unavailable" => Self::SystemctlUnavailable,
            "called_process_error" => Self::CalledProcess,
            _ => Self::Other,
        }
    }
}

/// `CalledProcessError.cmd`: Python scans a list/tuple as tokens, but stringifies then
/// whitespace-splits anything else. Both injected shapes are represented here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandArg {
    /// A non-sequence `cmd` (`str(cmd).split()` in Python).
    Text(String),
    /// A list or tuple `cmd` (iterated directly in Python).
    Tokens(Vec<String>),
}

impl Default for CommandArg {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

/// Every external fact the error decisions read. Nothing is read from a live exception,
/// process, environment, clock or filesystem.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdErrFacts {
    pub kind: CmdErrKind,
    /// `exc.cmd`, meaningful only for [`CmdErrKind::CalledProcess`].
    pub cmd: CommandArg,
    /// `exc.returncode`, part of the injected exception shape (`Details:` carries its effect).
    pub returncode: i32,
    /// `str(exc)` captured by the pinned Python generator; used verbatim in `Details:`.
    pub details: String,
}

/// The caller-visible outcome of `explain_service_failure` plus the `gateway_command()` exit
/// decision over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CmdErrVerdict {
    /// `explain_service_failure` returned lines: print them, then `sys.exit(1)`.
    ExitOne { lines: Vec<String> },
    /// No known exception: the caller re-raises; this layer sets no exit code.
    Propagate,
}

impl CmdErrVerdict {
    /// Stable machine-readable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ExitOne { .. } => "exit_1",
            Self::Propagate => "propagate",
        }
    }

    /// `sys.exit` code the pinned caller applies; `None` means re-raise (no exit here).
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            Self::ExitOne { .. } => Some(1),
            Self::Propagate => None,
        }
    }

    /// The lines `explain_service_failure` returned, empty when it returned `None`.
    pub fn lines(&self) -> &[String] {
        match self {
            Self::ExitOne { lines } => lines,
            Self::Propagate => &[],
        }
    }

    /// `print_error(lines[0])`: the headline the CLI prints as an error.
    pub fn headline(&self) -> Option<&str> {
        self.lines().first().map(String::as_str)
    }

    /// `_print_indented("\n".join(lines[1:]))`: the indented remainder.
    pub fn detail(&self) -> String {
        self.lines()
            .iter()
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// All guidance lines joined with newlines; empty when the failure is unexplained.
    pub fn message(&self) -> String {
        self.lines().join("\n")
    }
}

fn first_verb<'a>(tokens: impl IntoIterator<Item = &'a str>) -> &'static str {
    for token in tokens {
        match token {
            "start" => return "start",
            "stop" => return "stop",
            "restart" => return "restart",
            _ => {}
        }
    }
    "start"
}

/// Port of `gateway_command_errors._verb_for`.
pub fn verb_for(facts: &CmdErrFacts) -> &'static str {
    match &facts.cmd {
        CommandArg::Tokens(tokens) => first_verb(tokens.iter().map(String::as_str)),
        CommandArg::Text(text) => first_verb(text.split_whitespace()),
    }
}

fn no_systemctl_lines() -> Vec<String> {
    vec![
        "This system has no systemd, so Hermes cannot install a background service here."
            .to_string(),
        "Run the gateway directly with `hermes gateway run` (keep it alive with tmux or screen)."
            .to_string(),
    ]
}

fn systemctl_failed_lines(facts: &CmdErrFacts) -> Vec<String> {
    let verb = verb_for(facts);
    vec![
        format!("Could not {verb} the gateway service; systemd reported an error."),
        format!("See why with `hermes gateway status --deep` or `{JOURNAL_HINT}`."),
        "To reinstall the service run `hermes gateway install --force`.".to_string(),
        format!("Details: {}", facts.details),
    ]
}

/// Port of `gateway_command_errors.explain_service_failure`: the real guidance lines for a
/// known exception, or `None` when the caller must re-raise.
pub fn explain_service_failure(facts: &CmdErrFacts) -> Option<Vec<String>> {
    match facts.kind {
        CmdErrKind::SystemctlUnavailable => Some(no_systemctl_lines()),
        CmdErrKind::CalledProcess => Some(systemctl_failed_lines(facts)),
        CmdErrKind::Other => None,
    }
}

/// `gateway_command()`'s decision over the explained lines: print + `sys.exit(1)`, or re-raise.
pub fn verdict(facts: &CmdErrFacts) -> CmdErrVerdict {
    match explain_service_failure(facts) {
        Some(lines) => CmdErrVerdict::ExitOne { lines },
        None => CmdErrVerdict::Propagate,
    }
}
