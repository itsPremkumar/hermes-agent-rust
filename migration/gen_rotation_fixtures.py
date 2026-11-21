"""Record deterministic credential-rotation fixtures from pinned Python pure helpers (F3-Rotation).

Every case is side-effect free: the clock, the failure facts, the injected RNG
seed and the seeded rows are plain values. The Rust port in
``rust/hermes_providers/src/rotation.rs`` replays them byte-equal. No real
auth.json/env reads, no HTTP, no file writes and no tokens appear in the
fixtures.

Sources (all pure helpers in ``agent/credential_pool*.py``):
  * ``credential_pool.py::_exhausted_ttl`` / ``_exhausted_until`` / ``_MARK_OK``
    / ``_is_sole_credential`` — cooldown + reclaim rules.
  * ``credential_pool_selection.py::CredentialPoolSelectionMixin._strategy_pick``
    and ``_record_pick`` — fill_first / round_robin / least_used / random
    (the RNG is injected by patching ``random.choice`` with a deterministic LCG
    that the Rust port mirrors exactly).
  * ``credential_pool.py::_upsert_entry`` — seeding precedence (auth.json rows
    are the durable base; env rows upsert by ``source``).
  * ``_TERMINAL_AUTH_REASONS`` / ``CREDENTIAL_PERSIST_FAILED_REASON`` — DEAD
    transitions.

The ``sink`` cases describe the Rust-only ``CredentialSink`` injection seam and
are recorded from the tiny reference contract at the bottom of this file (there
is no Python equivalent — no real persistence is exercised).
"""

from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

import agent.credential_pool as cp
import agent.credential_pool_selection as sel

OUT = Path(__file__).resolve().parent / "fixtures" / "rotation.json"

NOW_MS = 1_700_000_000_000
NOW_S = NOW_MS / 1000

_MASK = (1 << 64) - 1
_LCG_A = 6364136223846793005
_LCG_C = 1442695040888963407


def _seeded_choice(seed: int):
    """Deterministic stand-in for ``random.choice``; mirrors Rust ``seeded_choice``."""
    state = seed & _MASK

    def choice(seq):
        nonlocal state
        state = (state * _LCG_A + _LCG_C) & _MASK
        return seq[(state >> 33) % len(seq)]

    return choice


def _pc(
    id: str,
    source: str,
    *,
    provider: str = "openai",
    auth_type: str = "api_key",
    status: str | None = "ok",
    priority: int = 0,
    status_at_s: float | None = None,
    error_code: int | None = None,
    failure_reason: str | None = None,
    request_count: int = 0,
) -> cp.PooledCredential:
    extra: dict = {}
    if failure_reason is not None:
        extra["failure_reason"] = failure_reason
    return cp.PooledCredential(
        provider=provider,
        id=id,
        label=source,
        auth_type=auth_type,
        priority=priority,
        source=source,
        access_token="tok",
        last_status=status,
        last_status_at=status_at_s,
        last_error_code=error_code,
        extra=extra,
        request_count=request_count,
    )


def _sole(entries: list) -> bool:
    """Mirror ``CredentialPool._is_sole_credential``."""
    return sum(1 for e in entries if e.last_status != cp.STATUS_DEAD) <= 1


def _until(entry, sole: bool):
    """Mirror ``_exhausted_until`` for an entry (seconds or None)."""
    return cp._exhausted_until(entry, sole_credential=sole)


def _fact(entry, sole: bool) -> dict:
    """Flatten a PooledCredential to the Rust ``PoolEntry`` wire shape."""
    until = _until(entry, sole) if entry.last_status == cp.STATUS_EXHAUSTED else None
    return {
        "id": entry.id,
        "provider": entry.provider,
        "auth_type": entry.auth_type,
        "status": entry.last_status or "ok",
        "priority": entry.priority,
        "cooldown_until_ms": int(round(until * 1000)) if until is not None else 0,
        "source": entry.source,
        "request_count": entry.request_count,
    }


class _SelectionHarness(sel.CredentialPoolSelectionMixin):
    """Minimal storage shim so the real mixin methods can run without a pool/file."""

    def __init__(self, strategy: str, entries: list):
        self._strategy = strategy
        self._entries = list(entries)
        self._current_id = None

    def _adopt(self, entry, *, persist: bool = True, **updates):
        # Mirror CredentialPool._adopt: replace + swap into the entries list.
        updated = replace(entry, **updates)
        for idx, current in enumerate(self._entries):
            if current.id == entry.id:
                self._entries[idx] = updated
                break
        return updated

    def _persist(self, **kwargs):
        return None

    def _find(self, predicate):
        return next((e for e in self._entries if predicate(e)), None)


def _select_case(strategy: str, seed: int | None, specs: list[dict]) -> dict:
    entries = [_pc(**spec) for spec in specs]
    sole = _sole(entries)
    facts = [_fact(e, sole) for e in entries]
    available = [
        e
        for e in entries
        if e.last_status != cp.STATUS_DEAD
        and (
            e.last_status != cp.STATUS_EXHAUSTED
            or (u := _until(e, sole)) is None
            or NOW_S >= u
        )
    ]
    id_to_idx = {e.id: idx for idx, e in enumerate(entries)}
    with patch.object(sel.random, "choice", _seeded_choice(seed or 0)):
        harness = _SelectionHarness(strategy, entries)
        chosen = harness._strategy_pick(available) if available else None
        chosen_idx = id_to_idx[chosen.id] if chosen is not None else None
        if chosen is not None:
            harness._record_pick(chosen, available, count=True)
    return {
        "strategy": strategy,
        "seed": seed,
        "now_ms": NOW_MS,
        "entries": facts,
        "expected_index": chosen_idx,
        "post_priorities": [e.priority for e in harness._entries],
        "post_counts": [e.request_count for e in harness._entries],
    }


def _mark_case(spec: dict, failure: dict, sole: bool) -> dict:
    entry = _pc(**spec)
    code = failure["error_code"]
    reason = failure["reason"]
    failure_reason = failure["failure_reason"]
    terminal = (
        entry.last_status == cp.STATUS_DEAD
        or (code == 401 and reason in cp._TERMINAL_AUTH_REASONS)
        or reason == cp.CREDENTIAL_PERSIST_FAILED_REASON
    )
    status = cp.STATUS_DEAD if terminal else cp.STATUS_EXHAUSTED
    if terminal:
        cooldown = 0
    elif failure.get("reset_at_ms") is not None:
        cooldown = failure["reset_at_ms"]
    else:
        cooldown = NOW_MS + cp._exhausted_ttl(
            code, sole_credential=sole, failure_reason=failure_reason
        ) * 1000
    expected = _fact(entry, sole)
    expected["status"] = status
    expected["cooldown_until_ms"] = cooldown
    return {
        "entry": _fact(entry, sole),
        "failure": failure,
        "now_ms": NOW_MS,
        "sole": sole,
        "expected": expected,
    }


def _reclaim_case(specs: list[dict]) -> dict:
    entries = [_pc(**spec) for spec in specs]
    sole = _sole(entries)
    out = []
    for entry in entries:
        if entry.last_status == cp.STATUS_EXHAUSTED:
            until = _until(entry, sole)
            if until is not None and NOW_S >= until:
                entry = replace(entry, **cp._MARK_OK)
        out.append(entry)
    return {
        "entries": [_fact(e, sole) for e in entries],
        "now_ms": NOW_MS,
        "sole": sole,
        "expected": [_fact(e, sole) for e in out],
    }


def _seed_case(provider: str, auth_specs: list[dict], env_specs: list[dict]) -> dict:
    base = [cp.PooledCredential.from_dict(provider, dict(s)) for s in auth_specs]
    base_sole = _sole(base)
    auth_facts = [_fact(e, base_sole) for e in base]
    env_facts = [
        {
            "id": s["id"],
            "source": s["source"],
            "priority": s.get("priority", 0),
            "auth_type": s.get("auth_type", cp.AUTH_TYPE_API_KEY),
            "status": s.get("last_status", "ok"),
            "cooldown_until_ms": 0,
            "request_count": 0,
            "provider": provider,
        }
        for s in env_specs
    ]
    active: list[str] = []
    changes: list[bool] = []
    for payload in env_specs:
        changed = cp._upsert_entry(base, provider, payload["source"], dict(payload))
        if payload["source"] not in active:
            active.append(payload["source"])
        changes.append(bool(changed))
    return {
        "provider": provider,
        "auth_json_entries": auth_facts,
        "env_entries": env_facts,
        "expected_entries": [_fact(e, _sole(base)) for e in base],
        "changed": any(changes),
        "active_sources": active,
        "per_upsert_changed": changes,
    }


def _sink_case(intents: list[dict], fail_closed: bool) -> dict:
    """Tiny pure contract for the Rust-only sink seam (no Python production analog)."""
    recorded = [] if fail_closed else [dict(i) for i in intents]
    return {
        "fail_closed": fail_closed,
        "intents": intents,
        "expected_recorded": recorded,
        "expected_ok": not fail_closed,
    }


def main() -> None:
    f: dict = {}

    # ── selection (strategies from agent/credential_pool_selection.py) ────────
    f["select"] = [
        _select_case(
            "fill_first",
            None,
            [
                {"id": "a", "source": "env:A", "priority": 0},
                {"id": "b", "source": "env:B", "priority": 1},
                {"id": "c", "source": "manual", "priority": 2},
            ],
        ),
        _select_case(
            "fill_first",
            None,
            [
                {"id": "dead", "source": "env:D", "priority": 0, "status": cp.STATUS_DEAD},
                {"id": "cooldown", "source": "env:C", "priority": 1,
                 "status": cp.STATUS_EXHAUSTED, "status_at_s": NOW_S - 10,
                 "error_code": 429},
                {"id": "free", "source": "env:F", "priority": 2},
            ],
        ),
        _select_case(
            "fill_first",
            None,
            [
                {"id": "expired", "source": "env:E", "priority": 0,
                 "status": cp.STATUS_EXHAUSTED, "status_at_s": NOW_S - 5000,
                 "error_code": 401},
                {"id": "free", "source": "env:F", "priority": 1},
            ],
        ),
        _select_case(
            "round_robin",
            None,
            [
                {"id": "a", "source": "env:A", "priority": 0},
                {"id": "b", "source": "env:B", "priority": 1},
                {"id": "c", "source": "env:C", "priority": 2},
            ],
        ),
        _select_case(
            "round_robin",
            None,
            [
                {"id": "a", "source": "env:A", "priority": 4},
                {"id": "b", "source": "env:B", "priority": 7},
                {"id": "dead", "source": "env:D", "priority": 9, "status": cp.STATUS_DEAD},
            ],
        ),
        _select_case(
            "least_used",
            None,
            [
                {"id": "a", "source": "env:A", "priority": 0, "request_count": 7},
                {"id": "b", "source": "env:B", "priority": 1, "request_count": 2},
                {"id": "c", "source": "env:C", "priority": 2, "request_count": 2},
            ],
        ),
        _select_case(
            "least_used",
            None,
            [
                {"id": "a", "source": "env:A", "priority": 0, "request_count": 5},
                {"id": "b", "source": "env:B", "priority": 1, "request_count": 1,
                 "status": cp.STATUS_EXHAUSTED, "status_at_s": NOW_S - 10,
                 "error_code": 429},
            ],
        ),
        _select_case(
            "random",
            12345,
            [
                {"id": "a", "source": "env:A", "priority": 0},
                {"id": "b", "source": "env:B", "priority": 1},
                {"id": "c", "source": "env:C", "priority": 2},
                {"id": "d", "source": "env:D", "priority": 3},
            ],
        ),
        _select_case(
            "random",
            987654321,
            [
                {"id": "x", "source": "env:X", "priority": 0},
                {"id": "y", "source": "env:Y", "priority": 1},
                {"id": "z", "source": "env:Z", "priority": 2, "status": cp.STATUS_DEAD},
            ],
        ),
    ]

    # ── mark_exhausted (TTL / DEAD rules from credential_pool.py) ─────────────
    f["mark_exhausted"] = [
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 401, "reason": None, "failure_reason": None, "reset_at_ms": None},
            False,
        ),
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 429, "reason": None, "failure_reason": None, "reset_at_ms": None},
            False,
        ),
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 429, "reason": None, "failure_reason": None, "reset_at_ms": None},
            True,
        ),
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 402, "reason": None, "failure_reason": "billing", "reset_at_ms": None},
            True,
        ),
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 403, "reason": None, "failure_reason": "billing_unverified",
             "reset_at_ms": None},
            False,
        ),
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 500, "reason": None, "failure_reason": None,
             "reset_at_ms": NOW_MS + 45_000},
            True,
        ),
        _mark_case(
            {"id": "a", "source": "env:A"},
            {"error_code": 401, "reason": "invalid_grant", "failure_reason": None,
             "reset_at_ms": None},
            False,
        ),
        _mark_case(
            {"id": "a", "source": "env:A", "status": cp.STATUS_DEAD},
            {"error_code": 429, "reason": None, "failure_reason": None, "reset_at_ms": None},
            True,
        ),
    ]

    # ── reclaim (_MARK_OK on elapsed cooldown; DEAD never revives) ────────────
    f["reclaim"] = [
        _reclaim_case(
            [
                {"id": "elapsed", "source": "env:A", "status": cp.STATUS_EXHAUSTED,
                 "status_at_s": NOW_S - 5000, "error_code": 401},
                {"id": "active", "source": "env:B", "status": cp.STATUS_EXHAUSTED,
                 "status_at_s": NOW_S - 10, "error_code": 429},
                {"id": "dead", "source": "env:D", "status": cp.STATUS_DEAD},
                {"id": "ok", "source": "env:O"},
            ]
        ),
        _reclaim_case(
            [
                {"id": "elapsed", "source": "env:A", "status": cp.STATUS_EXHAUSTED,
                 "status_at_s": NOW_S - 5000, "error_code": 429},
                {"id": "billing", "source": "env:B", "status": cp.STATUS_EXHAUSTED,
                 "status_at_s": NOW_S - 5000, "error_code": 402,
                 "failure_reason": "billing"},
            ]
        ),
    ]

    # ── seeding precedence (_upsert_entry: auth.json base + env upsert) ───────
    f["seeding"] = [
        _seed_case(
            "openai",
            [
                {"id": "d1", "source": "env:OPENAI_API_KEY", "priority": 0,
                 "auth_type": "api_key", "access_token": "tok"},
            ],
            [
                {"id": "d1", "source": "env:OPENAI_API_KEY", "priority": 0,
                 "auth_type": "oauth", "access_token": "tok", "last_status": "ok"},
            ],
        ),
        _seed_case(
            "openai",
            [
                {"id": "d1", "source": "manual", "priority": 0},
            ],
            [
                {"id": "e1", "source": "env:NEW_KEY", "priority": 5,
                 "auth_type": "api_key", "access_token": "tok", "last_status": "ok"},
            ],
        ),
        _seed_case(
            "openai",
            [
                {"id": "d1", "source": "env:A", "priority": 0, "access_token": "tok"},
                {"id": "dup", "source": "env:A", "priority": 1, "access_token": "tok"},
            ],
            [
                {"id": "d1", "source": "env:A", "priority": 0,
                 "auth_type": "api_key", "access_token": "tok", "last_status": "ok"},
            ],
        ),
        _seed_case(
            "anthropic",
            [
                {"id": "d1", "source": "hermes_pkce", "priority": 0,
                 "auth_type": "oauth", "access_token": "tok"},
            ],
            [
                {"id": "e1", "source": "env:ANTHROPIC_TOKEN", "priority": 4,
                 "auth_type": "api_key", "access_token": "tok", "last_status": "ok"},
                {"id": "e2", "source": "claude_code", "priority": 3,
                 "auth_type": "oauth", "access_token": "tok", "last_status": "ok"},
            ],
        ),
    ]

    # ── sink seam (Rust-only injection contract) ─────────────────────────────
    replace_intent = {
        "kind": "replace",
        "entries": [{"id": "a", "source": "env:A"}, {"id": "b", "source": "env:B"}],
    }
    remove_intent = {"kind": "remove", "ids": ["dead"]}
    f["sink"] = [
        _sink_case([replace_intent, remove_intent], False),
        _sink_case([replace_intent], True),
    ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    total = sum(len(cases) for cases in f.values())
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
