"""Record deterministic transcript-repair / tool-history-as-text fixtures from the pinned Python.

Every case calls the REAL pure helpers in ``agent/transcript_repair.py`` and
``agent/tool_history_as_text.py`` with literal injected facts — no filesystem,
clock, environment, network, credentials or user state. The Rust port in
``rust/hermes_persistence/src/transcript_repair.rs`` replays these byte-equal.

``sync_flushed_message_markers`` mutates live dicts in place; the generator
deep-copies them first so the fixture holds both the pre-call input and the
post-call result.
"""

from __future__ import annotations

import copy
import json
from pathlib import Path
from unittest.mock import patch

from agent.tool_history_as_text import _text_of, tool_history_for_request
from agent.transcript_repair import sync_flushed_message_markers

OUT = Path(__file__).resolve().parent / "fixtures" / "transcript_repair.json"


def marker_case(name: str, written: dict, row: dict) -> dict:
    before = copy.deepcopy(written)
    row_before = copy.deepcopy(row)
    sync_flushed_message_markers([written], [row])
    return {
        "name": name,
        "written": before,
        "row": row_before,
        "expected": copy.deepcopy(written),
    }


def batch_case(name: str, writtens: list, rows: list) -> dict:
    before = copy.deepcopy(writtens)
    row_before = copy.deepcopy(rows)
    sync_flushed_message_markers(writtens, rows)
    return {
        "name": name,
        "written": before,
        "row": row_before,
        "expected": copy.deepcopy(writtens),
    }


def text_case(name: str, content) -> dict:
    return {"name": name, "content": content, "expected": _text_of(content)}


def history_case(name: str, messages: list, tools, tool_choice=None) -> dict:
    before = copy.deepcopy(messages)
    result = tool_history_for_request(messages, tools, tool_choice)
    return {
        "name": name,
        "messages": before,
        "tools_truthy": bool(tools),
        "tool_choice": tool_choice,
        "expected": copy.deepcopy(result),
    }


def main() -> None:
    f: dict = {"marker_sync": [], "text_of": [], "tool_history": []}

    # ── sync_flushed_message_markers (agent/transcript_repair.py:45-69) ───────────────
    f["marker_sync"].append(marker_case(
        "stamp_only", {"role": "user", "content": "hi"}, {}))
    f["marker_sync"].append(marker_case(
        "row_id_int", {"role": "user"}, {"_row_id": 42}))
    # Python isinstance(True, int) is True: a bool row id is copied verbatim.
    f["marker_sync"].append(marker_case(
        "row_id_bool", {}, {"_row_id": True}))
    f["marker_sync"].append(marker_case(
        "row_id_str_ignored", {}, {"_row_id": "42"}))
    f["marker_sync"].append(marker_case(
        "identity_all", {"role": "assistant"},
        {"message_uid": "uid-1", "_absorbed_message_uids": ["a", "b"],
         "_tool_call_uids": {"call_1": "tcu-1"}, "_tool_call_uid": "tcu-2"}))
    f["marker_sync"].append(marker_case(
        "identity_bad", {"message_uid": "live-uid"},
        {"message_uid": "", "_absorbed_message_uids": [],
         "_tool_call_uids": {}, "_tool_call_uid": 123}))
    f["marker_sync"].append(marker_case(
        "timestamp_int", {}, {"timestamp": 1700000000}))
    f["marker_sync"].append(marker_case(
        "timestamp_float", {}, {"timestamp": 1700000000.5}))
    f["marker_sync"].append(marker_case(
        "snapshot", {}, {"_db_row_snapshot": "digest-abc"}))
    # A matched (ours) row hands over only presentation metadata the live dict lacks.
    f["marker_sync"].append(marker_case(
        "metadata_only",
        {"role": "assistant", "content": "payload", "display_kind": "live"},
        {"_canonical_row": {"_metadata_only": True, "display_kind": "from-row",
                            "display_metadata": {"x": 1}, "content": "SHOULD_NOT_COPY"}}))
    # A legacy no-digest row over a filled row adopts only its content.
    f["marker_sync"].append(marker_case(
        "content_only",
        {"role": "assistant", "content": "old", "reasoning": "keep"},
        {"_canonical_row": {"_content_only": True, "content": "new",
                            "reasoning": "SHOULD_NOT_COPY"}}))
    # Full sync: non-None canonical fields are set, the rest popped (never role/content).
    f["marker_sync"].append(marker_case(
        "canonical_full",
        {"role": "user", "content": "live", "reasoning": "will-pop",
         "finish_reason": "stop", "token_count": 7},
        {"_canonical_row": {"role": "user", "content": "durable", "reasoning": None,
                            "finish_reason": "length", "tool_name": "t"}}))
    # The zip loop covers multiple pairs.
    f["marker_sync"].append(batch_case(
        "batch_two",
        [{"role": "user"}, {"role": "assistant"}],
        [{"_row_id": 1, "timestamp": 1}, {"_row_id": 2}]))

    # ── _text_of (agent/tool_history_as_text.py:16-26) ────────────────────────────────
    f["text_of"].append(text_case("str", "hello"))
    f["text_of"].append(text_case("none", None))
    f["text_of"].append(text_case(
        "parts",
        ["a", {"type": "text", "text": "b"}, {"type": "image", "text": "c"},
         {"type": "text", "text": ""}, 123]))
    f["text_of"].append(text_case(
        "text_no_type", [{"text": "x"}, {"type": None, "text": "y"}, {}]))
    f["text_of"].append(text_case("scalar_bool", True))

    # ── tool_history_for_request (agent/tool_history_as_text.py:29-52) ────────────────
    with_calls = [{
        "role": "assistant", "content": None,
        "tool_calls": [{"function": {"name": "read_file", "arguments": "{\"p\":1}"}}],
    }, {
        "role": "tool", "tool_call_id": "call_1", "content": "file body",
    }]
    f["tool_history"].append(history_case(
        "tools_present_keeps_blocks", with_calls, [{"name": "read_file"}], None))
    f["tool_history"].append(history_case(
        "tool_choice_none_forces_rewrite", with_calls, [{"name": "read_file"}], "none"))
    f["tool_history"].append(history_case(
        "no_toolish_unchanged",
        [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "yo"}],
        None, None))
    f["tool_history"].append(history_case(
        "tool_result_to_assistant",
        [{"role": "tool", "tool_call_id": "", "content": [{"type": "text", "text": "done"}]}],
        None, None))
    f["tool_history"].append(history_case(
        "assistant_calls_to_text",
        [{"role": "assistant", "content": "thinking", "tool_calls": [
            {"function": {"name": "echo", "arguments": "hi"}},
            {"function": {}},
            {"not_function": True},
        ]}], [], None))
    f["tool_history"].append(history_case(
        "mixed_conversation",
        [{"role": "system", "content": "sys"},
         {"role": "user", "content": "q"},
         {"role": "assistant", "content": None, "tool_calls": [
             {"function": {"name": "terminal", "arguments": "ls"}}]},
         {"role": "tool", "tool_call_id": "call_9", "content": "a\nb"},
         {"role": "assistant", "content": "final"}],
        None, "none"))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    total = sum(len(v) for v in f.values())
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
