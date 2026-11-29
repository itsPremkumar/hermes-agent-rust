//! Pure decision core for APPROVAL / PERMISSION FLOW orchestration.
//!
//! This module freezes the *orchestration decisions* around a pending human
//! answer — the parts that are neither command classification nor the live
//! server→client request hub:
//!
//! * [`prompt_verdict`] — which prompt method is being raised, its default
//!   deadline and whether its answer is a secret that must never be echoed
//!   (`gateway/session_sudo_prompt.py`, `gateway/session_vault_prompt.py`,
//!   `tui_gateway/server_requests.py`, `tools/approval_context.py`).
//! * [`actor_verdict`] — who may answer a prompt, ported from
//!   `gateway/approval_actor.py::_refusal` / `may_answer`: the default `["*"]`
//!   open policy vs a narrowed `approvers` list, the slash-command floor, the
//!   requester match and the fail-closed "only admins" refusal.
//! * [`commands_verdict`] — `gateway/approval_actor.py::approval_commands`:
//!   which slash command an answer runs (an `approve` holder may also `deny`).
//! * [`selection_verdict`] — `gateway/approval_actor.py::answerable_request_ids`:
//!   escalation order (explicit id, else oldest, else all) and refusal-first
//!   checking of only the selected entries.
//! * [`answer_verdict`] — `tools/approval.py::canonical_approval_choice` plus
//!   the `prompt_dangerous_approval` result ladder: how an answered request
//!   maps to proceed / deny, with fail-closed defaults for silence and junk.
//! * [`redaction_verdict`] — the decision half of
//!   `gateway/run.py::_redact_approval_command`: apply already-computed secret
//!   spans and prove no secret value survives in the display text. The real
//!   detector/regex stays Python-owned (see PARTIAL).
//! * [`audit_verdict`] — the audit-note shape of
//!   `tools/terminal_tool.py::_run_approval_guards` and
//!   `tools/approval_provenance.py::preapproval_note`, with a final scrub that
//!   guarantees a secret is never echoed into the note.
//!
//! # Purity contract
//!
//! No socket, clock, env, config, store or profile read. Every fact (including
//! the resolved slash policy, which is profile-scoped and live in Python) is an
//! argument. Nothing here sends a frame, waits, prompts, or writes anything.
//! The live consumer is `gateway_approval::ApprovalHub`; this module only
//! decides.
//!
//! # PARTIAL — intentionally NOT ported
//!
//! * The real detectors/redactors (`detect_hardline_command`,
//!   `redact_approval_display`, `redact_credential_shapes`, ...) are complex
//!   regex engines. Like `approval_policy.rs`, this core takes their outcomes
//!   as injected facts (secret spans / secret values) and ports only the
//!   deterministic decision over them.
//! * Slash-policy resolution (`policy_for_chat_type`, `runner_answer_policy`)
//!   reads a profile's config and is profile-scoped; callers supply the already
//!   resolved policy as facts. Ambiguous-scope fail-closed (both DM and group
//!   gated → intersection) happens there, not here.
//! * The in-flight request registry, one-shot channels, frame bytes,
//!   correlation, cancel and deadline *verdict* live in
//!   `gateway_server_requests.rs` / `gateway_approval.rs`; this module exposes
//!   default *deadline numbers* only and never duplicates those rules.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Prompt methods the renderer can answer (`tui_gateway/contracts/server_requests.py`).
pub const PROMPT_METHODS: &[&str] = &[
    "approval",
    "clarify",
    "secret",
    "sudo",
    "vault.code",
    "vault.save_login",
    "vault.unlock_prompt",
];
/// Methods whose answer is a secret: never published, journaled or logged
/// (`gateway/session_sudo_prompt.py`, `gateway/session_vault_prompt.py`).
pub const SECRET_BEARING_METHODS: &[&str] = &[
    "secret",
    "sudo",
    "vault.code",
    "vault.save_login",
    "vault.unlock_prompt",
];
/// `tools/approval.py::_CHOICE_ALIASES`: every approve alias is the narrowest scope.
pub const CHOICE_ALIASES: &[(&str, &str)] =
    &[("approve", "once"), ("approved", "once"), ("allow", "once")];
/// Canonical answers that grant (`tools/approval.py`).
pub const GRANT_ANSWERS: &[&str] = &["once", "session", "always"];
/// `gateway/slash_access.py::_ALWAYS_ALLOWED_FOR_USERS`.
pub const ALWAYS_ALLOWED_FOR_USERS: &[&str] = &["help", "whoami"];
/// `gateway/approval_actor.py::_NO_REQUESTER`.
pub const NO_REQUESTER: &str = "\0no-requester";
/// `gateway/approval_actor.py::_ADMIN_ONLY` prefix.
pub const ADMIN_ONLY_PREFIX: &str = "\0admin-only:";
/// `agent/redact.py` masking sentinel used when a secret reaches a display/note.
pub const SECRET_MASK: &str = "***";
/// `tools/approval_provenance.py::_SCOPE_PHRASES`.
pub const SCOPE_PHRASES: &[(&str, &str)] = &[
    (
        "allowlist",
        "the command_allowlist entry `{rule}` in config.yaml",
    ),
    ("permanent", "an 'always' approval the user saved earlier"),
    (
        "session",
        "an approval the user gave earlier in this session",
    ),
];

// ── injected-value helpers (all reads are from caller-supplied JSON) ─────────────────────────

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn opt_s(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

fn b_or(raw: &Value, key: &str, default: bool) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

fn spans(raw: &Value, key: &str) -> Vec<(usize, usize)> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_array)
                .filter_map(|pair| {
                    let start = pair.first().and_then(Value::as_u64)? as usize;
                    let end = pair.get(1).and_then(Value::as_u64)? as usize;
                    Some((start, end))
                })
                .collect()
        })
        .unwrap_or_default()
}

// ── 1. prompt method / deadline / secret-bearing ────────────────────────────────────────────

/// `tools/approval_context.py::_get_approval_timeout` default (300 s).
const APPROVAL_TIMEOUT_S: u64 = 300;
/// `gateway/session_server_requests.py::REQUEST_TIMEOUT_S` / sudo prompt (120 s).
const SUDO_TIMEOUT_S: u64 = 120;
/// `gateway/session_vault_prompt.py` unlock deadline (120 s).
const UNLOCK_TIMEOUT_S: u64 = 120;
/// `gateway/session_vault_prompt.py` save-login / code deadline (180 s).
const VAULT_CODE_TIMEOUT_S: u64 = 180;

/// Default deadline for a prompt method. An unknown method gets 0 — in the
/// server-request protocol `timeout=0` returns immediately, so an unrecognised
/// prompt fails closed instead of parking the agent forever.
pub fn deadline_seconds(method: &str) -> u64 {
    match method {
        "approval" | "clarify" => APPROVAL_TIMEOUT_S,
        "secret" | "sudo" => SUDO_TIMEOUT_S,
        "vault.unlock_prompt" => UNLOCK_TIMEOUT_S,
        "vault.save_login" | "vault.code" => VAULT_CODE_TIMEOUT_S,
        _ => 0,
    }
}

/// True when the answer to this method is a secret that must never be echoed.
pub fn is_secret_bearing(method: &str) -> bool {
    SECRET_BEARING_METHODS.contains(&method)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PromptFacts {
    #[serde(default)]
    pub method: String,
}

impl PromptFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            method: s(raw, "method"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptVerdict {
    pub method: String,
    pub deadline_seconds: u64,
    pub secret_bearing: bool,
}

pub fn prompt_verdict(facts: &PromptFacts) -> PromptVerdict {
    PromptVerdict {
        method: facts.method.clone(),
        deadline_seconds: deadline_seconds(&facts.method),
        secret_bearing: is_secret_bearing(&facts.method),
    }
}

// ── 2. actor authority (gateway/approval_actor.py::_refusal) ─────────────────────────────────

/// One prompt's recorded authority plus the answering actor. The slash policy
/// is supplied already resolved because it is profile-scoped at call time.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ActorFacts {
    #[serde(default)]
    pub actor_id: String,
    #[serde(default = "default_true")]
    pub admitted: bool,
    /// False models `_authority_refusal`'s empty / non-dict authority.
    #[serde(default = "default_true")]
    pub has_authority: bool,
    #[serde(default)]
    pub requester_id: String,
    #[serde(default)]
    pub requester_name: String,
    /// Already coerced by `_coerce_id_list`; `"*"` means the open default.
    #[serde(default)]
    pub approvers: Vec<String>,
    #[serde(default)]
    pub policy_enabled: bool,
    #[serde(default)]
    pub admin_user_ids: Vec<String>,
    #[serde(default)]
    pub user_allowed_commands: Vec<String>,
    /// The command(s) the answer would run (`approval_commands(choice)`).
    #[serde(default)]
    pub commands: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for ActorFacts {
    fn default() -> Self {
        Self {
            actor_id: String::new(),
            admitted: true,
            has_authority: true,
            requester_id: String::new(),
            requester_name: String::new(),
            approvers: Vec::new(),
            policy_enabled: false,
            admin_user_ids: Vec::new(),
            user_allowed_commands: Vec::new(),
            commands: Vec::new(),
        }
    }
}

impl ActorFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            actor_id: s(raw, "actor_id"),
            admitted: b_or(raw, "admitted", true),
            has_authority: b_or(raw, "has_authority", true),
            requester_id: s(raw, "requester_id"),
            requester_name: s(raw, "requester_name"),
            approvers: strings(raw, "approvers"),
            policy_enabled: b(raw, "policy_enabled"),
            admin_user_ids: strings(raw, "admin_user_ids"),
            user_allowed_commands: strings(raw, "user_allowed_commands"),
            commands: strings(raw, "commands"),
        }
    }
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// `SlashAccessPolicy.is_admin`: gating disabled makes everyone an admin.
fn is_admin(facts: &ActorFacts, actor: &str) -> bool {
    !facts.policy_enabled
        || (!actor.is_empty() && facts.admin_user_ids.iter().any(|id| id == actor))
}

/// `SlashAccessPolicy.user_runnable_commands`: an `approve` holder may `deny`.
fn user_runnable(facts: &ActorFacts, command: &str) -> bool {
    facts.user_allowed_commands.iter().any(|cmd| cmd == command)
        || (command == "deny"
            && facts
                .user_allowed_commands
                .iter()
                .any(|cmd| cmd == "approve"))
}

/// `SlashAccessPolicy.can_run`.
fn can_run(facts: &ActorFacts, actor: &str, command: &str) -> bool {
    is_admin(facts, actor)
        || (!command.is_empty()
            && (ALWAYS_ALLOWED_FOR_USERS.contains(&command) || user_runnable(facts, command)))
}

/// `gateway/approval_actor.py::_refusal`: `None` = allowed, else what the
/// failing check names. Order: slash floor first, then requester/approver/admin.
pub fn actor_refusal(facts: &ActorFacts) -> Option<String> {
    if !facts.has_authority {
        return if facts.admitted {
            None
        } else {
            Some(NO_REQUESTER.to_string())
        };
    }
    let actor = facts.actor_id.trim();
    if facts.approvers.iter().any(|approver| approver == "*") {
        if !facts.commands.is_empty()
            && facts.policy_enabled
            && !facts
                .commands
                .iter()
                .any(|command| can_run(facts, actor, command))
        {
            return Some(format!("{}{}", ADMIN_ONLY_PREFIX, facts.commands[0]));
        }
        if facts.admitted {
            return None;
        }
    }
    if !actor.is_empty()
        && (actor == facts.requester_id
            || facts.approvers.iter().any(|approver| approver == actor)
            || facts.admin_user_ids.iter().any(|id| id == actor))
    {
        return None;
    }
    Some(if !facts.requester_name.is_empty() {
        facts.requester_name.clone()
    } else if !facts.requester_id.is_empty() {
        facts.requester_id.clone()
    } else {
        NO_REQUESTER.to_string()
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActorVerdict {
    pub allowed: bool,
    pub refusal: Option<String>,
}

pub fn actor_verdict(facts: &ActorFacts) -> ActorVerdict {
    let refusal = actor_refusal(facts);
    ActorVerdict {
        allowed: refusal.is_none(),
        refusal,
    }
}

// ── 3. approval commands (gateway/approval_actor.py::approval_commands) ─────────────────────

/// The slash command an approval answer runs. A `deny` answer needs the
/// `deny` command, anything else needs `approve`, and a pre-check (unknown
/// choice) checks both.
pub fn approval_commands(choice: Option<&str>) -> Vec<String> {
    match choice {
        None => vec!["approve".to_string(), "deny".to_string()],
        Some("deny") => vec!["deny".to_string()],
        Some(_) => vec!["approve".to_string()],
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CommandsFacts {
    #[serde(default)]
    pub choice: Option<String>,
}

impl CommandsFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            choice: opt_s(raw, "choice"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandsVerdict {
    pub commands: Vec<String>,
}

pub fn commands_verdict(facts: &CommandsFacts) -> CommandsVerdict {
    CommandsVerdict {
        commands: approval_commands(facts.choice.as_deref()),
    }
}

// ── 4. escalation / selection (gateway/approval_actor.py::answerable_request_ids) ────────────

/// One pending entry: an id and the authority recorded when it was raised.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SelectionEntry {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub actor: ActorFacts,
}

impl SelectionEntry {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            request_id: s(raw, "request_id"),
            actor: raw
                .get("actor")
                .filter(|value| value.is_object())
                .map(ActorFacts::from_value)
                .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SelectionFacts {
    #[serde(default)]
    pub entries: Vec<SelectionEntry>,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub resolve_all: bool,
}

impl SelectionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            entries: raw
                .get("entries")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(SelectionEntry::from_value).collect())
                .unwrap_or_default(),
            request_id: s(raw, "request_id"),
            resolve_all: b(raw, "resolve_all"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SelectionVerdict {
    pub request_ids: Vec<String>,
    pub refusal: Option<String>,
}

/// Select the entries the resolver would check: explicit id, else all, else
/// oldest — then refuse on the FIRST selected entry that may not be answered.
/// Only selected entries are checked, so another requester's queued approval
/// never blocks this one.
pub fn selection_verdict(facts: &SelectionFacts) -> SelectionVerdict {
    let selected: Vec<&SelectionEntry> = if !facts.request_id.is_empty() {
        facts
            .entries
            .iter()
            .filter(|entry| entry.request_id == facts.request_id)
            .collect()
    } else if facts.resolve_all {
        facts.entries.iter().collect()
    } else {
        facts.entries.iter().take(1).collect()
    };
    for entry in &selected {
        if let Some(refusal) = actor_refusal(&entry.actor) {
            return SelectionVerdict {
                request_ids: Vec::new(),
                refusal: Some(refusal),
            };
        }
    }
    SelectionVerdict {
        request_ids: selected
            .into_iter()
            .map(|entry| entry.request_id.clone())
            .collect(),
        refusal: None,
    }
}

// ── 5. answer → proceed / deny (tools/approval.py) ──────────────────────────────────────────

/// `tools/approval.py::canonical_approval_choice`: non-strings are `""`
/// (refused and hashable); aliases collapse to the narrowest scope `once`.
pub fn canonical_choice(value: &Value) -> String {
    let Some(raw) = value.as_str() else {
        return String::new();
    };
    let normalized = raw.trim().to_ascii_lowercase();
    CHOICE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == normalized)
        .map(|(_, canonical)| (*canonical).to_string())
        .unwrap_or(normalized)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AnswerFacts {
    #[serde(default)]
    pub choice: Value,
}

impl AnswerFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            choice: value_or_null(raw, "choice"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnswerVerdict {
    pub canonical: String,
    pub outcome: String,
    pub reason: String,
    pub approved_run: bool,
    pub persist: String,
}

/// Map a settled answer to proceed / deny. Silence (`timeout`, `cancelled`)
/// and junk answers always deny — a missing or unrecognised response is never
/// consent. Grant scopes persist only for `session` / `always`; `once` and the
/// approve aliases are one operation.
pub fn answer_verdict(facts: &AnswerFacts) -> AnswerVerdict {
    let canonical = canonical_choice(&facts.choice);
    let (outcome, reason, approved_run, persist) = match canonical.as_str() {
        "once" => ("proceed", "approved", true, "none"),
        "session" => ("proceed", "approved", true, "session"),
        "always" => ("proceed", "approved", true, "always"),
        "deny" => ("deny", "denied", false, "none"),
        "timeout" => ("deny", "timeout", false, "none"),
        "cancelled" => ("deny", "cancelled", false, "none"),
        _ => ("deny", "unrecognized", false, "none"),
    };
    AnswerVerdict {
        canonical,
        outcome: outcome.to_string(),
        reason: reason.to_string(),
        approved_run,
        persist: persist.to_string(),
    }
}

// ── 6. prompt redaction (gateway/run.py::_redact_approval_command) ───────────────────────────

/// Display-redaction decision. The secret spans are byte ranges already found
/// by the Python-owned detector, mirroring how `approval_policy.rs` injects
/// detector outcomes.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RedactionFacts {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub secret_spans: Vec<(usize, usize)>,
    #[serde(default)]
    pub secret_values: Vec<String>,
    #[serde(default = "default_mask")]
    pub mask: String,
}

fn default_mask() -> String {
    SECRET_MASK.to_string()
}

impl Default for RedactionFacts {
    fn default() -> Self {
        Self {
            command: String::new(),
            secret_spans: Vec::new(),
            secret_values: Vec::new(),
            mask: default_mask(),
        }
    }
}

impl RedactionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            command: s(raw, "command"),
            secret_spans: spans(raw, "secret_spans"),
            secret_values: strings(raw, "secret_values"),
            mask: {
                let mask = s(raw, "mask");
                if mask.is_empty() {
                    default_mask()
                } else {
                    mask
                }
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RedactionVerdict {
    pub display: String,
    pub leaked: bool,
}

/// Replace each non-overlapping secret span with the mask, in ascending order,
/// then prove no injected secret value survives in the display. The `leaked`
/// flag is a fail-closed assertion for callers, not a permission to emit text.
pub fn redaction_verdict(facts: &RedactionFacts) -> RedactionVerdict {
    let bytes = facts.command.as_bytes();
    let mut ranges = facts.secret_spans.clone();
    ranges.sort();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut cursor = 0usize;
    for (raw_start, raw_end) in ranges {
        let start = raw_start.min(bytes.len());
        let end = raw_end.max(start).min(bytes.len());
        if start < cursor {
            continue;
        }
        out.extend_from_slice(&bytes[cursor..start]);
        out.extend_from_slice(facts.mask.as_bytes());
        cursor = end;
    }
    out.extend_from_slice(&bytes[cursor..]);
    let display = String::from_utf8_lossy(&out).into_owned();
    let leaked = facts
        .secret_values
        .iter()
        .any(|secret| !secret.is_empty() && display.contains(secret));
    RedactionVerdict { display, leaked }
}

// ── 7. audit note (tools/terminal_tool.py / tools/approval_provenance.py) ────────────────────

/// One `pre_approved` provenance entry.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AuditEntry {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub rule: String,
}

impl AuditEntry {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            description: s(raw, "description"),
            scope: s(raw, "scope"),
            rule: s(raw, "rule"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AuditFacts {
    /// `user`, `smart`, `pre_approved` or anything else (no note).
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub entries: Vec<AuditEntry>,
    /// Models the `[Command interrupted]` marker check at the call site.
    #[serde(default)]
    pub interrupted: bool,
    /// Any secret still present here is scrubbed before the note is returned.
    #[serde(default)]
    pub secret_values: Vec<String>,
}

impl AuditFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            kind: s(raw, "kind"),
            description: s(raw, "description"),
            entries: raw
                .get("entries")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(AuditEntry::from_value).collect())
                .unwrap_or_default(),
            interrupted: b(raw, "interrupted"),
            secret_values: strings(raw, "secret_values"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuditVerdict {
    pub note: Option<String>,
    pub approved_run: bool,
}

fn preapproval_note(entries: &[AuditEntry]) -> String {
    let flagged = entries
        .iter()
        .map(|entry| entry.description.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    let mut reasons: Vec<String> = Vec::new();
    for entry in entries {
        let phrase = SCOPE_PHRASES
            .iter()
            .find(|(scope, _)| *scope == entry.scope.as_str())
            .map(|(_, template)| template.replace("{rule}", &entry.rule))
            .unwrap_or_else(|| entry.description.clone());
        let phrase = if entries.len() > 1 {
            format!("{}: {}", entry.description, phrase)
        } else {
            phrase
        };
        if !reasons.contains(&phrase) {
            reasons.push(phrase);
        }
    }
    format!(
        "Command was flagged ({}) and auto-approved by {}.",
        flagged,
        reasons.join("; ")
    )
}

/// Build the audit note and scrub any injected secret value from it. An
/// interrupted approved run keeps the note but must never imply success
/// (`tools/terminal_tool_result.py`).
pub fn audit_verdict(facts: &AuditFacts) -> AuditVerdict {
    let (mut note, approved_run) = match facts.kind.as_str() {
        "user" => (
            format!(
                "Command required approval ({}) and was approved by the user.",
                facts.description
            ),
            true,
        ),
        "smart" => (
            format!(
                "Command was flagged ({}) and auto-approved by smart approval.",
                facts.description
            ),
            false,
        ),
        "pre_approved" => (preapproval_note(&facts.entries), false),
        _ => {
            return AuditVerdict {
                note: None,
                approved_run: false,
            };
        }
    };
    if facts.interrupted {
        note = format!("{}, then interrupted.", note.trim_end_matches('.'));
    }
    for secret in &facts.secret_values {
        if !secret.is_empty() && note.contains(secret) {
            note = note.replace(secret, SECRET_MASK);
        }
    }
    AuditVerdict {
        note: Some(note),
        approved_run,
    }
}

// ── unit tests ───────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn authority(actor: &str, approvers: &[&str], requester: &str) -> ActorFacts {
        ActorFacts {
            actor_id: actor.to_string(),
            approvers: approvers.iter().map(|value| value.to_string()).collect(),
            requester_id: requester.to_string(),
            requester_name: "Alice".to_string(),
            commands: vec!["approve".to_string(), "deny".to_string()],
            ..ActorFacts::default()
        }
    }

    #[test]
    fn prompt_deadlines_and_secret_bearing() {
        assert_eq!(deadline_seconds("approval"), 300);
        assert_eq!(deadline_seconds("sudo"), 120);
        assert_eq!(deadline_seconds("vault.save_login"), 180);
        assert_eq!(deadline_seconds("bogus"), 0);
        assert!(is_secret_bearing("vault.code"));
        assert!(!is_secret_bearing("clarify"));
        for method in PROMPT_METHODS {
            assert!(deadline_seconds(method) > 0);
        }
    }

    #[test]
    fn wildcard_answers_anyone_admitted() {
        let verdict = actor_verdict(&authority("bob", &["*"], "alice"));
        assert!(verdict.allowed);
        assert_eq!(verdict.refusal, None);
    }

    #[test]
    fn narrowed_approvers_fail_closed() {
        let verdict = actor_verdict(&authority("bob", &[], "alice"));
        assert!(!verdict.allowed);
        assert_eq!(verdict.refusal.as_deref(), Some("Alice"));
        let verdict = actor_verdict(&authority("alice", &[], "alice"));
        assert!(verdict.allowed);
    }

    #[test]
    fn slash_floor_refuses_first() {
        let mut facts = authority("bob", &["*"], "alice");
        facts.policy_enabled = true;
        facts.commands = vec!["approve".to_string()];
        assert_eq!(
            actor_refusal(&facts).as_deref(),
            Some("\0admin-only:approve")
        );
        facts.user_allowed_commands = vec!["approve".to_string()];
        assert_eq!(actor_refusal(&facts), None);
    }

    #[test]
    fn selection_checks_only_the_oldest_entry() {
        let first = authority("bob", &[], "alice");
        let second = authority("alice", &[], "alice");
        let facts = SelectionFacts {
            entries: vec![
                SelectionEntry {
                    request_id: "r1".to_string(),
                    actor: first,
                },
                SelectionEntry {
                    request_id: "r2".to_string(),
                    actor: second,
                },
            ],
            ..SelectionFacts::default()
        };
        let verdict = selection_verdict(&facts);
        assert_eq!(verdict.refusal.as_deref(), Some("Alice"));
        assert!(verdict.request_ids.is_empty());
        let facts = SelectionFacts {
            request_id: "r2".to_string(),
            ..facts
        };
        assert_eq!(
            selection_verdict(&facts).request_ids,
            vec!["r2".to_string()]
        );
    }

    #[test]
    fn answers_fail_closed_on_silence_and_junk() {
        for raw in ["timeout", "cancelled", "deny", "bogus"] {
            let verdict = answer_verdict(&AnswerFacts { choice: json!(raw) });
            assert_eq!(verdict.outcome, "deny", "{raw}");
            assert!(!verdict.approved_run);
        }
        let once = answer_verdict(&AnswerFacts {
            choice: json!("approve"),
        });
        assert_eq!(once.canonical, "once");
        assert_eq!(once.outcome, "proceed");
        assert_eq!(once.persist, "none");
        let always = answer_verdict(&AnswerFacts {
            choice: json!("always"),
        });
        assert_eq!(always.persist, "always");
        assert!(always.approved_run);
        let junk = answer_verdict(&AnswerFacts {
            choice: json!(["approve"]),
        });
        assert_eq!(junk.canonical, "");
        assert_eq!(junk.reason, "unrecognized");
    }

    #[test]
    fn redaction_never_leaks_a_secret() {
        let command = "curl --token abc123 -d @key";
        let facts = RedactionFacts {
            command: command.to_string(),
            secret_spans: vec![(13, 19)],
            secret_values: vec!["abc123".to_string()],
            ..RedactionFacts::default()
        };
        let verdict = redaction_verdict(&facts);
        assert!(!verdict.leaked);
        assert!(verdict.display.contains("***"));
        assert!(!verdict.display.contains("abc123"));
    }

    #[test]
    fn audit_note_scrubs_secrets_and_keeps_failure_signed() {
        let facts = AuditFacts {
            kind: "user".to_string(),
            description: "send token abc123".to_string(),
            interrupted: true,
            secret_values: vec!["abc123".to_string()],
            ..AuditFacts::default()
        };
        let verdict = audit_verdict(&facts);
        let note = verdict.note.expect("note");
        assert!(note.contains("then interrupted."));
        assert!(!note.contains("abc123"));
        assert!(verdict.approved_run);
        assert!(
            audit_verdict(&AuditFacts {
                kind: "none".to_string(),
                ..AuditFacts::default()
            })
            .note
            .is_none()
        );
    }
}
