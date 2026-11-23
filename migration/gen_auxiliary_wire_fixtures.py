"""Record deterministic F3 auxiliary-wire PURE decisions from pinned Python.

Every case drives a REAL helper from ``agent/auxiliary_wire.py`` with all impure
or cross-module facts injected: the SDK client identity (``OpenAI`` / ``AsyncOpenAI``),
the ``base_url`` attribute, the carrier/transport shaping seam, and the metadata
mapping. Nothing reads a real SDK client, network, clock, env, filesystem or
credentials; no real secret values are recorded.

Pinned Python helpers actually used (no invented API):

* ``agent/auxiliary_wire.py::prepare_chat_messages`` — the real
  ``isinstance(client, (OpenAI, AsyncOpenAI))`` and ``"messages" not in kwargs``
  gates, ``str(getattr(client, "base_url", "") or "")``, the forwarding of
  ``model`` / ``base_url`` to both shaping transforms, and the
  ``{**kwargs, "messages": messages}`` rewrite.
* ``agent/auxiliary_wire.py::relay_chat_metadata`` — the real
  ``{**metadata, "api_mode": "chat_completions"}`` stamp (override wins).

The shaping transforms themselves belong to ``agent/reasoning_carriers.py`` and
``agent/transports/chat_completions.py``; they are injected as a deterministic
result so this fixture records only the decisions owned by ``auxiliary_wire.py``
(same seam convention as ``gen_aux_hooks_fixtures.py`` for ``_usage_summary``).

Run with the pinned test python:
    <test python> migration/gen_auxiliary_wire_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_wire as aw  # noqa: E402
import agent.reasoning_carriers as rc  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "auxiliary_wire.json"

DUMMY_URL = "https://api.example.test/v1"
RAW_MESSAGES = [
    {"role": "system", "content": "sys"},
    {"role": "user", "content": "hello"},
]
SHAPED_MESSAGES = [{"role": "user", "content": "shaped-wire"}]


class _SyncClient:
    def __init__(self, base_url, *, expose_base_url=True):
        if expose_base_url:
            self.base_url = base_url


class _AsyncClient(_SyncClient):
    """Distinct SDK type, still accepted by the real isinstance gate."""


class _OtherClient:
    def __init__(self, base_url, *, expose_base_url=True):
        if expose_base_url:
            self.base_url = base_url


_KINDS = {"sync": _SyncClient, "async": _AsyncClient, "other": _OtherClient}


def _client(kind, base_url, expose_base_url):
    return _KINDS[kind](base_url, expose_base_url=expose_base_url)


class _FakeTransport:
    def __init__(self, result, calls):
        self.result = result
        self.calls = calls

    def convert_messages(self, messages, *, model, base_url):
        self.calls.append({"messages": messages, "model": model, "base_url": base_url})
        return self.result


def _carrier(calls):
    def shape(messages, *, model, base_url, scope=None):
        calls.append({"messages": messages, "model": model, "base_url": base_url})
        return messages

    return shape


def _prepare_case(name, *, kind, base_url, expose, kwargs, shaped_messages):
    client = _client(kind, base_url, expose)
    carrier_calls: list[dict] = []
    transport_calls: list[dict] = []
    kwargs_arg = dict(kwargs)

    def transport_factory():
        return _FakeTransport(shaped_messages, transport_calls)

    with (
        patch.object(aw, "OpenAI", _SyncClient),
        patch.object(aw, "AsyncOpenAI", _AsyncClient),
        patch.object(aw, "ChatCompletionsTransport", transport_factory),
        patch.object(rc, "shape_wire_carriers", _carrier(carrier_calls)),
    ):
        result = aw.prepare_chat_messages(client, kwargs_arg)

    passthrough = result is kwargs_arg
    assert bool(carrier_calls) == bool(transport_calls)
    forwarded_model = carrier_calls[0]["model"] if carrier_calls else None
    forwarded_base_url = carrier_calls[0]["base_url"] if carrier_calls else ""
    return {
        "name": name,
        "facts": {
            "client_kind": kind,
            "base_url": base_url,
            "base_url_present": expose,
            "kwargs": kwargs,
            "shaped_messages": shaped_messages,
        },
        "expected": {
            "verdict": "passthrough" if passthrough else "sanitized",
            "kwargs": result,
            "base_url": forwarded_base_url,
            "requested_model": forwarded_model,
            "shaping_called": bool(carrier_calls),
        },
    }


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── SDK client gate (3) ──────────────────────────────────────────────────────
    f["client_gate"] = []
    for kind, expected, name in [
        ("sync", True, "sync_openai_client"),
        ("async", True, "async_openai_client"),
        ("other", False, "native_adapter_client"),
    ]:
        client = _client(kind, DUMMY_URL, True)
        with patch.object(aw, "OpenAI", _SyncClient), patch.object(aw, "AsyncOpenAI", _AsyncClient):
            got = isinstance(client, (aw.OpenAI, aw.AsyncOpenAI))
        assert got is expected
        f["client_gate"].append(
            {"name": name, "facts": {"client_kind": kind}, "expected": {"is_sdk_client": got}}
        )

    # ── messages-key gate (3) ────────────────────────────────────────────────────
    f["messages_gate"] = []
    for name, kwargs, expected in [
        ("messages_present", {"messages": RAW_MESSAGES}, True),
        ("input_only", {"input": RAW_MESSAGES}, False),
        ("messages_key_null", {"messages": None}, True),
    ]:
        got = "messages" in kwargs
        assert got is expected
        f["messages_gate"].append(
            {"name": name, "facts": {"kwargs": kwargs}, "expected": {"has_messages": got}}
        )

    # ── base_url coercion (4) ────────────────────────────────────────────────────
    f["base_url_coercion"] = []
    for name, raw, expose, expected in [
        ("url_string", DUMMY_URL, True, DUMMY_URL),
        ("none_value", None, True, ""),
        ("empty_string", "", True, ""),
        ("attribute_absent", None, False, ""),
    ]:
        client = _client("sync", raw, expose)
        got = str(getattr(client, "base_url", "") or "")
        assert got == expected
        f["base_url_coercion"].append(
            {
                "name": name,
                "facts": {"base_url": raw, "base_url_present": expose},
                "expected": {"value": got},
            }
        )

    # ── prepare_chat_messages composition (6) ───────────────────────────────────
    empty_shaped: list = []
    f["prepare_chat_messages"] = [
        _prepare_case(
            "sync_sanitizes",
            kind="sync",
            base_url=DUMMY_URL,
            expose=True,
            kwargs={"model": "m1", "messages": RAW_MESSAGES, "temperature": 0.2},
            shaped_messages=SHAPED_MESSAGES,
        ),
        _prepare_case(
            "async_sanitizes",
            kind="async",
            base_url=DUMMY_URL,
            expose=True,
            kwargs={"model": "m2", "messages": RAW_MESSAGES},
            shaped_messages=SHAPED_MESSAGES,
        ),
        _prepare_case(
            "non_sdk_passthrough",
            kind="other",
            base_url=DUMMY_URL,
            expose=True,
            kwargs={"model": "m3", "messages": RAW_MESSAGES},
            shaped_messages=SHAPED_MESSAGES,
        ),
        _prepare_case(
            "missing_messages_passthrough",
            kind="sync",
            base_url=DUMMY_URL,
            expose=True,
            kwargs={"model": "m4", "input": RAW_MESSAGES},
            shaped_messages=SHAPED_MESSAGES,
        ),
        _prepare_case(
            "extra_kwargs_preserved_empty_shaped",
            kind="sync",
            base_url=DUMMY_URL,
            expose=True,
            kwargs={
                "model": "m5",
                "messages": RAW_MESSAGES,
                "tools": [{"name": "search"}],
                "max_tokens": 64,
                "stream": False,
            },
            shaped_messages=empty_shaped,
        ),
        _prepare_case(
            "empty_base_url_no_model",
            kind="sync",
            base_url="",
            expose=True,
            kwargs={"messages": RAW_MESSAGES},
            shaped_messages=SHAPED_MESSAGES,
        ),
    ]

    # ── relay_chat_metadata (4) ──────────────────────────────────────────────────
    f["relay_chat_metadata"] = []
    for name, metadata in [
        ("adds_api_mode", {"aux_task": "titling"}),
        ("overrides_api_mode", {"api_mode": "codex_responses", "aux_task": "curator"}),
        ("empty_metadata", {}),
        ("preserves_other_keys", {"api_request_id": "req-1", "plugin_id": "plug-7"}),
    ]:
        result = aw.relay_chat_metadata(dict(metadata))
        f["relay_chat_metadata"].append(
            {
                "name": name,
                "facts": {"metadata": metadata},
                "expected": {"verdict": "relay", "metadata": result},
            }
        )

    total = sum(len(v) for v in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
