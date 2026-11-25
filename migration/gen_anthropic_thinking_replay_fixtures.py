"""Record deterministic Anthropic thinking-rejection replay decisions from pinned Python.

Source of truth: ``agent/anthropic_thinking_replay.py`` — all 12 real defs:
``_fingerprint``, ``tracks_rejected_thinking``, ``rejected_thinking_fingerprints``,
``session_rejected_thinking``, ``_bind``, ``_rejected``, ``_persist``,
``_mirrored_readable_thinking``, ``strip_rejected_thinking``,
``apply_rejected_thinking_suppression``, ``remember_rejected_thinking`` and
``carry_rejected_thinking_to_session``.

The module is a turn-loop concern: it reads agent/session attributes, persists
model-config, installs attributes, clears a usage anchor and calls sibling
endpoint/redaction helpers. Those observations are replaced here by pure seams
and literal injected facts (fake writer/interface, fake carrier lookup, fake
redactor and anchor recorder), so each recorded case is closed: no env, config,
clock, filesystem, network, credential or LLM is touched. Every expected value
comes from the REAL helper with those seams installed.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_anthropic_thinking_replay_fixtures.py

Rust replay: ``rust/hermes_providers/tests/anthropic_thinking_replay_parity.rs``.
Freshness: ``migration/test_anthropic_thinking_replay_parity.py``.
"""

from __future__ import annotations

import copy
import hashlib
import json
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

from agent import agent_init_session as init_session
from agent import anthropic_message_convert as convert
from agent import anthropic_thinking_policy as policy
from agent import anthropic_thinking_replay as replay
from agent import redact as redact_mod
from agent import usage_anchor as usage_anchor_mod

OUT = Path(__file__).resolve().parent / "fixtures" / "anthropic_thinking_replay.json"

# Fact keys recorded for every case. Keep in sync with Rust `ReplayFacts::from_value`
# and the freshness allowlist in test_anthropic_thinking_replay_parity.py.
FACT_KEYS = (
    "fingerprint_block",
    "api_mode",
    "route",
    "session_id",
    "cached",
    "persisted_raw",
    "old_session_id",
    "old_cached",
    "old_persisted_raw",
    "persist_disabled",
    "patcher_available",
    "has_compressor",
    "bind_rejected",
    "strip_rejected",
    "messages",
    "mirror_redacted",
    "mirror_redacted_forced",
)
CACHE_KEYS = ("session_id", "rejected")
MESSAGE_KEYS = ("message", "carrier")

# Carrier lookup keyed by message identity: `_mirrored_readable_thinking` receives
# a deep copy from each helper, so copies are registered immediately before each call.
_CARRIER_BY_ID: dict[int, list[dict[str, Any]]] = {}


def _think(signature: str, text: str = "thinking") -> dict[str, Any]:
    return {"type": "thinking", "thinking": text, "signature": signature}


def _redacted(data: str) -> dict[str, Any]:
    return {"type": "redacted_thinking", "data": data}


def _text(text: str) -> dict[str, Any]:
    return {"type": "text", "text": text}


FP_A = replay._fingerprint(_think("sig-A", "visible-A"))
FP_B = replay._fingerprint(_think("sig-B", "visible-B"))
FP_C = replay._fingerprint(_redacted("data-C"))
MIRROR = "visible-A\n\nvisible-B"


def _message(blocks: list[dict[str, Any]], *, role: str = "assistant", **extra: Any) -> dict[str, Any]:
    message: dict[str, Any] = {"role": role, "anthropic_content_blocks": blocks}
    message.update(extra)
    return message


def _mf(message: dict[str, Any], carrier: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    return {"message": message, "carrier": carrier if carrier is not None else []}


def _case(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "fingerprint_block": None,
        "api_mode": None,
        "route": "",
        "session_id": "s-current",
        "cached": None,
        "persisted_raw": [],
        "old_session_id": "s-old",
        "old_cached": None,
        "old_persisted_raw": [],
        "persist_disabled": False,
        "patcher_available": True,
        "has_compressor": True,
        "bind_rejected": [],
        "strip_rejected": None,
        "messages": [],
        "mirror_redacted": None,
        "mirror_redacted_forced": None,
    }
    if set(overrides) - set(FACT_KEYS):
        raise AssertionError(f"{name}: unknown fact keys {set(overrides) - set(FACT_KEYS)}")
    facts.update(overrides)
    return {"name": name, "facts": facts}


STRIP_BLOCKS = [_think("sig-A", "visible-A"), _text("preamble"), _think("sig-B", "visible-B")]
REMEMBER_BLOCKS = [_redacted("data-C"), _text("preamble")]

# --- deterministic cases ------------------------------------------------------
# Fingerprint edges (6), track gating (4), session/persist decisions (5),
# strip/suppression (4), remember (2) and carry (4).
CASES: list[dict[str, Any]] = [
    _case("fp-thinking-signature", fingerprint_block=_think("sig-1")),
    _case("fp-redacted-data", fingerprint_block=_redacted("data-1")),
    _case("fp-empty-signature", fingerprint_block={"type": "thinking", "signature": ""}),
    _case("fp-missing-signature", fingerprint_block={"type": "thinking"}),
    _case("fp-non-thinking", fingerprint_block=_text("hello")),
    _case("fp-non-dict", fingerprint_block="not-a-block"),
    _case("tracks-native", api_mode="anthropic_messages", route="native"),
    _case("tracks-minimax", api_mode="anthropic_messages", route="minimax"),
    _case("tracks-other-mode", api_mode="chat_completions", route="native"),
    _case("tracks-third-party", api_mode="anthropic_messages", route="third_party"),
    _case(
        "cached-match-wins",
        cached={"session_id": "s-current", "rejected": [FP_A]},
        persisted_raw=[FP_B],
    ),
    _case(
        "cached-mismatch-falls-back",
        cached={"session_id": "s-old", "rejected": [FP_A]},
        persisted_raw=[FP_B],
    ),
    _case("persisted-non-list", persisted_raw="not-a-list"),
    _case("persist-disabled", persist_disabled=True, bind_rejected=[FP_A]),
    _case(
        "persist-no-patcher",
        patcher_available=False,
        has_compressor=False,
        bind_rejected=[FP_A],
    ),
    _case(
        "strip-selective",
        strip_rejected=[FP_A],
        mirror_redacted="[REDACTED]\n\n[REDACTED]",
        mirror_redacted_forced="[FORCED]",
        messages=[_mf(_message(STRIP_BLOCKS, reasoning=MIRROR), STRIP_BLOCKS)],
    ),
    _case(
        "strip-all-no-rejected",
        strip_rejected=None,
        mirror_redacted="[REDACTED]\n\n[REDACTED]",
        mirror_redacted_forced="[FORCED]",
        messages=[
            _mf(_message(STRIP_BLOCKS, reasoning_content="[FORCED]"), STRIP_BLOCKS)
        ],
    ),
    _case(
        "apply-tracks-off",
        api_mode="chat_completions",
        route="native",
        persisted_raw=[FP_A],
        messages=[_mf(_message(STRIP_BLOCKS), STRIP_BLOCKS)],
    ),
    _case(
        "apply-rejected-empty",
        api_mode="anthropic_messages",
        route="native",
        persisted_raw=[],
        messages=[_mf(_message(STRIP_BLOCKS), STRIP_BLOCKS)],
    ),
    _case(
        "apply-rejected-hit",
        api_mode="anthropic_messages",
        route="native",
        persisted_raw=[FP_A],
        messages=[_mf(_message(STRIP_BLOCKS), STRIP_BLOCKS)],
    ),
    _case(
        "remember-current-union",
        api_mode="anthropic_messages",
        route="native",
        persisted_raw=[FP_A],
        messages=[_mf(_message(REMEMBER_BLOCKS), REMEMBER_BLOCKS)],
    ),
    _case(
        "remember-no-signatures",
        api_mode="anthropic_messages",
        route="native",
        messages=[_mf(_message([_text("preamble")]))],
    ),
    _case(
        "carry-cached-hit",
        old_cached={"session_id": "s-old", "rejected": [FP_A]},
        persisted_raw=[FP_B],
    ),
    _case("carry-empty-old", old_persisted_raw=[]),
    _case("carry-persisted-old", old_persisted_raw=[FP_B], persisted_raw=[FP_A]),
]

assert len(CASES) == 25
assert all(isinstance(fp, str) and len(fp) == 64 for fp in (FP_A, FP_B, FP_C))


# --- seams --------------------------------------------------------------------

class _Compressor:
    pass


class _SessionDb:
    pass


_UNSET = object()


class _Agent:
    def __init__(self, facts: dict[str, Any], cached: dict[str, Any] | None = _UNSET) -> None:
        self.api_mode = facts["api_mode"]
        self.base_url = "https://injected.invalid"  # never read: route is injected
        self.model = "injected-model"
        self.session_id = facts["session_id"]
        self._session_db = _SessionDb()
        self._persist_disabled = facts["persist_disabled"]
        self.context_compressor = _Compressor() if facts["has_compressor"] else None
        # `_UNSET` means "use the case's normal holder tuple"; an explicit None
        # (the carry helper's old-session observation) means no tuple at all.
        binding = facts["cached"] if cached is _UNSET else cached
        if binding is not None:
            self._anthropic_rejected_thinking = (
                binding["session_id"],
                set(binding["rejected"]),
            )


def _new_sink() -> dict[str, list[Any]]:
    return {"writes": [], "anchors": []}


@contextmanager
def _patched(facts: dict[str, Any], sink: dict[str, list[Any]]) -> Iterator[None]:
    """Replace impure sibling seams with deterministic recorders for one call."""

    class _Sessions:
        def get_model_config_value(self, sid: Any, key: str, default: Any) -> Any:
            # The carry helper asks about the old session; everything else asks
            # about the current one. Absent/null stands in for a failed getter.
            if sid == facts["old_session_id"] and sid != facts["session_id"]:
                return copy.deepcopy(facts["old_persisted_raw"])
            return copy.deepcopy(facts["persisted_raw"])

        def patch_model_config(self, sid: Any, patch: dict[str, Any]) -> None:
            sink["writes"].append((sid, copy.deepcopy(patch)))

    class _Store:
        def __init__(self) -> None:
            self.sessions = _Sessions()
            if not facts["patcher_available"]:
                self.sessions.patch_model_config = None  # type: ignore[assignment]

    def _writer(persistence: Any, store: Any) -> _Store:
        return _Store()

    def _interface(agent: Any) -> _Store:
        return _Store()

    def _carrier(message: dict[str, Any]) -> tuple[bool, list[dict[str, Any]]]:
        return False, copy.deepcopy(_CARRIER_BY_ID.get(id(message), []))

    def _redact(text: str, *, force: bool = False, **_kwargs: Any) -> str:
        return facts["mirror_redacted_forced"] if force else facts["mirror_redacted"]

    def _anchor(agent: Any, anchor: Any, **_kwargs: Any) -> None:
        sink["anchors"].append(anchor)

    patches = [
        (policy, "anthropic_thinking_route", lambda base_url, model: facts["route"]),
        (init_session, "writer_interface", _writer),
        (init_session, "agent_interface", _interface),
        (convert, "assistant_replay_carrier", _carrier),
        (redact_mod, "redact_sensitive_text", _redact),
        (usage_anchor_mod, "set_usage_anchor", _anchor),
    ]
    saved = [(module, name, getattr(module, name)) for module, name, _ in patches]
    try:
        for module, name, replacement in patches:
            setattr(module, name, replacement)
        yield
    finally:
        for module, name, original in reversed(saved):
            setattr(module, name, original)


def _register(messages: list[dict[str, Any]], facts: dict[str, Any]) -> None:
    _CARRIER_BY_ID.clear()
    for message, meta in zip(messages, facts["messages"]):
        _CARRIER_BY_ID[id(message)] = copy.deepcopy(meta["carrier"])


def _shared(agent: _Agent) -> bool:
    compressor = agent.context_compressor
    if compressor is None:
        return False
    bound = getattr(agent, "_anthropic_rejected_thinking", None)
    return bound is not None and getattr(compressor, "_anthropic_rejected_thinking", None) is bound


def _persist_result(sink: dict[str, list[Any]], session_id: Any) -> dict[str, Any]:
    writes = sink["writes"]
    return {
        "write": bool(writes),
        "session_id": session_id,
        "config": copy.deepcopy(writes[0][1]) if writes else None,
    }


def _binding(bound: tuple[Any, set[str]], shared: bool) -> dict[str, Any]:
    return {
        "session_id": bound[0],
        "rejected": sorted(bound[1]),
        "compressor_shared": shared,
    }


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute all 12 outputs through the REAL helpers with pure seams."""
    expected: dict[str, Any] = {}

    expected["fingerprint"] = replay._fingerprint(copy.deepcopy(facts["fingerprint_block"]))

    with _patched(facts, _new_sink()):
        expected["tracks_rejected_thinking"] = replay.tracks_rejected_thinking(_Agent(facts))

    with _patched(facts, _new_sink()):
        expected["rejected_fingerprints"] = sorted(
            replay.rejected_thinking_fingerprints(object(), facts["session_id"], persistence=object())
        )

    with _patched(facts, _new_sink()):
        holder = _Agent(facts)
        expected["session_rejected_thinking"] = sorted(
            replay.session_rejected_thinking(holder, object(), facts["session_id"], persistence=object())
        )

    sink = _new_sink()
    with _patched(facts, sink):
        agent = _Agent(facts)
        replay._bind(agent, facts["session_id"], set(facts["bind_rejected"]))
        expected["bind"] = _binding(agent._anthropic_rejected_thinking, _shared(agent))

    with _patched(facts, _new_sink()):
        agent = _Agent(facts)
        current = replay._rejected(agent)
        expected["rejected"] = {
            "session_id": agent.session_id,
            "rejected": sorted(current),
            "binding": _binding(agent._anthropic_rejected_thinking, _shared(agent)),
        }

    sink = _new_sink()
    with _patched(facts, sink):
        agent = _Agent(facts)
        replay._persist(agent, set(facts["bind_rejected"]))
        expected["persist"] = _persist_result(sink, agent.session_id)

    if facts["messages"]:
        mirrors = [copy.deepcopy(meta["message"]) for meta in facts["messages"][:1]]
        _register(mirrors, facts)
        with _patched(facts, _new_sink()):
            expected["mirrored_readable_thinking"] = replay._mirrored_readable_thinking(mirrors[0])
    else:
        expected["mirrored_readable_thinking"] = None

    copies = [copy.deepcopy(meta["message"]) for meta in facts["messages"]]
    _register(copies, facts)
    strip_rejected = set(facts["strip_rejected"]) if facts["strip_rejected"] is not None else None
    with _patched(facts, _new_sink()):
        removed = [replay.strip_rejected_thinking(message, strip_rejected) for message in copies]
    expected["strip"] = [
        {"removed": count, "message": message} for count, message in zip(removed, copies)
    ]

    copies = [copy.deepcopy(meta["message"]) for meta in facts["messages"]]
    _register(copies, facts)
    with _patched(facts, _new_sink()):
        expected["apply_suppression"] = replay.apply_rejected_thinking_suppression(
            _Agent(facts), copies
        )

    copies = [copy.deepcopy(meta["message"]) for meta in facts["messages"]]
    _register(copies, facts)
    sink = _new_sink()
    with _patched(facts, sink):
        agent = _Agent(facts)
        removed = replay.remember_rejected_thinking(agent, copies)
    seen: set[str] = set()
    for meta in facts["messages"]:
        message = meta["message"]
        if not isinstance(message, dict):
            continue
        for key in replay._CARRIERS:
            blocks = message.get(key)
            if not isinstance(blocks, list):
                continue
            for block in blocks:
                fingerprint = replay._fingerprint(block)
                if fingerprint is not None:
                    seen.add(fingerprint)
    expected["remember"] = {
        "current": sorted(seen),
        "removed": removed,
        "anchor_cleared": bool(sink["anchors"]),
        "persist": _persist_result(sink, agent.session_id),
    }

    sink = _new_sink()
    before = None  # carry observes the old-session tuple, not the holder's one
    with _patched(facts, sink):
        agent = _Agent(facts, cached=facts["old_cached"])
        before = getattr(agent, "_anthropic_rejected_thinking", None)
        replay.carry_rejected_thinking_to_session(agent, facts["old_session_id"])
    bound = getattr(agent, "_anthropic_rejected_thinking", None)
    # `_bind` installs a fresh tuple: identity change means carry actually ran.
    carried = bound is not None and bound is not before
    expected["carry"] = {
        "carried": carried,
        "rejected": sorted(bound[1]) if carried else [],
        "binding": _binding(bound, _shared(agent)) if carried else None,
        "persist": _persist_result(sink, agent.session_id),
    }
    return expected


def build_cases() -> list[dict[str, Any]]:
    """Rebuild the whole deterministic fixture from the pinned Python."""
    return [{**case, "expected": _expected(case["facts"])} for case in CASES]


def _verify_python_contract() -> None:
    """Pin the real helpers' semantics (a source change must fail the guard)."""
    assert replay._MODEL_CONFIG_KEY == "_anthropic_rejected_thinking"
    assert replay._CARRIERS == (
        "reasoning_details",
        "anthropic_content_blocks",
        "_anthropic_content_blocks",
    )
    assert replay._fingerprint(_think("sig-1")) == hashlib.sha256(b"thinking\0sig-1").hexdigest()
    assert replay._fingerprint(_redacted("d")) == hashlib.sha256(b"redacted_thinking\0d").hexdigest()
    assert replay._fingerprint({"type": "thinking", "signature": ""}) is None
    assert replay._fingerprint({"type": "thinking"}) is None
    assert replay._fingerprint(_text("hello")) is None
    assert replay._fingerprint("not-a-block") is None
    assert set(policy.SIGNED_REPLAY_ROUTES) == {"native", "minimax"}


def main() -> None:
    _verify_python_contract()
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
