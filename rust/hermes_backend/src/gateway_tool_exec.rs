//! Pure decision core for SAFE TOOL EXECUTION — the policy layer a real native
//! executor must apply *before* it is allowed to spawn anything.
//!
//! Sources of truth (read with `ast` by `migration/gen_gateway_tool_exec_fixtures.py`):
//!   * `tools/terminal_tool.py` — command validation (`_plan_execution`), cwd policy
//!     (`_resolve_command_cwd`, `record_session_cwd`), timeout (`FOREGROUND_MAX_TIMEOUT`,
//!     `_PRE_EXEC_GUARD_MIN_TIMEOUT_S`), approval gating (`_run_approval_guards`).
//!   * `tools/terminal_tool_guards.py` — `_validate_workdir` allowlist, `_blocked_json`.
//!   * `tools/environments/local.py` + `local_env_policy.py` — sanitized env
//!     (`_filter_secret_env`, `_scrub_credentials`, `_HERMES_FORCE_` unwrapping).
//!   * `tools/tool_output_limits.py` + `tool_output_truncate.py` — output byte cap and the
//!     40/60 head/tail truncation plan.
//!   * `tools/registry.py` — `check_fn` / toolset availability, profile-scoped cache.
//!   * `gateway/session_controls.py` + `session_server_requests.py` +
//!     `gateway/session_sudo_prompt.py` — approval / sudo / clarify capabilities and the
//!     fail-closed answer rule (no viewer, no callback, timeout -> no answer).
//!
//! # Purity contract
//!
//! No subprocess, socket, filesystem, environment or clock reads. Every fact is an argument;
//! the Python mirror in `migration/` replays the same cases byte-for-byte. This module
//! **never reports success without an affirmative capability answer**: when a prompt is
//! needed and no capability/answer is injected, the verdict is `deny`, never `execute`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Command *detection* (dangerous patterns, gateway lifecycle, self-repo guards) is not
//!   pure; its boolean outcome arrives in [`PromptNeeds`]. The gate order is ported.
//! * `check_fn` probing, TTL/grace caching and viewer fanout are side effects; their outcomes
//!   arrive as [`ToolExecFacts::check_fn_ok`], [`ToolExecFacts::toolset_enabled`] and
//!   [`CapabilityFacts`]. The constants are pinned so drift is caught by the freshness guard.
//! * The real collector spills to disk; here only the *plan* (head/tail/notice) is decided.
//! * The live executor seam is `hermes_backend::tools::CommandSink`; this module is the policy
//!   gate that must run before that sink is invoked (see the module doc in `tools.rs:8182`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Timeout used when the caller supplies none (`TERMINAL_TIMEOUT` default, `_get_env_config`).
pub const DEFAULT_TIMEOUT_S: u64 = 180;
/// Foreground timeout hard cap (`FOREGROUND_MAX_TIMEOUT`). Above it a command is promoted to a
/// tracked background process instead of being refused.
pub const FOREGROUND_MAX_TIMEOUT_S: u64 = 600;
/// Floor on the pre-exec guard's share of the command deadline (`_PRE_EXEC_GUARD_MIN_TIMEOUT_S`).
pub const PRE_EXEC_GUARD_MIN_TIMEOUT_S: u64 = 30;
/// Default tool-output cap (`tool_output_limits.DEFAULT_MAX_BYTES`).
pub const DEFAULT_OUTPUT_BYTE_CAP: usize = 50_000;
/// Head fraction of the truncation window (`tool_output_truncate.HEAD_RATIO`).
pub const HEAD_RATIO: f64 = 0.4;
/// Sudo / approval / clarify viewer round-trip timeout (`SUDO_TIMEOUT_S`, `REQUEST_TIMEOUT_S`).
pub const SUDO_TIMEOUT_S: u64 = 120;
pub const REQUEST_TIMEOUT_S: u64 = 120;
/// `registry.check_fn` cache/grace/probe constants, pinned for the freshness guard. The probe
/// outcome itself is injected as `check_fn_ok`.
pub const CHECK_FN_TTL_SECONDS: f64 = 30.0;
pub const CHECK_FN_FAILURE_GRACE_SECONDS: f64 = 60.0;
pub const CHECK_FN_PROBE_TIMEOUT_SECONDS: f64 = 10.0;
/// `_HERMES_PROVIDER_ENV_FORCE_PREFIX` — trusted extras unwrap this to the real name.
pub const FORCE_ENV_PREFIX: &str = "_HERMES_FORCE_";

// ── Facts ─────────────────────────────────────────────────────────────────────

/// One environment entry as it will be handed to the child, in injection order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvEntry {
    pub key: String,
    pub value: String,
}

impl EnvEntry {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// Whether a prompt capability exists on this thread/session. `false` is the fail-closed
/// default: no CLI callback and no attached viewer means the prompt cannot be answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityFacts {
    pub approval: bool,
    pub sudo: bool,
    pub clarify: bool,
}

/// Outcomes of the gate detectors (which are not pure). `force=True` in Python sets all three
/// to `false` and marks the run pre-approved via [`AnswerFacts::approval`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptNeeds {
    pub approval: bool,
    pub sudo: bool,
    pub clarify: bool,
}

/// Injected answers. An absent answer means "no viewer replied / timed out / was interrupted"
/// and always denies when the corresponding need is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAnswer {
    Approved,
    Denied,
    Pending,
}

impl ApprovalAnswer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Pending => "pending",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerFacts {
    pub approval: Option<ApprovalAnswer>,
    /// Non-empty sudo password was returned by the viewer/callback.
    pub sudo_password: bool,
    /// Non-empty clarify answer was returned by the viewer.
    pub clarify_answer: bool,
}

/// `process_manage` teardown intent. `None` for a normal command execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeardownAction {
    #[default]
    None,
    Kill,
    ForceKill,
    Close,
}

impl TeardownAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Kill => "kill",
            Self::ForceKill => "force_kill",
            Self::Close => "close",
        }
    }
}

/// Every input to one safe-execution decision. Nothing here is read from the process.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolExecFacts {
    /// Tool name (`terminal`, `process_manage`, ...).
    pub tool: String,
    /// Raw argument object, kept for provenance and for the live executor's own validation.
    pub args: Value,
    /// Resolved command string, or `None` when the tool is not command-bearing.
    pub command: Option<String>,
    /// Python `type(command).__name__` — distinguishes a missing value from a wrong type.
    pub command_type: String,
    /// Whether this tool invocation actually runs a command. When false, the command/cwd/
    /// allowlist gates are skipped (e.g. `process_manage(action="list")`).
    pub command_bearing: bool,
    /// Resolved working directory (the validated `workdir` / session cwd).
    pub cwd: String,
    /// Workspace root, injected by the caller. Empty disables the escape check.
    pub allowed_root: String,
    /// Injected permanent-allowlist globs. Empty disables the allowlist gate.
    pub allow_commands: Vec<String>,
    /// Injected user-deny globs; first match decides.
    pub deny_commands: Vec<String>,
    pub background: bool,
    /// Requested timeout; `Some(0)` or negative is rejected before deadline math.
    pub timeout: Option<i64>,
    pub default_timeout: u64,
    pub max_foreground_timeout: u64,
    /// Output byte cap; `0` means [`DEFAULT_OUTPUT_BYTE_CAP`].
    pub output_byte_cap: usize,
    /// Total bytes the command would emit (injected; `0` means nothing to truncate).
    pub output_bytes: usize,
    /// Base environment, in stable injection order. Read by the caller, never by this module.
    pub env: Vec<EnvEntry>,
    /// Additional names to strip (plugin/scope owned), matched case-insensitively.
    pub env_keys_to_strip: Vec<String>,
    /// Whether `_HERMES_FORCE_<NAME>` entries unwrap to `<NAME>` (trusted extras only).
    pub env_unwrap_force: bool,
    pub capabilities: CapabilityFacts,
    pub needs: PromptNeeds,
    pub answers: AnswerFacts,
    /// Injected result of the toolset availability gate.
    pub toolset_enabled: bool,
    /// Injected `check_fn` verdict (already TTL/grace resolved by the registry).
    pub check_fn_ok: bool,
    /// Profile scope the call is bound to; never inferred from ambient state.
    pub profile_scope: String,
    pub teardown_action: TeardownAction,
    pub process_owned_by_session: bool,
    pub force: bool,
}

// ── Verdict ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecAction {
    Execute,
    Deny,
}

impl ExecAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Execute => "execute",
            Self::Deny => "deny",
        }
    }
}

/// Typed denial reason. A deny is always accompanied by a concrete reason — never a silent
/// fall-through to "execute".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    ToolUnavailable,
    MissingCommand,
    InvalidCommand,
    UnsafeCwd,
    CwdEscape,
    ExplicitDeny,
    NotAllowlisted,
    NonPositiveTimeout,
    ApprovalNoCapability,
    ApprovalNoAnswer,
    ApprovalPending,
    ApprovalDenied,
    SudoNoCapability,
    SudoNoAnswer,
    ClarifyNoCapability,
    ClarifyNoAnswer,
    ProcessNotOwned,
}

impl DenyReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolUnavailable => "tool_unavailable",
            Self::MissingCommand => "missing_command",
            Self::InvalidCommand => "invalid_command",
            Self::UnsafeCwd => "unsafe_cwd",
            Self::CwdEscape => "cwd_escape",
            Self::ExplicitDeny => "explicit_deny",
            Self::NotAllowlisted => "not_allowlisted",
            Self::NonPositiveTimeout => "non_positive_timeout",
            Self::ApprovalNoCapability => "approval_no_capability",
            Self::ApprovalNoAnswer => "approval_no_answer",
            Self::ApprovalPending => "approval_pending",
            Self::ApprovalDenied => "approval_denied",
            Self::SudoNoCapability => "sudo_no_capability",
            Self::SudoNoAnswer => "sudo_no_answer",
            Self::ClarifyNoCapability => "clarify_no_capability",
            Self::ClarifyNoAnswer => "clarify_no_answer",
            Self::ProcessNotOwned => "process_not_owned",
        }
    }
}

/// The 40/60 head/tail truncation plan (`tool_output_truncate.py`). The notice rides on top of
/// the cap; `head_bytes + tail_bytes == cap_bytes` exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputPlan {
    pub cap_bytes: usize,
    pub total_bytes: usize,
    pub truncated: bool,
    pub head_bytes: usize,
    pub tail_bytes: usize,
    pub omitted_bytes: usize,
    pub notice: String,
}

/// One prompt gate the command must clear before spawning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Approval,
    Sudo,
    Clarify,
}

impl CapabilityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Sudo => "sudo",
            Self::Clarify => "clarify",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptRequirement {
    pub kind: CapabilityKind,
    pub capability_present: bool,
    pub answered: bool,
    pub satisfied: bool,
    pub timeout_s: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequirement {
    pub needed: bool,
    /// Fixed order: approval, sudo, clarify. Only entries whose need is set are present.
    pub prompts: Vec<PromptRequirement>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeardownVerdict {
    pub action: TeardownAction,
    pub allowed: bool,
    pub reason: Option<DenyReason>,
}

/// Full decision shape. Field order is the wire/replay order and is pinned by the fixtures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolExecVerdict {
    pub action: ExecAction,
    pub deny_reason: Option<DenyReason>,
    pub reason_detail: Option<String>,
    pub tool: String,
    pub cwd: String,
    pub effective_timeout_s: u64,
    pub promoted_to_background: bool,
    pub output_plan: OutputPlan,
    pub env_projection: Vec<EnvEntry>,
    pub approval: ApprovalRequirement,
    pub teardown: TeardownVerdict,
    pub profile_scope: String,
}

// ── Pure helpers ──────────────────────────────────────────────────────────────

fn comma_group(n: usize) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (index, digit) in digits.bytes().enumerate() {
        if index > 0 && (len - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit as char);
    }
    out
}

/// Port of `truncation_notice` + `head_tail_split` with `unit="bytes"`. The real Python caps
/// characters and labels them "chars"; this core caps bytes for the native executor and pins the
/// label in the fixtures so a unit change cannot slip through silently.
pub fn output_truncation_plan(total_bytes: usize, cap_bytes: usize) -> OutputPlan {
    let cap = if cap_bytes == 0 {
        DEFAULT_OUTPUT_BYTE_CAP
    } else {
        cap_bytes
    };
    let head_bytes = (cap as f64 * HEAD_RATIO) as usize;
    let tail_bytes = cap - head_bytes;
    let truncated = total_bytes > cap;
    let omitted_bytes = if truncated {
        total_bytes.saturating_sub(head_bytes + tail_bytes)
    } else {
        0
    };
    let notice = if truncated {
        format!(
            "\n\n... [OUTPUT TRUNCATED - {} bytes omitted out of {} total] ...\n\n",
            comma_group(omitted_bytes),
            comma_group(total_bytes)
        )
    } else {
        String::new()
    };
    OutputPlan {
        cap_bytes: cap,
        total_bytes,
        truncated,
        head_bytes,
        tail_bytes,
        omitted_bytes,
        notice,
    }
}

/// Lexical path components; `..` pops a previous component or is kept as an escape marker.
fn lexical_components(path: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|last| last != "..") {
                    out.pop();
                } else {
                    out.push("..".to_string());
                }
            }
            segment => out.push(segment.to_string()),
        }
    }
    out
}

/// Pure workspace-escape check: the resolved cwd must stay under the injected root. No `stat`,
/// no symlink resolution — the live executor re-checks with the real filesystem.
pub fn cwd_within_root(cwd: &str, root: &str) -> bool {
    if root.trim().is_empty() {
        return true;
    }
    let resolved = lexical_components(cwd);
    let anchor = lexical_components(root);
    if anchor.iter().any(|part| part == "..") || resolved.len() < anchor.len() {
        return false;
    }
    resolved
        .iter()
        .zip(anchor.iter())
        .all(|(part, expected)| part == expected)
}

/// First character rejected by `_validate_workdir`'s allowlist, if any.
pub fn unsafe_cwd_char(cwd: &str) -> Option<char> {
    cwd.chars().find(|ch| {
        let code = *ch as u32;
        code < 32 || code == 127 || !(ch.is_alphanumeric() || "/\\:_-.~ +@=,".contains(*ch))
    })
}

/// Small glob matcher for the injected allow/deny lists: `*` matches any run of characters,
/// every other character is literal. No regex dependency, deterministic backtracking.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let hay: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut retry = 0usize;
    while ti < hay.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == hay[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star = Some(pi);
            pi += 1;
            retry = ti;
        } else if let Some(mark) = star {
            retry += 1;
            pi = mark + 1;
            ti = retry;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

fn is_internal_secret(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("HERMES_BRIDGED_") {
        return true;
    }
    if upper.starts_with("AUXILIARY_")
        && (upper.ends_with("_API_KEY") || upper.ends_with("_BASE_URL"))
    {
        return true;
    }
    if upper == "HERMES_MODEL_API_KEY" || upper == "HERMES_DELEGATION_API_KEY" {
        return true;
    }
    if (upper.starts_with("HERMES_CUSTOM_") || upper.starts_with("HERMES_PROVIDER_"))
        && upper.ends_with("_API_KEY")
    {
        return true;
    }
    upper.starts_with("GATEWAY_RELAY_")
        && (upper.ends_with("_SECRET") || upper.ends_with("_KEY") || upper.ends_with("_TOKEN"))
}

/// Project the injected environment through the sanitizer rules. Output is sorted by folded
/// key (deterministic across platforms); a folded duplicate keeps the last injected value.
pub fn project_env(facts: &ToolExecFacts) -> Vec<EnvEntry> {
    let strip: std::collections::BTreeSet<String> = facts
        .env_keys_to_strip
        .iter()
        .map(|key| key.to_ascii_uppercase())
        .collect();
    let mut kept: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for entry in &facts.env {
        let mut key = entry.key.clone();
        let mut upper = key.to_ascii_uppercase();
        if upper.starts_with(FORCE_ENV_PREFIX) {
            if !facts.env_unwrap_force {
                continue;
            }
            key = key[FORCE_ENV_PREFIX.len()..].to_string();
            upper = key.to_ascii_uppercase();
            if is_internal_secret(&key) {
                continue;
            }
        } else if strip.contains(&upper) || is_internal_secret(&key) {
            continue;
        }
        kept.insert(upper, entry.value.clone());
    }
    kept.into_iter()
        .map(|(folded, value)| EnvEntry { key: folded, value })
        .collect()
}

fn approval_requirement(facts: &ToolExecFacts) -> ApprovalRequirement {
    let mut prompts = Vec::new();
    if facts.needs.approval {
        let answered = facts.answers.approval.is_some();
        prompts.push(PromptRequirement {
            kind: CapabilityKind::Approval,
            capability_present: facts.capabilities.approval,
            answered,
            satisfied: facts.capabilities.approval
                && matches!(facts.answers.approval, Some(ApprovalAnswer::Approved)),
            timeout_s: REQUEST_TIMEOUT_S,
        });
    }
    if facts.needs.sudo {
        prompts.push(PromptRequirement {
            kind: CapabilityKind::Sudo,
            capability_present: facts.capabilities.sudo,
            answered: facts.answers.sudo_password,
            satisfied: facts.capabilities.sudo && facts.answers.sudo_password,
            timeout_s: SUDO_TIMEOUT_S,
        });
    }
    if facts.needs.clarify {
        prompts.push(PromptRequirement {
            kind: CapabilityKind::Clarify,
            capability_present: facts.capabilities.clarify,
            answered: facts.answers.clarify_answer,
            satisfied: facts.capabilities.clarify && facts.answers.clarify_answer,
            timeout_s: REQUEST_TIMEOUT_S,
        });
    }
    let needed = !prompts.is_empty();
    let note = if facts.needs.approval
        && matches!(facts.answers.approval, Some(ApprovalAnswer::Approved))
    {
        Some("Command required approval and was approved by the user.".to_string())
    } else {
        None
    };
    ApprovalRequirement {
        needed,
        prompts,
        note,
    }
}

fn teardown_verdict(facts: &ToolExecFacts) -> TeardownVerdict {
    let action = facts.teardown_action;
    let allowed = match action {
        TeardownAction::None => true,
        TeardownAction::Kill | TeardownAction::Close => facts.process_owned_by_session,
        TeardownAction::ForceKill => facts.process_owned_by_session || facts.force,
    };
    TeardownVerdict {
        action,
        allowed,
        reason: if allowed {
            None
        } else {
            Some(DenyReason::ProcessNotOwned)
        },
    }
}

fn first_deny(
    slot: &mut Option<(DenyReason, Option<String>)>,
    reason: DenyReason,
    detail: Option<String>,
) {
    if slot.is_none() {
        *slot = Some((reason, detail));
    }
}

/// Decide whether the tool may be handed to a live executor. Deny reasons are checked in a
/// fixed order (availability -> command -> cwd -> deny list -> timeout -> allowlist -> prompts
/// -> teardown) so the result is deterministic and a higher-priority gate always wins.
pub fn decide(facts: &ToolExecFacts) -> ToolExecVerdict {
    let output_plan = output_truncation_plan(facts.output_bytes, facts.output_byte_cap);
    let env_projection = project_env(facts);
    let approval = approval_requirement(facts);
    let teardown = teardown_verdict(facts);

    let mut deny: Option<(DenyReason, Option<String>)> = None;

    if !facts.toolset_enabled || !facts.check_fn_ok {
        first_deny(
            &mut deny,
            DenyReason::ToolUnavailable,
            Some(facts.tool.clone()),
        );
    }

    if facts.command_bearing {
        if facts.command_type != "str" {
            if facts.command_type == "NoneType" || facts.command.is_none() {
                first_deny(&mut deny, DenyReason::MissingCommand, None);
            } else {
                first_deny(
                    &mut deny,
                    DenyReason::InvalidCommand,
                    Some(facts.command_type.clone()),
                );
            }
        }

        if let Some(ch) = unsafe_cwd_char(&facts.cwd) {
            first_deny(&mut deny, DenyReason::UnsafeCwd, Some(ch.to_string()));
        } else if !cwd_within_root(&facts.cwd, &facts.allowed_root) {
            first_deny(&mut deny, DenyReason::CwdEscape, Some(facts.cwd.clone()));
        }

        if let Some(command) = &facts.command {
            for pattern in &facts.deny_commands {
                if glob_matches(pattern, command) {
                    first_deny(&mut deny, DenyReason::ExplicitDeny, Some(pattern.clone()));
                    break;
                }
            }
        }

        if facts.timeout.is_some_and(|value| value <= 0) {
            first_deny(&mut deny, DenyReason::NonPositiveTimeout, None);
        }

        if let Some(command) = &facts.command {
            if !facts.allow_commands.is_empty()
                && !facts
                    .allow_commands
                    .iter()
                    .any(|pattern| glob_matches(pattern, command))
            {
                first_deny(&mut deny, DenyReason::NotAllowlisted, Some(command.clone()));
            }
        }
    }

    for prompt in &approval.prompts {
        if prompt.satisfied {
            continue;
        }
        let reason = match prompt.kind {
            CapabilityKind::Approval => match facts.answers.approval {
                None if !prompt.capability_present => DenyReason::ApprovalNoCapability,
                None => DenyReason::ApprovalNoAnswer,
                Some(ApprovalAnswer::Pending) => DenyReason::ApprovalPending,
                Some(ApprovalAnswer::Denied) => DenyReason::ApprovalDenied,
                Some(ApprovalAnswer::Approved) => DenyReason::ApprovalNoCapability,
            },
            CapabilityKind::Sudo => {
                if prompt.capability_present {
                    DenyReason::SudoNoAnswer
                } else {
                    DenyReason::SudoNoCapability
                }
            }
            CapabilityKind::Clarify => {
                if prompt.capability_present {
                    DenyReason::ClarifyNoAnswer
                } else {
                    DenyReason::ClarifyNoCapability
                }
            }
        };
        first_deny(&mut deny, reason, Some(prompt.kind.as_str().to_string()));
    }

    if let Some(reason) = teardown.reason {
        first_deny(
            &mut deny,
            reason,
            Some(teardown.action.as_str().to_string()),
        );
    }

    let effective_timeout_s = facts
        .timeout
        .filter(|value| *value > 0)
        .map(|value| value as u64)
        .unwrap_or(facts.default_timeout);
    let promoted_to_background = !facts.background
        && facts
            .timeout
            .is_some_and(|value| value > 0 && value as u64 > facts.max_foreground_timeout);

    let (action, deny_reason, reason_detail) = match deny {
        Some((reason, detail)) => (ExecAction::Deny, Some(reason), detail),
        None => (ExecAction::Execute, None, None),
    };

    ToolExecVerdict {
        action,
        deny_reason,
        reason_detail,
        tool: facts.tool.clone(),
        cwd: facts.cwd.clone(),
        effective_timeout_s,
        promoted_to_background,
        output_plan,
        env_projection,
        approval,
        teardown,
        profile_scope: facts.profile_scope.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> ToolExecFacts {
        ToolExecFacts {
            tool: "terminal".to_string(),
            args: json!({"command": "echo hi"}),
            command: Some("echo hi".to_string()),
            command_type: "str".to_string(),
            command_bearing: true,
            cwd: "/workspace".to_string(),
            allowed_root: "/workspace".to_string(),
            default_timeout: DEFAULT_TIMEOUT_S,
            toolset_enabled: true,
            check_fn_ok: true,
            ..ToolExecFacts::default()
        }
    }

    #[test]
    fn clean_call_executes_with_default_timeout() {
        let verdict = decide(&base());
        assert_eq!(verdict.action, ExecAction::Execute);
        assert_eq!(verdict.deny_reason, None);
        assert_eq!(verdict.effective_timeout_s, DEFAULT_TIMEOUT_S);
        assert!(!verdict.promoted_to_background);
    }

    #[test]
    fn prompt_without_capability_fails_closed() {
        let mut facts = base();
        facts.needs.approval = true;
        let verdict = decide(&facts);
        assert_eq!(verdict.action, ExecAction::Deny);
        assert_eq!(verdict.deny_reason, Some(DenyReason::ApprovalNoCapability));
        assert!(!verdict.approval.prompts[0].satisfied);
    }

    #[test]
    fn prompt_with_capability_but_no_answer_fails_closed() {
        let mut facts = base();
        facts.needs.sudo = true;
        facts.capabilities.sudo = true;
        let verdict = decide(&facts);
        assert_eq!(verdict.deny_reason, Some(DenyReason::SudoNoAnswer));
    }

    #[test]
    fn approved_run_executes_with_note() {
        let mut facts = base();
        facts.needs.approval = true;
        facts.capabilities.approval = true;
        facts.answers.approval = Some(ApprovalAnswer::Approved);
        let verdict = decide(&facts);
        assert_eq!(verdict.action, ExecAction::Execute);
        assert!(verdict.approval.note.is_some());
    }

    #[test]
    fn cwd_escape_and_metacharacters_are_rejected() {
        let mut facts = base();
        facts.cwd = "../../etc".to_string();
        assert_eq!(decide(&facts).deny_reason, Some(DenyReason::CwdEscape));
        facts.cwd = "/workspace/a;rm".to_string();
        assert_eq!(decide(&facts).deny_reason, Some(DenyReason::UnsafeCwd));
    }

    #[test]
    fn timeout_cap_promotes_but_zero_denies() {
        let mut facts = base();
        facts.timeout = Some(900);
        let verdict = decide(&facts);
        assert_eq!(verdict.action, ExecAction::Execute);
        assert!(verdict.promoted_to_background);
        assert_eq!(verdict.effective_timeout_s, 900);
        facts.timeout = Some(0);
        assert_eq!(
            decide(&facts).deny_reason,
            Some(DenyReason::NonPositiveTimeout)
        );
    }

    #[test]
    fn env_projection_strips_secrets_and_unwraps_trusted_force_keys() {
        let mut facts = base();
        facts.env = vec![
            EnvEntry::new("PATH", "/usr/bin"),
            EnvEntry::new("OPENAI_API_KEY", "secret"),
            EnvEntry::new("AUXILIARY_X_API_KEY", "secret"),
            EnvEntry::new("_HERMES_FORCE_GH_TOKEN", "cli-token"),
        ];
        facts.env_unwrap_force = true;
        facts.env_keys_to_strip = vec!["OPENAI_API_KEY".into(), "AUXILIARY_X_API_KEY".into()];
        let projection = project_env(&facts);
        assert_eq!(
            projection,
            vec![
                EnvEntry::new("GH_TOKEN", "cli-token"),
                EnvEntry::new("PATH", "/usr/bin"),
            ]
        );
    }

    #[test]
    fn output_plan_is_a_40_60_window_with_omitted_count() {
        let plan = output_truncation_plan(125_000, 50_000);
        assert!(plan.truncated);
        assert_eq!(plan.head_bytes, 20_000);
        assert_eq!(plan.tail_bytes, 30_000);
        assert_eq!(plan.omitted_bytes, 75_000);
        assert!(
            plan.notice
                .contains("75,000 bytes omitted out of 125,000 total")
        );
    }

    #[test]
    fn glob_matcher_supports_trailing_star() {
        assert!(glob_matches("git push *", "git push origin main"));
        assert!(glob_matches("git", "git"));
        assert!(!glob_matches("git push *", "git pull"));
    }
}
