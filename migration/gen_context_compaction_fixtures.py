"""Record deterministic turn-level compaction decisions from the pinned Python source.

F4 ports the no-LLM decision core of ``agent/turn_context_compaction.py``. The
REAL, side-effect-free helpers below are imported directly and *executed* on
injected facts (source citations in the Rust module):

* ``turn_context_compaction._blocked_compress_reason`` (:67-86)
* ``turn_context_compaction._codex_native_auto_compaction`` (:217-227)
* ``turn_context_compaction._refund_api_call`` (:103-113)
* ``turn_context_compaction._rearm_uncompressed_overflow_warn`` (:479-512)
* ``turn_context._should_idle_compact`` (:516-542)
* ``turn_context._should_run_preflight_estimate`` (:503-513)
* ``turn_context.compression_made_progress`` (:413-428)
* ``turn_context._compression_warrants_another_preflight_pass`` (:495-500)

Only the two orchestration trees (``_preflight_compression`` :230-345 and
``_run_preflight_passes`` :383-433) are inlined — the real methods mutate a live
agent, so each engine answer (should_compress, cooldown, deferral, growth) is
injected and the branch labels reproduced verbatim below. Token estimates that
normally call a model config / image-cost state are injected as literal facts
via a patched ``estimate_messages_tokens_rough`` / ``_preflight_request_tokens``.

Every input is a literal injected fact — no real user home, config, network,
clock, filesystem, agent or LLM call. The Rust replay is
``rust/hermes_core/tests/context_compaction_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_context_compaction_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest import mock

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

# The real, side-effect-free pure source functions (see module docstring).
from agent import turn_context as tc
from agent.turn_context import (
    _compression_warrants_another_preflight_pass,
    _should_idle_compact,
    _should_run_preflight_estimate,
    compression_made_progress,
)
from agent.turn_context_compaction import (
    _blocked_compress_reason,
    _codex_native_auto_compaction,
    _rearm_uncompressed_overflow_warn,
    _refund_api_call,
)

OUT = _REPO / "migration" / "fixtures" / "context_compaction.json"

# ---- injected-fact defaults (Python literals only) -------------------------

BLOCKED_DEFAULT = {
    "has_should_compress_info": False,
    "info_raises": False,
    "should_now": False,
    "reason": None,
    "attempts_spent": None,
}
IDLE_DEFAULT = {
    "enabled": False,
    "idle_after_seconds": 0,
    "idle_gap_seconds": 0.0,
    "tokens": 0,
    "floor_tokens": 0,
    "cooldown_active": False,
    "last_compaction_tokens": 0,
}
OVERFLOW_DEFAULT = {
    "context_length": 100,
    "messages": [],
    "uncompressed_tokens": 0,
}
PASS_DEFAULT = {
    "orig_len": 20,
    "new_len": 20,
    "orig_tokens": 200,
    "new_tokens": 200,
    "threshold_tokens": 100,
    "should_compress_after_pass": True,
    "unchanged": False,
    "lock_held": False,
}
FACTS_DEFAULT = {
    "compression_enabled": True,
    "review_fork_first_request_pending": False,
    "message_count": 4,
    "protect_first_n": 1,
    "protect_last_n": 1,
    "threshold_tokens": 100,
    "rough_tokens": 0,
    "preflight_tokens": 90,
    "request_pressure_anchored": False,
    "defer_to_real_usage": False,
    "api_mode": None,
    "codex_app_server_auto_compaction": None,
    "cooldown_active": False,
    "cooldown_remaining_seconds": 0.0,
    "should_compress": False,
    "grown_window": False,
    "should_compress_after_growth": False,
    "api_call_count": 4,
}


def blk(**kw):
    return {**BLOCKED_DEFAULT, **kw}


def idl(**kw):
    return {**IDLE_DEFAULT, **kw}


def ovf(messages=None, **kw):
    return {**OVERFLOW_DEFAULT, "messages": messages if messages is not None else [], **kw}


def pas(**kw):
    return {**PASS_DEFAULT, **kw}


def case(name, **kw):
    # `pass` is a Python keyword, so per-case overrides use `pas=` and are
    # remapped to the Rust fixture's `"pass"` bundle here.
    if "pas" in kw:
        kw["pass"] = kw.pop("pas")
    facts = {**FACTS_DEFAULT, **kw}
    for key, template in (
        ("blocked", BLOCKED_DEFAULT),
        ("idle", IDLE_DEFAULT),
        ("overflow", OVERFLOW_DEFAULT),
        ("pass", PASS_DEFAULT),
    ):
        facts[key] = {**template, **facts.get(key, {})}
    return {"name": name, "facts": facts}


# ---- tiny injected-fact doubles (no live agent / LLM) ----------------------


class _Engine:
    """Stand-in for a compressor exposing ``should_compress_info``."""

    def __init__(self, facts):
        self._facts = facts

    def should_compress_info(self, _tokens):
        if self._facts["info_raises"]:
            raise RuntimeError("engine probe raised")
        return self._facts["should_now"], self._facts["reason"]


class _PlainEngine:
    """Compressor double without the optional ``should_compress_info`` method."""


class _RouteAgent:
    """Only the two route attributes ``_codex_native_auto_compaction`` reads."""

    def __init__(self, api_mode=None, codex_auto=None):
        if api_mode is not None:
            self.api_mode = api_mode
        if codex_auto is not None:
            self.codex_app_server_auto_compaction = codex_auto


class _Budget:
    def __init__(self):
        self.refunded = 0

    def refund(self):
        self.refunded += 1


class _RefundAgent:
    def __init__(self):
        self.iteration_budget = _Budget()
        self._api_call_count = None


class _OverflowAgent:
    def __init__(self, context_length, messages):
        self.context_compressor = _RouteAgent()
        self.context_compressor.context_length = context_length
        self.messages = messages
        self.cleared = 0

    def _clear_context_overflow_warn(self):
        self.cleared += 1


def _content_messages(encoded):
    """Turn injected content facts into real wire dicts for the Python helper."""
    out = []
    for fact in encoded:
        if isinstance(fact, dict) and "text" in fact:
            out.append({"content": "x" * fact["text"]})
        elif fact == "not_dict":
            out.append(42)  # skipped by `isinstance(_m, dict)`
        elif fact == "non_text_empty":
            out.append({"content": None})
        elif fact == "non_text_nonempty":
            out.append({"content": {"image": [1]}})
        else:
            out.append({"content": ""})
    return out


# ---- inline orchestration trees (verbatim branch labels + citations) -------


def _estimate_gate(facts):
    """Real ``_should_run_preflight_estimate`` with the price injected."""
    messages = [{} for _ in range(facts["message_count"])]
    with mock.patch.object(
        tc, "estimate_messages_tokens_rough", lambda _msgs: facts["rough_tokens"]
    ):
        return _should_run_preflight_estimate(
            messages,
            facts["protect_first_n"],
            facts["protect_last_n"],
            facts["threshold_tokens"],
        )


def _preflight_verdict(facts):
    """``turn_context_compaction._preflight_compression`` (:230-345) branches."""
    if not facts["compression_enabled"]:  # :240-242
        return {"kind": "CompressionDisabled", "reason": None}
    if facts["review_fork_first_request_pending"] or not _estimate_gate(facts):  # :249-253
        return {"kind": "EstimateSkipped", "reason": None}

    # :268-271 — an anchored figure is never deferred.
    deferred = not facts["request_pressure_anchored"] and facts["defer_to_real_usage"]
    codex_native = _codex_native_auto_compaction(
        _RouteAgent(facts["api_mode"], facts["codex_app_server_auto_compaction"])
    )

    # :284-313 — mutually exclusive branches; deferred wins, then cooldown,
    # then the codex-native route, then the engine answer.
    if deferred:
        return {"kind": "DeferredToRealUsage", "reason": None}
    if facts["cooldown_active"]:
        if facts["preflight_tokens"] >= facts["threshold_tokens"]:  # :300-303
            return {
                "kind": "CooldownBlocked",
                "reason": f"cooldown:{facts['cooldown_remaining_seconds']:.0f}",
            }
        return {"kind": "CooldownSkipped", "reason": None}
    if codex_native:
        return {"kind": "CodexNativeAuto", "reason": None}

    should_compress = facts["should_compress"]  # :311-313
    if should_compress and facts["grown_window"]:  # :317-325
        should_compress = facts["should_compress_after_growth"]
    if should_compress:  # :326-329 -> _run_preflight_passes
        return {"kind": "ShouldCompress", "reason": None}

    # Line 313 calls _blocked_compress_reason WITHOUT attempts_spent; that
    # variant belongs to the pre-API site in turn_preflight.py (:367-369).
    line_313 = {**facts["blocked"], "attempts_spent": None}
    engine = _Engine(line_313) if line_313["has_should_compress_info"] else _PlainEngine()
    reason = _blocked_compress_reason(engine, facts["preflight_tokens"])
    if reason:  # :330-335
        return {"kind": "Blocked", "reason": reason}
    return {"kind": "SubThreshold", "reason": None}  # :336-344


def _pass_verdict(facts):
    """``turn_context_compaction._run_preflight_passes`` (:383-433) branches."""
    p = facts["pass"]
    if p["unchanged"] and p["lock_held"]:  # :391-403 — DEFER, not incompressibility
        return "LockDeferred"
    if not compression_made_progress(  # :409-415
        p["orig_len"], p["new_len"], p["orig_tokens"], p["new_tokens"]
    ):
        return "NoProgress"
    if not p["should_compress_after_pass"]:  # :420-421 (engine.should_compress)
        return "Compressed"
    if not _compression_warrants_another_preflight_pass(  # :422-433
        p["orig_tokens"], p["new_tokens"], p["threshold_tokens"]
    ):
        return "InsufficientProgress"
    return "ShouldCompress"  # loop continues


def _overflow_decision(facts):
    """Real ``_rearm_uncompressed_overflow_warn`` outcome (dedup cleared or not)."""
    o = facts["overflow"]
    agent = _OverflowAgent(o["context_length"], _content_messages(o["messages"]))
    with mock.patch.object(
        tc, "_preflight_request_tokens", lambda _a, _m, _p: o["uncompressed_tokens"]
    ):
        _rearm_uncompressed_overflow_warn(agent, agent.messages, "")
    return "Clear" if agent.cleared else "NoClear"


def _blocked_reason(facts):
    """Real ``_blocked_compress_reason`` with the injected engine answer."""
    b = facts["blocked"]
    engine = _Engine(b) if b["has_should_compress_info"] else _PlainEngine()
    reason = _blocked_compress_reason(
        engine, facts["preflight_tokens"], attempts_spent=b["attempts_spent"]
    )
    return reason or None


def expected(facts):
    """All recorded outputs for one injected-fact bundle."""
    idle = facts["idle"]
    verdict = _preflight_verdict(facts)
    return {
        "preflight_verdict": verdict,
        "pass_verdict": _pass_verdict(facts),
        "blocked_compress_reason": _blocked_reason(facts),
        "codex_native_auto_compaction": _codex_native_auto_compaction(
            _RouteAgent(facts["api_mode"], facts["codex_app_server_auto_compaction"])
        ),
        "refund_api_call": _refund_api_call(_RefundAgent(), facts["api_call_count"]),
        "should_idle_compact": _should_idle_compact(
            enabled=idle["enabled"],
            idle_after_seconds=idle["idle_after_seconds"],
            idle_gap_seconds=idle["idle_gap_seconds"],
            tokens=idle["tokens"],
            floor_tokens=idle["floor_tokens"],
            cooldown_active=idle["cooldown_active"],
            last_compaction_tokens=idle["last_compaction_tokens"],
        ),
        "should_run_preflight_estimate": _estimate_gate(facts),
        "compression_made_progress": compression_made_progress(
            facts["pass"]["orig_len"],
            facts["pass"]["new_len"],
            facts["pass"]["orig_tokens"],
            facts["pass"]["new_tokens"],
        ),
        "compression_warrants_another_preflight_pass": (
            _compression_warrants_another_preflight_pass(
                facts["pass"]["orig_tokens"],
                facts["pass"]["new_tokens"],
                facts["pass"]["threshold_tokens"],
            )
        ),
        "overflow_warn_decision": _overflow_decision(facts),
    }


# ---- 25 deterministic cases ------------------------------------------------

CASES = [
    case(
        "disabled",
        compression_enabled=False,
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=120.0, tokens=1000, floor_tokens=100),
        overflow=ovf([{"text": 40}]),
    ),
    case("estimate_gate_skipped", message_count=3, protect_first_n=1, protect_last_n=1, rough_tokens=0),
    case(
        "review_fork_pending",
        review_fork_first_request_pending=True,
        message_count=64,
        should_compress=True,
    ),
    case(
        "few_but_huge_hermes_codex_mode",
        message_count=2,
        rough_tokens=150,
        api_mode="codex_app_server",
        codex_app_server_auto_compaction="hermes",
        should_compress=True,
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=120, tokens=950, floor_tokens=100, last_compaction_tokens=900),
        overflow=ovf(["non_text_nonempty"], uncompressed_tokens=500),
        api_call_count=0,
    ),
    case(
        "deferred_to_real_usage",
        defer_to_real_usage=True,
        overflow=ovf([{"text": 10}], context_length=None),
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=90, tokens=500, floor_tokens=100, cooldown_active=True),
    ),
    case("anchored_not_deferred", defer_to_real_usage=True, request_pressure_anchored=True, should_compress=True),
    case(
        "cooldown_over_threshold",
        cooldown_active=True,
        preflight_tokens=120,
        cooldown_remaining_seconds=7.2,
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=61, tokens=100, floor_tokens=100),
        pas=pas(orig_len=20, new_len=20, orig_tokens=200, new_tokens=199),
    ),
    case(
        "cooldown_under_threshold",
        cooldown_active=True,
        preflight_tokens=90,
        blocked=blk(has_should_compress_info=False),
    ),
    case(
        "codex_native_native_default",
        api_mode="codex_app_server",
        overflow=ovf([{"text": 20}, {"text": 30}]),
    ),
    case(
        "codex_native_off_uppercase",
        api_mode="codex_app_server",
        codex_app_server_auto_compaction="OFF",
        blocked=blk(has_should_compress_info=True, info_raises=True),
        pas=pas(orig_len=20, new_len=19, orig_tokens=200, new_tokens=170),
    ),
    case(
        "blocked_reason_ineffective",
        should_compress=False,
        blocked=blk(has_should_compress_info=True, should_now=False, reason="ineffective"),
        pas=pas(orig_len=20, new_len=20, orig_tokens=200, new_tokens=195),
    ),
    case(
        "blocked_no_method",
        should_compress=False,
        blocked=blk(has_should_compress_info=False),
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=200, tokens=200, floor_tokens=100),
    ),
    case(
        "blocked_attempts_exhausted",
        should_compress=False,
        blocked=blk(has_should_compress_info=True, should_now=True, reason=None, attempts_spent=3),
        api_call_count=4,
    ),
    case(
        "grown_window_clears_need",
        should_compress=True,
        grown_window=True,
        should_compress_after_growth=False,
        pas=pas(orig_len=20, new_len=18, orig_tokens=200, new_tokens=90, should_compress_after_pass=False),
    ),
    case(
        "grown_window_still_needed",
        should_compress=True,
        grown_window=True,
        should_compress_after_growth=True,
        overflow=ovf(["non_text_nonempty"], uncompressed_tokens=60),
    ),
    case(
        "idle_last_compaction_raises_floor",
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=120, tokens=950, floor_tokens=100, last_compaction_tokens=900),
    ),
    case(
        "pass_fewer_rows_progress",
        pas=pas(orig_len=20, new_len=15, orig_tokens=200, new_tokens=180),
    ),
    case(
        "pass_no_progress",
        pas=pas(orig_len=20, new_len=20, orig_tokens=200, new_tokens=199),
    ),
    case(
        "pass_lock_deferred",
        pas=pas(unchanged=True, lock_held=True),
    ),
    case(
        "pass_insufficient_progress",
        # Fewer rows counts as progress, but a 2.5% token cut does not warrant
        # another pass on a request still above threshold.
        pas=pas(orig_len=20, new_len=19, orig_tokens=200, new_tokens=195),
    ),
    case(
        "pass_below_threshold",
        pas=pas(orig_len=20, new_len=18, orig_tokens=200, new_tokens=90, should_compress_after_pass=False),
    ),
    case(
        "cooldown_precedence_over_codex",
        cooldown_active=True,
        preflight_tokens=130,
        cooldown_remaining_seconds=4,
        api_mode="codex_app_server",
        codex_app_server_auto_compaction="native",
    ),
    case(
        "estimate_gate_count_overrides",
        message_count=10,
        rough_tokens=0,
        should_compress=True,
    ),
    case(
        "deferred_precedence_over_cooldown",
        defer_to_real_usage=True,
        cooldown_active=True,
        api_mode="codex_app_server",
    ),
    case(
        "overflow_multimodal_forces_keep",
        overflow=ovf(["not_dict", "non_text_nonempty"], uncompressed_tokens=500),
        idle=idl(enabled=True, idle_after_seconds=60, idle_gap_seconds=120, tokens=500, floor_tokens=100),
        api_call_count=1,
    ),
]


def main():
    cases = [{"name": c["name"], "facts": c["facts"], "expected": expected(c["facts"])} for c in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
