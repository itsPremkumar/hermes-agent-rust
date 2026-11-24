"""Python-side freshness guard for the native client-lifecycle fixtures.

Re-executes the REAL pinned helpers over each recorded literal case and checks the
init/close/recovery decisions still match ``migration/fixtures/client_lifecycle.json``. The Rust
replay is ``rust/hermes_core/tests/client_lifecycle_parity.rs``.

Every expected value is produced by calling the real helpers in ``agent/client_lifecycle.py`` on an
injected ``SimpleNamespace`` stand-in with a ``nullcontext`` lock — no clock, env, filesystem,
network, LLM, real credential, lock or user state is read. A change to any ported rule fails this
guard until the fixture is regenerated with ``gen_client_lifecycle_fixtures.py``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.client_lifecycle import (  # noqa: E402
    _valid_credential_pair,
    ClientLifecycleMixin,
)
from gen_client_lifecycle_fixtures import CASES, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "client_lifecycle.json"

FACT_KEYS = {
    "credential_api_key",
    "credential_base_url",
    "client_is_mock",
    "is_closed_kind",
    "inner_http_is_closed",
    "slot_present",
    "cache_client_present",
    "cache_in_use",
    "cache_poisoned",
    "cache_key_matches",
    "client_is_cached",
    "release_reason",
    "env_prev_seen",
    "env_api_key",
    "env_base_url",
    "env_default_base",
    "env_current_base",
    "env_current_api_key",
    "env_has_credential_pool",
    "env_pool_entry_id_present",
    "api_kwargs",
}

EXPECTED_KEYS = {
    "valid_credential_pair",
    "is_openai_client_closed",
    "checkout",
    "store_stays_cached",
    "release_stays_cached",
    "take",
    "adopt_env_credentials",
    "api_kwargs_have_image_parts",
}

BOOL_FACT_KEYS = {
    "client_is_mock",
    "slot_present",
    "cache_client_present",
    "cache_in_use",
    "cache_poisoned",
    "cache_key_matches",
    "client_is_cached",
    "env_has_credential_pool",
    "env_pool_entry_id_present",
}

STR_FACT_KEYS = {
    "credential_base_url",
    "is_closed_kind",
    "release_reason",
    "env_api_key",
    "env_base_url",
    "env_default_base",
    "env_current_base",
    "env_current_api_key",
}

CLOSED_KINDS = {"absent", "bool_false", "bool_true", "method_false", "method_true"}
CHECKOUT_ACTIONS = {"skip", "reuse", "stale"}


def test_client_lifecycle_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        # `_expected` calls the real helpers on injected facts — this is the freshness check.
        assert case["expected"] == _expected(source["facts"]), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in BOOL_FACT_KEYS:
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        for key in STR_FACT_KEYS:
            assert isinstance(case["facts"][key], str), (case["name"], key)
        assert case["facts"]["credential_api_key"] is None or isinstance(
            case["facts"]["credential_api_key"], str
        ), case["name"]
        assert case["facts"]["is_closed_kind"] in CLOSED_KINDS, case["name"]
        assert case["facts"]["inner_http_is_closed"] in (None, True, False), case["name"]
        assert case["facts"]["env_prev_seen"] is None or (
            isinstance(case["facts"]["env_prev_seen"], list)
            and len(case["facts"]["env_prev_seen"]) == 2
        ), case["name"]
        assert isinstance(case["facts"]["api_kwargs"], dict), case["name"]

        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        for key in (
            "valid_credential_pair",
            "is_openai_client_closed",
            "store_stays_cached",
            "release_stays_cached",
            "adopt_env_credentials",
            "api_kwargs_have_image_parts",
        ):
            assert isinstance(case["expected"][key], bool), (case["name"], key)
        assert case["expected"]["checkout"] in CHECKOUT_ACTIONS, case["name"]
        assert set(case["expected"]["take"]) == {"had_client", "was_in_use"}, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented rules)."""
    # module-level `_valid_credential_pair` (client_lifecycle.py:62-63).
    assert _valid_credential_pair("k", "https://x") is True
    assert _valid_credential_pair(None, "https://x") is False
    assert _valid_credential_pair("k", None) is False
    assert _valid_credential_pair("  ", "https://x") is False
    assert _valid_credential_pair("k", "  ") is False

    # `_is_openai_client_closed` (:156-184): Mock short-circuit, method/property, inner httpx.
    closed = ClientLifecycleMixin._is_openai_client_closed
    from unittest.mock import Mock

    assert closed(Mock()) is False
    assert closed(SimpleNamespace(is_closed=lambda: True)) is True
    assert closed(SimpleNamespace(is_closed=lambda: False)) is False
    assert closed(SimpleNamespace(is_closed=True)) is True
    assert closed(SimpleNamespace(is_closed=False)) is False
    assert closed(SimpleNamespace(_client=SimpleNamespace(is_closed=True))) is True
    assert closed(SimpleNamespace()) is False

    # `_should_adopt_env_credentials` (:746-761): first look adopts only the boot default and
    # never a pool-rotated key; prior-seen adopts only edits while still on a known base.
    adopt = ClientLifecycleMixin._should_adopt_env_credentials
    first = SimpleNamespace(base_url="https://default", api_key="old")
    assert adopt(first, "new", "https://default", "https://default") is True
    # First look checks the *current* base against the boot default, not the new value.
    assert adopt(first, "new", "https://other", "https://default") is True
    assert adopt(first, "new", "https://other", "https://nondefault") is False
    rotated = SimpleNamespace(base_url="https://default", api_key="old", _credential_pool=object(),
                              _credential_pool_entry_id="e")
    assert adopt(rotated, "new", "https://default", "https://default") is False
    seen = SimpleNamespace(base_url="https://prev", api_key="old",
                           _env_creds_seen=("https://prev", "old"))
    assert adopt(seen, "new", "https://new", "https://default") is True
    assert adopt(seen, "old", "https://prev", "https://default") is False

    # `_api_kwargs_have_image_parts` (:332-350): type field in either Chat `messages` or Responses `input`.
    image = ClientLifecycleMixin._api_kwargs_have_image_parts
    assert image({"messages": [{"type": "image_url"}]}) is True
    assert image({"input": [{"type": "input_image"}]}) is True
    assert image({"messages": [{"role": "user", "content": "text"}]}) is False
    assert image({}) is False
