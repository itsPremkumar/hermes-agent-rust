"""Record deterministic turn-loop phase decisions from the pinned Python sources.

F4-Loop port of the pure decision cores of five real files, read/verified via ``ast``:

* ``agent/turn_overflow.py`` — the ordered recovery ladder of ``recover_from_overflow`` (:463),
  ``_recover_payload_too_large`` (:220), ``_recover_context_length`` (:360) and
  ``_clamp_output_cap`` (:279).
* ``agent/turn_truncation.py`` — ``boosted_output_cap`` (:390) and the continuation ceiling of
  ``_continue_text`` (:313).
* ``agent/turn_api_error.py`` — ``handle_api_error`` (:53) and ``settle_unrecovered_error`` (:271).
* ``agent/turn_recovery.py`` — ``compute_error_backoff`` (:1488),
  ``free_tier_cooldown_ends_turn`` (:1555), ``abort_turn_on_interrupt`` (:1413).
* ``agent/conversation_loop.py`` — ``_run_phase`` (:1525),
  ``_should_skip_model_call_for_reference_handoff`` (:190),
  ``_should_rearm_compression_budget`` (:226), ``_pressure_with_real_floor`` (:388),
  ``_billing_terminal_label`` (:599), ``_join_truncated_parts`` (:307).

The genuinely pure leaves are imported from the real source and *executed* over injected facts:
``boosted_output_cap`` (with ``_model_output_limit`` patched to the injected limit),
``_join_truncated_parts``, ``_should_rearm_compression_budget``, ``_pressure_with_real_floor``,
``_billing_terminal_label`` and ``_is_local_validation_error``. The composed phase/recovery/retry
verdicts are a Python mirror of the real check order (no Python helper literally named
``resolve_turn_phases`` exists) and are pinned by the AST contract checks in
``_verify_python_contract``. Every fact is a literal: no env, clock, random, filesystem, network,
config, credential, LLM or agent object is read.

Rust port: ``rust/hermes_backend/src/gateway_turn_phases.rs``.
Replay: ``rust/hermes_backend/tests/gateway_turn_phases_parity.rs``.
Freshness: ``migration/test_gateway_turn_phases_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_gateway_turn_phases_fixtures.py
"""

from __future__ import annotations

import ast
import json
import ssl
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.turn_api_error as ta  # noqa: E402 — real source
import agent.turn_recovery as tr  # noqa: E402 — real source
import agent.turn_truncation as tt  # noqa: E402 — real source
import agent.conversation_loop as cl  # noqa: E402 — real source
from agent.error_classifier import RETRYABLE_CLIENT_REASONS  # noqa: E402 — real source

OUT = _REPO / "migration" / "fixtures" / "gateway_turn_phases.json"

SCHEMA = "hermes-agent-gateway-turn-phases-v1"
SOURCE = (
    "agent/turn_overflow.py, agent/turn_truncation.py, agent/turn_api_error.py, "
    "agent/turn_recovery.py, agent/conversation_loop.py"
)
PARTIAL = (
    "decision core only: no clock/random/env/fs/network/LLM/agent read; message-flow and "
    "compression execution stay in hermes_backend::agent_loop; retry/cancel side effects stay "
    "behind sinks; compression is the only sanctioned cache break"
)

PHASES = (
    "preflight",
    "api_call",
    "api_error",
    "overflow_recovery",
    "truncation_recovery",
    "compression",
    "handoff_transition",
    "hook_middleware",
    "usage_accounting",
    "cancellation",
    "finalize",
)

RECOVERY_STEPS = (
    "fallthrough",
    "fail_turn",
    "compress_retry",
    "strip_images",
    "output_cap_clamp",
    "output_cap_fail",
    "server_rejection_retryable",
    "context_fail",
)

ERROR_CLASSES = (
    "shutdown",
    "interrupt",
    "local_validation",
    "client_nonretryable",
    "overflow",
    "rate_limited",
    "retries_exhausted",
    "retryable",
)

RETRY_ACTIONS = ("continue", "backoff", "break", "return")
TOP_ACTIONS = ("continue", "backoff", "break", "return", "fallthrough", "refuse")
CANCELS = ("none", "redirect", "abort")

# Constants mirrored from the real sources; AST-verified in _verify_python_contract.
MAX_LENGTH_CONTINUATIONS = 4
BOOST_FLOOR = 32768
OUTPUT_CAP_MARGIN = 64
RETRY_AFTER_CAP_S = 600.0
UNEXPLAINED_REJECTION_FRACTION = 0.5
WRAPUP_FRACTION = 0.8
MIN_CONTINUATION_OVERLAP = 32
RETRYABLE_CLIENT_REASON_VALUES = frozenset(reason.value for reason in RETRYABLE_CLIENT_REASONS)

EXPECTED_KEYS = (
    "phase",
    "supported",
    "action",
    "reason",
    "recovery_step",
    "safe_output_cap",
    "boosted_output_cap",
    "compression_attempts",
    "compression_exhausted",
    "error_class",
    "retry_action",
    "wait_s",
    "retry_count",
    "cancel",
    "hook_order",
    "pressure_tokens",
    "billing_label",
    "wrapup_injected",
    "skip_model_call",
    "restore_user",
    "cache_break",
    "rearm_compression_budget",
    "truncated_join",
)


def _error(kind: str) -> Exception:
    """Injected exception instances for the real ``_is_local_validation_error`` call."""
    if kind == "value":
        return ValueError("bad value")
    if kind == "type":
        return TypeError("bad type")
    if kind == "unicode":
        return UnicodeEncodeError("ascii", "\ud800", 0, 1, "bad")
    if kind == "json":
        return json.JSONDecodeError("bad", "{", 0)
    if kind == "ssl":
        return ssl.SSLError("tls failure")
    if kind == "none_not_iterable":
        return TypeError("'NoneType' object is not iterable")
    return RuntimeError("other")


# ---- deterministic cases: every fact key is always present -----------------------------------


DEFAULT_FACTS: dict[str, Any] = {
    "phase": "preflight",
    # overflow / truncation ladder
    "classified_reason": "unknown",
    "wrapped_output_cap_budget": None,
    "available_output_tokens": None,
    "is_output_cap_error": False,
    "old_context_tokens": 200_000,
    "request_tokens": 12_000,
    "compression_attempts": 0,
    "max_compression_attempts": 3,
    "compression_shrank": False,
    "images_strippable": False,
    "provider_reported_limit": None,
    "local_server": False,
    "error_quotes_measurement": False,
    "max_tokens": 4096,
    "requested_cap": None,
    "base_cap": None,
    "retry_n": 1,
    "model_output_limit": None,
    "truncated_parts": [],
    # error classification / retry / cancellation
    "error_kind": "other",
    "is_local_validation_error": False,
    "interpreter_shutting_down": False,
    "interrupt_requested": False,
    "preserve_redirect": False,
    "shrink_spent": False,
    "reasoning_spent": False,
    "retryable": True,
    "should_compress": False,
    "should_fallback": False,
    "is_rate_limited": False,
    "is_zai_overload": False,
    "retry_count": 0,
    "max_retries": 3,
    "free_tier_cooldown": False,
    "stale_credential_retry": False,
    "has_pending_fallback": False,
    "fallback_activated": False,
    "primary_recovery_attempted": False,
    "primary_recovery_ok": False,
    "auto_recover_action": "none",
    "retry_after_s": None,
    "adaptive_wait_s": None,
    "jittered_wait_s": 2.0,
    # usage / cost accounting
    "rough_pressure_tokens": 12_000,
    "last_real_prompt_tokens": 0,
    "awaiting_real_usage_after_compression": False,
    "billing_summary": "429 too many requests",
    "billing_unverified": False,
    "completed_compaction_pending": False,
    "prompt_tokens": 0,
    "threshold_tokens": 100_000,
    "run_budget_seconds": None,
    "elapsed_seconds": 0.0,
    "wrapup_injected": False,
    "tool_tail_available": False,
    "tool_tail_persisted": False,
    # handoff / delegation transition
    "handoff_would_drive": False,
    "user_message_restorable": False,
    "user_message_already_last": False,
}


def case(case_id: str, **overrides: Any) -> dict[str, Any]:
    facts = dict(DEFAULT_FACTS)
    for key, value in overrides.items():
        if key not in DEFAULT_FACTS:
            raise KeyError(f"unknown fact key {key!r} in case {case_id!r}")
        facts[key] = value
    # The boolean is derived by the REAL _is_local_validation_error from an injected exception.
    facts["is_local_validation_error"] = ta._is_local_validation_error(_error(facts["error_kind"]))
    return {"id": case_id, "facts": facts}


CASES = [
    # --- phase dispatch / fail-closed ---------------------------------------------------------
    case("baseline_preflight"),
    case("api_call_phase", phase="api_call"),
    case("finalize_phase", phase="finalize"),
    case("compression_sanctioned_cache_break", phase="compression"),
    case("unsupported_phase_fails_closed", phase="warp_to_future"),
    case("hook_middleware_phase", phase="hook_middleware"),
    # --- 413 payload-too-large ladder ----------------------------------------------------------
    case("payload_compress_and_retry", phase="overflow_recovery", classified_reason="payload_too_large", compression_shrank=True),
    case("payload_strip_images", phase="overflow_recovery", classified_reason="payload_too_large", images_strippable=True),
    case(
        "payload_fail_exhausted",
        phase="overflow_recovery",
        classified_reason="payload_too_large",
        compression_attempts=3,
        compression_shrank=True,
    ),
    case("payload_fail_no_progress", phase="overflow_recovery", classified_reason="payload_too_large"),
    # --- context-length / output-cap ladder ---------------------------------------------------
    case(
        "output_cap_clamp",
        phase="overflow_recovery",
        classified_reason="context_overflow",
        available_output_tokens=40_000,
        request_tokens=70_000,
        old_context_tokens=100_000,
    ),
    case(
        "output_cap_clamp_exhausted",
        phase="overflow_recovery",
        wrapped_output_cap_budget=40_000,
        available_output_tokens=40_000,
        compression_attempts=3,
    ),
    case(
        "output_cap_fail_without_budget",
        phase="overflow_recovery",
        classified_reason="context_overflow",
        is_output_cap_error=True,
    ),
    case(
        "server_rejection_retryable",
        phase="overflow_recovery",
        classified_reason="context_overflow",
        local_server=True,
        request_tokens=20_000,
        old_context_tokens=100_000,
    ),
    case(
        "provider_limit_adopted_compress",
        phase="overflow_recovery",
        classified_reason="context_overflow",
        provider_reported_limit=64_000,
        old_context_tokens=200_000,
        compression_shrank=True,
    ),
    case("context_fail_cannot_shrink", phase="overflow_recovery", classified_reason="context_overflow"),
    case(
        "wrapped_output_cap_is_context_error",
        phase="api_error",
        wrapped_output_cap_budget=32_000,
        available_output_tokens=32_000,
    ),
    # --- truncation / continuation ladder -----------------------------------------------------
    case("truncation_boost_first_retry", phase="truncation_recovery", retry_n=1),
    case(
        "truncation_boost_at_provider_ceiling",
        phase="truncation_recovery",
        retry_n=2,
        requested_cap=40_000,
        model_output_limit=8_192,
    ),
    case(
        "truncation_join_dedupes_stub_seam",
        phase="truncation_recovery",
        truncated_parts=[["A repeated fragment that is long enough ", True], ["A repeated fragment that is long enough and more", False]],
    ),
    # --- streamed error classification / retry verdicts ---------------------------------------
    case("shutdown_abandons_turn", phase="api_error", error_kind="other", interpreter_shutting_down=True),
    case("interrupt_hard_cancel", phase="api_error", interrupt_requested=True),
    case("interrupt_redirect_rebuilds", phase="api_error", interrupt_requested=True, preserve_redirect=True),
    case("local_validation_terminal", phase="api_error", error_kind="value", should_fallback=False),
    case("local_validation_fallback", phase="api_error", error_kind="value", should_fallback=True, fallback_activated=True),
    case(
        "client_nonretryable_fallback",
        phase="api_error",
        classified_reason="model_not_found",
        retryable=False,
        should_fallback=True,
        fallback_activated=True,
    ),
    case(
        "stale_credential_retry",
        phase="api_error",
        error_kind="other",
        is_local_validation_error=False,
        stale_credential_retry=True,
        retryable=False,
    ),
    case("rate_limited_backoff", phase="api_error", classified_reason="rate_limit", is_rate_limited=True, jittered_wait_s=4.0),
    case(
        "retry_after_capped",
        phase="api_error",
        classified_reason="rate_limit",
        is_rate_limited=True,
        retry_after_s=900.0,
    ),
    case(
        "free_tier_cooldown_ends_turn",
        phase="api_error",
        classified_reason="rate_limit",
        is_rate_limited=True,
        free_tier_cooldown=True,
    ),
    case(
        "retries_exhausted_primary_recovery",
        phase="api_error",
        retry_count=3,
        primary_recovery_ok=True,
    ),
    case(
        "retries_exhausted_fallback",
        phase="api_error",
        retry_count=3,
        fallback_activated=True,
    ),
    case(
        "retries_exhausted_auto_recover",
        phase="api_error",
        retry_count=3,
        auto_recover_action="continue",
    ),
    # --- handoff / delegation transitions -----------------------------------------------------
    case("handoff_skips_model_call", phase="handoff_transition", handoff_would_drive=True),
    case(
        "handoff_restores_user_ask",
        phase="handoff_transition",
        handoff_would_drive=True,
        user_message_restorable=True,
    ),
    case("no_handoff_transition", phase="handoff_transition"),
    # --- usage / cost accounting --------------------------------------------------------------
    case("pressure_floored_at_real_usage", phase="usage_accounting", last_real_prompt_tokens=48_000, rough_pressure_tokens=12_000),
    case("pressure_post_compaction_window", phase="usage_accounting", last_real_prompt_tokens=48_000, awaiting_real_usage_after_compression=True),
    case("billing_unverified_label", phase="usage_accounting", billing_unverified=True, billing_summary="402 payment required"),
    case(
        "run_budget_wrapup_injected",
        phase="usage_accounting",
        run_budget_seconds=100.0,
        elapsed_seconds=85.0,
        tool_tail_available=True,
    ),
    case(
        "run_budget_wrapup_persisted_tail",
        phase="usage_accounting",
        run_budget_seconds=100.0,
        elapsed_seconds=85.0,
        tool_tail_available=True,
        tool_tail_persisted=True,
    ),
    case(
        "compression_budget_rearmed",
        phase="usage_accounting",
        compression_attempts=2,
        completed_compaction_pending=True,
        prompt_tokens=30_000,
        threshold_tokens=100_000,
    ),
]


# ---- real helpers reached over injected facts -------------------------------------------------


def real_boosted_cap(facts: dict[str, Any]) -> int:
    """The REAL ``boosted_output_cap`` with the model limit injected."""
    agent = SimpleNamespace(max_tokens=facts["max_tokens"] or None)
    with patch.object(tt, "_model_output_limit", return_value=facts["model_output_limit"]):
        return tt.boosted_output_cap(agent, facts["requested_cap"], facts["retry_n"], facts["base_cap"])


def real_join(facts: dict[str, Any]) -> str:
    return cl._join_truncated_parts([tuple(part) for part in facts["truncated_parts"]])


def real_rearm(facts: dict[str, Any]) -> bool:
    return cl._should_rearm_compression_budget(
        facts["compression_attempts"],
        completed_compaction_pending=facts["completed_compaction_pending"],
        prompt_tokens=facts["prompt_tokens"],
        threshold_tokens=facts["threshold_tokens"],
    )


def real_pressure(facts: dict[str, Any]) -> int:
    compressor = SimpleNamespace(
        last_real_prompt_tokens=facts["last_real_prompt_tokens"],
        awaiting_real_usage_after_compression=facts["awaiting_real_usage_after_compression"],
    )
    return cl._pressure_with_real_floor(compressor, facts["rough_pressure_tokens"])


def real_billing_label(facts: dict[str, Any]) -> str:
    return cl._billing_terminal_label(facts["billing_summary"], facts["billing_unverified"])


# ---- Python mirror of the composed decision cores --------------------------------------------


def _phase(facts: dict[str, Any]) -> str:
    return facts["phase"] if facts["phase"] in PHASES else "unsupported"


def _clamp(available: int, old_ctx: int, request: int) -> int:
    local = old_ctx - request
    bound = min(available, local) if local > 0 else available
    return max(1, bound - OUTPUT_CAP_MARGIN)


def _recovery(facts: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {
        "action": "fallthrough",
        "step": "fallthrough",
        "safe_output_cap": 0,
        "boosted_output_cap": 0,
        "compression_attempts": 0,
        "exhausted": False,
    }
    phase = _phase(facts)
    if phase not in ("api_error", "overflow_recovery", "truncation_recovery"):
        return out
    out["boosted_output_cap"] = real_boosted_cap(facts)
    attempts = facts["compression_attempts"] + 1
    out["compression_attempts"] = attempts
    exhausted = attempts > facts["max_compression_attempts"]
    out["exhausted"] = exhausted

    if facts["classified_reason"] == "payload_too_large":
        if exhausted:
            out.update(action="return", step="fail_turn")
        elif facts["compression_shrank"]:
            out.update(action="break", step="compress_retry")
        elif facts["images_strippable"]:
            out.update(action="continue", step="strip_images")
        else:
            out.update(action="return", step="fail_turn")
        return out

    overflow = (
        facts["classified_reason"] == "context_overflow"
        or facts["wrapped_output_cap_budget"] is not None
    )
    if not overflow:
        return out

    if facts["available_output_tokens"] is not None:
        out["safe_output_cap"] = _clamp(
            facts["available_output_tokens"], facts["old_context_tokens"], facts["request_tokens"]
        )
        if exhausted:
            out.update(action="return", step="fail_turn")
        else:
            out.update(action="break", step="output_cap_clamp")
        return out

    if facts["is_output_cap_error"]:
        out.update(action="return", step="output_cap_fail")
        return out

    window = facts["provider_reported_limit"] or facts["old_context_tokens"]
    unexplained = (
        facts["local_server"]
        and not facts["error_quotes_measurement"]
        and window > 0
        and facts["request_tokens"] < window * UNEXPLAINED_REJECTION_FRACTION
    )
    if unexplained:
        out.update(action="return", step="server_rejection_retryable")
        return out

    if exhausted:
        out.update(action="return", step="fail_turn")
    elif facts["compression_shrank"] or (
        facts["provider_reported_limit"] is not None
        and facts["provider_reported_limit"] < facts["old_context_tokens"]
    ):
        out.update(action="break", step="compress_retry")
    else:
        out.update(action="return", step="context_fail")
    return out


def _classify(facts: dict[str, Any]) -> str:
    if facts["interpreter_shutting_down"]:
        return "shutdown"
    if facts["interrupt_requested"]:
        return "interrupt"
    if (
        facts["classified_reason"] in ("context_overflow", "payload_too_large")
        or facts["wrapped_output_cap_budget"] is not None
    ):
        return "overflow"
    client = (
        facts["is_local_validation_error"]
        or facts["shrink_spent"]
        or facts["reasoning_spent"]
        or (
            not facts["retryable"]
            and not facts["should_compress"]
            and facts["classified_reason"] not in RETRYABLE_CLIENT_REASON_VALUES
        )
    )
    if client:
        return "client_nonretryable"
    if facts["is_rate_limited"]:
        return "rate_limited"
    if facts["retry_count"] >= facts["max_retries"]:
        return "retries_exhausted"
    return "retryable"


def _cancel(facts: dict[str, Any]) -> str:
    if not facts["interrupt_requested"]:
        return "none"
    return "redirect" if facts["preserve_redirect"] else "abort"


def _backoff(facts: dict[str, Any]) -> float:
    if facts["retry_after_s"] is not None:
        return min(facts["retry_after_s"], RETRY_AFTER_CAP_S)
    if (facts["is_rate_limited"] or facts["is_zai_overload"]) and facts["adaptive_wait_s"] is not None:
        return facts["adaptive_wait_s"]
    return facts["jittered_wait_s"]


def _retry_exhausted(facts: dict[str, Any]) -> tuple[str, float, int]:
    if not facts["primary_recovery_attempted"] and facts["primary_recovery_ok"]:
        return "continue", 0.0, 0
    if facts["fallback_activated"]:
        return "break", 0.0, 0
    action = facts["auto_recover_action"]
    if action == "continue":
        return "continue", 0.0, 0
    if action == "break":
        return "break", 0.0, facts["retry_count"]
    return "return", 0.0, facts["retry_count"]


def _retry(facts: dict[str, Any], error_class: str, recovery: dict[str, Any]) -> tuple[str, float, int]:
    count = facts["retry_count"]
    if error_class == "shutdown":
        return "return", 0.0, count
    if error_class == "interrupt":
        return ("break" if _cancel(facts) == "redirect" else "return"), 0.0, count
    if error_class == "overflow":
        return recovery["action"], 0.0, count
    if error_class in ("local_validation", "client_nonretryable"):
        if facts["stale_credential_retry"]:
            return "continue", 0.0, 0
        if (facts["should_fallback"] or facts["is_local_validation_error"]) and facts["fallback_activated"]:
            return "break", 0.0, 0
        return "return", 0.0, count
    if error_class == "rate_limited" and not facts["free_tier_cooldown"]:
        return "backoff", _backoff(facts), count
    if error_class == "retryable":
        return "backoff", _backoff(facts), count
    return _retry_exhausted(facts)


def _hooks(facts: dict[str, Any], phase: str, error_class: str) -> list[str]:
    if phase == "api_error":
        order = ["stop_spinner", "thinking_callback_clear", "recover_before_classification"]
        if facts["interpreter_shutting_down"]:
            return order + ["shutdown_exit"]
        order += [
            "classify_api_error",
            "record_fallback_trigger",
            "api_request_error_hook",
            "recover_after_classification",
            "interrupt_gate",
        ]
        if error_class == "interrupt":
            return order
        order += ["route_classified_error", "settle_unrecovered_error"]
        if error_class != "overflow":
            order.append("backoff_wait")
        order.append("restart_preflight")
        return order
    if phase in ("overflow_recovery", "truncation_recovery"):
        return ["recovery_enter", "count_attempt", "compress_or_clamp", "restart_or_fail"]
    if phase == "handoff_transition":
        return ["restore_user_check", "skip_model_call_gate", "latched_field_copy_back"]
    if phase == "usage_accounting":
        return ["pressure_floor", "billing_label", "wrapup_gate"]
    if phase == "compression":
        return ["compression_enter", "sanctioned_cache_break"]
    if phase == "cancellation":
        return ["interrupt_gate", "persist_or_rebuild"]
    if phase == "hook_middleware":
        return ["pre_api_request_hook", "post_api_request_hook"]
    return ["phase_enter", "phase_exit"]


def _usage(facts: dict[str, Any]) -> tuple[int, str, bool]:
    pressure = real_pressure(facts)
    label = real_billing_label(facts)
    budget = facts["run_budget_seconds"]
    wrapup = bool(
        budget
        and budget > 0
        and not facts["wrapup_injected"]
        and facts["elapsed_seconds"] >= WRAPUP_FRACTION * budget
        and facts["tool_tail_available"]
        and not facts["tool_tail_persisted"]
    )
    return pressure, label, wrapup


def _handoff(facts: dict[str, Any]) -> tuple[bool, bool, str, str]:
    restore = bool(facts["user_message_restorable"] and not facts["user_message_already_last"])
    skip = bool(facts["handoff_would_drive"] and not restore)
    if skip:
        action, reason = "break", "handoff_skips_model_call"
    elif restore:
        action, reason = "continue", "user_ask_restored"
    else:
        action, reason = "fallthrough", "no_handoff_transition"
    return skip, restore, action, reason


# ---- expected value, produced by the mirror + REAL leaf helpers --------------------------------


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    phase = _phase(facts)
    recovery = _recovery(facts)
    error_class = _classify(facts)
    cancel = _cancel(facts)
    retry_action, wait_s, retry_count = _retry(facts, error_class, recovery)
    pressure, label, wrapup = _usage(facts)
    skip, restore, handoff_action, handoff_reason = _handoff(facts)
    hooks = _hooks(facts, phase, error_class)
    cache_break = phase == "compression" or recovery["step"] == "compress_retry"
    rearm = real_rearm(facts)
    truncated_join = real_join(facts)

    if phase == "unsupported":
        action, reason = "refuse", "unsupported_phase"
    elif phase == "api_error":
        action, reason = retry_action, error_class
    elif phase in ("overflow_recovery", "truncation_recovery"):
        action, reason = recovery["action"], recovery["step"]
    elif phase == "handoff_transition":
        action, reason = handoff_action, handoff_reason
    elif phase == "cancellation":
        action, reason = {
            "redirect": ("break", "redirect_preserved"),
            "abort": ("return", "hard_cancel"),
            "none": ("fallthrough", "no_interrupt"),
        }[cancel]
    elif phase == "compression":
        action, reason = "break", "sanctioned_cache_break"
    elif phase == "usage_accounting":
        action, reason = "continue", "usage_recorded"
    elif phase == "hook_middleware":
        action, reason = "continue", "hooks_ordered"
    else:
        action, reason = "fallthrough", "phase_ok"

    return {
        "phase": phase,
        "supported": phase != "unsupported",
        "action": action,
        "reason": reason,
        "recovery_step": recovery["step"],
        "safe_output_cap": recovery["safe_output_cap"],
        "boosted_output_cap": recovery["boosted_output_cap"],
        "compression_attempts": recovery["compression_attempts"],
        "compression_exhausted": recovery["exhausted"],
        "error_class": error_class,
        "retry_action": retry_action,
        "wait_s": wait_s,
        "retry_count": retry_count,
        "cancel": cancel,
        "hook_order": hooks,
        "pressure_tokens": pressure,
        "billing_label": label,
        "wrapup_injected": wrapup,
        "skip_model_call": skip,
        "restore_user": restore,
        "cache_break": cache_break,
        "rearm_compression_budget": rearm,
        "truncated_join": truncated_join,
    }


# ---- AST contract pinning: the mirror's rules must still match the real source ----------------


def _tree(relative: str) -> ast.Module:
    return ast.parse((_REPO / relative).read_text(encoding="utf-8"))


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _literal(tree: ast.Module, name: str) -> Any:
    for node in tree.body:
        targets = node.targets if isinstance(node, ast.Assign) else (
            [node.target] if isinstance(node, ast.AnnAssign) else []
        )
        if any(isinstance(target, ast.Name) and target.id == name for target in targets):
            return ast.literal_eval(node.value)
    raise AssertionError(f"constant {name!r} not found")


def _source_order(tree: ast.Module, names: tuple[str, ...]) -> list[int]:
    lines = {
        node.name: node.lineno
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in names
    }
    missing = set(names) - set(lines)
    assert not missing, missing
    return [lines[name] for name in names]


def _verify_python_contract() -> None:
    overflow = _tree("agent/turn_overflow.py")
    truncation = _tree("agent/turn_truncation.py")
    api_error = _tree("agent/turn_api_error.py")
    recovery = _tree("agent/turn_recovery.py")
    loop = _tree("agent/conversation_loop.py")
    retry_utils = _tree("agent/retry_utils.py")

    for required in (
        "recover_from_overflow",
        "_recover_payload_too_large",
        "_recover_context_length",
        "_clamp_output_cap",
        "_adopt_provider_context_limit",
    ):
        assert required in _functions(overflow), required
    for required in ("boosted_output_cap", "_continue_text", "partial_result"):
        assert required in _functions(truncation), required
    for required in ("handle_api_error", "settle_unrecovered_error", "_is_local_validation_error"):
        assert required in _functions(api_error), required
    for required in ("compute_error_backoff", "abort_turn_on_interrupt", "free_tier_cooldown_ends_turn"):
        assert required in _functions(recovery), required
    for required in (
        "_run_phase",
        "_should_skip_model_call_for_reference_handoff",
        "_restore_user_after_reference_handoff",
        "_should_rearm_compression_budget",
        "_pressure_with_real_floor",
        "_billing_terminal_label",
        "_join_truncated_parts",
        "_continuation_overlap_length",
    ):
        assert required in _functions(loop), required

    # Load-bearing order: the 413 branch precedes the generic context-length branch, which
    # precedes the fallthrough exit. Pin the exact source order via ast line numbers.
    lines = _source_order(
        overflow,
        (
            "_recover_payload_too_large",
            "_recover_context_length",
            "recover_from_overflow",
        ),
    )
    assert lines == sorted(lines), lines

    assert _literal(loop, "_MIN_CONTINUATION_OVERLAP") == MIN_CONTINUATION_OVERLAP
    assert _literal(overflow, "_UNEXPLAINED_REJECTION_FRACTION") == UNEXPLAINED_REJECTION_FRACTION
    assert _literal(retry_utils, "RETRY_AFTER_CAP_S") == RETRY_AFTER_CAP_S
    assert _literal(retry_utils, "LIVE_RETRY_WAIT_CAP_S") == 60.0
    assert RETRYABLE_CLIENT_REASON_VALUES == {
        "rate_limit",
        "upstream_rate_limit",
        "overloaded",
        "context_overflow",
        "payload_too_large",
        "long_context_tier",
        "thinking_signature",
    }

    # Pivotal real-leaf rules used by the mirror.
    assert tt.boosted_output_cap(SimpleNamespace(max_tokens=4096), None, 1) == 8192
    assert cl._join_truncated_parts([("abc ", False), ("abc def", True)]) == "abc abc def"
    assert cl._billing_terminal_label("429", False).startswith("Billing or credits exhausted:")
    assert "unverified" in cl._billing_terminal_label("429", True)
    assert ta._is_local_validation_error(ValueError("bad")) is True
    assert ta._is_local_validation_error(RuntimeError("bad")) is False
    assert ta._is_local_validation_error(TypeError("'NoneType' object is not iterable")) is False


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    return {
        "schema": SCHEMA,
        "source": SOURCE,
        "partial": PARTIAL,
        "phases": list(PHASES),
        "recovery_steps": list(RECOVERY_STEPS),
        "expected_keys": list(EXPECTED_KEYS),
        "cases": [
            {"id": source["id"], "facts": source["facts"], "expected": _expected(source["facts"])}
            for source in CASES
        ],
    }


def main() -> None:
    payload = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(payload['cases'])} cases)")


if __name__ == "__main__":
    main()
