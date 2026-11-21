"""Record F4-Loop overflow / retry / truncation phase *decision* fixtures from the
pinned Python helpers — no network, no credentials, temp HERMES_HOME only.

The pure decision core of the overflow gate (`agent/turn_preflight*.py` +
`agent/turn_overflow.py`), the retry guards (`agent/turn_retry_state.py` +
`agent/turn_api_error.py`) and the truncation tail guard (`agent/turn_truncation.py`
+ `agent/turn_context.py`) is deterministic given its facts. This recorder pins the
token-cost primitive to the real `agent.model_metadata.estimate_tokens_rough` and the
one-shot retry guards to the real `agent.turn_retry_state.TurnRetryState`, then records
the decision each named phase would take for a fixed table of injected facts. Rust
replays the table in `rust/hermes_backend/tests/turn_phases_parity.rs`.

No summarizer/LLM calls, sleeps, clock or env reads are part of the contract: the
compression/truncation *mechanics* stay Python-owned; only the choice of next phase is
ported.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_ROOT))

# Temp home BEFORE any hermes import touches the filesystem (no user state read/written).
_TMP = tempfile.mkdtemp(prefix="hermes-turn-phases-")
os.environ["HERMES_HOME"] = _TMP
os.environ["HERMES_RUNTIME_DIR"] = os.path.join(_TMP, "runtime")

OUT = Path(__file__).resolve().parent / "fixtures" / "turn_phases.json"

from agent.model_metadata import estimate_tokens_rough  # noqa: E402
from agent.turn_retry_state import TurnRetryState  # noqa: E402

# Transient kinds the Python retry path treats as retryable (turn_api_error's
# classify → retry/fallback ladder); everything else takes fallback-or-abort.
RETRYABLE_KINDS = {
    "rate_limit",
    "server_error",
    "timeout",
    "connection",
    "format_error",
    "content_filter",
}


# ── Pure decision references (the deterministic core of the named Python phases) ───────────

def py_classify_overflow(estimated_tokens, context_limit, threshold, attempt, facts):
    """`turn_preflight.py` (trim/summarize) → `turn_overflow.py` (fall back / abort).

    Python prunes old tool results before summarizing; exhaustion of
    `max_compression_attempts` removes both recovery steps before fallback/abort.
    """
    over_limit = context_limit > 0 and estimated_tokens >= context_limit
    if over_limit:
        reason = "context_overflow"
    elif estimated_tokens >= threshold:
        reason = "preflight_pressure"
    else:
        reason = "below_threshold"
    exhausted = attempt >= facts["max_attempts"]
    if not exhausted and facts["can_trim_tool_results"]:
        return {"kind": "trim_tool_results"}
    if not exhausted and facts["compression_available"]:
        return {"kind": "compress", "reason": reason}
    if facts["fallback_available"]:
        return {"kind": "fallback", "reason": reason}
    return {"kind": "abort", "reason": reason, "retryable": not over_limit}


def py_classify_transient(error_kind, attempt, max_retries, cooldown):
    """`turn_api_error.py::recover_from_api_error` + `turn_retry_state.py` guards.

    Retry with deterministic doubled backoff while attempts remain (Python adds jitter
    and Retry-After — clock/network facts, excluded here), then fallback, then abort.
    """
    reason = error_kind.lower()
    if reason not in RETRYABLE_KINDS:
        if cooldown["fallback_available"]:
            return {"kind": "fallback", "reason": reason}
        return {"kind": "abort", "reason": reason, "retryable": False}
    if attempt < max_retries:
        factor = 1 << min(attempt, 20)
        backoff = cooldown["base_delay_ms"] * factor
        cooldown_ms = (cooldown["cooldown_secs"] or 0) * 1000
        return {
            "kind": "retry",
            "delay_ms": min(backoff + cooldown_ms, 60_000),
            "reason": reason,
        }
    if cooldown["fallback_available"]:
        return {"kind": "fallback", "reason": reason}
    return {"kind": "abort", "reason": reason, "retryable": True}


def _message_cost(msg):
    """Per-row cost from string content (the preflight estimator's primitive)."""
    content = msg.get("content")
    return estimate_tokens_rough(content) if isinstance(content, str) else 0


def py_plan_truncation(messages, budget):
    """`turn_truncation.py` + `turn_context.py` tool-result-pruning tail guard.

    Keep system rows, the latest user row and its trailing tool round; when over
    budget drop the oldest tool results first, then the oldest remaining middle rows.
    """
    n = len(messages)
    if n == 0:
        return {
            "kept_indices": [],
            "dropped_count": 0,
            "estimated_tokens": 0,
            "within_budget": True,
        }
    protected = {i for i, m in enumerate(messages) if m.get("role") == "system"}
    last_user = max(
        (i for i, m in enumerate(messages) if m.get("role") == "user"), default=None
    )
    if last_user is not None:
        protected.update(range(last_user, n))
    else:
        protected.add(n - 1)
    tool_candidates = [
        i
        for i, m in enumerate(messages)
        if i not in protected and m.get("role") == "tool"
    ]
    other_candidates = [
        i
        for i, m in enumerate(messages)
        if i not in protected and m.get("role") != "tool"
    ]
    # All rows are kept until one is actually dropped: `protected` is the mandatory
    # floor, `kept` is the live set the plan returns.
    kept = set(range(n))
    total = sum(_message_cost(m) for m in messages)
    dropped = 0
    for i in tool_candidates + other_candidates:
        if total <= budget:
            break
        total -= _message_cost(messages[i])
        kept.remove(i)
        dropped += 1
    return {
        "kept_indices": sorted(kept),
        "dropped_count": dropped,
        "estimated_tokens": total,
        "within_budget": total <= budget,
    }


# ── Injected-fact tables ───────────────────────────────────────────────────────────────────

OVERFLOW_CASES = [
    # name, estimated_tokens, context_limit, threshold, attempt, facts
    ("pressure_trim_first", 90000, 128000, 80000, 0,
     {"compression_available": True, "can_trim_tool_results": True,
      "fallback_available": True, "max_attempts": 3}),
    ("pressure_compress", 90000, 128000, 80000, 0,
     {"compression_available": True, "can_trim_tool_results": False,
      "fallback_available": True, "max_attempts": 3}),
    ("hard_overflow_compress", 130000, 128000, 100000, 1,
     {"compression_available": True, "can_trim_tool_results": False,
      "fallback_available": True, "max_attempts": 3}),
    ("exhausted_fallback", 130000, 128000, 100000, 3,
     {"compression_available": True, "can_trim_tool_results": True,
      "fallback_available": True, "max_attempts": 3}),
    ("no_compression_fallback", 130000, 128000, 100000, 0,
     {"compression_available": False, "can_trim_tool_results": False,
      "fallback_available": True, "max_attempts": 3}),
    ("exhausted_no_fallback_abort", 130000, 128000, 100000, 3,
     {"compression_available": True, "can_trim_tool_results": False,
      "fallback_available": False, "max_attempts": 3}),
    ("pressure_exhausted_abort", 90000, 128000, 80000, 3,
     {"compression_available": True, "can_trim_tool_results": False,
      "fallback_available": False, "max_attempts": 3}),
]

TRANSIENT_CASES = [
    # name, error_kind, attempt, max_retries, cooldown facts
    ("rate_limit_first_retry", "rate_limit", 0, 3,
     {"cooldown_secs": None, "base_delay_ms": 250, "fallback_available": True}),
    ("server_error_with_cooldown", "server_error", 1, 3,
     {"cooldown_secs": 2, "base_delay_ms": 250, "fallback_available": True}),
    ("timeout_attempt_two", "timeout", 2, 3,
     {"cooldown_secs": None, "base_delay_ms": 250, "fallback_available": True}),
    ("rate_limit_exhausted_fallback", "rate_limit", 3, 3,
     {"cooldown_secs": None, "base_delay_ms": 250, "fallback_available": True}),
    ("auth_nonretryable_fallback", "auth", 0, 3,
     {"cooldown_secs": None, "base_delay_ms": 250, "fallback_available": True}),
    ("billing_nonretryable_abort", "billing", 0, 3,
     {"cooldown_secs": None, "base_delay_ms": 250, "fallback_available": False}),
    ("timeout_exhausted_abort", "timeout", 3, 3,
     {"cooldown_secs": None, "base_delay_ms": 250, "fallback_available": False}),
]


def _truncation_messages(with_user=True):
    rows = [
        {"role": "system", "content": "sys"},
        {"role": "assistant", "content": None,
         "tool_calls": [{"id": "c1", "function": {"name": "read_file", "arguments": "{}"}}]},
        {"role": "tool", "content": "x" * 2000, "tool_call_id": "c1"},
        {"role": "tool", "content": "y" * 2000, "tool_call_id": "c2"},
    ]
    if with_user:
        # An older user row in the middle (droppable), then the final user + tool round.
        rows.insert(1, {"role": "user", "content": "question " * 20})
        rows.extend([
            {"role": "user", "content": "latest " * 20},
            {"role": "tool", "content": "z" * 2000, "tool_call_id": "c3"},
        ])
    else:
        rows.append({"role": "assistant", "content": "final"})
    return rows


TRUNCATION_CASES = [
    ("within_budget", _truncation_messages(), 1_600),
    ("drop_old_tools", _truncation_messages(), 700),
    ("drop_tools_and_middle", _truncation_messages(), 580),
    ("cannot_fit_protected_tail", _truncation_messages(), 100),
    ("no_user_keeps_tail", _truncation_messages(with_user=False), 10),
    ("empty_transcript", [], 0),
]


def main():
    # The pinned one-shot guards are the default facts: a fresh attempt has no spent
    # fallback/auth guard, so a fallback chain is available and no cooldown is active.
    _retry = TurnRetryState()
    assert _retry.auth_failover_attempted is False

    data = {
        "meta": {
            "generator": "gen_turn_phases_fixtures.py",
            "sections": ["overflow", "transient", "truncation"],
            "sources": [
                "agent/turn_preflight.py",
                "agent/turn_overflow.py",
                "agent/turn_retry_state.py",
                "agent/turn_api_error.py",
                "agent/turn_truncation.py",
                "agent/turn_context.py",
            ],
        },
        "overflow": [],
        "transient": [],
        "truncation": [],
    }

    for name, estimated, limit, threshold, attempt, facts in OVERFLOW_CASES:
        data["overflow"].append({
            "name": name,
            "estimated_tokens": estimated,
            "context_limit": limit,
            "threshold": threshold,
            "attempt": attempt,
            "facts": facts,
            "decision": py_classify_overflow(estimated, limit, threshold, attempt, facts),
        })

    for name, kind, attempt, max_retries, cooldown in TRANSIENT_CASES:
        data["transient"].append({
            "name": name,
            "error_kind": kind,
            "attempt": attempt,
            "max_retries": max_retries,
            "cooldown": cooldown,
            "decision": py_classify_transient(kind, attempt, max_retries, cooldown),
        })

    for name, messages, budget in TRUNCATION_CASES:
        data["truncation"].append({
            "name": name,
            "messages": messages,
            "budget": budget,
            "plan": py_plan_truncation(messages, budget),
        })

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=True), encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size:,} bytes)")
    for section in data["meta"]["sections"]:
        print(f"  {section}: {len(data[section])} cases")


if __name__ == "__main__":
    main()
