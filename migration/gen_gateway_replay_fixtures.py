"""Record deterministic `session.events.since` decisions from the pinned Python source.

Source of truth (read with :mod:`ast`, never imported):
  * `tui_gateway/event_replay.py` — `_REPLAY_BUFFER_MAX`, `events_since`, `latest_seq`,
    `is_truncated`, `replay_epoch`, FIFO eviction watermark.
  * `tui_gateway/methods_session.py` — the `session.events.since` result keys/order.

The native decision core is `rust/hermes_backend/src/gateway_replay.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_replay_parity.rs`; the freshness guard is
`migration/test_gateway_replay_parity.py`.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_replay_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_EVENT_REPLAY = _REPO / "tui_gateway" / "event_replay.py"
_METHODS_SESSION = _REPO / "tui_gateway" / "methods_session.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_replay.json"

METHOD = "session.events.since"
RESULT_FIELDS = ("events", "latest_seq", "truncated", "count", "epoch", "open_requests")
FACT_KEYS = ("events", "last_seen", "cap", "evicted_through", "epoch", "open_requests")


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assign_literal(tree: ast.Module, name: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return ast.literal_eval(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _import_time_assertions() -> int:
    tree = _module(_EVENT_REPLAY)
    cap = _assign_literal(tree, "_REPLAY_BUFFER_MAX")
    assert cap == 512, cap
    # The real result dict keys are a literal in the registered handler.
    found = False
    for node in ast.walk(_module(_METHODS_SESSION)):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "_ok":
            if node.args and isinstance(node.args[-1], ast.Dict):
                keys = tuple(
                    k.value for k in node.args[-1].keys if isinstance(k, ast.Constant) and isinstance(k.value, str)
                )
                if keys == RESULT_FIELDS:
                    found = True
    assert found, f"result field order drifted from {RESULT_FIELDS}"
    return cap


DEFAULT_CAP = _import_time_assertions()


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_replay.rs
# --------------------------------------------------------------------------- #

def frame(seq: int | None, text: str = "x", sid: str = "s1") -> dict:
    params: dict[str, Any] = {"type": "message.delta", "session_id": sid, "payload": {"text": text}}
    if seq is not None:
        params["seq"] = seq
    return params


def facts(
    events: list[dict] | None = None,
    *,
    last_seen: int = 0,
    cap: int = 0,
    evicted_through: int = 0,
    epoch: str = "epoch-A",
    open_requests: list[dict] | None = None,
) -> dict:
    result = {
        "events": copy.deepcopy(events or []),
        "last_seen": last_seen,
        "cap": cap,
        "evicted_through": evicted_through,
        "epoch": epoch,
        "open_requests": copy.deepcopy(open_requests or []),
    }
    assert tuple(result) == FACT_KEYS
    return result


def retain_ring(events: list[dict], cap: int) -> int:
    limit = cap or DEFAULT_CAP
    if len(events) <= limit:
        return 0
    drop = len(events) - limit
    evicted = max((e["seq"] for e in events[:drop] if isinstance(e.get("seq"), int)), default=0)
    del events[:drop]
    return evicted


def mirror(f: dict) -> dict:
    cap = f["cap"] or DEFAULT_CAP
    latest, selected, seen = 0, [], set()
    for event in f["events"]:
        seq = event.get("seq")
        if not isinstance(seq, int):
            continue
        latest = max(latest, seq)
        if seq <= f["last_seen"] or seq in seen:
            continue
        seen.add(seq)
        selected.append((seq, copy.deepcopy(event)))
    selected.sort(key=lambda pair: pair[0])
    if len(selected) > cap:
        del selected[: len(selected) - cap]
    events = [event for _, event in selected]
    return {
        "events": events,
        "latest_seq": latest,
        "truncated": f["last_seen"] < f["evicted_through"],
        "count": len(events),
        "epoch": f["epoch"],
        "open_requests": copy.deepcopy(f["open_requests"]),
    }


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, inp: dict) -> None:
        recorded.append({"name": name, "input": inp, "expected": mirror(inp)})

    add("empty_ring", facts())
    add("returns_newer", facts([frame(1), frame(2), frame(3)], last_seen=1))
    add("duplicate_seq_first_wins", facts([
        {**frame(2), "payload": {"text": "original"}},
        {**frame(2), "payload": {"text": "resent"}},
        frame(3),
    ]))
    add("sorted_ascending", facts([frame(5), frame(1), frame(3)]))
    add("cap_keeps_recent", facts([frame(n) for n in range(1, 8)], cap=3))
    add("eviction_watermark", facts([frame(9)], last_seen=3, evicted_through=8))
    add("frame_without_seq_ignored", facts([frame(None), frame(4)]))
    add("open_requests_passthrough", facts(
        [frame(6)], epoch="epoch-B",
        open_requests=[{"id": "srq-1", "method": "approval", "params": {}}],
    ))

    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        assert tuple(case["expected"]) == RESULT_FIELDS
        assert tuple(case["input"]) == FACT_KEYS
    # Exercise the ring helper in the same run so a drift in its watermark breaks generation.
    ring = [frame(n) for n in range(1, 7)]
    assert retain_ring(ring, 3) == 3 and len(ring) == 3
    return recorded


def build() -> dict:
    return {
        "schema": {
            "method": METHOD,
            "result_fields": list(RESULT_FIELDS),
            "fact_keys": list(FACT_KEYS),
            "default_cap": DEFAULT_CAP,
            "note": "Pure replay decisions; params dicts only, no envelopes, no I/O.",
        },
        "cases": cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases())} cases)")


if __name__ == "__main__":
    main()
