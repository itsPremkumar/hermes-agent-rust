"""Record deterministic F4 auxiliary reasoning-floor PURE decisions from pinned Python.

Source of truth: ``agent/auxiliary_reasoning_floor.py``. Every case *executes* the
real helpers below on injected facts only; nothing in this generator touches an
LLM, the process clock, a real env var, config, the filesystem, network or real
credentials:

  * ``_route_key`` (:33-36) — endpoint netloc, else the provider name.
  * ``_is_disabled`` (:39-40) / ``floor_reasoning_config`` (:43-47) — the identity
    check (integer ``0`` is NOT the boolean ``False``) and the step up to
    ``REASONING_FLOOR_EFFORT``.
  * ``with_reasoning_floor`` (:50-71) — the three thinking-OFF wire encodings
    (top-level ``reasoning_effort``, private ``_reasoning_config`` and
    ``extra_body.reasoning``) lifted to the floor; ``None`` when nothing changed.
  * ``remember_reasoning_floor`` (:74-79) — its memo-write *decision*, the
    ``(route, model)`` pair; ``_FLOORED_ROUTES`` is injected and isolated.
  * ``_catalog_marks_mandatory`` (:85-106) — the OpenRouter/Nous catalog gate;
    the cache-only ``lookup(model)`` result is injected and the background warm
    is a no-op.
  * ``known_reasoning_floor`` (:109-126) — the learn/mandatory gate composition;
    the logger is silenced and ``task`` is log-only.

Set-derived ordering (``_FLOORED_ROUTES``) is normalized with ``sorted()`` in
every recorded fact, so regeneration is byte-stable regardless of Python's set
iteration order.

OVERLAP NOTE: this is the same Python surface partly ported already by
``hermes_providers::reasoning_floor`` and
``hermes_providers::aux_fallback_recovery::with_reasoning_floor``. This fixture
is the self-contained ``hermes_core`` replay of all seven defs together.

Rust replay: ``rust/hermes_core/tests/aux_reasoning_floor_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_aux_reasoning_floor_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_reasoning_floor as arf  # noqa: E402
from hermes_cli import models_reasoning_caps as caps_mod  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_reasoning_floor.json"

# Freshness fact-shape allowlists. Every recorded case must carry exactly these
# keys — no missing fact and no extra fact. sorted() normalizes any set-derived
# iteration order before comparison.
FACT_KEYS = (
    "base_url",
    "catalog_caps",
    "floor_routes",
    "kwargs",
    "model",
    "provider",
    "reasoning_config",
    "rejected_kwargs",
    "task",
)
EXPECTED_KEYS = (
    "catalog_mandatory",
    "floored_config",
    "is_disabled",
    "known_floor",
    "remember_pair",
    "route_key",
    "with_floor",
)


def _check_shape(name: str, record: dict[str, Any]) -> None:
    """Guard the recorded fact/expected shapes against the allowlists."""
    for label, allowlist in (("facts", FACT_KEYS), ("expected", EXPECTED_KEYS)):
        actual = sorted(record[label])
        assert actual == sorted(allowlist), f"{name}: {label} keys {actual} != {sorted(allowlist)}"


@contextmanager
def _catalog(caps: Any):
    """Inject the route catalog's cache-only lookup result; no-op the warm."""
    with ExitStack() as stack:
        for name in (
            "openrouter_model_reasoning_capabilities",
            "nous_model_reasoning_capabilities",
        ):
            stack.enter_context(patch.object(caps_mod, name, lambda model, **kw: caps))
        for name in (
            "warm_openrouter_reasoning_caps_async",
            "warm_nous_reasoning_caps_async",
        ):
            stack.enter_context(patch.object(caps_mod, name, lambda: None))
        yield


def _facts(
    *,
    provider: str | None = None,
    base_url: str | None = None,
    model: str | None = None,
    task: str | None = "fixture",
    reasoning_config: Any = None,
    kwargs: dict[str, Any] | None = None,
    rejected_kwargs: dict[str, Any] | None = None,
    floor_routes: tuple[tuple[str, str], ...] = (),
    catalog_caps: Any = None,
) -> dict[str, Any]:
    """One complete injected-fact bundle; cases override only what they exercise."""
    # ``_FLOORED_ROUTES`` is a Python set: sort before recording so the fixture
    # is deterministic regardless of set iteration order.
    return {
        "provider": provider,
        "base_url": base_url,
        "model": model,
        "task": task,
        "reasoning_config": reasoning_config,
        "kwargs": {} if kwargs is None else kwargs,
        "rejected_kwargs": {"model": model or "m"} if rejected_kwargs is None else rejected_kwargs,
        "floor_routes": [list(row) for row in sorted(floor_routes)],
        "catalog_caps": catalog_caps,
    }


def python_expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Derive every expected field from the real pinned helpers over injected facts."""
    provider, base_url, model = facts["provider"], facts["base_url"], facts["model"]
    config = facts["reasoning_config"]

    route = arf._route_key(provider, base_url)
    disabled = arf._is_disabled(config)
    floored = arf.floor_reasoning_config(config)
    with_floor = arf.with_reasoning_floor(facts["kwargs"])

    # The real memo writer, run against an isolated set; read back the pair it
    # adds (a set-derived value, normalized by sorted()).
    memo: set[tuple[str, str]] = set()
    saved = arf._FLOORED_ROUTES
    try:
        arf._FLOORED_ROUTES = memo
        arf.remember_reasoning_floor(
            provider, base_url, facts["rejected_kwargs"], RuntimeError("prior 400")
        )
    finally:
        arf._FLOORED_ROUTES = saved
    remember_pair = list(sorted(memo)[0]) if memo else None

    # The composition gate: inject the learned set and catalog result, silence
    # the log line (log-only, no verdict effect).
    with ExitStack() as stack:
        stack.enter_context(
            patch.object(arf, "_FLOORED_ROUTES", {tuple(row) for row in facts["floor_routes"]})
        )
        stack.enter_context(_catalog(facts["catalog_caps"]))
        stack.enter_context(patch.object(arf.logger, "info"))
        known = arf.known_reasoning_floor(config, provider, base_url, model, task=facts["task"])
        mandatory = arf._catalog_marks_mandatory(provider, base_url, model)

    return {
        "route_key": route,
        "is_disabled": disabled,
        "floored_config": floored,
        "with_floor": with_floor,
        "remember_pair": remember_pair,
        "catalog_mandatory": mandatory,
        "known_floor": known,
    }


def _case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    record = {"name": name, "facts": facts, "expected": python_expected(facts)}
    _check_shape(name, record)
    return record


def build_cases() -> list[dict[str, Any]]:
    """24 deterministic cases spanning every real helper's decision paths."""
    return [
        # Route key: host:port wins over provider; schemeless URLs fall back.
        _case(
            "route_provider_only",
            _facts(provider=" Nous-Portal ", model="m", reasoning_config={"enabled": True}),
        ),
        _case(
            "route_host_port_override",
            _facts(
                provider="nous",
                base_url="https://API.Example.test:8443/v1",
                model="m",
                reasoning_config={"enabled": True},
            ),
        ),
        _case(
            "route_schemeless_fallback",
            _facts(provider="custom", base_url="openrouter.ai/v1", model="m"),
        ),
        # Config identity + step-up: only the boolean False is disabled.
        _case(
            "config_disabled_false",
            _facts(
                model="gpt",
                reasoning_config={"enabled": False},
                kwargs={"model": "gpt", "reasoning_effort": "none", "max_tokens": 64},
            ),
        ),
        _case(
            "config_disabled_drops_extra_keys",
            _facts(reasoning_config={"enabled": False, "effort": "high", "note": "x"}),
        ),
        _case(
            "config_enabled_true",
            _facts(reasoning_config={"enabled": True, "effort": "high"}),
        ),
        _case("config_non_object", _facts(reasoning_config="not-a-dict")),
        _case("config_int_zero_not_disabled", _facts(reasoning_config=0)),
        # The disabled-effort threshold inside with_reasoning_floor.
        _case("effort_none", _facts(kwargs={"reasoning_effort": "none", "model": "m"})),
        _case(
            "effort_mixed_case_spaces",
            _facts(kwargs={"reasoning_effort": " DiSaBlEd ", "model": "m"}),
        ),
        _case("effort_low_not_disabled", _facts(kwargs={"reasoning_effort": "low", "model": "m"})),
        # The other two thinking-OFF encodings and the no-change short circuit.
        _case(
            "with_floor_private_config",
            _facts(
                kwargs={"_reasoning_config": {"enabled": False, "effort": "high"}, "model": "m"}
            ),
        ),
        _case(
            "with_floor_extra_body_disabled",
            _facts(
                kwargs={
                    "extra_body": {"reasoning": {"enabled": False}, "temperature": 0.1},
                    "model": "m",
                }
            ),
        ),
        _case(
            "with_floor_extra_body_effort_zero",
            _facts(
                kwargs={
                    "extra_body": {"reasoning": {"enabled": True, "effort": 0}},
                    "model": "m",
                }
            ),
        ),
        _case(
            "with_floor_no_change",
            _facts(
                kwargs={
                    "model": "m",
                    "reasoning_effort": "low",
                    "_reasoning_config": {"enabled": True},
                    "extra_body": {"reasoning": {"enabled": True, "effort": "high"}},
                }
            ),
        ),
        # The catalog gate: OpenRouter (provider or subdomain), Nous, unknowns.
        _case(
            "catalog_openrouter_provider",
            _facts(provider="openrouter", model="m", catalog_caps={"mandatory": True}),
        ),
        _case(
            "catalog_openrouter_subdomain",
            _facts(
                provider="custom",
                base_url="https://api.openrouter.ai/v1",
                model="m",
                catalog_caps={"mandatory": True},
            ),
        ),
        _case(
            "catalog_nous_not_mandatory",
            _facts(provider="Nous", model="m", catalog_caps={"mandatory": False}),
        ),
        _case(
            "catalog_unknown_provider",
            _facts(provider="openai", model="m", catalog_caps={"mandatory": True}),
        ),
        # known_reasoning_floor composition (learned set + catalog + short circuit).
        _case(
            "known_not_disabled",
            _facts(
                provider="openrouter",
                model="m",
                reasoning_config={"enabled": True},
                floor_routes=(("openrouter", "m"),),
                catalog_caps={"mandatory": True},
            ),
        ),
        _case(
            "known_learned",
            _facts(
                provider="custom",
                base_url="https://openrouter.ai/v1",
                model="m",
                reasoning_config={"enabled": False, "effort": "high"},
                floor_routes=(("openrouter.ai", "m"),),
            ),
        ),
        _case(
            "known_catalog_mandatory",
            _facts(
                provider="nous",
                model="m",
                reasoning_config={"enabled": False},
                catalog_caps={"mandatory": True},
            ),
        ),
        _case(
            "known_unknown",
            _facts(
                provider="openai",
                model="m",
                reasoning_config={"enabled": False},
                catalog_caps={"mandatory": True},
            ),
        ),
        _case(
            "known_floor_drops_extra_keys",
            _facts(
                provider="nous-portal",
                model=None,
                reasoning_config={"enabled": False, "effort": "high", "note": "x"},
                rejected_kwargs={"model": ""},
                floor_routes=(("nous-portal", ""),),
            ),
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper constants the Rust port relies on (drift fails generation)."""
    assert arf.REASONING_FLOOR_EFFORT == "low"
    assert arf._DISABLED_EFFORTS == {"none", "off", "disabled", "false", "0"}
    assert arf._NOUS_PROVIDERS == {"nous", "nous-portal", "nousresearch"}
    assert arf._route_key("custom", "https://API.Example.test:8443/v1") == "api.example.test:8443"
    assert arf._route_key("custom", "openrouter.ai/v1") == "custom"
    assert arf._route_key("  OPENAI ", None) == "openai"
    assert arf._is_disabled({"enabled": 0}) is False
    assert arf.floor_reasoning_config({"enabled": False}) == {"enabled": True, "effort": "low"}


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    assert len({case["name"] for case in cases}) == len(cases)
    return {
        "schema": "hermes-auxiliary-reasoning-floor-v1",
        "partial": (
            "pure decisions only: no LLM, clock, env, filesystem, network, "
            "config, catalog warm or persistent process-memo write"
        ),
        "source": (
            "agent.auxiliary_reasoning_floor.py::_route_key + _is_disabled + "
            "floor_reasoning_config + with_reasoning_floor + remember_reasoning_floor + "
            "_catalog_marks_mandatory + known_reasoning_floor"
        ),
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
