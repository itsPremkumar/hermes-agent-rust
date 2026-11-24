//! F1 config-key-notices **pure helpers**: the exact copy `hermes config set`
//! prints for a key path the schema does not know, over injected facts.
//!
//! Rust port of the real helpers discovered by grep (nothing invented):
//!
//! * [`unknown_subkey_refusal`] — the **sole** function in
//!   `hermes_cli/config_key_notices.py`: the pre-write refusal for a known key
//!   placed under the wrong prefix (`gateway.discord.foo` where `discord.foo`
//!   is known). Three lines joined with `"\n"`; the did-you-mean line is
//!   present only when the injected suggestion is truthy; the third line is
//!   the `--force` / custom-top-level documentation footer.
//! * [`notice_line`] — `hermes_cli.colors.color(text, *codes)`, the rendering
//!   seam the module calls. The real `color` reads `NO_COLOR`/`TERM`/`isatty`
//!   through `should_use_color()`; that decision is injected as
//!   [`NoticeFacts::use_color`], so this module reads no environment. These
//!   notices always pass exactly one code, so the port is the single-code
//!   specialisation of Python's `"".join(codes) + text + Colors.RESET`.
//! * [`unknown_key_notice_lines`] — the data shadow of
//!   `hermes_cli.config._print_unknown_key_notice`, the sibling *post-write*
//!   notice in the same feature area (it stayed in `config.py` rather than
//!   being moved into `config_key_notices.py`). It has a real branch on the
//!   key's segment count, injected as [`NoticeFacts::top_level`] (the result
//!   of `len(_split_key_path(key)) == 1`); only the `print` calls are dropped.
//! * [`notice_verdict`] composes both over one [`NoticeFacts`].
//!
//! No filesystem, process environment, clock, network or real secret is read.
//! Fixtures: `migration/fixtures/config_key_notices.json` (generator
//! `migration/gen_config_key_notices_fixtures.py`).

use serde::{Deserialize, Serialize};

/// `hermes_cli.colors.Colors.RESET` (`"\033[0m"`).
const RESET: &str = "\x1b[0m";

/// The three `hermes_cli.colors.Colors` codes the real notices pass to `color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeColor {
    /// `Colors.RED` — `"\033[31m"`, the refusal line.
    Red,
    /// `Colors.YELLOW` — `"\033[33m"`, the did-you-mean and warning lines.
    Yellow,
    /// `Colors.DIM` — `"\033[2m"`, the `--force` footer lines.
    Dim,
}

impl NoticeColor {
    /// The exact ANSI sequence Python's `Colors` constant holds.
    pub fn code(self) -> &'static str {
        match self {
            Self::Red => "\x1b[31m",
            Self::Yellow => "\x1b[33m",
            Self::Dim => "\x1b[2m",
        }
    }
}

/// Every external fact the notice decisions read, supplied by the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticeFacts {
    /// The key path interpolated verbatim into the copy (never a real home).
    pub key: String,
    /// The injected suggestion. `None` **and** `Some("")` are falsy in Python
    /// and therefore suppress the did-you-mean line.
    pub suggestion: Option<String>,
    /// Injected `hermes_cli.colors.should_use_color()` result. When false,
    /// Python's `color()` returns the text unchanged.
    pub use_color: bool,
    /// Injected `len(_split_key_path(key)) == 1`, the only other fact the
    /// post-write notice reads. Defaults to false (nested key footer).
    pub top_level: bool,
}

impl NoticeFacts {
    /// Python's `if suggestion:` — an empty string is as falsy as `None`.
    fn has_suggestion(&self) -> bool {
        matches!(self.suggestion.as_deref(), Some(text) if !text.is_empty())
    }
}

/// The pure result of the key-notice decisions: every byte the real helpers
/// would return or `print`, as data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticeVerdict {
    /// `unknown_subkey_refusal(key, suggestion)`.
    pub refusal: String,
    /// The refusal split on `"\n"` — the real helper's `lines` list.
    pub refusal_lines: Vec<String>,
    /// Python's `bool(suggestion)` — whether the second refusal line exists.
    pub has_suggestion: bool,
    /// The lines `_print_unknown_key_notice` would print, in order.
    pub notice_lines: Vec<String>,
}

/// Faithful port of `color(text, *codes)` for the single-code calls these
/// notices make: plain text when colour is off, otherwise `code + text + RESET`.
pub fn notice_line(text: &str, color: NoticeColor, use_color: bool) -> String {
    if use_color {
        format!("{}{}{}", color.code(), text, RESET)
    } else {
        text.to_string()
    }
}

/// Faithful port of `hermes_cli.config_key_notices.unknown_subkey_refusal`:
/// the refusal for a known key given under the wrong prefix.
pub fn unknown_subkey_refusal(facts: &NoticeFacts) -> String {
    let mut lines = vec![notice_line(
        &format!(
            "✗ '{}' is not a recognized config key — nothing was written.",
            facts.key
        ),
        NoticeColor::Red,
        facts.use_color,
    )];
    if facts.has_suggestion() {
        let suggestion = facts.suggestion.as_deref().unwrap_or_default();
        lines.push(notice_line(
            &format!("  Did you mean: {suggestion}"),
            NoticeColor::Yellow,
            facts.use_color,
        ));
    }
    lines.push(notice_line(
        "  (Custom top-level keys are supported; use --force to write this path anyway.)",
        NoticeColor::Dim,
        facts.use_color,
    ));
    lines.join("\n")
}

/// Data shadow of `hermes_cli.config._print_unknown_key_notice`: the lines it
/// would `print`, with `print` and the `_split_key_path` read replaced by
/// [`NoticeFacts::top_level`]. The wording is copied verbatim, including the
/// space the Python implicit string concatenation leaves after `anyway,`.
pub fn unknown_key_notice_lines(facts: &NoticeFacts) -> Vec<String> {
    let mut lines = vec![notice_line(
        &format!(
            "⚠ '{}' is not a recognized config key — it was saved anyway, but Hermes may not read it.",
            facts.key
        ),
        NoticeColor::Yellow,
        facts.use_color,
    )];
    if facts.has_suggestion() {
        let suggestion = facts.suggestion.as_deref().unwrap_or_default();
        lines.push(notice_line(
            &format!("  Did you mean: {suggestion}"),
            NoticeColor::Yellow,
            facts.use_color,
        ));
    }
    let footer = if facts.top_level {
        "  (Custom top-level keys are supported and bridged to the environment for skills/external tools. Use --force to skip this notice.)"
    } else {
        "  (Use --force to skip this notice.)"
    };
    lines.push(notice_line(footer, NoticeColor::Dim, facts.use_color));
    lines
}

/// Compose the refusal and the post-write notice over one injected fact bundle.
pub fn notice_verdict(facts: &NoticeFacts) -> NoticeVerdict {
    let refusal = unknown_subkey_refusal(facts);
    NoticeVerdict {
        refusal_lines: refusal.split('\n').map(str::to_string).collect(),
        refusal,
        has_suggestion: facts.has_suggestion(),
        notice_lines: unknown_key_notice_lines(facts),
    }
}
