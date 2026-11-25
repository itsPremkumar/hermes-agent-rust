"""Python-side freshness guard for the native Nous account-usage fixtures.

Re-runs the real pinned helpers from ``agent/account_usage_nous.py`` over each recorded literal
case and checks every pure decision still matches ``migration/fixtures/account_usage_nous.json``.
The Rust replay is ``rust/hermes_core/tests/account_usage_nous_parity.rs``.

Every external read is replaced by a deterministic fake in ``gen_account_usage_nous_fixtures.py``
(the portal fetch/thread, auth lookup, header clock, dev fixture, top-up URL, `format_renews`).
A change to the real source, to the fakes or to the injected facts fails this guard until the
fixture is regenerated. Freshness only — no crate build, no real home/config/clock/network/
filesystem write, no LLM and no real secret.
"""

from __future__ import annotations

import json
import sys
import time
from datetime import timezone
from pathlib import Path
from unittest.mock import patch

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.account_usage_nous as aun  # noqa: E402 — real, pinned source
from agent import usage_gauges as ug  # noqa: E402
from gen_account_usage_nous_fixtures import (  # noqa: E402
    _CASES,
    _UtcDatetime,
    _expected,
)

FIXTURE = _HERE / "fixtures" / "account_usage_nous.json"

# Every fact recorded per case. Keep in sync with `case()` in the generator — a new or removed
# fact must be added/removed here too (the cases assert an exact key set, not a subset).
FACT_SHAPE = {
    "now_ms", "cta", "markdown", "nous_route", "topup_url", "fmt_usd_values",
    "finite_values", "bp_window_values", "header_gauge_bps", "top_tier_values",
    "account", "credits_state", "probe_window_count", "probe_detail_count",
    "probe_tail", "lines", "is_window", "view_logged_in", "view_fetch_ok",
}
ACCOUNT_SHAPE = {
    "logged_in", "paid_service_access", "paid_service_access_info", "subscription",
    "usage_window", "email", "org_name",
}
SUBSCRIPTION_SHAPE = {
    "plan", "monthly_credits", "credits_remaining", "rollover_credits",
    "current_period_end", "renew_line",
}
ACCESS_SHAPE = {
    "subscription_credits_remaining", "purchased_credits_remaining", "total_usable_credits",
}
PORTAL_WINDOW_SHAPE = {"gauges", "paused_reason", "keep_going_on_credits"}
GAUGE_SHAPE = {"id", "scope", "label", "used_bp", "resets_at_ms"}
STATE_SHAPE = {
    "from_header", "is_usage_window", "gauges", "top_tier_gauge", "keep_going_on_credits",
    "used_fraction", "subscription_usd", "subscription_limit_usd", "purchased_usd",
    "remaining_usd", "paid_access", "paused_reason",
}

EXPECTED_SHAPE = {
    "fmt_usd", "finite_nums", "bp_windows", "header_gauge_percents", "top_tier_lines",
    "account_usage_rows", "state_usage_rows", "account_snapshot", "state_snapshot",
    "header_overlay", "snapshot_probe", "credits_usage_fields", "nous_usage_lines",
    "nous_usage_view_lines", "credits_view",
}
ROWS_SHAPE = {"windows", "lines"}
SNAPSHOT_SHAPE = {
    "provider", "source", "title", "plan", "windows", "details", "usage_window", "available",
}
WINDOW_SHAPE = {"label", "used_percent", "reset_at", "detail", "scope"}
OVERLAY_SHAPE = {"changed", "snapshot"}
CREDITS_VIEW_SHAPE = {
    "logged_in", "balance_lines", "identity_line", "topup_url", "depleted",
}


def test_account_usage_nous_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in _CASES]

    for case, source in zip(cases, _CASES):
        name = case["name"]
        inp = source["input"]
        assert case["input"] == inp, name
        assert case["expected"] == _expected(inp), name


def test_account_usage_nous_rules_are_pinned() -> None:
    """The real helpers keep the behaviour the Rust port replays (no ambient clock read)."""
    with (
        patch.object(aun, "datetime", _UtcDatetime),
        patch.object(time, "time", side_effect=lambda: 1_700_000_000.0),
    ):
        assert aun._fmt_usd(12.5) == "$12.50"
        assert aun._fmt_usd(1_234_567.891) == "$1,234,567.89"
        assert aun._is_finite_num(3.5) is True
        assert aun._is_finite_num(True) is False  # bool is not a real number here
        assert aun._header_gauge_percent(10_001) == 100.0
        assert aun._header_gauge_percent(False) is None

        window = aun._bp_window("Today", 5_000, 1_700_003_600_000)
        assert window is not None
        assert window.used_percent == 50.0
        assert window.reset_at == _UtcDatetime.fromtimestamp(1_700_003_600.0, tz=timezone.utc)
        assert aun._bp_window("Bad", True, 1_700_003_600_000) is None

        line = aun._window_top_tier_line(
            _UtcDatetime.fromtimestamp(1_700_086_400.0, tz=timezone.utc), False
        )
        assert line.startswith("Monthly large-model usage is used up. Resets Nov 15.")
        assert line.endswith("Your other included usage is still available.")

        parsed = ug.parse_gauges([
            {"id": "day", "scope": ug.SCOPE_ALL, "label": "Daily", "used_bp": 3_000},
            {"id": "top_tier", "scope": ug.SCOPE_TOP_TIER, "label": "Large", "used_bp": 10_000},
        ])
        rows = aun._usage_window_rows(parsed, paused_reason=None, keep_going_on_credits=None)
        assert len(rows[0]) == 2
        assert rows[1][0].startswith("Monthly large-model usage is used up.")


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks, env reads or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        inp = case["input"]
        expected = case["expected"]
        assert set(inp) == FACT_SHAPE, name
        assert set(expected) == EXPECTED_SHAPE, name

        assert isinstance(inp["now_ms"], int), name
        assert isinstance(inp["cta"], bool), name
        assert isinstance(inp["markdown"], bool), name
        assert isinstance(inp["nous_route"], bool), name
        assert isinstance(inp["is_window"], bool), name
        assert isinstance(inp["view_logged_in"], bool), name
        assert isinstance(inp["view_fetch_ok"], bool), name

        for row in inp["bp_window_values"]:
            assert len(row) == 3, name
        for row in inp["top_tier_values"]:
            assert len(row) == 2, name

        account = inp["account"]
        if account is not None:
            assert set(account) == ACCOUNT_SHAPE, name
            if account["subscription"] is not None:
                assert set(account["subscription"]) == SUBSCRIPTION_SHAPE, name
            if account["paid_service_access_info"] is not None:
                assert set(account["paid_service_access_info"]) == ACCESS_SHAPE, name
            if account["usage_window"] is not None:
                assert set(account["usage_window"]) == PORTAL_WINDOW_SHAPE, name
                assert all(set(g) == GAUGE_SHAPE for g in account["usage_window"]["gauges"]), name
        state = inp["credits_state"]
        if state is not None:
            assert set(state) == STATE_SHAPE, name
            assert all(set(g) == GAUGE_SHAPE for g in state["gauges"]), name
            if state["top_tier_gauge"] is not None:
                assert set(state["top_tier_gauge"]) == GAUGE_SHAPE, name

        for field in ("account_usage_rows", "state_usage_rows"):
            assert set(expected[field]) == ROWS_SHAPE, name
            assert all(set(w) == WINDOW_SHAPE for w in expected[field]["windows"]), name
        for field in ("account_snapshot", "state_snapshot", "snapshot_probe"):
            snap = expected[field]
            if snap is not None:
                assert set(snap) == SNAPSHOT_SHAPE, name
                assert all(set(w) == WINDOW_SHAPE for w in snap["windows"]), name
        assert set(expected["header_overlay"]) == OVERLAY_SHAPE, name
        overlay_snap = expected["header_overlay"]["snapshot"]
        if overlay_snap is not None:
            assert set(overlay_snap) == SNAPSHOT_SHAPE, name
        assert set(expected["credits_usage_fields"]) <= {
            "credits_lines", "credits_usage_window"
        }, name
        assert set(expected["credits_view"]) == CREDITS_VIEW_SHAPE, name
        assert all(set(w) == WINDOW_SHAPE for w in expected["bp_windows"] if w is not None), name
