"""Record deterministic text-response stop-gate decisions from the pinned Python source.

F4 port of the CPU-bound, no-I/O decision layer in ``agent/turn_stop_gates.py``. The REAL
Python helper used here is the ``StopGateVerdict`` dataclass (``:25-33``), imported directly and
used to build every expected result. The decision logic is a pure slice of the real
``apply_stop_gates`` (``:134-223``): the four gate branches in their real order, the fall-through,
and the two gate conditions that live inside ``_late_lsp_verdicts`` (``:102-104``) and
``_pre_verify_nudge`` (``:56,62``). No Python helper named ``stop_verdict``,
``lsp_gate_open`` or ``pre_verify_gate_open`` exists — these are slices with the same rules,
not an invented API.

The side-effectful half is injected as facts: the nudge strings are the results of
``_verify_on_stop_nudge`` (``:36-50``, env/config + lazy imports), ``_pre_verify_nudge``
(``:53-77``, plugin hooks), ``_kanban_stop_nudge`` (``:80-92``, env + transcript) and
``_late_lsp_verdicts`` (``:98-118``, LSP settle gate); the preview flag is the result of
``agent.stream_delivery._interim_content_was_streamed`` (``:171-175``). This generator runs no
clock, env read, filesystem read, sleep, thread, hook, LSP wait, LLM call or session flush.

Run with the pinned test python:
  <test python> migration/gen_stop_gates_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.turn_stop_gates import StopGateVerdict as RealStopGateVerdict  # noqa: E402 — real source

OUT = _REPO / "migration" / "fixtures" / "stop_gates.json"

# turn_stop_gates.py:95 (verbatim).
MAX_LSP_TURN_END_NOTES = 3

# turn_stop_gates.py:164,181 / :194 / :205 (the strings written into final_msg).
FINISH_REASON = {
    "late_lsp": "verification_required",
    "verify_on_stop": "verification_required",
    "pre_verify": "verify_hook_continue",
    "kanban": "kanban_terminal_required",
    "stop": None,
}


# ---- inlined pure slices of the real helpers ------------------------------


def lsp_gate_open(issued: object) -> bool:
    """`_late_lsp_verdicts` (turn_stop_gates.py:102-104): int counter below the cap.

    Python ``isinstance(x, int)`` includes bools (True == 1, False == 0) but rejects floats,
    strings and None; a rejected/missing counter makes the helper return ``None``.
    """
    return isinstance(issued, int) and issued < MAX_LSP_TURN_END_NOTES


def pre_verify_gate_open(
    edited_paths: list[str], hook_present: bool, attempt: int, max_nudges: int
) -> bool:
    """`_pre_verify_nudge` (turn_stop_gates.py:56,62): edits + hook + attempt bound."""
    edited = sorted(set(edited_paths or []))
    return bool(edited) and hook_present and attempt < max_nudges


def late_lsp_note(issued: object, note: str | None) -> str | None:
    """The note returned by `_late_lsp_verdicts` (turn_stop_gates.py:102-118)."""
    return note if lsp_gate_open(issued) and note else None


def stop_verdict(facts: dict) -> str:
    """The four gate branches of `apply_stop_gates` (`:161-218`) + fall-through (`:219`)."""
    if late_lsp_note(facts["lsp_turn_end_notes"], facts["late_lsp_note"]):
        return "late_lsp"
    if facts["verify_on_stop_nudge"]:
        return "verify_on_stop"
    if pre_verify_gate_open(
        facts["pre_verify_edited_paths"], facts["pre_verify_hook_present"],
        facts["pre_verify_attempt"], facts["max_verify_nudges"],
    ) and facts["pre_verify_nudge"]:
        return "pre_verify"
    if facts["kanban_nudge"]:
        return "kanban"
    return "stop"


def continued(verdict: str, facts: dict) -> RealStopGateVerdict:
    """`_continue` / the LSP branch (turn_stop_gates.py:144-159,172-176)."""
    return RealStopGateVerdict(
        continue_turn=True,
        final_response=None,
        pending_verification_response=facts["final_response"],
        pending_verification_response_previewed=facts["interim_content_was_streamed"],
    )


def apply_stop_gates(facts: dict) -> RealStopGateVerdict:
    """Pure verdict construction of the real function (turn_stop_gates.py:134-223)."""
    verdict = stop_verdict(facts)
    if verdict != "stop":
        return continued(verdict, facts)
    return RealStopGateVerdict(
        continue_turn=False,
        final_response=facts["final_response"],
        pending_verification_response=facts["pending_verification_response"],
        pending_verification_response_previewed=facts["pending_verification_response_previewed"],
    )


# ---- deterministic case construction -------------------------------------


def facts(
    final_response: object = "done",
    *,
    pending_verification_response: object = None,
    pending_verification_response_previewed: bool = False,
    interim_content_was_streamed: bool = False,
    lsp_turn_end_notes: object = 0,
    late_lsp_note: str | None = None,
    verify_on_stop_nudge: str | None = None,
    pre_verify_edited_paths: list[str] | None = None,
    pre_verify_hook_present: bool = False,
    pre_verify_attempt: int = 0,
    max_verify_nudges: int = 2,
    pre_verify_nudge: str | None = None,
    kanban_nudge: str | None = None,
) -> dict:
    """All injected facts for one text-answer stop-gate decision."""
    return {
        "final_response": final_response,
        "pending_verification_response": pending_verification_response,
        "pending_verification_response_previewed": pending_verification_response_previewed,
        "interim_content_was_streamed": interim_content_was_streamed,
        "lsp_turn_end_notes": lsp_turn_end_notes,
        "late_lsp_note": late_lsp_note,
        "verify_on_stop_nudge": verify_on_stop_nudge,
        "pre_verify_edited_paths": list(pre_verify_edited_paths or []),
        "pre_verify_hook_present": pre_verify_hook_present,
        "pre_verify_attempt": pre_verify_attempt,
        "max_verify_nudges": max_verify_nudges,
        "pre_verify_nudge": pre_verify_nudge,
        "kanban_nudge": kanban_nudge,
    }


_LSP = "[System note: the language server reported problems you edited this turn.]"
_VERIFY = "Run the relevant verification command before finishing."
_PRE_VERIFY = "Continue one more turn to run the pre_verify hook."
_KANBAN = "[System: You are a kanban worker. Call a terminal board tool.]"

CASES = [
    # 1. No gate fires: the candidate answer is final, pending fields pass through.
    {"name": "no_gates_plain_stop", "facts": facts()},
    # 2. A late LSP note keeps the turn going (finish_reason verification_required).
    {"name": "late_lsp_note_continues", "facts": facts(late_lsp_note=_LSP)},
    # 3. Below the cap the gate is still open (counter 2 < 3).
    {"name": "late_lsp_below_cap", "facts": facts(lsp_turn_end_notes=2, late_lsp_note=_LSP)},
    # 4-6. At the cap, and non-int counters, close the gate exactly as isinstance checks do.
    {"name": "late_lsp_at_cap_closes", "facts": facts(lsp_turn_end_notes=3, late_lsp_note=_LSP)},
    {"name": "late_lsp_string_counter_closes", "facts": facts(lsp_turn_end_notes="3", late_lsp_note=_LSP)},
    {"name": "late_lsp_float_counter_closes", "facts": facts(lsp_turn_end_notes=3.0, late_lsp_note=_LSP)},
    # 7-8. Python bools are ints: True == 1 (open), False == 0 (open).
    {"name": "late_lsp_bool_true_counter", "facts": facts(lsp_turn_end_notes=True, late_lsp_note=_LSP)},
    {"name": "late_lsp_bool_false_counter", "facts": facts(lsp_turn_end_notes=False, late_lsp_note=_LSP)},
    # 9. LSP wins over every other gate.
    {"name": "late_lsp_beats_all_gates", "facts": facts(
        late_lsp_note=_LSP, verify_on_stop_nudge=_VERIFY,
        pre_verify_edited_paths=["a.py"], pre_verify_hook_present=True, pre_verify_nudge=_PRE_VERIFY,
        kanban_nudge=_KANBAN,
    )},
    # 10. Empty note text is falsey, like `_late_lsp_verdicts` returning None on no notes.
    {"name": "late_lsp_empty_note_ignored", "facts": facts(late_lsp_note="")},
    # 11-12. Verify-on-stop continues; an empty nudge is ignored.
    {"name": "verify_on_stop_continues", "facts": facts(verify_on_stop_nudge=_VERIFY)},
    {"name": "verify_on_stop_empty_nudge_ignored", "facts": facts(verify_on_stop_nudge="")},
    # 13. Verify-on-stop is checked before pre_verify and kanban.
    {"name": "verify_beats_pre_verify_and_kanban", "facts": facts(
        verify_on_stop_nudge=_VERIFY, pre_verify_edited_paths=["a.py"],
        pre_verify_hook_present=True, pre_verify_nudge=_PRE_VERIFY, kanban_nudge=_KANBAN,
    )},
    # 14. pre_verify continues (finish_reason verify_hook_continue); edits are deduped/sorted.
    {"name": "pre_verify_continues", "facts": facts(
        pre_verify_edited_paths=["b.py", "a.py", "a.py"],
        pre_verify_hook_present=True, pre_verify_nudge=_PRE_VERIFY,
    )},
    # 15-17. Each part of the pre_verify condition is required.
    {"name": "pre_verify_no_edits_closes", "facts": facts(
        pre_verify_hook_present=True, pre_verify_nudge=_PRE_VERIFY,
    )},
    {"name": "pre_verify_no_hook_closes", "facts": facts(
        pre_verify_edited_paths=["a.py"], pre_verify_nudge=_PRE_VERIFY,
    )},
    {"name": "pre_verify_attempt_at_bound_closes", "facts": facts(
        pre_verify_edited_paths=["a.py"], pre_verify_hook_present=True,
        pre_verify_attempt=2, max_verify_nudges=2, pre_verify_nudge=_PRE_VERIFY,
    )},
    # 18. Just below the bound the gate is open.
    {"name": "pre_verify_below_bound_continues", "facts": facts(
        pre_verify_edited_paths=["a.py"], pre_verify_hook_present=True,
        pre_verify_attempt=1, max_verify_nudges=2, pre_verify_nudge=_PRE_VERIFY,
    )},
    # 19. pre_verify is checked before kanban; an exhausted pre_verify lets kanban fire.
    {"name": "pre_verify_beats_kanban", "facts": facts(
        pre_verify_edited_paths=["a.py"], pre_verify_hook_present=True,
        pre_verify_nudge=_PRE_VERIFY, kanban_nudge=_KANBAN,
    )},
    {"name": "pre_verify_exhausted_kanban_fires", "facts": facts(
        pre_verify_edited_paths=["a.py"], pre_verify_hook_present=True,
        pre_verify_attempt=2, max_verify_nudges=2, pre_verify_nudge=_PRE_VERIFY,
        kanban_nudge=_KANBAN,
    )},
    # 20-21. Kanban terminal guard; an empty nudge is ignored.
    {"name": "kanban_continues", "facts": facts(kanban_nudge=_KANBAN)},
    {"name": "kanban_empty_nudge_ignored", "facts": facts(kanban_nudge="")},
    # 22. A continued answer is marked previewed with the injected stream result only.
    {"name": "continued_answer_previewed", "facts": facts(
        final_response="candidate", verify_on_stop_nudge=_VERIFY,
        interim_content_was_streamed=True, pending_verification_response="older",
        pending_verification_response_previewed=False,
    )},
    # 23. A plain stop preserves the prior pending answer and preview flag verbatim.
    {"name": "plain_stop_preserves_pending", "facts": facts(
        final_response="final", pending_verification_response="older",
        pending_verification_response_previewed=True, interim_content_was_streamed=False,
    )},
    # 24. A JSON-null candidate also stops faithfully (Python Any -> None).
    {"name": "null_candidate_plain_stop", "facts": facts(final_response=None)},
]


def _expected(case: dict) -> dict:
    f = case["facts"]
    verdict = stop_verdict(f)
    result = apply_stop_gates(f)
    return {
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


def main() -> None:
    cases = [{**case, "expected": _expected(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
