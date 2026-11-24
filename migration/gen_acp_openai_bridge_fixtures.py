"""Record deterministic ACP↔OpenAI bridge results from the pinned Python.

F4 pure port of ``agent/acp_openai_bridge.py``: all seven real helpers are imported and *executed*
on injected facts — no network, env, fs, clock, LLM, config or real secret is touched. The helper
objects (``SimpleNamespace`` chunks, Pydantic tool calls) are flattened to plain JSON so the Rust
replay can compare byte-stable values.

Real source functions used (with citations):

* ``completion_to_stream_chunks`` (:49-77)
* ``build_openai_tool_call`` (:80-85)
* ``_named_function`` (:88-92)
* ``tool_specs_from_openai_tools`` (:95-107)
* ``render_tool_bridge_sections`` (:110-120)
* ``_parse_tool_call`` (:123-139)
* ``extract_tool_calls_from_text`` (:142-176)

The Rust replay is ``rust/hermes_core/tests/acp_openai_bridge_parity.rs``; the freshness guard is
``migration/test_acp_openai_bridge_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_acp_openai_bridge_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.acp_openai_bridge import (  # noqa: E402
    _named_function,
    _parse_tool_call,
    build_openai_tool_call,
    completion_to_stream_chunks,
    extract_tool_calls_from_text,
    render_tool_bridge_sections,
    tool_specs_from_openai_tools,
)

OUT = _REPO / "migration" / "fixtures" / "acp_openai_bridge.json"

_MISSING = object()


# ---- plain JSON projection of the real helper results ------------------------


def _plain(value: Any) -> Any:
    """Flatten SimpleNamespace / Pydantic results to plain JSON-compatible values."""
    if isinstance(value, SimpleNamespace):
        return {key: _plain(item) for key, item in vars(value).items()}
    if hasattr(value, "model_dump") and callable(value.model_dump):
        return _plain(value.model_dump())
    if isinstance(value, dict):
        return {key: _plain(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(item) for item in value]
    return value


def _namespace(value: Any) -> Any:
    """Turn the injected completion fact into the attribute-shaped object the real helper reads."""
    if isinstance(value, dict):
        return SimpleNamespace(**{key: _namespace(item) for key, item in value.items()})
    if isinstance(value, list):
        return [_namespace(item) for item in value]
    return value


# ---- expected results, all computed by the REAL helpers ----------------------


def _stream_result(completion_fact: dict) -> dict:
    completion = _namespace(copy.deepcopy(completion_fact))
    chunks = completion_to_stream_chunks(completion)
    return {
        "chunks": [_plain(chunk) for chunk in chunks],
        # `vars(chunks)` is exactly what the copy loop at :74-76 populates.
        "extras": [[key, _plain(value)] for key, value in vars(chunks).items()],
    }


def _named_result(container: Any) -> dict | None:
    named = _named_function(container)
    if named is None:
        return None
    function, name = named
    return {"function": _plain(function), "name": name}


def _extract_result(text: Any) -> dict:
    calls, cleaned = extract_tool_calls_from_text(text)
    return {"calls": [_plain(call) for call in calls], "cleaned_text": cleaned}


def _expected(facts: dict) -> dict:
    return {
        "completion_to_stream_chunks": _stream_result(facts["completion"]),
        "build_openai_tool_call": _plain(build_openai_tool_call(**facts["build_call"])),
        "named_function": _named_result(facts["named_container"]),
        "tool_specs": _plain(
            tool_specs_from_openai_tools(facts["tools"], allowlist=facts["allowlist"])
        ),
        "render_sections": _plain(
            render_tool_bridge_sections(
                facts["tools"], facts["tool_choice"], allowlist=facts["allowlist"]
            )
        ),
        "parse_tool_call": _plain(_parse_tool_call(facts["raw_json"], facts["ordinal"])),
        "extract_tool_calls": _extract_result(facts["text"]),
    }


# ---- deterministic injected fact rows ---------------------------------------

BASE_COMPLETION: dict = {
    "choices": [
        {
            "index": 0,
            "message": {"content": "hello", "tool_calls": []},
            "finish_reason": "stop",
        }
    ],
    "model": "acp",
    "usage": None,
}


def completion(*, content: Any = "hello", tool_calls: Any = None, finish_reason: Any = "stop",
               usage: Any = None, message_extras: dict | None = None, **extras: Any) -> dict:
    message: dict = {"content": content, "tool_calls": tool_calls or []}
    if message_extras:
        message.update(message_extras)
    result: dict = {
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
        "model": "acp",
        "usage": usage,
    }
    result.update(extras)
    return result


def facts(
    name: str,
    *,
    completion_fact: dict | None = None,
    build_call: dict | None = None,
    named_container: Any = _MISSING,
    tools: Any = None,
    allowlist: Any = None,
    tool_choice: Any = None,
    raw_json: str = "",
    ordinal: int = 1,
    text: Any = None,
) -> dict:
    source = completion_fact if completion_fact is not None else BASE_COMPLETION
    source = copy.deepcopy(source)
    return {
        "name": name,
        "facts": {
            "completion": source,
            "completion_attr_keys": list(vars(_namespace(copy.deepcopy(source))).keys()),
            "build_call": copy.deepcopy(build_call) if build_call else {
                "call_id": "c1", "name": "memory", "arguments": "{}"
            },
            "named_container": (
                {"function": {"name": "memory", "description": "d", "parameters": {}}}
                if named_container is _MISSING
                else copy.deepcopy(named_container)
            ),
            "tools": copy.deepcopy(tools) if tools is not None else [],
            "allowlist": allowlist,
            "tool_choice": tool_choice,
            "raw_json": raw_json,
            "ordinal": ordinal,
            "text": text,
        },
    }


_TOOLS = [
    {"type": "function", "function": {"name": "memory", "description": "d1", "parameters": {"a": 1}}},
    {"type": "function", "function": {"name": "read_file", "description": "d2", "parameters": {}}},
]

_TC_BLOCK = (
    '<tool_call>{"id": "c1", "type": "function", "function": '
    '{"name": "memory", "arguments": "{\\"action\\": \\"add\\"}"}}</tool_call>'
)


CASES = [
    # 1-5. completion_to_stream_chunks (:49-77).
    facts("stream_text_only", completion_fact=completion(content="hello", finish_reason="stop")),
    facts("stream_empty_content_becomes_none", completion_fact=completion(content="")),
    facts(
        "stream_tool_calls_defaults",
        completion_fact=completion(
            content="",
            tool_calls=[{"id": "c1", "function": {"name": "memory", "arguments": "{}"}}],
            finish_reason="tool_calls",
            usage={"total_tokens": 3},
        ),
    ),
    facts(
        "stream_multiple_tool_calls_missing_id",
        completion_fact=completion(
            content=None,
            tool_calls=[
                {"function": {"name": "a", "arguments": "{}"}},
                {"id": "", "type": "function", "function": {"name": "b", "arguments": "{\"k\": 1}"}},
            ],
            finish_reason="tool_calls",
        ),
    ),
    facts(
        "stream_reasoning_and_extras",
        completion_fact=completion(
            content="hi",
            finish_reason="stop",
            message_extras={"reasoning_content": "rc", "reasoning": "r"},
            hermes_projected_messages=[{"role": "tool", "content": "x"}],
            trace_id="t",
        ),
    ),
    # 6. build_openai_tool_call (:80-85).
    facts(
        "build_call_basic",
        build_call={"call_id": "c7", "name": "todo", "arguments": "{\"op\": \"list\"}"},
    ),
    # 7-9. _named_function (:88-92).
    facts("named_ok_strips", named_container={"function": {"name": "  memory  ", "description": "d"}}),
    facts("named_blank_name", named_container={"function": {"name": "   "}}),
    facts("named_non_dict_container", named_container="junk"),
    # 10-13. tool_specs_from_openai_tools (:95-107).
    facts(
        "specs_flatten_skip_malformed",
        tools=[*_TOOLS, "junk", None, {"function": None}, {"function": {"name": "  "}}],
    ),
    facts("specs_allowlist_forward_one", tools=_TOOLS, allowlist=["memory"]),
    facts("specs_empty_allowlist", tools=_TOOLS, allowlist=[]),
    facts("specs_missing_description_parameters", tools=[{"function": {"name": "todo"}}]),
    # 14-16. render_tool_bridge_sections (:110-120).
    facts("render_contract_and_hint", tools=_TOOLS, tool_choice={"type": "function"}),
    facts("render_empty_no_tools_no_choice", tools=[], tool_choice=None),
    facts("render_hint_only", tools=[{"function": {}}], tool_choice="auto"),
    # 17-19. _parse_tool_call (:123-139).
    facts(
        "parse_valid_with_id",
        raw_json='{"id": "c9", "type": "function", "function": {"name": "memory", "arguments": "{}"}}',
        ordinal=1,
    ),
    facts(
        "parse_missing_id_non_string_args",
        raw_json='{"type": "function", "function": {"name": "todo", "arguments": {"op": "list"}}}',
        ordinal=3,
    ),
    facts("parse_invalid_json", raw_json="{not json}", ordinal=2),
    # 20-25. extract_tool_calls_from_text (:142-176).
    facts("extract_block_strip", text=f"Sure.\n{_TC_BLOCK}\nDone."),
    facts(
        "extract_multiple_blocks",
        text="".join(
            f'<tool_call>{{"id": "c{i}", "type": "function", '
            f'"function": {{"name": "todo", "arguments": "{{}}"}}}}</tool_call>'
            for i in range(3)
        ),
    ),
    facts(
        "extract_bare_json_fallback",
        text='before {"id": "c9", "type": "function", "function": {"name": "memory", "arguments": "{}"}} after',
    ),
    facts(
        "extract_block_beats_bare",
        text=(
            f'{_TC_BLOCK} and '
            '{"id": "c9", "type": "function", "function": {"name": "memory", "arguments": "{}"}}'
        ),
    ),
    facts("extract_empty_non_string", text=None),
    facts("extract_malformed_block", text="<tool_call>{not json}</tool_call>plain"),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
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
