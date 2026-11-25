"""Record deterministic `prompt.submit` decision cases for the Rust gateway.

The fixture is derived *read-only* from the pinned sources named in
`website/docs/developer-guide/rust-gateway-wiring.md` §6:

* ``tui_gateway/contracts/canonical.py`` — ``AdmissionStatus`` / ``CanonicalSessionRef`` /
  ``PromptReceiptResult`` field order and the ``status`` Literal;
* ``gateway/session_contract.py`` — the matching ``AdmissionReceipt`` / ``SessionRef`` dataclasses;
* ``tui_gateway/contracts/events.py`` — event names and the three turn payload shapes;
* ``apps/shared/src/gateway-canonical.ts`` — the ``submission_id`` → ``input_id`` rewrite and the
  three-field reply translation;
* ``ui-tui/src/app/submissionCore.ts`` / ``submissionDestination.ts`` — the four conditions
  ``settleAdmissionReply`` checks and the owner-home resolution;
* ``rust-gateway-wiring.md`` §6.1 — the ordered six-frame sequence.

Every shape is read with :mod:`ast` or literal source assertions (no import of a gateway service, no
pydantic, no socket, no clock). The cases themselves are pure value-in / value-out pairs.

Writes ``migration/fixtures/gateway_turn.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_turn_parity.rs``; the freshness guard is
``migration/test_gateway_turn_parity.py``.

Run with the pinned test python:
    <test python> migration/gen_gateway_turn_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
CANONICAL = _REPO / "tui_gateway" / "contracts" / "canonical.py"
SESSION_CONTRACT = _REPO / "gateway" / "session_contract.py"
EVENTS = _REPO / "tui_gateway" / "contracts" / "events.py"
COMMON = _REPO / "tui_gateway" / "contracts" / "common.py"
GATEWAY_CANONICAL_TS = _REPO / "apps" / "shared" / "src" / "gateway-canonical.ts"
SUBMISSION_CORE_TS = _REPO / "ui-tui" / "src" / "app" / "submissionCore.ts"
SUBMISSION_DESTINATION_TS = _REPO / "ui-tui" / "src" / "app" / "submissionDestination.ts"
GATEWAY_CLIENT_TS = _REPO / "apps" / "shared" / "src" / "node" / "gateway-client.ts"
WIRING_DOC = _REPO / "website" / "docs" / "developer-guide" / "rust-gateway-wiring.md"
UNIT_TEST_TS = _REPO / "ui-tui" / "src" / "__tests__" / "canonicalGateway.test.ts"
FIXTURE = _REPO / "migration" / "fixtures" / "gateway_turn.json"

JSONRPC = "2.0"

# The fact-shape allowlists. Every entry is checked against a real source below; the Rust module
# repeats them as constants and the parity test cross-checks both sides.
REWRITE_METHODS = ["prompt.submit", "session.steer", "session.redirect"]
EXPECTED_FRAMES = [
    "admission_receipt",
    "session.info",
    "message.start",
    "message.delta",
    "message.complete",
    "prompt.receipt",
]
TURN_EVENTS = ["session.info", "message.start", "message.delta", "message.complete"]
COMPLETION_STATUSES = ["complete", "error", "interrupted"]

# Keys `AdmissionFacts::from_value` reads. Kept here so a rename in the Rust decoder cannot quietly
# drift from the fixture (the parity test replays every case through that decoder).
ADMISSION_FACT_KEYS = [
    "admission_id",
    "ref_profile_id",
    "ref_session_id",
    "sequence",
    "status",
    "outcome",
    "authority_epoch",
    "execution_generation",
    "request_id",
    "session_known",
    "session_busy",
    "session_matches",
    "profile_matches",
    "has_receipt",
]
DESTINATION_FACT_KEYS = ["stored_sid", "owner_home", "profile_home"]
TURN_FACT_KEYS = [
    "rpc_request_id",
    "next_request_id",
    "session_id",
    "input_id",
    "replay_epoch",
    "next_seq",
    "delta_texts",
    "final_text",
    "completion_status",
    "usage",
    "session_info",
    "turn_id",
    "segment",
    "offset",
    "session_info_capable",
    "prompt_receipt_capable",
    "clarify_batch_capable",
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
    """Annotated, directly-declared fields; Pydantic aliases resolve to their wire name."""
    fields: list[str] = []
    for stmt in _class(path, name).body:
        if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
            continue
        wire_name = stmt.target.id
        if isinstance(stmt.value, ast.Call):
            for keyword in stmt.value.keywords:
                if keyword.arg == "alias" and isinstance(keyword.value, ast.Constant):
                    wire_name = keyword.value.value
        fields.append(wire_name)
    return fields


def _literal_union(path: Path, name: str, field: str) -> list[str]:
    for stmt in _class(path, name).body:
        if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
            continue
        if stmt.target.id != field:
            continue
        annotation = stmt.annotation
        assert isinstance(annotation, ast.Subscript), (name, field)
        assert isinstance(annotation.value, ast.Name) and annotation.value.id == "Literal"
        slice_value = annotation.slice
        assert isinstance(slice_value, ast.Tuple)
        return [element.value for element in slice_value.elts if isinstance(element, ast.Constant)]
    raise AssertionError(f"{path.name}: {name}.{field} not found")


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


def _assert_tokens(path: Path, tokens: list[str]) -> str:
    text = path.read_text(encoding="utf-8")
    for token in tokens:
        assert token in text, f"{path.name}: pinned token missing: {token!r}"
    return text


def _section(text: str, start: str, end: str) -> str:
    begin = text.index(start)
    finish = text.index(end, begin)
    return text[begin:finish]


def _doc_steps(text: str) -> list[str]:
    section = _section(text, "### 6.1", "### 6.2")
    anchor = "**Exact frame sequence for one canonical turn**"
    assert anchor in section
    steps_text = section.split(anchor, 1)[1]
    numbered = re.findall(r"^\s*\d+\.\s+(.+)$", steps_text, re.MULTILINE)
    assert len(numbered) >= 6, numbered
    return numbered[:6]


def _verify_shapes() -> dict[str, Any]:
    """Cross-check every allowlist against the real sources; fail loudly on drift."""
    status_canonical = _literal_union(CANONICAL, "AdmissionStatus", "status")
    status_dataclass = _literal_union(SESSION_CONTRACT, "AdmissionReceipt", "status")
    assert status_canonical == status_dataclass
    assert status_canonical == ["queued", "started", "unknown", "terminal"]

    canonical_fields = _class_fields(CANONICAL, "AdmissionStatus")
    dataclass_fields = _class_fields(SESSION_CONTRACT, "AdmissionReceipt")
    assert canonical_fields == dataclass_fields, (canonical_fields, dataclass_fields)
    assert canonical_fields == [
        "admission_id",
        "ref",
        "sequence",
        "status",
        "outcome",
        "authority_epoch",
        "execution_generation",
    ]
    ref_canonical = _class_fields(CANONICAL, "CanonicalSessionRef")
    ref_dataclass = _class_fields(SESSION_CONTRACT, "SessionRef")
    assert ref_canonical == ref_dataclass == ["profile_id", "session_id"]

    pending_extra = [field for field in _class_fields(SESSION_CONTRACT, "PendingAdmission")
                     if field not in dataclass_fields]
    assert pending_extra == ["input_id", "text", "controls", "steering"]
    receipt_extra = [field for field in _class_fields(CANONICAL, "PromptReceiptResult")
                     if field not in canonical_fields]
    assert receipt_extra == ["result", "usage"]

    # TS rewrite + reply translation, pinned verbatim.
    canonical_ts = _assert_tokens(
        GATEWAY_CANONICAL_TS,
        [
            "['prompt.submit', 'session.steer', 'session.redirect'].includes(method) && params.submission_id",
            "params.input_id = params.submission_id",
            "delete params.submission_id",
            "input_id: request.input_id",
            "target_profile_home: value.ref.profile_id",
            "target_session_id: value.ref.session_id",
            "value.ref",
        ],
    )
    for method in REWRITE_METHODS:
        assert method in canonical_ts
    unit_ts = _assert_tokens(
        UNIT_TEST_TS,
        ["submission_id: 'prepared-id'", "input_id: 'prepared-id'", "target_profile_home", "target_session_id"],
    )
    assert "'prepared-id'" in unit_ts

    _assert_tokens(
        SUBMISSION_CORE_TS,
        [
            "clarify_batch: true",
            "(r?.input_id ?? r?.admission_id) === item.submissionId",
            "Boolean(destination.storedSid)",
            "r?.target_session_id === destination.storedSid",
            "r?.target_profile_home === (destination.ownerHome ?? destination.profileHome)",
            "['queued', 'started', 'terminal', 'unknown'].includes(r?.status ?? '')",
        ],
    )
    assert "clarify-batch-v1" in GATEWAY_CLIENT_TS.read_text(encoding="utf-8")
    _assert_tokens(
        SUBMISSION_DESTINATION_TS,
        ["realpathSync", "HERMES_TUI_GATEWAY_URL", "profile_id", "stored_session_id", "ownerHome"],
    )

    events = _event_names(EVENTS)
    for name in TURN_EVENTS:
        assert name in events, (name, events)
    payload_sources = {
        "session.info": (COMMON, "SessionLiveInfo"),
        "message.start": (EVENTS, "MessageStartPayload"),
        "message.delta": (EVENTS, "MessageDeltaPayload"),
        "message.complete": (EVENTS, "MessageCompletePayload"),
    }
    payload_fields = {
        name: _class_fields(*payload_sources[name]) for name in TURN_EVENTS
    }
    assert "status" in payload_fields["message.complete"]
    assert "text" in payload_fields["message.delta"]

    doc = WIRING_DOC.read_text(encoding="utf-8")
    steps = _doc_steps(doc)
    for expected, step in zip(EXPECTED_FRAMES, steps):
        token = {
            "admission_receipt": "AdmissionStatus",
            "session.info": "session.info",
            "message.start": "message.start",
            "message.delta": "message.delta",
            "message.complete": "message.complete",
            "prompt.receipt": "prompt.receipt",
        }[expected]
        assert token in step, (expected, step)

    return {
        "admission_status_fields": canonical_fields,
        "admission_receipt_fields": dataclass_fields,
        "session_ref_fields": ref_canonical,
        "status_literal": status_canonical,
        "pending_admission_extra": pending_extra,
        "prompt_receipt_extra": receipt_extra,
        "event_payload_fields": payload_fields,
        "doc_steps": steps,
    }


# --------------------------------------------------------------------------- #
# Pure case builders (mirror the Rust folds exactly)
# --------------------------------------------------------------------------- #


def _rewrite(method: str, params: dict[str, Any]) -> dict[str, Any]:
    out = json.loads(json.dumps(params))
    if method in REWRITE_METHODS and out.get("submission_id"):
        out["input_id"] = out["submission_id"]
        del out["submission_id"]
    return {
        "method": method,
        "params": json.loads(json.dumps(params)),
        "expected_method": method,
        "expected_params": out,
    }


def _translate(method: str, value: Any, request: dict[str, Any]) -> Any:
    if not isinstance(value, dict):
        return value
    if method in REWRITE_METHODS and value.get("ref"):
        out = dict(value)
        ref = value["ref"]
        out["input_id"] = request.get("input_id")
        out["target_profile_home"] = ref.get("profile_id")
        out["target_session_id"] = ref.get("session_id")
        return out
    return value


def _receipt(**overrides: Any) -> dict[str, Any]:
    row: dict[str, Any] = {
        "admission_id": "adm-1",
        "ref": {"profile_id": "/home/u", "session_id": "stored-sid"},
        "sequence": 1,
        "status": "queued",
        "outcome": None,
        "authority_epoch": 1,
        "execution_generation": None,
    }
    row.update(overrides)
    if "ref_profile_id" in row or "ref_session_id" in row:
        row["ref"] = {
            "profile_id": row.pop("ref_profile_id", "/home/u"),
            "session_id": row.pop("ref_session_id", "stored-sid"),
        }
    return row


def _admitted_verdict(receipt: dict[str, Any]) -> dict[str, Any]:
    return {"Admitted": {"receipt": receipt}}


def _refused(reason: str) -> dict[str, Any]:
    return {"Refused": {"reason": reason}}


def _admission_facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "admission_id": "adm-1",
        "ref_profile_id": "/home/u",
        "ref_session_id": "stored-sid",
        "sequence": 1,
        "status": "queued",
        "outcome": None,
        "authority_epoch": 1,
        "execution_generation": None,
        "request_id": "prepared-id",
        "session_known": True,
        "session_busy": False,
        "session_matches": True,
        "profile_matches": True,
        "has_receipt": True,
    }
    facts.update(overrides)
    return facts


def _admission_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, facts: dict[str, Any], expected: dict[str, Any]) -> None:
        cases.append({"name": name, "facts": facts, "expected": expected})

    add("queued", _admission_facts(), _admitted_verdict(_receipt()))
    add(
        "started-with-generation",
        _admission_facts(status="started", execution_generation=7),
        _admitted_verdict(_receipt(status="started", execution_generation=7)),
    )
    add(
        "terminal-with-outcome",
        _admission_facts(status="terminal", outcome="completed", execution_generation=7),
        _admitted_verdict(_receipt(status="terminal", outcome="completed", execution_generation=7)),
    )
    add(
        "unknown-status-value",
        _admission_facts(status="unknown"),
        _admitted_verdict(_receipt(status="unknown")),
    )
    add("unknown-session", _admission_facts(session_known=False), _refused("unknown_session"))
    add("busy", _admission_facts(session_busy=True), _refused("session_busy"))
    add("wrong-session", _admission_facts(session_matches=False), _refused("wrong_session"))
    add("wrong-profile-home", _admission_facts(profile_matches=False), _refused("wrong_profile_home"))
    add("missing-ledger-row", _admission_facts(has_receipt=False), _refused("missing_receipt"))
    add("missing-admission-id", _admission_facts(admission_id=""), _refused("missing_receipt"))
    add("missing-request-id", _admission_facts(request_id=""), _refused("missing_request_id"))
    add("invalid-status", _admission_facts(status="mystery"), _refused("unknown_status"))
    add("missing-stamp", _admission_facts(sequence=0), _refused("invalid_stamp"))
    add("defaults-fail-closed", {}, _refused("unknown_session"))
    return cases


def _destination(**overrides: Any) -> dict[str, Any]:
    row: dict[str, Any] = {
        "stored_sid": "stored-sid",
        "owner_home": "/home/u",
        "profile_home": "/home/u",
    }
    row.update(overrides)
    return row


def _settle_verdict(
    accepted: bool,
    input_id_matches: bool,
    stored_session_matches: bool,
    target_home_matches: bool,
    status_valid: bool,
    refusal: str | None,
    needs_refresh: bool,
) -> dict[str, Any]:
    return {
        "accepted": accepted,
        "checks": {
            "input_id_matches": input_id_matches,
            "stored_session_matches": stored_session_matches,
            "target_home_matches": target_home_matches,
            "status_valid": status_valid,
        },
        "refusal": refusal,
        "needs_refresh": needs_refresh,
    }


_OK_CHECKS = (True, True, True, True)


def _settle_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(
        name: str,
        reply: dict[str, Any],
        destination: dict[str, Any],
        submission_id: str,
        expected: dict[str, Any],
    ) -> None:
        cases.append(
            {
                "name": name,
                "reply": reply,
                "destination": destination,
                "submission_id": submission_id,
                "expected": expected,
            }
        )

    base_reply = _translate("prompt.submit", _receipt(), {"input_id": "prepared-id"})
    add("queued-accepted", base_reply, _destination(), "prepared-id",
        _settle_verdict(True, *_OK_CHECKS, None, False))
    add("terminal-refresh", _translate("prompt.submit", _receipt(status="terminal"),
                                       {"input_id": "prepared-id"}),
        _destination(), "prepared-id", _settle_verdict(True, *_OK_CHECKS, None, True))
    add("unknown-refresh", _translate("prompt.submit", _receipt(status="unknown"),
                                      {"input_id": "prepared-id"}),
        _destination(), "prepared-id", _settle_verdict(True, *_OK_CHECKS, None, True))
    # `r.input_id ?? r.admission_id`: the server admission id is the fallback identity.
    fallback = dict(base_reply)
    del fallback["input_id"]
    fallback["admission_id"] = "prepared-id"
    add("admission-id-fallback", fallback, _destination(), "prepared-id",
        _settle_verdict(True, *_OK_CHECKS, None, False))
    add("owner-home-wins", base_reply,
        _destination(owner_home="/home/u", profile_home="/client/home"), "prepared-id",
        _settle_verdict(True, *_OK_CHECKS, None, False))
    add("wrong-input-id", dict(base_reply, input_id="other-id"), _destination(), "prepared-id",
        _settle_verdict(False, False, True, True, True, "input_id_mismatch", False))
    add("wrong-target-session", dict(base_reply, target_session_id="other-sid"),
        _destination(), "prepared-id",
        _settle_verdict(False, True, False, True, True, "stored_session_mismatch", False))
    add("missing-stored-sid", base_reply, _destination(stored_sid=None), "prepared-id",
        _settle_verdict(False, True, False, True, True, "stored_session_mismatch", False))
    add("wrong-target-home", dict(base_reply, target_profile_home="/other/home"),
        _destination(), "prepared-id",
        _settle_verdict(False, True, True, False, True, "target_home_mismatch", False))
    add("invalid-status", dict(base_reply, status="mystery"), _destination(), "prepared-id",
        _settle_verdict(False, True, True, True, False, "status_invalid", False))
    return cases


def _turn_facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "rpc_request_id": "r1",
        "next_request_id": "r2",
        "session_id": "stored-sid",
        "input_id": "prepared-id",
        "replay_epoch": "epoch-1",
        "next_seq": 1,
        "delta_texts": ["Hello, ", "world"],
        "final_text": "Hello, world",
        "completion_status": "complete",
        "usage": {"input_tokens": 10, "output_tokens": 4},
        "session_info": {"status": "started", "model": "test-model"},
        "turn_id": None,
        "segment": None,
        "offset": None,
        "session_info_capable": True,
        "prompt_receipt_capable": True,
        "clarify_batch_capable": False,
    }
    facts.update(overrides)
    return facts


def _wire(frame: dict[str, Any]) -> dict[str, Any]:
    channel = frame["channel"]
    if channel == "server_result":
        return {"jsonrpc": JSONRPC, "id": frame["id"], "result": frame["payload"]}
    if channel == "server_event":
        return {
            "jsonrpc": JSONRPC,
            "method": "event",
            "params": {
                "type": frame["kind"],
                "session_id": frame["session_id"],
                "payload": frame["payload"],
                "seq": frame["seq"],
                "replay_epoch": frame["replay_epoch"],
                "authority_epoch": frame["authority_epoch"],
                "execution_generation": frame["execution_generation"],
                "admission_id": frame["admission_id"],
            },
        }
    return {
        "jsonrpc": JSONRPC,
        "id": frame["id"],
        "method": frame["kind"],
        "params": frame["payload"],
    }


def _expected_frames(facts: dict[str, Any], receipt: dict[str, Any]) -> list[dict[str, Any]]:
    frames: list[dict[str, Any]] = []
    translated = _translate("prompt.submit", receipt, {"input_id": facts["input_id"]})
    frames.append(
        {
            "index": 1,
            "kind": "admission_receipt",
            "channel": "server_result",
            "id": facts["rpc_request_id"],
            "session_id": facts["session_id"],
            "seq": None,
            "replay_epoch": None,
            "authority_epoch": None,
            "execution_generation": None,
            "admission_id": receipt["admission_id"],
            "payload": translated,
        }
    )

    def event(kind: str, seq: int | None, payload: Any) -> None:
        frames.append(
            {
                "index": len(frames) + 1,
                "kind": kind,
                "channel": "server_event",
                "id": None,
                "session_id": facts["session_id"],
                "seq": seq,
                "replay_epoch": facts["replay_epoch"],
                "authority_epoch": receipt["authority_epoch"],
                "execution_generation": receipt["execution_generation"],
                "admission_id": receipt["admission_id"],
                "payload": payload,
            }
        )

    seq = facts["next_seq"]
    if facts["session_info_capable"]:
        event("session.info", seq, facts["session_info"])
        seq += 1
    start_payload: dict[str, Any] = {}
    if facts["turn_id"] is not None:
        start_payload["turn_id"] = facts["turn_id"]
    event("message.start", seq, start_payload)
    seq += 1
    for text in facts["delta_texts"]:
        payload: dict[str, Any] = {"text": text}
        if facts["turn_id"] is not None:
            payload["turn_id"] = facts["turn_id"]
        if facts["segment"] is not None:
            payload["segment"] = facts["segment"]
        if facts["offset"] is not None:
            payload["offset"] = facts["offset"]
        event("message.delta", seq, payload)
        seq += 1
    complete_payload: dict[str, Any] = {
        "text": facts["final_text"],
        "status": facts["completion_status"],
        "usage": facts["usage"],
    }
    if facts["turn_id"] is not None:
        complete_payload["turn_id"] = facts["turn_id"]
    event("message.complete", seq, complete_payload)

    if (
        receipt["status"] in ("terminal", "unknown")
        and facts["prompt_receipt_capable"]
    ):
        frames.append(
            {
                "index": len(frames) + 1,
                "kind": "prompt.receipt",
                "channel": "client_request",
                "id": facts["next_request_id"],
                "session_id": facts["session_id"],
                "seq": None,
                "replay_epoch": None,
                "authority_epoch": None,
                "execution_generation": None,
                "admission_id": receipt["admission_id"],
                "payload": {
                    "session_id": facts["session_id"],
                    "admission_id": receipt["admission_id"],
                },
            }
        )
    return frames


def _planned_verdict(facts: dict[str, Any], receipt: dict[str, Any]) -> dict[str, Any]:
    frames = _expected_frames(facts, receipt)
    for frame in frames:
        frame["wire"] = _wire(frame)
    return {
        "Planned": {
            "plan": {
                "session_id": facts["session_id"],
                "admission_id": receipt["admission_id"],
                "frame_count": len(frames),
                "frames": frames,
            }
        }
    }


def _plan_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, facts: dict[str, Any], admission_facts: dict[str, Any],
            expected: dict[str, Any]) -> None:
        cases.append(
            {"name": name, "facts": facts, "admission_facts": admission_facts, "expected": expected}
        )

    queued = _admission_facts()
    add("queued-two-deltas", _turn_facts(), queued, _planned_verdict(_turn_facts(), _receipt()))

    terminal_facts = _turn_facts()
    terminal_admission = _admission_facts(status="terminal", outcome="completed", execution_generation=7)
    terminal_receipt = _receipt(status="terminal", outcome="completed", execution_generation=7)
    add("terminal-with-prompt-receipt", terminal_facts, terminal_admission,
        _planned_verdict(terminal_facts, terminal_receipt))

    sparse_facts = _turn_facts(
        delta_texts=[], session_info_capable=False, final_text="", usage=None,
        completion_status="complete",
    )
    unknown_receipt = _receipt(status="unknown")
    add("no-deltas-no-session-info", sparse_facts, _admission_facts(status="unknown"),
        _planned_verdict(sparse_facts, unknown_receipt))

    stamped_facts = _turn_facts(
        delta_texts=["first", None, "second"], next_seq=9, replay_epoch="epoch-9",
        turn_id="turn-1", segment=3, offset=12, completion_status="error",
        final_text="partial", usage={"output_tokens": 2},
    )
    stamped_receipt = _receipt(status="terminal", outcome="error", execution_generation=3)
    add(
        "segment-null-delta-and-stamps",
        stamped_facts,
        _admission_facts(status="terminal", outcome="error", execution_generation=3),
        _planned_verdict(stamped_facts, stamped_receipt),
    )

    disabled_receipt_facts = _turn_facts(prompt_receipt_capable=False)
    add("terminal-no-prompt-receipt", disabled_receipt_facts,
        _admission_facts(status="terminal", outcome="completed"),
        _planned_verdict(disabled_receipt_facts, _receipt(status="terminal", outcome="completed")))

    add("admission-refused", _turn_facts(), _admission_facts(session_busy=True),
        _refused("admission_not_admitted"))
    add("session-mismatch", _turn_facts(session_id="other-sid"), queued,
        _refused("session_mismatch"))
    add("missing-request-id", _turn_facts(rpc_request_id=""), queued,
        _refused("missing_request_id"))
    add("missing-response-id", _turn_facts(next_request_id=""), queued,
        _refused("missing_response_id"))
    add("invalid-seq", _turn_facts(next_seq=0), queued, _refused("invalid_seq"))
    add("invalid-completion-status", _turn_facts(completion_status="weird"), queued,
        _refused("invalid_completion_status"))
    return cases


def build_fixture() -> dict[str, Any]:
    shapes = _verify_shapes()
    rewrite_cases = [
        {
            "name": "prompt.submit/submission-id",
            **_rewrite("prompt.submit", {
                "session_id": "sid", "submission_id": "prepared-id", "text": "hello", "queued": True,
            }),
        },
        {
            "name": "prompt.submit/empty-submission-id",
            **_rewrite("prompt.submit", {
                "session_id": "sid", "submission_id": "", "text": "hello", "queued": True,
            }),
        },
        {
            "name": "prompt.submit/null-submission-id",
            **_rewrite("prompt.submit", {
                "session_id": "sid", "submission_id": None, "text": "hello",
            }),
        },
        {
            "name": "prompt.submit/absent-submission-id",
            **_rewrite("prompt.submit", {"session_id": "sid", "input_id": "prepared-id", "text": "hello"}),
        },
        {
            "name": "session.steer/submission-id",
            **_rewrite("session.steer", {"session_id": "sid", "submission_id": "steer-id", "text": "fix"}),
        },
        {
            "name": "config.get/submission-id",
            **_rewrite("config.get", {"submission_id": "not-rewritten", "key": "model"}),
        },
    ]
    reply_cases = [
        {
            "name": "prompt.submit/with-ref",
            "method": "prompt.submit",
            "value": _receipt(),
            "request": {"input_id": "prepared-id"},
            "expected": _translate("prompt.submit", _receipt(), {"input_id": "prepared-id"}),
        },
        {
            "name": "session.steer/with-ref",
            "method": "session.steer",
            "value": _receipt(status="started"),
            "request": {"input_id": "steer-id"},
            "expected": _translate("session.steer", _receipt(status="started"),
                                   {"input_id": "steer-id"}),
        },
        {
            "name": "prompt.submit/no-ref",
            "method": "prompt.submit",
            "value": {"status": "queued", "admission_id": "adm-1"},
            "request": {"input_id": "prepared-id"},
            "expected": {"status": "queued", "admission_id": "adm-1"},
        },
        {
            "name": "prompt.submit/null-value",
            "method": "prompt.submit",
            "value": None,
            "request": {"input_id": "prepared-id"},
            "expected": None,
        },
        {
            "name": "prompt.submit/absent-input-id",
            "method": "prompt.submit",
            "value": _receipt(),
            "request": {},
            "expected": _translate("prompt.submit", _receipt(), {}),
        },
    ]
    admission_cases = _admission_cases()
    settle_cases = _settle_cases()
    plan_cases = _plan_cases()
    total = sum(len(group) for group in (
        rewrite_cases, reply_cases, admission_cases, settle_cases, plan_cases,
    ))
    return {
        "meta": {
            "sources": {
                "canonical": "tui_gateway/contracts/canonical.py",
                "session_contract": "gateway/session_contract.py",
                "events": "tui_gateway/contracts/events.py",
                "gateway_canonical_ts": "apps/shared/src/gateway-canonical.ts",
                "submission_core_ts": "ui-tui/src/app/submissionCore.ts",
                "submission_destination_ts": "ui-tui/src/app/submissionDestination.ts",
                "wiring_doc": "website/docs/developer-guide/rust-gateway-wiring.md",
            },
            "jsonrpc": JSONRPC,
            "rewrite_methods": REWRITE_METHODS,
            "statuses": shapes["status_literal"],
            "completion_statuses": COMPLETION_STATUSES,
            "frame_sequence": EXPECTED_FRAMES,
            "turn_events": TURN_EVENTS,
            "admission_fact_keys": ADMISSION_FACT_KEYS,
            "destination_fact_keys": DESTINATION_FACT_KEYS,
            "turn_fact_keys": TURN_FACT_KEYS,
            "counts": {
                "rewrite": len(rewrite_cases),
                "reply": len(reply_cases),
                "admission": len(admission_cases),
                "settle": len(settle_cases),
                "plan": len(plan_cases),
                "total": total,
            },
        },
        "shapes": shapes,
        "rewrite": rewrite_cases,
        "reply": reply_cases,
        "admission": admission_cases,
        "settle": settle_cases,
        "plan": plan_cases,
    }


def main() -> None:
    payload = build_fixture()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(json.dumps(payload, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
    print(
        f"wrote {FIXTURE.relative_to(_REPO)} "
        f"({payload['meta']['counts']['total']} cases)"
    )


if __name__ == "__main__":
    main()
