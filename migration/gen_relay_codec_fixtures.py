"""Record relay managed-stream/accumulator fixtures from the pinned Python source of truth.

Regenerate with:
  <test python> migration/gen_relay_codec_fixtures.py

Writes migration/fixtures/relay_codec.json. Rust `hermes_providers::relay`
replays these in `rust/hermes_providers/tests/relay_codec_parity.rs`.

Source of truth (no network, no relay runtime, no credentials):
  - agent/relay_llm.py (_api_mode, _relay_operation_name, _relay_metadata,
    _jsonable/_canonical_json/_json_equal, _response_model_name,
    ManagedLlmStream's chunk-matching state machine and
    AnthropicStreamAccumulator)
  - agent/chat_completion_helpers_relay.py (RelayChatAccumulator)
  - agent/chat_completion_helpers_tool_calls.py (_ToolCallAccumulator, reached
    through RelayChatAccumulator.observe)
  - session_rules/turns.py (flatten_message_text) and
    agent/reasoning_summaries.py (separate_glued_reasoning_blocks)

ManagedLlmStream is driven through its REAL ``__next__`` chunk-matching loop by
rebuilding the managed branch's state (private event loop + a fake relay async
stream) on an instance created without ``__init__``: no relay runtime, session
or DB is touched. ``_preserve_pending_provider_chunks`` replay is driven the
same way.

Known PARTIAL slices (not replayed by this fixture set):
  - ManagedLlmStream's event-loop lifecycle (leases, logical scopes, aclose
    timeouts), the unmanaged branch, ``_prime_completed_response`` priming, and
    ``_provider_stream``'s provider-callback plumbing stay Python-owned;
  - ``_jsonable``'s SDK-object branches (pydantic model_dump, vars, str
    fallback) run before the JSON boundary and are unreachable from Rust;
  - ``_provider_request``/codec round-trip overlay (request rewriting) is not
    part of the pure accumulator subset;
  - ``_namespace`` chunk-adapter wrapping is a Python presentation detail:
    unmatched chunks are recorded/compared through ``_jsonable``;
  - Python ``repr`` fallbacks for non-scalar delta fragments (``str(dict)``
    single-quote rendering) and ``json.loads`` NaN/Infinity acceptance are not
    reproduced by the Rust port; fixtures stay on wire-representable payloads.
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
from types import SimpleNamespace as NS

_REPO_ROOT = Path(__file__).resolve().parent.parent
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

import agent.relay_llm as relay_llm
from agent.chat_completion_helpers_relay import RelayChatAccumulator
from agent.reasoning_summaries import separate_glued_reasoning_blocks
from session_rules.turns import flatten_message_text

OUT = Path(__file__).resolve().parent / "fixtures" / "relay_codec.json"


# ---------------------------------------------------------------------------
# ManagedLlmStream fake-managed driver (real __next__ state machine, no relay)
# ---------------------------------------------------------------------------

async def _fake_relay_stream(chunks: list):
    for chunk in chunks:
        await asyncio.sleep(0)
        yield chunk


def _managed_stream(raw_chunks: list, relay_chunks: list) -> relay_llm.ManagedLlmStream:
    """Rebuild the managed branch of ManagedLlmStream without __init__/relay_runtime.

    Mirrors the state ``_start_managed`` leaves behind: a private event loop, an
    async relay stream, the recorded ``(encoded, raw)`` provider chunks, and the
    deferred logical completion that keeps ``_finish_logical`` a no-op.
    """
    stream = object.__new__(relay_llm.ManagedLlmStream)
    stream.final_response = None
    stream.output_modified = False
    stream._closed = False
    stream._provider_completed = False
    stream._delivered_unmatched = False
    stream._defer_logical_completion = True
    stream._logical = None
    stream._logical_model_name = stream._logical_provider_name = None
    stream._logical_response_model_name = None
    stream._prefetched_chunks = []
    stream._raw_chunks = [(relay_llm._jsonable(c), c) for c in raw_chunks]
    stream._chunk_adapter = relay_llm._namespace
    stream._accept_chunk = None
    stream._callback_error = None
    stream._close_error = None
    stream._runtime_lease = None
    stream._raw_stream_resource = None
    stream._loop = asyncio.new_event_loop()
    stream._stream = _fake_relay_stream(relay_chunks)
    return stream


def _pull_all(stream: relay_llm.ManagedLlmStream, raw_chunks: list) -> list[dict]:
    """Drive ``__next__`` to exhaustion, recording each delivered step."""
    steps: list[dict] = []
    while True:
        try:
            delivered = next(stream)
        except StopIteration:
            steps.append({
                "kind": "exhausted",
                "delivered": None,
                "output_modified": stream.output_modified,
                "delivered_unmatched": stream._delivered_unmatched,
            })
            return steps
        steps.append({
            "kind": "raw" if any(delivered is raw for raw in raw_chunks) else "transformed",
            "delivered": relay_llm._jsonable(delivered),
            "output_modified": stream.output_modified,
            "delivered_unmatched": stream._delivered_unmatched,
        })


def managed_stream_case(name: str, raw_chunks: list, relay_chunks: list, *, prime: bool = False) -> dict:
    stream = _managed_stream(raw_chunks, relay_chunks)
    if prime:
        stream._prime_completed_response()
    steps = _pull_all(stream, raw_chunks)
    # ``_preserve_pending_provider_chunks`` on a fresh stream replays every recorded raw chunk.
    fallback = _managed_stream(raw_chunks, relay_chunks)
    fallback._preserve_pending_provider_chunks()
    pending: list = []
    while True:
        try:
            pending.append(relay_llm._jsonable(next(fallback)))
        except StopIteration:
            break
    return {
        "name": name,
        "raw_chunks": raw_chunks,
        "relay_chunks": relay_chunks,
        "prime": prime,
        "steps": steps,
        "pending_replay": pending,
    }


# ---------------------------------------------------------------------------
# Section collectors
# ---------------------------------------------------------------------------

def routing_cases() -> list[dict]:
    cases: list[dict] = []
    for provider_name, metadata in [
        ("physical-anthropic", None),
        ("physical-anthropic", {}),
        ("physical-openai", {"api_mode": "chat_completions"}),
        ("physical-openai", {"api_mode": "codex_responses"}),
        ("physical-anthropic", {"api_mode": "anthropic_messages"}),
        ("physical-anthropic", {"api_mode": "responses"}),
        ("physical-anthropic", {"api_mode": 5}),
        ("custom-pool", {"api_mode": "anthropic_messages", "hermes.provider": "already-set"}),
        ("physical-openai", {"api_mode": "chat_completions", "call_role": "auxiliary:title", "api_request_id": "req-7"}),
    ]:
        cases.append({
            "provider_name": provider_name,
            "metadata": metadata,
            "expected": {
                "api_mode": relay_llm._api_mode(metadata),
                "operation": relay_llm._relay_operation_name(provider_name, metadata),
                "codec_class": relay_llm._RELAY_PROTOCOL_BY_API_MODE.get(
                    relay_llm._api_mode(metadata), (None, None))[1],
                "relay_metadata": relay_llm._relay_metadata(provider_name, metadata),
            },
        })
    return cases


def json_equal_cases() -> list[dict]:
    pairs = [
        ({"a": 1, "b": 2}, {"b": 2, "a": 1}, True),
        ({"a": 1}, {"a": 2}, False),
        ("x", "x", True),
        ("x", "y", False),
        ([1, 2], [2, 1], False),
        ([1, {"b": "c"}], [1, {"b": "c"}], True),
        ({"n": None}, {}, False),
        ("1", 1, False),
        (1, 1, True),
        (True, 1, False),
        ({"a": {"b": [1, 2]}}, {"a": {"b": [1, 2]}}, True),
        ({"a": 1}, {"a": 1, "b": 2}, False),
    ]
    return [
        {"left": left, "right": right, "expected": relay_llm._json_equal(left, right)}
        for left, right, expected in pairs
    ]


def response_model_name_cases() -> list[dict]:
    cases: list[dict] = []
    for response, expected in [
        ({"model": "gpt-5.4"}, "gpt-5.4"),
        ({}, None),
        ({"model": "  "}, None),
        ({"model": None}, None),
        ({"model": 5}, None),
        ({"model": "x", "other": 1}, "x"),
    ]:
        cases.append({"response": {"dict": response}, "expected": expected})
    for attrs, expected in [
        ({"model": "attr-model"}, "attr-model"),
        ({"model": "  "}, None),
        ({}, None),
    ]:
        cases.append({"response": {"namespace": attrs}, "expected": expected})
    for case in cases:
        raw = case["response"]
        response = NS(**raw["namespace"]) if "namespace" in raw else raw["dict"]
        case["expected"] = relay_llm._response_model_name(response)
    return cases


def managed_stream_cases() -> list[dict]:
    text_chunk = {"choices": [{"delta": {"role": "assistant", "content": "Hel"}}]}
    text_chunk2 = {"choices": [{"delta": {"content": "lo"}}]}
    text_chunk3 = {"model": "gpt-5.4", "choices": [{"delta": {}, "finish_reason": "stop"}]}
    return [
        managed_stream_case("plain_text_stream", [text_chunk, text_chunk2, text_chunk3],
                            [text_chunk, text_chunk2, text_chunk3]),
        managed_stream_case("identity", [{"a": 1}, {"b": 2}], [{"a": 1}, {"b": 2}]),
        managed_stream_case("key_order_canonical_match",
                            [{"a": 1, "b": 2}], [{"b": 2, "a": 1}]),
        managed_stream_case("prefix_skip", [{"a": 1}, {"b": 2}, {"c": 3}], [{"c": 3}]),
        managed_stream_case("transformed_unmatched", [{"a": 1}], [{"a": 1, "relay": "added"}]),
        managed_stream_case("transformed_then_raw", [{"a": 1}, {"b": 2}],
                            [{"a": 1, "relay": "added"}, {"b": 2}]),
        managed_stream_case("primed_prefetch", [{"a": 1}, {"b": 2}], [{"a": 1}, {"b": 2}], prime=True),
        managed_stream_case("immediate_exhaustion", [], []),
        managed_stream_case("fallback_pending_replay", [{"a": 1}, {"b": 2}], []),
    ]


def chat_accumulator_cases() -> list[dict]:
    def observe(chunks: list) -> dict:
        acc = RelayChatAccumulator()
        for chunk in chunks:
            acc.observe(chunk)
        return acc.finalize()

    tool_1 = {"index": 0, "id": "call_1", "type": "function",
              "function": {"name": "read_file", "arguments": '{"pa'}}
    tool_2 = {"index": 0, "function": {"arguments": 'th": "a.txt"}'}}
    cases: list[dict] = [
        {"name": "plain_text_stream", "chunks": [
            {"choices": [{"delta": {"role": "assistant", "content": "Hel"}, "index": 0}]},
            {"choices": [{"delta": {"content": "lo"}, "index": 0}]},
            {"model": "gpt-5.4", "choices": [{"delta": {}, "finish_reason": "stop"}],
             "usage": {"prompt_tokens": 5, "completion_tokens": 2}},
        ]},
        {"name": "empty_stream_defaults", "chunks": []},
        {"name": "non_dict_chunks_ignored", "chunks": ["junk", [1, 2], 5]},
        {"name": "refusal_stream", "chunks": [
            {"choices": [{"delta": {"role": "assistant", "refusal": "I can't help with that."}}]},
            {"choices": [{"delta": {}, "finish_reason": "content_filter"}]},
        ]},
        {"name": "reasoning_glued_heading", "chunks": [
            {"choices": [{"delta": {"reasoning_content": "thinking"}}]},
            {"choices": [{"delta": {"reasoning_content": "**Bold heading** rest"}}]},
            {"choices": [{"delta": {}, "finish_reason": "stop"}]},
        ]},
        {"name": "reasoning_prose_not_glued", "chunks": [
            {"choices": [{"delta": {"reasoning_content": "prose end"}}]},
            {"choices": [{"delta": {"reasoning_content": "**Heading"}}]},
        ]},
        {"name": "reasoning_after_space_not_glued", "chunks": [
            {"choices": [{"delta": {"reasoning_content": "trailing space "}}]},
            {"choices": [{"delta": {"reasoning_content": "**Heading**"}}]},
        ]},
        {"name": "reasoning_alt_key", "chunks": [
            {"choices": [{"delta": {"reasoning": "alt reasoning"}}]},
        ]},
        {"name": "reasoning_details_carried", "chunks": [
            {"choices": [{"delta": {"reasoning_details": [
                {"type": "reasoning.text", "text": "a"},
                {"type": "reasoning.summary", "summary": "b"},
            ]}}]},
            {"choices": [{"delta": {"reasoning_details": [{"type": "reasoning.text", "text": "c"}]}}]},
        ]},
        {"name": "tool_call_fragments", "chunks": [
            {"choices": [{"delta": {"tool_calls": [tool_1]}}]},
            {"choices": [{"delta": {"tool_calls": [tool_2]}}]},
            {"choices": [{"delta": {}, "finish_reason": "tool_calls"}]},
        ]},
        {"name": "integer_tool_id", "chunks": [
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": 5, "function": {"name": "poolside", "arguments": "{}"}},
            ]}}]},
        ]},
        {"name": "ollama_parallel_redirect", "chunks": [
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_1", "function": {"name": "f", "arguments": '{"a":1}'}},
            ]}}]},
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_2", "function": {"name": "g", "arguments": '{"b":2}'}},
            ]}}]},
        ]},
        {"name": "same_name_split_after_closed_args", "chunks": [
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_1", "function": {"name": "f", "arguments": '{"x":1}'}},
            ]}}]},
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_2", "function": {"name": "f", "arguments": '{"y":2}'}},
            ]}}]},
        ]},
        {"name": "duplicate_name_fragments_same_slot", "chunks": [
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"name": "f", "arguments": '{"a": '}},
            ]}}]},
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"name": "f", "arguments": '1}'}},
            ]}}]},
        ]},
        {"name": "thought_signature_and_extra_content", "chunks": [
            {"choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_1",
                "function": {"name": "f", "arguments": "{}", "thought_signature": "sig123"},
                "extra_content": {"kind": "x"},
            }]}}]},
        ]},
        {"name": "open_arguments_not_closed", "chunks": [
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_1", "function": {"name": "f", "arguments": '{"a": ['}},
            ]}}]},
            {"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_2", "function": {"name": "f", "arguments": '{"b":2}'}},
            ]}}]},
        ]},
        {"name": "content_part_list", "chunks": [
            {"choices": [{"delta": {"content": [
                {"type": "text", "text": "a"},
                {"type": "image_url", "image_url": {"url": "https://x/a.png"}},
                {"type": "text", "text": "b"},
            ]}}]},
        ]},
        {"name": "usage_only_frame_default_stop", "chunks": [
            {"model": "gpt-5.4", "usage": {"prompt_tokens": 3}, "choices": []},
        ]},
        {"name": "usage_last_truthy_wins", "chunks": [
            {"usage": {"prompt_tokens": 1}, "choices": []},
            {"usage": {}, "choices": []},
            {"usage": {"prompt_tokens": 7}, "choices": []},
        ]},
        {"name": "finish_reason_kept_and_n_gt1_ignored", "chunks": [
            {"choices": [{"delta": {}, "finish_reason": "tool_calls"},
                         {"delta": {"content": "second choice"}, "finish_reason": "stop"}]},
            {"choices": [{"delta": {}}]},
        ]},
        {"name": "model_kept_when_absent", "chunks": [
            {"model": "m1", "choices": [{"delta": {"content": "hi"}}]},
            {"choices": [{"delta": {}, "finish_reason": "stop"}]},
        ]},
        {"name": "choice_not_dict_ignored", "chunks": [
            {"choices": [{"delta": "not-a-dict"}]},
        ]},
    ]
    return [{**case, "expected": observe(case["chunks"])} for case in cases]


def anthropic_accumulator_cases() -> list[dict]:
    def run(events: list, base=None) -> dict:
        acc = relay_llm.AnthropicStreamAccumulator()
        for event in events:
            acc.observe(event)
        finalize = acc.finalize()
        return {
            "finalize": finalize,
            "response": relay_llm._jsonable(acc.response(base)),
        }

    message_start = {"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant",
        "model": "claude-opus-4-6", "usage": {"input_tokens": 10, "output_tokens": 1},
    }}
    plain_text_events = [
        message_start,
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hello"}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": " world"}},
        {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None},
         "usage": {"output_tokens": 5}},
    ]
    cases: list[dict] = [
        {"name": "plain_text_stream", "events": plain_text_events, "base": None},
        {"name": "thinking_and_text", "events": [
            message_start,
            {"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "I need"}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig==="}},
            {"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Answer"}},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 9}},
        ], "base": None},
        {"name": "tool_use_input_json_delta", "events": [
            {"type": "content_block_start", "index": 0, "content_block": {
                "type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {}}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": '{"path"'}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": ': "a.txt"'}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": '}'}},
            {"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 4}},
        ], "base": None},
        {"name": "tool_use_unparseable_partial_json", "events": [
            {"type": "content_block_start", "index": 0, "content_block": {
                "type": "tool_use", "id": "toolu_2", "name": "f", "input": {}}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": '{"a": 1'}},
        ], "base": None},
        {"name": "multi_block_out_of_order", "events": [
            {"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "B"}},
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "A"}},
        ], "base": None},
        {"name": "stop_reason_variants", "events": [
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "x"}},
            {"type": "message_delta", "delta": {
                "stop_reason": "max_tokens", "stop_sequence": "STOP",
                "stop_details": {"type": "refusal"}}, "usage": {"output_tokens": 2}},
        ], "base": None},
        {"name": "usage_null_fields_do_not_erase", "events": [
            {"type": "message_start", "message": {"id": "msg_2", "role": "assistant", "usage": {
                "input_tokens": 10, "cache_creation_input_tokens": 5,
                "cache_read_input_tokens": 2, "output_tokens": 1}}},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
             "usage": {"output_tokens": 9, "input_tokens": None, "cache_read_input_tokens": None}},
        ], "base": None},
        {"name": "usage_replaces_without_message_start", "events": [
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 3}},
        ], "base": None},
        {"name": "usage_non_dict_replaces", "events": [
            message_start,
            {"type": "message_delta", "delta": {}, "usage": "weird"},
        ], "base": None},
        {"name": "citations_delta", "events": [
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "See "}},
            {"type": "content_block_delta", "index": 0, "delta": {
                "type": "citations_delta", "citation": {"type": "url", "url": "https://example.com/a"}}},
        ], "base": None},
        {"name": "delta_without_block_start", "events": [
            {"type": "content_block_delta", "index": 3, "delta": {"type": "text_delta", "text": "orphan"}},
        ], "base": None},
        {"name": "unknown_and_non_dict_events_ignored", "events": [
            {"type": "ping"}, "junk", {"type": "message_start", "message": "not-a-dict"},
        ], "base": None},
        {"name": "empty", "events": [], "base": None},
        {"name": "response_base_merge", "events": plain_text_events,
         "base": {"model": "fallback-model", "content": [{"type": "text", "text": "old"}], "extra": "keep"}},
        {"name": "response_base_content_kept_when_no_blocks", "events": [],
         "base": {"content": [{"type": "text", "text": "keep"}]}},
        {"name": "response_no_base", "events": plain_text_events, "base": None},
    ]
    return [{**case, "expected": run(case["events"], case["base"])} for case in cases]


def text_helper_cases() -> list[dict]:
    cases: list[dict] = [
        {"kind": "flatten", "name": "null", "content": None, "sep": "\n", "expected": flatten_message_text(None)},
        {"kind": "flatten", "name": "string_passthrough", "content": "hello", "sep": "\n",
         "expected": flatten_message_text("hello")},
        {"kind": "flatten", "name": "list_of_parts", "content": [
            {"type": "text", "text": "a"}, {"type": "image_url", "image_url": {"url": "u"}},
            {"type": "text", "text": "b"}], "sep": "\n",
         "expected": flatten_message_text([{"type": "text", "text": "a"},
                                           {"type": "image_url", "image_url": {"url": "u"}},
                                           {"type": "text", "text": "b"}])},
        {"kind": "flatten", "name": "list_empty_sep", "content": [
            {"type": "text", "text": "a"}, {"type": "text", "text": "b"}], "sep": "",
         "expected": flatten_message_text([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}], sep="")},
        {"kind": "flatten", "name": "part_content_key", "content": [{"content": "via-content"}], "sep": "\n",
         "expected": flatten_message_text([{"content": "via-content"}])},
        {"kind": "flatten", "name": "number_fallback", "content": 5, "sep": "\n",
         "expected": flatten_message_text(5)},
        {"kind": "flatten", "name": "float_fallback", "content": 1.5, "sep": "\n",
         "expected": flatten_message_text(1.5)},
        {"kind": "flatten", "name": "bool_fallback", "content": True, "sep": "\n",
         "expected": flatten_message_text(True)},
        {"kind": "glue", "name": "glued_heading", "previous": "thinking", "delta": "**Bold heading**",
         "expected": separate_glued_reasoning_blocks("thinking", "**Bold heading**")},
        {"kind": "glue", "name": "no_closing_stars", "previous": "thinking", "delta": "**Heading",
         "expected": separate_glued_reasoning_blocks("thinking", "**Heading")},
        {"kind": "glue", "name": "previous_ends_space", "previous": "trailing ", "delta": "**Heading**",
         "expected": separate_glued_reasoning_blocks("trailing ", "**Heading**")},
        {"kind": "glue", "name": "empty_previous", "previous": "", "delta": "**Heading**",
         "expected": separate_glued_reasoning_blocks("", "**Heading**")},
        {"kind": "glue", "name": "delta_list_flattened", "previous": "mid",
         "delta": [{"type": "text", "text": "**Head"}, {"type": "text", "text": "ing**"}],
         "expected": separate_glued_reasoning_blocks(
             "mid", [{"type": "text", "text": "**Head"}, {"type": "text", "text": "ing**"}])},
    ]
    return cases


def collect() -> dict:
    return {
        "scope_notes": (
            "relay managed-stream pure subset: routing helpers, JSON equality, "
            "ManagedLlmStream chunk-matching ledger (driven through the real "
            "__next__ state machine with a fake relay async stream), "
            "RelayChatAccumulator and AnthropicStreamAccumulator; see generator "
            "docstring for the PARTIAL list"
        ),
        "routing": routing_cases(),
        "json_equal": json_equal_cases(),
        "response_model_name": response_model_name_cases(),
        "managed_stream": managed_stream_cases(),
        "chat_accumulator": chat_accumulator_cases(),
        "anthropic_accumulator": anthropic_accumulator_cases(),
        "text_helpers": text_helper_cases(),
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
