"""Python-side freshness guard for the native API-request fixtures.

Re-runs the pinned helper/inlined decision slices over each recorded literal case and checks the
request-assembly verdict still matches ``migration/fixtures/api_request.json``. The Rust replay is
``rust/hermes_core/tests/api_request_parity.rs``.

The pivotal copy-on-write helper ``_set_extra_header`` and the ``ApiRequestBuild.action`` literal
are imported from the REAL pinned source and exercised on injected facts; the side-effecting
``build_request_payload`` / ``_apply_user_turn_request_headers`` / ``build_api_request`` bodies are
mirrored as pure decision slices in the generator with source citations. A change to either fails
this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config, network,
clock, env or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.turn_api_request import ApiRequestBuild  # noqa: E402
from agent.turn_api_request import _set_extra_header as real_set_extra_header  # noqa: E402
from gen_api_request_fixtures import (  # noqa: E402
    CASES,
    _expected,
    _real_set_extra_header,
)

FIXTURE = _HERE / "fixtures" / "api_request.json"

FACT_KEYS = {
    "provider",
    "api_mode",
    "base_url",
    "model",
    "base_extra_headers",
    "tools_for_api_is_agent_tools",
    "empty_content_retries",
    "is_openrouter_url",
    "drops_replay_item_ids",
    "is_codex_backend",
    "is_user_initiated_turn",
    "request_headers",
    "middleware_succeeded",
    "moa_prepared_request_present",
    "moa_client_consumes_prepared_request",
}

EXPECTED_KEYS = {
    "action",
    "extra_headers",
    "pass_tools_override",
    "codex_preflight",
    "drop_replay_item_ids",
    "sanitize_harmony_tokens",
    "openrouter_cache_bypass",
    "consumed_user_turn_flag",
    "middleware_fallback",
    "attach_moa_prepared_request",
}

BOOL_FACT_KEYS = {
    "tools_for_api_is_agent_tools",
    "is_openrouter_url",
    "drops_replay_item_ids",
    "is_codex_backend",
    "is_user_initiated_turn",
    "middleware_succeeded",
    "moa_prepared_request_present",
    "moa_client_consumes_prepared_request",
}
INT_FACT_KEYS = {"empty_content_retries"}
STR_FACT_KEYS = {"provider", "api_mode", "base_url", "model"}
PAIR_FACT_KEYS = {"base_extra_headers", "request_headers"}
BOOL_EXPECTED_KEYS = EXPECTED_KEYS - {"action", "extra_headers"}


def test_api_request_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name
        # Re-run the REAL named helper over the recorded header chain (:155-157 then :43-57).
        facts = case["facts"]
        extra = [list(pair) for pair in facts["base_extra_headers"]]
        if facts["empty_content_retries"] > 0 and facts["is_openrouter_url"]:
            extra = _real_set_extra_header(extra, "X-OpenRouter-Cache", "false")
        if facts["is_user_initiated_turn"]:
            for key, value in facts["request_headers"]:
                extra = _real_set_extra_header(extra, key, value)
        assert case["expected"]["extra_headers"] == extra, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in BOOL_FACT_KEYS:
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        for key in INT_FACT_KEYS:
            assert isinstance(case["facts"][key], int), (case["name"], key)
        for key in STR_FACT_KEYS:
            assert isinstance(case["facts"][key], str), (case["name"], key)
        for key in PAIR_FACT_KEYS:
            assert isinstance(case["facts"][key], list), (case["name"], key)
            for pair in case["facts"][key]:
                assert isinstance(pair, list) and len(pair) == 2, (case["name"], key, pair)
                assert all(isinstance(part, str) for part in pair), (case["name"], key, pair)

        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["action"] == "fallthrough", case["name"]
        assert isinstance(case["expected"]["extra_headers"], list), case["name"]
        for pair in case["expected"]["extra_headers"]:
            assert isinstance(pair, list) and len(pair) == 2, (case["name"], pair)
            assert all(isinstance(part, str) for part in pair), (case["name"], pair)
        for key in BOOL_EXPECTED_KEYS:
            assert isinstance(case["expected"][key], bool), (case["name"], key)


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented API)."""
    # The real ApiRequestBuild.action literal (turn_api_request.py:22-33) is always "fallthrough".
    build = ApiRequestBuild("fallthrough", None, None, None, None, None, None)
    assert build.action == "fallthrough"

    # _set_extra_header (:36-40): copy-on-write, overwrite keeps position, new key appends.
    kwargs = {"extra_headers": {"A": "old", "B": "keep"}}
    real_set_extra_header(kwargs, "A", "new")
    assert kwargs["extra_headers"] == {"A": "new", "B": "keep"}
    assert list(kwargs["extra_headers"]) == ["A", "B"]
    real_set_extra_header(kwargs, "C", "added")
    assert list(kwargs["extra_headers"]) == ["A", "B", "C"]
    empty: dict = {}
    real_set_extra_header(empty, "X", "y")
    assert empty["extra_headers"] == {"X": "y"}

    # Route gating and the one-shot flag are the inlined slices' pivotal rules.
    assert _expected(
        {**CASES[0]["facts"], "api_mode": "codex_responses", "drops_replay_item_ids": True}
    )["drop_replay_item_ids"] is True
    assert _expected({**CASES[0]["facts"], "drops_replay_item_ids": True})[
        "drop_replay_item_ids"
    ] is False
    assert _expected({**CASES[0]["facts"], "is_user_initiated_turn": True, "request_headers": []})[
        "consumed_user_turn_flag"
    ] is True
    assert _expected(
        {
            **CASES[0]["facts"],
            "moa_prepared_request_present": True,
            "provider": "moa",
            "moa_client_consumes_prepared_request": True,
        }
    )["attach_moa_prepared_request"] is True
