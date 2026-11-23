"""Python-side freshness guard for the native plan-limit fixtures.

Re-runs the pinned pure helpers from ``agent/plan_limits.py`` over each recorded literal case
and checks the one-rule verdict, blocking gauge, credits decision and every limit-copy string
still match ``migration/fixtures/plan_limits.json``. The Rust replay is
``rust/hermes_core/tests/plan_limits_parity.rs``.

The real helpers are imported directly and executed on injected facts; the only inlined rule is
the Rust-side ``verdict`` rendering of the real ``is_free`` + ``blocking_gauge`` outcomes (there
is no Python function by that name). A change to the real source or that rule fails this guard
until the fixture is regenerated. Freshness only — no crate build, no tool execution, no LLM,
no real user home, config, network, clock or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import plan_limits as pl  # noqa: E402 — the real, pinned source
from agent.usage_gauges import SCOPE_ALL, SCOPE_TOP_TIER  # noqa: E402 — pure constants
from gen_plan_limits_fixtures import (  # noqa: E402
    CASES,
    NOTE_FREE,
    NOTE_INCLUDED,
    ADD_CREDITS,
    ADD_CREDITS_AND_KEEP_GOING,
    USE_CREDITS,
    _expected,
    real_blocking_gauge,
    real_credits_action,
    real_credits_option,
    real_is_free,
    real_limit_next_steps_from_payload,
    real_model_label,
    real_next_steps_text,
    real_portal_wording,
    real_suggestion_phrase,
    verdict,
)

FIXTURE = _HERE / "fixtures" / "plan_limits.json"


def test_plan_limits_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["inputs"] == source["inputs"], name
        assert case["expected"] == _expected(source), name

        # Recompute independently from the imported real helpers.
        f, inp = case["facts"], case["inputs"]
        from types import SimpleNamespace

        gauges = [
            SimpleNamespace(id=g["id"], scope=g["scope"], full=g["full"], resets_at_ms=g["resets_at_ms"])
            for g in f["gauges"]
        ]
        bg = real_blocking_gauge(f["model"], gauges, free=f["free"], top_tier=f["top_tier"])
        bg_payload = None if bg is None else {
            "id": bg.id, "scope": bg.scope, "full": bg.full, "resets_at_ms": bg.resets_at_ms,
        }
        state = SimpleNamespace(
            paused_reason="paused" if f["paused"] else None,
            keep_going_on_credits=f["keep_going_on_credits"],
            purchased_micros=f["purchased_micros"],
        )
        option = real_credits_option(state)
        suggestion = pl.ModelSuggestion(**inp["suggestion"])
        hit_rows = inp["hit"]["suggestions"]
        hit_credits = inp["hit"]["credits"]
        hit = pl.LimitHit(
            gauge_id="", scope="", limit_name="", resets_at_ms=None, message="",
            suggestions=tuple(pl.ModelSuggestion(**row) for row in hit_rows),
            credits=pl.CreditsOption(hit_credits["action"]) if hit_credits and hit_credits.get("action") else None,
            current_model="",
        )
        recomputed = {
            "is_free": real_is_free(f["model"], {}) or f["catalog_free"],
            "model_label": real_model_label(f["model"], inp["pricing"]),
            "blocking_gauge": bg_payload,
            "is_blocked": bg is not None,
            "verdict": verdict(f, bg),
            "credits_action": real_credits_action(f["keep_going_on_credits"], f["purchased_micros"]),
            "credits_option": None if option is None else option.to_payload(),
            "portal_wording": real_portal_wording(inp["text"]),
            "suggestion_phrase": real_suggestion_phrase(suggestion),
            "next_steps_text": real_next_steps_text(
                hit, model_command=f["model_command"], topup_command=f["topup_command"], portal=f["portal"]
            ),
            "limit_next_steps_from_payload": real_limit_next_steps_from_payload(
                inp["payload"], model_command=f["model_command"], topup_command=f["topup_command"],
                portal=f["portal"], markup=f["markup"]
            ),
        }
        assert case["expected"] == recomputed, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact bundle — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    expected_keys = {
        "is_free", "model_label", "blocking_gauge", "is_blocked", "verdict", "credits_action",
        "credits_option", "portal_wording", "suggestion_phrase", "next_steps_text",
        "limit_next_steps_from_payload",
    }
    for case in cases:
        f = case["facts"]
        assert isinstance(case["name"], str), case["name"]
        assert set(f) == {
            "model", "catalog_free", "free", "top_tier", "gauges", "paused",
            "keep_going_on_credits", "purchased_micros", "model_command", "topup_command",
            "portal", "markup",
        }, case["name"]
        for key in ("catalog_free", "free", "top_tier", "paused", "portal", "markup"):
            assert isinstance(f[key], bool), case["name"]
        for key in ("keep_going_on_credits", "purchased_micros", "topup_command"):
            assert f[key] is None or isinstance(f[key], (bool, int, str)), case["name"]
        for gauge in f["gauges"]:
            assert set(gauge) == {"id", "scope", "full", "resets_at_ms"}, case["name"]
            assert gauge["scope"] in (SCOPE_ALL, SCOPE_TOP_TIER), case["name"]
        assert set(case["inputs"]) == {"text", "suggestion", "hit", "payload", "pricing"}, case["name"]
        assert set(case["expected"]) == expected_keys, case["name"]
        # The injected free mark is the real suffix rule OR the injected catalog mark.
        assert f["free"] == (real_is_free(f["model"], {}) or f["catalog_free"]), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The imported helpers are the real ones and keep their documented behaviour."""
    # Identity: the generator really executes the pinned source.
    assert real_is_free is pl.is_free
    assert real_blocking_gauge is pl.blocking_gauge
    assert real_credits_action is pl.credits_action
    assert real_credits_option is pl.credits_option
    assert real_portal_wording is pl.portal_wording
    assert real_suggestion_phrase is pl.suggestion_phrase
    assert real_next_steps_text is pl.next_steps_text
    assert real_limit_next_steps_from_payload is pl.limit_next_steps_from_payload

    # The one rule (plan_limits.py:106-117,141-165): free never blocked; full `all` blocks paid;
    # full top_tier blocks only marked models; of several full gauges the last to reset binds.
    assert real_is_free("any/x:free", {}) is True
    assert real_is_free("", {}) is False
    assert real_is_free("example/model-b", {}) is False
    assert SCOPE_ALL == "all" and SCOPE_TOP_TIER == "top_tier"
    from types import SimpleNamespace

    g = lambda gid, scope, full, reset: SimpleNamespace(id=gid, scope=scope, full=full, resets_at_ms=reset)
    gauges = (g("day", SCOPE_ALL, True, 1_000), g("week", SCOPE_ALL, True, 4_000), g("top_tier", SCOPE_TOP_TIER, True, 4_000))
    assert real_blocking_gauge("m", gauges, free=False, top_tier=False).id == "week"
    assert real_blocking_gauge("m", gauges, free=True, top_tier=True) is None
    assert real_blocking_gauge("m", gauges, free=False, top_tier=False) is not None
    assert verdict({"free": False}, real_blocking_gauge("m", gauges, free=False, top_tier=False))["kind"] == "blocked"
    assert verdict({"free": True}, None)["kind"] == "free"
    assert verdict({"free": False}, None)["kind"] == "not_blocked"

    # The credits rule (plan_limits.py:232-248): unknown balance counts as none.
    assert real_credits_action(False, 5_000_000) == USE_CREDITS
    assert real_credits_action(False, 0) == ADD_CREDITS_AND_KEEP_GOING
    assert real_credits_action(False, None) == ADD_CREDITS_AND_KEEP_GOING
    assert real_credits_action(True, 5_000_000) == ADD_CREDITS
    assert real_credits_action(None, None) == ADD_CREDITS
    assert real_credits_option(SimpleNamespace(paused_reason="paused", keep_going_on_credits=False, purchased_micros=5)) is None
    assert real_credits_option(SimpleNamespace(paused_reason=None, keep_going_on_credits=False, purchased_micros=5)).action == USE_CREDITS

    # Copy (plan_limits.py:289-353).
    assert real_portal_wording("turn on Keep going in /topup") == "turn on Keep going in the Portal"
    assert real_suggestion_phrase(pl.ModelSuggestion(model="m", label="Model A", note=NOTE_INCLUDED)) == "Model A (included)"
    assert NOTE_FREE == "free" and USE_CREDITS == "use_credits"
