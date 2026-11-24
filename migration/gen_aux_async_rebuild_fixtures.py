"""Record deterministic async-rebuild decisions from pinned Python (F3).

F3 auxiliary async-rebuild port of the two real helpers in
``agent/auxiliary_async_rebuild.py``:

  * ``async_api_key`` (:20-33) — wrapped callable provider vs. static key.
  * ``configured_default_headers`` (:36-42) — recovery of SDK ``_custom_headers``.

Every case is side-effect free from the fixture's point of view: all inputs are
plain JSON values injected as facts (the two ``isinstance`` guards, the static
key, the value the wrapped provider would yield, and the configured headers as
ordered pairs). The real functions are *executed* on fake clients that realize
those facts; the async provider wrapper is driven with ``asyncio.run`` against a
pure, deterministic callable (no ``key_cmd`` shell-out, no clock/env/fs/network).
The checkouts' pinned Python is expected, but a minimal ``openai`` stub is
installed so the generator also runs where the SDK is absent — ``OpenAI`` is
used only for the ``isinstance`` guard that the facts inject anyway.

SECURITY: fixture header values are obviously fake ``sk-`` placeholders; no real
credential is ever written. The Rust replay is
``rust/hermes_core/tests/aux_async_rebuild_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_aux_async_rebuild_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import sys
import types
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

# The target module does `from openai import OpenAI` and only uses the name for an
# `isinstance` guard. A minimal stub keeps recording deterministic and offline.
if "openai" not in sys.modules:
    _stub = types.ModuleType("openai")

    class _OpenAI:  # noqa: D401 - minimal stand-in for the SDK marker class
        """Marker class standing in for ``openai.OpenAI``."""

    class _AsyncOpenAI:  # noqa: D401 - marker for the async SDK class
        """Marker class standing in for ``openai.AsyncOpenAI``."""

    _stub.OpenAI = _OpenAI  # type: ignore[attr-defined]
    _stub.AsyncOpenAI = _AsyncOpenAI  # type: ignore[attr-defined]
    sys.modules["openai"] = _stub

import agent.auxiliary_async_rebuild as rebuild  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_async_rebuild.json"


def _make_client(
    *,
    is_openai_client: bool,
    has_callable_provider: bool,
    provider_returns: Any,
    static_api_key: str,
    custom_headers_is_mapping: bool,
    custom_headers: list[list[str]],
    provider_attr_kind: str = "callable",
) -> Any:
    """Build a fake sync client that realizes one injected fact bundle."""
    base = rebuild.OpenAI if is_openai_client else object

    class _FakeClient(base):  # type: ignore[valid-type,misc]
        pass

    # Skip OpenAI.__init__: it reads credentials from the environment, which is
    # not an injected fact here. The real helper only inspects attributes.
    client = _FakeClient.__new__(_FakeClient)
    # A provider attribute is attached for both OpenAI and non-OpenAI clients so
    # the fixture proves the isinstance guard short-circuits first. The kind only
    # selects which real `callable()` branch runs; the recorded fact is the bool.
    if has_callable_provider:
        client._api_key_provider = lambda: provider_returns
    elif provider_attr_kind == "none":
        client._api_key_provider = None
    elif provider_attr_kind == "absent":
        pass
    else:
        client._api_key_provider = "not-callable"
    client.api_key = static_api_key
    if custom_headers_is_mapping:
        client._custom_headers = {k: v for k, v in custom_headers}
    else:
        client._custom_headers = 12345  # present, but not a Mapping
    return client


def _case(
    name: str,
    *,
    is_openai_client: bool = False,
    has_callable_provider: bool = False,
    provider_returns: Any = "",
    static_api_key: str = "",
    custom_headers_is_mapping: bool = False,
    custom_headers: list[list[str]] | None = None,
    provider_attr_kind: str = "callable",
) -> dict:
    headers = custom_headers or []
    client = _make_client(
        is_openai_client=is_openai_client,
        has_callable_provider=has_callable_provider,
        provider_returns=provider_returns,
        static_api_key=static_api_key,
        custom_headers_is_mapping=custom_headers_is_mapping,
        custom_headers=headers,
        provider_attr_kind=provider_attr_kind,
    )

    # Execute the two REAL helpers on the injected fake client.
    credential = rebuild.async_api_key(client)
    # `async_api_key` returns the `_provide` async callable itself (:33), not a
    # running coroutine; a static key is a plain string and is not callable.
    if callable(credential):
        source = "provider"
        api_key = asyncio.run(credential())
    else:
        source = "static"
        api_key = credential
    default_headers = rebuild.configured_default_headers(client)

    facts = {
        "is_openai_client": is_openai_client,
        "has_callable_provider": has_callable_provider,
        "static_api_key": static_api_key,
        # The Rust port never calls the provider; inject its stringified result.
        "provider_key": str(provider_returns),
        "custom_headers_is_mapping": custom_headers_is_mapping,
        "custom_headers": headers,
    }
    expected = {
        "credential_source": source,
        "api_key": api_key,
        "default_headers": [[k, v] for k, v in default_headers.items()],
    }
    return {"name": name, "facts": facts, "expected": expected}


def main() -> None:
    cases = [
        # --- credential source: static paths -----------------------------------
        _case("static_plain_client", static_api_key="sk-static-1"),
        _case("openai_static_no_provider_attr", is_openai_client=True, static_api_key="sk-static-2", provider_attr_kind="absent"),
        _case("openai_provider_noncallable_string", is_openai_client=True, static_api_key="sk-static-3"),
        _case("openai_provider_attr_none", is_openai_client=True, static_api_key="sk-static-4", provider_attr_kind="none"),
        _case("static_empty_key", is_openai_client=True, static_api_key=""),
        _case(
            "provider_on_non_openai_ignored",
            is_openai_client=False,
            has_callable_provider=True,
            provider_returns="sk-provider-ignored",
            static_api_key="sk-static-6",
        ),
        # --- credential source: wrapped provider paths -------------------------
        _case(
            "openai_provider_callable",
            is_openai_client=True,
            has_callable_provider=True,
            provider_returns="sk-entra-7",
            static_api_key="",
        ),
        _case(
            "openai_provider_over_static",
            is_openai_client=True,
            has_callable_provider=True,
            provider_returns="sk-entra-8",
            static_api_key="sk-stale-8",
        ),
        _case(
            "openai_provider_empty_result",
            is_openai_client=True,
            has_callable_provider=True,
            provider_returns="",
            static_api_key="sk-static-9",
        ),
        _case(
            "openai_provider_nonstring_result",
            is_openai_client=True,
            has_callable_provider=True,
            provider_returns=12345,
            static_api_key="sk-static-10",
        ),
        # --- configured headers: recovery paths --------------------------------
        _case(
            "headers_openai_mapping",
            is_openai_client=True,
            static_api_key="sk-static-11",
            custom_headers_is_mapping=True,
            custom_headers=[["X-App", "hermes"], ["Authorization", "Bearer sk-secret-11"]],
        ),
        _case(
            "headers_openai_empty_mapping",
            is_openai_client=True,
            static_api_key="sk-static-12",
            custom_headers_is_mapping=True,
            custom_headers=[],
        ),
        _case(
            "headers_openai_unicode_values",
            is_openai_client=True,
            static_api_key="sk-static-13",
            custom_headers_is_mapping=True,
            custom_headers=[["X-Region", "eu-west-1"], ["X-Note", "café-東京"]],
        ),
        _case(
            "headers_non_openai_mapping_ignored",
            is_openai_client=False,
            static_api_key="sk-static-14",
            custom_headers_is_mapping=True,
            custom_headers=[["X-App", "hermes"]],
        ),
        _case(
            "headers_mapping_without_openai_attr",
            is_openai_client=True,
            static_api_key="sk-static-15",
            custom_headers_is_mapping=False,
            custom_headers=[["X-App", "hermes"]],
        ),
        _case(
            "headers_openai_nonmapping_int",
            is_openai_client=True,
            static_api_key="sk-static-16",
            custom_headers_is_mapping=False,
            custom_headers=[["X-App", "hermes"]],
        ),
        # --- combined: both decisions at once ----------------------------------
        _case(
            "provider_and_headers",
            is_openai_client=True,
            has_callable_provider=True,
            provider_returns="sk-entra-17",
            custom_headers_is_mapping=True,
            custom_headers=[["X-Token", "sk-token-17"], ["X-Region", "eu"]],
        ),
        _case(
            "static_and_headers",
            is_openai_client=True,
            has_callable_provider=False,
            static_api_key="sk-static-18",
            custom_headers_is_mapping=True,
            custom_headers=[["X-App", "hermes"], ["X-Trace", "abc"]],
        ),
        _case(
            "non_openai_provider_and_headers_ignored",
            is_openai_client=False,
            has_callable_provider=True,
            provider_returns="sk-provider-ignored",
            static_api_key="sk-static-19",
            custom_headers_is_mapping=True,
            custom_headers=[["X-App", "hermes"]],
        ),
        _case(
            "openai_noncallable_provider_with_legacy_headers",
            is_openai_client=True,
            has_callable_provider=False,
            static_api_key="sk-static-20",
            custom_headers_is_mapping=True,
            custom_headers=[["X-Legacy", "sk-legacy-20"]],
        ),
        _case(
            "provider_wins_and_headers_empty",
            is_openai_client=True,
            has_callable_provider=True,
            provider_returns="sk-entra-21",
            static_api_key="sk-static-21",
            custom_headers_is_mapping=False,
            custom_headers=[["X-Dropped", "sk-dropped-21"]],
        ),
        _case(
            "non_openai_no_provider_no_headers",
            is_openai_client=False,
            static_api_key="sk-static-22",
            custom_headers_is_mapping=False,
        ),
    ]

    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
