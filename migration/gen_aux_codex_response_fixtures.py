"""Record deterministic F3 auxiliary Codex-response PURE decisions from pinned Python.

Every case drives the REAL helper in ``agent/auxiliary_codex_response.py`` with
all of its dependencies injected. There is exactly one top-level helper in that
module (verified by grep): ``_parse_codex_final_response``. Its inner normalizer,
``agent/codex_responses_adapter.py::_normalize_codex_response`` (called with
``recover_leaked_tool_call=False``), is a DIFFERENT function in a DIFFERENT
module; the Rust port injects that function's result as facts, the same way the
other F3 modules inject their impure dependencies. The provider-registry read in
``_untrusted_completed_issuers()`` is injected as a fixed set, so nothing here
reads config, env, clock, filesystem, network or credentials.

Pinned Python helpers actually used (no invented API):

* ``agent/auxiliary_codex_response.py::_parse_codex_final_response`` — the
  output pre-synthesis (dict items, empty-output synthetic message), the
  ``finish_reason != "tool_calls" and (fr == "incomplete" or status ==
  "incomplete") -> "length"`` remap, the ``[content] if content else []``
  text parts, and the ``usage`` token extraction.
* ``agent/codex_responses_adapter.py::_normalize_codex_response`` — invoked
  by the real helper to supply the injected normalized facts. Its own result is
  recorded as facts, not re-implemented in Rust.
* ``agent/codex_responses_adapter.py::_lower_or_none`` — exercised through the
  response-status remap.

Run with the pinned test python:
    <test python> migration/gen_aux_codex_response_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_codex_response as acr
import agent.codex_responses_adapter as cra

OUT = _REPO / "migration" / "fixtures" / "aux_codex_response.json"

# Injected registry fact: the base set of issuers that do not trust a bare
# ``completed`` status. No provider plugin is consulted.
UNTRUSTED_ISSUERS = frozenset({"codex_backend", "xai_responses"})


def _jsonable(value: object) -> object:
    """Serialize SimpleNamespace (SDK-style items, chat tool calls, usage) to JSON."""
    if isinstance(value, SimpleNamespace):
        return {key: _jsonable(item) for key, item in vars(value).items()}
    if isinstance(value, dict):
        return {str(key): _jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    return value


def _message(
    text: str | None = None,
    *,
    phase: str | None = None,
    status: str = "completed",
    parts: list[dict] | None = None,
) -> dict:
    if parts is None:
        parts = [{"type": "output_text", "text": text}] if text is not None else []
    item: dict = {"type": "message", "role": "assistant", "status": status, "content": parts}
    if phase is not None:
        item["phase"] = phase
    return item


def _function_call(*, status: str | None = None, name: str = "do_thing") -> dict:
    item: dict = {
        "type": "function_call",
        "name": name,
        "arguments": '{"x": 1}',
        "call_id": "call-1",
        "id": "fc-1",
    }
    if status is not None:
        item["status"] = status
    return item


def _custom_tool_call() -> dict:
    return {
        "type": "custom_tool_call",
        "name": "custom_thing",
        "input": "custom input",
        "call_id": "call-2",
        "id": "ctc-1",
    }


def _reasoning(text: str | None = None, *, summary: str | None = None) -> dict:
    item: dict = {"type": "reasoning"}
    if summary is not None:
        item["summary"] = [{"type": "summary_text", "text": summary}]
    if text is not None:
        item["text"] = text
    return item


def _final(
    *,
    output: object = None,
    output_text: str | None = None,
    status: str | None = "completed",
    incomplete_reason: str | None = None,
    error: object = None,
    usage: object = None,
) -> SimpleNamespace:
    details = SimpleNamespace(reason=incomplete_reason) if incomplete_reason is not None else None
    return SimpleNamespace(
        output=output,
        output_text=output_text,
        status=status,
        incomplete_details=details,
        error=error,
        usage=usage,
    )


def _case(
    name: str,
    final: SimpleNamespace,
    *,
    issuer_kind: str | None = None,
    issuer_model: str | None = None,
    usage_is_dict: bool = False,
) -> dict:
    """Drive the real helper and record its injected facts plus its outcome."""
    captured: dict = {}
    real_normalize = cra._normalize_codex_response

    def capture(*args: object, **kwargs: object) -> tuple:
        result = real_normalize(*args, **kwargs)
        captured["normalized_final"] = args[0]
        captured["message"], captured["finish_reason"] = result
        return result

    with (
        patch.object(cra, "_normalize_codex_response", capture),
        patch.object(cra, "_untrusted_completed_issuers", lambda: UNTRUSTED_ISSUERS),
    ):
        text_parts, tool_calls, usage, finish_reason = acr._parse_codex_final_response(
            final, issuer_kind=issuer_kind, issuer_model=issuer_model
        )

    normalized_final = captured["normalized_final"]
    details = getattr(final, "incomplete_details", None)
    reason = getattr(details, "reason", None) if details is not None else None
    facts = {
        "output": _jsonable(getattr(final, "output", None)),
        "output_text": getattr(final, "output_text", None),
        "status": getattr(final, "status", None),
        "incomplete_reason": reason,
        "error_present": getattr(final, "error", None) is not None,
        "issuer_kind": issuer_kind,
        "issuer_model": issuer_model,
        "normalized": {
            "content": captured["message"].content,
            "tool_calls": _jsonable(captured["message"].tool_calls),
            "finish_reason": captured["finish_reason"],
        },
        "usage": _jsonable(getattr(final, "usage", None)),
        "usage_is_dict": usage_is_dict,
    }
    expected = {
        "prepared_output": _jsonable(normalized_final.output),
        "text_parts": _jsonable(text_parts),
        "tool_calls": _jsonable(tool_calls),
        "usage": _jsonable(usage),
        "finish_reason": finish_reason,
    }
    return {"name": name, "facts": facts, "expected": expected}


def collect() -> list[dict]:
    cases: list[dict] = []

    # 1-2. Plain completed answers (SDK-style items and dict items).
    cases.append(_case("completed_output_text", _final(output=[], output_text="Final answer")))
    cases.append(_case("completed_message", _final(output=[_message("hello")])))
    cases.append(
        _case(
            "completed_dict_items",
            _final(output=[_message("dict item"), _message("second")]),
        )
    )

    # 3-4. Incomplete status (response-level and item-level) -> "length".
    cases.append(
        _case("status_incomplete_remaps_to_length", _final(output=[_message("partial")], status="incomplete"))
    )
    cases.append(
        _case(
            "item_queued_remaps_to_length",
            _final(output=[_message("partial", status="queued")], status=None),
        )
    )

    # 5-7. Completed tool calls stay "tool_calls" even under an incomplete status.
    cases.append(
        _case(
            "function_call_stays_tool_calls",
            _final(output=[_function_call()], status="incomplete"),
        )
    )
    cases.append(_case("custom_tool_call_stays_tool_calls", _final(output=[_custom_tool_call()])))
    cases.append(
        _case(
            "content_filter_with_tool_call_keeps_tool_calls",
            _final(
                output=[_function_call()],
                status="incomplete",
                incomplete_reason="content_filter",
            ),
        )
    )

    # 8. Provider safety block with no output -> "content_filter" survives.
    cases.append(
        _case(
            "content_filter_empty_output",
            _final(output=[], status="incomplete", incomplete_reason="content_filter"),
        )
    )

    # 9-11. Phase/completion gates.
    cases.append(
        _case("commentary_only_incomplete", _final(output=[_message("thinking", phase="commentary")]))
    )
    cases.append(
        _case("final_answer_phase_stops", _final(output=[_message("done", phase="final_answer")]))
    )
    cases.append(
        _case(
            "analysis_then_final_answer",
            _final(
                output=[
                    _message("thinking", phase="analysis"),
                    _message("answer", phase="final_answer"),
                ]
            ),
        )
    )
    cases.append(
        _case("multiple_messages_joined", _final(output=[_message("first"), _message("second")]))
    )

    # 12-14. Reasoning-only trust rules and xAI <response> salvage.
    cases.append(
        _case("reasoning_only_generic_trusted", _final(output=[_reasoning(summary="thought")]))
    )
    cases.append(
        _case(
            "reasoning_only_codex_backend_untrusted",
            _final(output=[_reasoning(summary="thought")]),
            issuer_kind="codex_backend",
            issuer_model="gpt-5.4",
        )
    )
    cases.append(
        _case(
            "reasoning_only_xai_untrusted",
            _final(output=[_reasoning(summary="thought")]),
            issuer_kind="xai_responses",
        )
    )
    cases.append(
        _case(
            "xai_response_delimiter_salvage",
            _final(output=[_reasoning(text="thinking <response>salvaged answer</response>")]),
            issuer_kind="xai_responses",
        )
    )

    # 15-16. Output pre-synthesis: None output and stripped output_text.
    cases.append(
        _case("empty_output_synthesizes_message", _final(output=None, output_text="  padded  "))
    )
    cases.append(_case("empty_content_no_text_parts", _final(output=[_message("")])))

    # 17-20. Usage extraction (both Python shapes, empty/falsy values).
    cases.append(
        _case(
            "usage_dict_full",
            _final(
                output=[_message("ok")],
                usage={"input_tokens": 7, "output_tokens": 3, "total_tokens": 10},
            ),
            usage_is_dict=True,
        )
    )
    cases.append(
        _case(
            "usage_namespace_full",
            _final(
                output=[_message("ok")],
                usage=SimpleNamespace(input_tokens=5, output_tokens=2, total_tokens=7),
            ),
        )
    )
    cases.append(
        _case(
            "usage_empty_dict_is_none",
            _final(output=[_message("ok")], usage={}),
            usage_is_dict=True,
        )
    )
    cases.append(
        _case(
            "usage_namespace_falsy_values",
            _final(
                output=[_message("ok")],
                usage=SimpleNamespace(input_tokens=0, output_tokens=None, total_tokens=4),
            ),
        )
    )

    # 21-22. Aux-specific: no continuation, so leaked tool-call text stays content.
    cases.append(
        _case(
            "leaked_tool_call_text_stays_content",
            _final(output=[_message('to=functions.do_thing {"x": 1}')]),
        )
    )
    cases.append(
        _case(
            "in_progress_function_call_not_tool_call",
            _final(output=[_function_call(status="in_progress")], status=None),
        )
    )

    return cases


def main() -> None:
    cases = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
