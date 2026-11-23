"""Record the F8 auxiliary structured-output PURE contract from pinned Python.

This is a **read-only** generator: it imports the real helpers from
``agent.auxiliary_structured_output`` and calls them on injected facts only. No
LLM, clock, env read, filesystem, network or process-global memo write is made:

* ``is_capability_rejection`` and ``_without_structured_output_format`` are pure
  and are called directly;
* ``without_unsupported_response_format`` reads the impure
  ``_profile_unsupported_formats`` (it imports the provider registry) and the
  module-global ``_REJECTED_ROUTES`` set, so both are pinned with
  ``unittest.mock.patch`` / save-restore to the injected facts before the real
  function runs. The memo is *never* left mutated.

``_route_key`` and ``_response_format_type`` are called directly for the
recorded route key / format type. Rust port:
``rust/hermes_backend/src/structured_output.rs``; replay:
``rust/hermes_backend/tests/structured_output_parity.rs``; freshness guard:
``migration/test_structured_output_parity.py``.

Run with the pinned test python:
    <test python> migration/gen_structured_output_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest import mock

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_structured_output as aux  # noqa: E402
from agent.auxiliary_structured_output import (  # noqa: E402
    _CAPABILITY_REJECTION_MARKERS,
    _response_format_type,
    _route_key,
    _without_structured_output_format,
    is_capability_rejection,
    without_unsupported_response_format,
)

OUT = _REPO / "migration" / "fixtures" / "structured_output.json"

Cases = list[dict[str, Any]]


def _facts(
    *,
    provider: str | None = None,
    base_url: str | None = None,
    model: str | None = None,
    error: str = "",
    unsupported_formats: tuple[str, ...] = (),
    rejected_routes: tuple[tuple[str, str, str], ...] = (),
    extra_body_present: bool = False,
    extra_body_has_response_format: bool = False,
    extra_body_format_type: str | None = None,
    extra_body_keys: tuple[str, ...] = (),
    top_level_response_format_non_null: bool = False,
    kwargs_keys: tuple[str, ...] = ("model",),
) -> dict[str, Any]:
    """A complete injected-fact bundle; cases override only what they exercise."""
    if not extra_body_present:
        assert not extra_body_has_response_format and not extra_body_keys
    return {
        "provider": provider,
        "base_url": base_url,
        "model": model,
        "error": error,
        "unsupported_formats": list(unsupported_formats),
        "rejected_routes": [list(row) for row in rejected_routes],
        "extra_body_present": extra_body_present,
        "extra_body_has_response_format": extra_body_has_response_format,
        "extra_body_format_type": extra_body_format_type,
        "extra_body_keys": list(extra_body_keys),
        "top_level_response_format_non_null": top_level_response_format_non_null,
        "kwargs_keys": list(kwargs_keys),
    }


def _extra_body(facts: dict[str, Any]) -> dict[str, Any]:
    extra: dict[str, Any] = {}
    if facts["extra_body_has_response_format"]:
        extra["response_format"] = {"type": facts["extra_body_format_type"]}
    for key in facts["extra_body_keys"]:
        extra[key] = f"v-{key}"
    return extra


def _kwargs(facts: dict[str, Any]) -> dict[str, Any]:
    kwargs: dict[str, Any] = {
        key: (facts["model"] if key == "model" else f"v-{key}")
        for key in facts["kwargs_keys"]
    }
    if facts["top_level_response_format_non_null"]:
        kwargs["response_format"] = {"type": "json_schema"}
    if facts["extra_body_present"]:
        kwargs["extra_body"] = _extra_body(facts)
    return kwargs


def python_structure(facts: dict[str, Any]) -> str:
    """Real ``is_capability_rejection`` -> verdict name."""
    return (
        "capability_rejection"
        if is_capability_rejection(Exception(facts["error"]))
        else "schema_rejection"
    )


def python_validate(facts: dict[str, Any]) -> dict[str, Any]:
    """Real ``without_unsupported_response_format`` decision over injected facts."""
    extra = _extra_body(facts)
    saved_memo = aux._REJECTED_ROUTES
    try:
        aux._REJECTED_ROUTES = {tuple(row) for row in facts["rejected_routes"]}
        with mock.patch.object(
            aux,
            "_profile_unsupported_formats",
            return_value=tuple(facts["unsupported_formats"]),
        ):
            result = without_unsupported_response_format(
                extra, facts["provider"], facts["base_url"], facts["model"], task="fixture"
            )
    finally:
        aux._REJECTED_ROUTES = saved_memo
    return {
        "route_key": _route_key(facts["provider"], facts["base_url"]),
        "format_type": _response_format_type({"extra_body": extra}),
        "drop_format": result != extra,
    }


def python_strip(facts: dict[str, Any]) -> dict[str, Any]:
    """Real ``_without_structured_output_format`` outcome (``None`` -> changed=False)."""
    kwargs = _kwargs(facts)
    result = _without_structured_output_format(kwargs)
    if result is None:
        return {
            "changed": False,
            "top_level_removed": False,
            "extra_body_removed": False,
            "extra_body_kept": facts["extra_body_present"],
            # `extra_body` is recorded separately via the two fields below, so it
            # is excluded here just as it is in the "changed" branch above.
            "remaining_kwargs_keys": [key for key in kwargs if key != "extra_body"],
            "remaining_extra_body_keys": list(kwargs.get("extra_body", {})),
        }
    extra = result.get("extra_body")
    return {
        "changed": True,
        "top_level_removed": "response_format" not in result
        and facts["top_level_response_format_non_null"],
        "extra_body_removed": facts["extra_body_has_response_format"]
        and (not isinstance(extra, dict) or "response_format" not in extra),
        "extra_body_kept": isinstance(extra, dict),
        "remaining_kwargs_keys": [key for key in result if key != "extra_body"],
        "remaining_extra_body_keys": list(extra) if isinstance(extra, dict) else [],
    }


def _case(case_id: str, facts: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": case_id,
        "facts": facts,
        "expected": {
            "structure_verdict": python_structure(facts),
            "validate": python_validate(facts),
            "strip": python_strip(facts),
        },
    }


def build_cases() -> Cases:
    """22 deterministic cases spanning verdicts, validation and stripping."""
    return [
        _case("clean_no_format", _facts(provider="openai", model="gpt-4o")),
        _case(
            "capability_unavailable",
            _facts(error="This response_format type is unavailable now"),
        ),
        _case(
            "capability_unsupported_parameter",
            _facts(error="unsupported_parameter: response_format"),
        ),
        _case(
            "capability_doesnt_support",
            _facts(error="Response format json_schema doesn't support this route"),
        ),
        _case(
            "capability_extra_inputs",
            _facts(error="extra inputs are not permitted: response_format"),
        ),
        _case(
            "schema_validation_400",
            _facts(
                error=(
                    "Invalid schema for response_format 'json_schema': "
                    "additionalProperties must be false"
                )
            ),
        ),
        _case(
            "invalid_schema_beats_capability_marker",
            _facts(error="invalid schema: response_format is an unsupported parameter"),
        ),
        _case("empty_error_is_schema", _facts(error="")),
        _case(
            "profile_unsupported_drop",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                unsupported_formats=("json_schema",),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
                extra_body_keys=("temperature",),
            ),
        ),
        _case(
            "profile_allows_json_object",
            _facts(
                provider="deepseek",
                model="deepseek-chat",
                unsupported_formats=("json_schema",),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_object",
                extra_body_keys=("temperature",),
            ),
        ),
        _case(
            "memo_hit",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                rejected_routes=(("api.deepseek.com", "deepseek-chat", "json_schema"),),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
            ),
        ),
        _case(
            "memo_model_mismatch",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="other-model",
                rejected_routes=(("api.deepseek.com", "deepseek-chat", "json_schema"),),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
            ),
        ),
        _case(
            "memo_route_mismatch",
            _facts(
                provider="custom",
                base_url="http://api.deepseek.com/v1",
                model="deepseek-chat",
                rejected_routes=(("other.host", "deepseek-chat", "json_schema"),),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
            ),
        ),
        _case(
            "no_scheme_uses_provider_name",
            _facts(
                provider="custom",
                base_url="api.deepseek.com/v1",
                model="m",
                rejected_routes=(("custom", "m", "json_schema"),),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
            ),
        ),
        _case(
            "port_is_part_of_route",
            _facts(
                provider="custom",
                base_url="http://localhost:8080/v1",
                model="local",
                rejected_routes=(("localhost:8080", "local", "json_schema"),),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
            ),
        ),
        _case(
            "provider_whitespace_and_case",
            _facts(
                provider=" OPENAI ",
                model="gpt",
                unsupported_formats=("json_schema",),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
            ),
        ),
        _case(
            "extra_body_without_response_format",
            _facts(
                provider="openai",
                model="gpt",
                unsupported_formats=("json_schema",),
                extra_body_present=True,
                extra_body_keys=("temperature", "top_p"),
            ),
        ),
        _case(
            "null_format_type_keeps_field",
            _facts(
                provider="openai",
                model="gpt",
                unsupported_formats=("json_schema",),
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type=None,
                extra_body_keys=("temperature",),
            ),
        ),
        _case(
            "strip_top_and_extra",
            _facts(
                provider="openai",
                model="gpt",
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
                extra_body_keys=("temperature",),
                top_level_response_format_non_null=True,
                kwargs_keys=("model", "max_tokens"),
            ),
        ),
        _case(
            "strip_drops_empty_extra_body",
            _facts(
                provider="openai",
                model="gpt",
                extra_body_present=True,
                extra_body_has_response_format=True,
                extra_body_format_type="json_schema",
                top_level_response_format_non_null=False,
            ),
        ),
        _case(
            "strip_top_only",
            _facts(
                provider="openai",
                model="gpt",
                top_level_response_format_non_null=True,
                kwargs_keys=("model", "stream"),
            ),
        ),
        _case(
            "null_top_level_is_noop",
            _facts(provider="openai", model="gpt", kwargs_keys=("model", "stream")),
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    assert len(_CAPABILITY_REJECTION_MARKERS) == 10
    assert is_capability_rejection(Exception("response_format unavailable")) is True
    assert (
        is_capability_rejection(
            Exception("Invalid schema for response_format 'json_schema'")
        )
        is False
    )
    # "invalid schema" wins even when a capability marker is also present.
    assert (
        is_capability_rejection(Exception("invalid schema, unsupported parameter"))
        is False
    )
    # Real `_route_key` netloc behaviour, including the no-scheme fallback.
    assert _route_key("custom", "http://api.deepseek.com:443/v1") == "api.deepseek.com:443"
    assert _route_key("custom", "api.deepseek.com/v1") == "custom"
    assert _route_key(" OPENAI ", None) == "openai"
    # A null top-level response_format makes `_without_structured_output_format` return None.
    assert _without_structured_output_format({"response_format": None, "model": "m"}) is None


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-auxiliary-structured-output-v1",
        "partial": (
            "pure decisions only: no LLM, clock, env, filesystem, network or "
            "process-global memo write"
        ),
        "source": "agent.auxiliary_structured_output.py::is_capability_rejection + "
        "without_unsupported_response_format + _without_structured_output_format",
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
