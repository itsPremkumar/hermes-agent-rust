"""Record deterministic hook-rule evaluation results from pinned Python helpers.

This is the fixture source for the F8-Plugin *pure rule engine* ported to
``rust/hermes_core/src/hooks_rules.rs``. It records the decision layer around
Hermes' hook system without ever running a hook, plugin, prompt or subprocess:

* event vocabulary — ``hermes_cli.plugins.VALID_HOOKS`` and the synthetic
  payload table ``hermes_cli.hooks._DEFAULT_PAYLOADS`` (inlined below with
  citations, as importing those modules pulls in unrelated runtime state);
* matcher — a glob/exact reduction of
  ``agent.shell_hooks._ToolMatcherMixin.matches_tool`` (the real matcher is a
  regex ``fullmatch``; see the PARTIAL note in the Rust module);
* actions — the abstract ``allow`` / ``ask`` / ``deny`` vocabulary behind the
  real hook directives and approval verdicts;
* ordering — higher ``priority`` first, declaration order as tie-break, first
  decisive rule wins (``evaluate_hooks``);
* merge — ``deny`` > ``ask`` > ``allow`` with sorted/deduplicated reasons
  (``merge_hook_results``).

The helpers below are literal ports of the Rust functions; they are inlined
rather than imported because there is no single Python function that implements
this exact abstract rule engine (the real system splits the same concerns across
shell_hooks, plugins and the approval pipeline). Every input is a literal rule
list / probe — no config, home, network, clock or credentials.

Run with the pinned test python:
  <test python> migration/gen_hooks_rules_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "hooks_rules.json"

# Subset of hermes_cli.plugins.VALID_HOOKS with a stable decision shape, in the
# same order as the Rust HookEvent enum (declaration order is a tie-break key).
EVENTS = [
    "pre_tool_call", "post_tool_call", "pre_llm_call", "post_llm_call",
    "pre_verify", "pre_api_request", "post_api_request",
    "pre_auxiliary_call", "post_auxiliary_call",
    "on_session_start", "on_session_open", "on_session_end",
    "on_session_finalize", "on_session_reset", "on_session_delete",
    "subagent_start", "subagent_stop",
    "pre_gateway_dispatch", "post_gateway_admission", "agent_loop_stopped",
]
EVENT_ORDER = {name: index for index, name in enumerate(EVENTS)}
# Severity order for hermes_cli.approvals_test._VERDICT_EXIT-style verdicts.
ACTION_ORDER = {"allow": 0, "ask": 1, "deny": 2}


# ---- verbatim pure helpers (mirrors of rust/hermes_core/src/hooks_rules.rs) ----

def _wildcard(pattern: str, text: str) -> bool:
    """Glob match with `*` (any run) and `?` (one char) over Unicode scalars."""
    p = list(pattern)
    t = list(text)
    pi = ti = 0
    star: int | None = None
    retry_ti = 0
    while ti < len(t):
        if pi < len(p) and (p[pi] == "?" or p[pi] == t[ti]):
            pi += 1
            ti += 1
        elif pi < len(p) and p[pi] == "*":
            star = pi
            retry_ti = ti
            pi += 1
        elif star is not None:
            pi = star + 1
            retry_ti += 1
            ti = retry_ti
        else:
            return False
    while pi < len(p) and p[pi] == "*":
        pi += 1
    return pi == len(p)


def _matcher_matches(matcher: str | None, tool_name: str) -> bool:
    if matcher is None:
        return True
    pattern = matcher.strip()
    if not pattern:
        return True
    if any(char in "*?" for char in pattern):
        return _wildcard(pattern, tool_name)
    return pattern == tool_name


def _evaluate(event: str, tool_name: str, rules: list[dict]) -> dict:
    """evaluate_hooks: priority desc, declaration order asc, first decisive rule."""
    candidates = []
    for index, rule in enumerate(rules):
        if rule["event"] != event:
            continue
        if not _matcher_matches(rule.get("matcher"), tool_name):
            continue
        candidates.append((-rule["priority"], index, rule))
    candidates.sort(key=lambda item: (item[0], item[1]))
    if candidates:
        winner = candidates[0][2]
        return {"action": winner["action"], "matched_rule": winner}
    return {"action": "allow", "matched_rule": None}


def _reason(decision: dict) -> str:
    """decision_reason: event|action|reason, or the default-allow marker."""
    rule = decision["matched_rule"]
    if rule is None:
        return "default|allow|no matching rule"
    return f"{rule['event']}|{rule['action']}|{rule['reason']}"


def _option_rule_key(rule: dict | None) -> tuple:
    """Sort key for Option<HookRule> mirroring Rust's derived Ord:
    None < Some, then event / matcher / action / priority / reason."""
    if rule is None:
        return (0, 0, (0, ""), 0, 0, "")
    matcher = rule.get("matcher")
    matcher_key = (0, "") if matcher is None else (1, matcher)
    return (
        1,
        EVENT_ORDER[rule["event"]],
        matcher_key,
        ACTION_ORDER[rule["action"]],
        rule["priority"],
        rule["reason"],
    )


def _merge_reasons(results: list[dict]) -> list[str]:
    """merge_reasons: sorted/deduplicated reasons of the winning action."""
    if not results:
        return []
    top = max(results, key=lambda r: ACTION_ORDER[r["action"]])["action"]
    return sorted({_reason(r) for r in results if r["action"] == top})


def _merge(results: list[dict]) -> dict:
    """merge_hook_results: most severe action wins; reasons sorted/deduplicated."""
    if not results:
        return {"action": "allow", "matched_rule": None}
    top = max(results, key=lambda r: ACTION_ORDER[r["action"]])["action"]
    contributing = [
        (_reason(r), r["matched_rule"])
        for r in results
        if r["action"] == top
    ]
    contributing.sort(key=lambda pair: (pair[0], _option_rule_key(pair[1])))
    return {"action": top, "matched_rule": contributing[0][1]}


# ---- deterministic cases -----------------------------------------------------

def R(event: str, matcher: str | None, action: str, priority: int, reason: str) -> dict:
    return {
        "event": event,
        "matcher": matcher,
        "action": action,
        "priority": priority,
        "reason": reason,
    }


CASES: list[tuple[str, list[dict], list[tuple[str, str]]]] = [
    (
        "no_rules_default_allow",
        [],
        [("pre_tool_call", "terminal")],
    ),
    (
        "single_deny_exact",
        [R("pre_tool_call", "terminal", "deny", 0, "block-terminal")],
        [("pre_tool_call", "terminal")],
    ),
    (
        "exact_matcher_miss",
        [R("pre_tool_call", "write_file", "allow", 0, "writes-ok")],
        [("pre_tool_call", "terminal")],
    ),
    (
        "glob_star_prefix",
        [R("pre_tool_call", "write_*", "deny", 0, "writes-blocked")],
        [("pre_tool_call", "write_file"), ("pre_tool_call", "read_file")],
    ),
    (
        "glob_question",
        [R("pre_tool_call", "read_file?", "ask", 0, "confirm-read")],
        [("pre_tool_call", "read_files"), ("pre_tool_call", "read_file")],
    ),
    (
        "blank_matcher_matches_all_tools",
        [R("post_tool_call", None, "allow", 0, "observer")],
        [("post_tool_call", "terminal"), ("pre_tool_call", "terminal")],
    ),
    (
        "priority_over_declaration_order",
        [
            R("pre_tool_call", "*", "deny", 1, "low-priority"),
            R("pre_tool_call", "terminal", "ask", 10, "high-priority"),
        ],
        [("pre_tool_call", "terminal")],
    ),
    (
        "equal_priority_declaration_order",
        [
            R("pre_tool_call", "terminal", "ask", 5, "first-declared"),
            R("pre_tool_call", "*", "deny", 5, "second-declared"),
        ],
        [("pre_tool_call", "terminal")],
    ),
    (
        "event_filter",
        [R("post_tool_call", "terminal", "deny", 0, "post-only")],
        [("pre_tool_call", "terminal"), ("post_tool_call", "terminal")],
    ),
    (
        "merge_ask_beats_allow",
        [R("pre_tool_call", "sudo", "ask", 0, "confirm-sudo")],
        [("pre_tool_call", "sudo"), ("pre_tool_call", "echo")],
    ),
    (
        "merge_deny_beats_ask_and_allow",
        [
            R("pre_tool_call", "terminal", "deny", 0, "block-terminal"),
            R("pre_tool_call", "sudo", "ask", 0, "confirm-sudo"),
        ],
        [
            ("pre_tool_call", "terminal"),
            ("pre_tool_call", "sudo"),
            ("pre_tool_call", "echo"),
        ],
    ),
    (
        "merge_reason_ordering_deterministic",
        [
            R("pre_tool_call", "rm", "deny", 0, "z-remove"),
            R("pre_tool_call", "dd", "deny", 0, "a-overwrite"),
            R("pre_tool_call", "sudo", "ask", 0, "ask-anyway"),
        ],
        [("pre_tool_call", "rm"), ("pre_tool_call", "dd"), ("pre_tool_call", "sudo")],
    ),
    (
        "merge_empty",
        [R("pre_tool_call", "terminal", "deny", 0, "unused")],
        [],
    ),
    (
        "mixed_events_and_tools",
        [
            R("pre_tool_call", "terminal", "ask", 0, "confirm-terminal"),
            R("pre_api_request", "*", "allow", 3, "api-ok"),
            R("on_session_end", None, "allow", 0, "finalize"),
            R("post_tool_call", "write_*", "deny", 0, "post-write-block"),
        ],
        [
            ("pre_tool_call", "terminal"),
            ("pre_api_request", "anything"),
            ("on_session_end", ""),
            ("post_tool_call", "write_file"),
        ],
    ),
    (
        "case_sensitive_exact",
        [R("pre_tool_call", "Terminal", "deny", 0, "exact-case")],
        [("pre_tool_call", "terminal"), ("pre_tool_call", "Terminal")],
    ),
    (
        "glob_all_tools",
        [R("pre_api_request", "*", "deny", 0, "api-shutdown")],
        [("pre_api_request", "terminal"), ("pre_api_request", "read_file")],
    ),
]


def main() -> None:
    cases = []
    for name, rules, probes in CASES:
        decisions = [_evaluate(event, tool_name, rules) for event, tool_name in probes]
        cases.append(
            {
                "name": name,
                "rules": [dict(rule) for rule in rules],
                "probes": [
                    {"event": event, "tool_name": tool_name}
                    for event, tool_name in probes
                ],
                "expected": {
                    "decisions": decisions,
                    "merged": _merge(decisions),
                    "merged_reasons": _merge_reasons(decisions),
                },
            }
        )

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
