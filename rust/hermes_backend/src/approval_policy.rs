//! F8 approval / permission policy — pure decision helpers.
//!
//! This is a side-effect-free model of the vocabulary and gate order behind
//! Hermes' terminal approval system. It freezes the *decision shapes* only:
//!
//! * [`ApprovalMode`] — `manual` / `smart` / `off`, the canonical names in
//!   `hermes_cli/approval_mode.py::VALID_APPROVAL_MODES`. [`parse_mode`] is the
//!   strict CLI validation (unknown -> `None`, surfaced as a usage error);
//!   [`normalize_mode`] is the lenient config-load rule in
//!   `tools/approval_context.py::_normalize_approval_mode` (unknown -> `manual`).
//!   [`normalize_mode_bool`] ports that helper's YAML-1.1 bool alias (bare
//!   `off` loads as `False`); [`parse_binary_mode`] ports the wider
//!   `approve`/`off`/`allow`/`yes` alias set of `_binary_approval_mode`.
//! * [`Verdict`] — the five verdict names and four exit codes documented in
//!   `hermes_cli/approvals_test.py` (`_VERDICT_EXIT`, `EXIT_*`).
//!   [`verdict_from_exit_code`] inverts that table (first name wins for the
//!   three deny codes that share exit 3).
//! * [`classify_call`] — a pure, injected-facts port of the seven-gate order
//!   in `hermes_cli/approvals_test.py::evaluate_command`.
//! * [`group_approval_batch`] — the consecutive-terminal grouping of
//!   `agent/terminal_approval_batch.py::terminal_approval_runs`.
//! * [`suggest_policy`] — the aggregation/ranking of
//!   `hermes_cli/approvals_suggest.py::build_proposals`, plus its pure
//!   `derive_glob` / `is_unsafe_class` filters.
//!
//! # Purity contract
//!
//! No subprocess, TTY, filesystem, environment or clock reads. Every fact is
//! an argument. Nothing here runs a command, prompts a human, reads config or
//! writes an allowlist.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The real detectors (`detect_hardline_command`, `detect_dangerous_command`,
//!   `_should_skip_container_guards`, ...) are not pure; their outcomes arrive
//!   in [`PolicyFacts`]. Gate *order* and precedence are ported, detection is not.
//! * `_has_allowlist_shell_operator` is a quote-aware scanner with several
//!   interpreter-reinterpretation branches; this module keeps a conservative
//!   reduction over the same shell control characters, sufficient for the
//!   simple commands used by the parity fixtures.
//! * `normalize_command` (home-prefix rewriting) and `redact_sensitive_text`
//!   stay Python-owned: callers supply already-normalized command strings.
//! * The batch slot machinery (threads, contextvars, condition variables) is
//!   not modelled; only the pure grouping / eligibility / guard-key facts are.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

// ── 1. Approval mode ─────────────────────────────────────────────────────────

/// Canonical persistent approval modes (`hermes_cli/approval_mode.py`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ApprovalMode {
    Manual,
    Smart,
    Off,
}

impl ApprovalMode {
    pub const ALL: [ApprovalMode; 3] = [Self::Manual, Self::Smart, Self::Off];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Smart => "smart",
            Self::Off => "off",
        }
    }

    /// Strict parse of a requested mode: trim + case-fold, then exact match.
    /// Mirrors `run_approval_mode_command`, where an unrecognised value is a
    /// usage error rather than a silent fallback.
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "manual" => Some(Self::Manual),
            "smart" => Some(Self::Smart),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Lenient config-load normalization (`_normalize_approval_mode`): unknown
    /// values fall back to `manual`, the fail-closed default.
    pub fn normalize(raw: &str) -> Self {
        Self::parse(raw).unwrap_or(Self::Manual)
    }
}

/// Strict mode parse: `None` for anything not in `VALID_APPROVAL_MODES`.
pub fn parse_mode(raw: &str) -> Option<ApprovalMode> {
    ApprovalMode::parse(raw)
}

/// Lenient mode normalization with the `manual` fallback.
pub fn normalize_mode(raw: &str) -> ApprovalMode {
    ApprovalMode::normalize(raw)
}

/// YAML 1.1 alias handled by `_normalize_approval_mode`: a bare `off` loads as
/// the boolean `False`, while `True` is not a valid mode and means `manual`.
pub fn normalize_mode_bool(value: bool) -> ApprovalMode {
    if value {
        ApprovalMode::Manual
    } else {
        ApprovalMode::Off
    }
}

/// The binary gate vocabulary of `_binary_approval_mode` (`approve` / `deny`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BinaryApproval {
    Approve,
    Deny,
}

impl BinaryApproval {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }
}

/// Port of `_binary_approval_mode`'s value test: exactly these four aliases
/// approve; anything else (including absent/invalid) denies.
pub fn parse_binary_mode(raw: &str) -> BinaryApproval {
    match raw.trim().to_ascii_lowercase().as_str() {
        "approve" | "off" | "allow" | "yes" => BinaryApproval::Approve,
        _ => BinaryApproval::Deny,
    }
}

// ── 2. Verdicts and exit codes ───────────────────────────────────────────────

/// Every verdict documented by `hermes_cli/approvals_test.py`. `Usage` is not
/// a decision — it is the one exit code (1) without a verdict name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    Allow,
    AskApproval,
    HardlineDeny,
    UserDeny,
    ScanIncompleteDeny,
    Usage,
}

impl Verdict {
    pub const ALL: [Verdict; 6] = [
        Self::Allow,
        Self::AskApproval,
        Self::HardlineDeny,
        Self::UserDeny,
        Self::ScanIncompleteDeny,
        Self::Usage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::AskApproval => "ask-approval",
            Self::HardlineDeny => "hardline-deny",
            Self::UserDeny => "user-deny",
            Self::ScanIncompleteDeny => "scan-incomplete-deny",
            Self::Usage => "usage",
        }
    }

    /// Python's `_VERDICT_EXIT` plus `EXIT_USAGE`.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Usage => 1,
            Self::AskApproval => 2,
            Self::HardlineDeny | Self::UserDeny | Self::ScanIncompleteDeny => 3,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|verdict| verdict.as_str() == raw.trim())
    }
}

/// Invert the documented exit codes. Three verdict names share code 3, so the
/// first one in declaration order (`hardline-deny`) is the canonical result;
/// the concrete deny kind is carried separately by [`Decision`].
pub fn verdict_from_exit_code(code: u8) -> Option<Verdict> {
    Verdict::ALL
        .iter()
        .copied()
        .find(|verdict| verdict.exit_code() == code)
}

// ── 3. classify_call ─────────────────────────────────────────────────────────

/// The abstract decision shared with the hook engine: severity grows in
/// declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DecisionAction {
    Allow,
    Ask,
    Deny,
}

impl DecisionAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// Facts read from the tool call arguments (the guard key's command text and
/// environment type). Detector outcomes belong in [`PolicyFacts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFacts {
    pub command: String,
    pub env_type: String,
}

impl CallFacts {
    pub fn new(command: impl Into<String>, env_type: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            env_type: env_type.into(),
        }
    }
}

/// Injected outcomes of the real (non-pure) detectors and config gates, in the
/// same order `evaluate_command` consults them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicyFacts {
    /// `_should_skip_container_guards(env_type, has_host_access)`.
    pub container_guards_skipped: bool,
    /// Container path's only exception: `approvals.deny` still fires.
    pub container_deny: Option<String>,
    /// `detect_hardline_command` description.
    pub hardline: Option<String>,
    /// `_check_sudo_stdin_guard` description.
    pub sudo_stdin: Option<String>,
    /// `_match_user_deny_rule` pattern.
    pub user_deny: Option<String>,
    /// `hardline_scan_incomplete(command)`.
    pub scan_incomplete: bool,
    /// `--yolo` / session yolo / `approvals.mode: off`.
    pub bypass: bool,
    /// `_command_matches_permanent_allowlist(command)`.
    pub allowlisted: bool,
    /// `detect_dangerous_command` description.
    pub dangerous: Option<String>,
}

/// One decision: the abstract action, the Python verdict name, a stable
/// gate/reason token and the matched rule (when one decided it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub action: DecisionAction,
    pub verdict: Verdict,
    pub reason: String,
    pub rule: Option<String>,
}

fn decide(
    action: DecisionAction,
    verdict: Verdict,
    reason: &str,
    rule: Option<String>,
) -> Decision {
    let text = match &rule {
        Some(matched) => format!("{reason}|{matched}"),
        None => reason.to_string(),
    };
    Decision {
        action,
        verdict,
        reason: text,
        rule,
    }
}

impl Decision {
    /// Stable JSON projection used by the parity fixtures.
    pub fn to_json(&self) -> Value {
        json!({
            "action": self.action.as_str(),
            "verdict": self.verdict.as_str(),
            "reason": self.reason,
            "rule": self.rule,
        })
    }
}

/// Pure seven-gate classification, mirroring the order in
/// `hermes_cli/approvals_test.py::evaluate_command`:
/// container-skip -> hardline -> sudo-stdin -> user-deny -> yolo/off bypass ->
/// permanent allowlist -> dangerous pattern -> default allow.
pub fn classify_call(tool_name: &str, args_facts: &CallFacts, policy: &PolicyFacts) -> Decision {
    // The command-guard pipeline is terminal-only; other tools have no command
    // to scan. Keep the call facts in the signature so callers pass one shape.
    let _ = (&args_facts.command, &args_facts.env_type);
    if tool_name.trim() != "terminal" {
        return decide(DecisionAction::Allow, Verdict::Allow, "non-terminal", None);
    }

    // 1. Isolated container backends skip every guard except approvals.deny.
    if policy.container_guards_skipped {
        return match &policy.container_deny {
            Some(rule) => decide(
                DecisionAction::Deny,
                Verdict::UserDeny,
                "user-deny",
                Some(rule.clone()),
            ),
            None => decide(
                DecisionAction::Allow,
                Verdict::Allow,
                "container-skip",
                None,
            ),
        };
    }

    // 2. Hardline blocklist — never bypassable, even under yolo/off.
    if let Some(rule) = &policy.hardline {
        return decide(
            DecisionAction::Deny,
            Verdict::HardlineDeny,
            "hardline-deny",
            Some(rule.clone()),
        );
    }

    // 3. Sudo-stdin guard — unconditional, like the hardline floor.
    if let Some(rule) = &policy.sudo_stdin {
        return decide(
            DecisionAction::Deny,
            Verdict::HardlineDeny,
            "sudo-stdin",
            Some(rule.clone()),
        );
    }

    // 4. User-defined approvals.deny rules — fire before yolo/off.
    if let Some(rule) = &policy.user_deny {
        return decide(
            DecisionAction::Deny,
            Verdict::UserDeny,
            "user-deny",
            Some(rule.clone()),
        );
    }

    // 5. Yolo / mode=off bypass. A command the scan could not finish is
    //    human-only, so the bypass refuses it instead of allowing it.
    if policy.bypass {
        if policy.scan_incomplete {
            return decide(
                DecisionAction::Deny,
                Verdict::ScanIncompleteDeny,
                "scan-incomplete-deny",
                None,
            );
        }
        return decide(DecisionAction::Allow, Verdict::Allow, "bypass", None);
    }

    // 6. Permanent allowlist, never for a scan-incomplete command.
    if !policy.scan_incomplete && policy.allowlisted {
        return decide(DecisionAction::Allow, Verdict::Allow, "allowlist", None);
    }

    // 7. Dangerous-pattern detection would prompt a human.
    if let Some(rule) = &policy.dangerous {
        return decide(
            DecisionAction::Ask,
            Verdict::AskApproval,
            "dangerous",
            Some(rule.clone()),
        );
    }

    decide(DecisionAction::Allow, Verdict::Allow, "default", None)
}

// ── 4. Batch grouping ────────────────────────────────────────────────────────

/// One recorded tool call in a sequential batch. `command` is the resolved
/// guard command (after the trailing-`&` rewrite); `parse_error` mirrors a
/// malformed parsed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCall {
    pub name: String,
    pub parse_error: bool,
    pub call_id: String,
    pub command: String,
    pub env_type: String,
    pub has_host_access: bool,
}

impl ApprovalCall {
    pub fn new(
        name: impl Into<String>,
        parse_error: bool,
        call_id: impl Into<String>,
        command: impl Into<String>,
        env_type: impl Into<String>,
        has_host_access: bool,
    ) -> Self {
        Self {
            name: name.into(),
            parse_error,
            call_id: call_id.into(),
            command: command.into(),
            env_type: env_type.into(),
            has_host_access,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "parse_error": self.parse_error,
            "call_id": self.call_id,
            "command": self.command,
            "env_type": self.env_type,
            "has_host_access": self.has_host_access,
        })
    }
}

fn is_terminal(call: &ApprovalCall) -> bool {
    call.name == "terminal" && !call.parse_error
}

/// Pure port of `terminal_approval_runs`: `groupby(calls, key=is_terminal)` —
/// adjacent valid terminals form one run; each nonterminal or malformed call
/// is a barrier and becomes its own run.
pub fn group_approval_batch(calls: &[ApprovalCall]) -> Vec<Vec<ApprovalCall>> {
    let mut groups: Vec<Vec<ApprovalCall>> = Vec::new();
    let mut current_key: Option<bool> = None;
    for call in calls {
        let key = is_terminal(call);
        if current_key != Some(key) {
            groups.push(Vec::new());
            current_key = Some(key);
        }
        if let Some(group) = groups.last_mut() {
            group.push(call.clone());
        }
    }
    groups
}

/// The eligibility gate in `terminal_approval_batch(...)`: at least two calls,
/// all terminal and parseable, with non-empty, unique call ids.
pub fn batch_is_eligible(calls: &[ApprovalCall]) -> bool {
    if calls.len() < 2 || calls.iter().any(|call| !is_terminal(call)) {
        return false;
    }
    let mut ids = BTreeSet::new();
    for call in calls {
        if call.call_id.trim().is_empty() || !ids.insert(call.call_id.as_str()) {
            return false;
        }
    }
    true
}

/// The guard key used by `consume_prepared_guard`:
/// `(command, env_type, has_host_access)`.
pub fn guard_key(call: &ApprovalCall) -> (String, String, bool) {
    (
        call.command.clone(),
        call.env_type.clone(),
        call.has_host_access,
    )
}

// ── 5. Policy suggestions ────────────────────────────────────────────────────

/// One `(command, dangerous-class description)` record from approval history.
/// The command is already normalized by the caller (home rewriting / redaction
/// are Python-owned).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestRecord {
    pub command: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProposalKind {
    Glob,
    Class,
}

impl ProposalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Glob => "glob",
            Self::Class => "class",
        }
    }
}

/// One ranked allowlist proposal (`approvals_suggest.py::Proposal`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyProposal {
    pub pattern: String,
    pub kind: ProposalKind,
    pub count: usize,
    pub classes: BTreeSet<String>,
    pub examples: Vec<String>,
}

impl PolicyProposal {
    pub fn to_json(&self) -> Value {
        json!({
            "pattern": self.pattern,
            "kind": self.kind.as_str(),
            "count": self.count,
            "classes": self.classes.iter().cloned().collect::<Vec<_>>(),
            "examples": self.examples,
        })
    }
}

// Literal half of `_UNSAFE_CLASS_PATTERNS` (the regex-specific entries are
// represented by `UNSAFE_WORD_PATTERNS` and the two special cases below).
const UNSAFE_LITERAL_PATTERNS: &[&str] = &[
    "delete",
    "destro",
    "wipe",
    "format",
    "block device",
    "fork bomb",
    "kill all",
    "self-termination",
    "shutdown",
    "reboot",
    "privilege",
    "credential",
    "system config",
    "system file",
    "writable",
    "overwrite",
    "in-place edit",
    "registry",
    "pipe",
    "obfuscation",
    "remote content",
    "remote script",
    "heredoc",
    "encoded",
    "command substitution",
    "process substitution",
    "hardline",
    "too complex to scan",
];

// Python's `\b...\b` entries; matched with ASCII/Unicode word boundaries.
const UNSAFE_WORD_PATTERNS: &[&str] = &["rm", "disk", "dd", "sudo", "ssh", "sql", "chown", "chmod"];

const UNSAFE_ROOT_BINARIES: &[&str] = &[
    "rm", "rmdir", "unlink", "shred", "dd", "fdisk", "parted", "wipefs", "sudo", "doas", "su",
    "chmod", "chown", "chgrp", "kill", "killall", "pkill", "halt", "shutdown", "reboot",
    "poweroff", "init", "del", "format", "truncate", "mkswap",
];
const UNSAFE_ROOT_PREFIXES: &[&str] = &["mkfs"];

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Case-insensitive `\\bword\\b` match over Unicode scalar values.
fn contains_word(haystack: &str, word: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let needle: Vec<char> = word.to_ascii_lowercase().chars().collect();
    if needle.is_empty() || needle.len() > chars.len() {
        return false;
    }
    for start in 0..=chars.len() - needle.len() {
        if chars[start..start + needle.len()] != needle[..] {
            continue;
        }
        let before_ok = start == 0 || !is_word_char(chars[start - 1]);
        let after = start + needle.len();
        let after_ok = after == chars.len() || !is_word_char(chars[after]);
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

/// Python's `shell.rc` pattern: `shell`, any one character, then `rc`.
fn contains_shell_rc(lower: &str) -> bool {
    lower.match_indices("shell").any(|(index, _)| {
        let rest = &lower[index + "shell".len()..];
        let mut chars = rest.chars();
        chars.next().is_some() && chars.next() == Some('r') && chars.next() == Some('c')
    })
}

/// Port of `is_unsafe_class`: a dangerous-class description is never proposed
/// when it matches the fixed exclusion list (regex list reduced to literal /
/// word-boundary / two special forms; no regex dependency).
pub fn is_unsafe_class(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    if UNSAFE_LITERAL_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
        || UNSAFE_WORD_PATTERNS
            .iter()
            .any(|word| contains_word(&lower, word))
    {
        return true;
    }
    // `kill (?:all )?process` matches both "kill process" and "kill all process".
    lower.contains("kill process")
        || lower.contains("kill all process")
        || contains_shell_rc(&lower)
}

/// Port of `_unsafe_root_binary`: last path segment, case-folded, exact set or
/// `mkfs` prefix.
pub fn unsafe_root_binary(token: &str) -> bool {
    let lowered = token.to_ascii_lowercase();
    let base = lowered.rsplit('/').next().unwrap_or(lowered.as_str());
    UNSAFE_ROOT_BINARIES.contains(&base)
        || UNSAFE_ROOT_PREFIXES
            .iter()
            .any(|prefix| base.starts_with(prefix))
}

fn is_shell_control(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | ';' | '&' | '|' | '<' | '>' | '`' | '$' | '(' | ')'
    )
}

/// Conservative reduction of `_has_allowlist_shell_operator`: quote-aware
/// detection of unquoted shell control characters and unterminated quotes.
/// The interpreter-reinterpretation branches are not modelled (see PARTIAL).
pub fn has_allowlist_shell_operator(command: &str) -> bool {
    let chars: Vec<char> = command.chars().collect();
    let mut quote: Option<char> = None;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' && quote != Some('\'') {
            index += 2;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else if active == '"' && (ch == '`' || ch == '$') {
                return true; // expansion stays active inside double quotes
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '$' => {
                if chars.get(index + 1).is_some_and(|next| *next == '(') {
                    return true;
                }
            }
            '(' | ')' | '{' => {}
            other if is_shell_control(other) => return true,
            _ => {}
        }
        index += 1;
    }
    quote.is_some()
}

/// Port of `derive_glob`: a narrow `git push *` glob for simple commands;
/// `None` for compound commands and commands anchored on an unsafe binary.
pub fn derive_glob(normalized: &str) -> Option<String> {
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    if has_allowlist_shell_operator(normalized)
        || tokens.is_empty()
        || unsafe_root_binary(tokens[0])
    {
        return None;
    }
    if tokens.len() == 1 {
        return Some(tokens[0].to_string());
    }
    let second = tokens[1];
    if second.starts_with('-') || second.chars().any(|ch| "*?[$".contains(ch)) {
        return Some(format!("{} *", tokens[0]));
    }
    Some(format!("{} {} *", tokens[0], second))
}

fn add_example(proposal: &mut PolicyProposal, command: &str) {
    let trimmed = command.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let short: String = if chars.len() > 100 {
        chars[..97].iter().collect::<String>() + "..."
    } else {
        trimmed.to_string()
    };
    if !proposal.examples.contains(&short) && proposal.examples.len() < 3 {
        proposal.examples.push(short);
    }
}

/// Pure aggregation/ranking of `build_proposals`. Records are already
/// normalized; home rewriting and redaction stay Python-owned.
pub fn suggest_policy(
    records: &[SuggestRecord],
    existing: &[String],
    min_count: usize,
    limit: usize,
) -> Vec<PolicyProposal> {
    let existing: BTreeSet<&str> = existing.iter().map(String::as_str).collect();
    let mut by_pattern: BTreeMap<(String, ProposalKind), PolicyProposal> = BTreeMap::new();

    for record in records {
        if is_unsafe_class(&record.description) {
            continue;
        }
        let command = record.command.as_str();
        let (pattern, kind) = match derive_glob(command) {
            Some(glob) => (glob, ProposalKind::Glob),
            None => (record.description.clone(), ProposalKind::Class),
        };
        if existing.contains(pattern.as_str()) {
            continue;
        }
        let proposal = by_pattern
            .entry((pattern.clone(), kind))
            .or_insert_with(|| PolicyProposal {
                pattern,
                kind,
                count: 0,
                classes: BTreeSet::new(),
                examples: Vec::new(),
            });
        proposal.count += 1;
        proposal.classes.insert(record.description.clone());
        add_example(proposal, command);
    }

    let mut ranked: Vec<PolicyProposal> = by_pattern
        .into_values()
        .filter(|proposal| proposal.count >= min_count.max(1))
        .collect();
    ranked.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    ranked.truncate(limit.max(1));
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_vocabulary_and_aliases() {
        assert_eq!(parse_mode(" SMART "), Some(ApprovalMode::Smart));
        assert_eq!(parse_mode("auto"), None);
        assert_eq!(normalize_mode("auto"), ApprovalMode::Manual);
        assert_eq!(normalize_mode("OFF"), ApprovalMode::Off);
        assert_eq!(normalize_mode_bool(false), ApprovalMode::Off);
        assert_eq!(normalize_mode_bool(true), ApprovalMode::Manual);
        assert_eq!(parse_binary_mode(" YES "), BinaryApproval::Approve);
        assert_eq!(parse_binary_mode("manual"), BinaryApproval::Deny);
        for mode in ApprovalMode::ALL {
            assert_eq!(parse_mode(mode.as_str()), Some(mode));
        }
    }

    #[test]
    fn verdict_exit_codes_invert_fail_closed() {
        assert_eq!(verdict_from_exit_code(0), Some(Verdict::Allow));
        assert_eq!(verdict_from_exit_code(1), Some(Verdict::Usage));
        assert_eq!(verdict_from_exit_code(2), Some(Verdict::AskApproval));
        assert_eq!(verdict_from_exit_code(3), Some(Verdict::HardlineDeny));
        assert_eq!(verdict_from_exit_code(9), None);
        for verdict in Verdict::ALL {
            assert!(verdict_from_exit_code(verdict.exit_code()).is_some());
        }
    }

    #[test]
    fn gate_precedence_is_preserved() {
        let call = CallFacts::new("sudo rm -rf /", "local");
        let facts = PolicyFacts {
            hardline: Some("destructive".to_string()),
            user_deny: Some("sudo*".to_string()),
            bypass: true,
            dangerous: Some("dangerous pattern".to_string()),
            ..PolicyFacts::default()
        };
        let decision = classify_call("terminal", &call, &facts);
        assert_eq!(decision.action, DecisionAction::Deny);
        assert_eq!(decision.verdict, Verdict::HardlineDeny);
        assert!(decision.reason.starts_with("hardline-deny|"));

        let bypass = PolicyFacts {
            bypass: true,
            dangerous: Some("dangerous pattern".to_string()),
            ..PolicyFacts::default()
        };
        assert_eq!(classify_call("terminal", &call, &bypass).reason, "bypass");
        assert_eq!(
            classify_call("read_file", &call, &PolicyFacts::default()).reason,
            "non-terminal"
        );
    }

    #[test]
    fn batch_grouping_and_eligibility() {
        let calls = vec![
            ApprovalCall::new("terminal", false, "a", "echo a", "local", false),
            ApprovalCall::new("terminal", false, "b", "echo b", "local", false),
            ApprovalCall::new("read_file", false, "c", "", "local", false),
            ApprovalCall::new("terminal", false, "d", "echo d", "local", false),
        ];
        let groups = group_approval_batch(&calls);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[1][0].name, "read_file");
        assert_eq!(groups[2].len(), 1);
        assert!(!batch_is_eligible(&calls));
        assert!(batch_is_eligible(&calls[..2]));
        assert_eq!(
            guard_key(&calls[0]),
            ("echo a".to_string(), "local".to_string(), false)
        );
    }

    #[test]
    fn suggestion_filters_and_ranking() {
        assert!(is_unsafe_class("recursive delete"));
        assert!(is_unsafe_class("kill all processes"));
        assert!(!is_unsafe_class("push to remote"));
        assert_eq!(
            derive_glob("git push origin main"),
            Some("git push *".to_string())
        );
        assert_eq!(
            derive_glob("python -m pytest"),
            Some("python *".to_string())
        );
        assert_eq!(derive_glob("git push && echo ok"), None);
        assert!(unsafe_root_binary("/usr/bin/rm"));

        let records = vec![
            SuggestRecord {
                command: "git push origin main".to_string(),
                description: "push".to_string(),
            },
            SuggestRecord {
                command: "git push origin dev".to_string(),
                description: "push".to_string(),
            },
            SuggestRecord {
                command: "rm -rf tmp".to_string(),
                description: "recursive delete".to_string(),
            },
        ];
        let proposals = suggest_policy(&records, &[], 2, 20);
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].pattern, "git push *");
        assert_eq!(proposals[0].count, 2);
    }
}
