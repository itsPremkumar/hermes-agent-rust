"""Python-side freshness guard for the native account-usage fixtures.

Re-runs the real pinned helpers from ``agent/account_usage.py`` over each recorded literal case
and checks every pure decision still matches ``migration/fixtures/account_usage.json``. The Rust
replay is ``rust/hermes_core/tests/account_usage_parity.rs``.

The helpers are imported and *executed* with injected literal facts: the clock, the local timezone,
httpx, the Codex/Antropic credential resolvers, the JWT decoders, the pool cooldown clear and the
plugin hook are replaced by deterministic fakes in ``gen_account_usage_fixtures.py``. A change to
the real source, to the fakes or to the injected facts fails this guard until the fixture is
regenerated. Freshness only — no crate build, no real home/config/clock/network/filesystem write,
no LLM and no real secret.
"""

from __future__ import annotations

import json
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import account_usage as au  # noqa: E402 — real, pinned source
from gen_account_usage_fixtures import (  # noqa: E402
    CASES,
    _expected,
    _utc_stamp,
)

FIXTURE = _HERE / "fixtures" / "account_usage.json"

# Every fact recorded per case. Keep in sync with `case()` in the generator — a new or removed
# fact must be added/removed here too (the cases assert an exact key set, not a subset).
FACT_SHAPE = {
    "now", "title_slug", "parse_values", "is_num_values", "plural_n", "codex_base_url",
    "codex_payload", "rate_limit", "window_source", "window_mapping", "window_used_key",
    "window_reset_key", "window_fraction", "window_model_scoped", "reset_values", "token",
    "account_id", "account_headers", "codex_principal", "anthropic_has_token",
    "anthropic_is_oauth", "anthropic_payload", "openrouter_credits", "openrouter_key_data",
    "reset_payload", "reset_available", "reset_force", "outcome_body", "outcome_available",
    "body_repr", "unavailable_message", "markdown", "snapshot",
}
SNAPSHOT_SHAPE = {
    "provider", "source", "title", "plan", "windows", "details", "unavailable_reason",
    "identity", "usage_window",
}
RENDER_WINDOW_SHAPE = {"label", "used_percent", "reset", "detail", "scope"}
WINDOW_FACT_SHAPE = {"label", "used_percent", "reset_at", "scope", "detail", "stamp"}
RESET_RESULT_SHAPE = {"status", "message", "available_count", "windows_reset"}

EXPECTED_SHAPE = {
    "title_slug", "parsed_dts", "is_nums", "plurals", "codex_urls", "banked_resets",
    "window_labels", "usage_windows", "format_resets", "reset_phrases", "header_map",
    "snapshot_identity", "codex_details", "anthropic_windows", "anthropic_details",
    "anthropic_unavailable", "anthropic_no_token", "openrouter_windows", "openrouter_details",
    "reset_guard", "reset_outcome", "unavailable", "outcome_redeemed", "account_lines",
    "usage_window_lines", "snapshot_available",
}


def test_account_usage_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        inp = source["input"]
        assert case["input"] == inp, name
        assert case["expected"] == _expected(inp), name


def test_account_usage_rules_are_pinned() -> None:
    """The real helpers keep the behaviour the Rust port replays (no ambient clock read)."""
    fixed_now = datetime.fromtimestamp(1_700_000_000.0, tz=timezone.utc)
    with (
        patch.object(au, "_utc_now", side_effect=lambda: fixed_now),
        patch.object(au, "safe_strftime", side_effect=_utc_stamp),
        patch.object(time, "time", side_effect=lambda: 1_700_000_000.0),
    ):
        # `_title_case_slug` (:68-70) / `_plural` (:311-312) / `_is_num` (:182-183).
        assert au._title_case_slug("  opus-weekly_plan  ") == "Opus Weekly Plan"
        assert au._title_case_slug("   ") is None
        assert au._plural(1) == ""
        assert au._plural(2) == "s"
        assert au._is_num(True) is True  # Python bool is an int subclass

        # `_codex_backend_urls` (:186-192).
        assert au._codex_backend_urls("") == (
            "https://chatgpt.com/backend-api/wham/usage",
            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits",
            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume",
        )

        # `_parse_dt` (:73-85) known answers.
        assert au._parse_dt("2023-11-14T22:00:00Z").timestamp() == 1_699_999_200.0
        assert au._parse_dt("garbage") is None
        assert au._parse_dt(True).timestamp() == 1.0

        # `_codex_reset_guard` (:399-416) — force and fully-exhausted branches proceed.
        assert au._codex_reset_guard({"rate_limit": {"primary_window": {"used_percent": 5.0}}}, 2, True) is None
        assert au._codex_reset_guard({"rate_limit": {"primary_window": {"used_percent": 100.0}}}, 2, False) is None


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks, env reads or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        assert isinstance(name, str), name
        inp = case["input"]
        expected = case["expected"]
        assert set(inp) == FACT_SHAPE, name
        assert set(expected) == EXPECTED_SHAPE, name

        snapshot = inp["snapshot"]
        assert set(snapshot) == SNAPSHOT_SHAPE, name
        for window in snapshot["windows"]:
            assert set(window) == RENDER_WINDOW_SHAPE, name
        for field in (
            "usage_windows", "anthropic_windows", "openrouter_windows",
        ):
            for window in expected[field]:
                assert set(window) == WINDOW_FACT_SHAPE, name
        for field in ("reset_guard", "reset_outcome", "unavailable"):
            result = expected[field]
            if result is not None:
                assert set(result) == RESET_RESULT_SHAPE, name

        assert isinstance(inp["now"], (int, float)), name
        assert isinstance(inp["markdown"], bool), name
        assert isinstance(inp["anthropic_has_token"], bool), name
        assert isinstance(inp["anthropic_is_oauth"], bool), name
        assert isinstance(inp["reset_force"], bool), name
        assert isinstance(expected["anthropic_no_token"], bool), name
        assert isinstance(expected["outcome_redeemed"], bool), name
        assert isinstance(expected["snapshot_available"], bool), name
        assert set(expected["plurals"]) <= {"", "s"}, name
