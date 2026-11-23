"""Record deterministic API-call decisions from the pinned Python.

F4 API-call port of the CPU-bound decision layer of ``agent/turn_api_call.py``: the streaming
call-gate (a REAL named pure helper), the request-shaping ``call_role`` decision, the post-call
redirect-crossing decision, the mid-call interrupt decision and the Nous rate-limit call-gate.
Every read is injected as a literal fact — no clock, env, filesystem, network or LLM call.

The REAL Python helper used here (with source citation) is imported and *executed* on injected
facts:

* ``agent/turn_api_call.py`` — ``_should_stream`` (:46-69).

There is no Python helper named ``call_role``, ``perform_api_call_decision``,
``handle_api_interrupt_decision`` or ``nous_rate_guard_decision``. Each is the pure slice of a real
side-effecting function's body (``perform_api_call`` :93-163, ``handle_api_interrupt`` :177-217,
``nous_rate_limit_guard`` :232-296), inlined here with the same rules and source citations rather
than inventing a new rule. Every side effect (spinner, lock, middleware, LLM transport, session
persist, message append, status buffer, fallback activation, clock) enters as an injected fact.
The Rust replay is ``rust/hermes_core/tests/api_call_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_api_call_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.conversation_loop import INTERRUPT_WAITING_FOR_MODEL_PREFIX  # noqa: E402
from agent.repetition_guard import REPETITION_LOOP_INTERRUPTED  # noqa: E402
from agent.turn_api_call import _should_stream as real_should_stream  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "api_call.json"


# ---- real named pure helper, executed on injected facts ---------------------


def _real_should_stream(facts: dict) -> bool:
    """Execute the real `_should_stream` with its two registry lookups replaced by facts."""
    supports = facts["supports_streaming"]
    profile = None if supports is None else SimpleNamespace(supports_streaming=supports)
    agent = SimpleNamespace(
        provider=facts["provider"],
        base_url=facts["base_url"],
        _disable_streaming=facts["disable_streaming"],
        _has_stream_consumers=lambda: facts["has_stream_consumers"],
        client=Mock() if facts["is_mock_client"] else None,
    )
    with patch("providers.get_provider_profile", lambda name: profile), patch(
        "hermes_cli.runtime_provider_backends._is_external_process_provider",
        lambda name: facts["is_external_process_provider"],
    ):
        return real_should_stream(agent)


# ---- inlined pure decision slices of the three side-effecting verdict funcs -


def _call_role(facts: dict) -> str:
    """`perform_api_call` :116-123 — the metadata ``call_role`` (request shaping)."""
    if facts["is_subagent"]:
        return "delegated"
    if facts["fallback_index"] > 0:
        return "fallback"
    return "primary"


def _perform_api_call(facts: dict) -> dict:
    """`perform_api_call` :154-163 — the response-vs-redirect crossing check."""
    if facts["redirect_crossed_response"]:
        cleared = facts["clear_interrupt_preserve_redirect_succeeded"]
        return {
            "verdict": "break",
            "restart": cleared,
            "interrupted": facts["interrupted"] if cleared else True,
        }
    return {
        "verdict": "fallthrough",
        "restart": False,
        "interrupted": facts["interrupted"],
    }


def _handle_api_interrupt(facts: dict) -> dict:
    """`handle_api_interrupt` :190-217 — redirect restart vs. interrupted partial reply."""
    if facts["pending_redirect"] and facts["clear_interrupt_preserve_redirect_succeeded"]:
        return {
            "verdict": "break",
            "restart": True,
            "interrupted": facts["interrupted"],
            "final_response": facts["prior_final_response"],
        }
    # :193-217 — the non-redirect interrupt path. The partial text is already
    # ``_strip_think_blocks(...).strip()``-ed at the injection site (:200-202).
    interrupted = True
    partial = facts["partial_text"]
    if partial and facts["runaway_repetition"]:
        final = facts["repetition_marker"]  # :203-208
    elif partial:
        final = partial  # :209-213
    else:
        final = f"{facts['interrupt_prefix']}{facts['api_elapsed']:.1f}s elapsed)."  # :215
    return {
        "verdict": "break",
        "restart": False,
        "interrupted": interrupted,
        "final_response": final,
    }


def _nous_rate_guard(facts: dict) -> dict:
    """`nous_rate_limit_guard` :246-296 — skip-the-call gate and its rebinding."""
    if facts["provider"] == "nous" and facts["nous_rate_limit_active"]:
        if facts["fallback_activation_succeeded"]:
            # :270-276 — fallback armed, retry locals reset, break to restart handler.
            return {
                "verdict": "break",
                "retry_count": 0,
                "compression_attempts": 0,
                "has_result": False,
            }
        # :277-293 — no fallback: terminal result with buffered rate-limit context.
        return {
            "verdict": "return",
            "retry_count": facts["retry_count"],
            "compression_attempts": facts["compression_attempts"],
            "has_result": True,
        }
    # :295-296 — no active limit (or not the Nous provider): make the call.
    return {
        "verdict": "fallthrough",
        "retry_count": facts["retry_count"],
        "compression_attempts": facts["compression_attempts"],
        "has_result": False,
    }


def _expected(facts: dict) -> dict:
    return {
        "should_stream": _real_should_stream(facts),
        "call_role": _call_role(facts),
        "perform_api_call": _perform_api_call(facts),
        "handle_api_interrupt": _handle_api_interrupt(facts),
        "nous_rate_guard": _nous_rate_guard(facts),
    }


# ---- deterministic cases ---------------------------------------------------


def facts(
    name: str,
    *,
    disable_streaming: bool = False,
    base_url: str = "https://provider.invalid/v1",
    provider: str = "generic",
    supports_streaming: bool | None = None,
    is_external_process_provider: bool = False,
    has_stream_consumers: bool = True,
    is_mock_client: bool = False,
    is_subagent: bool = False,
    fallback_index: int = 0,
    redirect_crossed_response: bool = False,
    pending_redirect: bool = False,
    clear_interrupt_preserve_redirect_succeeded: bool = False,
    interrupted: bool = False,
    partial_text: str = "",
    runaway_repetition: bool = False,
    api_elapsed: float = 0.0,
    prior_final_response: str = "",
    nous_rate_limit_active: bool = False,
    fallback_activation_succeeded: bool = False,
    retry_count: int = 0,
    compression_attempts: int = 0,
) -> dict:
    return {
        "name": name,
        "facts": {
            "disable_streaming": disable_streaming,
            "base_url": base_url,
            "provider": provider,
            "supports_streaming": supports_streaming,
            "is_external_process_provider": is_external_process_provider,
            "has_stream_consumers": has_stream_consumers,
            "is_mock_client": is_mock_client,
            "is_subagent": is_subagent,
            "fallback_index": fallback_index,
            "redirect_crossed_response": redirect_crossed_response,
            "pending_redirect": pending_redirect,
            "clear_interrupt_preserve_redirect_succeeded": clear_interrupt_preserve_redirect_succeeded,
            "interrupted": interrupted,
            "partial_text": partial_text,
            "runaway_repetition": runaway_repetition,
            "api_elapsed": api_elapsed,
            "repetition_marker": REPETITION_LOOP_INTERRUPTED,
            "interrupt_prefix": INTERRUPT_WAITING_FOR_MODEL_PREFIX,
            "prior_final_response": prior_final_response,
            "nous_rate_limit_active": nous_rate_limit_active,
            "fallback_activation_succeeded": fallback_activation_succeeded,
            "retry_count": retry_count,
            "compression_attempts": compression_attempts,
        },
    }


CASES = [
    # 1-11. _should_stream truth table (turn_api_call.py:46-69; mirrored in
    # tests/agent/test_external_process_streaming.py:45-64).
    facts("stream_default_primary"),
    facts("stream_disabled", disable_streaming=True),
    facts("stream_acp_scheme", base_url="acp://fixture"),
    facts("stream_acp_tcp_scheme_upper", base_url="ACP+TCP://127.0.0.1:9000"),
    facts(
        "stream_process_opt_in",
        base_url="process://fixture",
        is_external_process_provider=True,
        supports_streaming=True,
    ),
    facts(
        "stream_process_without_opt_in",
        base_url="process://fixture",
        is_external_process_provider=True,
        supports_streaming=None,
    ),
    facts(
        "stream_process_explicit_false",
        is_external_process_provider=True,
        supports_streaming=False,
    ),
    facts(
        "stream_no_consumers_moa",
        provider="moa",
        has_stream_consumers=False,
    ),
    facts(
        "stream_no_consumers_mock_client",
        has_stream_consumers=False,
        is_mock_client=True,
    ),
    facts(
        "stream_no_consumers_plain_client",
        has_stream_consumers=False,
    ),
    facts(
        "stream_external_true_capability_true_no_consumers",
        base_url="process://fixture",
        is_external_process_provider=True,
        supports_streaming=True,
        has_stream_consumers=False,
    ),
    # 12-14. perform_api_call post-call redirect-crossing decision (:154-163).
    # Each also pins a distinct call_role from :116-123.
    facts(
        "call_no_redirect_fallthrough",
        is_subagent=True,
        interrupted=False,
    ),
    facts(
        "call_redirect_clear_succeeds_break",
        redirect_crossed_response=True,
        clear_interrupt_preserve_redirect_succeeded=True,
        fallback_index=2,
        interrupted=False,
    ),
    facts(
        "call_redirect_clear_fails_break",
        redirect_crossed_response=True,
        clear_interrupt_preserve_redirect_succeeded=False,
        interrupted=False,
    ),
    # 15-20. handle_api_interrupt decision (:190-217).
    facts(
        "interrupt_redirect_restart_break",
        pending_redirect=True,
        clear_interrupt_preserve_redirect_succeeded=True,
        prior_final_response="keep this",
        interrupted=False,
    ),
    facts(
        "interrupt_redirect_clear_fails_falls_through",
        pending_redirect=True,
        clear_interrupt_preserve_redirect_succeeded=False,
        partial_text="half a reply",
    ),
    facts(
        "interrupt_plain_partial_kept",
        partial_text="Visible draft.",
    ),
    facts(
        "interrupt_runaway_partial_masked",
        partial_text="I. " * 8,
        runaway_repetition=True,
    ),
    facts(
        "interrupt_empty_partial_elapsed",
        api_elapsed=12.3,
    ),
    facts(
        "interrupt_partial_not_flagged_runaway",
        partial_text="INSERT row one\nINSERT row two",
        runaway_repetition=False,
        api_elapsed=1.5,
    ),
    # 21-24. nous_rate_limit_guard call-gate (:246-296).
    facts(
        "nous_not_this_provider_passthrough",
        provider="openai",
        retry_count=2,
        compression_attempts=1,
    ),
    facts(
        "nous_no_active_limit_passthrough",
        provider="nous",
        nous_rate_limit_active=False,
        retry_count=1,
    ),
    facts(
        "nous_limit_fallback_break",
        provider="nous",
        nous_rate_limit_active=True,
        fallback_activation_succeeded=True,
        retry_count=3,
        compression_attempts=2,
    ),
    facts(
        "nous_limit_no_fallback_return",
        provider="nous",
        nous_rate_limit_active=True,
        fallback_activation_succeeded=False,
        retry_count=3,
        compression_attempts=2,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
