"""Python-side freshness guard for the native history-seed fixtures.

Re-runs the three pinned pure helpers (imported from
``agent.codex_runtime_history_seed``) plus the structural annotations in
``gen_codex_runtime_history_seed_fixtures`` over every recorded injected-fact
bundle and checks the outputs still match
``migration/fixtures/codex_runtime_history_seed.json``. The Rust replay is
``rust/hermes_core/tests/codex_runtime_history_seed_parity.rs``.

Freshness check only — builds no native crate and makes no LLM call. No real
user home, config, clock, network or filesystem state is read.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.codex_runtime_history_seed import (  # noqa: E402
    MAX_HISTORY_SEED_CHARS,
    _HEADER,
    _TOOL_RESULT_PREVIEW_CHARS,
)
from gen_codex_runtime_history_seed_fixtures import CASES, expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "codex_runtime_history_seed.json"
OMISSION = "[… earlier turns omitted …]\n\n"
RESULT_KEYS = {"seed", "trailing_user_dropped", "rendered_rows", "capped"}


def test_codex_runtime_history_seed_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert set(case["expected"]) == {"text_of", "render_row", "history_seed"}, name
        assert case["expected"] == expected(source["facts"]), name

        result = case["expected"]["history_seed"]
        assert set(result) == RESULT_KEYS, name
        assert result["capped"] == (OMISSION in result["seed"]), name
        assert (result["seed"] == "") == (result["rendered_rows"] == 0), name
        assert isinstance(result["trailing_user_dropped"], bool), name
        assert isinstance(result["rendered_rows"], int), name
        if result["seed"]:
            assert result["seed"].startswith(f"{_HEADER}\n\n"), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """No paths, prompts, clock or live objects leak into the fixture."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        facts = case["facts"]
        assert set(facts) == {"messages", "text_of_inputs", "render_row_inputs"}, case["name"]
        assert facts["messages"] is None or isinstance(facts["messages"], list), case["name"]
        assert isinstance(facts["text_of_inputs"], list), case["name"]
        assert isinstance(facts["render_row_inputs"], list), case["name"]
        # Every input is a JSON scalar/list/dict — no serialized live object.
        for value in facts["text_of_inputs"] + facts["render_row_inputs"]:
            assert value is None or isinstance(value, (bool, int, float, str, list, dict)), case["name"]


def test_pinned_constants() -> None:
    assert MAX_HISTORY_SEED_CHARS == 32_000
    assert _TOOL_RESULT_PREVIEW_CHARS == 400
    assert _HEADER == (
        "Prior conversation from this Hermes session (the thread you are continuing was started fresh; "
        "treat these turns as already having happened):"
    )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
