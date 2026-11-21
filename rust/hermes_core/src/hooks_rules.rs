//! Pure hooks/rules evaluation engine (the F8-Plugin *rule* subset).
//!
//! This is a side-effect-free model of the decision layer around Hermes' hook
//! system. It ports the deterministic vocabulary and matching/decision shapes
//! of the real hooks into a function of injected facts only:
//!
//! * [`HookEvent`] — the event names in `hermes_cli.plugins.VALID_HOOKS` and the
//!   synthetic payload table `hermes_cli.hooks._DEFAULT_PAYLOADS`.
//! * [`HookRule::matcher`] — an optional glob/exact match on `tool_name`. The
//!   real shell-hook matcher (`agent.shell_hooks._ToolMatcherMixin.matches_tool`)
//!   is a regex `fullmatch`; this subset deliberately reduces it to glob/exact
//!   so it stays pure and trivially reproducible (see PARTIAL below).
//! * [`HookAction`] — `allow` / `deny` / `ask`, the abstract decision vocabulary
//!   behind the real hook directives (`block` / `modify` / `approve` /
//!   `continue` in `agent.shell_hooks._parse_pre_tool_call` and the approval
//!   verdicts in `hermes_cli.approvals_test._VERDICT_EXIT`).
//! * [`evaluate_hooks`] — ordered evaluation of injected rules: higher
//!   `priority` first, declaration order as the tie-break, first decisive rule
//!   wins.
//! * [`merge_hook_results`] — combine results from several hook sources:
//!   `deny` > `ask` > `allow`, with a deterministic (sorted, deduplicated)
//!   reason string.
//!
//! # Purity contract
//!
//! No env reads, no filesystem, no subprocess, no clock, no process-global
//! state. Every fact is an argument. Nothing here executes a hook, loads a
//! plugin, prompts for approval, or reads `config.yaml`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * No real hook subprocess execution, plugin dispatch, allowlist/consent,
//!   stdin payload serialization or stdout directive parsing — those live in
//!   `agent.shell_hooks` / `hermes_cli.plugins` and are not pure.
//! * The real matcher is a regex `fullmatch` with literal-equality fallback;
//!   this subset supports only `*` / `?` globs and exact strings (no `[class]`,
//!   no alternation). The `tool_name` is passed in, never taken from argv.
//! * The real system has observer/transform directives (`modify`, `context`,
//!   `continue`, ...) and a multi-gate approval pipeline with its own severity
//!   ordering. This subset models only the three abstract actions above.

use serde_json::{Value, json};

/// Hook event names, mirroring the canonical list in
/// `hermes_cli.plugins.VALID_HOOKS` (the subset with a stable decision shape).
///
/// Declaration order is significant: it is used as the deterministic tie-break
/// when merging results with the same reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookEvent {
    PreToolCall,
    PostToolCall,
    PreLlmCall,
    PostLlmCall,
    PreVerify,
    PreApiRequest,
    PostApiRequest,
    PreAuxiliaryCall,
    PostAuxiliaryCall,
    OnSessionStart,
    OnSessionOpen,
    OnSessionEnd,
    OnSessionFinalize,
    OnSessionReset,
    OnSessionDelete,
    SubagentStart,
    SubagentStop,
    PreGatewayDispatch,
    PostGatewayAdmission,
    AgentLoopStopped,
}

impl HookEvent {
    /// Every event in canonical declaration order.
    pub const ALL: [HookEvent; 20] = [
        HookEvent::PreToolCall,
        HookEvent::PostToolCall,
        HookEvent::PreLlmCall,
        HookEvent::PostLlmCall,
        HookEvent::PreVerify,
        HookEvent::PreApiRequest,
        HookEvent::PostApiRequest,
        HookEvent::PreAuxiliaryCall,
        HookEvent::PostAuxiliaryCall,
        HookEvent::OnSessionStart,
        HookEvent::OnSessionOpen,
        HookEvent::OnSessionEnd,
        HookEvent::OnSessionFinalize,
        HookEvent::OnSessionReset,
        HookEvent::OnSessionDelete,
        HookEvent::SubagentStart,
        HookEvent::SubagentStop,
        HookEvent::PreGatewayDispatch,
        HookEvent::PostGatewayAdmission,
        HookEvent::AgentLoopStopped,
    ];

    /// The Python wire name (e.g. `"pre_tool_call"`).
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::PreToolCall => "pre_tool_call",
            HookEvent::PostToolCall => "post_tool_call",
            HookEvent::PreLlmCall => "pre_llm_call",
            HookEvent::PostLlmCall => "post_llm_call",
            HookEvent::PreVerify => "pre_verify",
            HookEvent::PreApiRequest => "pre_api_request",
            HookEvent::PostApiRequest => "post_api_request",
            HookEvent::PreAuxiliaryCall => "pre_auxiliary_call",
            HookEvent::PostAuxiliaryCall => "post_auxiliary_call",
            HookEvent::OnSessionStart => "on_session_start",
            HookEvent::OnSessionOpen => "on_session_open",
            HookEvent::OnSessionEnd => "on_session_end",
            HookEvent::OnSessionFinalize => "on_session_finalize",
            HookEvent::OnSessionReset => "on_session_reset",
            HookEvent::OnSessionDelete => "on_session_delete",
            HookEvent::SubagentStart => "subagent_start",
            HookEvent::SubagentStop => "subagent_stop",
            HookEvent::PreGatewayDispatch => "pre_gateway_dispatch",
            HookEvent::PostGatewayAdmission => "post_gateway_admission",
            HookEvent::AgentLoopStopped => "agent_loop_stopped",
        }
    }

    /// Parse an injected event name; `None` for an unknown event.
    pub fn parse(value: &str) -> Option<Self> {
        HookEvent::ALL
            .iter()
            .copied()
            .find(|event| event.as_str() == value)
    }
}

/// The abstract decision of a hook rule. Severity increases in declaration
/// order so that [`HookAction::rank`] is simply the discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookAction {
    Allow,
    Ask,
    Deny,
}

impl HookAction {
    /// The Python-facing action string.
    pub fn as_str(self) -> &'static str {
        match self {
            HookAction::Allow => "allow",
            HookAction::Ask => "ask",
            HookAction::Deny => "deny",
        }
    }

    /// Parse an injected action string; `None` for an unknown action.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(HookAction::Allow),
            "ask" => Some(HookAction::Ask),
            "deny" => Some(HookAction::Deny),
            _ => None,
        }
    }

    /// Severity used by [`merge_hook_results`]: `deny` > `ask` > `allow`.
    fn rank(self) -> u8 {
        match self {
            HookAction::Allow => 0,
            HookAction::Ask => 1,
            HookAction::Deny => 2,
        }
    }
}

/// One injected hook rule. All fields are facts supplied by the caller; the
/// engine never reads them from config, disk or the environment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HookRule {
    /// The event this rule applies to.
    pub event: HookEvent,
    /// Glob/exact matcher on `tool_name`; `None` (or blank) matches every tool.
    pub matcher: Option<String>,
    /// The decisive action when this rule matches.
    pub action: HookAction,
    /// Higher priority is evaluated first; equal priorities keep declaration order.
    pub priority: i32,
    /// Injected human-readable reason, used to build deterministic merge reasons.
    pub reason: String,
}

impl HookRule {
    /// Stable JSON projection used by the byte-for-byte parity fixtures.
    pub fn to_json(&self) -> Value {
        json!({
            "event": self.event.as_str(),
            "matcher": self.matcher,
            "action": self.action.as_str(),
            "priority": self.priority,
            "reason": self.reason,
        })
    }
}

/// The outcome of [`evaluate_hooks`] or [`merge_hook_results`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDecision {
    /// The winning action.
    pub action: HookAction,
    /// The rule that decided it, or `None` for the default allow decision.
    pub matched_rule: Option<HookRule>,
}

impl HookDecision {
    /// Stable JSON projection used by the byte-for-byte parity fixtures.
    pub fn to_json(&self) -> Value {
        json!({
            "action": self.action.as_str(),
            "matched_rule": self.matched_rule.as_ref().map(HookRule::to_json),
        })
    }
}

/// Classic wildcard match supporting `*` (any run) and `?` (one character),
/// operating on Unicode scalar values like Python's code-point comparison.
/// Character classes are deliberately not part of this subset.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut retry_ti = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            retry_ti = ti;
            pi += 1;
        } else if let Some(star_pi) = star {
            pi = star_pi + 1;
            retry_ti += 1;
            ti = retry_ti;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Whether a rule's matcher applies to `tool_name`. A blank/absent matcher
/// matches everything; a pattern with `*` or `?` is a glob, otherwise exact.
fn matcher_matches(matcher: &Option<String>, tool_name: &str) -> bool {
    match matcher {
        None => true,
        Some(raw) => {
            let pattern = raw.trim();
            if pattern.is_empty() {
                return true;
            }
            if pattern.chars().any(|c| c == '*' || c == '?') {
                wildcard_match(pattern, tool_name)
            } else {
                pattern == tool_name
            }
        }
    }
}

/// Evaluate injected `rules` for `event` and `tool_name`.
///
/// Candidates are the rules whose event and matcher apply. They are ordered by
/// descending `priority`, then ascending declaration index; the first decisive
/// rule wins. With no candidate the decision is the default `allow` with no
/// matched rule.
pub fn evaluate_hooks(event: HookEvent, tool_name: &str, rules: &[HookRule]) -> HookDecision {
    let mut candidates: Vec<(i32, usize, &HookRule)> = rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.event == event && matcher_matches(&rule.matcher, tool_name))
        .map(|(index, rule)| (rule.priority, index, rule))
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    match candidates.first() {
        Some((_, _, rule)) => HookDecision {
            action: rule.action,
            matched_rule: Some((**rule).clone()),
        },
        None => HookDecision {
            action: HookAction::Allow,
            matched_rule: None,
        },
    }
}

/// Deterministic reason string for a single decision.
fn decision_reason(decision: &HookDecision) -> String {
    match &decision.matched_rule {
        Some(rule) => format!(
            "{}|{}|{}",
            rule.event.as_str(),
            rule.action.as_str(),
            rule.reason
        ),
        None => "default|allow|no matching rule".to_string(),
    }
}

/// The most severe action present in `results`, if any.
fn winning_action(results: &[HookDecision]) -> Option<HookAction> {
    results
        .iter()
        .map(|decision| decision.action)
        .max_by_key(|&action| action.rank())
}

/// Sorted, deduplicated reasons of the results carrying the winning action.
/// Empty when `results` is empty. This is the observable form of the
/// deterministic reason ordering used by [`merge_hook_results`].
pub fn merge_reasons(results: &[HookDecision]) -> Vec<String> {
    let top = match winning_action(results) {
        Some(action) => action,
        None => return Vec::new(),
    };
    let mut reasons: Vec<String> = results
        .iter()
        .filter(|decision| decision.action == top)
        .map(decision_reason)
        .collect();
    reasons.sort();
    reasons.dedup();
    reasons
}

/// Combine the decisions of several hook sources.
///
/// The winning action is the most severe one present (`deny` > `ask` >
/// `allow`). Reasons of every result with that action are collected, sorted and
/// deduplicated, so the reported reason is independent of input order; the
/// matched rule is the one paired with the first sorted reason (also
/// independent of input order, with the full [`HookRule`] ordering as tie-break).
pub fn merge_hook_results(results: &[HookDecision]) -> HookDecision {
    let top = match winning_action(results) {
        Some(action) => action,
        None => {
            return HookDecision {
                action: HookAction::Allow,
                matched_rule: None,
            };
        }
    };

    let mut contributing: Vec<(String, Option<HookRule>)> = results
        .iter()
        .filter(|decision| decision.action == top)
        .map(|decision| (decision_reason(decision), decision.matched_rule.clone()))
        .collect();
    contributing.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    contributing.dedup_by(|a, b| a.0 == b.0);

    HookDecision {
        action: top,
        matched_rule: contributing.first().and_then(|pair| pair.1.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(
        event: HookEvent,
        matcher: &str,
        action: HookAction,
        priority: i32,
        reason: &str,
    ) -> HookRule {
        HookRule {
            event,
            matcher: Some(matcher.to_string()),
            action,
            priority,
            reason: reason.to_string(),
        }
    }

    #[test]
    fn event_and_action_round_trip() {
        for event in HookEvent::ALL {
            assert_eq!(HookEvent::parse(event.as_str()), Some(event));
        }
        assert!(HookEvent::parse("not_a_hook").is_none());
        for action in [HookAction::Allow, HookAction::Ask, HookAction::Deny] {
            assert_eq!(HookAction::parse(action.as_str()), Some(action));
        }
        assert!(HookAction::parse("block").is_none());
    }

    #[test]
    fn priority_beats_declaration_then_declaration_breaks_ties() {
        let rules = vec![
            rule(
                HookEvent::PreToolCall,
                "terminal",
                HookAction::Deny,
                1,
                "low",
            ),
            rule(HookEvent::PreToolCall, "*", HookAction::Ask, 10, "high"),
            rule(
                HookEvent::PreToolCall,
                "terminal",
                HookAction::Allow,
                10,
                "second-high",
            ),
        ];
        let decision = evaluate_hooks(HookEvent::PreToolCall, "terminal", &rules);
        assert_eq!(decision.action, HookAction::Ask);
        assert_eq!(
            decision.matched_rule.map(|r| r.reason),
            Some("high".to_string())
        );
    }

    #[test]
    fn glob_and_exact_matchers() {
        assert!(matcher_matches(&None, "anything"));
        assert!(matcher_matches(&Some("read_*".to_string()), "read_file"));
        assert!(matcher_matches(
            &Some("read_file?".to_string()),
            "read_files"
        ));
        assert!(!matcher_matches(
            &Some("read_file?".to_string()),
            "read_file"
        ));
        assert!(matcher_matches(&Some("terminal".to_string()), "terminal"));
        assert!(!matcher_matches(&Some("terminal".to_string()), "TerminAl"));
    }

    #[test]
    fn merge_precedence_and_reason_order_are_input_order_independent() {
        let deny = HookDecision {
            action: HookAction::Deny,
            matched_rule: Some(rule(
                HookEvent::PreToolCall,
                "rm",
                HookAction::Deny,
                0,
                "z-deny",
            )),
        };
        let ask = HookDecision {
            action: HookAction::Ask,
            matched_rule: Some(rule(
                HookEvent::PreToolCall,
                "sudo",
                HookAction::Ask,
                0,
                "ask",
            )),
        };
        let allow = HookDecision {
            action: HookAction::Allow,
            matched_rule: None,
        };
        let forward = merge_hook_results(&[allow.clone(), ask.clone(), deny.clone()]);
        let reverse = merge_hook_results(&[deny.clone(), ask.clone(), allow.clone()]);
        assert_eq!(forward, reverse);
        assert_eq!(forward.action, HookAction::Deny);
        assert_eq!(
            forward.matched_rule.map(|r| r.reason),
            Some("z-deny".to_string())
        );
    }

    #[test]
    fn empty_merge_is_default_allow() {
        let decision = merge_hook_results(&[]);
        assert_eq!(decision.action, HookAction::Allow);
        assert!(decision.matched_rule.is_none());
        assert!(merge_reasons(&[]).is_empty());
    }

    #[test]
    fn merge_reasons_are_sorted_and_deduplicated() {
        let decisions = vec![
            HookDecision {
                action: HookAction::Deny,
                matched_rule: Some(rule(HookEvent::PreToolCall, "b", HookAction::Deny, 0, "z")),
            },
            HookDecision {
                action: HookAction::Deny,
                matched_rule: Some(rule(HookEvent::PreToolCall, "a", HookAction::Deny, 0, "a")),
            },
            HookDecision {
                action: HookAction::Ask,
                matched_rule: Some(rule(
                    HookEvent::PreToolCall,
                    "c",
                    HookAction::Ask,
                    0,
                    "ignored",
                )),
            },
        ];
        assert_eq!(
            merge_reasons(&decisions),
            vec![
                "pre_tool_call|deny|a".to_string(),
                "pre_tool_call|deny|z".to_string()
            ]
        );
    }
}
