"""Dual-run parity tests for Wave 3.3 compression helpers."""

from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

pytestmark = pytest.mark.skipif(
    importlib.util.find_spec("hermes_rs") is None,
    reason="hermes_rs extension not built yet",
)

import hermes_rs
from agent import context_compressor as py

REFUSALS = [
    "",
    "Sorry, I cannot summarize that conversation.",
    "I'm sorry, but I can't produce a checkpoint.",
    "I cannot see earlier turns, but here is the summary:\n\n## Context\nDone",
    "I am unable to comply with the summary request.",
    "We won't summarize that.",
    "A perfectly normal summary body.",
    "I apologise, but I refuse to create a summary of this content.",
    "This turn records that the model said I cannot do it.",
]

TEXTS = [
    "",
    "plain",
    "  spaced  out  ",
    "x" * 500,
    "[System: background task]",
    "[CONTEXT prior]",
    "[Your active task list]",
    "Cronjob Response: hi",
    "A genuine user message",
]

BUDGET_VALUES = [
    "abc",
    None,
    {"b": 2, "a": 1},
    [1, "x", {"z": True, "y": None}],
    12,
    1.0,
    {"naïve": "café 🙂"},
    {"error": "oops", "detail": {"code": 42}},
]

PAYLOADS = [
    {},
    {"success": False},
    {"error": "boom"},
    {"error": ""},
    {"error": 0},
    {"error": ["a", "b"]},
    {"success": True, "job": {"error": "old"}},
]

MESSAGES = [
    [],
    [{"role": "user", "content": "hi"}],
    [{"role": "user"}, {"role": "assistant"}, {"role": "tool"}],
    [{"role": "assistant"}, {"role": "user"}, {"role": "assistant"}],
]


class EmptyError(Exception):
    pass


@pytest.mark.parametrize("content", REFUSALS)
def test_is_summary_refusal(content):
    assert hermes_rs.is_summary_refusal(content) == py._is_summary_refusal(content)


@pytest.mark.parametrize("text,fallback,limit", [
    ("  boom  ", "EmptyError", 220),
    ("", "EmptyError", 220),
    ("x" * 300, "E", 10),
    ("x" * 300, "E", 2),
])
def test_short_error_text(text, fallback, limit):
    exc = EmptyError(text)
    assert hermes_rs.short_error_text(text, fallback, limit) == py._short_error_text(exc, limit)


@pytest.mark.parametrize("name", ["research", "software-development", "a'b", ""])
def test_skill_marker(name):
    assert hermes_rs.skill_pruned_marker(name) == py._skill_pruned_marker(name)


@pytest.mark.parametrize("text", [
    "",
    "no markers here",
    py._skill_pruned_marker("research"),
    py._skill_pruned_marker("a") + " " + py._skill_pruned_marker("b"),
    py._skill_pruned_marker("a") + " " + py._skill_pruned_marker("a"),
])
def test_extract_pruned_skill_names(text):
    assert hermes_rs.extract_pruned_skill_names(text) == py._extract_pruned_skill_names(text)


@pytest.mark.parametrize("items,value,limit", [
    ([], "x", 5),
    (["a"], " a ", 5),
    (["a"], "a", 5),
    (["a", "b"], "c", 2),
    ([], "", 5),
])
def test_dedupe_append(items, value, limit):
    expected = list(items)
    py._dedupe_append(expected, value, limit=limit)
    assert hermes_rs.dedupe_append(items, value, limit) == expected


@pytest.mark.parametrize("items", [
    [],
    [" a ", "a", "", "b"],
    ["x", "y", "z", "w"],
])
@pytest.mark.parametrize("limit", [1, 2, 8])
def test_bullets(items, limit):
    assert hermes_rs.bullets(items, limit) == py._bullets(items, limit)


@pytest.mark.parametrize("value", BUDGET_VALUES)
def test_serialized_length_for_budget(value):
    encoded = json.dumps(value, ensure_ascii=False, sort_keys=True)
    assert hermes_rs.serialized_length_for_budget_json(encoded) == py._serialized_length_for_budget(value)


@pytest.mark.parametrize("value", BUDGET_VALUES + [
    [{"thinking": "abc"}, "de", {"text": "fgh", "summary": "ij"}],
    {"thinking": "abc", "signature": "not counted"},
])
def test_reasoning_details_text_chars(value):
    encoded = json.dumps(value, ensure_ascii=False, sort_keys=True)
    assert hermes_rs.reasoning_details_text_chars_json(encoded) == py._reasoning_details_text_chars(value)


@pytest.mark.parametrize("reason,label", [
    ("bad thing", "FAILED"),
    ("", "FAILED"),
    ("  lots   of   spaces  ", "FAILED"),
    ("x" * 200, "BLOCKED"),
])
def test_failure_suffix(reason, label):
    assert hermes_rs.failure_suffix(reason, label) == py._failure_suffix(reason, label)


@pytest.mark.parametrize("payload", PAYLOADS)
def test_payload_failure_suffix(payload):
    assert hermes_rs.payload_failure_suffix_json(json.dumps(payload)) == py._payload_failure_suffix(payload)


@pytest.mark.parametrize("content", [
    "",
    "not json",
    json.dumps({"success": True}),
    json.dumps({"error": "oops"}),
    json.dumps([1, 2, 3]),
])
def test_result_failure_suffix(content):
    assert hermes_rs.result_failure_suffix(content) == py._result_failure_suffix(content)


@pytest.mark.parametrize("content", TEXTS)
def test_synthetic_user_row(content):
    assert hermes_rs.synthetic_user_row(content) == py._synthetic_user_row(content)


@pytest.mark.parametrize("messages", MESSAGES)
@pytest.mark.parametrize("role", ["user", "assistant", "tool"])
def test_last_index_with_role(messages, role):
    encoded = json.dumps(messages)
    assert hermes_rs.last_index_with_role_json(encoded, role) == py._last_index_with_role(messages, role)


@pytest.mark.parametrize("messages", MESSAGES)
def test_last_assistant_index(messages):
    encoded = json.dumps(messages)
    assert hermes_rs.last_assistant_index_json(encoded) == py._last_assistant_index(messages)
