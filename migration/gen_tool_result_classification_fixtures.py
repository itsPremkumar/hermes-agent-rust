"""Record deterministic tool-result classification decisions from the pinned Python.

F4 port of the pure tool-result helpers. The leaf helpers are imported **directly** from the
real module `agent.tool_result_classification` (they are genuinely I/O-free), with source line
citations:

* ``tool_may_have_side_effect`` (23-24), ``NO_EFFECT_TOOL_NAMES`` (16-21).
* ``is_guardrail_refusal`` (34-42), ``GUARDRAIL_REFUSAL_KEY`` (31).
* ``has_failure_marker`` (52-56), ``_FAILURE_MARKER_RE`` (48-50).
* ``is_rate_limited`` (67-84), ``_RETRY_AFTER_KEYS`` (63).
* ``shape_failure_error`` (86-101), ``_FAILED_STATUSES`` (59).
* ``file_mutation_result_landed`` (104-118), ``FILE_MUTATING_TOOL_NAMES`` (10).

Only the composed *category* order is inlined, from ``classify_tool_failure``
(`agent/tool_guardrails.py:210-236`) / ``_detect_tool_failure`` (`agent/display.py:1028-1078`).
Python has no `ToolResultClass` enum: the categories name real outcomes of those classifiers
(landed mutation, guardrail refusal, failure, throttle, success). Every case is a closed
injected-fact dict — no real home, config, network, clock, filesystem, lock or LLM. The Rust
replay is `rust/hermes_core/tests/tool_result_classification_parity.rs`.

Run with the pinned test python:
  <test python> migration/gen_tool_result_classification_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.tool_result_classification import (  # noqa: E402
    FILE_MUTATING_TOOL_NAMES,
    GUARDRAIL_REFUSAL_KEY,
    NO_EFFECT_TOOL_NAMES,
    file_mutation_result_landed,
    has_failure_marker,
    is_guardrail_refusal,
    is_rate_limited,
    shape_failure_error,
    tool_may_have_side_effect,
)

OUT = _REPO / "migration" / "fixtures" / "tool_result_classification.json"

SUCCESS = "success"
MUTATION_LANDED = "mutation_landed"
GUARDRAIL_REFUSAL = "guardrail_refusal"
FAILURE = "failure"
RATE_LIMITED = "rate_limited"

CATEGORY_VOCABULARY = (
    SUCCESS,
    MUTATION_LANDED,
    GUARDRAIL_REFUSAL,
    FAILURE,
    RATE_LIMITED,
)


def _loads(text: str):
    """Mirror `utils.files.safe_json_loads` (json.loads with a None default)."""
    try:
        return json.loads(text)
    except (ValueError, TypeError, RecursionError):
        return None


def _failure_category(result) -> str:
    """Throttle vs plain failure (`is_rate_limited`, tool_guardrails.py:389)."""
    return RATE_LIMITED if is_rate_limited(result) else FAILURE


def classify_tool_result_category(tool_name: str, result) -> str:
    """Category of `classify_tool_failure` (tool_guardrails.py:210-236).

    The `(bool, suffix)` copy is intentionally dropped — only the real decision category is
    recorded. Suffix copy (`" [error]"`, `" [exit N]"`, `" [full]"`) is not a pure routing fact.
    """
    if result is None:
        return SUCCESS
    if file_mutation_result_landed(tool_name, result):
        return MUTATION_LANDED
    if is_guardrail_refusal(result):
        return GUARDRAIL_REFUSAL

    data = result if isinstance(result, dict) else _loads(result) if isinstance(result, str) else None
    if tool_name == "terminal":
        exit_code = data.get("exit_code") if isinstance(data, dict) else None
        if exit_code is not None and exit_code != 0:
            return _failure_category(result)

    if isinstance(data, dict):
        failed = data.get("success") is False
        err = data.get("error") or data.get("message")
        if (err and (failed or "error" in data)) or shape_failure_error(data):
            return _failure_category(result)
        # A JSON object is judged by its top-level shape only; a substring marker inside one
        # is never consulted (tool_guardrails.py:230-235).
        return SUCCESS

    if isinstance(result, str) and has_failure_marker(result):
        return _failure_category(result)
    return SUCCESS


def _shape_input(result):
    """The dict `shape_failure_error` is called with at the real call site."""
    if isinstance(result, dict):
        return result
    if isinstance(result, str):
        data = _loads(result)
        return data if isinstance(data, dict) else None
    return None


def case(name: str, tool_name: str, result) -> dict:
    shape = _shape_input(result)
    return {
        "name": name,
        "tool_name": tool_name,
        "result": result,
        "expected": {
            "tool_may_have_side_effect": tool_may_have_side_effect(tool_name),
            "is_guardrail_refusal": is_guardrail_refusal(result),
            "has_failure_marker": has_failure_marker(result if isinstance(result, str) else ""),
            "is_rate_limited": is_rate_limited(result),
            "shape_failure_error": shape_failure_error(shape) if shape is not None else None,
            "file_mutation_result_landed": file_mutation_result_landed(tool_name, result),
            "classify_tool_result": classify_tool_result_category(tool_name, result),
        },
    }


CASES = [
    case("read_file_no_effect", "read_file", '{"content": "ok"}'),
    case("write_file_side_effect_and_landed", "write_file",
         '{"bytes_written": 12, "lint": {"status": "error", "output": "SyntaxError"}}'),
    case("memory_side_effect_success", "memory", '{"success": true, "message": "stored"}'),
    case("mcp_unknown_side_effect", "mcp_unknown_tool", '{"result": "ok"}'),
    case("guardrail_refusal_string", "read_file",
         '{"error": "Skipped: repeated identical read", "guardrail_refusal": true}'),
    case("guardrail_refusal_dict", "search_files",
         {"error": "stop", "guardrail_refusal": True}),
    case("guardrail_refusal_int_not_true", "read_file",
         '{"guardrail_refusal": 1, "error": "x"}'),
    case("guardrail_refusal_non_json", "read_file", "guardrail_refusal true"),
    case("error_null_not_marker", "web_extract", '{"error": null, "pages": [{"error": null}]}'),
    case("error_empty_string_not_marker", "web_extract", '{"error": ""}'),
    case("error_value_is_marker", "web_search", '{"error": "boom"}'),
    case("failed_zero_count_not_marker", "search_files", '{"failed": 0, "results": []}'),
    case("failed_count_marker_dict_still_success", "search_files",
         '{"failed": 2, "results": []}'),
    case("error_prefix_plain_text", "web_extract", "Error: connection refused"),
    case("marker_after_500_ignored", "web_extract", "x" * 510 + '{"error": "boom"}'),
    case("rate_limited_retry_after", "web_search", '{"error": "slow down", "retry_after": 5}'),
    case("rate_limited_429_status_int", "web_search",
         '{"error": {"message": "too many"}, "status": 429}'),
    case("rate_limited_error_text_429", "web_search", '{"error": "HTTP 429 Too Many Requests"}'),
    case("status_429_string_not_limited", "web_search", '{"error": "bad", "status": "429"}'),
    case("shape_status_failed", "delegate_task", '{"status": "FAILED", "detail": "x"}'),
    case("shape_batch_all_errors", "delegate_task",
         {"results": [{"error": {"message": "boom"}}, {"error": "x"}]}),
    case("shape_batch_partial", "delegate_task", {"results": [{"error": "x"}, {"ok": 1}]}),
    case("terminal_exit_nonzero", "terminal", '{"exit_code": 1, "error": "cmd failed"}'),
    case("terminal_exit_zero_success", "terminal", '{"exit_code": 0, "output": "ok"}'),
    case("patch_success_false_not_landed", "patch", '{"success": false, "error": "bad patch"}'),
]


def main() -> None:
    assert 15 <= len(CASES) <= 25, len(CASES)
    assert len(set(c["name"] for c in CASES)) == len(CASES)
    assert set(FILE_MUTATING_TOOL_NAMES) == {"write_file", "patch"}
    assert len(NO_EFFECT_TOOL_NAMES) == 12
    assert GUARDRAIL_REFUSAL_KEY == "guardrail_refusal"
    assert set(c["expected"]["classify_tool_result"] for c in CASES) <= set(CATEGORY_VOCABULARY)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(CASES, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(CASES)} cases)")


if __name__ == "__main__":
    main()
