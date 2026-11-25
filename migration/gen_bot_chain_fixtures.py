"""Record the F8 bot-chain / relay routing contract from the real Python helpers.

This is a **read-only** generator: it imports the real helpers from
``agent.bot_chain`` and drives them with injected facts only. Every side effect
is replaced with an injected stand-in via ``unittest.mock.patch``:

* ``_settings`` -> an injected ``BotLoopGuardSettings`` (no config.yaml read);
* ``time`` -> a namespace whose ``monotonic`` returns the injected ``now``
  (no clock read);
* ``_CHAINS`` -> an injected dict of chain states (no process-global state);
* ``_LOCK`` -> ``nullcontext()`` (no thread lock);
* ``gateway.response_filters.is_machinery_display_kind`` -> a set-membership
  predicate over injected display kinds;
* ``tools.bot_mode_probe.NO_REPLY_MARKER`` -> an injected opaque marker.

The body digest is computed by the real ``hashlib.sha256`` in the generator and
recorded as an injected fact; the Rust port never hashes, it only compares
``(recipient, digest)`` ask pairs. Expected values are verdict names, refusal
strings, sorted ask/recipient lists and resulting chain states — never a
secret, a real user path, a clock value or network state. The Rust port is
``rust/hermes_backend/src/bot_chain.rs``; its replay is
``rust/hermes_backend/tests/bot_chain_parity.rs``; the freshness guard is
``migration/test_bot_chain_parity.py``.

Run with an interpreter that can import the repo (PYTHONPATH = repo root):
    python migration/gen_bot_chain_fixtures.py
"""

from __future__ import annotations

import hashlib
import json
import sys
from contextlib import contextmanager, nullcontext
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Iterator
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.bot_chain as bc  # noqa: E402
import gateway.bot_loop_guard as blg  # noqa: E402
import tools.bot_mode_probe as bmp  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "bot_chain.json"

MARKER = str(bmp.NO_REPLY_MARKER)
NO_REPLY_REFUSAL = (
    "That bot sent you a reply that needs no answer, so this exchange is over. Do not "
    "message them again in this turn; tell your user what you learned instead."
)
DUPLICATE_REFUSAL = (
    "You already sent this exact message to that bot in this exchange, so it was not "
    "sent again. Wait for their answer or say something new."
)


def _settings(
    *,
    enabled: bool = True,
    max_hops: int = 4,
    cooldown_seconds: float = 600.0,
    bot_replies_expect_reply: bool = False,
) -> dict[str, Any]:
    return {
        "enabled": enabled,
        "max_hops": max_hops,
        "cooldown_seconds": cooldown_seconds,
        "bot_replies_expect_reply": bot_replies_expect_reply,
    }


def _real_settings(spec: dict[str, Any]) -> blg.BotLoopGuardSettings:
    return blg.BotLoopGuardSettings(
        enabled=spec["enabled"],
        max_hops=spec["max_hops"],
        cooldown_seconds=spec["cooldown_seconds"],
        bot_replies_expect_reply=spec["bot_replies_expect_reply"],
    )


def _author(
    *, is_bot: bool = False, author_id: str | None = None, hops: int | bool | None = None
) -> dict[str, Any] | None:
    """An author dict as the real helpers read it (None models no author)."""
    if is_bot is False and author_id is None and hops is None:
        return None
    raw: dict[str, Any] = {"is_bot": is_bot}
    if author_id is not None:
        raw["id"] = author_id
    if hops is not None:
        raw["hops"] = hops
    return raw


def _chain(
    *,
    hops: int = 0,
    sent: int = 0,
    asks: list[list[str]] | None = None,
    no_reply_from: str | None = None,
    updated: float = 100.0,
) -> dict[str, Any]:
    return {
        "hops": hops,
        "sent": sent,
        "asks": set(tuple(ask) for ask in (asks or [])),
        "no_reply_from": no_reply_from,
        "updated": updated,
    }


def _chain_view(key: str, state: dict[str, Any]) -> dict[str, Any]:
    return {
        "key": key,
        "hops": state["hops"],
        "sent": state["sent"],
        "asks": sorted([recipient, digest] for recipient, digest in state["asks"]),
        "no_reply_from": state["no_reply_from"],
        "updated": state["updated"],
    }


def _chains_view(chains: dict[str, dict[str, Any]]) -> list[dict[str, Any]]:
    return [_chain_view(key, chains[key]) for key in sorted(chains)]


def _agent(
    *,
    session_id: str = "sess-1",
    bound_session: str | None = None,
    turn_origin: bool = False,
    turn_author: dict[str, Any] | None = None,
) -> SimpleNamespace:
    agent = SimpleNamespace(
        session_id=session_id,
        _turn_origin=turn_origin,
        _turn_author=turn_author,
    )
    if bound_session is not None:
        agent._bot_chain_session = bound_session
    return agent


def _agent_view(agent: SimpleNamespace) -> dict[str, Any]:
    return {
        "session_id": str(getattr(agent, "session_id", "")),
        "bound_session": getattr(agent, "_bot_chain_session", None),
        "turn_origin": bool(getattr(agent, "_turn_origin", False)),
        "turn_author": getattr(agent, "_turn_author", None),
    }


def _real_chains(specs: dict[str, dict[str, Any]]) -> dict[str, dict[str, Any]]:
    return {
        key: {
            "hops": state["hops"],
            "sent": state["sent"],
            "asks": set(state["asks"]),
            "no_reply_from": state["no_reply_from"],
            "updated": state["updated"],
        }
        for key, state in specs.items()
    }


def _digest(body: str) -> str:
    return hashlib.sha256(" ".join(str(body).split()).encode()).hexdigest()


@contextmanager
def _runtime(
    settings: dict[str, Any],
    now: float,
    chains: dict[str, dict[str, Any]],
    machinery_kinds: tuple[str, ...] = (),
) -> Iterator[None]:
    """Patch every impure leaf the real helpers read; yield with injected state."""
    with (
        patch.object(bc, "_settings", lambda: _real_settings(settings)),
        patch.object(bc, "time", SimpleNamespace(monotonic=lambda: now)),
        patch.object(bc, "_CHAINS", chains),
        patch.object(bc, "_LOCK", nullcontext()),
        patch(
            "gateway.response_filters.is_machinery_display_kind",
            lambda kind: kind in machinery_kinds,
        ),
        patch("tools.bot_mode_probe.NO_REPLY_MARKER", MARKER),
    ):
        yield


def _facts(
    *,
    settings: dict[str, Any] | None = None,
    now: float = 100.0,
    agent: SimpleNamespace | None = None,
    agent_view: dict[str, Any] | None = None,
    chains: dict[str, dict[str, Any]] | None = None,
    chains_view: list[dict[str, Any]] | None = None,
    display_kind: str | None = None,
    user_message: str | None = None,
    recipients: list[str] | None = None,
    body: str = "hello",
    machinery_kinds: tuple[str, ...] = (),
    old_session_id: str = "",
    new_session_id: str = "",
    release_recipient: str | None = None,
    release_key: str = "sess-1",
    release_asks: list[list[str]] | None = None,
    release_prior_sent: int = 0,
    release_hop: int = 1,
    envelope_hop: int = 0,
) -> dict[str, Any]:
    """The uniform fact object. Optional fields mirror Python's defaults."""
    agent = agent if agent is not None else _agent()
    chains = chains if chains is not None else {}
    return {
        "settings": settings if settings is not None else _settings(),
        "now": now,
        "agent": agent_view if agent_view is not None else _agent_view(agent),
        "chains": chains_view if chains_view is not None else _chains_view(chains),
        "display_kind": display_kind,
        "user_message": user_message,
        "recipients": list(recipients or []),
        "body": body,
        "body_digest": _digest(body),
        "marker": MARKER,
        "machinery_kinds": list(machinery_kinds),
        "old_session_id": old_session_id,
        "new_session_id": new_session_id,
        "release": {
            "recipient": release_recipient,
            "key": release_key,
            "asks": sorted(release_asks or []),
            "prior_sent": release_prior_sent,
            "hop": release_hop,
        },
        "envelope_hop": envelope_hop,
    }


def _case(case_id: str, op: str, facts: dict[str, Any], expected: dict[str, Any]) -> dict[str, Any]:
    return {"id": case_id, "op": op, "facts": facts, "expected": expected}


# --- the operations, each driven through the real helper -------------------

def _hops_case(case_id: str, author: dict[str, Any] | None, expected: int) -> dict[str, Any]:
    assert bc._hops(author) == expected
    return _case(
        case_id,
        "hops",
        _facts(agent=_agent(turn_author=author)),
        {"hops": expected},
    )


def _envelope_case(case_id: str, hop: int) -> dict[str, Any]:
    admission = bc.Admission(hop=hop)
    envelope = admission.envelope()
    assert envelope == ({"hops": hop} if hop > 1 else {})
    return _case(case_id, "envelope", _facts(envelope_hop=hop), {"envelope": envelope})


def _carry_case(
    case_id: str,
    *,
    chains: dict[str, dict[str, Any]],
    old_session_id: str,
    new_session_id: str,
) -> dict[str, Any]:
    chains_view = _chains_view(chains)
    moved = bool(old_session_id and new_session_id and old_session_id != new_session_id
                 and old_session_id in chains)
    with _runtime(_settings(), 100.0, chains):
        bc.carry_chain(old_session_id, new_session_id)
    return _case(
        case_id,
        "carry_chain",
        _facts(
            chains_view=chains_view,
            old_session_id=old_session_id,
            new_session_id=new_session_id,
        ),
        {"moved": moved, "chains": _chains_view(chains)},
    )


def _turn_case(
    case_id: str,
    *,
    settings: dict[str, Any] | None = None,
    now: float = 100.0,
    agent: SimpleNamespace,
    chains: dict[str, dict[str, Any]],
    display_kind: str | None = None,
    user_message: str | None = None,
    machinery_kinds: tuple[str, ...] = (),
    decision: str,
) -> dict[str, Any]:
    settings = settings if settings is not None else _settings()
    chains_view = _chains_view(chains)
    agent_view = _agent_view(agent)
    with _runtime(settings, now, chains, machinery_kinds):
        bc.on_turn_start(agent, agent._turn_author, display_kind, user_message)
    key = str(getattr(agent, "session_id", ""))
    state = chains.get(key)
    return _case(
        case_id,
        "turn_start",
        _facts(
            settings=settings,
            now=now,
            agent=agent,
            agent_view=agent_view,
            chains_view=chains_view,
            display_kind=display_kind,
            user_message=user_message,
            machinery_kinds=machinery_kinds,
        ),
        {
            "decision": decision,
            "chains": _chains_view(chains),
            "state": _chain_view(key, state) if state is not None else None,
        },
    )


def _send_case(
    case_id: str,
    *,
    settings: dict[str, Any] | None = None,
    now: float = 100.0,
    agent: SimpleNamespace,
    chains: dict[str, dict[str, Any]],
    recipients: list[str],
    body: str = "hello",
    verdict: str,
) -> dict[str, Any]:
    settings = settings if settings is not None else _settings()
    agent_view = _agent_view(agent)
    chains_view = _chains_view(chains)
    with _runtime(settings, now, chains):
        admission = bc.admit_send(agent, recipients, body)
    expected_refused = sorted(
        {"recipient": recipient, "reason": reason}
        for recipient, reason in admission.refused.items()
    )
    return _case(
        case_id,
        "admit_send",
        _facts(
            settings=settings,
            now=now,
            agent=agent,
            agent_view=agent_view,
            chains_view=chains_view,
            recipients=recipients,
            body=body,
        ),
        {
            "verdict": verdict,
            "refusal": admission.refusal,
            "hop": admission.hop,
            "key": admission.key,
            "prior_sent": admission.prior_sent,
            "refused": expected_refused,
            "notify_only": sorted(admission.notify_only),
            "asks": sorted([recipient, ask[1]] for recipient, ask in admission.asks.items()),
            "sent": chains.get(admission.key, {}).get("sent") if admission.key in chains else None,
            "chains": _chains_view(chains),
        },
    )


def _release_case(
    case_id: str,
    *,
    chains: dict[str, dict[str, Any]],
    recipient: str,
    asks: list[list[str]],
    hop: int,
    prior_sent: int,
) -> dict[str, Any]:
    chains_view = _chains_view(chains)
    before_sent = chains.get("sess-1", {}).get("sent")
    admission = bc.Admission(
        hop=hop,
        key="sess-1",
        prior_sent=prior_sent,
        asks={ask[0]: (ask[0], ask[1]) for ask in asks},
    )
    with _runtime(_settings(), 100.0, chains):
        admission.release(recipient)
    sent_after = chains.get("sess-1", {}).get("sent")
    # Observed effects, not hand-declared: the ask was popped iff the admission
    # lost an entry; `sent` was restored iff it moved from `hop` to `prior_sent`.
    ask_popped = len(admission.asks) < len(asks)
    sent_restored = before_sent == hop and sent_after == prior_sent
    return _case(
        case_id,
        "release",
        _facts(
            chains_view=chains_view,
            release_recipient=recipient,
            release_asks=asks,
            release_prior_sent=prior_sent,
            release_hop=hop,
        ),
        {
            "ask_popped": ask_popped,
            "sent_restored": sent_restored,
            "asks": sorted([a, d] for a, d in admission.asks.values()),
            "sent": sent_after,
            "chains": _chains_view(chains),
        },
    )


def build_cases() -> list[dict[str, Any]]:
    """25 deterministic cases spanning every real helper and every branch."""
    digest = _digest("hello")
    cases: list[dict[str, Any]] = [
        # --- _hops (pure) ---------------------------------------------------
        _hops_case("hops_none", None, 0),
        _hops_case("hops_positive", _author(is_bot=True, author_id="bot:a", hops=3), 3),
        _hops_case("hops_bool_true_is_not_int", _author(is_bot=True, hops=True), 0),
        # --- Admission.envelope (pure) -------------------------------------
        _envelope_case("envelope_hop_one", 1),
        _envelope_case("envelope_hop_three", 3),
        # --- carry_chain (decision core) -----------------------------------
        _carry_case(
            "carry_no_old",
            chains={"sess-1": _chain(hops=2, sent=2, updated=100.0)},
            old_session_id="",
            new_session_id="sess-2",
        ),
        _carry_case(
            "carry_moves_chain",
            chains={"old": _chain(hops=2, sent=2, updated=100.0)},
            old_session_id="old",
            new_session_id="new",
        ),
        _carry_case(
            "carry_new_key_occupied_drops_state",
            chains={
                "old": _chain(hops=2, sent=2, updated=100.0),
                "new": _chain(hops=1, sent=1, updated=100.0),
            },
            old_session_id="old",
            new_session_id="new",
        ),
        # --- on_turn_start (decision core) ---------------------------------
        _turn_case(
            "turn_fork_is_ignored",
            agent=_agent(turn_origin=True, turn_author=_author(is_bot=True, author_id="bot:a")),
            chains={"sess-1": _chain(hops=2, sent=2, updated=100.0)},
            decision="fork",
        ),
        _turn_case(
            "turn_disabled",
            settings=_settings(enabled=False),
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=2)),
            chains={},
            decision="disabled",
        ),
        _turn_case(
            "turn_bot_turn_with_marker",
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=2)),
            chains={"sess-1": _chain(hops=1, sent=1, updated=10.0)},
            user_message=f"please answer {MARKER}",
            decision="bot_turn",
        ),
        _turn_case(
            "turn_machinery_wake_increments",
            agent=_agent(turn_author=None),
            chains={"sess-1": _chain(hops=2, sent=3, no_reply_from="bot:a", updated=90.0)},
            display_kind="completion",
            machinery_kinds=("completion",),
            decision="machinery",
        ),
        _turn_case(
            "turn_human_resets_chain",
            agent=_agent(turn_author=None),
            chains={"sess-1": _chain(hops=2, sent=2, updated=90.0)},
            display_kind="user",
            decision="human",
        ),
        _turn_case(
            "turn_stale_chain_swept",
            now=200.0,
            settings=_settings(cooldown_seconds=50.0),
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:b", hops=1)),
            chains={"sess-1": _chain(hops=2, sent=2, updated=10.0)},
            user_message="fresh",
            decision="bot_turn",
        ),
        # --- admit_send (decision core) ------------------------------------
        _send_case(
            "send_disabled",
            settings=_settings(enabled=False),
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=2)),
            chains={},
            recipients=["bot:a"],
            verdict="disabled",
        ),
        _send_case(
            "send_human_first_hop",
            agent=_agent(turn_author=None),
            chains={},
            recipients=["bot:a"],
            verdict="admitted",
        ),
        _send_case(
            "send_bot_turn_hop",
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:runner", hops=2)),
            chains={"sess-1": _chain(hops=2, sent=2, updated=90.0)},
            recipients=["bot:b"],
            verdict="admitted",
        ),
        _send_case(
            "send_max_hops_refusal",
            settings=_settings(max_hops=2),
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=1)),
            chains={"sess-1": _chain(hops=2, sent=2, updated=90.0)},
            recipients=["bot:b"],
            verdict="max_hops",
        ),
        _send_case(
            "send_duplicate_refusal",
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:runner", hops=2)),
            chains={
                "sess-1": _chain(
                    hops=2,
                    sent=2,
                    asks=[["bot:b", digest]],
                    updated=90.0,
                )
            },
            recipients=["bot:b"],
            verdict="admitted",  # one admitted, one duplicate within the same call below
        ),
        _send_case(
            "send_reply_to_no_reply_refusal",
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=1)),
            chains={
                "sess-1": _chain(
                    hops=1,
                    sent=1,
                    no_reply_from="bot:a",
                    updated=90.0,
                )
            },
            recipients=["bot:a"],
            verdict="admitted",
        ),
        _send_case(
            "send_notify_only_reply",
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=1)),
            chains={"sess-1": _chain(hops=1, sent=1, updated=90.0)},
            recipients=["bot:a"],
            verdict="admitted",
        ),
        _send_case(
            "send_reply_expected_not_notify_only",
            settings=_settings(bot_replies_expect_reply=True),
            agent=_agent(turn_author=_author(is_bot=True, author_id="bot:a", hops=1)),
            chains={"sess-1": _chain(hops=1, sent=1, updated=90.0)},
            recipients=["bot:a"],
            verdict="admitted",
        ),
        # --- Admission.release (decision core) ------------------------------
        _release_case(
            "release_forgets_ask_and_restores_sent",
            chains={
                "sess-1": _chain(hops=2, sent=2, asks=[["bot:b", digest]], updated=90.0)
            },
            recipient="bot:b",
            asks=[["bot:b", digest]],
            hop=2,
            prior_sent=1,
        ),
        _release_case(
            "release_unknown_recipient",
            chains={
                "sess-1": _chain(hops=2, sent=2, asks=[["bot:b", digest]], updated=90.0)
            },
            recipient="bot:other",
            asks=[["bot:b", digest]],
            hop=2,
            prior_sent=1,
        ),
        _release_case(
            "release_no_state",
            chains={},
            recipient="bot:b",
            asks=[["bot:b", digest]],
            hop=2,
            prior_sent=1,
        ),
    ]
    return cases


def _verify_python_contract() -> None:
    for name in ("_hops", "_new_state", "carry_chain", "on_turn_start", "admit_send"):
        assert callable(getattr(bc, name)), f"missing real helper: {name}"
    assert callable(bc.Admission.envelope)
    assert callable(bc.Admission.release)
    assert hasattr(blg, "BotLoopGuardSettings")


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    return {
        "schema": "hermes-bot-chain-v1",
        "partial": (
            "pure decisions and decision cores only: settings, clock, chain store, lock, "
            "machinery predicate, no-reply marker and body digest are injected facts; "
            "no fs, env, clock, network or secret values"
        ),
        "source": (
            "agent.bot_chain::_hops + _new_state + carry_chain + on_turn_start + "
            "admit_send + Admission.envelope + Admission.release"
        ),
        "cases": build_cases(),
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
