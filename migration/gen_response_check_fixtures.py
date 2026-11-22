"""Record deterministic post-call response-verification results.

F4 port of the CPU-bound, no-I/O decision core around ``check_api_response``. The REAL Python
helpers whose rules are inlined here (with source line citations):

* ``agent/turn_response_check.py`` — ``_codex_finish_reason`` (47-64), ``_derive_finish_reason``
  (67-89), the action core of ``check_api_response`` (92-223) and of ``retry_invalid_response``
  (241-358).
* ``agent/turn_recovery.py`` — ``validate_response_shape`` (1571-1620), ``_failure_hint_for``
  (1661-1679).
* ``agent/turn_empty_response.py`` — ``_latest_user_display_kind`` (42-46),
  ``_notification_turn_without_tool_round`` (49-63), ``_MACHINERY_DISPLAY_KINDS`` (32).
* ``agent/turn_recovery_codex.py`` — ``_codex_soft_failure_error`` (81-93).
* ``agent/turn_failure_copy.py`` — ``_INVALID_RESPONSE_CODES`` (156-161),
  ``invalid_response_failure_reason`` (164-175), ``_EXIT_REASON_FAILURES`` (134-152),
  ``exit_reason_failure`` (178-184).
* ``agent/turn_truncation.py`` — the action core of ``handle_content_policy_refusal`` (722-815).

The helpers are inlined, not imported: the real call sites bind agents, transports, locks, clocks
and DB handles. Every case is a closed injected-fact dict — no real user home, config, network,
clock, filesystem, lock or LLM call. The Rust replay is
``rust/hermes_core/tests/response_check_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_response_check_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "response_check.json"

# ---- constants (verbatim values from the cited Python) ----------------------

MACHINERY_DISPLAY_KINDS = frozenset({  # turn_empty_response.py:32
    "internal_notification", "process_complete", "async_delegation_complete",
})

# turn_failure_copy.py:156-161 (FailoverReason values)
INVALID_RESPONSE_CODES = {
    429: "rate_limit",
    500: "server_error", 502: "server_error",
    503: "overloaded", 529: "overloaded",
    504: "timeout", 524: "timeout",
}
DEFAULT_INVALID_RESPONSE_CODE = "invalid_response"  # turn_failure_copy.py:23-26

# turn_failure_copy.py:134-152 — (prefix, failure_reason, retryable, fails_turn).
EXIT_REASON_FAILURES = (
    ("empty_response_exhausted", "empty_response", True, False),
    ("all_retries_exhausted_no_response", "server_error", True, True),
    ("pending_tool_result", "loop_error", True, True),
    ("interpreter_shutdown", "interpreter_shutdown", False, True),
    ("local_processing_error", "loop_error", False, False),
    ("repeated_outer_errors", "loop_error", True, True),
    ("error_near_max_iterations", "loop_error", True, True),
    ("context_compression_timeout", "context_overflow", False, True),
    ("context_compression_exhausted", "context_overflow", False, True),
    ("ollama_runtime_context_too_small", "context_overflow", False, True),
    ("redirect_restart_limit_exceeded", "loop_error", True, False),
    ("rebuilt_restart_limit_exceeded", "loop_error", True, False),
)

BREAK = "break"
CONTINUE = "continue"
RETURN = "return"
FALLTHROUGH = "fallthrough"


# ---- verbatim pure ports ---------------------------------------------------


def codex_finish_reason(status, incomplete_reason):
    """_codex_finish_reason (turn_response_check.py:47-64)."""
    status = (status if isinstance(status, str) else "").strip().lower()
    reason = (
        str(incomplete_reason).strip().lower()
        if incomplete_reason is not None else None
    )
    if status == "incomplete":
        if reason in {"max_output_tokens", "length"}:
            return "incomplete"
        if reason == "content_filter":
            return "content_filter"
    return "stop"


def derive_finish_reason(facts):
    """_derive_finish_reason (turn_response_check.py:67-89) over injected facts."""
    if facts["api_mode"] == "codex_responses":
        finish_reason = codex_finish_reason(
            facts.get("status"), facts.get("incomplete_reason")
        )
        if finish_reason == "incomplete" and facts.get("tool_calls_present", False):
            return "length"
        return finish_reason
    finish_reason = facts.get("normalized_finish_reason") or ""
    if (
        facts["api_mode"] != "bedrock_converse"
        and facts.get("treat_stop_as_truncated", False)
        and finish_reason == "stop"
    ):
        return "length"
    return finish_reason


def validate_response_shape(facts):
    """validate_response_shape (turn_recovery.py:1571-1620) over injected facts.

    ``transport_valid`` substitutes for ``transport.validate_response(response)``.
    """
    if facts.get("transport_valid", False):
        return {"invalid": False, "error_details": []}
    if facts.get("response_is_none", False):
        return {"invalid": True, "error_details": ["response is None"]}
    if facts["api_mode"] == "codex_responses":
        status = str(facts.get("status") or "").strip().lower()
        if status in {"failed", "cancelled"}:
            message = facts.get("error_message") or (
                f"Responses API returned status '{status}'"
            )
            return {
                "invalid": True,
                "error_details": [f"response.status={status}: {message}"],
            }
        out_text = facts.get("output_text")
        if isinstance(out_text, str) and out_text.strip():
            return {"invalid": False, "error_details": []}
        return {"invalid": True, "error_details": ["response.output is empty"]}
    if facts["api_mode"] == "anthropic_messages":
        detail = "response.content invalid (not a non-empty list)"
    elif facts["api_mode"] == "bedrock_converse":
        detail = "Bedrock response invalid (no output or choices)"
    else:
        detail = {
            "absent": "response has no 'choices' attribute",
            "none": "response.choices is None",
            "empty": "response.choices is empty",
            "nonempty": "response.choices is empty",
        }[facts.get("choices", "absent")]
    return {"invalid": True, "error_details": [detail]}


def latest_user_display_kind(messages):
    """_latest_user_display_kind (turn_empty_response.py:42-46)."""
    for msg in reversed(messages):
        if isinstance(msg, dict) and msg.get("role") == "user":
            return msg.get("display_kind")
    return None


def is_machinery_turn(messages):
    """_notification_turn_without_tool_round (turn_empty_response.py:49-63)."""
    for msg in reversed(messages):
        if not isinstance(msg, dict):
            continue
        if msg.get("role") == "tool":
            return False
        if msg.get("role") == "user":
            return msg.get("display_kind") in MACHINERY_DISPLAY_KINDS
    return False


def codex_soft_failure_error(error):
    """_codex_soft_failure_error (turn_recovery_codex.py:81-93)."""
    if not error:
        return {}
    fields = {
        "code": error.get("code"),
        "message": error.get("message"),
    }
    return {
        key: value
        for key, value in fields.items()
        if isinstance(value, str) and value.strip()
    }


def invalid_response_failure_reason(error_code):
    """invalid_response_failure_reason (turn_failure_copy.py:164-175)."""
    if error_code is None:
        return DEFAULT_INVALID_RESPONSE_CODE
    try:
        code = int(error_code)
    except (TypeError, ValueError):
        return DEFAULT_INVALID_RESPONSE_CODE
    return INVALID_RESPONSE_CODES.get(code, DEFAULT_INVALID_RESPONSE_CODE)


def exit_reason_failure(turn_exit_reason):
    """exit_reason_failure (turn_failure_copy.py:178-184)."""
    reason = str(turn_exit_reason or "")
    for prefix, code, retryable, fails_turn in EXIT_REASON_FAILURES:
        if reason.startswith(prefix):
            return {
                "reason": code,
                "retryable": retryable,
                "fails_turn": fails_turn,
            }
    return None


def failure_hint_for(code, api_duration):
    """_failure_hint_for (turn_recovery.py:1661-1679)."""
    if code == 524:
        return f"upstream provider timed out (Cloudflare 524, {api_duration:.0f}s)"
    if code == 504:
        return f"upstream gateway timeout (504, {api_duration:.0f}s)"
    if code == 429:
        return "rate limited by upstream provider (429)"
    if code in {500, 502}:
        return f"upstream server error ({code}, {api_duration:.0f}s)"
    if code in {503, 529}:
        return f"upstream provider overloaded ({code})"
    if code is not None:
        return f"upstream error (code {code}, {api_duration:.0f}s)"
    if api_duration < 10:
        return f"fast response ({api_duration:.1f}s) — likely rate limited"
    if api_duration > 60:
        return f"slow response ({api_duration:.0f}s) — likely upstream timeout"
    return f"response time {api_duration:.1f}s"


def retry_invalid_response_action(facts):
    """Pure action selection of retry_invalid_response (turn_response_check.py:241-358)."""
    if facts.get("soft_failure_recovered", False):
        return CONTINUE
    retry_count = facts.get("retry_count", 0) + 1
    activated = facts.get("fallback_available", False) and facts.get(
        "activated_fallback", False
    )
    if activated:
        return BREAK
    if retry_count >= facts.get("max_retries", 0):
        return RETURN
    if facts.get("interrupted", False):
        return RETURN
    if facts.get("redirect_pending", False):
        return BREAK
    return CONTINUE


def handle_content_policy_refusal_action(facts):
    """Action selection of handle_content_policy_refusal (turn_truncation.py:722-815)."""
    return BREAK if facts.get("activated_fallback", False) else RETURN


def response_action(case):
    """Pure routing core of check_api_response (turn_response_check.py:92-223)."""
    facts = case["facts"]
    if validate_response_shape(facts)["invalid"]:
        return retry_invalid_response_action(case["invalid"])
    finish_reason = derive_finish_reason(facts)
    if finish_reason == "content_filter":
        return handle_content_policy_refusal_action(case["refusal"])
    if finish_reason == "length":
        return case["truncation_action"]
    return BREAK


# ---- deterministic cases ---------------------------------------------------


def facts(api_mode="chat_completions", **overrides):
    row = {
        "api_mode": api_mode,
        "transport_valid": True,
        "response_is_none": False,
        "status": None,
        "incomplete_reason": None,
        "output_text": None,
        "tool_calls_present": False,
        "choices": "nonempty",
        "error_message": None,
        "error_code": None,
        "normalized_finish_reason": "stop",
        "treat_stop_as_truncated": False,
    }
    row.update(overrides)
    return row


def invalid(**overrides):
    row = {
        "soft_failure_recovered": False,
        "retry_count": 0,
        "max_retries": 3,
        "fallback_available": False,
        "activated_fallback": False,
        "interrupted": False,
        "redirect_pending": False,
    }
    row.update(overrides)
    return row


def refusal(**overrides):
    row = {"activated_fallback": False}
    row.update(overrides)
    return row


def user(display_kind=None):
    return {"role": "user", "display_kind": display_kind}


def case(
    name,
    *,
    response_facts=None,
    invalid_facts=None,
    refusal_facts=None,
    truncation_action=BREAK,
    messages=None,
    error=None,
    error_code=None,
    turn_exit_reason=None,
    failure_code=None,
    api_duration=2.5,
):
    return {
        "name": name,
        "facts": response_facts or facts(),
        "invalid": invalid_facts or invalid(),
        "refusal": refusal_facts or refusal(),
        "truncation_action": truncation_action,
        "messages": messages or [],
        "error": error or {},
        "error_code": error_code,
        "turn_exit_reason": turn_exit_reason,
        "failure_code": failure_code,
        "api_duration": api_duration,
    }


CASES = [
    case(
        "codex_completed_text",
        response_facts=facts("codex_responses", status="completed"),
    ),
    case(
        "codex_incomplete_max_output_text_turn",
        response_facts=facts(
            "codex_responses", status="incomplete", incomplete_reason="max_output_tokens"
        ),
    ),
    case(
        "codex_incomplete_with_tool_call_rerouted_to_length",
        response_facts=facts(
            "codex_responses",
            status="incomplete",
            incomplete_reason="MAX_OUTPUT_TOKENS",
            tool_calls_present=True,
        ),
        truncation_action=CONTINUE,
    ),
    case(
        "codex_content_filter_terminal",
        response_facts=facts(
            "codex_responses", status="incomplete", incomplete_reason="content_filter"
        ),
    ),
    case(
        "codex_content_filter_fallback_break",
        response_facts=facts(
            "codex_responses", status="incomplete", incomplete_reason="content_filter"
        ),
        refusal_facts=refusal(activated_fallback=True),
    ),
    case(
        "codex_failed_status_to_retry",
        response_facts=facts(
            "codex_responses",
            transport_valid=False,
            status="failed",
            error_message="insufficient_quota",
            error_code="429",
        ),
    ),
    case(
        "codex_cancelled_status_default_message",
        response_facts=facts("codex_responses", transport_valid=False, status=" CANCELLED "),
        invalid_facts=invalid(retry_count=2, max_retries=3),
    ),
    case(
        "codex_empty_output_with_text_deferred",
        response_facts=facts(
            "codex_responses",
            transport_valid=False,
            status="incomplete",
            output_text="  partial answer  ",
        ),
    ),
    case(
        "codex_empty_output_no_text_terminal",
        response_facts=facts(
            "codex_responses", transport_valid=False, status="incomplete", output_text=""
        ),
        invalid_facts=invalid(retry_count=2, max_retries=3),
    ),
    case(
        "response_is_none",
        response_facts=facts(transport_valid=False, response_is_none=True),
    ),
    case(
        "chat_no_choices_attribute",
        response_facts=facts(transport_valid=False, choices="absent"),
    ),
    case(
        "chat_choices_none",
        response_facts=facts(transport_valid=False, choices="none"),
    ),
    case(
        "chat_choices_empty",
        response_facts=facts(transport_valid=False, choices="empty"),
    ),
    case(
        "anthropic_content_invalid",
        response_facts=facts("anthropic_messages", transport_valid=False),
    ),
    case(
        "bedrock_response_invalid",
        response_facts=facts("bedrock_converse", transport_valid=False),
    ),
    case(
        "chat_valid_stop_breaks",
        response_facts=facts(transport_valid=True, normalized_finish_reason="stop"),
    ),
    case(
        "chat_suspicious_stop_is_length",
        response_facts=facts(
            transport_valid=True,
            normalized_finish_reason="stop",
            treat_stop_as_truncated=True,
        ),
        truncation_action=CONTINUE,
    ),
    case(
        "bedrock_stop_never_folded_to_length",
        response_facts=facts(
            "bedrock_converse",
            transport_valid=True,
            normalized_finish_reason="stop",
            treat_stop_as_truncated=True,
        ),
    ),
    case(
        "machinery_notice_without_tool_round",
        messages=[user("internal_notification")],
    ),
    case(
        "machinery_notice_after_tool_round",
        messages=[user("process_complete"), {"role": "tool", "call_id": "call_1"}],
    ),
    case(
        "human_user_after_machinery",
        messages=[user("async_delegation_complete"), user(None)],
    ),
    case(
        "invalid_reason_code_429",
        error={"code": "429", "message": "rate limited"},
        error_code="429",
        failure_code=429,
        api_duration=2.5,
    ),
    case(
        "invalid_reason_code_unknown_and_prefix_exit",
        error={"code": 599, "message": None},
        error_code="599",
        turn_exit_reason="local_processing_error(bad reply)",
        failure_code=599,
        api_duration=12.3,
    ),
    case(
        "soft_failure_pool_recovery_retries",
        response_facts=facts("codex_responses", status="failed", transport_valid=False),
        invalid_facts=invalid(soft_failure_recovered=True, retry_count=2, max_retries=2),
        error={"code": "billing", "message": "hard limit reached"},
        error_code="429",
        failure_code=504,
        api_duration=75.0,
    ),
]


def _expected(case):
    soft = case["error"]
    code = case["error_code"]
    failure_code = case["failure_code"]
    return {
        "codex_finish_reason": codex_finish_reason(
            case["facts"].get("status"), case["facts"].get("incomplete_reason")
        ),
        "derive_finish_reason": derive_finish_reason(case["facts"]),
        "validate_response_shape": validate_response_shape(case["facts"]),
        "latest_user_display_kind": latest_user_display_kind(case["messages"]),
        "is_machinery_turn": is_machinery_turn(case["messages"]),
        "codex_soft_failure_error": codex_soft_failure_error(soft),
        "invalid_response_failure_reason": invalid_response_failure_reason(code),
        "exit_reason_failure": exit_reason_failure(case["turn_exit_reason"]),
        "failure_hint_for": failure_hint_for(failure_code, case["api_duration"]),
        "retry_invalid_response_action": retry_invalid_response_action(case["invalid"]),
        "handle_content_policy_refusal_action": handle_content_policy_refusal_action(
            case["refusal"]
        ),
        "response_action": response_action(case),
    }


def main() -> None:
    cases = []
    for case in CASES:
        # The hint's integer code is an injected fact in its own right: derive it from the
        # string error code when no explicit failure_code was supplied (Python's int()).
        failure_code = case["failure_code"]
        if failure_code is None and case["error_code"] is not None:
            try:
                failure_code = int(case["error_code"])
            except (TypeError, ValueError):
                failure_code = None
        row = {**case, "failure_code": failure_code}
        cases.append({**row, "expected": _expected(row)})
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
