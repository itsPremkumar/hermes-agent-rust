"""Record F4-Loop phase fixtures (preflight / request assembly / overflow / truncation)
from the pinned Python with fake agent doubles — no network, no credentials, temp
HERMES_HOME only.

Every case drives the REAL pinned phase function with a minimal fake agent/compressor;
the fakes are the documented seam (the richer real ``AIAgent`` substitutes provider
calls, sessions and summarizers behind them). Rust replays the recorded inputs and
asserts byte-equal outputs in ``rust/hermes_backend/tests/turn_loop_phases_parity.rs``.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(_ROOT))

# Temp home BEFORE any hermes import touches the filesystem (no user state read/written).
_TMP = tempfile.mkdtemp(prefix="hermes-turn-loop-phases-")
os.environ["HERMES_HOME"] = _TMP
os.environ["HERMES_RUNTIME_DIR"] = os.path.join(_TMP, "runtime")

OUT = Path(__file__).resolve().parent / "fixtures" / "turn_loop_phases.json"

from agent.agent_runtime_helpers import (  # noqa: E402
    coerce_tool_name,
    drop_thinking_only_and_merge_users,
    sanitize_api_messages,
    strip_think_blocks,
)
from agent.conversation_loop import (  # noqa: E402
    _canonicalize_api_tool_calls,
    _continuation_overlap_length,
    _join_truncated_parts,
)
from agent.error_classifier import classify_api_error  # noqa: E402
from agent.message_sanitization import (  # noqa: E402
    _sanitize_messages_surrogates,
    normalize_finish_reason,
    serialized_messages_bytes,
)
from agent.model_metadata import (  # noqa: E402
    estimate_request_tokens_rough,
    estimate_tokens_rough,
    get_context_length_from_provider_error,
    is_output_cap_error,
    parse_available_output_tokens_from_error,
)
from agent.repetition_guard import is_repetition_dominated  # noqa: E402
from agent.turn_failure_copy import provider_label_for  # noqa: E402
from agent.turn_overflow import recover_from_overflow  # noqa: E402
from agent.turn_preflight_gate import run_preflight_gate  # noqa: E402
from agent.turn_retry_state import TurnRetryState  # noqa: E402
from agent.turn_truncation import (  # noqa: E402
    boosted_output_cap,
    recover_from_truncation,
)
from session_rules.turns import (  # noqa: E402
    _CODEX_INCOMPLETE_NUDGE as CODEX_NUDGE,
    tool_call_id_variants,
)


def _strip_timestamps(value):
    """Recorder canonicalization: wall-clock stamps are session metadata, not phase logic."""
    if isinstance(value, dict):
        return {k: _strip_timestamps(v) for k, v in value.items() if k != "timestamp"}
    if isinstance(value, list):
        return [_strip_timestamps(v) for v in value]
    return value


def _clone(value):
    return json.loads(json.dumps(value))


class FakeBudget:
    def __init__(self, events):
        self._events = events

    def refund(self):
        self._events.append("budget.refund")


class FakeCompressor:
    """Duck-typed context engine: thresholds, gates and the recorded update calls."""

    def __init__(self, *, threshold_tokens=0, context_length=0, cooldown=0,
                 should_compress=None, defer=None, info=None):
        self.threshold_tokens = threshold_tokens
        self.context_length = context_length
        self.last_prompt_tokens = 0
        self.last_real_prompt_tokens = 0
        self.awaiting_real_usage_after_compression = False
        self.emit_automatic_compaction_status = True
        self._cooldown = cooldown
        self._should = should_compress or (lambda t: False)
        self._defer = defer
        self._info = info
        self.updates = []

    def get_active_compression_failure_cooldown(self):
        return self._cooldown or None

    def should_compress(self, tokens):
        return bool(self._should(tokens))

    def should_defer_preflight_to_real_usage(self, tokens):
        return self._defer(tokens) if self._defer else False

    def should_compress_info(self, tokens):
        if self._info is not None:
            return self._info(tokens)
        return self.should_compress(tokens), None

    def update_model(self, model, context_length=0, **kwargs):
        self.updates.append({"model": model, "context_length": context_length, **kwargs})
        self.context_length = context_length


class FakeAgent:
    """Minimal AIAgent double: records every side effect the phases produce."""

    def __init__(self, *, compression_enabled=True, compressor=None, compress_impl=None,
                 model="test-model", provider="openai", base_url="https://api.example.com/v1",
                 api_mode="chat_completions", tools=None, max_tokens=4096,
                 ollama_num_ctx=None, lock_skip=None, transient=None, timed_out=False):
        self.compression_enabled = compression_enabled
        self.context_compressor = compressor or FakeCompressor()
        self.model = model
        self.provider = provider
        self.base_url = base_url
        self.api_mode = api_mode
        self.api_key = "test-key"
        self.session_id = "sess-fixture"
        self.log_prefix = ""
        self.tools = tools
        self.max_tokens = max_tokens
        self.ephemeral_system_prompt = ""
        self.prefill_messages = []
        self._ollama_num_ctx = ollama_num_ctx
        self._usage_anchor = None
        self._request_pressure_anchored = False
        self._compression_skipped_due_to_lock = lock_skip
        self._compression_blocked_transient = transient
        self._last_compression_timed_out = timed_out
        self._compression_feasibility_checked = True
        self._last_compression_attempt_recorded = True
        self._last_compression_attempt_in_place = True
        self._last_compaction_in_place = False
        self._ephemeral_reasoning_off = False
        self._ephemeral_max_output_tokens = None
        self._hold_stream = False
        self._current_turn_id = ""
        self._fallback_chain = []
        self._fallback_index = 0
        self._persist_user_message_idx = None
        self.events = []
        self.iteration_budget = FakeBudget(self.events)
        self._compress_impl = compress_impl

    # recording surface
    def _emit_status(self, message):
        self.events.append(("status", str(message)))

    def _emit_diagnostic_status(self, message):
        self.events.append(("diagnostic", message))

    def _emit_diagnostic_wait(self, message):
        self.events.append(("diagnostic_wait", message))

    def _buffer_status(self, message):
        self.events.append(("buffer_status", message))

    def _buffer_diagnostic_status(self, message):
        self.events.append(("buffer_diagnostic", message))

    def _buffer_vprint(self, message):
        self.events.append(("buffer_vprint", message))

    def _vprint(self, message, **kwargs):
        self.events.append(("vprint", message))

    def _safe_print(self, message):
        self.events.append(("print", message))

    def _flush_status_buffer(self):
        self.events.append(("flush",))

    def _persist_session(self, messages, history):
        self.events.append(("persist", len(messages)))

    def _warn_context_overflow_blocked(self, reason, tokens, threshold):
        self.events.append(("warn_overflow_blocked", reason, tokens, threshold))

    def _warn_uncompressed_context_overflow(self, tokens, ctx):
        self.events.append(("warn_uncompressed_overflow", tokens, ctx))

    def _clear_context_overflow_warn(self):
        self.events.append(("clear_overflow_warn",))

    def _cleanup_task_resources(self, task_id):
        self.events.append(("cleanup", str(task_id)))

    # compression seam: returns (messages, active_system_prompt) like agent._compress_context
    def _compress_context(self, messages, system_message, **kwargs):
        self.events.append(("compress_context", kwargs.get("trigger"),
                            kwargs.get("approx_tokens"), kwargs.get("overflow_reason")))
        if self._compress_impl is None:
            raise AssertionError("case did not provide a compress_impl")
        return self._compress_impl(messages, self), system_message

    def _try_strip_image_parts_from_tool_messages(self, api_messages, remember_model=True):
        return False


def shrink_middle(messages, agent):
    """Deterministic compaction: keep the first and last rows, replace the middle ones."""
    if len(messages) <= 2:
        return list(messages)
    return [messages[0], {"role": "user", "content": "[compacted summary]"}, messages[-1]]


def same_messages(messages, agent):
    """No-op compaction: the engine returned the SAME list object (nothing committed)."""
    return messages


# ── Section 1: sanitize_api_messages (agent.agent_runtime_helpers.sanitize_api_messages) ────

def _msg(role, content, **extra):
    return {"role": role, "content": content, **extra}


def _call(cid, name="read_file", args='{"path": "a.py"}'):
    return {"id": cid, "type": "function", "function": {"name": name, "arguments": args}}


def build_sanitize_cases():
    return [
        {"name": "clean_passthrough",
         "input": [_msg("system", "sys"), _msg("user", "hello"), _msg("assistant", "hi")]},
        {"name": "drop_invalid_roles",
         "input": [_msg("system", "sys"), _msg("verifier", "bad"), _msg("user", "hello")]},
        {"name": "heal_empty_non_final",
         "input": [_msg("system", "sys"), _msg("assistant", ""), _msg("user", "hello")]},
        {"name": "final_empty_untouched",
         "input": [_msg("system", "sys"), _msg("user", "hello"), _msg("assistant", "")]},
        {"name": "drop_empty_tool_calls_array",
         "input": [_msg("user", "go"), _msg("assistant", "doing", tool_calls=[]),
                   _msg("assistant", "done")]},
        {"name": "repair_invalid_tool_call_name",
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[_call("c1", name="multi_tool_use.parallel")])]},
        {"name": "repair_empty_tool_call_name",
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[_call("c1", name="")])]},
        {"name": "drop_result_without_id",
         "input": [_msg("user", "go"), _msg("assistant", None, tool_calls=[_call("c1")]),
                   _msg("tool", "x" * 50, tool_call_id="")]},
        {"name": "positional_orphan_result_dropped",
         "input": [_msg("user", "go"), _msg("tool", "orphan", tool_call_id="c9"),
                   _msg("assistant", None, tool_calls=[_call("c1")])]},
        {"name": "positional_stub_injected",
         "input": [_msg("user", "go"), _msg("assistant", None, tool_calls=[_call("c1")]),
                   _msg("user", "next")]},
        {"name": "duplicate_result_dropped",
         "input": [_msg("user", "go"), _msg("assistant", None, tool_calls=[_call("c1")]),
                   _msg("tool", "first", tool_call_id="c1"),
                   _msg("tool", "second", tool_call_id="c1")]},
        {"name": "duplicate_call_collapsed",
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[
                       _call("c1"), _call("c1", args='{"path": "b.py"}')])]},
        {"name": "realign_tool_result_name",
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[_call("c1", name="read_file")]),
                   _msg("tool", "ok", tool_call_id="c1", name="wrong_name")]},
        {"name": "llamacpp_constant_id_reused",
         "input": [_msg("user", "go"), _msg("assistant", None, tool_calls=[_call("c1")]),
                   _msg("tool", "one", tool_call_id="c1"),
                   _msg("assistant", None, tool_calls=[_call("c1")]),
                   _msg("tool", "two", tool_call_id="c1")]},
    ]


# ── Section 2: drop_thinking_only_and_merge_users ────────────────────────────────────────────

def build_thinking_drop_cases():
    return [
        {"name": "thinking_only_dropped", "drop_nudge_marker": None,
         "input": [_msg("user", "go"),
                   _msg("assistant", "", reasoning_content="let me plan"),
                   _msg("assistant", "done")]},
        {"name": "thinking_with_details_dropped", "drop_nudge_marker": None,
         "input": [_msg("user", "go"),
                   _msg("assistant", "", reasoning_content="plan",
                        reasoning_details=[{"type": "text", "text": "details"}]),
                   _msg("assistant", "done")]},
        {"name": "text_with_reasoning_kept", "drop_nudge_marker": None,
         "input": [_msg("user", "go"),
                   _msg("assistant", "visible answer", reasoning_content="plan"),
                   _msg("assistant", "done")]},
        {"name": "tool_call_assistant_kept", "drop_nudge_marker": None,
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[_call("c1")])]},
        {"name": "adjacent_users_merged_strings", "drop_nudge_marker": None,
         "input": [_msg("user", "first"), _msg("user", "second")]},
        {"name": "codex_nudge_dropped_cross_protocol", "drop_nudge_marker": CODEX_NUDGE,
         "input": [_msg("user", CODEX_NUDGE), _msg("assistant", "final")]},
        {"name": "nudge_between_dropped_reasoning_and_tool_result", "drop_nudge_marker": CODEX_NUDGE,
         "input": [_msg("assistant", "", reasoning_content="stall"),
                   _msg("user", CODEX_NUDGE),
                   _msg("tool", "result", tool_call_id="c1")]},
    ]


# ── Section 3: send-path canonicalization (whitespace → tool-call JSON → surrogates) ─────────

def canonicalize_wire_messages(messages):
    """The load-bearing send-path order of
    ``agent/turn_request_assembly.py::assemble_api_request`` for its deterministic subset:
    whitespace strip → ``_canonicalize_api_tool_calls`` → ``_sanitize_messages_surrogates``."""
    out = []
    for am in messages:
        if isinstance(am.get("content"), str):
            am = {**am, "content": am["content"].strip()}
        out.append(am)
    _canonicalize_api_tool_calls(out)
    _sanitize_messages_surrogates(out)
    return out


def build_canonicalize_cases():
    return [
        {"name": "whitespace_and_args_canonicalized",
         "input": [_msg("system", "  sys prompt  "), _msg("user", "  go  "),
                   _msg("assistant", None, tool_calls=[
                       _call("c1", args='{ "path": "a.py", "mode": "r" }')])]},
        {"name": "malformed_args_repaired",
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[
                       _call("c1", args='{"path": "a.py", ')])]},
        {"name": "unrepairable_args_become_empty_object",
         "input": [_msg("user", "go"),
                   _msg("assistant", None, tool_calls=[
                       _call("c1", args='not json at all (((')])]},
    ]


# ── Section 4: text token estimate (seed of the pressure model) ──────────────────────────────

ESTIMATE_CASES = [
    {"name": "empty", "text": ""},
    {"name": "ascii_short", "text": "hello world"},
    {"name": "ascii_ceiling", "text": "ab"},
    {"name": "cjk_dense", "text": "你好世界测试"},
    {"name": "mixed_cjk_ascii", "text": "error: ファイルが見つかりません (path=/tmp/x)"},
    {"name": "cyrillic", "text": "ошибка доступа запрещён"},
    {"name": "hangul", "text": "한국어 테스트 입니다"},
]


# ── Section 5: preflight gate verdicts ───────────────────────────────────────────────────────

PREFLIGHT_HISTORY = [
    {"role": "system", "content": "system prompt"},
    {"role": "user", "content": "first question"},
    {"role": "assistant", "content": "first answer"},
    {"role": "user", "content": "second question"},
]


def _run_preflight_case(name, *, pressure=5000, threshold=100000, attempts=0, max_attempts=3,
                        api_call_count=2, compression_enabled=True, compressor=None,
                        compress_impl=None, provider_overflow_pending=False, last_pressure=None,
                        preflight_blocked=False, timed_out=False, ollama_num_ctx=None, tools=None,
                        lock_skip=None, transient=None, grow_window=None):
    compressor = compressor or FakeCompressor(threshold_tokens=threshold, context_length=128000)
    agent = FakeAgent(compression_enabled=compression_enabled, compressor=compressor,
                      compress_impl=compress_impl, ollama_num_ctx=ollama_num_ctx, tools=tools,
                      lock_skip=lock_skip, transient=transient, timed_out=timed_out)
    compress_noop = compress_impl is same_messages
    defer_active = bool(compressor._defer is not None and compressor._defer(pressure))
    info = compressor._info(pressure) if compressor._info is not None else None
    patchers = [patch("agent.conversation_loop._maybe_grow_local_window",
                      return_value=grow_window)]
    with patchers[0]:
        verdict = run_preflight_gate(
            agent,
            request_pressure_tokens=pressure,
            _moa_prepared_request=None,
            pending_moa_prepared_request=None,
            messages=list(PREFLIGHT_HISTORY),
            system_message=PREFLIGHT_HISTORY[0],
            user_message=PREFLIGHT_HISTORY[-1],
            active_system_prompt="system prompt",
            conversation_history=None,
            api_call_count=api_call_count,
            compression_attempts=attempts,
            max_compression_attempts=max_attempts,
            effective_task_id="task",
            final_response=None,
            failed=False,
            _turn_exit_reason=None,
            _compression_timeout_exhausted=False,
            _preflight_compression_blocked=preflight_blocked,
            _provider_overflow_recovery_pending=provider_overflow_pending,
            _last_preflight_pressure=last_pressure,
        )
    result = verdict.result
    recorded_result = None
    if result is not None:
        recorded_result = {
            k: (len(v) if k == "messages" and isinstance(v, list) else v)
            for k, v in result.items() if k != "messages"
        }
    return {
        "name": name,
        "input": {
            "request_pressure_tokens": pressure,
            "api_call_count": api_call_count,
            "compression_attempts": attempts,
            "max_compression_attempts": max_attempts,
            "compression_enabled": compression_enabled,
            "provider_overflow_recovery_pending": provider_overflow_pending,
            "preflight_compression_blocked": preflight_blocked,
            "last_preflight_pressure": last_pressure,
            "threshold_tokens": compressor.threshold_tokens,
            "context_length": compressor.context_length,
            "ollama_num_ctx": ollama_num_ctx,
            "has_tools": bool(tools),
            "model": agent.model,
            "session_id": agent.session_id,
            "messages_len": len(PREFLIGHT_HISTORY),
            "grow_window": grow_window,
            "should_compress": compressor.should_compress(pressure),
            "defer_preflight": defer_active,
            "cooldown": compressor._cooldown or None,
            "should_compress_info": None if info is None else [info[0], info[1]],
            "lock_skip": bool(lock_skip),
            "transient_block": bool(transient),
            "timed_out": bool(timed_out),
            "compress_noop": compress_noop,
        },
        "verdict": {
            "action": verdict.action,
            "api_call_count": verdict.api_call_count,
            "compression_attempts": verdict.compression_attempts,
            "messages_len": len(verdict.messages),
            "final_response": verdict.final_response,
            "failed": verdict.failed,
            "turn_exit_reason": verdict._turn_exit_reason,
            "compression_timeout_exhausted": verdict._compression_timeout_exhausted,
            "preflight_compression_blocked": verdict._preflight_compression_blocked,
            "provider_overflow_recovery_pending": verdict._provider_overflow_recovery_pending,
            "last_preflight_pressure": verdict._last_preflight_pressure,
            "result": recorded_result,
        },
        "events": agent.events,
        "compressor_updates": compressor.updates,
    }


def record_preflight_gate():
    over = FakeCompressor(threshold_tokens=1000, context_length=128000,
                          should_compress=lambda t: True)
    return [
        _run_preflight_case("fallthrough_below_threshold"),
        _run_preflight_case("compression_pass_continue", threshold=1000, compressor=over,
                            compress_impl=shrink_middle),
        _run_preflight_case("defer_on_noisy_estimate", threshold=1000,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      should_compress=lambda t: True,
                                                      defer=lambda t: True)),
        _run_preflight_case("cooldown_blocks_with_reason", threshold=1000,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      should_compress=lambda t: True, cooldown=300,
                                                      info=lambda t: (True, "cooldown:host-timeout"))),
        _run_preflight_case("compression_disabled_overflow_warn", compression_enabled=False,
                            threshold=1000, pressure=9000,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=8000)),
        _run_preflight_case("lock_skip_refunds_attempt", threshold=1000, attempts=1,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      should_compress=lambda t: True),
                            compress_impl=same_messages, lock_skip=True),
        _run_preflight_case("transient_block_refunds_attempt", threshold=1000, attempts=1,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      should_compress=lambda t: True),
                            compress_impl=same_messages, transient="cooldown:summary-failure"),
        _run_preflight_case("compression_timeout_break", threshold=1000,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      should_compress=lambda t: True),
                            compress_impl=shrink_middle, timed_out=True),
        _run_preflight_case("provider_overflow_exhausted", threshold=1000, attempts=3,
                            max_attempts=3, provider_overflow_pending=True),
        _run_preflight_case("provider_overflow_deferred_on_cooldown", threshold=1000, attempts=1,
                            provider_overflow_pending=True,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      cooldown=120, should_compress=lambda t: True)),
        _run_preflight_case("insufficient_progress_blocks_preflight", threshold=1000,
                            pressure=4900, last_pressure=4800,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=128000,
                                                      should_compress=lambda t: True)),
        _run_preflight_case("ollama_runtime_context_too_small", threshold=100000, pressure=20000,
                            ollama_num_ctx=4096,
                            tools=[{"type": "function",
                                    "function": {"name": "echo", "parameters": {}}}]),
        _run_preflight_case("grow_local_window_continue", threshold=1000, grow_window=131072,
                            compressor=FakeCompressor(threshold_tokens=1000, context_length=8192,
                                                      should_compress=lambda t: True)),
    ]


# ── Section 6: overflow classification ───────────────────────────────────────────────────────

class FakeError(Exception):
    def __init__(self, message, status_code=None):
        super().__init__(message)
        self.status_code = status_code


OVERFLOW_CLASSIFY_CASES = [
    {"name": "payload_413", "message": "request entity too large", "status": 413},
    {"name": "payload_message_400", "message": "Request payload too large for processing", "status": 400},
    {"name": "context_openai_split", "message": "This model's maximum context length is 128000 tokens. However, you requested 36865 tokens (36865 in the messages, 65536 in the completion). Please reduce the length of the messages or completion.", "status": 400},
    {"name": "context_anthropic_style", "message": "prompt is too long: 233153 tokens > 200000 maximum", "status": 400},
    {"name": "context_generic", "message": "Your prompt exceeds the maximum context length for this model.", "status": 400},
    {"name": "output_cap_parseable", "message": "max_tokens is too large: 65536. This model supports at most 32768 completion tokens.", "status": 400},
    {"name": "output_cap_anthropic", "message": "max_tokens: 100000 > 64000, which is the maximum allowed number of output tokens", "status": 400},
    {"name": "output_cap_unparseable", "message": "The requested max_tokens exceeds the model's allowed output cap.", "status": 400},
    {"name": "ratelimit_not_overflow", "message": "rate limit exceeded", "status": 429},
    {"name": "server_not_overflow", "message": "internal server error", "status": 500},
    {"name": "unauthorized_not_overflow", "message": "invalid api key", "status": 401},
    {"name": "sglang_window_and_input", "message": "The request exceeds the maximum context length of 131072 tokens. You requested a total of 132528 tokens: 66992 tokens from the input messages and 65536 tokens for the completion, but the model can only handle a maximum of 131072.", "status": 400},
    {"name": "lmstudio_chars", "message": "the maximum context length is 8192 tokens. However, the prompt contains 30000 characters.", "status": 400},
    {"name": "vllm_at_least", "message": "This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (1000 in the messages, 8000 in the completion). Please reduce the length of either.", "status": 400},
]


def record_overflow_classify():
    recorded = []
    for case in OVERFLOW_CLASSIFY_CASES:
        err = FakeError(case["message"], case["status"])
        classified = classify_api_error(
            err, provider="openai", model="test-model",
            approx_tokens=40000, context_length=128000, num_messages=10,
            base_url="https://api.example.com/v1", api_key="test-key",
        )
        recorded.append({
            "name": case["name"],
            "input": {"message": case["message"], "status": case["status"]},
            "classified": {
                "reason": classified.reason.value,
                "retryable": bool(classified.retryable),
                "should_compress": bool(classified.should_compress),
            },
            "parsed": {
                "available_output_tokens": parse_available_output_tokens_from_error(case["message"]),
                "context_limit_vs_200k": get_context_length_from_provider_error(case["message"], 200000),
                "context_limit_vs_64k": get_context_length_from_provider_error(case["message"], 65536),
                "is_output_cap": is_output_cap_error(case["message"]),
            },
        })
    return recorded


# ── Section 7: overflow recovery ladder ──────────────────────────────────────────────────────

OVERFLOW_HISTORY = [
    {"role": "system", "content": "system prompt"},
    {"role": "user", "content": "go"},
    {"role": "assistant", "content": None, "tool_calls": [_call("c1")]},
    {"role": "tool", "content": "x" * 3000, "tool_call_id": "c1"},
    {"role": "user", "content": "continue"},
]


def record_overflow_ladder():
    def _case(name, *, error, status, compress_impl=shrink_middle, attempts=0, max_attempts=3,
              api_call_count=1, base_url="https://api.example.com/v1",
              wrapped_output_cap_budget=None, context_length=200000, provider="openai",
              lock_skip=None, transient=None):
        compressor = FakeCompressor(threshold_tokens=1000, context_length=context_length)
        agent = FakeAgent(compressor=compressor, compress_impl=compress_impl,
                          base_url=base_url, provider=provider, lock_skip=lock_skip,
                          transient=transient)
        msgs = _clone(OVERFLOW_HISTORY)
        api_msgs = _clone(OVERFLOW_HISTORY)
        request_tokens = estimate_request_tokens_rough(api_msgs, tools=None)
        retry = TurnRetryState()
        err = FakeError(error, status)
        classified = classify_api_error(
            err, provider=provider, model="test-model",
            approx_tokens=40000, context_length=context_length,
            num_messages=len(msgs), base_url=base_url, api_key="test-key",
        )
        save_calls = []
        with patch("agent.turn_overflow.time.sleep", lambda _s: None), \
                patch("agent.model_metadata.save_provider_context_length",
                      side_effect=lambda model, base, length, provider="": save_calls.append(
                          {"model": model, "base_url": base, "length": length})):
            verdict = recover_from_overflow(
                agent, err, classified, retry,
                status_code=status, error_msg=error,
                wrapped_output_cap_budget=wrapped_output_cap_budget,
                messages=msgs, api_messages=api_msgs,
                system_message={"role": "system", "content": "system prompt"},
                active_system_prompt="system prompt", conversation_history=None,
                approx_tokens=40000, compression_attempts=attempts,
                max_compression_attempts=max_attempts, api_call_count=api_call_count,
                effective_task_id="task",
            )
        result = verdict.result
        recorded_result = None
        if result is not None:
            recorded_result = {
                k: (len(v) if k == "messages" and isinstance(v, list) else v)
                for k, v in result.items() if k != "messages"
            }
        return {
            "name": name,
            "input": {
                "error": error,
                "status": status,
                "classified_reason": classified.reason.value,
                "compression_attempts": attempts,
                "max_compression_attempts": max_attempts,
                "api_call_count": api_call_count,
                "context_length": context_length,
                "base_url": base_url,
                "provider": provider,
                "wrapped_output_cap_budget": wrapped_output_cap_budget,
                "request_tokens": request_tokens,
                "approx_tokens": 40000,
                "messages_bytes": serialized_messages_bytes(msgs),
                "max_tokens": agent.max_tokens,
                "compress_noop": compress_impl is same_messages,
                "lock_skip": bool(lock_skip),
                "transient_block": bool(transient),
                "model": agent.model,
                "session_id": agent.session_id,
                "messages": _strip_timestamps(msgs),
            },
            "verdict": {
                "action": verdict.action,
                "compression_attempts": verdict.compression_attempts,
                "provider_overflow_recovery_pending": verdict.provider_overflow_recovery_pending,
                "is_context_length_error": verdict.is_context_length_error,
                "approx_tokens": verdict.approx_tokens,
                "messages_len": len(verdict.messages),
                "result": recorded_result,
                "restart_with_compressed_messages": retry.restart_with_compressed_messages,
                "restart_with_length_continuation": retry.restart_with_length_continuation,
            },
            "events": agent.events,
            "ephemeral_max_output_tokens": agent._ephemeral_max_output_tokens,
            "compressor_context_length": compressor.context_length,
            "saved_context_lengths": save_calls,
        }

    return [
        _case("payload_413_compress_shrink", error="request entity too large", status=413),
        _case("payload_413_cannot_compress", error="request entity too large", status=413,
              compress_impl=same_messages),
        _case("payload_413_attempts_exhausted", error="request entity too large", status=413,
              attempts=3, max_attempts=3),
        _case("payload_413_lock_deferred", error="request entity too large", status=413,
              compress_impl=same_messages, lock_skip=True),
        _case("payload_413_transient_deferred", error="request entity too large", status=413,
              compress_impl=same_messages, transient="cooldown:summary-failure"),
        _case("context_length_adopt_and_compress",
              error="This model's maximum context length is 32768 tokens. However, your prompt has 40000 tokens.",
              status=400),
        _case("output_cap_clamped",
              error="max_tokens is too large: 65536. This model supports at most 32768 completion tokens.",
              status=400),
        _case("output_cap_unparseable_fails_fast",
              error="max_tokens is too large for this model. Supports at most the configured limit.",
              status=400),
        _case("unexplained_rejection_local_server",
              error="Your prompt exceeds the maximum context length for this model.",
              status=400, base_url="http://127.0.0.1:11434/v1"),
        _case("context_length_attempts_exhausted",
              error="prompt is too long: 233153 tokens > 200000 maximum",
              status=400, attempts=3, max_attempts=3),
    ]


# ── Section 8: truncation recovery ladder ────────────────────────────────────────────────────

_RESPONSE = object()  # sentinel: transport echoes the response back


class FakeTransport:
    def __init__(self, result):
        self._result = result

    def normalize_response(self, response, strip_tool_prefix=False):
        return response if self._result is _RESPONSE else self._result


class FakeTruncAgent(FakeAgent):
    """Truncation-side double: the phase's message builders are simplified, the ladder is real."""

    def __init__(self, *, normalized_response=_RESPONSE, **kwargs):
        super().__init__(**kwargs)
        self.transport = FakeTransport(normalized_response)

    def _get_transport(self):
        return self.transport

    def _build_assistant_message(self, assistant_message, finish_reason):
        return {"role": "assistant", "content": getattr(assistant_message, "content", None),
                "finish_reason": finish_reason}

    def _strip_think_blocks(self, content):
        return strip_think_blocks(self, content)

    def _has_content_after_think_block(self, content):
        return bool(content) and bool(strip_think_blocks(self, content).strip())

    def _get_messages_up_to_last_assistant(self, messages):
        for i in range(len(messages) - 1, -1, -1):
            if isinstance(messages[i], dict) and messages[i].get("role") == "assistant":
                return list(messages[:i])
        return list(messages)

    @staticmethod
    def _requested_output_cap_from_api_kwargs(api_kwargs):
        if not isinstance(api_kwargs, dict):
            return None
        for key in ("max_output_tokens", "max_completion_tokens", "max_tokens"):
            try:
                value = int(api_kwargs.get(key))
            except (TypeError, ValueError):
                continue
            if value > 0:
                return value
        return None

    def _try_activate_fallback(self, reason):
        return False

    def _has_pending_fallback(self):
        return False


TRUNCATION_HISTORY = [
    {"role": "system", "content": "system prompt"},
    {"role": "user", "content": "write a long essay"},
]

OUTPUT_LIMIT_NUDGE = (
    "[System: Your previous response was truncated by the output length limit. Continue exactly "
    "where you left off. Do not restart or repeat prior text. Finish the answer directly.]"
)


def record_truncation_ladder():
    def _case(name, *, response_content, response_tool_calls=None, response_id="resp-1",
              usage_prompt=None, context_length=0, messages=None, api_mode="chat_completions",
              length_continue_retries=0, truncated_response_parts=None,
              truncated_tool_call_retries=0, finish_reason="length", api_kwargs=None,
              normalized_response=_RESPONSE):
        agent = FakeTruncAgent(api_mode=api_mode, normalized_response=normalized_response,
                               compressor=FakeCompressor(threshold_tokens=0,
                                                         context_length=context_length))
        usage = None
        if usage_prompt is not None:
            usage = SimpleNamespace(prompt_tokens=usage_prompt, completion_tokens=10,
                                    total_tokens=usage_prompt + 10)
        response = SimpleNamespace(
            content=response_content, tool_calls=response_tool_calls, id=response_id,
            usage=usage, finish_reason=finish_reason,
        )
        msgs = _clone(messages if messages is not None else TRUNCATION_HISTORY)
        verdict = recover_from_truncation(
            agent, response, finish_reason, TurnRetryState(),
            messages=msgs, conversation_history=None,
            api_kwargs=api_kwargs if api_kwargs is not None else {"max_tokens": 4096},
            api_call_count=1, effective_task_id="task",
            current_turn_user_idx=1,
            length_continue_retries=length_continue_retries,
            # JSON cannot carry tuples; the real loop passes (text, is_stub) tuples.
            truncated_response_parts=[tuple(p) for p in (truncated_response_parts or [])],
            truncated_tool_call_retries=truncated_tool_call_retries,
            retry_count=0, compression_attempts=0,
        )
        result = verdict.result
        recorded_result = None
        if result is not None:
            recorded_result = {
                k: (len(v) if k == "messages" and isinstance(v, list) else v)
                for k, v in result.items() if k != "messages"
            }
        return {
            "name": name,
            "input": {
                "response_content": response_content,
                "has_tool_calls": bool(response_tool_calls),
                "response_id": response_id,
                "finish_reason": finish_reason,
                "usage_prompt_tokens": usage_prompt,
                "context_length": context_length,
                "api_mode": api_mode,
                "length_continue_retries": length_continue_retries,
                "truncated_response_parts": truncated_response_parts or [],
                "truncated_tool_call_retries": truncated_tool_call_retries,
                "api_kwargs": api_kwargs if api_kwargs is not None else {"max_tokens": 4096},
                "messages": _strip_timestamps(messages if messages is not None else TRUNCATION_HISTORY),
                "max_tokens": 4096,
                "api_call_count": 1,
                "normalized_response_is_none": normalized_response is None,
            },
            "verdict": {
                "action": verdict.action,
                "messages": _strip_timestamps(verdict.messages),
                "length_continue_retries": verdict.length_continue_retries,
                "truncated_response_parts": verdict.truncated_response_parts,
                "truncated_tool_call_retries": verdict.truncated_tool_call_retries,
                "result": recorded_result,
            },
            "events": agent.events,
            "ephemeral_max_output_tokens": agent._ephemeral_max_output_tokens,
            "ephemeral_reasoning_off": agent._ephemeral_reasoning_off,
        }

    fragment_row = {"role": "assistant", "content": "partial one",
                    "_length_continuation_fragment": True, "finish_reason": "length"}
    nudge_row = {"role": "user", "content": OUTPUT_LIMIT_NUDGE,
                 "_length_continuation_nudge": True}
    write_call = {"id": "c1", "type": "function",
                  "function": {"name": "write_file",
                               "arguments": '{"path": "a.py", "cont'}}
    tool_tail = [
        {"role": "system", "content": "system prompt"},
        {"role": "user", "content": "write the file"},
        {"role": "assistant", "content": None,
         "tool_calls": [_call("c0")]},
        {"role": "tool", "content": "old", "tool_call_id": "c0"},
    ]

    return [
        _case("text_continuation_nudge", response_content="partial text so far, and the"),
        _case("text_continuation_network_stub", response_content="partial after drop",
              response_id="partial-stream-stub"),
        _case("thinking_only_turns_reasoning_off", response_content=None),
        _case("thinking_exhausted_aborts",
              response_content="<think>long reasoning only</think>"),
        _case("repetition_dominated_aborts",
              response_content="The same line repeats forever here. " * 40),
        _case("continuation_ceiling_collapses_trail",
              response_content="final fragment", length_continue_retries=3,
              truncated_response_parts=[["partial one", False], ["partial two", False]],
              messages=TRUNCATION_HISTORY + [fragment_row, nudge_row]),
        _case("window_filled_no_room", response_content="started the answer",
              usage_prompt=9900, context_length=10000),
        _case("truncated_tool_call_retry", response_content=None,
              response_tool_calls=[write_call]),
        _case("truncated_tool_call_exhausted", response_content=None,
              truncated_tool_call_retries=4, response_tool_calls=[write_call],
              messages=tool_tail),
        _case("rollback_to_last_assistant", response_content="x",
              normalized_response=None),
        _case("first_message_truncated_fails", response_content="x",
              normalized_response=None,
              messages=[{"role": "user", "content": "only message"}]),
    ]


# ── Section 9: primitives ────────────────────────────────────────────────────────────────────

def record_primitives():
    boosted = []
    for requested, n, base, max_tokens in [
        (4096, 1, None, 4096),
        (4096, 2, None, 4096),
        (4096, 4, None, 4096),
        (30000, 1, None, 30000),
        (50000, 1, None, 50000),
        (None, 1, None, 4096),
        (4096, 1, 2048, 4096),
        (70000, 1, None, 70000),
    ]:
        agent = FakeAgent(max_tokens=max_tokens, api_mode="chat_completions")
        boosted.append({
            "requested_cap": requested, "n": n, "base": base, "max_tokens": max_tokens,
            "model_output_limit": None,
            "result": boosted_output_cap(agent, requested, n, base=base),
        })

    repetition = [
        {"name": "short_repeat_ok", "text": "ab" * 50},
        {"name": "line_loop", "text": "The same line repeats forever here.\n" * 40},
        {"name": "window_loop", "text": ("A" * 30 + "0123456789" * 3) * 30},
        {"name": "long_prose_ok",
         "text": "".join(f"Distinct sentence {i} talks about topic {i}. " for i in range(40))},
        {"name": "exactly_threshold", "text": "word " * 100},
    ]
    for case in repetition:
        case["dominated"] = is_repetition_dominated(case["text"])

    joins = [
        {"name": "simple_join", "parts": [["partial one", False], ["partial two", False]]},
        {"name": "space_seam", "parts": [["ends with ", False], ["continues", False]]},
        {"name": "no_overlap_short", "parts": [["abc", False], ["def", False]]},
        {"name": "stub_overlap", "parts": [["common tail of forty chars ----XXXXXXXX", True],
                                           ["common tail of forty chars ----XXXXXXXX and more", False]]},
        {"name": "empty_fragment", "parts": [["", False], ["text", False]]},
    ]
    for case in joins:
        parts = [tuple(p) for p in case["parts"]]
        case["joined"] = _join_truncated_parts(parts)
        case["overlap"] = _continuation_overlap_length(parts[0][0], parts[1][0])

    finish_reasons = [
        {"raw": raw, "normalized": normalize_finish_reason(raw)}
        for raw in ["MAX_TOKENS", "end", "function_call", "stop", "STOP", "length", None, ""]
    ]

    id_variants = [
        {"tc": {"id": "call_1", "type": "function",
                "function": {"name": "f", "arguments": "{}"}},
         "variants": sorted(tool_call_id_variants({"id": "call_1"}))},
        {"tc": {"id": "call_1", "call_id": "call_1|resp_9"},
         "variants": sorted(tool_call_id_variants({"id": "call_1", "call_id": "call_1|resp_9"}))},
        {"tc": {"id": "  "}, "variants": sorted(tool_call_id_variants({"id": "  "}))},
    ]

    tool_names = [
        {"name": name, "coerced": coerce_tool_name(name)}
        for name in ["read_file", "multi_tool_use.parallel", "", None, "bad name!", "x" * 80]
    ]

    labels = [
        {"provider": p, "label": provider_label_for(p)}
        for p in ["openrouter", "nous", "openai", ""]
    ]

    return {
        "boosted_output_cap": boosted,
        "repetition": repetition,
        "join_parts": joins,
        "normalize_finish_reason": finish_reasons,
        "tool_call_id_variants": id_variants,
        "coerce_tool_name": tool_names,
        "provider_labels": labels,
    }


def main():
    data = {
        "meta": {
            "generator": "gen_turn_loop_phases_fixtures.py",
            "sections": ["sanitize", "thinking_drop", "canonicalize", "estimate",
                         "preflight_gate", "overflow_classify", "overflow_ladder",
                         "truncation_ladder", "primitives"],
        },
        "sanitize": [],
        "thinking_drop": [],
        "canonicalize": [],
        "estimate": [],
        "preflight_gate": [],
        "overflow_classify": [],
        "overflow_ladder": [],
        "truncation_ladder": [],
        "primitives": {},
    }

    for case in build_sanitize_cases():
        output = sanitize_api_messages(_clone(case["input"]))
        data["sanitize"].append({
            "name": case["name"],
            "input": case["input"],
            "output": _strip_timestamps(output),
            "output_bytes": serialized_messages_bytes(output),
        })

    for case in build_thinking_drop_cases():
        output = drop_thinking_only_and_merge_users(
            _clone(case["input"]), drop_nudge_marker=case["drop_nudge_marker"]
        )
        data["thinking_drop"].append({
            "name": case["name"],
            "drop_nudge_marker": case["drop_nudge_marker"],
            "input": case["input"],
            "output": _strip_timestamps(output),
        })

    for case in build_canonicalize_cases():
        output = canonicalize_wire_messages(_clone(case["input"]))
        data["canonicalize"].append({
            "name": case["name"],
            "input": case["input"],
            "output": _strip_timestamps(output),
            "output_bytes": serialized_messages_bytes(output),
        })

    for case in ESTIMATE_CASES:
        data["estimate"].append({
            "name": case["name"], "text": case["text"],
            "tokens": estimate_tokens_rough(case["text"]),
        })

    data["preflight_gate"] = record_preflight_gate()
    data["overflow_classify"] = record_overflow_classify()
    data["overflow_ladder"] = record_overflow_ladder()
    data["truncation_ladder"] = record_truncation_ladder()
    data["primitives"] = record_primitives()

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=True), encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size:,} bytes)")
    for section in data["meta"]["sections"]:
        body = data[section]
        count = len(body) if isinstance(body, list) else sum(len(v) for v in body.values())
        print(f"  {section}: {count} cases")


if __name__ == "__main__":
    main()
