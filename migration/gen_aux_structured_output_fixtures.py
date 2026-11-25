"""Record deterministic F4 auxiliary structured-output PURE decisions from pinned Python.

Source of truth: ``agent/auxiliary_structured_output.py``. Every case *executes*
the real helpers below on injected facts only; nothing in this generator touches
a provider registry, an LLM, the process memo persistently, config, env, clock,
filesystem, network or real credentials:

  * ``_route_key`` (`:42-45`) — endpoint netloc, else the provider name.
  * ``_response_format_type`` (`:48-53`) — extra-body format type with top-level
    fallback.
  * ``is_capability_rejection`` (`:71-77`) — capability vs schema rejection.
  * ``remember_structured_output_rejection`` (`:80-87`) — its memo-write
    *decision*; the ``_REJECTED_ROUTES`` set is pinned to injected rows and
    restored afterwards.
  * ``without_unsupported_response_format`` (`:90-111`) — its drop decision;
    ``_profile_unsupported_formats`` (impure: provider registry import + URL
    inference) is patched to the injected format list, and the log call is
    patched to a no-op.
  * ``_without_structured_output_format`` (`:114-127`) — the strip result.

Set-derived ordering (the ``_REJECTED_ROUTES`` memo) is normalized with
``sorted()`` in every recorded fact, so regeneration is byte-stable.

Rust replay: ``rust/hermes_core/tests/aux_structured_output_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_aux_structured_output_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_structured_output as aux  # noqa: E402
from agent.auxiliary_structured_output import (  # noqa: E402
    _CAPABILITY_REJECTION_MARKERS,
    _response_format_type,
    _route_key,
    _without_structured_output_format,
    is_capability_rejection,
    remember_structured_output_rejection,
    without_unsupported_response_format,
)

OUT = _REPO / "migration" / "fixtures" / "aux_structured_output.json"

# Freshness fact-shape allowlists. Every recorded case must carry exactly these
# keys — no missing fact and no extra fact. sorted() normalizes any set-derived
# iteration order before comparison.
FACT_KEYS = (
    "base_url",
    "error",
    "extra_body",
    "kwargs",
    "model",
    "profile_unsupported_formats",
    "provider",
    "rejected_kwargs",
    "rejected_routes",
    "task",
)
EXPECTED_KEYS = (
    "capability_rejection",
    "drop_response_format",
    "output",
    "remember_triple",
    "response_format_type",
    "route_key",
    "stripped_kwargs",
)


def _check_shape(name: str, record: dict[str, Any]) -> None:
    """Guard the recorded fact/expected shapes against the allowlists."""
    for label, allowlist in (("facts", FACT_KEYS), ("expected", EXPECTED_KEYS)):
        actual = sorted(record[label])
        assert actual == sorted(allowlist), f"{name}: {label} keys {actual} != {sorted(allowlist)}"


def _facts(
    *,
    provider: str | None = None,
    base_url: str | None = None,
    model: str | None = None,
    task: str | None = "fixture",
    error: str = "",
    profile_unsupported_formats: tuple[str, ...] = (),
    rejected_routes: tuple[tuple[str, str, str], ...] = (),
    extra_body: dict[str, Any] | None = None,
    rejected_kwargs: dict[str, Any] | None = None,
    kwargs: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """One complete injected-fact bundle; cases override only what they exercise."""
    # ``_REJECTED_ROUTES`` is a set in Python: sort before recording so the
    # fixture is deterministic regardless of set iteration order.
    normalized_routes = [list(row) for row in sorted(rejected_routes)]
    return {
        "provider": provider,
        "base_url": base_url,
        "model": model,
        "task": task,
        "error": error,
        "profile_unsupported_formats": list(profile_unsupported_formats),
        "rejected_routes": normalized_routes,
        "extra_body": {} if extra_body is None else extra_body,
        "rejected_kwargs": {"model": model or "m"} if rejected_kwargs is None else rejected_kwargs,
        "kwargs": {"model": model or "m"} if kwargs is None else kwargs,
    }


def python_expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Derive every expected field from the real pinned helpers over injected facts."""
    extra = facts["extra_body"]
    route = _route_key(facts["provider"], facts["base_url"])
    fmt_type = _response_format_type(facts["rejected_kwargs"])
    capability = is_capability_rejection(Exception(facts["error"]))

    # `remember_structured_output_rejection` writes a module-global set: run the
    # real function against an injected, isolated set and read back what it added.
    memo: set[tuple[str, str, str]] = set()
    remember_triple: list[str] | None = None
    saved_memo = aux._REJECTED_ROUTES
    try:
        aux._REJECTED_ROUTES = memo
        remember_structured_output_rejection(
            facts["provider"], facts["base_url"], facts["rejected_kwargs"], Exception(facts["error"])
        )
        if memo:
            added = next(iter(memo))
            assert len(memo) == 1
            remember_triple = list(added)
    finally:
        aux._REJECTED_ROUTES = saved_memo

    # `without_unsupported_response_format` reads the impure provider registry
    # and the same global memo: both are pinned to injected values.
    saved_memo = aux._REJECTED_ROUTES
    try:
        aux._REJECTED_ROUTES = {tuple(row) for row in facts["rejected_routes"]}
        with patch.object(
            aux,
            "_profile_unsupported_formats",
            return_value=tuple(facts["profile_unsupported_formats"]),
        ), patch.object(aux.logger, "info"):
            output = without_unsupported_response_format(
                extra,
                facts["provider"],
                facts["base_url"],
                facts["model"],
                task=facts["task"],
            )
    finally:
        aux._REJECTED_ROUTES = saved_memo

    stripped = _without_structured_output_format(facts["kwargs"])
    return {
        "route_key": route,
        "response_format_type": fmt_type,
        "capability_rejection": capability,
        "remember_triple": remember_triple,
        "drop_response_format": output != extra,
        "output": output,
        "stripped_kwargs": stripped,
    }


def _case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    record = {"name": name, "facts": facts, "expected": python_expected(facts)}
    _check_shape(name, record)
    return record


def _fmt_type(kind: str) -> dict[str, Any]:
    return {"type": kind}


def build_cases() -> list[dict[str, Any]]:
    """25 deterministic cases spanning every real helper's decision paths."""
    return [
        _case("clean_no_route", _facts(provider="openai", model="gpt-4o")),
        _case(
            "capability_unavailable",
            _facts(provider="openai", model="gpt", error="This response_format type is unavailable now"),
        ),
        _case(
            "capability_unsupported_parameter",
            _facts(provider="openai", model="gpt", error="unsupported_parameter: response_format"),
        ),
        _case(
            "capability_doesnt_support",
            _facts(provider="openai", model="gpt", error="json_schema doesn't support this route"),
        ),
        _case(
            "capability_extra_inputs",
            _facts(provider="openai", model="gpt", error="extra inputs are not permitted: response_format"),
        ),
        _case(
            "schema_validation_400",
            _facts(
                provider="openai",
                model="gpt",
                error="Invalid schema for response_format 'json_schema': additionalProperties must be false",
            ),
        ),
        _case(
            "invalid_schema_beats_capability",
            _facts(provider="openai", model="gpt", error="invalid schema: unsupported parameter"),
        ),
        _case(
            "route_netloc_with_port_and_case",
            _facts(provider="custom", base_url="HTTP://API.DeepSeek.COM:443/v1", model="m"),
        ),
        _case("route_provider_whitespace_case", _facts(provider="  OPENAI  ", model="gpt")),
        _case(
            "route_userinfo_lowercased",
            _facts(provider="custom", base_url="https://USER:PASS@Host:99/v1", model="m"),
        ),
        _case(
            "profile_unsupported_drop",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                profile_unsupported_formats=("json_schema",),
                extra_body={"response_format": _fmt_type("json_schema"), "temperature": 0.2},
            ),
        ),
        _case(
            "profile_allows_json_object",
            _facts(
                provider="deepseek",
                model="deepseek-chat",
                profile_unsupported_formats=("json_schema",),
                extra_body={"response_format": _fmt_type("json_object"), "temperature": 0.2},
            ),
        ),
        _case(
            "memo_hit_drop",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                rejected_routes=(("api.deepseek.com", "deepseek-chat", "json_schema"),),
                extra_body={"response_format": _fmt_type("json_schema")},
            ),
        ),
        _case(
            "memo_model_mismatch_keeps",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="other-model",
                rejected_routes=(("api.deepseek.com", "deepseek-chat", "json_schema"),),
                extra_body={"response_format": _fmt_type("json_schema")},
            ),
        ),
        _case(
            "memo_route_mismatch_keeps",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                rejected_routes=(("other.host", "deepseek-chat", "json_schema"),),
                extra_body={"response_format": _fmt_type("json_schema")},
            ),
        ),
        _case(
            "rf_type_extra_body_precedence",
            _facts(
                provider="custom",
                model="m",
                rejected_kwargs={
                    "model": "m",
                    "extra_body": {"response_format": _fmt_type("json_object")},
                    "response_format": _fmt_type("json_schema"),
                },
            ),
        ),
        _case(
            "rf_type_top_level_fallback",
            _facts(
                provider="custom",
                model="m",
                rejected_kwargs={"model": "m", "response_format": _fmt_type("json_schema")},
            ),
        ),
        _case(
            "rf_type_null_extra_falls_through",
            _facts(
                provider="custom",
                model="m",
                rejected_kwargs={
                    "model": "m",
                    "extra_body": {"response_format": None},
                    "response_format": _fmt_type("json_object"),
                },
            ),
        ),
        _case(
            "rf_type_non_dict_is_none",
            _facts(
                provider="custom",
                model="m",
                rejected_kwargs={"model": "m", "extra_body": {"response_format": "json_schema"}},
            ),
        ),
        _case(
            "remember_capability_adds_triple",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                error="response_format is an unsupported parameter",
                rejected_kwargs={
                    "model": "deepseek-chat",
                    "extra_body": {"response_format": _fmt_type("json_schema")},
                },
                extra_body={"response_format": _fmt_type("json_schema")},
            ),
        ),
        _case(
            "remember_schema_adds_nothing",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                error="Invalid schema for response_format 'json_schema'",
                rejected_kwargs={
                    "model": "deepseek-chat",
                    "extra_body": {"response_format": _fmt_type("json_schema")},
                },
                extra_body={"response_format": _fmt_type("json_schema")},
            ),
        ),
        _case(
            "remember_no_format_type_adds_nothing",
            _facts(
                provider="custom",
                model="m",
                error="unavailable",
                rejected_kwargs={"model": "m", "extra_body": {"response_format": _fmt_type("")}},
            ),
        ),
        _case(
            "strip_top_and_extra_body",
            _facts(
                provider="openai",
                model="gpt",
                kwargs={
                    "model": "gpt",
                    "max_tokens": 64,
                    "response_format": _fmt_type("json_schema"),
                    "extra_body": {"response_format": _fmt_type("json_schema"), "temperature": 0.1},
                },
            ),
        ),
        _case(
            "strip_drops_empty_extra_body",
            _facts(
                provider="openai",
                model="gpt",
                kwargs={"model": "gpt", "extra_body": {"response_format": _fmt_type("json_schema")}},
            ),
        ),
        _case(
            "strip_noop_null_top",
            _facts(provider="openai", model="gpt", kwargs={"model": "gpt", "stream": True, "response_format": None}),
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    assert len(_CAPABILITY_REJECTION_MARKERS) == 10
    assert is_capability_rejection(Exception("response_format unavailable")) is True
    assert is_capability_rejection(Exception("Invalid schema for response_format 'json_schema'")) is False
    assert is_capability_rejection(Exception("invalid schema, unsupported parameter")) is False
    assert _route_key("custom", "http://api.deepseek.com:443/v1") == "api.deepseek.com:443"
    assert _route_key("custom", "api.deepseek.com/v1") == "custom"
    assert _route_key("  OPENAI ", None) == "openai"
    assert _without_structured_output_format({"response_format": None, "model": "m"}) is None


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    assert len({case["name"] for case in cases}) == len(cases)
    return {
        "schema": "hermes-auxiliary-structured-output-v1",
        "partial": (
            "pure decisions only: no LLM, clock, env, filesystem, network, "
            "provider registry lookup or persistent process-memo write"
        ),
        "source": (
            "agent.auxiliary_structured_output.py::_route_key + _response_format_type + "
            "is_capability_rejection + remember_structured_output_rejection + "
            "without_unsupported_response_format + _without_structured_output_format"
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
