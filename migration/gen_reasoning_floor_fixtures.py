"""Record the F3 auxiliary reasoning-floor PURE decisions from pinned Python.

`agent/auxiliary_reasoning_floor.py::with_reasoning_floor` is already ported by
`rust/hermes_providers/src/aux_fallback_recovery.rs` and is deliberately NOT
recorded again here. This generator records the remaining distinct decisions:

* ``_route_key`` — endpoint host:port vs. provider fallback (route gate key);
* ``_is_disabled`` / ``floor_reasoning_config`` — the disabled-config identity
  check and the step up to ``REASONING_FLOOR_EFFORT`` (effort ladder);
* the ``str(value or "").strip().lower() in _DISABLED_EFFORTS`` threshold of
  ``with_reasoning_floor`` (a pure decision, unlike the strip itself);
* ``_catalog_marks_mandatory`` — the OpenRouter/Nous catalog gate;
* ``remember_reasoning_floor`` (the key it writes) and
  ``known_reasoning_floor`` — the learn/mandatory gate composition.

Every impure collaborator is injected: the model catalog lookups return a
recorded dict/None, the warm is a no-op, the remembered-route set is fresh, and
the logger is silenced. No HTTP, clock, env, filesystem, credentials or LLM is
read. This is the fixture source for
``rust/hermes_providers/src/reasoning_floor.rs``.

Run with the pinned test python:
    <test python> migration/gen_reasoning_floor_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_reasoning_floor as arf  # noqa: E402
from hermes_cli import models_reasoning_caps as caps_mod  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "reasoning_floor.json"


@contextmanager
def _catalog(caps):
    """Inject the route catalog's cache-only lookup result and no-op the warm."""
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


def _disabled_effort(value) -> bool:
    """The exact threshold expression used inside the real ``with_reasoning_floor``."""
    return str(value or "").strip().lower() in arf._DISABLED_EFFORTS


def _route_cases() -> list[dict]:
    specs = [
        ("provider_only", "Nous-Portal", None),
        ("host_and_port_override", "nous", "https://API.Example.test:8443/v1"),
        ("userinfo_and_query", None, "https://User:Pass@OpenRouter.AI/v1?x=1"),
        ("schemeless_falls_back", "custom", "openrouter.ai/v1"),
        ("empty_base_url", " PROVIDER ", ""),
    ]
    return [
        {
            "name": name,
            "facts": {"provider": provider, "base_url": base_url},
            "expected": {"key": arf._route_key(provider, base_url)},
        }
        for name, provider, base_url in specs
    ]


def _config_cases() -> list[dict]:
    specs = [
        ("disabled_false", {"enabled": False}),
        ("disabled_drops_extra_keys", {"enabled": False, "effort": "high", "note": "x"}),
        ("enabled_true", {"enabled": True, "effort": "high"}),
        ("non_object", "not-a-dict"),
    ]
    return [
        {
            "name": name,
            "facts": {"config": config},
            "expected": {
                "is_disabled": arf._is_disabled(config),
                "floored": arf.floor_reasoning_config(config),
            },
        }
        for name, config in specs
    ]


def _threshold_cases() -> list[dict]:
    specs = ["none", " OFF ", "Disabled", "0", "low"]
    return [
        {
            "name": f"effort_{value.strip().lower() or 'low'}",
            "facts": {"effort": value},
            "expected": {"disabled": _disabled_effort(value)},
        }
        for value in specs
    ]


def _catalog_cases() -> list[dict]:
    specs = [
        ("openrouter_provider", "openrouter", None, "m", {"mandatory": True}),
        ("openrouter_subdomain", None, "https://api.openrouter.ai/v1", "m", {"mandatory": True}),
        ("nous_not_mandatory", "Nous", None, "m", {"mandatory": False}),
        ("unknown_provider_gate", "openai", None, "m", {"mandatory": True}),
        ("caps_missing", "openrouter", None, "m", None),
    ]
    cases = []
    for name, provider, base_url, model, caps in specs:
        with _catalog(caps):
            mandatory = arf._catalog_marks_mandatory(provider, base_url, model)
        cases.append({
            "name": name,
            "facts": {"provider": provider, "base_url": base_url, "model": model, "caps": caps},
            "expected": {"mandatory": mandatory},
        })
    return cases


def _known_cases() -> list[dict]:
    specs = [
        # name, config, provider, base_url, model, learned, caps
        ("not_disabled_short_circuit", {"enabled": True}, "openrouter", None, "m", True,
         {"mandatory": True}),
        ("learned_floor", {"enabled": False}, None, "https://openrouter.ai/v1", "m", True, None),
        ("catalog_mandatory", {"enabled": False}, "nous", None, "m", False,
         {"mandatory": True}),
        ("unknown_not_floored", {"enabled": False}, "openai", None, "m", False,
         {"mandatory": True}),
        ("learned_beats_catalog", {"enabled": False}, "openrouter", None, "m", True,
         {"mandatory": False}),
        ("floor_drops_extra_keys", {"enabled": False, "effort": "high", "note": "x"},
         "nous-portal", None, None, True, None),
    ]
    cases = []
    for name, config, provider, base_url, model, learned, caps in specs:
        with ExitStack() as stack:
            stack.enter_context(patch.object(arf, "_FLOORED_ROUTES", set()))
            stack.enter_context(_catalog(caps))
            stack.enter_context(patch.object(arf.logger, "info"))
            if learned:
                # The real writer of the remembered-route set.
                arf.remember_reasoning_floor(
                    provider, base_url, {"model": model}, RuntimeError("prior 400")
                )
            result = arf.known_reasoning_floor(config, provider, base_url, model, task="titling")
            if not arf._is_disabled(config):
                verdict = "not_disabled"
            elif learned:
                verdict = "learned_floor"
            else:
                verdict = "catalog_mandatory" if arf._catalog_marks_mandatory(
                    provider, base_url, model
                ) else "not_known"
        cases.append({
            "name": name,
            "facts": {
                "reasoning_config": config,
                "provider": provider,
                "base_url": base_url,
                "model": model,
                "floor_learned": learned,
                "caps": caps,
            },
            "expected": {"verdict": verdict, "config": result},
        })
    return cases


def main() -> None:
    fixtures = {
        "route_key": _route_cases(),
        "config": _config_cases(),
        "effort_threshold": _threshold_cases(),
        "catalog": _catalog_cases(),
        "known": _known_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixtures, indent=2, ensure_ascii=False, sort_keys=True) + "\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
