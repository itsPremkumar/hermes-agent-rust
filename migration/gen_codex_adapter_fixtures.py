"""Record Codex Responses adapter *pure decision* fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_codex_adapter_fixtures.py

Writes migration/fixtures/codex_adapter.json. Rust replays it byte-for-byte in
`rust/hermes_providers/tests/codex_adapter_parity.rs`; `test_codex_adapter_parity.py`
is the Python-side freshness guard.

This is the DISTINCT pure half of `agent/codex_responses_adapter.py` that the
generic wire codec in `hermes_providers::codex` does NOT implement: issuer
provenance classification, reasoning-family / model-stamp decisions, route
flags, Harmony neutralization, log flattening, error formatting, provenance
stripping and the small request-preflight normalizers. Every input is an
injected fact — no network, clock, env, config, plugin registry or fs read:
  - `responses_endpoint_quirks` (a `providers.profile_for_host` registry read)
    is PATCHED to an injected `ResponsesEndpointQuirks` for the one Python
    helper that consults it (`classify_responses_route`); Rust takes the quirks
    as fields of `AdapterFacts` instead. The host classification itself is the
    real Python source of truth.
  - `DEFAULT_AGENT_IDENTITY`, the web-search registry, `strip_slash_enum`,
    `native_compaction`, token estimation and hash-backed id synthesis are
    deliberately NOT recorded — those are not injectable pure decisions.

Known PARTIAL in the Rust port (documented there, not faked here):
  - hash-derived call-id clamp / fc-id fallback (needs a crypto dependency);
  - the full Unicode `Cf` table for Harmony token rewriting (Rust covers the
    ASCII path plus the common format controls; fixtures use U+200B);
  - `str(error_obj)` fallback for non-string error objects uses Rust's JSON
    rendering rather than Python `repr` (fixtures use dicts with code/message).
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import patch

from agent.codex_responses_adapter import (
    ResponsesEndpointQuirks,
    _canonical_issuer_kind,
    _classify_responses_issuer,
    _format_responses_error,
    _is_openai_api_issuer,
    _model_can_read_blob,
    _neutralize_harmony_structure,
    _neutralize_harmony_tokens,
    _preflight_function_call,
    _preflight_function_call_output,
    _preflight_tool,
    _PreflightCtx,
    _summarize_user_message_for_log,
    _wire_model_identity,
    classify_responses_route,
    drops_replay_item_ids,
    openai_reasoning_family,
    strip_unverified_reasoning_items,
)

OUT = Path(__file__).resolve().parent / "fixtures" / "codex_adapter.json"

_IDENTITY_CTX = _PreflightCtx(lambda text: text, False, False, set())


def _route(provider, base_url, endpoint):
    """The pure host flags of `classify_responses_route` with the registry read
    replaced by an injected endpoint-quirks fact."""
    with patch("agent.codex_responses_adapter.responses_endpoint_quirks", return_value=endpoint):
        flags = classify_responses_route(NS(provider=provider, base_url=base_url))
    return {"is_codex_backend": flags.is_codex_backend, "is_xai_responses": flags.is_xai_responses}


def _drops(endpoint):
    with patch("agent.codex_responses_adapter.responses_endpoint_quirks", return_value=endpoint):
        return drops_replay_item_ids("https://example.com/v1")


def _strip(messages, issuer_kind, issuer_model):
    removed = strip_unverified_reasoning_items(messages, issuer_kind=issuer_kind, issuer_model=issuer_model)
    return {"removed": removed, "messages": messages}


def collect() -> dict:
    cases = []

    def case(op, args, expected):
        cases.append({"op": op, "args": args, "expected": expected})

    # --- _classify_responses_issuer: the five-outcome issuer vocabulary. ---
    case("classify_responses_issuer",
         {"is_xai_responses": True, "is_codex_backend": False, "base_url": None, "endpoint_issuer_kind": ""},
         _classify_responses_issuer(is_xai_responses=True))
    case("classify_responses_issuer",
         {"is_xai_responses": False, "is_codex_backend": True, "base_url": None, "endpoint_issuer_kind": "codex-profile"},
         _classify_responses_issuer(is_codex_backend=True,
                                    endpoint=ResponsesEndpointQuirks(issuer_kind="codex-profile")))
    case("classify_responses_issuer",
         {"is_xai_responses": False, "is_codex_backend": False, "base_url": "https://API.OpenAI.COM/v1/",
          "endpoint_issuer_kind": ""},
         _classify_responses_issuer(base_url="https://API.OpenAI.COM/v1/"))
    case("classify_responses_issuer",
         {"is_xai_responses": False, "is_codex_backend": False, "base_url": None, "endpoint_issuer_kind": ""},
         _classify_responses_issuer())

    # --- _canonical_issuer_kind: persisted `other:<url>` stamps. ---
    case("canonical_issuer_kind", {"kind": "other:https://API.OpenAI.COM/v1/"},
         _canonical_issuer_kind("other:https://API.OpenAI.COM/v1/"))

    # --- openai_reasoning_family / blob-read provenance. ---
    for model in ("gpt-6.1-sol", "gpt-5.4-mini"):
        case("openai_reasoning_family", {"model": model}, openai_reasoning_family(model))
    case("is_openai_api_issuer", {"issuer_kind": "other:https://api.openai.com/v1"},
         _is_openai_api_issuer("other:https://api.openai.com/v1"))
    case("model_can_read_blob",
         {"issuer_kind": "other:https://api.openai.com/v1", "item_model": "gpt-5.4-mini", "current_model": "gpt-5.4"},
         _model_can_read_blob("other:https://api.openai.com/v1", "gpt-5.4-mini", "gpt-5.4"))
    case("model_can_read_blob",
         {"issuer_kind": "xai_responses", "item_model": "gpt-5.4-mini", "current_model": "gpt-5.4"},
         _model_can_read_blob("xai_responses", "gpt-5.4-mini", "gpt-5.4"))

    # --- _wire_model_identity: valid -900k variants strip, invalid ones do not. ---
    case("wire_model_identity", {"model": "openai/gpt-5.6-sol-900k"}, _wire_model_identity("openai/gpt-5.6-sol-900k"))
    case("wire_model_identity", {"model": "gpt-5.5-900k"}, _wire_model_identity("gpt-5.5-900k"))

    # --- classify_responses_route / drops_replay_item_ids (quirks injected). ---
    for provider, base_url in (
        ("openai-codex", "https://example.com/v1"),
        (None, "https://chatgpt.com/backend-api/codex/v1"),
        ("xai-oauth", "https://example.com/v1"),
    ):
        case("classify_responses_route",
             {"provider": provider, "base_url": base_url},
             _route(provider, base_url, ResponsesEndpointQuirks()))
    case("drops_replay_item_ids", {"replay_item_ids": False},
         _drops(ResponsesEndpointQuirks(replay_item_ids=False)))

    # --- Harmony neutralization + log flattening. ---
    for text in ("<|start|>x<|end|>", "a\u200b<|start|>x<|end|>"):
        case("neutralize_harmony_tokens", {"text": text}, _neutralize_harmony_tokens(text))
    case("neutralize_harmony_structure", {"value": {"a": ["<|start|>x", "b"], "n": 1}},
         _neutralize_harmony_structure({"a": ["<|start|>x", "b"], "n": 1}))
    case("summarize_user_message_for_log",
         {"content": [
             {"type": "text", "text": "  hello  "},
             {"type": "image_url", "image_url": "https://example.com/a.png"},
             {"type": "input_text", "text": "world"},
         ], "sep": " "},
         _summarize_user_message_for_log([
             {"type": "text", "text": "  hello  "},
             {"type": "image_url", "image_url": "https://example.com/a.png"},
             {"type": "input_text", "text": "world"},
         ]))

    # --- response error formatting. ---
    case("format_responses_error",
         {"error": {"code": "rate_limit", "message": "slow down"}, "response_status": "incomplete"},
         _format_responses_error(NS(code="rate_limit", message="slow down"), "incomplete"))

    # --- first-rung provenance strip (returns count + rebound messages). ---
    messages = [
        {"role": "assistant", "codex_reasoning_items": [
            {"type": "reasoning", "id": "rs_1", "encrypted_content": "e1",
             "_issuer_kind": "xai_responses", "_issuer_model": "grok-4.6"},
            {"type": "reasoning", "id": "rs_2", "encrypted_content": "e2",
             "_issuer_kind": "other:https://api.openai.com/v1", "_issuer_model": "gpt-5.4-mini"},
        ]},
    ]
    case("strip_unverified_reasoning_items",
         {"messages": json.loads(json.dumps(messages)),
          "issuer_kind": "other:https://api.openai.com/v1", "issuer_model": "gpt-5.4"},
         _strip(json.loads(json.dumps(messages)), "other:https://api.openai.com/v1", "gpt-5.4"))

    # --- request preflight normalizers (identity sanitizer). ---
    case("preflight_tool",
         {"tool": {"type": "function", "name": " read-file ", "description": 5,
                   "strict": True, "parameters": {"type": "object"}}, "idx": 0},
         _preflight_tool({"type": "function", "name": " read-file ", "description": 5,
                          "strict": True, "parameters": {"type": "object"}}, 0))
    case("preflight_function_call",
         {"item": {"type": "function_call", "call_id": " call_1 ", "name": "bad name!",
                   "arguments": {"x": 1}}, "idx": 0, "sanitize_harmony_tokens": False},
         _preflight_function_call({"type": "function_call", "call_id": " call_1 ", "name": "bad name!",
                                   "arguments": {"x": 1}}, 0, _IDENTITY_CTX))
    case("preflight_function_call_output",
         {"item": {"type": "function_call_output", "call_id": "call_1",
                   "output": [{"type": "input_text", "text": "ok"}, {"type": "x"}]},
          "idx": 0, "sanitize_harmony_tokens": False},
         _preflight_function_call_output({"type": "function_call_output", "call_id": "call_1",
                                          "output": [{"type": "input_text", "text": "ok"}, {"type": "x"}]},
                                         0, _IDENTITY_CTX))

    return {
        "scope_notes": (
            "distinct pure adapter decisions (issuer provenance, route flags, "
            "Harmony/log/error normalization, provenance strip, preflight); "
            "see generator docstring for the injected-fact contract and PARTIALs"
        ),
        "cases": cases,
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(data['cases'])} cases, {OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
