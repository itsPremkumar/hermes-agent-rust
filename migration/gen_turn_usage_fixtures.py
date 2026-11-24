"""Record deterministic per-response usage decisions from the pinned Python source.

F4 port of the CPU-bound, no-I/O slice of ``agent/turn_usage.py``. The REAL Python helpers are
imported directly and *executed* on injected facts (source citations):

* ``_agent_session_source`` (``turn_usage.py:25-29``) through
  ``agent/session_source.py:39-47`` env decision — session env reads patched with literals.
* ``_cache_clock_column`` (``:32-37``) — ``event_to_json`` patched with a literal string.
* ``_queue_usage`` (``:40-53``) — real ``TokenCounts``/``BillingRoute``/``UsageDelta`` built from
  injected counts, enqueued into a fake store (no DB/clock/env/secret).
* ``note_response_reasoning_tokens`` (``:65-73``) through real ``normalize_usage``.
* ``_fold_moa_usage`` (``:83-105``) — fake MoA client with injected reference usage/cost and trace.
* ``record_response_usage`` (``:108-343``) — driven end-to-end with a fake agent / compressor /
  client / store / cost result. Compressor, anchor, pricing, cache-clock, DB, logging and UI
  side effects are replaced by deterministic fakes that only record their inputs; the pure
  decisions and the ``ResponseUsageOutcome`` are real. ``_loop_mod`` is a lazy-import shim with
  no decision, so it is deliberately not represented (the rearm predicate it reaches is real:
  ``conversation_loop.py:226-234``).

Every input is a literal injected fact. No real user home, config, network, clock, filesystem,
agent, LLM or secret is read. The Rust replay is ``rust/hermes_core/tests/turn_usage_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_turn_usage_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from contextlib import ExitStack
from dataclasses import asdict
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import prompt_cache_clock as real_pcc  # noqa: E402
from agent import session_source as real_ss  # noqa: E402
from agent import turn_usage as tu  # noqa: E402
from agent.conversation_loop import _should_rearm_compression_budget  # noqa: E402
from agent.session_source import ONESHOT_SOURCE, session_source_for  # noqa: E402
from agent.turn_usage import (  # noqa: E402
    _agent_session_source,
    _cache_clock_column,
    _fold_moa_usage,
    _queue_usage,
    note_response_reasoning_tokens,
    record_response_usage,
)
from agent.usage_pricing import CanonicalUsage, CostResult, normalize_usage  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "turn_usage.json"
_SENTINEL_EVENT = object()


# ---- deterministic fakes ---------------------------------------------------


class _Usage(dict):
    """Raw API usage dict that also exposes ``initial_*`` attributes, like the Responses SDK."""

    def __init__(self, raw, *, initial_prompt=None, initial_cached=0):
        super().__init__(raw or {})
        self.initial_prompt_tokens = initial_prompt
        self.initial_cached_tokens = initial_cached


class _FakeCompressor:
    def __init__(self, source):
        self.awaiting_real_usage_after_compression = source.get("awaiting_real_usage", False)
        self._verify_compaction_cleared_threshold = source["completed_compaction_pending"]
        self.threshold_tokens = source["threshold_tokens"]
        self._context_probed = False
        self._context_probe_persistable = False
        self.seen_usage = None
        self.note_less_calls = 0

    def update_from_response(self, usage_dict):
        self.seen_usage = dict(usage_dict)

    def note_usage_less_response(self):
        self.note_less_calls += 1


class _Store:
    """``store.usage.queue_usage(session_id, delta)`` sink that only records the delta."""

    def __init__(self):
        self.usage = self
        self.delta = None

    def queue_usage(self, session_id, delta):
        self.delta = delta


class _RefMixin:
    def consume_reference_usage(self):
        return self._ref_usage, self._ref_cost


class _TraceMixin:
    def consume_and_save_trace(self, session_id, aggregator_output_fallback=None):
        self.trace_fallback = aggregator_output_fallback
        self.trace_session = session_id


class _FakeClient:
    def __init__(self, moa, ref_usage):
        self._ref_usage = ref_usage
        self._ref_cost = moa["ref_cost"]
        self.trace_fallback = "unset"
        self.trace_session = None
        slot = {
            "model": moa["slot_model"],
            "provider": moa["slot_provider"],
            "base_url": moa["slot_base_url"],
        }
        self.last_aggregator_slot = slot if any(value is not None for value in slot.values()) else None


class _FakeAgent:
    def __init__(self, source, compressor, client, store):
        self.model = source["agent_model"]
        self.provider = source["agent_provider"]
        self.base_url = source["agent_base_url"]
        self.api_mode = source["api_mode"]
        self.api_key = source["api_key"]
        for key in (
            "session_id", "platform", "quiet_mode", "verbose_logging", "log_prefix", "task",
            "session_cost_status", "session_cost_source",
        ):
            setattr(self, key, source.get(key))
        self.session_api_calls = 1
        for key in (
            "session_prompt_tokens", "session_completion_tokens", "session_total_tokens",
            "session_input_tokens", "session_output_tokens", "session_cache_read_tokens",
            "session_cache_write_tokens", "session_reasoning_tokens", "session_estimated_cost_usd",
        ):
            setattr(self, key, 0)
        self.context_compressor = compressor
        self.client = client
        self._session_db = object() if source["can_persist"] else None
        self._session_db_created = True
        self._turn_route_task = source["task"]
        self._api_latency_history = None
        self._api_output_history = None
        self._last_response_reasoning_tokens = None
        self._last_turn_usage = None
        self._last_prompt_size_tokens = None
        self.vprints = []
        self.calibrate_prompt = None
        self.anchor = None
        self.anchor_sets = []

    def _ensure_db_session(self):
        return None

    def _safe_print(self, text):
        return None

    def _vprint(self, text):
        self.vprints.append(text)


def _make_client(moa, ref_usage):
    if not moa["has_client"]:
        return None, {"trace_flush_attempted": False, "trace_fallback": None}
    bases = [_FakeClient]
    if moa["can_consume_reference"]:
        bases.append(_RefMixin)
    if moa["can_save_trace"]:
        bases.append(_TraceMixin)
    client = type("_MoaClient", tuple(bases), {})(moa, ref_usage)
    return client, {
        "trace_flush_attempted": moa["can_save_trace"],
        "trace_fallback": client.trace_fallback if moa["can_save_trace"] else None,
    }


def _canonical(source):
    return normalize_usage(
        _Usage(source["raw_usage"], initial_prompt=source["initial_prompt_tokens"],
               initial_cached=source["initial_cached_tokens"]),
        provider=source["provider"],
        api_mode=source["api_mode"],
    )


def _canon_dict(usage):
    return {
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_read_tokens": usage.cache_read_tokens,
        "cache_write_tokens": usage.cache_write_tokens,
        "reasoning_tokens": usage.reasoning_tokens,
    }


def _cost_result(source):
    amount = source["cost"]["amount_usd"]
    return CostResult(
        amount_usd=None if amount is None else Decimal(str(amount)),
        status=source["cost"]["status"],
        source=source["cost"]["source"],
        label="recorded",
    )


def _env(source):
    values = {
        "HERMES_SESSION_SOURCE": source["env_source"],
        "HERMES_SINGLE_QUERY_SESSION": "1" if source["single_query"] else "0",
        "HERMES_SESSION_SOURCE_EXPLICIT": "1" if source["source_explicit"] else "0",
    }
    return lambda key, default="": values.get(key, default)


# ---- real-helper executions ------------------------------------------------


def _session_source(source):
    with patch.object(real_ss, "get_session_env", side_effect=_env(source)):
        return _agent_session_source(SimpleNamespace(platform=source["platform"]))


def _clock_column(source):
    with patch.object(real_pcc, "event_to_json", return_value=source["cache_event_json"]):
        return _cache_clock_column(_SENTINEL_EVENT if source["cache_event_json"] is not None else None)


def _reasoning(source):
    agent = SimpleNamespace(
        _last_response_reasoning_tokens=None,
        provider=source["provider"],
        api_mode=source["api_mode"],
    )
    response = SimpleNamespace(usage=source["reasoning_usage"] or None)
    note_response_reasoning_tokens(agent, response)
    return agent._last_response_reasoning_tokens


def _moa(source):
    canonical = _canonical(source)
    client, info = _make_client(source["moa"], None if source["moa"]["ref_usage"] is None
                                else CanonicalUsage(**source["moa"]["ref_usage"]))
    fake_agent = SimpleNamespace(
        client=client,
        _current_streamed_assistant_text=source["moa"]["streamed_text"],
        session_id=source["session_id"],
    )
    _returned_client, folded, ref_cost = _fold_moa_usage(fake_agent, canonical)
    return {
        "client_present": client is not None,
        "folded": _canon_dict(folded),
        "ref_cost": ref_cost,
        "trace_flush_attempted": info["trace_flush_attempted"],
        "trace_fallback": client.trace_fallback if info["trace_flush_attempted"] else None,
    }


def _record(source):
    """Run the real orchestrator with recorded side effects; return the pure verdict view."""
    compressor = _FakeCompressor(source)
    ref_usage = None if source["moa"]["ref_usage"] is None else CanonicalUsage(**source["moa"]["ref_usage"])
    client, _moa_info = _make_client(source["moa"], ref_usage)
    store = _Store()
    result = _cost_result(source)
    agent = _FakeAgent(source, compressor, client, store)
    response = SimpleNamespace(
        usage=(_Usage(source["raw_usage"], initial_prompt=source["initial_prompt_tokens"],
                      initial_cached=source["initial_cached_tokens"])
               if source["has_usage"] else None),
        id=source["response_id"],
        provider=source["upstream"],
        service_tier=None,
    )
    logs = []
    calls = {}

    def fake_cost(model, usage, *, provider=None, base_url=None, api_key=None):
        calls["cost"] = {"model": model, "provider": provider, "base_url": base_url}
        return result

    def fake_calibrate(_agent, _messages, prompt):
        agent.calibrate_prompt = prompt

    def fake_capture(prompt, output, messages):
        agent.anchor = (prompt, output)
        return None

    def fake_set(_agent, anchor, *, turn_base=False):
        agent.anchor_sets.append((anchor, turn_base))

    with ExitStack() as stack:
        stack.enter_context(patch.object(real_ss, "get_session_env", side_effect=_env(source)))
        stack.enter_context(patch.object(real_pcc, "event_to_json", return_value=source["cache_event_json"]))
        stack.enter_context(patch.object(real_pcc, "record_cache_response",
                                         return_value=(_SENTINEL_EVENT if source["cache_event_json"] is not None else None)))
        stack.enter_context(patch("agent.agent_init_session.agent_interface", return_value=store))
        stack.enter_context(patch.object(tu, "estimate_usage_cost", side_effect=fake_cost))
        stack.enter_context(patch.object(tu, "calibrate_from_usage", side_effect=fake_calibrate))
        stack.enter_context(patch.object(tu, "capture_usage_anchor", side_effect=fake_capture))
        stack.enter_context(patch.object(tu, "set_usage_anchor", side_effect=fake_set))
        stack.enter_context(patch.object(tu.logger, "info", side_effect=lambda *a, **k: logs.append((a, k))))
        stack.enter_context(patch("agent.model_metadata.save_provider_context_length", return_value=None))
        stack.enter_context(patch("agent.nous_wire.maybe_switch_wire_after_first_response", return_value=None))
        outcome = record_response_usage(
            agent, response, messages=[], api_call_count=1, api_duration=1.5,
            compression_attempts=source["compression_attempts"],
            max_compression_attempts=source["max_compression_attempts"],
        )

    # `float(amount_usd)` + the already-priced MoA cost = the `estimated_cost_usd` delta
    # (`turn_usage.py:278-289`); MoA ref cost is the value the real client returned.
    moa_ref = None if not source["moa"]["has_client"] or not source["moa"]["can_consume_reference"] \
        else source["moa"]["ref_cost"]
    amount = source["cost"]["amount_usd"]
    if amount is None and moa_ref is None:
        delta = None
    elif moa_ref is None:
        delta = float(amount)
    else:
        delta = (float(amount) if amount is not None else 0.0) + float(moa_ref)

    if not source["has_usage"]:
        return {
            "outcome": "no_usage",
            "compression_attempts": outcome.compression_attempts,
            "rearmed": outcome.rearmed,
            "usage_dict": None,
            "rearm_allowed": outcome.rearmed,
            "prompt_size_tokens": 0,
            "cache_pct": "",
            "ident": "",
            "cache_vprint": "",
            "aggregator_model": source["agent_model"],
            "aggregator_provider": source["agent_provider"],
            "aggregator_base_url": source["agent_base_url"],
            "cost_delta": None,
            "queue": None,
        }

    accounted_logs = [args for args, _ in logs if any("latency=" in str(part) for part in args)]
    log_args = accounted_logs[-1] if accounted_logs else ()
    cache_pct = str(log_args[-2]) if len(log_args) >= 9 else ""
    ident = str(log_args[-1]) if len(log_args) >= 9 else ""

    return {
        "outcome": "accounted",
        "compression_attempts": outcome.compression_attempts,
        "rearmed": outcome.rearmed,
        "usage_dict": compressor.seen_usage,
        "rearm_allowed": outcome.rearmed,
        "prompt_size_tokens": agent._last_prompt_size_tokens,
        "cache_pct": cache_pct,
        "ident": ident,
        "cache_vprint": "".join(agent.vprints),
        "aggregator_model": calls["cost"]["model"],
        "aggregator_provider": calls["cost"]["provider"],
        "aggregator_base_url": calls["cost"]["base_url"],
        "cost_delta": delta,
        "queue": asdict(store.delta) if store.delta is not None else None,
    }


def _expected(source):
    return {
        "session_source": _session_source(source),
        "cache_clock": _clock_column(source),
        "reasoning_tokens": _reasoning(source),
        "moa": _moa(source),
        "record": _record(source),
    }


# ---- deterministic cases ---------------------------------------------------


def _raw(prompt=1000, completion=100, cached=0, written=0, reasoning=0):
    return {
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_tokens_details": {"cached_tokens": cached, "cache_write_tokens": written},
        "completion_tokens_details": {"reasoning_tokens": reasoning},
    }


def case(name, **overrides):
    source = {
        "name": name,
        "input": {
            "platform": "cli",
            "env_source": "",
            "single_query": False,
            "source_explicit": False,
            "has_usage": True,
            "raw_usage": _raw(),
            "reasoning_usage": _raw(),
            "provider": "openai",
            "api_mode": "chat_completions",
            "initial_prompt_tokens": None,
            "initial_cached_tokens": 0,
            "compression_attempts": 0,
            "max_compression_attempts": 5,
            "threshold_tokens": 2000,
            "completed_compaction_pending": False,
            "quiet_mode": False,
            "log_prefix": "cli> ",
            "response_id": "resp_42",
            "upstream": None,
            "moa": {
                "has_client": False, "can_consume_reference": False, "ref_usage": None,
                "ref_cost": None, "can_save_trace": False, "streamed_text": "",
                "slot_model": None, "slot_provider": None, "slot_base_url": None,
            },
            "cost": {"amount_usd": 0.0012, "status": "estimated", "source": "official_docs_snapshot"},
            "cache_event_json": None,
            "agent_model": "gpt-4o-mini",
            "agent_provider": "openai",
            "agent_base_url": "https://api.openai.com/v1",
            "api_key": "sk-injected-fact",
            "session_id": "sess-1",
            "canonical": {},
            "task": "",
            "can_persist": True,
            "awaiting_real_usage": False,
        },
    }
    source["input"].update(overrides)
    return source


CASES = [
    # 1-2. No-usage early return: budget untouched, no queue, no pricing.
    case("no_usage_cli", has_usage=False, raw_usage=None, reasoning_usage=None, compression_attempts=2),
    case("no_usage_pending_compaction", has_usage=False, raw_usage=None, reasoning_usage=None,
         awaiting_real_usage=True, compression_attempts=4),
    # 4-6. Plain usage + cache read / write / both, with id + upstream identity.
    case("plain_chat_usage", response_id=None),
    case("cache_read_hit", raw_usage=_raw(cached=250), response_id="r-cache"),
    case("cache_write_and_upstream", raw_usage=_raw(written=64), upstream="openrouter"),
    case("cache_read_write_ident", raw_usage=_raw(cached=100, written=30), upstream="provider-x"),
    # 7-9. Gemini first-hop context buckets (int gate, non-int gate, zero gate). Python's
    # bool-as-int gate is excluded from the JSON fixture (it serializes as `true` in Python and
    # as `1` in Rust); the int path is replayed faithfully.
    case("gemini_initial_prompt", initial_prompt_tokens=4000, initial_cached_tokens=3200,
         raw_usage=_raw(prompt=9000, completion=200, cached=500)),
    case("gemini_initial_non_int_cached", initial_prompt_tokens=4000, initial_cached_tokens="n/a",
         raw_usage=_raw(prompt=9000, completion=200, cached=500)),
    case("gemini_initial_zero_cached", initial_prompt_tokens=4000, initial_cached_tokens=0,
         raw_usage=_raw(prompt=9000, completion=200, cached=500)),
    # 10-13. Compression rearm predicate: only completed compaction + positive prompt < threshold.
    case("rearm_completed_low_prompt", compression_attempts=3, threshold_tokens=2000,
         completed_compaction_pending=True, raw_usage=_raw(prompt=800)),
    case("rearm_no_attempts", compression_attempts=0, threshold_tokens=2000,
         completed_compaction_pending=True, raw_usage=_raw(prompt=800)),
    case("rearm_above_threshold", compression_attempts=3, threshold_tokens=900,
         completed_compaction_pending=True, raw_usage=_raw(prompt=1200)),
    case("rearm_not_completed", compression_attempts=3, threshold_tokens=2000,
         completed_compaction_pending=False, raw_usage=_raw(prompt=800)),
    # 14-17. MoA fold: reference usage/cost, aggregator slot override, trace fallback, no client.
    case("moa_reference_fold", moa={
        "has_client": True, "can_consume_reference": True,
        "ref_usage": {"input_tokens": 300, "output_tokens": 50, "cache_read_tokens": 20,
                      "cache_write_tokens": 5, "reasoning_tokens": 3},
        "ref_cost": 0.004, "can_save_trace": False, "streamed_text": "",
        "slot_model": None, "slot_provider": None, "slot_base_url": None,
    }),
    case("moa_slot_override", moa={
        "has_client": True, "can_consume_reference": False, "ref_usage": None, "ref_cost": None,
        "can_save_trace": False, "streamed_text": "",
        "slot_model": "moa-aggregator", "slot_provider": "nous", "slot_base_url": "https://nous",
    }),
    case("moa_streamed_trace", moa={
        "has_client": True, "can_consume_reference": False, "ref_usage": None, "ref_cost": None,
        "can_save_trace": True, "streamed_text": "partial answer",
        "slot_model": None, "slot_provider": None, "slot_base_url": None,
    }, quiet_mode=True),
    case("moa_empty_trace", moa={
        "has_client": True, "can_consume_reference": False, "ref_usage": None, "ref_cost": None,
        "can_save_trace": True, "streamed_text": "",
        "slot_model": None, "slot_provider": None, "slot_base_url": None,
    }),
    # 18-20. Cost decisions: included route billing mode, aggregator+advisor delta, no cost.
    case("included_route_billing", cost={"amount_usd": 0.0, "status": "included", "source": "none"}),
    case("aggregator_plus_advisor_cost", cost={"amount_usd": 0.12, "status": "estimated", "source": "catalog"},
         moa={"has_client": True, "can_consume_reference": True, "ref_usage": None,
              "ref_cost": 0.03, "can_save_trace": False, "streamed_text": "",
              "slot_model": None, "slot_provider": None, "slot_base_url": None}),
    case("cost_unavailable", cost={"amount_usd": None, "status": "unknown", "source": "none"}),
    # 21-22. Display gates: quiet mode suppresses the vprint, but log copy stays.
    case("quiet_mode_vprint", raw_usage=_raw(cached=500, written=120), quiet_mode=True),
    case("cache_event_clock", cache_event_json='{"generation":7,"route":["direct"]}'),
    # 23-24. Session source decision: one-shot from UI env, explicit override wins.
    case("one_shot_from_ui_env", platform="cli", env_source="tui", single_query=True,
         source_explicit=False, can_persist=True),
    case("explicit_ui_env_wins", platform="cli", env_source="desktop", single_query=True,
         source_explicit=True, can_persist=True),
    # 25. `note_response_reasoning_tokens` reports the response's own thinking count.
    case("reasoning_tokens_reported", raw_usage=_raw(reasoning=27), reasoning_usage=_raw(reasoning=27)),
]


def main() -> None:
    cases = []
    for source in CASES:
        expected = _expected(source["input"])  # executes the real pinned helpers
        fact_input = copy.deepcopy(source["input"])
        # The real `normalize_usage` output is an injected canonical bucked for Rust; the
        # Python helpers above recompute it from `raw_usage`, never from this field.
        fact_input["canonical"] = _canon_dict(_canonical(source["input"]))
        cases.append({
            "name": source["name"],
            "input": fact_input,
            "expected": expected,
        })
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)  oneshot={ONESHOT_SOURCE!r} "
          f"session_source={session_source_for('cli')!r}  "
          f"rearm_sample={_should_rearm_compression_budget(2, completed_compaction_pending=True, prompt_tokens=100, threshold_tokens=200)}")


if __name__ == "__main__":
    main()
