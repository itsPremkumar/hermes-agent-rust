"""Record deterministic F4 auxiliary-accounting decisions from pinned Python.

Source of truth: ``agent/aux_accounting.py``. Every case *executes* the three
real functions below on injected facts; nothing in this generator touches the
environment, the clock, the filesystem (beyond writing the fixture), the
network, credentials or an LLM:

  * ``set_accounting_context`` (:27-36) — publish-or-clear the ambient session
    handles; the writer handle is the real ``writer_interface`` decision.
  * ``reset_accounting_context`` (:39-44) — restore a valid token, else clear.
  * ``record_aux_usage`` (:47-110) — the best-effort usage-recording decision
    core: task exclusion, ambient context, raw usage, non-zero token buckets,
    model fallback, cost-estimation failure and the store-vs-session-db path.

The impure leaves are replaced with in-memory fakes only: the lazy imports
(``agent.usage_pricing``, ``agent.runtime_session_store``,
``persistence.conversation.usage``) are stub modules whose normalisation/cost
results are injected facts, and ``call_off_event_loop`` is captured instead of
offloaded to a thread. No real store, pricing table or provider is touched.
The noop *reason* is the source guard label, derived from the same facts that
drive the real function; the record/noop action and every recorded value come
from observing the real function's sink call.

SECURITY: no real credential or session id is written; all values are obvious
placeholders. Rust replay: ``rust/hermes_core/tests/aux_accounting_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_aux_accounting_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.aux_accounting as aux  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_accounting.json"

TOKEN_KEYS = (
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "reasoning_tokens",
)

# --- stubbed lazy imports -----------------------------------------------------
# ``record_aux_usage`` imports these inside its ``try``. Stub modules keep the
# generator offline and make the normalisation / cost results injected facts.
_STUB: dict = {"tokens": {}, "cost": None, "cost_raise": False}
_SINK_CALLS: list = []


def _normalize_usage(response_usage, *, provider=None):  # noqa: ANN001, ARG001
    return SimpleNamespace(**_STUB["tokens"])


def _with_served_service_tier(usage, response):  # noqa: ANN001, ARG001
    return usage


def _estimate_usage_cost(model, usage, *, provider=None, base_url=None):  # noqa: ANN001, ARG001
    if _STUB["cost_raise"]:
        raise RuntimeError("injected cost-estimation failure")
    amount = None if _STUB["cost"] is None else Decimal(str(_STUB["cost"]))
    return SimpleNamespace(amount_usd=amount)


def _call_off_event_loop(func, *args, **kwargs):  # noqa: ANN001
    _SINK_CALLS.append((func, args, kwargs))


class _TokenCounts:  # noqa: D401 - stand-in for persistence TokenCounts
    """Capture the five token kwargs without validating/offloading anything."""

    def __init__(self, **kwargs):  # noqa: ANN003
        self.__dict__.update(kwargs)


_pricing = types.ModuleType("agent.usage_pricing")
_pricing.normalize_usage = _normalize_usage
_pricing.with_served_service_tier = _with_served_service_tier
_pricing.estimate_usage_cost = _estimate_usage_cost
_runtime = types.ModuleType("agent.runtime_session_store")
_runtime.call_off_event_loop = _call_off_event_loop
_persistence = types.ModuleType("persistence")
_persistence.__path__ = []
_conversation = types.ModuleType("persistence.conversation")
_conversation.__path__ = []
_conv_usage = types.ModuleType("persistence.conversation.usage")
_conv_usage.TokenCounts = _TokenCounts
for _name, _mod in (
    ("agent.usage_pricing", _pricing),
    ("agent.runtime_session_store", _runtime),
    ("persistence", _persistence),
    ("persistence.conversation", _conversation),
    ("persistence.conversation.usage", _conv_usage),
):
    sys.modules[_name] = _mod


# Sink markers: the real ``call_off_event_loop`` receives one of these bound
# functions; identity tells us which recording path the real function chose.
def _store_recorder(*args, **kwargs):  # noqa: ANN002, ANN003, ARG001
    pass


def _db_recorder(*args, **kwargs):  # noqa: ANN002, ANN003, ARG001
    pass


_USAGE_PRESENT = object()  # any non-None ``response.usage``


def _tokens(**kw) -> dict:
    base = {key: 0 for key in TOKEN_KEYS}
    base.update(kw)
    return base


def _noop_reason(
    *,
    task: str,
    context_present: bool,
    raw_usage_present: bool,
    tokens: dict,
) -> str:
    """Source guard label, in the exact priority order of ``record_aux_usage``."""
    if not task:
        return "no_task"
    if task in aux._EXCLUDED_TASKS:
        return "excluded_task"
    if not context_present:
        return "no_context"
    if not raw_usage_present:
        return "no_usage"
    if not any(tokens[key] for key in TOKEN_KEYS):
        return "no_tokens"
    return ""


def _case(
    name: str,
    *,
    session_db_present: bool = True,
    session_id: str = "session-1",
    persistence_writer: bool = True,
    reset_token_valid: bool = True,
    task: str = "vision",
    context_present: bool = True,
    raw_usage_present: bool = True,
    tokens: dict | None = None,
    raw_model: str | None = "gpt-4o-mini",
    estimated_cost_usd: float | None = 0.0012,
    cost_raises: bool = False,
    store_present: bool = True,
    provider: str = "openai",
    base_url: str = "",
) -> dict:
    tokens = tokens if tokens is not None else _tokens(input_tokens=120, output_tokens=34)

    # ---- 1. set_accounting_context (real function + real writer_interface) ---
    aux._accounting.set(None)
    session_db = object() if session_db_present else None
    persistence = None
    if session_db_present:
        persistence = SimpleNamespace(read_only=not persistence_writer)
    token = aux.set_accounting_context(session_db, session_id, persistence=persistence)
    set_ctx = aux._accounting.get()
    if set_ctx is None:
        set_expected = {"state": "cleared"}
    else:
        _db, store, set_sid = set_ctx
        set_expected = {
            "state": "set",
            "store_present": store is not None,
            "session_id": set_sid,
        }
    aux.reset_accounting_context(token)  # restore the None baseline

    # ---- 2. reset_accounting_context (real function) -------------------------
    previous = ("previous", None, "prev-session")
    aux._accounting.set(previous)
    ctx_token = aux._accounting.set(("new", None, "new-session"))
    if reset_token_valid:
        aux.reset_accounting_context(ctx_token)
    else:
        # A foreign token makes the real ContextVar.reset raise, which the real
        # helper swallows by setting the context to None.
        aux.reset_accounting_context(object())
    final = aux._accounting.get()
    reset_expected = "reset" if final == previous else "clear"
    aux._accounting.set(None)

    # ---- 3. record_aux_usage (real function over stubbed leaves) ------------
    _STUB.clear()
    _STUB.update(tokens=tokens, cost=estimated_cost_usd, cost_raise=cost_raises)
    _SINK_CALLS.clear()

    ctx_session_id = "ctx-session"
    if context_present:
        db_handle = SimpleNamespace(record_auxiliary_usage=_db_recorder)
        store_handle = (
            SimpleNamespace(usage=SimpleNamespace(record_auxiliary_usage=_store_recorder))
            if store_present
            else None
        )
        aux._accounting.set((db_handle, store_handle, ctx_session_id))
    else:
        aux._accounting.set(None)

    response = SimpleNamespace(
        usage=_USAGE_PRESENT if raw_usage_present else None,
        model=raw_model,
    )
    aux.record_aux_usage(response, task, provider=provider, base_url=base_url)
    aux._accounting.set(None)

    reason = _noop_reason(
        task=task,
        context_present=context_present,
        raw_usage_present=raw_usage_present,
        tokens=tokens,
    )
    if _SINK_CALLS:
        sink, args, kwargs = _SINK_CALLS[0]
        tok = kwargs.get("tokens")
        recorded_tokens = (
            {key: getattr(tok, key) for key in TOKEN_KEYS}
            if tok is not None
            else {key: kwargs.get(key, 0) for key in TOKEN_KEYS}
        )
        record_expected = {
            "action": "recorded",
            "path": "store" if sink is _store_recorder else "session_db",
            "session_id": args[0],
            "task": args[1],
            "model": kwargs.get("model"),
            "provider": kwargs.get("billing_provider"),
            "base_url": kwargs.get("billing_base_url"),
            "tokens": recorded_tokens,
            "estimated_cost_usd": kwargs.get("estimated_cost_usd"),
        }
    else:
        record_expected = {"action": "noop", "reason": reason}

    facts = {
        "session_db_present": session_db_present,
        "session_id": session_id,
        "persistence_writer": persistence_writer,
        "reset_token_valid": reset_token_valid,
        "task": task,
        # The ambient context's session id is independent of the set call's id.
        "ctx_session_id": ctx_session_id,
        "context_present": context_present,
        "raw_usage_present": raw_usage_present,
        "tokens": tokens,
        # Python computes str(getattr(response, "model", "") or "") here; the
        # Rust helper only applies the trailing `or "unknown"`.
        "raw_model": str(raw_model or ""),
        "estimated_cost_usd": estimated_cost_usd if not cost_raises else None,
        "store_present": store_present,
        "provider": provider,
        "base_url": base_url,
    }
    expected = {
        "set": set_expected,
        "reset": reset_expected,
        "record": record_expected,
    }
    return {"name": name, "facts": facts, "expected": {"verdict": expected}}


def main() -> None:
    cases = [
        # --- set_accounting_context ------------------------------------------
        _case("set_basic"),
        _case("set_reader_persistence", session_id="session-reader", persistence_writer=False),
        _case("set_no_session_db", session_db_present=False, session_id="session-none"),
        _case("set_empty_session_id", session_id=""),
        _case("set_no_persistence", session_id="session-nopersist", persistence_writer=False),
        # --- reset_accounting_context ----------------------------------------
        _case("reset_valid", session_id="session-reset-ok", reset_token_valid=True),
        _case("reset_invalid_token", session_id="session-reset-bad", reset_token_valid=False),
        # --- record_aux_usage no-ops -----------------------------------------
        _case("record_no_task", session_id="session-no-task", task=""),
        _case("record_excluded_moa_reference", session_id="session-excl-ref", task="moa_reference"),
        _case("record_excluded_moa_aggregator", session_id="session-excl-agg", task="moa_aggregator"),
        _case("record_no_context", session_id="session-no-ctx", context_present=False),
        _case("record_no_usage", session_id="session-no-usage", raw_usage_present=False),
        _case("record_zero_tokens", session_id="session-zero", tokens=_tokens()),
        # --- record_aux_usage recorded ---------------------------------------
        _case("record_store_path", session_id="session-store", store_present=True),
        _case("record_session_db_path", session_id="session-db", store_present=False),
        _case("record_model_empty", session_id="session-model-empty", raw_model=""),
        _case("record_model_none", session_id="session-model-none", raw_model=None),
        _case("record_model_whitespace", session_id="session-model-ws", raw_model="   "),
        _case("record_cost_none", session_id="session-cost-none", estimated_cost_usd=None),
        _case("record_cost_raises", session_id="session-cost-raise", cost_raises=True),
        _case(
            "record_provider_and_base_url",
            session_id="session-route",
            provider="anthropic",
            base_url="https://example.invalid/v1",
        ),
        _case("record_cache_only_tokens", session_id="session-cache", tokens=_tokens(cache_read_tokens=99)),
        _case("record_reasoning_only", session_id="session-reason", tokens=_tokens(reasoning_tokens=7)),
        _case("record_unicode_model", session_id="session-unicode", raw_model="gpt-東京"),
        _case("record_task_compression", session_id="session-compress", task="compression"),
    ]

    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
