"""Record deterministic plan-limit decisions + limit copy from the pinned Python source.

F4 port of the CPU-bound, no-I/O layer of ``agent/plan_limits.py``. The REAL pure helpers
used here (imported directly and *executed* on injected facts, with source citations):

* ``plan_limits.py`` — ``is_free`` (:106-117), ``model_label`` (:133-136),
  ``blocking_gauge`` (:141-149), ``credits_action`` (:232-239),
  ``credits_option`` (:242-248), ``portal_wording`` (:289-294),
  ``suggestion_phrase`` (:313-315), ``next_steps_text`` (:318-336),
  ``limit_next_steps_from_payload`` (:339-353), and the ``ModelSuggestion`` /
  ``CreditsOption`` / ``LimitHit`` dataclasses (:40-80).
* ``agent/usage_gauges.py:20-21`` — ``SCOPE_ALL`` / ``SCOPE_TOP_TIER`` (pure constants).

There is no Python function named ``limit_verdict``: the Rust ``PlanLimitVerdict`` is a typed
rendering of the three outcomes the real ``is_free`` + ``blocking_gauge`` rule already produces
(free / not blocked / blocked). It is inlined here with the same rule, not invented. The
catalog-derived marks (``_is_model_free``, ``usage_levels``) and the I/O-bound helpers
(``suggest_models``, ``limit_hit``, ``chat_refusal_wording``, the Portal / plan caches) are
injected as booleans or deliberately not ported — every recorded input is a literal fact, with
no real user home, config, network, clock, filesystem, lock, agent or LLM call. The Rust replay
is ``rust/hermes_core/tests/plan_limits_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_plan_limits_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import plan_limits as pl  # noqa: E402 — real, side-effect-free pure source
from agent.usage_gauges import SCOPE_ALL, SCOPE_TOP_TIER  # noqa: E402 — pure constants

# Real helpers (aliased for the freshness test's identity/rule pins).
real_is_free = pl.is_free
real_model_label = pl.model_label
real_blocking_gauge = pl.blocking_gauge
real_credits_action = pl.credits_action
real_credits_option = pl.credits_option
real_portal_wording = pl.portal_wording
real_suggestion_phrase = pl.suggestion_phrase
real_next_steps_text = pl.next_steps_text
real_limit_next_steps_from_payload = pl.limit_next_steps_from_payload

ModelSuggestion = pl.ModelSuggestion
CreditsOption = pl.CreditsOption
LimitHit = pl.LimitHit

OUT = _REPO / "migration" / "fixtures" / "plan_limits.json"

NOTE_FREE = pl.NOTE_FREE
NOTE_INCLUDED = pl.NOTE_INCLUDED
USE_CREDITS = pl.USE_CREDITS
ADD_CREDITS = pl.ADD_CREDITS
ADD_CREDITS_AND_KEEP_GOING = pl.ADD_CREDITS_AND_KEEP_GOING

RESET = 4_000_000_000_000
PRICING = {
    "example/model-a": {"prompt": "0.00000001", "completion": "0.0000001", "name": "Model A"},
    "example/model-b": {"prompt": "0.0000004", "completion": "0.000004", "name": "Model B"},
    "example/model-c": {"prompt": "0.000005", "completion": "0.000025", "top_tier": True, "name": "Model C"},
}


# ---- injected fact helpers -------------------------------------------------


def _g(gid: str, scope: str = SCOPE_ALL, *, full: bool, resets: int | None = RESET) -> dict:
    return {"id": gid, "scope": scope, "full": full, "resets_at_ms": resets}


DAY_FULL = (_g("day", full=True), _g("week", full=False), _g("top_tier", SCOPE_TOP_TIER, full=False))
TOP_FULL = (_g("day", full=False), _g("week", full=False), _g("top_tier", SCOPE_TOP_TIER, full=True))
HEALTHY = (_g("day", full=False), _g("week", full=False), _g("top_tier", SCOPE_TOP_TIER, full=False))

_SUGGESTION = {"model": "example/model-free:free", "label": "Model Free", "note": NOTE_FREE, "provider": pl.PROVIDER}
_HIT = {"suggestions": [_SUGGESTION], "credits": {"action": ADD_CREDITS}}
_TEXT = "You've hit your daily limit · turn on Keep going in /topup · (turn on in /topup) · /topup to add credits · add credits in /topup"


def facts(
    model: str,
    *,
    catalog_free: bool = False,
    top_tier: bool = False,
    gauges: tuple[dict, ...] = (),
    paused: bool = False,
    keep_going: bool | None = None,
    purchased: int | None = None,
    model_command: str = "/model",
    topup_command: str | None = "/topup",
    portal: bool = False,
    markup: bool = False,
) -> dict:
    # The suffix half of is_free comes from the real helper with an empty catalog (so no
    # external catalog lookup); the catalog half is the injected `catalog_free` mark.
    free = real_is_free(model, {}) or catalog_free
    return {
        "model": model,
        "catalog_free": catalog_free,
        "free": free,
        "top_tier": top_tier,
        "gauges": list(gauges),
        "paused": paused,
        "keep_going_on_credits": keep_going,
        "purchased_micros": purchased,
        "model_command": model_command,
        "topup_command": topup_command,
        "portal": portal,
        "markup": markup,
    }


def inputs(
    *,
    text: str = _TEXT,
    suggestion: dict | None = None,
    hit: dict | None = None,
    payload: dict | None = None,
    pricing: dict | None = None,
) -> dict:
    suggestion = suggestion or _SUGGESTION
    hit = hit if hit is not None else _HIT
    return {
        "text": text,
        "suggestion": suggestion,
        "hit": hit,
        "payload": hit if payload is None else payload,
        "pricing": PRICING if pricing is None else pricing,
    }


def case(name: str, f: dict, inp: dict | None = None) -> dict:
    return {"name": name, "facts": f, "inputs": inp or inputs()}


# ---- deterministic cases ---------------------------------------------------

CASES = [
    # 1. A free model is never blocked, whatever the gauges.
    case("free_model_never_blocked", facts("example/model-free:free", gauges=DAY_FULL)),
    # 2. A full `all`-scope gauge blocks every paid model.
    case("full_all_scope_blocks_paid", facts("example/model-b", gauges=DAY_FULL)),
    # 3. A full top-tier gauge blocks only a model marked top tier.
    case("full_top_tier_blocks_marked_only", facts("example/model-c", gauges=TOP_FULL, top_tier=True)),
    # 4. An unmarked model is not blocked by a full top-tier gauge.
    case("unmarked_not_blocked_by_top_tier", facts("example/model-b", gauges=TOP_FULL)),
    # 5. Of several full gauges, the one that frees up last binds.
    case(
        "last_reset_gauge_binds",
        facts(
            "example/model-b",
            gauges=(_g("day", full=True, resets=1_000), _g("week", full=True, resets=RESET)),
        ),
    ),
    # 6. No gauge full (even a marked model) blocks nothing.
    case("healthy_gauges_block_nothing", facts("example/model-c", gauges=HEALTHY, top_tier=True)),
    # 7. A catalog-derived free mark (no :free suffix) also makes a model unblockable.
    case("catalog_free_mark_makes_free", facts("example/model-b", catalog_free=True, gauges=DAY_FULL)),
    # 8-13. The one credits rule, over every balance/setting/paused combination.
    case("credits_use_when_off_with_balance", facts("example/model-b", keep_going=False, purchased=5_000_000)),
    case("credits_add_when_on_with_balance", facts("example/model-b", keep_going=True, purchased=5_000_000)),
    case("credits_add_when_unknown_setting", facts("example/model-b", keep_going=None, purchased=0)),
    case("credits_both_steps_off_no_balance", facts("example/model-b", keep_going=False, purchased=0)),
    case("credits_unknown_balance_counts_none", facts("example/model-b", keep_going=False, purchased=None)),
    case("credits_paused_offers_nothing", facts("example/model-b", paused=True, keep_going=False, purchased=5_000_000)),
    # 14-15. Portal copy: all four substitutions and the everyday one-liner.
    case("portal_wording_all_patterns", facts("example/model-b"), inputs(text=_TEXT)),
    case(
        "portal_wording_everyday",
        facts("example/model-b"),
        inputs(text="You've hit your weekly limit · /topup to add credits"),
    ),
    # 16. Suggestion phrase.
    case("suggestion_phrase_free", facts("example/model-b")),
    # 17-23. The "how to keep going" copy across every branch of next_steps_text.
    case("next_steps_terminal", facts("example/model-b")),
    case(
        "next_steps_use_credits",
        facts("example/model-b"),
        inputs(hit={"suggestions": [_SUGGESTION], "credits": {"action": USE_CREDITS}}),
    ),
    case(
        "next_steps_both_steps",
        facts("example/model-b"),
        inputs(hit={"suggestions": [_SUGGESTION], "credits": {"action": ADD_CREDITS_AND_KEEP_GOING}}),
    ),
    case(
        "next_steps_portal_no_topup",
        facts("example/model-b", portal=True, topup_command=None),
        inputs(hit={"suggestions": [_SUGGESTION], "credits": {"action": ADD_CREDITS_AND_KEEP_GOING}}),
    ),
    case(
        "next_steps_no_suggestion",
        facts("example/model-b"),
        inputs(hit={"suggestions": [], "credits": None}),
    ),
    case("next_steps_markup", facts("example/model-b", markup=True)),
    case(
        "payload_malformed_degrades",
        facts("example/model-b"),
        inputs(
            hit={"suggestions": [], "credits": None},
            payload={"suggestions": [{"label": "no model"}, "junk"], "credits": "junk"},
        ),
    ),
    # 24-25. Catalog label vs fallback.
    case("model_label_from_catalog", facts("example/model-a")),
    case("model_label_fallback", facts("no/name")),
]


# ---- expected outputs (computed from the REAL pinned helpers) --------------


def _gauge_objects(rows: list[dict]) -> list[SimpleNamespace]:
    return [SimpleNamespace(id=r["id"], scope=r["scope"], full=r["full"], resets_at_ms=r["resets_at_ms"]) for r in rows]


def _hit(data: dict) -> LimitHit:
    suggestions = tuple(ModelSuggestion(**row) for row in data.get("suggestions", ()))
    credit_action = data.get("credits")
    credits = CreditsOption(credit_action["action"]) if credit_action and credit_action.get("action") else None
    return LimitHit(
        gauge_id="",
        scope="",
        limit_name="",
        resets_at_ms=None,
        message="",
        suggestions=suggestions,
        credits=credits,
        current_model="",
    )


def _credits_option_payload(f: dict) -> dict | None:
    state = SimpleNamespace(
        paused_reason="paused" if f["paused"] else None,
        keep_going_on_credits=f["keep_going_on_credits"],
        purchased_micros=f["purchased_micros"],
    )
    option = real_credits_option(state)
    return None if option is None else option.to_payload()


def verdict(f: dict, bg: SimpleNamespace | None) -> dict:
    """Typed rendering of the real is_free + blocking_gauge rule (no Python function by this name)."""
    if f["free"]:
        return {"kind": "free"}
    if bg is not None:
        return {"kind": "blocked", "gauge_id": bg.id, "scope": bg.scope, "resets_at_ms": bg.resets_at_ms}
    return {"kind": "not_blocked"}


def _expected(case: dict) -> dict:
    f, inp = case["facts"], case["inputs"]
    model = f["model"]
    bg = real_blocking_gauge(model, _gauge_objects(f["gauges"]), free=f["free"], top_tier=f["top_tier"])
    bg_payload = None if bg is None else {
        "id": bg.id, "scope": bg.scope, "full": bg.full, "resets_at_ms": bg.resets_at_ms,
    }
    return {
        "is_free": real_is_free(model, {}) or f["catalog_free"],
        "model_label": real_model_label(model, inp["pricing"]),
        "blocking_gauge": bg_payload,
        "is_blocked": bg is not None,
        "verdict": verdict(f, bg),
        "credits_action": real_credits_action(f["keep_going_on_credits"], f["purchased_micros"]),
        "credits_option": _credits_option_payload(f),
        "portal_wording": real_portal_wording(inp["text"]),
        "suggestion_phrase": real_suggestion_phrase(ModelSuggestion(**inp["suggestion"])),
        "next_steps_text": real_next_steps_text(
            _hit(inp["hit"]),
            model_command=f["model_command"],
            topup_command=f["topup_command"],
            portal=f["portal"],
        ),
        "limit_next_steps_from_payload": real_limit_next_steps_from_payload(
            inp["payload"],
            model_command=f["model_command"],
            topup_command=f["topup_command"],
            portal=f["portal"],
            markup=f["markup"],
        ),
    }


def main() -> None:
    cases = [{**case, "expected": _expected(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
