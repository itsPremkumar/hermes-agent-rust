"""Record deterministic client-lifecycle decisions from the pinned Python.

F4 client-lifecycle port of the pure init/close/recovery decision layer of
``agent/client_lifecycle.py`` (the ``ClientLifecycleMixin`` shared-primary / per-request wire-client
cache). Every read is injected as a literal fact — no clock, env, filesystem, network, lock, LLM or
real credential is read. All expected values are produced by *executing the real helpers* below on
injected state (no rule is re-invented in this generator):

* ``agent/client_lifecycle.py`` — ``_reset_slot`` (:55-59), ``_valid_credential_pair`` (:62-63),
  ``ClientLifecycleMixin._is_openai_client_closed`` (:156-184),
  ``ClientLifecycleMixin._REQUEST_CLIENT_REUSE_REASONS`` (:358),
  ``ClientLifecycleMixin._checkout_request_slot`` (:367-380),
  ``ClientLifecycleMixin._store_request_slot`` (:382-387),
  ``ClientLifecycleMixin._release_request_slot`` (:389-398),
  ``ClientLifecycleMixin._take_request_slot`` (:400-407),
  ``ClientLifecycleMixin._should_adopt_env_credentials`` (:746-761),
  ``ClientLifecycleMixin._api_kwargs_have_image_parts`` (:332-350).

The lock is injected as ``contextlib.nullcontext`` and the slot cache / ``is_closed`` result are
injected into a ``SimpleNamespace`` stand-in for ``self``: the real method bodies make every decision
unchanged. The Rust replay is ``rust/hermes_core/tests/client_lifecycle_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_client_lifecycle_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.client_lifecycle import (  # noqa: E402
    _OPENAI_SLOT,
    _valid_credential_pair,
    ClientLifecycleMixin,
)

OUT = _REPO / "migration" / "fixtures" / "client_lifecycle.json"

# Sentinel standing in for a live client object; all decisions use identity only.
CLIENT = object()
FIXTURE_KEY = "fixture-key"


# ---- injected-state builders ------------------------------------------------


def make_cache(facts: dict) -> dict:
    """The single-slot cache dict ``{"client", "key", "poisoned", "in_use"}`` (client_lifecycle.py:18-20)."""
    return {
        "client": CLIENT if facts["cache_client_present"] else None,
        "key": FIXTURE_KEY if facts["cache_key_matches"] else "other-key",
        "poisoned": facts["cache_poisoned"],
        "in_use": facts["cache_in_use"],
    }


def make_client(facts: dict):
    """A stand-in wire client whose ``is_closed`` shape is injected (property / method / absent)."""
    if facts["client_is_mock"]:
        return Mock()  # real helper short-circuits `isinstance(client, Mock)` (:169-170)
    client = SimpleNamespace()
    kind = facts["is_closed_kind"]
    if kind != "absent":
        value = kind.endswith("true")
        if kind.startswith("method"):
            client.is_closed = lambda v=value: v
        else:
            client.is_closed = value
    inner = facts["inner_http_is_closed"]
    if inner is not None:
        client._client = SimpleNamespace(is_closed=inner)  # httpx.Client.is_closed property (:181-183)
    return client


def make_agent(cache: dict, closed: bool, slot_present: bool) -> SimpleNamespace:
    """Bind the real methods' reads to injected facts (lock, slot, closed check, reuse reasons)."""
    agent = SimpleNamespace()
    agent._openai_client_lock = lambda: nullcontext()
    agent._request_slot = lambda attr: cache  # lazy-create semantics (:360-365)
    agent._is_openai_client_closed = lambda client: closed
    agent._REQUEST_CLIENT_REUSE_REASONS = ClientLifecycleMixin._REQUEST_CLIENT_REUSE_REASONS
    agent.__dict__[_OPENAI_SLOT] = cache if slot_present else None
    return agent


def _expected(facts: dict) -> dict:
    """Execute the real helpers on fresh injected state and record their outcomes."""
    out: dict = {}

    # module-level pure helper (:62-63)
    out["valid_credential_pair"] = _valid_credential_pair(
        facts["credential_api_key"], facts["credential_base_url"]
    )

    # staticmethod (:156-184)
    closed = ClientLifecycleMixin._is_openai_client_closed(make_client(facts))
    out["is_openai_client_closed"] = closed

    # _checkout_request_slot (:367-380) — returns (reusable_client, stale_client)
    checkout_agent = make_agent(make_cache(facts), closed, facts["slot_present"])
    reusable, stale = ClientLifecycleMixin._checkout_request_slot(
        checkout_agent, _OPENAI_SLOT, FIXTURE_KEY
    )
    out["checkout"] = (
        "reuse" if reusable is not None else ("stale" if stale is not None else "skip")
    )

    # _store_request_slot (:382-387) — caches only when the slot is free
    store_cache = make_cache(facts)
    store_agent = make_agent(store_cache, closed, facts["slot_present"])
    ClientLifecycleMixin._store_request_slot(store_agent, _OPENAI_SLOT, CLIENT, FIXTURE_KEY)
    out["store_stays_cached"] = store_cache["client"] is not None

    # _release_request_slot (:389-398) — True only on a clean, unpoisoned owner release
    release_cache = make_cache(facts)
    release_agent = make_agent(release_cache, closed, facts["slot_present"])
    passed_client = CLIENT if facts["client_is_cached"] else object()
    out["release_stays_cached"] = ClientLifecycleMixin._release_request_slot(
        release_agent, _OPENAI_SLOT, passed_client, facts["release_reason"]
    )

    # _take_request_slot (:400-407) — teardown returns (client, was_in_use)
    take_cache = make_cache(facts)
    take_agent = make_agent(take_cache, closed, facts["slot_present"])
    taken, was_in_use = ClientLifecycleMixin._take_request_slot(take_agent, _OPENAI_SLOT)
    out["take"] = {"had_client": taken is not None, "was_in_use": bool(was_in_use)}

    # _should_adopt_env_credentials (:746-761)
    env_agent = SimpleNamespace(
        base_url=facts["env_current_base"], api_key=facts["env_current_api_key"]
    )
    if facts["env_prev_seen"] is not None:
        env_agent._env_creds_seen = tuple(facts["env_prev_seen"])
    if facts["env_has_credential_pool"]:
        env_agent._credential_pool = object()
    if facts["env_pool_entry_id_present"]:
        env_agent._credential_pool_entry_id = "entry-fixture"
    out["adopt_env_credentials"] = ClientLifecycleMixin._should_adopt_env_credentials(
        env_agent, facts["env_api_key"], facts["env_base_url"], facts["env_default_base"]
    )

    # staticmethod (:332-350)
    out["api_kwargs_have_image_parts"] = ClientLifecycleMixin._api_kwargs_have_image_parts(
        copy.deepcopy(facts["api_kwargs"])
    )
    return out


# ---- deterministic cases ---------------------------------------------------


def case(name: str, **overrides) -> dict:
    facts = {
        # _valid_credential_pair
        "credential_api_key": "sk-fixture-key",
        "credential_base_url": "https://provider.invalid/v1",
        # _is_openai_client_closed
        "client_is_mock": False,
        "is_closed_kind": "absent",  # absent | bool_false | bool_true | method_false | method_true
        "inner_http_is_closed": None,
        # per-request slot state
        "slot_present": True,
        "cache_client_present": False,
        "cache_in_use": False,
        "cache_poisoned": False,
        "cache_key_matches": True,
        "client_is_cached": True,  # release: `cache["client"] is client`
        "release_reason": "request_complete",
        # _should_adopt_env_credentials
        "env_prev_seen": None,
        "env_api_key": "new-key",
        "env_base_url": "https://new.invalid/v1",
        "env_default_base": "https://default.invalid/v1",
        "env_current_base": "https://default.invalid/v1",
        "env_current_api_key": "old-key",
        "env_has_credential_pool": False,
        "env_pool_entry_id_present": False,
        # _api_kwargs_have_image_parts
        "api_kwargs": {},
    }
    unknown = set(overrides) - set(facts)
    if unknown:
        raise KeyError(f"unknown fact overrides: {sorted(unknown)}")
    facts.update(overrides)
    return {"name": name, "facts": facts}


CASES = [
    # credential-pair gate (:62-63); this case's empty api_kwargs also pins the image gate False.
    case("pair_valid_both"),
    case("pair_missing_key", credential_api_key=None),
    case("pair_blank_url", credential_base_url="   "),
    # is_closed shapes (:156-184): property/method truthy, inner httpx fallback, Mock short-circuit.
    case("closed_property_true", is_closed_kind="bool_true"),
    case("closed_method_true", is_closed_kind="method_true"),
    case("closed_property_false_inner_true", is_closed_kind="bool_false", inner_http_is_closed=True),
    case("closed_mock_short_circuit", client_is_mock=True, is_closed_kind="method_true"),
    # checkout (:367-380): reuse / skip / rebuild-stale.
    case("checkout_reuse", cache_client_present=True),
    case("checkout_skip_in_use", cache_client_present=True, cache_in_use=True),
    case("checkout_stale_poisoned", cache_client_present=True, cache_poisoned=True),
    case("checkout_stale_key_changed", cache_client_present=True, cache_key_matches=False),
    case("checkout_stale_closed", cache_client_present=True, is_closed_kind="bool_true"),
    # store (:382-387).
    case("store_empty_slot", cache_client_present=False),
    case("store_concurrent_holder", cache_client_present=True),
    # release (:389-398).
    case("release_reuse_reason", cache_client_present=True, release_reason="request_complete"),
    case("release_stream_reason", cache_client_present=True, release_reason="stream_request_complete"),
    case("release_poisoned_resets", cache_client_present=True, cache_poisoned=True),
    case("release_other_client", cache_client_present=True, client_is_cached=False),
    # take (:400-407).
    case("take_cached_in_use", cache_client_present=True, cache_in_use=True),
    case("take_absent_slot", slot_present=False),
    # env credential adoption (:746-761): first look, pool rotation, prior-seen, unchanged.
    case("env_first_look_adopt_boot_default"),
    case("env_first_look_pool_rotated", env_has_credential_pool=True, env_pool_entry_id_present=True),
    case(
        "env_prev_adopt_changed",
        env_prev_seen=["https://prev.invalid/v1", "old-key"],
        env_current_base="https://prev.invalid/v1",
        api_kwargs={"input": [{"type": "input_image"}]},  # covers the Responses `input` route (:348)
    ),
    case(
        "env_prev_unchanged",
        env_prev_seen=["https://default.invalid/v1", "new-key"],
        env_api_key="old-key",
        env_base_url="https://default.invalid/v1",
    ),
    # image-parts gate (:332-350) via the Chat `messages` route (:348).
    case(
        "image_parts_messages",
        api_kwargs={"messages": [{"role": "user", "content": [{"type": "image_url"}]}]},
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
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
