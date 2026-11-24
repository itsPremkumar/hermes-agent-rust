"""Record deterministic API-request hook decisions from the pinned Python.

F4 API-request lifecycle-hook port (Loop-A): the CPU-bound, JSON-safe part of
``agent/api_request_hooks.py`` — sensitive-key redaction, depth/size/sequence caps, the two-pass
``_sanitize_hook_payload`` size reduction, the request/response payload builders, the usage-summary
envelope and the ``api_request_error`` hook gate. Every read is injected as a literal fact: no
clock, environment, filesystem, network, LLM, plugin dispatch, real secret or agent state.

The REAL named helpers that are pure on injected facts are imported and EXECUTED here (with source
citations):

* ``ApiRequestHooksMixin._is_sensitive_hook_key`` (:59-64) — the sensitive-key set + suffix rule.
* ``ApiRequestHooksMixin._hook_jsonable`` (:66-115) — recursive coercion with depth/string/
  sequence caps. Pydantic ``model_dump``, dataclass ``asdict``, ``SimpleNamespace`` and ``__dict__``
  conversion products are injected as tagged wire facts; the recursion itself is the real helper.
* ``ApiRequestHooksMixin._hook_payload_max_chars`` (:51-57) — executed with a pinned ``os.getenv``
  answer (the environment read is the seam).
* ``ApiRequestHooksMixin._sanitize_hook_payload`` (:117-132) — two-pass cap reduction and truncated
  preview, executed with the pinned env answer.
* ``ApiRequestHooksMixin._api_request_payload_for_hook`` (:134-140) — transport-key filtering.
* ``ApiRequestHooksMixin._api_response_payload_for_hook`` (:142-161) — response envelope assembly.
* ``ApiRequestHooksMixin._usage_summary_for_api_request_hook`` (:35-49) — canonical usage envelope.

There is no Python helper named ``error_hook_verdict``: it is the pure gate/payload slice of
``_invoke_api_request_error_hook`` (:163-198) — ``has_hook("api_request_error")`` and the ``kwargs``
built for ``invoke_hook`` — with ``time.time()`` replaced by an injected ``ended_at`` and the actual
dispatch left Python-owned. The main-loop-only gate additionally encodes the repo invariant
(``agent/AGENTS.md`` § Auxiliary): aux calls report through ``pre/post_auxiliary_call`` and MUST NOT
fire the turn-scoped ``api_request_error`` event.

PARTIAL (documented honestly in the Rust module too): no ``invoke_hook``, no ``hermes_cli`` import,
no real secrets, no environment/clock read, no pydantic/dataclass introspection (the conversion
product is injected), and ``normalize_usage`` (``agent/usage_pricing.py``) is recorded into
canonical facts rather than re-ported. Fixture object keys are kept in sorted order so Python's
insertion-order ``json.dumps`` and the Rust replay's sorted-key dump agree byte-for-byte.

The Rust replay is ``rust/hermes_core/tests/api_request_hooks_parity.rs``; freshness is
``migration/test_api_request_hooks_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_api_request_hooks_fixtures.py
"""

from __future__ import annotations

import dataclasses
import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.api_request_hooks import ApiRequestHooksMixin  # noqa: E402
from agent.usage_pricing import normalize_usage  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "api_request_hooks.json"
_ENV_KEY = "HERMES_PLUGIN_PAYLOAD_MAX_CHARS"


# ---- injected-object wire model ---------------------------------------------
# A tagged representation of the values `_hook_jsonable` consumes. Conversion products
# (pydantic/dataclass/__dict__) and unknown objects are injected facts, not live SDK objects.


class _PreWired:
    """Marker so nested special facts are not re-wrapped as ordinary dicts."""

    def __init__(self, node: dict[str, Any]) -> None:
        self.node = node


def wire(value: Any) -> dict[str, Any]:
    if isinstance(value, _PreWired):
        return value.node
    if value is None:
        return {"kind": "null"}
    if isinstance(value, bool):
        return {"kind": "bool", "value": value}
    if isinstance(value, int):
        return {"kind": "int", "value": value}
    if isinstance(value, float):
        return {"kind": "float", "value": value}
    if isinstance(value, str):
        return {"kind": "string", "value": value}
    if isinstance(value, (bytes, bytearray)):
        return {"kind": "bytes", "len": len(value)}
    if isinstance(value, dict):
        return {"kind": "object", "items": [[str(key), wire(item)] for key, item in value.items()]}
    if isinstance(value, (list, tuple, set)):
        return {"kind": "array", "items": [wire(item) for item in value]}
    raise TypeError(f"unsupported injected fact: {type(value).__name__}")


def wire_model(value: Any, type_name: str = "SdkModel") -> _PreWired:
    return _PreWired(
        {"kind": "converted", "via": "model", "type": type_name, "value": wire(value)}
    )


def wire_dataclass(value: Any, type_name: str = "Response") -> _PreWired:
    return _PreWired(
        {"kind": "converted", "via": "dataclass", "type": type_name, "value": wire(value)}
    )


def wire_instance(fields: dict[str, Any], type_name: str = "Thing") -> _PreWired:
    return _PreWired(
        {
            "kind": "instance",
            "type": type_name,
            "fields": [[key, wire(item)] for key, item in fields.items()],
        }
    )


def wire_unknown(repr_text: str, type_name: str = "UnknownObj") -> _PreWired:
    return _PreWired({"kind": "unknown", "type": type_name, "repr": repr_text})


class _ModelDumpBase:
    """Stand-in for an SDK model; `_model_dump` calls `model_dump(mode="json", warnings=False)`."""

    def __init__(self, value: Any) -> None:
        self.value = value

    def model_dump(self, **_kwargs: Any) -> Any:
        return self.value


class _UnknownBase:
    """Object with no `model_dump`, no `__dict__` and a deterministic `str()`."""

    __slots__ = ("repr_text",)

    def __init__(self, repr_text: str) -> None:
        self.repr_text = repr_text

    def __str__(self) -> str:
        return self.repr_text


def unwire(node: dict[str, Any]) -> Any:
    """Rebuild the injected Python value the real helper is executed on."""
    kind = node["kind"]
    if kind == "null":
        return None
    if kind == "bool":
        return node["value"]
    if kind in {"int", "float"}:
        return node["value"]
    if kind == "string":
        return node["value"]
    if kind == "bytes":
        return b"x" * node["len"]
    if kind == "object":
        return {key: unwire(item) for key, item in node["items"]}
    if kind == "array":
        return [unwire(item) for item in node["items"]]
    if kind == "converted":
        value = unwire(node["value"])
        if node["via"] == "dataclass":
            cls = dataclasses.make_dataclass(
                node["type"], [(key, object, dataclasses.field(default=None)) for key in value]
            )
            return cls(**value)
        return type(node["type"], (_ModelDumpBase,), {})(value)
    if kind == "instance":
        cls = type(node["type"], (), {})
        instance = cls()
        for key, item in node["fields"]:
            setattr(instance, key, unwire(item))
        return instance
    if kind == "unknown":
        return type(node["type"], (_UnknownBase,), {"__slots__": ()})(node["repr"])
    raise TypeError(f"unsupported wire kind: {kind}")


class _Host(ApiRequestHooksMixin):
    """The minimal `AIAgent` surface the real hook helpers read, all injected."""

    def __init__(
        self,
        *,
        provider: str = "generic",
        api_mode: str = "chat_completions",
        session_id: str | None = "sess-1",
        platform: str | None = "cli",
        model: str = "fixture-model",
        base_url: str = "https://provider.invalid/v1",
    ) -> None:
        self.provider = provider
        self.api_mode = api_mode
        self.session_id = session_id
        self.platform = platform
        self.model = model
        self.base_url = base_url


# ---- real helpers, executed with injected seams -----------------------------


def real_sensitive(key: Any) -> bool:
    return ApiRequestHooksMixin._is_sensitive_hook_key(key)


def real_jsonable(value: Any, caps: dict[str, int]) -> Any:
    return ApiRequestHooksMixin._hook_jsonable(value, **caps)


def real_limit(raw: str) -> int:
    with patch.dict(os.environ, {_ENV_KEY: raw}):
        return ApiRequestHooksMixin._hook_payload_max_chars()


def real_sanitize(value: Any, raw: str) -> Any:
    with patch.dict(os.environ, {_ENV_KEY: raw}):
        return ApiRequestHooksMixin._sanitize_hook_payload(value)


def real_request(api_kwargs: dict[str, Any] | None, raw: str) -> Any:
    with patch.dict(os.environ, {_ENV_KEY: raw}):
        return _Host()._api_request_payload_for_hook(api_kwargs)


def real_response(
    *,
    raw_usage: Any,
    provider: str,
    api_mode: str,
    finish_reason: str | None,
    role: str,
    content: Any,
    tool_calls: Any,
    raw: str,
) -> Any:
    host = _Host(provider=provider, api_mode=api_mode)
    response = SimpleNamespace(usage=raw_usage, model="resp-model", provider="upstream-mock")
    assistant = SimpleNamespace(role=role, content=content, tool_calls=tool_calls)
    with patch.dict(os.environ, {_ENV_KEY: raw}):
        return host._api_response_payload_for_hook(
            response, assistant, finish_reason=finish_reason
        )


def canonical_usage_facts(raw_usage: Any, provider: str, api_mode: str) -> dict[str, Any] | None:
    """Record ``normalize_usage``'s canonical buckets; the Rust port consumes only these facts."""
    if not raw_usage:
        return None
    cu = normalize_usage(raw_usage, provider=provider, api_mode=api_mode)
    return {
        "input_tokens": cu.input_tokens,
        "output_tokens": cu.output_tokens,
        "cache_read_tokens": cu.cache_read_tokens,
        "cache_write_tokens": cu.cache_write_tokens,
        "reasoning_tokens": cu.reasoning_tokens,
        "request_count": cu.request_count,
        "cache_write_by_ttl": [[tier, count] for tier, count in cu.cache_write_by_ttl],
    }


def real_usage_summary(raw_usage: Any, provider: str, api_mode: str) -> Any:
    host = _Host(provider=provider, api_mode=api_mode)
    response = SimpleNamespace(usage=raw_usage)
    return host._usage_summary_for_api_request_hook(response)


# ---- pure slice of _invoke_api_request_error_hook (:163-198) ----------------


def expected_hook_verdict(facts: dict[str, Any]) -> dict[str, Any]:
    """The real gate + kwargs, with `time.time()` replaced by the injected `ended_at`."""
    hook = facts["hook"]
    # Route fields reach the real payload on the invoke path; record them for
    # every hook case so the recorded fact shape stays uniform.
    host = _Host(session_id=hook["session_id"], platform=hook["platform"])
    hook.update({
        "model": host.model,
        "provider": host.provider,
        "base_url": host.base_url,
        "api_mode": host.api_mode,
    })
    if not hook["lookup_ok"]:
        return {"action": "skip", "reason": "lookup_failed"}
    if hook["is_aux_call"]:
        # agent/AGENTS.md: aux calls report through aux events, never turn-scoped hooks.
        return {"action": "skip", "reason": "aux_call"}
    if not hook["registered"]:
        return {"action": "skip", "reason": "no_subscriber"}

    api_kwargs = dict(facts["api_kwargs"])
    request = real_request(api_kwargs, facts["raw_limit"])
    return {
        "action": "invoke",
        "event": "api_request_error",
        "payload": {
            "task_id": hook["task_id"],
            "turn_id": hook["turn_id"],
            "api_request_id": hook["api_request_id"],
            "session_id": host.session_id or "",
            "platform": host.platform or "",
            "model": host.model,
            "provider": host.provider,
            "base_url": host.base_url,
            "api_mode": host.api_mode,
            "api_call_count": hook["api_call_count"],
            "api_duration": hook["ended_at"] - hook["started_at"],
            "started_at": hook["started_at"],
            "ended_at": hook["ended_at"],
            "status_code": hook["status_code"],
            "retry_count": hook["retry_count"],
            "max_retries": hook["max_retries"],
            "retryable": hook["retryable"],
            "reason": hook["reason"],
            "error": {"type": hook["error_type"], "message": hook["error_message"]},
            "request": request,
        },
    }


# ---- deterministic cases ---------------------------------------------------


def sanitize_case(
    name: str,
    node: dict[str, Any],
    *,
    key: str,
    raw: str = "50000",
    caps: dict[str, int] | None = None,
) -> dict[str, Any]:
    caps = caps or {}
    value = unwire(node)
    return {
        "name": name,
        "kind": "sanitize",
        "facts": {"jsonable": node, "key": key, "raw_limit": raw, **caps},
        "expected": {
            "sensitive": real_sensitive(key),
            "jsonable": real_jsonable(value, caps),
            "sanitized": real_sanitize(value, raw),
        },
    }


def limit_case(name: str, raw: str) -> dict[str, Any]:
    return {
        "name": name,
        "kind": "limit",
        "facts": {"raw_limit": raw},
        "expected": {"payload_max_chars": real_limit(raw)},
    }


def request_case(name: str, api_kwargs: dict[str, Any], raw: str = "50000") -> dict[str, Any]:
    return {
        "name": name,
        "kind": "request",
        "facts": {
            "api_kwargs": [[key, value] for key, value in api_kwargs.items()],
            "raw_limit": raw,
        },
        "expected": {"request_payload": real_request(api_kwargs, raw)},
    }


def response_case(
    name: str,
    *,
    raw_usage: Any,
    provider: str = "generic",
    api_mode: str = "chat_completions",
    finish_reason: str | None = None,
    role: str = "assistant",
    content: Any = None,
    tool_calls: dict[str, Any] | None = None,
    raw: str = "50000",
) -> dict[str, Any]:
    tool_wire = tool_calls or {"kind": "array", "items": []}
    return {
        "name": name,
        "kind": "response",
        "facts": {
            "raw_limit": raw,
            "raw_usage": raw_usage,
            "provider": provider,
            "api_mode": api_mode,
            "usage": canonical_usage_facts(raw_usage, provider, api_mode),
            "response": {
                "model": "resp-model",
                "upstream_provider": "upstream-mock",
                "finish_reason": finish_reason,
                "role": role,
                "content": content,
                "tool_calls": tool_wire,
            },
        },
        "expected": {
            "usage_summary": real_usage_summary(raw_usage, provider, api_mode),
            "response_payload": real_response(
                raw_usage=raw_usage,
                provider=provider,
                api_mode=api_mode,
                finish_reason=finish_reason,
                role=role,
                content=content,
                tool_calls=unwire(tool_wire),
                raw=raw,
            ),
        },
    }


def hook_case(
    name: str,
    *,
    registered: bool,
    aux: bool,
    lookup_ok: bool = True,
    raw: str = "50000",
    session_id: str | None = "sess-9",
    platform: str | None = "gateway",
    status_code: int | None = 429,
    retry_count: int | None = 1,
    max_retries: int | None = 3,
    retryable: bool | None = True,
    reason: str | None = "rate_limit",
    started_at: float = 100.0,
    ended_at: float = 101.5,
) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "raw_limit": raw,
        "api_kwargs": [["model", "fixture-model"], ["timeout", 30]],
        "hook": {
            "lookup_ok": lookup_ok,
            "registered": registered,
            "is_aux_call": aux,
            "task_id": "task-1",
            "turn_id": "turn-1",
            "api_request_id": "req-1",
            "session_id": session_id,
            "platform": platform,
            "api_call_count": 2,
            "started_at": started_at,
            "ended_at": ended_at,
            "status_code": status_code,
            "retry_count": retry_count,
            "max_retries": max_retries,
            "retryable": retryable,
            "reason": reason,
            "error_type": "APIError",
            "error_message": "upstream unavailable",
        },
    }
    return {
        "name": name,
        "kind": "hook",
        "facts": facts,
        "expected": {"hook_verdict": expected_hook_verdict(facts)},
    }


CASES = [
    # 1-8. Sensitive keys, coercion caps, redaction and size reduction (real helpers).
    sanitize_case(
        "sanitize_primitives",
        wire({"flag": True, "num": 3, "text": "hello", "nothing": None}),
        key="X-Trace",
    ),
    sanitize_case(
        "sanitize_sensitive_redaction",
        wire(
            {
                "api_key": "sk-not-real",
                "authorization": "Bearer fake",
                "cookie": "sid=fake",
                "keep": "visible",
                "proxy-authorization": "Bearer fake",
                "set_cookie": "sid=fake",
                "x_custom_api_key": "fake",
            }
        ),
        key="X-API-Key",
    ),
    sanitize_case("sanitize_string_truncation", wire("z" * 8010), key="x"),
    sanitize_case(
        "sanitize_sequence_cap", wire([index for index in range(205)]), key="x"
    ),
    sanitize_case(
        "sanitize_dict_cap",
        wire({f"k{index:03d}": index for index in range(202)}),
        key="x",
    ),
    sanitize_case(
        "sanitize_depth_limit",
        wire({"outer": ["middle", ["inner", {"leaf": "value"}]]}),
        key="x",
        caps={"max_depth": 1},
    ),
    sanitize_case(
        "sanitize_conversions",
        wire(
            {
                "bytes_val": b"abcd",
                "dataclass_val": wire_dataclass({"count": 2}),
                "instance_val": wire_instance({"public": "shown", "_private": "hidden"}),
                "model_val": wire_model({"model": "v"}),
                "unknown_val": wire_unknown("opaque-value"),
            }
        ),
        key="x-api-key",
    ),
    sanitize_case(
        "sanitize_size_cap_truncated_preview",
        wire({f"{index:04d}": "q" * 60 for index in range(80)}),
        key="x",
        raw="1100",
    ),
    # 9-11. The injected env clamp (:51-57).
    limit_case("limit_default", "50000"),
    limit_case("limit_floor", " 42 "),
    limit_case("limit_invalid_falls_back", "not-a-number"),
    # 12-14. Request payload filtering (:134-140).
    request_case(
        "request_filters_transport_keys",
        {
            "body": {"api_key": "fake", "keep": 1},
            "http_client": "drop",
            "method": "GET",
            "timeout": 30,
        },
    ),
    request_case("request_no_kwargs", {}),
    request_case("request_sensitive_body", {"body": {"api_key": "fake", "keep": "v"}}, raw="900"),
    # 15-17. Response envelope + canonical usage summary (:35-49, :142-161).
    response_case("response_no_usage", raw_usage=None),
    response_case(
        "response_chat_usage",
        raw_usage={"prompt_tokens": 12, "completion_tokens": 3},
        finish_reason="tool_calls",
        tool_calls=wire({"converted": wire_model({"name": "f", "args": {"a": 1}})}),
    ),
    response_case(
        "response_anthropic_usage",
        raw_usage={
            "input_tokens": 7,
            "output_tokens": 2,
            "cache_read_input_tokens": 1,
            "cache_creation": {"ephemeral_1h_input_tokens": 4},
        },
        provider="anthropic",
        api_mode="anthropic_messages",
        finish_reason="stop",
        role="assistant",
        content="done",
    ),
    # 18-22. api_request_error gate + payload (:163-198), including the aux invariant.
    hook_case("hook_no_subscriber", registered=False, aux=False),
    hook_case("hook_aux_call_must_not_fire", registered=True, aux=True),
    hook_case("hook_lookup_failed", registered=True, aux=False, lookup_ok=False),
    hook_case("hook_invoke_full", registered=True, aux=False),
    hook_case(
        "hook_invoke_optional_none",
        registered=True,
        aux=False,
        session_id=None,
        platform=None,
        status_code=None,
        retry_count=None,
        max_retries=None,
        retryable=None,
        reason=None,
        started_at=10.0,
        ended_at=12.25,
    ),
]


def main() -> None:
    cases = [
        {
            "name": source["name"],
            "kind": source["kind"],
            "facts": source["facts"],
            "expected": source["expected"],
        }
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
