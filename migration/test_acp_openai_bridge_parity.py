"""Python-side freshness guard for the native ACP↔OpenAI bridge fixtures.

Re-runs all seven real helpers from ``agent/acp_openai_bridge.py`` over each recorded injected fact
row and checks ``migration/fixtures/acp_openai_bridge.json`` still matches. The Rust replay is
``rust/hermes_core/tests/acp_openai_bridge_parity.rs``.

Freshness only — no crate build, network, clock, filesystem, user home, config or LLM call: every
case is a closed injected-fact dict and the helper results are flattened to plain JSON values.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.acp_openai_bridge import (  # noqa: E402
    _named_function,
    build_openai_tool_call,
    completion_to_stream_chunks,
    extract_tool_calls_from_text,
    render_tool_bridge_sections,
    tool_specs_from_openai_tools,
)
from gen_acp_openai_bridge_fixtures import (  # noqa: E402
    CASES,
    _TOOLS,
    _expected,
)

FIXTURE = _HERE / "fixtures" / "acp_openai_bridge.json"

# Keep in sync with every fact the generator records (and with Rust `AcpBridgeFacts::from_value`).
FACT_KEYS = {
    "completion",
    "completion_attr_keys",
    "build_call",
    "named_container",
    "tools",
    "allowlist",
    "tool_choice",
    "raw_json",
    "ordinal",
    "text",
}

EXPECTED_KEYS = {
    "completion_to_stream_chunks",
    "build_openai_tool_call",
    "named_function",
    "tool_specs",
    "render_sections",
    "parse_tool_call",
    "extract_tool_calls",
}


def test_acp_openai_bridge_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        facts = case["facts"]
        assert isinstance(name, str), name
        assert set(facts) == FACT_KEYS, name
        assert isinstance(facts["completion"], dict), name
        assert isinstance(facts["completion_attr_keys"], list), name
        assert all(isinstance(key, str) for key in facts["completion_attr_keys"]), name
        assert set(facts["build_call"]) == {"call_id", "name", "arguments"}, name
        assert all(isinstance(value, str) for value in facts["build_call"].values()), name
        assert isinstance(facts["tools"], list), name
        assert facts["allowlist"] is None or isinstance(facts["allowlist"], list), name
        assert isinstance(facts["raw_json"], str), name
        assert isinstance(facts["ordinal"], int), name
        assert facts["text"] is None or isinstance(facts["text"], str), name

        assert set(case["expected"]) == EXPECTED_KEYS, name
        chunks = case["expected"]["completion_to_stream_chunks"]
        assert set(chunks) == {"chunks", "extras"}, name
        assert len(chunks["chunks"]) == 2, name
        assert isinstance(chunks["extras"], list), name
        assert set(case["expected"]["build_openai_tool_call"]) == {
            "id", "call_id", "response_item_id", "type", "function"
        }, name
        assert isinstance(case["expected"]["render_sections"], list), name
        assert isinstance(case["expected"]["tool_specs"], list), name
        extract = case["expected"]["extract_tool_calls"]
        assert set(extract) == {"calls", "cleaned_text"}, name
        assert isinstance(extract["cleaned_text"], str), name


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented API)."""
    assert _named_function({"function": {"name": "  memory  "}}) == (
        {"name": "  memory  "}, "memory"
    )
    assert _named_function({"function": {"name": "   "}}) is None
    assert _named_function("junk") is None
    assert tool_specs_from_openai_tools(_TOOLS, allowlist=[]) == []
    assert [spec["name"] for spec in tool_specs_from_openai_tools(_TOOLS)] == [
        "memory", "read_file"
    ]
    assert render_tool_bridge_sections([]) == []
    assert render_tool_bridge_sections([], {"type": "function"}) == [
        'Tool choice hint: {"type": "function"}'
    ]
    call = build_openai_tool_call(call_id="c1", name="memory", arguments="{}")
    assert call.id == call.call_id == "c1"
    assert call.type == "function" and call.response_item_id is None
    assert extract_tool_calls_from_text(None) == ([], "")
    assert extract_tool_calls_from_text("") == ([], "")

    message = SimpleNamespace(content="hello", tool_calls=None)
    completion = SimpleNamespace(
        choices=[SimpleNamespace(message=message, finish_reason="stop")],
        model="acp",
        usage=None,
    )
    chunks = completion_to_stream_chunks(completion)
    assert len(chunks) == 2
    assert chunks[0].choices[0].delta.tool_calls is None
    assert chunks[0].usage is None
    assert chunks[1].choices == []
