"""Record deterministic history-seeding outputs from the pinned Python source.

F4 ports ALL THREE real, side-effect-free helpers in
``agent/codex_runtime_history_seed.py`` — they are imported and *executed* here,
never reimplemented:

* ``_text_of`` (:26-32) — flatten string / list / mapping content to text.
* ``_render_row`` (:35-50) — render one OpenAI row into seed line(s).
* ``render_history_seed`` (:53-65) — the trailing-user drop, blank-line join,
  tool preview and 32k code-point tail cap.

Every input is a literal injected fact — no real user home, config, clock,
filesystem, network, credentials or LLM. The three extra verdict fields are
structural annotations of the real output computed with the same source
expressions (`:57`, `:59`, `:64`), not independent decisions. The Rust replay
is ``rust/hermes_core/tests/codex_runtime_history_seed_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_codex_runtime_history_seed_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.codex_runtime_history_seed import (  # noqa: E402
    MAX_HISTORY_SEED_CHARS,
    _TOOL_RESULT_PREVIEW_CHARS,
    _render_row,
    _text_of,
    render_history_seed,
)

OUT = _REPO / "migration" / "fixtures" / "codex_runtime_history_seed.json"
OMISSION = "[… earlier turns omitted …]\n\n"
ASSISTANT_PREFIX = "[ASSISTANT]\n"

# Fail loudly if the pinned constants drift away from the fixture design.
assert MAX_HISTORY_SEED_CHARS == 32_000
assert _TOOL_RESULT_PREVIEW_CHARS == 400


def _row(role: str, content: object = None, **extra: object) -> dict:
    row = {"role": role, "content": content}
    row.update(extra)
    return row


def _user(text: str) -> dict:
    return _row("user", text)


def _assistant(text: str, tool_calls: list | None = None) -> dict:
    row = _row("assistant", text)
    if tool_calls is not None:
        row["tool_calls"] = tool_calls
    return row


def _tool(text: str) -> dict:
    return _row("tool", text)


def case(
    name: str,
    messages: list | None = None,
    *,
    text_of_inputs: list | None = None,
    render_row_inputs: list | None = None,
) -> dict:
    return {
        "name": name,
        "facts": {
            "messages": messages,
            "text_of_inputs": text_of_inputs or [],
            "render_row_inputs": render_row_inputs or [],
        },
    }


def _annotations(messages: list | None, seed_text: str) -> dict:
    """Structural annotations using the exact source expressions (:57/:59/:64)."""
    rows = list(messages or [])
    trailing_user_dropped = bool(rows) and rows[-1].get("role") == "user"
    if trailing_user_dropped:  # :57-58 — the filter at :59 runs after the drop
        rows = rows[:-1]
    return {
        "trailing_user_dropped": trailing_user_dropped,
        "rendered_rows": len(
            [r for r in (_render_row(m) for m in rows if isinstance(m, dict)) if r]
        ),
        "capped": OMISSION in seed_text,
    }


def expected(facts: dict) -> dict:
    seed_text = render_history_seed(facts["messages"])
    return {
        "text_of": [_text_of(value) for value in facts["text_of_inputs"]],
        "render_row": [_render_row(row) for row in facts["render_row_inputs"]],
        "history_seed": {"seed": seed_text, **_annotations(facts["messages"], seed_text)},
    }


_MIXED_CONTENT = ["line1", {"text": "line2"}, 42, {"type": "image"}, {"text": ""}]
_NAMED_CALLS = [{"function": {"name": "read_file"}}, {"function": {"name": "terminal"}}]
_NAMALESS_CALLS = [{}, {"function": {}}, {"function": {"name": ""}}, {"function": {"name": "patch"}}]

# 24 deterministic cases: helper edges, row kinds and both sides of each cap.
CASES = [
    case(
        "none_messages",
        None,
        text_of_inputs=[None, "", 0, 3.5, True, {}, [], _MIXED_CONTENT],
        render_row_inputs=[_user("hi"), {"role": "system", "content": "ignore"}, {"content": "no role"}, {"role": 7, "content": "x"}],
    ),
    case("empty_messages", [], render_row_inputs=[_tool("")]),
    case("trailing_user_only", [_user("current question")], text_of_inputs=["  padded  \n"]),
    case("one_assistant", [_assistant("prior answer")], render_row_inputs=[_assistant("prior answer")]),
    case("user_then_assistant", [_user("q"), _assistant("a")], render_row_inputs=[_user("q"), _assistant("a")]),
    case("assistant_then_trailing_user", [_assistant("a"), _user("current")]),
    case(
        "system_rows_skipped",
        [{"role": "system", "content": "prompt"}, _assistant("a")],
        render_row_inputs=[{"role": "system", "content": "prompt"}],
    ),
    case("blank_user_skipped", [_user("   \n\t "), _assistant("ok")]),
    case(
        "assistant_calls_only",
        [_assistant("", _NAMED_CALLS)],
        render_row_inputs=[_assistant("", _NAMED_CALLS)],
    ),
    case(
        "assistant_calls_missing_names",
        [_assistant("", _NAMALESS_CALLS)],
        render_row_inputs=[_assistant("", _NAMALESS_CALLS)],
    ),
    case("assistant_calls_nameless", [_assistant("", [{}])], render_row_inputs=[_assistant("", [{}])]),
    case("assistant_text_and_calls", [_assistant("working", [{"function": {"name": "x"}}])]),
    case("assistant_non_dict_calls_skipped", [_assistant("", ["not a dict", 42, {"function": {"name": "ok"}}])]),
    case("assistant_calls_empty_or_null", [_assistant("first", []), _assistant("second")]),
    case("tool_short", [_tool(" result ")], render_row_inputs=[_tool(" result ")]),
    case("tool_exact_preview", [_tool("x" * _TOOL_RESULT_PREVIEW_CHARS)], text_of_inputs=["x" * _TOOL_RESULT_PREVIEW_CHARS]),
    case("tool_over_preview", [_tool("y" * (_TOOL_RESULT_PREVIEW_CHARS + 1))]),
    case("tool_unicode_over_preview", [_tool("é" * (_TOOL_RESULT_PREVIEW_CHARS + 1))], text_of_inputs=["é" * (_TOOL_RESULT_PREVIEW_CHARS + 1)]),
    case(
        "content_list_mixed",
        [{"role": "user", "content": _MIXED_CONTENT}, _assistant("done")],
        text_of_inputs=[_MIXED_CONTENT],
        render_row_inputs=[{"role": "user", "content": _MIXED_CONTENT}],
    ),
    case("whitespace_strip", [_assistant("  first\nsecond  \t\n")], text_of_inputs=["  first\nsecond  \t\n"]),
    case("cap_just_under", [_assistant("x" * (MAX_HISTORY_SEED_CHARS - len(ASSISTANT_PREFIX)))]),
    case("cap_just_over", [_assistant("x" * (MAX_HISTORY_SEED_CHARS - len(ASSISTANT_PREFIX) + 1))]),
    case("cap_unicode", [_assistant("é" * (MAX_HISTORY_SEED_CHARS - len(ASSISTANT_PREFIX) + 1))]),
    case("cap_multi_row_tail", [_assistant("a" * 12_000), _assistant("b" * 12_000), _assistant("c" * 12_000)]),
]


def main() -> None:
    cases = [
        {"name": c["name"], "facts": c["facts"], "expected": expected(c["facts"])}
        for c in CASES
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
