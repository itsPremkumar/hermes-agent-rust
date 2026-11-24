"""Record deterministic Anthropic thinking-policy decisions from the pinned Python.

Source of truth: ``agent/anthropic_thinking_policy.py`` (all six real defs:
``claude_family_version``, ``model_preserves_prior_thinking``, ``_is_off_anthropic``,
``anthropic_thinking_route``, ``route_replays_prior_thinking`` and
``native_anthropic_preserves_prior_thinking``).

Pure helpers only -- no network, config reads, clock, filesystem or user state.
The endpoint predicates the route table consults live in ``agent.anthropic_endpoints``
(and are already ported separately in ``hermes_providers::endpoint_resolve``); they
are injected as literal booleans here by temporarily rebinding the module-level
names the policy imports. That is what makes each case a closed injected-fact
record the Rust port can evaluate without any URL/env knowledge.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_anthropic_thinking_policy_fixtures.py
"""

from __future__ import annotations

import json
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

from agent import anthropic_thinking_policy as policy

OUT = Path(__file__).resolve().parent / "fixtures" / "anthropic_thinking_policy.json"

# Fact keys recorded for every case. Keep in sync with the Rust `from_value`
# defaults and the freshness allowlist in test_anthropic_thinking_policy_parity.py.
PREDICATE_FACTS = (
    "is_kimi_family_endpoint",
    "is_deepseek_anthropic_endpoint",
    "is_third_party_anthropic_endpoint",
    "is_nous_portal_endpoint",
    "is_claude_platform_endpoint",
    "is_minimax_anthropic_endpoint",
    "model_is_deepseek_thinking",
)
_FACT_KEYS = ("model", "route", *PREDICATE_FACTS)


def _facts(
    name: str,
    model: str | None,
    route: str,
    *,
    kimi: bool = False,
    deepseek: bool = False,
    third_party: bool = False,
    nous: bool = False,
    claude_platform: bool = False,
    minimax: bool = False,
    deepseek_thinking: bool = False,
) -> dict[str, Any]:
    """Build one closed fact record (all keys present, no live objects)."""
    return {
        "name": name,
        "facts": {
            "model": model,
            "route": route,
            "is_kimi_family_endpoint": kimi,
            "is_deepseek_anthropic_endpoint": deepseek,
            "is_third_party_anthropic_endpoint": third_party,
            "is_nous_portal_endpoint": nous,
            "is_claude_platform_endpoint": claude_platform,
            "is_minimax_anthropic_endpoint": minimax,
            "model_is_deepseek_thinking": deepseek_thinking,
        },
    }


# --- deterministic cases ------------------------------------------------------
# The first 16 exercise the model-capability half; the last 9 drive every arm of
# the route table (first match wins) plus the replay verdicts over injected facts.
CASES: list[dict[str, Any]] = [
    _facts("opus-4-5-keeps", "claude-opus-4-5", "native"),
    _facts("opus-4-6-keeps", "claude-opus-4-6", "native"),
    _facts("sonnet-4-5-drops", "claude-sonnet-4-5", "native"),
    _facts("sonnet-4-6-keeps", "claude-sonnet-4-6", "native"),
    _facts("haiku-4-5-drops", "claude-haiku-4-5", "native"),
    _facts("haiku-5-5-keeps", "claude-haiku-5-5", "native"),
    _facts("claude-3-last-turn-only", "claude-3-5-sonnet", "native"),
    _facts("claude3-compact-last-turn-only", "claude3-sonnet", "native"),
    _facts("fable-unknown-keeps", "claude-fable", "native"),
    _facts("mythos-6-keeps", "claude-mythos-6", "native"),
    _facts("snapshot-date-minor-zero", "claude-opus-4-20250514", "native"),
    _facts("underscore-separators", "claude_opus_4_6", "native"),
    _facts("uppercase-id", "CLAUDE-OPUS-4-6", "native"),
    _facts("non-claude-model", "gpt-4o", "native"),
    _facts("null-model", None, "native"),
    _facts("prefixed-model", "anthropic/claude-sonnet-5-5", "native"),
    _facts("kimi-route", "gpt-4o", "kimi", kimi=True),
    _facts("deepseek-direct-route", "deepseek-r1", "deepseek", deepseek=True),
    _facts(
        "deepseek-thinking-off-route",
        "deepseek-r1",
        "deepseek",
        third_party=True,
        deepseek_thinking=True,
    ),
    _facts("native-default-route", "claude-opus-4-6", "native"),
    _facts(
        "native-claude-platform-while-off",
        "claude-opus-4-6",
        "native",
        third_party=True,
        claude_platform=True,
    ),
    _facts(
        "minimax-route-replays",
        "gpt-4o",
        "minimax",
        third_party=True,
        minimax=True,
    ),
    _facts("third-party-fallback", "claude-opus-4-6", "third_party", third_party=True),
    _facts(
        "nous-not-off-native",
        "claude-opus-4-6",
        "native",
        third_party=True,
        nous=True,
    ),
    _facts(
        "deepseek-model-native-no-replay",
        "deepseek-r1",
        "native",
        deepseek_thinking=True,
    ),
]


@contextmanager
def _injected_predicates(facts: dict[str, Any]) -> Iterator[None]:
    """Rebind the imported endpoint predicates to the recorded boolean facts.

    The policy module looks these names up at call time (including inside the
    ``_ROUTE_RULES`` lambdas), so the real route/verdict helpers stay in charge
    of ordering while their inputs are deterministic.
    """
    bindings = {
        "_is_kimi_family_endpoint": "is_kimi_family_endpoint",
        "_is_deepseek_anthropic_endpoint": "is_deepseek_anthropic_endpoint",
        "_is_third_party_anthropic_endpoint": "is_third_party_anthropic_endpoint",
        "_is_nous_portal_endpoint": "is_nous_portal_endpoint",
        "_is_claude_platform_endpoint": "is_claude_platform_endpoint",
        "_is_minimax_anthropic_endpoint": "is_minimax_anthropic_endpoint",
        "_model_name_is_deepseek_thinking": "model_is_deepseek_thinking",
    }
    originals = {name: getattr(policy, name) for name in bindings}
    for name, key in bindings.items():
        value = facts[key]
        setattr(policy, name, lambda *args, _v=value, **kwargs: _v)
    try:
        yield
    finally:
        for name, original in originals.items():
            setattr(policy, name, original)


def _version(raw: tuple[str, tuple[int, int]] | None) -> dict[str, Any] | None:
    if raw is None:
        return None
    family, (major, minor) = raw
    return {"family": family, "major": major, "minor": minor}


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute every output through the REAL policy helpers with injected facts."""
    model = facts["model"]
    with _injected_predicates(facts):
        version = policy.claude_family_version(model)
        preserves = policy.model_preserves_prior_thinking(model)
        off = policy._is_off_anthropic(None)
        route = policy.anthropic_thinking_route(None, model)
        replays = policy.route_replays_prior_thinking(facts["route"], model)
        native = policy.native_anthropic_preserves_prior_thinking(None, model)
    return {
        "claude_family_version": _version(version),
        "model_preserves_prior_thinking": preserves,
        "is_off_anthropic": off,
        "route": route,
        "route_replays_prior_thinking": replays,
        "native_preserves_prior_thinking": native,
    }


def build_cases() -> list[dict[str, Any]]:
    """Rebuild the whole deterministic fixture from the pinned Python."""
    return [{**case, "expected": _expected(case["facts"])} for case in CASES]


def _verify_python_contract() -> None:
    """Pin the real helpers' semantics (a source change must fail the guard)."""
    assert policy.claude_family_version("claude-opus-4-20250514") == ("opus", (4, 0))
    assert policy.claude_family_version("claude-opus-4.1") == ("opus", (4, 1))
    assert policy.claude_family_version("claude-3-5-sonnet") is None
    assert policy.model_preserves_prior_thinking("claude-sonnet-4-5") is False
    assert policy.model_preserves_prior_thinking("claude-sonnet-4-6") is True
    assert policy.model_preserves_prior_thinking("claude-haiku-5-5") is True
    assert policy.model_preserves_prior_thinking("gpt-4o") is False
    assert policy.model_preserves_prior_thinking(None) is False
    assert policy.route_replays_prior_thinking("minimax", "gpt-4o") is True
    assert policy.route_replays_prior_thinking("native", "gpt-4o") is False
    assert tuple(name for name, _ in policy._ROUTE_RULES) == (
        "kimi",
        "deepseek",
        "native",
        "minimax",
    )
    assert set(policy.SIGNED_REPLAY_ROUTES) == {"native", "minimax"}


def main() -> None:
    _verify_python_contract()
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
