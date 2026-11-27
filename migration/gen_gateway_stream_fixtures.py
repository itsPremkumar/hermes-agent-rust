"""Record deterministic assistant-stream → canonical-turn-event cases for the Rust gateway.

The fixture is derived *read-only* from the pinned sources named below. Every shape is read with
:mod:`ast` or literal source assertions (no import of a gateway service, no pydantic, no socket, no
clock). The cases themselves are pure value-in / value-out pairs mirroring
``rust/hermes_backend/src/gateway_stream.rs``:

* ``tui_gateway/contracts/events.py`` — ``StreamDeltaPayload`` / ``MessageDeltaPayload`` /
  ``MessageCompletePayload`` field order, ``TurnStatus`` values, event names;
* ``tui_gateway/prompt_turn.py`` — the empty-chunk drop, ``{"text": delta}`` + optional
  ``rendered``, and the ``{"text", "usage", "status"}`` emitter order;
* ``tui_gateway/methods_prompt.py`` — the non-terminal ``{"status": "streaming"}`` reply and the
  terminal error callback (a receipt ask belongs to the terminal edge);
* ``tui_gateway/contracts/canonical.py`` — ``PromptReceiptParams`` / ``PromptReceiptResult`` and
  the ``AdmissionStatus.status`` Literal;
* ``gateway/session_controls.py::receipt`` — ``include_result`` only on status ``terminal``;
* ``website/docs/developer-guide/rust-gateway-wiring.md`` §6.1 — the ordered frame sequence.

Writes ``migration/fixtures/gateway_stream.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_stream_parity.rs``; the freshness guard is
``migration/test_gateway_stream_parity.py``.

Run with the pinned test python:
    <test python> migration/gen_gateway_stream_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
EVENTS = _REPO / "tui_gateway" / "contracts" / "events.py"
CANONICAL = _REPO / "tui_gateway" / "contracts" / "canonical.py"
PROMPT_TURN = _REPO / "tui_gateway" / "prompt_turn.py"
METHODS_PROMPT = _REPO / "tui_gateway" / "methods_prompt.py"
SESSION_CONTROLS = _REPO / "gateway" / "session_controls.py"
WIRING_DOC = _REPO / "website" / "docs" / "developer-guide" / "rust-gateway-wiring.md"
FIXTURE = _REPO / "migration" / "fixtures" / "gateway_stream.json"

JSONRPC = "2.0"

# Fact-shape allowlists. Every entry is checked against a real source below; the Rust module
# repeats them as constants and the parity test cross-checks both sides.
COMPLETION_STATUSES = ["complete", "error", "interrupted"]
ADMISSION_STATUSES = ["queued", "started", "unknown", "terminal"]
TERMINAL_RECEIPT_STATUSES = ["terminal", "unknown"]
DELTA_PAYLOAD_FIELDS = ["text", "rendered", "verbose", "turn_id", "segment", "offset"]
COMPLETE_PAYLOAD_FIELDS = ["text", "usage", "status"]
RECEIPT_PARAM_FIELDS = ["session_id", "admission_id", "include_result"]
STREAM_FACT_KEYS = [
    "fragments",
    "rendered",
    "verbose",
    "turn_id",
    "segment",
    "offset",
    "session_id",
    "admission_id",
    "next_seq",
    "usage",
    "completion_status",
    "receipt_status",
    "prompt_receipt_capable",
    "include_result",
    "replay_epoch",
    "authority_epoch",
    "execution_generation",
    "receipt_request_id",
]


# --------------------------------------------------------------------------- #
# Read-only shape extraction
# --------------------------------------------------------------------------- #


def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _class(path: Path, name: str) -> ast.ClassDef:
    for node in _tree(path).body:
        if isinstance(node, ast.ClassDef) and node.name == name:
            return node
    raise AssertionError(f"{path.name}: class {name} not found")


def _class_fields(path: Path, name: str) -> list[str]:
    """Annotated, directly-declared fields (inheritance is composed by the caller)."""
    fields: list[str] = []
    for stmt in _class(path, name).body:
        if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            fields.append(stmt.target.id)
    return fields


def _literal_union(path: Path, name: str, field: str) -> list[str]:
    for stmt in _class(path, name).body:
        if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            if stmt.target.id != field:
                continue
            annotation = stmt.annotation
            assert isinstance(annotation, ast.Subscript), (name, field)
            assert isinstance(annotation.value, ast.Name) and annotation.value.id == "Literal"
            assert isinstance(annotation.slice, ast.Tuple)
            return [element.value for element in annotation.slice.elts if isinstance(element, ast.Constant)]
    raise AssertionError(f"{path.name}: {name}.{field} not found")


def _enum_values(path: Path, name: str) -> list[str]:
    values: list[str] = []
    for stmt in _class(path, name).body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
            and isinstance(stmt.value, ast.Constant)
            and isinstance(stmt.value.value, str)
        ):
            values.append(stmt.value.value)
    return values


def _event_names(path: Path) -> list[str]:
    names: list[str] = []
    for node in ast.walk(_tree(path)):
        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "event"
            and node.args
            and isinstance(node.args[0], ast.Constant)
        ):
            names.append(node.args[0].value)
    return names


def _canonical_method_names(path: Path) -> list[str]:
    names: list[str] = []
    for node in ast.walk(_tree(path)):
        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "canonical_method"
            and node.args
            and isinstance(node.args[0], ast.Constant)
        ):
            names.append(node.args[0].value)
    return names


def _assert_tokens(path: Path, tokens: list[str]) -> str:
    text = path.read_text(encoding="utf-8")
    for token in tokens:
        assert token in text, f"{path.name}: pinned token missing: {token!r}"
    return text


def _verify_shapes() -> dict[str, Any]:
    """Cross-check every allowlist against the real sources; fail loudly on drift."""
    stream_delta_fields = _class_fields(EVENTS, "StreamDeltaPayload")
    message_delta_own = _class_fields(EVENTS, "MessageDeltaPayload")
    assert stream_delta_fields == ["text", "rendered", "verbose"]
    assert message_delta_own == ["text", "turn_id", "segment", "offset"]
    composed_delta = stream_delta_fields + [field for field in message_delta_own if field not in stream_delta_fields]
    assert composed_delta == DELTA_PAYLOAD_FIELDS

    complete_fields = _class_fields(EVENTS, "MessageCompletePayload")
    assert complete_fields[:3] == COMPLETE_PAYLOAD_FIELDS, complete_fields
    assert _enum_values(EVENTS, "TurnStatus") == COMPLETION_STATUSES

    receipt_params = _class_fields(CANONICAL, "PromptReceiptParams")
    receipt_extra = _class_fields(CANONICAL, "PromptReceiptResult")
    assert receipt_params == RECEIPT_PARAM_FIELDS
    assert receipt_extra == ["result", "usage"]
    assert _literal_union(CANONICAL, "AdmissionStatus", "status") == ADMISSION_STATUSES
    assert "prompt.receipt" in _canonical_method_names(CANONICAL)

    events = _event_names(EVENTS)
    assert "message.delta" in events and "message.complete" in events

    # The emitters: empty chunk dropped, `{"text": delta}` + `rendered`; complete text is the
    # accumulated full string with usage/status beside it. methods_prompt.py's submit reply is
    # explicitly non-terminal (`streaming`) — the receipt ask belongs to the terminal callback.
    _assert_tokens(
        PROMPT_TURN,
        [
            "if not delta:",
            'payload = {"text": delta}',
            'payload["rendered"] = r',
            '"text": raw, "usage": _get_usage(agent), "status": status',
        ],
    )
    _assert_tokens(
        METHODS_PROMPT,
        [
            '"status": "streaming"',
            "_emit_terminal_turn_error(",
            '"code": "agent_init_failed"',
        ],
    )
    _assert_tokens(
        SESSION_CONTROLS,
        [
            "params.get('include_result') is True and receipt.status == 'terminal'",
            "out['result'] = saved['result']",
            "out['usage'] = saved.get('usage') or {}",
        ],
    )
    doc = WIRING_DOC.read_text(encoding="utf-8")
    section = doc[doc.index("**Exact frame sequence for one canonical turn**") :]
    for token in ("message.delta", "message.complete", "prompt.receipt", "include_result?"):
        assert token in section, token

    return {
        "stream_delta_fields": stream_delta_fields,
        "message_delta_own_fields": message_delta_own,
        "message_delta_composed_fields": composed_delta,
        "message_complete_fields": complete_fields,
        "turn_status_values": _enum_values(EVENTS, "TurnStatus"),
        "prompt_receipt_params": receipt_params,
        "prompt_receipt_result_extra": receipt_extra,
        "admission_status_literal": _literal_union(CANONICAL, "AdmissionStatus", "status"),
        "event_names": [name for name in events if name in ("message.delta", "message.complete")],
    }


# --------------------------------------------------------------------------- #
# Pure case builders (mirror the Rust folds exactly)
# --------------------------------------------------------------------------- #


def _utf16_units(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def _defaults() -> dict[str, Any]:
    return {
        "fragments": [],
        "rendered": None,
        "verbose": False,
        "turn_id": None,
        "segment": None,
        "offset": None,
        "session_id": "sid",
        "admission_id": "adm-1",
        "next_seq": 1,
        "usage": None,
        "completion_status": "complete",
        "receipt_status": "queued",
        "prompt_receipt_capable": True,
        "include_result": False,
        "replay_epoch": "epoch-1",
        "authority_epoch": 1,
        "execution_generation": None,
        "receipt_request_id": "r-receipt",
    }


def _facts(**overrides: Any) -> dict[str, Any]:
    row = _defaults()
    row.update(overrides)
    return row


def _from_value(raw: dict[str, Any]) -> dict[str, Any]:
    """Mirror ``StreamFacts::from_value`` including its Python-like defaults."""
    defaults = _defaults()
    out: dict[str, Any] = {}
    fragments: list[str | None] = []
    for item in raw.get("fragments") or []:
        if isinstance(item, str):
            fragments.append(item)
        elif item is None:
            fragments.append(None)
    out["fragments"] = fragments
    out["rendered"] = raw.get("rendered") if isinstance(raw.get("rendered"), str) else None
    out["verbose"] = raw.get("verbose") is True
    out["turn_id"] = raw.get("turn_id") if isinstance(raw.get("turn_id"), str) else None
    for key in ("segment", "offset"):
        value = raw.get(key)
        out[key] = value if isinstance(value, int) and not isinstance(value, bool) else None
    for key in ("session_id", "admission_id", "completion_status", "receipt_status", "replay_epoch", "receipt_request_id"):
        out[key] = raw.get(key) if isinstance(raw.get(key), str) else ""
    next_seq = raw.get("next_seq")
    out["next_seq"] = (
        next_seq if isinstance(next_seq, int) and not isinstance(next_seq, bool) else 1
    )
    out["usage"] = raw.get("usage")
    out["completion_status"] = out["completion_status"] or defaults["completion_status"]
    out["prompt_receipt_capable"] = raw.get("prompt_receipt_capable") is not False
    out["include_result"] = raw.get("include_result") is True
    epoch = raw.get("authority_epoch")
    out["authority_epoch"] = (
        epoch if isinstance(epoch, int) and not isinstance(epoch, bool) else 0
    )
    generation = raw.get("execution_generation")
    out["execution_generation"] = generation if isinstance(generation, int) and not isinstance(generation, bool) else None
    out["receipt_request_id"] = out["receipt_request_id"] or defaults["receipt_request_id"]
    return out


def _chunk(facts: dict[str, Any]) -> tuple[list[dict[str, Any]], str, int]:
    deltas: list[dict[str, Any]] = []
    accumulated = ""
    seq = facts["next_seq"]
    sent = 0
    segment = facts["segment"]
    for fragment in facts["fragments"]:
        if fragment == "":
            continue
        if fragment is None:
            deltas.append(
                {
                    "seq": seq,
                    "text": None,
                    "rendered": None,
                    "verbose": None,
                    "turn_id": facts["turn_id"],
                    "segment": segment,
                    "offset": facts["offset"],
                }
            )
            seq += 1
            segment = None if segment is None else segment + 1
            sent = 0
        else:
            deltas.append(
                {
                    "seq": seq,
                    "text": fragment,
                    "rendered": facts["rendered"],
                    "verbose": True if facts["verbose"] else None,
                    "turn_id": facts["turn_id"],
                    "segment": segment,
                    "offset": None if facts["offset"] is None else facts["offset"] + sent,
                }
            )
            accumulated += fragment
            sent += _utf16_units(fragment)
            seq += 1
    return deltas, accumulated, seq


def _delta_payload(delta: dict[str, Any]) -> dict[str, Any]:
    payload: dict[str, Any] = {"text": delta["text"]}
    for field in DELTA_PAYLOAD_FIELDS[1:]:
        if delta[field] is not None:
            payload[field] = delta[field]
    return payload


def _complete(final_text: str, facts: dict[str, Any]) -> dict[str, Any]:
    return {"text": final_text, "usage": facts["usage"], "status": facts["completion_status"]}


def _receipt(facts: dict[str, Any]) -> dict[str, Any]:
    skip = lambda reason: {"Skip": {"reason": reason}}
    if facts["prompt_receipt_capable"] is not True:
        return skip("not_capable")
    if facts["receipt_status"] not in ADMISSION_STATUSES:
        return skip("unknown_status")
    if facts["receipt_status"] not in TERMINAL_RECEIPT_STATUSES:
        return skip("non_terminal")
    if not facts["session_id"]:
        return skip("missing_session_id")
    if not facts["admission_id"]:
        return skip("missing_admission_id")
    params: dict[str, Any] = {
        "session_id": facts["session_id"],
        "admission_id": facts["admission_id"],
    }
    if facts["include_result"] is True and facts["receipt_status"] == "terminal":
        params["include_result"] = True
    return {"Emit": {"params": params}}


def _wire(frame: dict[str, Any], facts: dict[str, Any]) -> dict[str, Any]:
    if frame["kind"] == "prompt.receipt":
        return {
            "jsonrpc": JSONRPC,
            "id": facts["receipt_request_id"],
            "method": "prompt.receipt",
            "params": frame["payload"],
        }
    return {
        "jsonrpc": JSONRPC,
        "method": "event",
        "params": {
            "type": frame["kind"],
            "session_id": facts["session_id"],
            "payload": frame["payload"],
            "seq": frame["seq"],
            "replay_epoch": facts["replay_epoch"],
            "authority_epoch": facts["authority_epoch"],
            "execution_generation": facts["execution_generation"],
            "admission_id": facts["admission_id"],
        },
    }


def _plan(facts: dict[str, Any]) -> dict[str, Any]:
    refused = lambda reason: {"Refused": {"reason": reason}}
    if not facts["session_id"]:
        return refused("missing_session_id")
    if not facts["admission_id"]:
        return refused("missing_admission_id")
    if facts["next_seq"] == 0:
        return refused("invalid_seq")
    if facts["completion_status"] not in COMPLETION_STATUSES:
        return refused("invalid_completion_status")

    deltas, final_text, seq = _chunk(facts)
    frames: list[dict[str, Any]] = [
        {"kind": "message.delta", "seq": delta["seq"], "payload": _delta_payload(delta)}
        for delta in deltas
    ]
    frames.append({"kind": "message.complete", "seq": seq, "payload": _complete(final_text, facts)})
    seq += 1
    receipt = _receipt(facts)
    if "Emit" in receipt:
        frames.append({"kind": "prompt.receipt", "seq": None, "payload": receipt["Emit"]["params"]})
    for frame in frames:
        frame["wire"] = _wire(frame, facts)
    return {
        "Planned": {
            "plan": {
                "session_id": facts["session_id"],
                "admission_id": facts["admission_id"],
                "delta_count": len(deltas),
                "final_text": final_text,
                "next_seq": seq,
                "prompt_receipt": receipt,
                "frames": frames,
            }
        }
    }


# --------------------------------------------------------------------------- #
# Case sets
# --------------------------------------------------------------------------- #


def _chunk_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        facts = _from_value(raw or {})
        deltas, text, seq = _chunk(facts)
        cases.append(
            {
                "name": name,
                "facts": raw or {},
                "expected_deltas": deltas,
                "expected_text": text,
                "expected_next_seq": seq,
            }
        )

    add("plain-two-fragments", {"fragments": ["Hello, ", "world"]})
    add("empty-fragments-dropped", {"fragments": ["", "a", "", "b"], "next_seq": 3})
    add(
        "null-boundary",
        {"fragments": ["one", None, "two"], "next_seq": 1, "segment": 2, "offset": 5},
    )
    add("all-empty", {"fragments": ["", ""], "next_seq": 7})
    add("unicode-utf16-offset", {"fragments": ["A\U0001f600", "B"], "offset": 0})
    add(
        "rendered-verbose-turn-id",
        {"fragments": ["x"], "rendered": "<b>x</b>", "verbose": True, "turn_id": "turn-1"},
    )
    add("leading-boundary", {"fragments": [None, "hi"]})
    add("no-fragments", {})
    return cases


def _complete_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, text: str, facts: dict[str, Any]) -> None:
        cases.append(
            {"name": name, "final_text": text, "facts": facts, "expected": _complete(text, _from_value(facts))}
        )

    add("basic", "Hello, world", {"usage": {"input_tokens": 10}, "completion_status": "complete"})
    add("empty-text", "", {"usage": None, "completion_status": "interrupted"})
    add("error-with-usage", "partial", {"usage": {"output_tokens": 2}, "completion_status": "error"})
    add("accumulated-across-boundary", "onetwo", {"usage": {"total": 5}})
    add("default-status", "hi", {})
    return cases


def _receipt_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        cases.append({"name": name, "facts": raw or {}, "expected": _receipt(_from_value(raw or {}))})

    add("terminal-emit", _facts(receipt_status="terminal"))
    add("terminal-include-result", _facts(receipt_status="terminal", include_result=True))
    add("unknown-emit", _facts(receipt_status="unknown"))
    add("unknown-include-result-omitted", _facts(receipt_status="unknown", include_result=True))
    add("queued-skip", _facts(receipt_status="queued"))
    add("started-skip", _facts(receipt_status="started"))
    add("not-capable", _facts(receipt_status="terminal", prompt_receipt_capable=False))
    add("unknown-status-string", _facts(receipt_status="mystery"))
    add("missing-session", _facts(receipt_status="terminal", session_id=""))
    add("missing-admission", _facts(receipt_status="terminal", admission_id=""))
    add("defaults", {})
    return cases


def _plan_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        cases.append({"name": name, "facts": raw or {}, "expected": _plan(_from_value(raw or {}))})

    add("queued-two-deltas", _facts(fragments=["Hello, ", "world"], usage={"input_tokens": 10}))
    add(
        "terminal-with-receipt",
        _facts(
            fragments=["one", "two"],
            receipt_status="terminal",
            include_result=True,
            usage={"input_tokens": 4},
        ),
    )
    add(
        "unknown-with-receipt",
        _facts(fragments=["partial"], receipt_status="unknown", completion_status="error"),
    )
    add(
        "empty-and-boundary",
        _facts(fragments=["", "one", None, "", "two"], next_seq=9),
    )
    add(
        "stamped-segments",
        _facts(
            fragments=["a\U0001f600", None, "b"],
            next_seq=4,
            segment=2,
            offset=7,
            turn_id="turn-9",
            rendered="<b>a</b>",
            verbose=True,
            completion_status="interrupted",
            receipt_status="terminal",
            authority_epoch=3,
            execution_generation=7,
            replay_epoch="epoch-9",
            receipt_request_id="r-9",
        ),
    )
    add("no-deltas", _facts(fragments=[]))
    add(
        "terminal-not-capable",
        _facts(fragments=["x"], receipt_status="terminal", prompt_receipt_capable=False),
    )
    add("missing-session", {})
    add("missing-admission", _facts(admission_id=""))
    add("invalid-seq", _facts(next_seq=0))
    add("invalid-completion-status", _facts(completion_status="mystery"))
    return cases


def build_fixture() -> dict[str, Any]:
    shapes = _verify_shapes()
    chunk_cases = _chunk_cases()
    complete_cases = _complete_cases()
    receipt_cases = _receipt_cases()
    plan_cases = _plan_cases()
    total = sum(len(group) for group in (chunk_cases, complete_cases, receipt_cases, plan_cases))
    return {
        "meta": {
            "sources": {
                "events": "tui_gateway/contracts/events.py",
                "canonical": "tui_gateway/contracts/canonical.py",
                "prompt_turn": "tui_gateway/prompt_turn.py",
                "methods_prompt": "tui_gateway/methods_prompt.py",
                "session_controls": "gateway/session_controls.py",
                "wiring_doc": "website/docs/developer-guide/rust-gateway-wiring.md",
            },
            "jsonrpc": JSONRPC,
            "completion_statuses": COMPLETION_STATUSES,
            "admission_statuses": ADMISSION_STATUSES,
            "terminal_receipt_statuses": TERMINAL_RECEIPT_STATUSES,
            "delta_payload_fields": DELTA_PAYLOAD_FIELDS,
            "complete_payload_fields": COMPLETE_PAYLOAD_FIELDS,
            "receipt_param_fields": RECEIPT_PARAM_FIELDS,
            "stream_fact_keys": STREAM_FACT_KEYS,
            "counts": {
                "chunk": len(chunk_cases),
                "complete": len(complete_cases),
                "receipt": len(receipt_cases),
                "plan": len(plan_cases),
                "total": total,
            },
        },
        "shapes": shapes,
        "chunk": chunk_cases,
        "complete": complete_cases,
        "receipt": receipt_cases,
        "plan": plan_cases,
    }


def main() -> None:
    payload = build_fixture()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(json.dumps(payload, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
    print(f"wrote {FIXTURE.relative_to(_REPO)} ({payload['meta']['counts']['total']} cases)")


if __name__ == "__main__":
    main()
