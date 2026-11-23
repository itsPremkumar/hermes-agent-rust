"""Record deterministic per-attempt retry-state decisions from the pinned Python.

F4-Loop / Loop-B port of the CPU-bound, no-I/O retry bookkeeping consumed by the
conversation turn loop. ``agent/turn_retry_state.py`` is only the ``TurnRetryState``
dataclass (a bag of one-shot guards / restart signals) — it defines NO functions. The
REAL helpers that update those guards, check their restart budget and reset them are
imported and *executed* here on injected facts:

* ``agent/turn_iteration_prep.py`` — ``apply_retry_restarts`` (:437-566), the consumer of
  the four ``restart_with_*`` flags: bounded (``restart_count > max_retries``) refunds of
  the iteration budget / call count, flag clearing, compression re-anchoring, and the
  ``preflight_compression_blocked`` reset.
* ``agent/turn_truncation.py`` — ``boosted_output_cap`` (:390-405), the pure output-budget
  ladder used by the length-continuation restart (called at ``turn_iteration_prep.py:550``).
* ``agent/route_verdicts.py`` — ``route_visit`` (:70-73), the counter that re-arms the
  route-scoped one-shot guards declared on ``TurnRetryState`` (:36, :40); the ``+1`` rearm
  is ``reset_route_verdicts`` (:30), and the "spent on this visit" check is the ``==`` used
  at ``turn_recovery_codex.py:42`` and ``turn_recovery.py:744``.

``interrupted_during_api_call_reason`` (``agent/interrupt_control.py:50-53``) is also the
REAL function, reached through ``apply_retry_restarts``. Every input is a literal injected
fact: the agent double records side effects (budget refund, steer, diagnostic, persist)
but they never feed a recorded output. There is no clock, environment, filesystem, config,
lock, network or LLM read. The side-effect *outcomes* the real function asks its agent for
(``_reanchor``, the reference-handoff guard, the model output limit) are injected by patching
the real functions; the Rust replay is ``rust/hermes_core/tests/retry_state_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_retry_state_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import conversation_loop as _loop
from agent import turn_iteration_prep as _prep
from agent import turn_truncation as _trunc
from agent.route_verdicts import route_visit as real_route_visit
from agent.turn_iteration_prep import apply_retry_restarts
from agent.turn_retry_state import TurnRetryState

OUT = _REPO / "migration" / "fixtures" / "retry_state.json"

_DEFAULTS = {
    # apply_retry_restarts inputs (turn_iteration_prep.py:437-443).
    "restart_redirected": False,
    "interrupted": False,
    "restart_compressed": False,
    "restart_rebuilt": False,
    "restart_length_continuation": False,
    "response_is_none": False,
    "retry_count": 0,
    "max_retries": 3,
    "api_call_count": 1,
    "restart_count": 0,
    "length_continue_retries": 1,
    "preflight_compression_blocked": False,
    "final_response_is_empty": False,
    "current_turn_user_idx": 1,
    "initial_turn_exit_reason": "unknown",
    # Injected outcomes of the real function's agent reads / side-effect branches.
    "redirect_unapplied": False,
    "tool_interrupt_reason": None,
    "handoff_skip_model_call": False,
    "reanchored_user_idx": 2,
    "requested_output_cap": 4096,
    # boosted_output_cap inputs (turn_truncation.py:390-405).
    "max_tokens": 8192,
    "model_output_limit": None,
    # Route-scoped one-shot guards (route_verdicts.py:70-73).
    "raw_route_visit": 0,
    "spent_route_visit": None,
    "spent_reasoning_visit": None,
}


# ---- injected-fact adapters over the REAL helpers --------------------------


class _Budget:
    """Records iteration-budget refunds (turn_iteration_prep.py:488, 498, 541)."""

    def __init__(self) -> None:
        self.refunds = 0

    def refund(self) -> None:
        self.refunds += 1


class _Agent:
    """Minimal AIAgent double: only the reads/writes ``apply_retry_restarts`` performs."""

    def __init__(self, facts: dict) -> None:
        self.iteration_budget = _Budget()
        self.max_tokens = facts["max_tokens"]
        self.api_mode = "chat_completions"
        self._tool_interrupt_reason = facts["tool_interrupt_reason"]
        self._ephemeral_max_output_tokens = None
        self._requested_cap = facts["requested_output_cap"]
        self._redirect_pending = facts["redirect_unapplied"]
        self._route_visit = facts["raw_route_visit"]
        self.events = []

    def _drain_pending_redirect(self):
        value, self._redirect_pending = self._redirect_pending, None
        return value

    def steer(self, message) -> None:
        self.events.append(("steer", message))

    def _requested_output_cap_from_api_kwargs(self, api_kwargs):
        return self._requested_cap

    def _emit_diagnostic_status(self, message) -> None:
        self.events.append(("diagnostic", str(message)))

    def _persist_session(self, messages, history) -> None:
        self.events.append(("persist", len(messages)))


def _retry(facts: dict) -> TurnRetryState:
    """The REAL dataclass, seeded with the injected restart flags / route visits."""
    return TurnRetryState(
        restart_with_redirected_messages=facts["restart_redirected"],
        restart_with_compressed_messages=facts["restart_compressed"],
        restart_with_rebuilt_messages=facts["restart_rebuilt"],
        restart_with_length_continuation=facts["restart_length_continuation"],
        invalid_encrypted_content_retry_visit=facts["spent_route_visit"],
        reasoning_mandatory_retry_visit=facts["spent_reasoning_visit"],
    )


def _expected(facts: dict) -> dict:
    """Execute the REAL ``apply_retry_restarts`` / ``boosted_output_cap`` / ``route_visit``."""
    retry = _retry(facts)
    agent = _Agent(facts)
    # Side-effect *outcomes* are injected; no real re-anchor, handoff classifier,
    # model-limit lookup, log emit, persist or steer target is touched.
    with (
        patch.object(_prep, "_reanchor", return_value=facts["reanchored_user_idx"]),
        patch.object(
            _loop,
            "_should_skip_model_call_for_reference_handoff",
            return_value=facts["handoff_skip_model_call"],
        ),
        patch.object(
            _trunc, "_model_output_limit", return_value=facts["model_output_limit"]
        ),
    ):
        verdict = apply_retry_restarts(
            agent,
            _retry=retry,
            response=None if facts["response_is_none"] else "response",
            interrupted=facts["interrupted"],
            messages=[],
            conversation_history=[],
            user_message="go",
            api_kwargs={},
            current_turn_user_idx=facts["current_turn_user_idx"],
            final_response="" if facts["final_response_is_empty"] else "prior-answer",
            retry_count=facts["retry_count"],
            max_retries=facts["max_retries"],
            api_call_count=facts["api_call_count"],
            restart_count=facts["restart_count"],
            length_continue_retries=facts["length_continue_retries"],
            _preflight_compression_blocked=facts["preflight_compression_blocked"],
            _turn_exit_reason=facts["initial_turn_exit_reason"],
        )
        cap = _trunc.boosted_output_cap(
            agent, facts["requested_output_cap"], facts["length_continue_retries"]
        )
    visit = real_route_visit(agent)
    return {
        "verdict": verdict.action,
        "retry_count": verdict.retry_count,
        "restart_count": verdict.restart_count,
        "api_call_count": verdict.api_call_count,
        "current_turn_user_idx": verdict.current_turn_user_idx,
        "final_response_is_handoff_skip": verdict.final_response
        == _loop._HANDOFF_SKIP_FINAL_RESPONSE,
        "preflight_compression_blocked": verdict._preflight_compression_blocked,
        "turn_exit_reason": verdict._turn_exit_reason,
        "ephemeral_max_output_tokens": agent._ephemeral_max_output_tokens,
        "restart_redirected_flag": retry.restart_with_redirected_messages,
        "restart_compressed_flag": retry.restart_with_compressed_messages,
        "restart_rebuilt_flag": retry.restart_with_rebuilt_messages,
        "restart_length_continuation_flag": retry.restart_with_length_continuation,
        "budget_refunds": agent.iteration_budget.refunds,
        "restart_budget_exceeded": facts["restart_count"] + 1 > facts["max_retries"],
        "boosted_output_cap": cap,
        "route_visit": visit,
        "rearmed_route_visit": visit + 1,  # reset_route_verdicts.py:30
        "one_shot_visit_spent": retry.invalid_encrypted_content_retry_visit == visit,
        "reasoning_visit_spent": retry.reasoning_mandatory_retry_visit == visit,
    }


# ---- deterministic cases ---------------------------------------------------


def case(name: str, **overrides) -> dict:
    return {"name": name, "facts": {**_DEFAULTS, **overrides}}


CASES = [
    # 1-2. No restart flag: fall through with the restart-count bound reset.
    case("fallthrough_clean_response", restart_count=3, api_call_count=4),
    case("all_retries_exhausted_no_response", response_is_none=True, restart_count=2),
    # 3-6. Redirect restart: refunds the call/budget, is bounded by restart_count.
    case("redirect_refunds_and_continues", restart_redirected=True, restart_count=0),
    case(
        "redirect_unapplied_handed_back_as_steer",
        restart_redirected=True,
        redirect_unapplied="user correction",
    ),
    case(
        "redirect_limit_exceeded",
        restart_redirected=True,
        restart_count=3,
        max_retries=3,
    ),
    case("redirect_limit_exceeded_zero_budget", restart_redirected=True, max_retries=0),
    # 7-9. Interrupt: real exit-reason copy. A consumed restart flag comes FIRST in the
    # real function (:467 before :492), so a redirect armed by the cancel still wins.
    case(
        "interrupt_breaks_with_system_reason",
        interrupted=True,
        tool_interrupt_reason="gateway shutdown",
    ),
    case(
        "interrupt_breaks_with_human_reason",
        interrupted=True,
        tool_interrupt_reason=None,
    ),
    case(
        "redirect_flag_consumed_before_interrupt_check",
        interrupted=True,
        restart_redirected=True,
        tool_interrupt_reason="lease lost",
    ),
    # 10-13. Compressed restart: refund, retry_count bump, re-anchor, handoff guard.
    case(
        "compressed_restart_reanchors",
        restart_compressed=True,
        current_turn_user_idx=7,
        reanchored_user_idx=5,
    ),
    case(
        "compressed_handoff_skip_breaks",
        restart_compressed=True,
        handoff_skip_model_call=True,
        final_response_is_empty=True,
    ),
    case(
        "compressed_handoff_skip_keeps_existing_final",
        restart_compressed=True,
        handoff_skip_model_call=True,
    ),
    case(
        "compressed_precedence_over_rebuilt",
        restart_compressed=True,
        restart_rebuilt=True,
    ),
    # 14-15. Rebuilt-for-fallback restart: refund, clear the preflight block, bounded.
    case(
        "rebuilt_restart_clears_preflight_block",
        restart_rebuilt=True,
        preflight_compression_blocked=True,
    ),
    case(
        "rebuilt_limit_exceeded",
        restart_rebuilt=True,
        restart_count=2,
        max_retries=2,
        preflight_compression_blocked=True,
    ),
    # 16-18. Length continuation: the real boosted_output_cap ladder / ceiling.
    case(
        "length_continuation_boosts_cap",
        restart_length_continuation=True,
        requested_output_cap=4096,
        max_tokens=8192,
        length_continue_retries=2,
    ),
    case(
        "length_continuation_at_model_ceiling",
        restart_length_continuation=True,
        requested_output_cap=8192,
        max_tokens=8192,
        model_output_limit=8192,
    ),
    case(
        "length_continuation_defaults_to_4096",
        restart_length_continuation=True,
        requested_output_cap=None,
        max_tokens=0,
        length_continue_retries=1,
    ),
    # 19-20. Priority ladder over the remaining flags.
    case(
        "redirect_precedence_over_compressed",
        restart_redirected=True,
        restart_compressed=True,
    ),
    case(
        "rebuilt_precedence_over_length",
        restart_rebuilt=True,
        restart_length_continuation=True,
    ),
    # 21-24. Route-scoped one-shot guard resets over injected route visits.
    case("route_visit_new_visit_rearms_guard", raw_route_visit=2, spent_route_visit=0),
    case("route_visit_same_visit_spends_guard", raw_route_visit=2, spent_route_visit=2),
    case(
        "reasoning_visit_same_visit_spends_guard",
        raw_route_visit=3,
        spent_reasoning_visit=3,
    ),
    case(
        "boost_zero_requested_cap_uses_base",
        requested_output_cap=0,
        max_tokens=4096,
        length_continue_retries=0,
    ),
]


def main() -> None:
    cases = [{**source, "expected": _expected(source["facts"])} for source in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
