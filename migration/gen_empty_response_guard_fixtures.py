"""Record empty-response-guard fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_empty_response_guard_fixtures.py

Writes migration/fixtures/empty_response_guard.json. Rust replays these in
`rust/hermes_providers/tests/empty_response_guard_parity.rs`.

Source of truth: `agent/empty_response_guard.py` (real functions, not
reimplementations) plus the budget/deterministic gate transcribed verbatim from
`agent/turn_empty_response.py::_retry_empty` lines 119–125 — that function is a
side-effecting shell, so only its pure gate is transcribed (the same pattern
used by `gen_provider_projection_fixtures.py`).

Injected facts only: no config file, env, clock, fs, network, SDK client or LLM
is read. `_normalized_usage`, `normalize_usage` and `estimate_usage_cost` are
monkeypatched with pure recorded values (they belong to the pricing/usage
layer, ported separately in `usage_ledger`). `record_empty_attempt` itself is
driven for real with a fake response and injected evidence/cost, so its streak
reset + accumulation logic is recorded from the real implementation.

JSON conventions:
- `null` for an agent attribute means absent-or-None (Python `getattr` default
  and explicit None collapse to the same outcome).
- A Python `Decimal` agent attribute is tagged `{"decimal": "..."}`; any other
  non-bool attribute type is `{"other": "..."}` and falls back to the schema
  default exactly as Python's `isinstance` guard does.
- Config section values are ordinary JSON (`null`, string, number, bool, dict).
- Costs/thresholds are recorded as `str(Decimal(...))` so Rust can parse them
  exactly; the default budget is 3 and the reduced budget is 1.
"""

from __future__ import annotations

import json
from contextlib import contextmanager
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Iterator

import agent.empty_response_guard as guard

OUT = Path(__file__).resolve().parent / "fixtures" / "empty_response_guard.json"
_ABSENT = object()


class _Response:
    """Stand-in for a chat-completion response; all usage is injected."""


@contextmanager
def _patched(module: Any, name: str, value: Any) -> Iterator[None]:
    original = getattr(module, name)
    setattr(module, name, value)
    try:
        yield
    finally:
        setattr(module, name, original)


def _attr(value: Any) -> Any:
    """Encode an agent attribute for the wire slice (see module docstring)."""
    if value is _ABSENT or value is None:
        return None
    if isinstance(value, bool):
        return value
    if isinstance(value, Decimal):
        return {"decimal": str(value)}
    return {"other": str(value)}


def _agent(enabled: Any, threshold: Any) -> SimpleNamespace:
    fields: dict[str, Any] = dict(
        model="anthropic/claude-fable-5",
        provider="nous",
        api_mode="chat_completions",
        base_url=None,
        api_key=None,
        _empty_content_retries=0,
    )
    if enabled is not _ABSENT:
        fields["_empty_guard_enabled"] = enabled
    if threshold is not _ABSENT:
        fields["_empty_guard_cost_threshold_usd"] = threshold
    return SimpleNamespace(**fields)


def _canonical(spec: Any) -> Any:
    """Build the canonical usage object `_zero_output` reads, or None."""
    if spec is _ABSENT or spec is None:
        return None
    usage = SimpleNamespace()
    for field in ("output_tokens", "prompt_tokens", "reasoning_tokens"):
        if field in spec:
            setattr(usage, field, spec[field])
    return usage


def _attempt(
    model: str = "anthropic/claude-fable-5",
    provider: str = "nous",
    finish_reason: str = "stop",
    *,
    usage_present: bool = True,
    zero_output: bool = True,
    observed_generation: bool = False,
    cost: Any = None,
) -> dict:
    return {
        "model": model,
        "provider": provider,
        "finish_reason": finish_reason,
        "usage_present": usage_present,
        "zero_output": zero_output,
        "observed_generation": observed_generation,
        "cost": None if cost is None else str(Decimal(cost)),
    }


def _record_attempts(
    agent: SimpleNamespace, attempts: list[dict], reset_after: int | None
) -> None:
    """Drive the REAL `record_empty_attempt` with injected evidence/cost."""
    evidence = iter(
        [(a["usage_present"], a["zero_output"]) for a in attempts]
    )
    costs = iter(
        [None if a["cost"] is None else Decimal(a["cost"]) for a in attempts]
    )
    with _patched(guard, "_zero_output", lambda _agent, _resp: next(evidence)), _patched(
        guard, "_estimate_attempt_cost", lambda _agent, _resp: next(costs)
    ):
        for index, spec in enumerate(attempts):
            if index == reset_after:
                agent._empty_content_retries = 0  # any existing counter-reset site
            agent.model = spec["model"]
            agent.provider = spec["provider"]
            guard.record_empty_attempt(
                agent,
                finish_reason=spec["finish_reason"],
                response=_Response(),
                observed_generation=spec["observed_generation"],
            )
            agent._empty_content_retries += 1


def _case(
    name: str,
    *,
    section: Any = None,
    enabled_attr: Any = _ABSENT,
    threshold_attr: Any = _ABSENT,
    attempts: list[dict] | None = None,
    reset_after: int | None = None,
    retries: int | None = None,
    attempt_cost: Any = _ABSENT,
    zero_usage: Any = _ABSENT,
    empty_candidate: bool = True,
) -> dict:
    attempts = attempts or []
    agent = _agent(enabled_attr, threshold_attr)
    _record_attempts(agent, attempts, reset_after)
    if retries is not None:
        agent._empty_content_retries = retries

    # Real settings/attribute helpers.
    settings = guard.resolve_guard_settings(section)
    enabled = guard.guard_enabled(agent)
    threshold = guard._cost_threshold_usd(agent)

    # Real _zero_output, with its usage-normalization seam injected.
    canonical = _canonical(zero_usage)
    with _patched(guard, "_normalized_usage", lambda _a, _r, _w: canonical):
        present, zero = guard._zero_output(agent, _Response())

    # Real budget verdict with the cost-estimation seam injected.
    cost = None if attempt_cost is _ABSENT else attempt_cost
    with _patched(guard, "_estimate_attempt_cost", lambda _a, _r: cost):
        budget = guard.empty_retry_budget(agent, _Response())

    deterministic = guard.deterministic_empty(agent)
    streak = guard.streak_cost_usd(agent)

    # Verbatim transcription of agent/turn_empty_response.py::_retry_empty
    # lines 119-125 (the only part of that function that is a pure decision).
    effective_budget = budget if empty_candidate else guard.DEFAULT_EMPTY_RETRY_BUDGET
    effective_deterministic = empty_candidate and deterministic
    retries_allowed = (
        empty_candidate
        and agent._empty_content_retries < effective_budget
        and not effective_deterministic
    )
    if not retries_allowed:
        if not empty_candidate:
            verdict = "not_candidate"
        elif effective_deterministic:
            verdict = "abort_deterministic"
        else:
            verdict = "abort_budget_exhausted"
    elif effective_budget < guard.DEFAULT_EMPTY_RETRY_BUDGET:
        verdict = "retry_reduced"
    else:
        verdict = "retry_full"

    return {
        "name": name,
        "section": section,
        "enabled_attr": _attr(enabled_attr),
        "threshold_attr": _attr(threshold_attr),
        "attempts": attempts,
        "reset_after": reset_after,
        "retries": agent._empty_content_retries,
        "attempt_cost": None if cost is None else str(Decimal(cost)),
        "zero_usage": None if canonical is None else zero_usage,
        "empty_candidate": empty_candidate,
        "expected": {
            "settings": {
                "enabled": settings[0],
                "threshold": str(settings[1]),
            },
            "guard_enabled": enabled,
            "cost_threshold": str(threshold),
            "zero_output": [present, zero],
            "deterministic_empty": deterministic,
            "retry_budget": budget,
            "streak_cost": None if streak is None else str(streak),
            "verdict": verdict,
            "verdict_budget": effective_budget,
        },
    }


def collect() -> dict:
    zero_pair = [
        _attempt(),
        _attempt(),
    ]
    missing_usage_pair = [
        _attempt(usage_present=False, zero_output=False),
        _attempt(usage_present=False, zero_output=False),
    ]
    cases = [
        _case("defaults_absent"),
        _case("non_dict_section", section="nope"),
        _case("section_enabled_false_bool", section={"enabled": False}),
        _case("section_enabled_yaml_string_false", section={"enabled": "false"}),
        _case("section_threshold_number", section={"cost_threshold_usd": 5}),
        _case("section_threshold_string", section={"cost_threshold_usd": "1.50"}),
        _case("section_threshold_garbage", section={"cost_threshold_usd": "banana"}),
        _case(
            "enabled_attr_bool_false",
            enabled_attr=False,
            attempts=zero_pair,
        ),
        _case(
            "enabled_attr_string_not_bool",
            enabled_attr="false",
            attempts=zero_pair,
        ),
        _case(
            "threshold_attr_decimal",
            threshold_attr=Decimal("0.10"),
            attempt_cost=Decimal("0.50"),
        ),
        _case(
            "threshold_attr_nonpositive",
            threshold_attr=Decimal(-1),
            attempt_cost=Decimal("0.20"),
        ),
        _case(
            "threshold_attr_wrong_type",
            threshold_attr="banana",
            attempt_cost=Decimal("0.80"),
        ),
        _case(
            "zero_usage_absent_with_missing_usage_streak",
            zero_usage={},  # empty usage object: prompt_tokens defaults to 0
            attempts=missing_usage_pair,
        ),
        _case(
            "zero_usage_zero_output_streak",
            zero_usage={"output_tokens": 0, "prompt_tokens": 25_900},
            attempts=zero_pair,
        ),
        _case(
            "zero_usage_nonzero_output",
            zero_usage={"output_tokens": 42, "prompt_tokens": 25_900},
            attempts=[
                _attempt(zero_output=False),
                _attempt(zero_output=False),
            ],
        ),
        _case(
            "zero_usage_reasoning_only",
            zero_usage={
                "output_tokens": 0,
                "prompt_tokens": 25_900,
                "reasoning_tokens": 128,
            },
        ),
        _case(
            "single_attempt_never_deterministic",
            zero_usage=_ABSENT,  # canonical usage is None -> fail open
            attempts=[_attempt()],
        ),
        _case(
            "missing_usage_with_observed_generation",
            attempts=[
                _attempt(usage_present=False, zero_output=False, observed_generation=True),
                _attempt(usage_present=False, zero_output=False, observed_generation=True),
            ],
        ),
        _case(
            "mixed_usage_presence",
            attempts=[
                _attempt(),
                _attempt(usage_present=False, zero_output=False),
            ],
        ),
        _case(
            "model_signature_change",
            attempts=[
                _attempt(),
                _attempt(model="other/model"),
            ],
        ),
        _case(
            "finish_reason_change",
            attempts=[
                _attempt(),
                _attempt(finish_reason="length"),
            ],
        ),
        _case(
            "streak_reset_clears_history",
            attempts=[
                _attempt(cost=Decimal("1.00")),
                _attempt(cost=Decimal("1.00")),
                _attempt(cost=Decimal("1.00")),
            ],
            reset_after=2,
        ),
        _case("budget_exhausted_full", retries=3),
        _case(
            "reduced_budget_exhausted",
            attempt_cost=Decimal("0.80"),
            retries=1,
        ),
        _case("not_candidate", empty_candidate=False),
    ]
    return {
        "scope_notes": (
            "pure decisions of agent/empty_response_guard.py (settings, enabled/"
            "threshold fallbacks, _zero_output, record_empty_attempt state fold, "
            "deterministic_empty, empty_retry_budget, streak_cost_usd) plus the "
            "retry/abort gate transcribed from agent/turn_empty_response.py::"
            "_retry_empty; normalize_usage/estimate_usage_cost and all side "
            "effects stay Python-owned; JSON null = absent-or-None"
        ),
        "cases": cases,
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes, {len(data['cases'])} cases)")


if __name__ == "__main__":
    main()
