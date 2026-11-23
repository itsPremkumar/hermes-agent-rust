"""Record deterministic turn-preflight gate decisions from the pinned Python.

F4 turn-preflight port of the CPU-bound decision core of ``agent/turn_preflight.py`` and
``agent/turn_preflight_gate.py``: the pre-API guard chain (Ollama floor, provider-overflow
re-check, insufficient-progress blocker, compression gate and its refund/timeout/handoff
branches), the post-tool compression pressure ladder and the proactive-prune commit gate.
Every read is injected as a literal fact — no clock, env, filesystem, network or LLM call.

The REAL named pure helpers used here (imported and *executed* on injected facts) are:

* ``agent/turn_context.py`` — ``_compression_warrants_another_preflight_pass`` (:495-500).
* ``agent/turn_context_compaction.py`` — ``_blocked_compress_reason`` (:67-86).

There is no Python helper named ``preflight_gate_decision``, ``compression_gate_open``,
``post_tool_real_tokens`` or ``proactive_prune_commits``. Each is the pure slice of a real
side-effecting function's body (``run_preflight_gate`` :20-102, ``run_preflight_compression``
:57-226, ``compress_after_tool_results`` :245-381, ``_proactive_tool_result_prune`` :384-418),
inlined here with the same rules and source citations rather than inventing a new rule. All side
effects (message append, status emission, session persist, ``_compress_context``, lock,
``_reanchor``, ``publish_prune``, dedup-cache reset, budget refund call) and all engine answers
enter as injected facts. The Rust replay is
``rust/hermes_core/tests/turn_preflight_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_turn_preflight_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.conversation_loop import (
    _COMPRESSION_TIMEOUT_FINAL_RESPONSE,
    _HANDOFF_SKIP_FINAL_RESPONSE,
)
from agent.turn_context import (
    _compression_warrants_another_preflight_pass as real_warrants_another_pass,
)
from agent.turn_context_compaction import (
    _blocked_compress_reason as real_blocked_compress_reason,
)

OUT = _REPO / "migration" / "fixtures" / "turn_preflight.json"


# ---- real named pure helpers, executed on injected facts --------------------


def _warrants_another_pass(facts: dict) -> bool:
    """Real `_compression_warrants_another_preflight_pass` (turn_context.py:495-500)."""
    return real_warrants_another_pass(
        facts["last_preflight_pressure"],
        facts["request_pressure_tokens"],
        facts["preflight_threshold"],
    )


def _blocked_reason(facts: dict, tokens: int, attempts_spent: int | None) -> str | None:
    """Real `_blocked_compress_reason` (turn_context_compaction.py:67-86) with a fake engine.

    `blocked_info_callable` / `blocked_info_raises` / (`blocked_should_now`, `blocked_reason`)
    inject the engine's `should_compress_info` method and its answer; no compressor is built.
    """
    compressor = SimpleNamespace()
    if facts["blocked_info_callable"]:
        if facts["blocked_info_raises"]:

            def info(_tokens: int) -> tuple[bool, str | None]:
                raise RuntimeError("fixture: should_compress_info failed")

        else:

            def info(_tokens: int) -> tuple[bool, str | None]:
                return (facts["blocked_should_now"], facts["blocked_reason"])

        compressor.should_compress_info = info
    return real_blocked_compress_reason(compressor, tokens, attempts_spent)


# ---- inlined pure decision slices of the side-effecting verdict functions ---


def _provider_overflow_preflight(facts: dict) -> bool:
    """`run_preflight_gate` :64-67 — provider-overflow re-check arming."""
    return facts["provider_overflow_recovery_pending"] and (
        facts["preflight_threshold"] <= 0
        or facts["request_pressure_tokens"] >= facts["preflight_threshold"]
    )


def _insufficient_progress_block(facts: dict) -> bool:
    """`run_preflight_gate` :74-89 — insufficient-progress blocker."""
    if facts["last_preflight_pressure"] is None:
        return False
    return facts["request_pressure_tokens"] >= facts[
        "preflight_threshold"
    ] and not _warrants_another_pass(facts)


def _compression_eligible(facts: dict) -> bool:
    """`run_preflight_compression` :85-89 — `_eligible`."""
    return (
        facts["compression_enabled"]
        and facts["message_count"] > 1
        and facts["compression_attempts"] < facts["max_compression_attempts"]
    )


def _compression_gate_open(facts: dict, blocked: bool, overflow: bool) -> bool:
    """`run_preflight_compression` :97-104 — the main guard conjunction."""
    return (
        _compression_eligible(facts)
        and not facts["review_fork_first_request_pending"]
        and (not blocked or overflow)
        and (not facts["defer_preflight"] or overflow)
        and not facts["compression_cooldown"]
        and facts["should_compress"]
    )


def _post_tool_real_tokens(facts: dict) -> int:
    """`compress_after_tool_results` :283-296 — the `_real_tokens` pressure ladder."""
    if facts["anchored_tokens"] is not None:
        return facts["anchored_tokens"]
    if facts["last_prompt_tokens"] > 0:
        return facts["last_prompt_tokens"]
    if facts["last_prompt_tokens"] == -1:
        return 0
    return facts["rough_tokens"]


def _proactive_prune_commits(facts: dict) -> bool:
    """`_proactive_tool_result_prune` :394-418 — the commit/no-op gate."""
    return (
        not facts["checkpoint_required"]
        and facts["prune_callable"]
        and not facts["prune_raises"]
        and facts["pruned_n"] > 0
        and facts["pruned_is_new"]
    )


def _preflight(facts: dict, overflow: bool, progress_blocked: bool) -> dict:
    """`run_preflight_gate` + `run_preflight_compression` pure rebinding."""
    v = {
        "action": "fallthrough",
        "pending_moa_prepared_request": facts["pending_moa_prepared_request"],
        "api_call_count": facts["api_call_count"],
        "compression_attempts": facts["compression_attempts"],
        "final_response": facts["final_response"],
        "failed": False,
        "_turn_exit_reason": "",
        "_compression_timeout_exhausted": False,
        # run_preflight_gate seeds v from the incoming flag (gate.py:42), then arms it on
        # insufficient progress (gate.py:83); compression never clears it.
        "_preflight_compression_blocked": facts["preflight_compression_blocked"],
        "_provider_overflow_recovery_pending": facts[
            "provider_overflow_recovery_pending"
        ],
        "_last_preflight_pressure": None,
        "has_result": False,
        "result_reason": "",
        "blocked_compress_reason": None,
        "uncompressed_overflow_warn": False,
    }

    # turn_preflight_gate.py:46-58 — Ollama runtime-context floor wins first.
    if facts["ollama_runtime_context_error"]:
        v["final_response"] = facts["ollama_runtime_context_error"]
        v["failed"] = True
        v["_turn_exit_reason"] = "ollama_runtime_context_too_small"
        v["api_call_count"] -= 1
        v["action"] = "break"
        return v

    # turn_preflight_gate.py:64-71 — arm or clear the provider-overflow recovery flag.
    if facts["provider_overflow_recovery_pending"] and not overflow:
        v["_provider_overflow_recovery_pending"] = False
    # turn_preflight_gate.py:74-89 — insufficient-progress blocker.
    if progress_blocked:
        v["_preflight_compression_blocked"] = True
    effective_blocked = facts["preflight_compression_blocked"] or progress_blocked

    eligible = _compression_eligible(facts)
    if _compression_gate_open(facts, effective_blocked, overflow):
        # turn_preflight.py:107-113 — a grown managed window refunds and re-measures.
        if facts["grown_window"]:
            v["api_call_count"] -= 1
            v["action"] = "continue"
            return v
        if facts["moa_prepared_request"]:
            v["pending_moa_prepared_request"] = True
        v["compression_attempts"] = facts["compression_attempts"] + 1
        v["_last_preflight_pressure"] = facts["request_pressure_tokens"]

        # turn_preflight.py:152-160 — progress-aware timeout: terminal, refunded.
        if facts["compression_timed_out"]:
            v["api_call_count"] -= 1
            v["final_response"] = facts["compression_timeout_final_response"]
            v["failed"] = True
            v["_compression_timeout_exhausted"] = True
            v["_turn_exit_reason"] = "context_compression_timeout"
            v["action"] = "break"
            return v

        if facts["messages_unchanged"] and (
            facts["lock_skipped"] or facts["transient_blocked"]
        ):
            # turn_preflight.py:161-169 — temporary defer: refund attempt, disarm pressure.
            v["compression_attempts"] = facts["compression_attempts"]
            v["_last_preflight_pressure"] = None
            if facts["moa_prepared_request"]:
                v["pending_moa_prepared_request"] = False
        else:
            # turn_preflight.py:170-192 — a pass was committed; refund the call/budget.
            v["api_call_count"] -= 1
            if facts["handoff_not_actionable"]:
                if not v["final_response"]:
                    v["final_response"] = facts["handoff_skip_final_response"]
                v["_turn_exit_reason"] = "compaction_handoff_not_actionable"
                v["action"] = "break"
                return v
            v["action"] = "continue"
            return v
    elif overflow and facts["compression_cooldown"]:
        # turn_preflight.py:193-199 — compressor unavailable on a proven-oversized request.
        v["has_result"] = True
        v["result_reason"] = "transient_block"
        v["action"] = "return"
        return v
    elif (
        overflow and facts["compression_attempts"] >= facts["max_compression_attempts"]
    ):
        # turn_preflight.py:200-203 — all passes spent: fail closed.
        v["has_result"] = True
        v["result_reason"] = "exhausted"
        v["action"] = "return"
        return v
    elif eligible and not facts["defer_preflight"] and facts["compression_cooldown"]:
        # turn_preflight.py:204-212 — deduped blocked-compression warning only.
        v["blocked_compress_reason"] = _blocked_reason(
            facts, facts["request_pressure_tokens"], None
        )
    elif not facts["compression_enabled"] and facts["message_count"] > 1:
        # turn_preflight.py:213-220 — uncompressed-session overflow warning.
        ctx = facts["uncompressed_context_length"]
        if ctx is not None and ctx > 0 and facts["request_pressure_tokens"] > ctx:
            v["uncompressed_overflow_warn"] = True

    # turn_preflight.py:222-226 — any other blocker on a forced preflight fails closed.
    if overflow:
        v["has_result"] = True
        v["result_reason"] = "exhausted"
        v["action"] = "return"
        return v
    v["action"] = "fallthrough"
    return v


def _post_tool(facts: dict) -> dict:
    """`compress_after_tool_results` :245-381 pure rebinding."""
    out = {
        "end_turn": False,
        "compression_attempts": facts["compression_attempts"],
        "final_response": facts["final_response"],
        "turn_exit_reason": "",
        "current_turn_user_idx": facts["current_turn_user_idx"],
        "messages_changed": False,
        "blocked_compress_reason": None,
        "real_tokens": 0,
    }

    # :274-275 — a fresh checkpoint must reach the provider before local pressure can act.
    if facts["awaiting_real_usage_after_compression"]:
        return out

    out["real_tokens"] = _post_tool_real_tokens(facts)
    gate = (
        facts["compression_enabled"]
        and facts["compression_attempts"] < facts["max_compression_attempts"]
        and facts["post_tool_should_compress"]
    )
    if gate:
        out["compression_attempts"] = facts["compression_attempts"] + 1
        if facts["messages_unchanged"] and facts["lock_skipped"]:
            # :319-346 — lock-skip is a temporary defer: refund the attempt.
            out["compression_attempts"] = facts["compression_attempts"]
        else:
            out["messages_changed"] = True
            if facts["post_tool_handoff_not_actionable"]:
                if not out["final_response"]:
                    out["final_response"] = facts["handoff_skip_final_response"]
                out["turn_exit_reason"] = "compaction_handoff_not_actionable"
                out["end_turn"] = True
                return out
            out["current_turn_user_idx"] = facts["reanchored_user_idx"]
    elif facts["compression_enabled"]:
        # :362-380 — blocked warning plus the deterministic tool-result prune.
        out["blocked_compress_reason"] = _blocked_reason(
            facts, out["real_tokens"], facts["compression_attempts"]
        )
        out["messages_changed"] = _proactive_prune_commits(facts)
    return out


def _expected(facts: dict) -> dict:
    overflow = _provider_overflow_preflight(facts)
    blocked = _insufficient_progress_block(facts)
    return {
        "provider_overflow_preflight": overflow,
        "insufficient_progress_block": blocked,
        "compression_gate_open": _compression_gate_open(
            facts, facts["preflight_compression_blocked"] or blocked, overflow
        ),
        "preflight": _preflight(facts, overflow, blocked),
        "post_tool": _post_tool(facts),
        "post_tool_real_tokens": _post_tool_real_tokens(facts),
        "proactive_prune_commits": _proactive_prune_commits(facts),
        "blocked_reason_preflight": _blocked_reason(
            facts, facts["request_pressure_tokens"], None
        ),
        "blocked_reason_post_tool": _blocked_reason(
            facts, _post_tool_real_tokens(facts), facts["compression_attempts"]
        ),
    }


# ---- deterministic cases ---------------------------------------------------


def facts(name: str, **overrides: object) -> dict:
    base = {
        "ollama_runtime_context_error": "",
        "request_pressure_tokens": 50,
        "preflight_threshold": 100,
        "provider_overflow_recovery_pending": False,
        "last_preflight_pressure": None,
        "pending_moa_prepared_request": False,
        "compression_enabled": True,
        "message_count": 5,
        "compression_attempts": 0,
        "max_compression_attempts": 3,
        "review_fork_first_request_pending": False,
        "preflight_compression_blocked": False,
        "defer_preflight": False,
        "compression_cooldown": False,
        "should_compress": False,
        "grown_window": False,
        "moa_prepared_request": False,
        "compression_timed_out": False,
        "messages_unchanged": False,
        "lock_skipped": False,
        "transient_blocked": False,
        "handoff_not_actionable": False,
        "final_response": "",
        "api_call_count": 4,
        "compression_timeout_final_response": _COMPRESSION_TIMEOUT_FINAL_RESPONSE,
        "handoff_skip_final_response": _HANDOFF_SKIP_FINAL_RESPONSE,
        "blocked_info_callable": False,
        "blocked_info_raises": False,
        "blocked_should_now": False,
        "blocked_reason": None,
        "uncompressed_context_length": None,
        "awaiting_real_usage_after_compression": False,
        "anchored_tokens": None,
        "last_prompt_tokens": -1,
        "rough_tokens": 800,
        "post_tool_should_compress": False,
        "post_tool_handoff_not_actionable": False,
        "current_turn_user_idx": 2,
        "reanchored_user_idx": 7,
        "checkpoint_required": False,
        "prune_callable": True,
        "prune_raises": False,
        "pruned_n": 2,
        "pruned_is_new": True,
    }
    base.update(overrides)
    return {"name": name, "facts": base}


CASES = [
    # 1. Benign fallthrough: nothing armed, engine declines to compress.
    facts("preflight_baseline_fallthrough"),
    # 2. Ollama runtime-context floor wins first (gate.py:46-58).
    facts(
        "ollama_runtime_context_too_small_break",
        ollama_runtime_context_error="Ollama runtime context is too small for Hermes tool use",
    ),
    # 3. Recovery flag armed but request below threshold → flag cleared, fallthrough.
    facts(
        "overflow_pending_below_threshold_clears_flag",
        provider_overflow_recovery_pending=True,
        preflight_threshold=100,
        request_pressure_tokens=50,
    ),
    # 4. Recovery armed at threshold with no attempt budget → fail-closed return.
    facts(
        "overflow_pending_at_threshold_exhausted_return",
        provider_overflow_recovery_pending=True,
        request_pressure_tokens=100,
        max_compression_attempts=0,
    ),
    # 5. Zero threshold arms overflow; other gates closed → bottom fail-closed return.
    facts(
        "overflow_zero_threshold_gate_closed_exhausted",
        provider_overflow_recovery_pending=True,
        preflight_threshold=0,
    ),
    # 6. Compressor in cooldown on a proven-oversized request → transient_block return.
    facts(
        "overflow_cooldown_transient_block_return",
        provider_overflow_recovery_pending=True,
        preflight_threshold=0,
        compression_cooldown=True,
    ),
    # 7. Managed window grown → continue, call refunded, pressure not re-armed.
    facts(
        "grown_window_continue_refunds_call",
        should_compress=True,
        grown_window=True,
        moa_prepared_request=True,
    ),
    # 8. Committed compaction → continue, attempt/pressure/MoA rebound, call refunded.
    facts(
        "compaction_committed_continue", should_compress=True, moa_prepared_request=True
    ),
    # 9. Progress-aware compression timeout → terminal break, refunded.
    facts(
        "compression_timeout_break", should_compress=True, compression_timed_out=True
    ),
    # 10. Compression lock skip → temporary defer, attempt refunded, pressure disarmed.
    facts(
        "compression_lock_skip_fallthrough",
        should_compress=True,
        messages_unchanged=True,
        lock_skipped=True,
        moa_prepared_request=True,
    ),
    # 11. Transient block skip → same deferred rebinding.
    facts(
        "compression_transient_block_skip_fallthrough",
        should_compress=True,
        messages_unchanged=True,
        transient_blocked=True,
    ),
    # 12. Reference-only handoff after compaction → break with the default final response.
    facts(
        "handoff_not_actionable_break_with_default_response",
        should_compress=True,
        handoff_not_actionable=True,
    ),
    # 13. Same handoff path keeps an already-set final response.
    facts(
        "handoff_not_actionable_keeps_prior_response",
        should_compress=True,
        handoff_not_actionable=True,
        final_response="Prior answer.",
    ),
    # 14. Stale pressure with no >5% cut → blocker armed, no compression.
    facts(
        "insufficient_progress_blocks_preflight",
        last_preflight_pressure=200,
        request_pressure_tokens=300,
        should_compress=True,
    ),
    # 15. Stale pressure but >5% cut → another pass warranted, compression proceeds.
    facts(
        "insufficient_progress_warrants_another_pass",
        last_preflight_pressure=200,
        request_pressure_tokens=150,
        should_compress=True,
    ),
    # 16. Cooldown warning: the engine names the block reason (preflight passes no spent count).
    facts(
        "cooldown_blocked_warning",
        compression_cooldown=True,
        blocked_info_callable=True,
        blocked_reason="host_timeout",
    ),
    # 17. attempts_spent is passed only at the post-tool site, never preflight.
    facts(
        "cooldown_should_now_not_attempts_exhausted_preflight",
        compression_cooldown=True,
        blocked_info_callable=True,
        blocked_should_now=True,
        blocked_reason=None,
    ),
    # 18. Compression disabled over the context window → deduped uncompressed warning.
    facts(
        "uncompressed_session_overflow_warn",
        compression_enabled=False,
        request_pressure_tokens=5000,
        uncompressed_context_length=4096,
    ),
    # 19. Rough estimate deferred to real usage → gate closed; the incoming progress-block flag
    #     is still carried through the verdict unchanged (turn_preflight_gate.py:42, :83).
    facts(
        "defer_preflight_with_incoming_block_preserved",
        should_compress=True,
        defer_preflight=True,
        preflight_compression_blocked=True,
    ),
    # 20. Post-tool: anchored usage is the pressure figure and drives compaction.
    facts(
        "post_tool_anchored_tokens_compress",
        anchored_tokens=1200,
        last_prompt_tokens=500,
        post_tool_should_compress=True,
    ),
    # 21. Post-tool: provider prompt_tokens used when no anchor exists.
    facts(
        "post_tool_last_prompt_tokens_compress",
        last_prompt_tokens=900,
        post_tool_should_compress=True,
    ),
    # 22. Post-tool: -1 sentinel means no real count; blocked branch commits the prune.
    facts(
        "post_tool_sentinel_zero_blocked_prune",
        compression_attempts=2,
        blocked_info_callable=True,
        blocked_reason=None,
    ),
    # 23. Post-tool lock skip refunds the attempt and makes no content change.
    facts(
        "post_tool_lock_skip_refunds_attempt",
        post_tool_should_compress=True,
        messages_unchanged=True,
        lock_skipped=True,
    ),
    # 24. Post-tool awaiting a fresh checkpoint → no-op before any pressure read.
    facts(
        "post_tool_awaiting_real_usage_noop", awaiting_real_usage_after_compression=True
    ),
    # 25. Post-tool reference-only handoff ends the turn without another model call.
    facts(
        "post_tool_handoff_end_turn",
        post_tool_should_compress=True,
        post_tool_handoff_not_actionable=True,
    ),
]


def main() -> None:
    cases = [
        {
            "name": source["name"],
            "facts": source["facts"],
            "expected": _expected(source["facts"]),
        }
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
