"""Record deterministic usage-cache read/merge/staleness decisions from pinned Python.

F4 port of the CPU-bound, no-I/O slice of ``agent/account_usage_cache.py``. The REAL Python
helpers are imported and *executed* over injected literal facts; all process state (the module
globals ``_snapshots`` / ``_started`` / ``_inflight`` / ``_last_try``), the clock, the home key,
the provider registry, the Codex principal decoder and thread creation are replaced with
deterministic fakes. No real home, config, env, clock, filesystem, network, LLM or secret is read.

Pinned real helpers (all 12 real defs of ``account_usage_cache.py`` are accounted for):

* ``_key`` (:43-51) — recorded through a call spy on the real function.
* ``has_account_usage`` (:54-64) — executed with the built-in fetcher set and provider profile
  lookup injected as literal facts.
* ``_identity_id_for`` (:67-86) — executed with the Codex-principal decoder injected; the real
  ``hashlib.sha256`` digest is used on the injected (non-secret) token literal.
* ``remember_account_usage`` (:89-125) — the merge / late-fetch-guard decision, driven against
  injected starting state; resulting globals are recorded.
* ``cached_account_usage`` (:128-132) — the slot lookup over injected stored snapshots.
* ``snapshot_is_stale`` (:135-146) — the freshness predicate over an injected wall clock and a
  real ``AccountUsageSnapshot`` built from an injected timestamp.
* ``_claim_refresh`` (:149-159) — the refresh-right decision over injected inflight/last-try.
* ``_release_refresh`` (:162-164) — the inflight discard over injected state.
* ``refresh_account_usage_async`` (:167-181) — provider dedupe + per-slot claim decisions;
  thread creation is a recording fake.
* ``refresh_account_usage_entries_async`` (:193-216) — request validation + per-account claim
  decisions; the single worker thread is a recording fake.
* ``_refresh_legacy`` (:184-190) and ``_refresh_entries`` (:219-231) are side-effect-only fetch
  wrappers (network + thread release). They contain no decision of their own and are NOT ported;
  their observable claim/release/fetch inputs are recorded via the two refresh drivers above.

The Rust replay is ``rust/hermes_core/tests/account_usage_cache_parity.rs``. Run with the pinned
test python:  <test python> migration/gen_account_usage_cache_fixtures.py
"""

from __future__ import annotations

import json
import sys
import threading
import time
from contextlib import ExitStack
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import hermes_constants as hc  # noqa: E402
import providers  # noqa: E402
from agent import account_usage as au  # noqa: E402
from agent import account_usage_cache as auc  # noqa: E402
from agent import credential_pool  # noqa: E402
from providers.base import ProviderProfile  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "account_usage_cache.json"
HK = "home-A"  # injected literal; hermes_home_key is patched, never called for real


# ---- deterministic fakes ---------------------------------------------------


class _PlainProfile:
    fetch_account_usage = ProviderProfile.fetch_account_usage


class _OverrideProfile:
    def fetch_account_usage(self, *args, **kwargs):
        return None


class _FakeThread:
    def __init__(self, target=None, args=(), name=None, daemon=None):
        self.target, self.args, self.name, self.daemon = target, args, name, daemon

    def start(self):
        _started_threads.append(self)


_started_threads: list[_FakeThread] = []


def _snapshot_obj(tag: str, inp: dict) -> SimpleNamespace:
    return SimpleNamespace(
        tag=tag,
        windows=("window",) if tag else (),
        identity=inp["snapshot_identity"],
    )


def _sorted_keys(keys) -> list[list[str]]:
    # Python stores _inflight in a set; iteration order is not a contract, so
    # normalize to sorted order for a deterministic fixture.
    return sorted([list(key) for key in keys])


def _state_view() -> dict:
    return {
        "inflight_after": _sorted_keys(auc._inflight),
        "last_try_after": [[list(key), float(value)] for key, value in auc._last_try.items()],
    }


def _reset_state(inp: dict) -> None:
    auc._snapshots.clear()
    auc._started.clear()
    auc._inflight.clear()
    auc._last_try.clear()
    for key, tag in inp["snapshots"]:
        auc._snapshots[tuple(key)] = _snapshot_obj(tag, inp)
    for key, started in inp["started_map"]:
        auc._started[tuple(key)] = float(started)
    auc._inflight.update(tuple(key) for key in inp["inflight"])
    for key, last in inp["last_try"]:
        auc._last_try[tuple(key)] = float(last)


def _real_snapshot(inp: dict):
    if not inp["snapshot_present"]:
        return None
    if not inp["fetched_at_valid"]:
        # AttributeError inside `fetched_at.timestamp()` -> the real helper returns True.
        return au.AccountUsageSnapshot(provider="openai", source="fixture", fetched_at="broken")
    return au.AccountUsageSnapshot(
        provider="openai",
        source="fixture",
        fetched_at=datetime.fromtimestamp(inp["fetched_at"], tz=timezone.utc),
    )


# ---- real-helper executions ------------------------------------------------


def _expected(inp: dict) -> dict:
    real_key = auc._key
    real_claim = auc._claim_refresh
    key_calls: list[list[str]] = []
    claimed_keys: list[list[str]] = []

    def spy_key(provider, identity_id=None, base_url=None):
        result = real_key(provider, identity_id, base_url)
        key_calls.append(list(result))
        return result

    def spy_claim(key, now):
        ok = real_claim(key, now)
        if ok:
            claimed_keys.append(list(key))
        return ok

    with ExitStack() as stack:
        stack.enter_context(patch.object(hc, "hermes_home_key", side_effect=lambda *a, **k: HK))
        stack.enter_context(patch.object(auc, "_key", side_effect=spy_key))
        stack.enter_context(
            patch.dict(
                au._USAGE_FETCHERS,
                {str(slug): None for slug in inp["usage_fetchers"]},
                clear=True,
            )
        )

        def fake_profile(slug):
            if not inp["profile_present"]:
                return None
            return _OverrideProfile() if inp["fetch_overridden"] else _PlainProfile()

        stack.enter_context(
            patch.object(providers, "get_provider_profile", side_effect=fake_profile)
        )
        principal = tuple(inp["codex_principal"]) if inp["codex_principal"] else None
        stack.enter_context(
            patch.object(
                credential_pool,
                "_codex_principal_identity",
                side_effect=lambda token: principal,
            )
        )
        stack.enter_context(
            patch.object(time, "monotonic", side_effect=lambda: float(inp["monotonic"]))
        )
        stack.enter_context(
            patch.object(time, "time", side_effect=lambda: float(inp["now"]))
        )
        stack.enter_context(patch.object(threading, "Thread", _FakeThread))

        # 1. `_key` (:43-51) — the real function records its own return value.
        key_calls.clear()
        key = list(real_key(inp["provider"], inp["identity_id"], inp["base_url"]))

        # 2. `has_account_usage` (:54-64).
        has_usage = auc.has_account_usage(inp["provider"])

        # 3. `_identity_id_for` (:67-86).
        entry = SimpleNamespace(runtime_api_key=inp["token"], id=inp["entry_id"])
        identity_for = auc._identity_id_for(inp["provider"], entry)

        # 4. `remember_account_usage` (:89-125) — merge + late-fetch guard.
        _reset_state(inp)
        snapshot = None
        if inp["snapshot_present"]:
            snapshot = SimpleNamespace(
                windows=("window",) if inp["snapshot_has_windows"] else (),
                identity=inp["snapshot_identity"],
                tag=inp["snapshot_tag"],
            )
        expected_started = (
            float(inp["started_monotonic"])
            if inp["started_monotonic"] is not None
            else float(inp["monotonic"])
        )
        key_calls.clear()
        auc.remember_account_usage(
            inp["provider"],
            snapshot,
            identity_id=inp["identity_id"],
            base_url=inp["base_url"],
            started_monotonic=inp["started_monotonic"],
        )
        targets = [list(key) for key in key_calls]
        initial_started = {tuple(k): float(v) for k, v in inp["started_map"]}
        accepted, skipped = [], []
        for target in targets:
            if (
                tuple(target) in initial_started
                and initial_started[tuple(target)] > expected_started
            ):
                skipped.append(target)
            else:
                accepted.append(target)
        early = (
            not inp["provider"]
            or snapshot is None
            or not snapshot.windows
        )
        remember = {
            "early_return": bool(early),
            "reason": (
                "no_provider"
                if not inp["provider"]
                else "no_snapshot"
                if snapshot is None
                else "no_windows"
                if not snapshot.windows
                else ""
            ),
            "started": expected_started,
            "targets": targets,
            "accepted": accepted,
            "skipped": skipped,
            "started_after": [
                [list(k), float(v)] for k, v in auc._started.items()
            ],
            "snapshots_after": [
                [list(k), getattr(obj, "tag", None)]
                for k, obj in auc._snapshots.items()
            ],
        }

        # 5. `cached_account_usage` (:128-132).
        _reset_state(inp)
        key_calls.clear()
        cached_obj = auc.cached_account_usage(
            inp["provider"], identity_id=inp["identity_id"], base_url=inp["base_url"]
        )
        cached = {
            "key": key_calls[0] if key_calls else key,
            "tag": getattr(cached_obj, "tag", None) if cached_obj is not None else None,
        }

        # 6. `snapshot_is_stale` (:135-146).
        stale = auc.snapshot_is_stale(_real_snapshot(inp))

        # 7. `_claim_refresh` (:149-159).
        _reset_state(inp)
        key_calls.clear()
        legacy_key = tuple(real_key(inp["provider"]))
        claimed = auc._claim_refresh(legacy_key, float(inp["monotonic"]))
        claim = {"claimed": bool(claimed), **_state_view()}

        # 8. `_release_refresh` (:162-164).
        _reset_state(inp)
        auc._release_refresh(legacy_key)
        release = {"inflight_after": _sorted_keys(auc._inflight)}

        # 9. `refresh_account_usage_async` (:167-181).
        _reset_state(inp)
        _started_threads.clear()
        claimed_keys.clear()
        with patch.object(auc, "_claim_refresh", side_effect=spy_claim):
            auc.refresh_account_usage_async(inp["providers"])
        refresh_providers = {
            "deduped": list(dict.fromkeys(inp["providers"])),
            "due": claimed_keys,
            "threads": len(_started_threads),
            **_state_view(),
        }

        # 10. `refresh_account_usage_entries_async` (:193-216).
        _reset_state(inp)
        _started_threads.clear()
        auc.refresh_account_usage_entries_async(inp["requests"])
        due = []
        for thread in _started_threads:
            for request in thread.args[1]:
                due.append(
                    [
                        str(request.get("provider") or "").strip().lower(),
                        str(request.get("identity_id") or "").strip(),
                    ]
                )
        refresh_entries = {
            "due": due,
            "threads": len(_started_threads),
            **_state_view(),
        }

    return {
        "key": key,
        "has_account_usage": has_usage,
        "identity_id_for": identity_for,
        "remember": remember,
        "cached": cached,
        "stale": stale,
        "claim": claim,
        "release": release,
        "refresh_providers": refresh_providers,
        "refresh_entries": refresh_entries,
    }


# ---- deterministic cases ---------------------------------------------------


def _req(provider, identity_id, api_key="sk-fact"):
    return {"provider": provider, "identity_id": identity_id, "api_key": api_key}


def case(name, **overrides):
    inp = {
        "home_key": HK,
        "provider": "openai",
        "identity_id": None,
        "base_url": None,
        "monotonic": 1000.0,
        "now": 1_700_000_000.0,
        "started_monotonic": None,
        "snapshot_present": True,
        "snapshot_has_windows": True,
        "snapshot_identity": None,
        "snapshot_tag": "snap-A",
        "fetched_at": 1_700_000_000.0,
        "fetched_at_valid": True,
        "started_map": [],
        "snapshots": [],
        "inflight": [],
        "last_try": [],
        "usage_fetchers": ["openai", "anthropic", "openai-codex"],
        "profile_present": False,
        "fetch_overridden": False,
        "token": "",
        "entry_id": "cred-1",
        "codex_principal": None,
        "providers": ["openai"],
        "requests": [],
    }
    inp.update(overrides)
    return {"name": name, "input": inp}


def _k(provider="openai", identity="", base=""):
    return [HK, str(provider or "").strip().lower(), str(identity or "").strip(),
            str(base or "").strip().rstrip("/")]


CASES = [
    # 1-2. `_key` normalization (provider casefold, identity strip, base rstrip("/")).
    case("key_plain"),
    case("key_normalized", provider=" OpenAI-Codex ", identity_id=" Codex:Alice ",
         base_url=" https://API.example.com/v1/// "),
    # 3-5. `has_account_usage`: built-in fetcher, profile override, empty provider.
    case("usage_builtin_fetcher", provider="anthropic"),
    case("usage_profile_override", provider="custom-x", usage_fetchers=["openai"],
         profile_present=True, fetch_overridden=True),
    case("usage_empty_provider", provider="", profile_present=True, fetch_overridden=True),
    # 6-8. `_identity_id_for`: entry fallback, codex principal, sha fingerprint.
    case("identity_no_token", token="", entry_id="cred-7"),
    case("identity_codex_principal", provider="openai-codex", token="jwt-literal",
         codex_principal=["acct-42", "user-9"]),
    case("identity_noncodex_fp", provider="openai", token="sk-injected-fact", entry_id="ignored"),
    # 9-13. `remember_account_usage`: early returns, two-target legacy + identity, identity
    # override and the late-fetch guard (a fresher in-flight fetch already landed).
    case("remember_no_provider", provider=""),
    case("remember_no_windows", snapshot_has_windows=False),
    case("remember_legacy_and_identity", identity_id=None, snapshot_identity="codex:acct-1",
         base_url="https://x/"),
    case("remember_identity_override", identity_id="entry:old", snapshot_identity="codex:new"),
    case("remember_late_fetch_guard", identity_id=None, snapshot_identity="codex:slow",
         started_map=[[_k("openai", "codex:slow"), 2000.0]], monotonic=1000.0),
    # 14. `cached_account_usage` hit (miss is covered by a Rust-only unit test).
    case("cached_hit", snapshots=[[_k("openai"), "snap-stored"]]),
    # 15-17. `snapshot_is_stale`: fresh, older than 900 s, no snapshot.
    case("stale_fresh"),
    case("stale_old", fetched_at=1_700_000_000.0 - 901.0),
    case("stale_no_snapshot", snapshot_present=False),
    # 18-20. `_claim_refresh`: fresh slot, in-flight slot, tried too recently.
    case("claim_fresh"),
    case("claim_inflight", inflight=[_k("openai")]),
    case("claim_recent_try", last_try=[[_k("openai"), 1000.0 - 119.0]]),
    # 21. `_release_refresh`: discards the in-flight right.
    case("release_inflight", inflight=[_k("openai"), _k("anthropic")]),
    # 22-25. Refresh drivers: dedupe + claims / throttled; request validation / throttled.
    case("refresh_providers_due", providers=["openai", "TUI", "openai", "anthropic"]),
    case("refresh_providers_throttled", providers=["openai", "anthropic"],
         last_try=[[_k("openai"), 1000.0 - 5.0]]),
    case("refresh_entries_valid", requests=[
        _req("OpenAI", "acct-1"), _req("openai-codex", "acct-2"),
        _req("", "acct-3"), _req("openai", ""), _req("openai", "acct-4", api_key=""),
    ]),
    case("refresh_entries_throttled", requests=[
        _req("openai", "acct-1"), _req("openai", "acct-2"),
    ], last_try=[[_k("openai", "acct-1"), 1000.0 - 10.0]]),
]


def main() -> None:
    assert 15 <= len(CASES) <= 25, len(CASES)
    cases = []
    for source in CASES:
        cases.append({
            "name": source["name"],
            "input": source["input"],
            "expected": _expected(source["input"]),
        })
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
