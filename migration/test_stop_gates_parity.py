"""Python-side freshness guard for the native stop-gate fixtures.

Re-runs the pinned pure slices over each recorded literal case and checks the gate verdict,
finish reason, the two gate conditions and the real ``StopGateVerdict`` fields still match
``migration/fixtures/stop_gates.json``. The Rust replay is
``rust/hermes_core/tests/stop_gates_parity.rs``.

Only the ``StopGateVerdict`` dataclass is imported from the REAL ``agent/turn_stop_gates.py``;
the decision is a pure slice of the real ``apply_stop_gates`` (``:134-223``), inlined in the
generator with source line citations because the real nudge producers own env/config reads,
plugin hooks, LSP waits and session flushes. A change to either the real dataclass or the
inlined rules fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config file,
env read, clock, thread, hook, LSP call or session write.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.turn_stop_gates import StopGateVerdict as RealStopGateVerdict  # noqa: E402 — real source
from gen_stop_gates_fixtures import (  # noqa: E402
    CASES,
    FINISH_REASON,
    MAX_LSP_TURN_END_NOTES,
    _expected,
    apply_stop_gates,
    lsp_gate_open,
    pre_verify_gate_open,
    stop_verdict,
)

FIXTURE = _HERE / "fixtures" / "stop_gates.json"

FACT_KEYS = {
    "final_response",
    "pending_verification_response",
    "pending_verification_response_previewed",
    "interim_content_was_streamed",
    "lsp_turn_end_notes",
    "late_lsp_note",
    "verify_on_stop_nudge",
    "pre_verify_edited_paths",
    "pre_verify_hook_present",
    "pre_verify_attempt",
    "max_verify_nudges",
    "pre_verify_nudge",
    "kanban_nudge",
}
EXPECTED_KEYS = {
    "verdict",
    "finish_reason",
    "continue_turn",
    "lsp_gate_open",
    "pre_verify_gate_open",
    "stop_gate_verdict",
}
VERDICTS = {"late_lsp", "verify_on_stop", "pre_verify", "kanban", "stop"}


def test_stop_gates_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source), name

        # Recompute every expected field from the real dataclass + the inlined slices.
        f = case["facts"]
        verdict = stop_verdict(f)
        result = apply_stop_gates(f)
        assert isinstance(result, RealStopGateVerdict), name
        recomputed = {
            "verdict": verdict,
            "finish_reason": FINISH_REASON[verdict],
            "continue_turn": result.continue_turn,
            "lsp_gate_open": lsp_gate_open(f["lsp_turn_end_notes"]),
            "pre_verify_gate_open": pre_verify_gate_open(
                f["pre_verify_edited_paths"], f["pre_verify_hook_present"],
                f["pre_verify_attempt"], f["max_verify_nudges"],
            ),
            "stop_gate_verdict": {
                "continue_turn": result.continue_turn,
                "final_response": result.final_response,
                "pending_verification_response": result.pending_verification_response,
                "pending_verification_response_previewed": result.pending_verification_response_previewed,
            },
        }
        assert case["expected"] == recomputed, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        f = case["facts"]
        assert set(f) == FACT_KEYS, case["name"]
        for key in (
            "pending_verification_response_previewed",
            "interim_content_was_streamed",
            "pre_verify_hook_present",
        ):
            assert isinstance(f[key], bool), (case["name"], key)
        for key in ("pre_verify_attempt", "max_verify_nudges"):
            assert isinstance(f[key], int) and not isinstance(f[key], bool), (case["name"], key)
        assert isinstance(f["pre_verify_edited_paths"], list), case["name"]
        assert all(isinstance(path, str) for path in f["pre_verify_edited_paths"]), case["name"]
        for key in ("late_lsp_note", "verify_on_stop_nudge", "pre_verify_nudge", "kanban_nudge"):
            assert f[key] is None or isinstance(f[key], str), (case["name"], key)
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        verdict = case["expected"]["verdict"]
        assert verdict in VERDICTS, case["name"]
        assert case["expected"]["finish_reason"] == FINISH_REASON[verdict], case["name"]
        assert case["expected"]["continue_turn"] == (verdict != "stop"), case["name"]
        assert isinstance(case["expected"]["lsp_gate_open"], bool), case["name"]
        assert isinstance(case["expected"]["pre_verify_gate_open"], bool), case["name"]
        assert set(case["expected"]["stop_gate_verdict"]) == {
            "continue_turn",
            "final_response",
            "pending_verification_response",
            "pending_verification_response_previewed",
        }, case["name"]


def test_inlined_gate_rules_keep_the_real_python_behaviour() -> None:
    """The inlined helpers match the real source rules (no invented API)."""
    # _late_lsp_verdicts (turn_stop_gates.py:102-104): int counter below the cap.
    assert MAX_LSP_TURN_END_NOTES == 3
    assert lsp_gate_open(0) is True
    assert lsp_gate_open(2) is True
    assert lsp_gate_open(3) is False
    assert lsp_gate_open(True) is True  # bool is an int in Python
    assert lsp_gate_open(False) is True
    assert lsp_gate_open("3") is False
    assert lsp_gate_open(3.0) is False
    assert lsp_gate_open(None) is False

    # _pre_verify_nudge (turn_stop_gates.py:56,62).
    assert pre_verify_gate_open(["a.py"], True, 0, 2) is True
    assert pre_verify_gate_open([], True, 0, 2) is False
    assert pre_verify_gate_open(["a.py"], False, 0, 2) is False
    assert pre_verify_gate_open(["a.py"], True, 2, 2) is False

    # apply_stop_gates (turn_stop_gates.py:134-223) field contract.
    base = {
        "final_response": "candidate",
        "pending_verification_response": "older",
        "pending_verification_response_previewed": False,
        "interim_content_was_streamed": False,
        "lsp_turn_end_notes": 0,
        "late_lsp_note": None,
        "verify_on_stop_nudge": None,
        "pre_verify_edited_paths": [],
        "pre_verify_hook_present": False,
        "pre_verify_attempt": 0,
        "max_verify_nudges": 2,
        "pre_verify_nudge": None,
        "kanban_nudge": None,
    }
    assert stop_verdict(base) == "stop"
    assert apply_stop_gates(base) == RealStopGateVerdict(
        continue_turn=False,
        final_response="candidate",
        pending_verification_response="older",
        pending_verification_response_previewed=False,
    )
    continued = apply_stop_gates({**base, "verify_on_stop_nudge": "nudge", "interim_content_was_streamed": True})
    assert continued.continue_turn is True
    assert continued.final_response is None
    assert continued.pending_verification_response == "candidate"
    assert continued.pending_verification_response_previewed is True
