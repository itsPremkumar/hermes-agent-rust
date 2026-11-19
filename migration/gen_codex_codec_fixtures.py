"""Record Codex / OpenAI Responses API wire-codec fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_codex_codec_fixtures.py

Writes migration/fixtures/codex_codec.json. Rust `hermes_providers::codex`
replays these byte-for-byte in `rust/hermes_providers/tests/codex_codec_parity.rs`.

Source of truth (no network, no credentials, no SDK client construction):
  - agent/transports/codex.py (ResponsesApiTransport: convert_messages,
    convert_tools, build_kwargs, normalize_response)
  - agent/codex_responses_adapter.py (the pure helpers those methods delegate to)
  - agent/transports/types.py (shared finish-reason mapping)

The Rust codec deliberately implements the *generic Responses wire* slice only.
`build_kwargs` outputs are recorded as a projection of the fields Rust builds
(model, input, store, tools, tool_choice, parallel_tool_calls, reasoning,
include, max_output_tokens); `python_only_keys` documents what is projected out.

Known PARTIAL slices (not replayed by this fixture set):
  - endpoint/profile quirks (xAI, Codex backend, Azure Foundry, Astra official
    route) and their headers/tool aliasing;
  - content-addressed prompt_cache_key, instructions, request_overrides, timeout;
  - SHA-256/SHA-1 derived id synthesis for missing or >64-char call ids;
  - native-compaction pruning, SVG rasterization, xAI <response> salvage,
    shell-JSON leaked-tool-call recovery and the event/stream projector.
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace as NS

from agent.transports.codex import ResponsesApiTransport
from agent.transports.types import map_finish_reason as map_fr

OUT = Path(__file__).resolve().parent / "fixtures" / "codex_codec.json"

_PROJECTED_KWARG_KEYS = (
    "model",
    "input",
    "store",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "reasoning",
    "include",
    "max_output_tokens",
)


def deep_ns(value, key=None):
    """Turn a JSON literal into attribute-style objects the adapter's getattr reads.

    ``input`` stays a plain dict: `_response_tool_call` feeds it straight to
    json.dumps for custom_tool_call items.
    """
    if isinstance(value, dict):
        if key == "input":
            return value
        return NS(**{k: deep_ns(v, k) for k, v in value.items()})
    if isinstance(value, list):
        return [deep_ns(v) for v in value]
    return value


def jsonable(value):
    if isinstance(value, NS):
        return {k: jsonable(v) for k, v in vars(value).items()}
    if isinstance(value, dict):
        return {k: jsonable(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [jsonable(v) for v in value]
    return value


def tool(name: str, description: str = "", parameters: dict | None = None, strict: bool | None = None):
    fn = {"name": name, "description": description, "parameters": parameters or {}}
    if strict is not None:
        fn["strict"] = strict
    return {"type": "function", "function": fn}


def project_kwargs(kwargs: dict) -> dict:
    return {key: jsonable(kwargs[key]) for key in _PROJECTED_KWARG_KEYS if key in kwargs}


def collect() -> dict:
    f: dict = {"scope_notes": "generic Responses wire slice only; see generator docstring for PARTIAL list"}

    # 1. Tool schemas: chat-completions -> Responses function tools.
    t = ResponsesApiTransport()
    f["tools"] = [
        {"tools": [], "expected": t.convert_tools([])},
        {
            "tools": [tool("read_file", "Read a file", {"type": "object", "properties": {"path": {"type": "string"}}})],
            "expected": t.convert_tools([tool("read_file", "Read a file", {"type": "object", "properties": {"path": {"type": "string"}}})]),
        },
        {"tools": [tool("strict_tool", "Strict", {"type": "object", "properties": {}}, strict=True)],
         "expected": t.convert_tools([tool("strict_tool", "Strict", {"type": "object", "properties": {}}, strict=True)])},
        {"tools": [tool(""), tool("ok")], "expected": t.convert_tools([tool(""), tool("ok")])},
        {"tools": [{"type": "function", "function": {"name": "no_params"}}],
         "expected": t.convert_tools([{"type": "function", "function": {"name": "no_params"}}])},
        {"tools": [tool("a"), tool("b")], "expected": t.convert_tools([tool("a"), tool("b")])},
    ]

    # 2. Message conversion: chat history -> Responses input items (generic endpoint).
    t = ResponsesApiTransport()
    arg1 = '{"path": "a.txt"}'
    message_cases = [
        {
            "name": "system_and_user",
            "messages": [{"role": "system", "content": "Be terse."}, {"role": "user", "content": "hello"}],
        },
        {
            "name": "tool_pair",
            "messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": "sure", "tool_calls": [
                    {"id": "call_1", "call_id": "call_1", "function": {"name": "read_file", "arguments": arg1}},
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "body"},
            ],
        },
        {
            "name": "multimodal_user",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "what is this"},
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png", "detail": "high"}},
            ]}],
        },
        {
            "name": "assistant_image_replay",
            "messages": [{"role": "assistant", "content": [
                {"type": "image_url", "image_url": "https://example.com/b.png"},
            ]}],
        },
        {
            "name": "reasoning_replay_follower",
            "messages": [{"role": "assistant", "content": "", "codex_reasoning_items": [
                {"type": "reasoning", "id": "rs_1", "encrypted_content": "enc1",
                 "summary": [{"type": "summary_text", "text": "think"}]},
            ]}],
        },
        {
            "name": "exact_message_replay",
            "messages": [{"role": "assistant", "content": "", "codex_message_items": [
                {"type": "message", "role": "assistant", "status": "completed", "id": "msg_1",
                 "phase": "final_answer", "content": [{"type": "output_text", "text": "prior"}]},
            ]}],
        },
        {
            "name": "duplicate_call_ids",
            "messages": [
                {"role": "user", "content": "two"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_1", "call_id": "call_1", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "call_1", "call_id": "call_1", "function": {"name": "b", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "one"},
                {"role": "tool", "tool_call_id": "call_1", "content": "two"},
            ],
        },
        {
            "name": "fc_item_id_replay",
            "messages": [
                {"role": "user", "content": "again"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "fc_abc", "function": {"name": "read_file", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "fc_abc", "content": "done"},
            ],
        },
        {
            "name": "assistant_phase",
            "messages": [{"role": "assistant", "content": "narrating", "phase": "commentary"}],
        },
        {"name": "skips_non_dict", "messages": ["ignored", None, {"role": "user", "content": "kept"}]},
    ]
    f["messages"] = [
        {"name": c["name"], "messages": c["messages"], "expected": t.convert_messages(c["messages"])}
        for c in message_cases
    ]

    # 3. Response normalization via the real transport (SimpleNamespace raws, no client).
    t = ResponsesApiTransport()

    def response_case(name: str, raw: dict) -> dict:
        obj = deep_ns(raw)
        norm = t.normalize_response(obj, issuer_kind=None, issuer_model=None)
        return {
            "name": name,
            "response": jsonable(obj),
            "expected": {
                "content": norm.content,
                "tool_calls": [
                    {"id": tc.id, "name": tc.name, "arguments": tc.arguments, "provider_data": tc.provider_data}
                    for tc in (norm.tool_calls or [])
                ] or None,
                "finish_reason": norm.finish_reason,
                "reasoning": norm.reasoning,
                "provider_data": jsonable(norm.provider_data),
            },
            "finish": map_fr(raw.get("status"), ResponsesApiTransport._STOP_REASON_MAP),
        }

    f["responses"] = [
        response_case("text", {
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "status": "completed",
                        "content": [{"type": "output_text", "text": "answer"}]}],
        }),
        response_case("reasoning_and_tool", {
            "status": "completed",
            "output": [
                {"type": "reasoning", "id": "rs_1", "encrypted_content": "enc1",
                 "summary": [{"type": "summary_text", "text": "think"}]},
                {"type": "message", "role": "assistant", "status": "completed", "id": "msg_1",
                 "phase": "final_answer", "content": [{"type": "output_text", "text": "answer"}]},
                {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read_file",
                 "arguments": arg1},
            ],
        }),
        response_case("reasoning_only", {
            "status": "completed",
            "output": [{"type": "reasoning", "id": "rs_2", "encrypted_content": "enc2",
                        "summary": [{"type": "summary_text", "text": "think only"}]}],
        }),
        response_case("refusal", {
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "status": "completed",
                        "content": [{"type": "refusal", "refusal": "blocked"}]}],
        }),
        response_case("content_filter", {
            "status": "incomplete", "incomplete_details": {"reason": "content_filter"}, "output": [],
        }),
        response_case("incomplete_item", {
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "status": "in_progress",
                        "content": [{"type": "output_text", "text": "partial"}]}],
        }),
        response_case("commentary", {
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "status": "completed", "phase": "commentary",
                        "content": [{"type": "output_text", "text": "narration"}]}],
        }),
        response_case("leaked_tool_call", {
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "status": "completed",
                        "content": [{"type": "output_text", "text": "to=functions.read_file {\"x\": 1}"}]}],
        }),
        response_case("custom_tool_call", {
            "status": "completed",
            "output": [{"type": "custom_tool_call", "id": "fc_2", "call_id": "call_2", "name": "write",
                        "input": {"path": "b.txt"}}],
        }),
        response_case("empty_output_text", {"status": "completed", "output": [], "output_text": "from stream"}),
    ]

    # 4. Finish-reason map (`Response.status` -> OpenAI finish_reason).
    f["finish_reasons"] = [
        {"status": status, "expected": map_fr(status, ResponsesApiTransport._STOP_REASON_MAP)}
        for status in ("completed", "incomplete", "failed", "cancelled", "queued", "in_progress", "other")
    ] + [{"status": None, "expected": map_fr(None, ResponsesApiTransport._STOP_REASON_MAP)}]

    # 5. Request body projection from the real build_kwargs (generic endpoint).
    t = ResponsesApiTransport()
    request_cases = [
        {
            "name": "basic", "model": "gpt-5.4",
            "messages": [{"role": "user", "content": "hi"}], "tools": None, "reasoning_config": None,
        },
        {
            "name": "tools_high", "model": "gpt-5.4",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [tool("read_file", "Read", {"type": "object", "properties": {"path": {"type": "string"}}})],
            "reasoning_config": {"enabled": True, "effort": "high"},
        },
        {
            "name": "disabled", "model": "gpt-5.4",
            "messages": [{"role": "user", "content": "hi"}], "tools": None,
            "reasoning_config": {"enabled": False},
        },
        {
            "name": "clamp_ultra_legacy", "model": "gpt-5.4",
            "messages": [{"role": "user", "content": "hi"}], "tools": None,
            "reasoning_config": {"enabled": True, "effort": "ultra"},
        },
        {
            "name": "clamp_ultra_gpt56", "model": "gpt-5.6",
            "messages": [{"role": "user", "content": "hi"}], "tools": None,
            "reasoning_config": {"enabled": True, "effort": "ultra"},
        },
    ]
    f["requests"] = []
    for case in request_cases:
        kwargs = t.build_kwargs(
            case["model"], case["messages"], case["tools"],
            reasoning_config=case["reasoning_config"],
        )
        projected = project_kwargs(kwargs)
        f["requests"].append({
            "name": case["name"], "model": case["model"], "messages": case["messages"],
            "tools": case["tools"], "reasoning_config": case["reasoning_config"],
            "expected": projected,
            "python_only_keys": sorted(set(kwargs) - set(projected)),
        })

    return f


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
