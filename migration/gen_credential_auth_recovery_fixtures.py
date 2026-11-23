"""Record deterministic F3 credential-auth-recovery PURE decisions from pinned Python.

Every case drives a REAL helper from `agent/credential_auth_recovery.py` (and
`agent.agent_runtime_helpers.py::_is_entitlement_403`), verified by grep:

* ``nous_pool_refreshed_this_turn`` — did this turn spend the forced Nous refresh?
* ``_episode`` — per-entry episode idle reset / `last` touch.
* ``_entry_for`` — row selection by credential id then key hint.
* ``_retry_after_backoff`` — bounded 401 backoff step (5 s / 15 s / 30 s).
* ``_is_entitlement_403`` — entitlement-vs-stale-token classification.
* ``recover_auth_failure`` — the full 401/403 recovery branch decision.

The impure leaves are injected, never executed: the monotonic clock (patched to
a constant), the 200 ms interruptible sleep (patched to an injected boolean),
logging (a no-op logger), `pool.try_refresh_matching` (an injected outcome — no
refresh POST), the auth-store sync and `agent._swap_credential` (an injected
success flag). The expected values are the real functions' return values plus
*observed* seam calls, so nothing is re-derived from a reimplementation.

No real secrets, tokens, files, env reads or network appear in the fixtures:
keys are placeholders like ``key-old`` / ``key-new``.

Run with the pinned test python:
    <test python> migration/gen_credential_auth_recovery_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.credential_auth_recovery as car
from agent.agent_runtime_helpers import _is_entitlement_403

OUT = _REPO / "migration" / "fixtures" / "credential_auth_recovery.json"

NOW_S = 100.0


class _Log:
    """No-op stand-in for ``run_agent.logger``."""

    def info(self, *_args, **_kwargs):
        pass

    def warning(self, *_args, **_kwargs):
        pass


_LOG = _Log()


class _Agent:
    """Minimal duck-typed agent: injected episode map, clock outcome, swap result."""

    log_prefix = ""

    def __init__(self, counts, now_s, *, swap_ok=True, entitlement=False):
        self._auth_pool_refresh_counts = counts
        self._now_s = now_s
        self._swap_ok = swap_ok
        self._entitlement = entitlement
        self.provider = "nous"
        self.api_mode = "chat_completions"
        self.swaps = []

    def _vprint(self, *_args, **_kwargs):
        pass

    def _swap_credential(self, entry):
        self.swaps.append(getattr(entry, "id", None))
        return self._swap_ok

    def _is_entitlement_failure(self, *_args):
        return self._entitlement


class _Entry:
    def __init__(self, entry_id, runtime_api_key):
        self.id = entry_id
        self.runtime_api_key = runtime_api_key


class _Pool:
    """Minimal duck-typed pool with an injected refresh outcome."""

    def __init__(self, entries, refreshed):
        self._entries = entries
        self._refreshed = refreshed
        self.refresh_calls = []

    def entries(self):
        return self._entries

    def try_refresh_matching(self, **kwargs):
        self.refresh_calls.append(kwargs)
        return self._refreshed

    def _sync_nous_entry_from_auth_store(self, entry):
        return entry


def _episode_to_python(value):
    """Fixture ``last_s`` -> Python ``last``."""
    if value is None:
        return None
    return {
        "refreshes": value["refreshes"],
        "waits": value["waits"],
        "last": value["last_s"],
    }


def _episode_to_fixture(value):
    """Python ``last`` -> fixture ``last_s``."""
    if value is None:
        return None
    return {
        "refreshes": value["refreshes"],
        "waits": value["waits"],
        "last_s": value["last"],
    }


def _drive_nous_refreshed(facts):
    counts = {
        (provider, entry_id): {"refreshes": refreshes}
        for provider, entry_id, refreshes in facts["counts"]
    }
    agent = _Agent(counts, NOW_S)
    return car.nous_pool_refreshed_this_turn(agent)


def _drive_episode(facts):
    episode = facts["episode"]
    counts = {}
    if episode is not None:
        counts[("nous", "e1")] = _episode_to_python(episode)
    agent = _Agent(counts, facts["now_s"])
    with patch.object(car.time, "monotonic", lambda: facts["now_s"]):
        out = car._episode(agent, "nous", "e1")
    return _episode_to_fixture(out)


def _drive_entry_for(facts):
    pool = _Pool(
        [_Entry(e["id"], e["runtime_api_key"]) for e in facts["entries"]], None
    )
    found = car._entry_for(pool, facts["credential_id"], facts["api_key_hint"])
    if found is None:
        return None
    return [e["id"] for e in facts["entries"]].index(found.id)


def _drive_backoff(facts):
    episode = {"refreshes": 1, "waits": facts["waits"]}
    agent = _Agent({}, NOW_S, swap_ok=facts["swap_succeeds"])
    entries = [_Entry("e1", "key-old")] if facts["adopt_entry"] else []
    pool = _Pool(entries, None)
    seen = {"wait_s": None, "wait_calls": 0}

    def _wait(_agent, seconds):
        seen["wait_calls"] += 1
        seen["wait_s"] = seconds
        return facts["wait_completed"]

    with patch.object(car, "_ra", lambda: SimpleNamespace(logger=_LOG)), patch.object(
        car, "_interruptible_wait", _wait
    ):
        retry, has_retried_429 = car._retry_after_backoff(
            agent,
            pool,
            episode,
            failed_key="key-old",
            entry_id="e1",
            credential_id="e1",
            has_retried_429=False,
        )
    return {
        "retry": retry,
        "has_retried_429": has_retried_429,
        "wait_s": seen["wait_s"],
        "next_waits": episode["waits"],
        "wait_called": seen["wait_calls"] > 0,
        "swap_called": bool(agent.swaps),
    }


def _drive_entitlement(facts):
    agent = _Agent({}, NOW_S, entitlement=facts["entitlement_failure"])
    agent.provider = facts["provider"]
    agent.api_mode = facts["api_mode"]
    return _is_entitlement_403(
        agent, facts["status_code"], dict(facts["error_context"])
    )


def _drive_recover(facts):
    counts = {}
    injected = _episode_to_python(facts["episode"])
    if injected is not None:
        counts[(facts["provider"], "e1")] = injected

    agent = _Agent(
        counts,
        facts["now_s"],
        swap_ok=facts["refresh"]["swap_succeeds"],
        entitlement=facts["entitlement_failure"],
    )
    agent.provider = facts["provider"]
    agent.api_mode = facts["api_mode"]

    entries = [_Entry(e["id"], e["runtime_api_key"]) for e in facts["entries"]]
    raw_refreshed = facts["refresh"]["refreshed"]
    refreshed = (
        _Entry(raw_refreshed["id"], raw_refreshed["runtime_api_key"])
        if raw_refreshed is not None
        else None
    )
    pool = _Pool(entries, refreshed)

    seen = {"wait_calls": 0, "wait_s": None, "rotate_calls": 0}

    def _wait(_agent, seconds):
        seen["wait_calls"] += 1
        seen["wait_s"] = seconds
        return facts["wait_completed"]

    def _rotate(*_args):
        seen["rotate_calls"] += 1
        return facts["rotate_and_swap_succeeds"]

    # Entitlement classification is patched here because the dedicated
    # `entitlement_403` group drives the real _is_entitlement_403 directly.
    with patch.object(car, "_ra", lambda: SimpleNamespace(logger=_LOG)), patch.object(
        car.time, "monotonic", lambda: facts["now_s"]
    ), patch.object(car, "_interruptible_wait", _wait), patch(
        "agent.agent_runtime_helpers._is_entitlement_403",
        lambda _agent, _status, _context: facts["entitlement_failure"],
    ):
        retry, has_retried_429 = car.recover_auth_failure(
            agent,
            pool,
            status_code=facts["status_code"],
            has_retried_429=facts["has_retried_429"],
            error_context=dict(facts["error_context"]),
            api_key_hint=facts["api_key_hint"],
            credential_id=facts["credential_id"],
            rotate_and_swap=_rotate,
        )

    episode_after = counts.get((facts["provider"], "e1"), facts["episode"])
    return {
        "retry": retry,
        "has_retried_429": has_retried_429,
        "episode": _episode_to_fixture(episode_after),
        "wait_s": seen["wait_s"],
        "refresh_called": bool(pool.refresh_calls),
        "rotate_called": seen["rotate_calls"] > 0,
        "wait_called": seen["wait_calls"] > 0,
        "swap_called": bool(agent.swaps),
    }


def _recover_case(
    name,
    *,
    provider="nous",
    status=401,
    hint="key-old",
    cid="e1",
    episode=None,
    refreshed="new",
    wait_ok=True,
    swap_ok=True,
    rotate_ok=True,
    has_retried_429=False,
    entitlement=False,
    error_context=None,
):
    if error_context is None:
        error_context = [["message", "authentication required"]]
    if refreshed == "new":
        refreshed = {"id": "e1", "runtime_api_key": "key-new"}
    elif refreshed == "same":
        refreshed = {"id": "e1", "runtime_api_key": "key-old"}

    facts = {
        "status_code": status,
        "error_context": error_context,
        "entitlement_failure": entitlement,
        "provider": provider,
        "api_mode": "chat_completions",
        "has_retried_429": has_retried_429,
        "api_key_hint": hint,
        "credential_id": cid,
        "entries": [{"id": "e1", "runtime_api_key": "key-old"}],
        "episode": episode,
        "now_s": NOW_S,
        "refresh": {"refreshed": refreshed, "swap_succeeds": swap_ok},
        "rotate_and_swap_succeeds": rotate_ok,
        "wait_completed": wait_ok,
    }
    return {"name": name, "facts": facts, "expected": _drive_recover(facts)}


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── nous_pool_refreshed_this_turn (3) ─────────────────────────────────────
    f["nous_pool_refreshed"] = []
    for name, counts in (
        ("nous_refresh_spent", [["nous", "e1", 1]]),
        ("other_provider_only", [["openai", "e2", 2]]),
        ("empty_counts", []),
    ):
        facts = {"counts": counts}
        f["nous_pool_refreshed"].append(
            {
                "name": name,
                "facts": facts,
                "expected": {"refreshed": _drive_nous_refreshed(facts)},
            }
        )

    # ── _episode (3) ──────────────────────────────────────────────────────────
    f["episode"] = []
    for name, episode, now in (
        ("no_prior_episode", None, NOW_S),
        ("within_idle_window", {"refreshes": 2, "waits": 1, "last_s": 90.0}, NOW_S),
        ("idle_resets_counts", {"refreshes": 2, "waits": 1, "last_s": 10.0}, 200.0),
    ):
        facts = {"episode": episode, "now_s": now}
        f["episode"].append(
            {
                "name": name,
                "facts": facts,
                "expected": {"episode": _drive_episode(facts)},
            }
        )

    # ── _entry_for (3) ────────────────────────────────────────────────────────
    entries = [
        {"id": "e1", "runtime_api_key": "key-a"},
        {"id": "e2", "runtime_api_key": "key-b"},
    ]
    f["entry_for"] = []
    for name, cid, hint in (
        ("by_credential_id", "e2", None),
        ("by_api_key_hint", None, "key-b"),
        ("no_match", "missing", "missing"),
    ):
        facts = {"entries": entries, "credential_id": cid, "api_key_hint": hint}
        f["entry_for"].append(
            {
                "name": name,
                "facts": facts,
                "expected": {"index": _drive_entry_for(facts)},
            }
        )

    # ── _retry_after_backoff (3) ──────────────────────────────────────────────
    f["backoff"] = []
    for name, waits, wait_ok, adopt in (
        ("step_zero", 0, True, False),
        ("schedule_exhausted", 3, True, False),
        ("interrupted", 0, False, False),
    ):
        facts = {
            "waits": waits,
            "wait_completed": wait_ok,
            "swap_succeeds": True,
            "adopt_entry": adopt,
        }
        f["backoff"].append(
            {"name": name, "facts": facts, "expected": _drive_backoff(facts)}
        )

    # ── _is_entitlement_403 (4) ───────────────────────────────────────────────
    f["entitlement_403"] = []
    for name, facts in (
        (
            "agent_hook_wins",
            {
                "entitlement_failure": True,
                "status_code": 401,
                "error_context": [["message", "anything"]],
                "provider": "nous",
                "api_mode": "chat_completions",
            },
        ),
        (
            "org_not_allowed_phrase",
            {
                "entitlement_failure": False,
                "status_code": 403,
                "error_context": [
                    ["message", "OAuth authentication is currently not allowed for this organization"]
                ],
                "provider": "openai",
                "api_mode": "chat_completions",
            },
        ),
        (
            "xai_stale_token_stays_refreshable",
            {
                "entitlement_failure": False,
                "status_code": 403,
                "error_context": [["message", "token [WKE=unauthenticated:abc]"]],
                "provider": "xai-oauth",
                "api_mode": "chat_completions",
            },
        ),
        (
            "xai_plain_403_is_entitlement",
            {
                "entitlement_failure": False,
                "status_code": 403,
                "error_context": [["message", "no subscription"]],
                "provider": "xai-oauth",
                "api_mode": "chat_completions",
            },
        ),
    ):
        f["entitlement_403"].append(
            {
                "name": name,
                "facts": facts,
                "expected": {"entitlement": _drive_entitlement(facts)},
            }
        )

    # ── recover_auth_failure (9) ──────────────────────────────────────────────
    f["recover"] = [
        _recover_case(
            "entitlement_short_circuits", entitlement=True, refreshed=None
        ),
        _recover_case("nous_first_401_refresh_then_swap"),
        _recover_case(
            "nous_second_401_backoff",
            episode={"refreshes": 1, "waits": 0, "last_s": 1.0},
        ),
        _recover_case(
            "nous_same_bearer_backs_off",
            episode={"refreshes": 0, "waits": 0, "last_s": 1.0},
            refreshed="same",
        ),
        _recover_case(
            "backoff_interrupted",
            episode={"refreshes": 1, "waits": 0, "last_s": 1.0},
            wait_ok=False,
        ),
        _recover_case(
            "refresh_failed_rotate_and_swap",
            refreshed=None,
            rotate_ok=True,
            has_retried_429=True,
        ),
        _recover_case(
            "refresh_failed_rotate_declined", refreshed=None, rotate_ok=False
        ),
        _recover_case(
            "non_nous_refresh_cap_exceeded",
            provider="openai",
            episode={"refreshes": 2, "waits": 0, "last_s": 1.0},
        ),
        _recover_case("non_nous_swap_failed", provider="openai", swap_ok=False),
    ]

    total = sum(len(cases) for cases in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(f, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
