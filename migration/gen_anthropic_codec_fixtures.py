"""Record Anthropic Messages wire-codec fixtures from the pinned Python source of truth.

Regenerate with:
  <test python> migration/gen_anthropic_codec_fixtures.py

Writes migration/fixtures/anthropic_codec.json. Rust
`hermes_providers::anthropic` replays these byte-for-byte. No network, no
credentials, no live DB: every input is a literal below and every recorded
output is a pure data transform from:
  - agent/anthropic_message_convert.py
  - agent/anthropic_adapter.py
  - agent/transports/anthropic.py
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace as NS

import agent.anthropic_adapter as ad
import agent.anthropic_message_convert as mc
import agent.anthropic_thinking_policy as tp
import agent.transports.anthropic as at

OUT = Path(__file__).resolve().parent / "fixtures" / "anthropic_codec.json"


def tool(name: str, description: str = "", parameters: dict | None = None, **extra):
    return {
        "type": "function",
        "function": {"name": name, "description": description, "parameters": parameters or {}},
        **extra,
    }


def collect() -> dict:
    f: dict = {}

    # 1. Model-name normalization (prefix strip + Claude-version dot handling).
    f["model_names"] = [
        {"model": model, "preserve_dots": keep, "expected": mc.normalize_model_name(model, preserve_dots=keep)}
        for model, keep in [
            ("claude-opus-4.6", False), ("claude-opus-4.6", True),
            ("anthropic/claude-sonnet-4-5", False), ("CLAUDE/Claude-Opus-4.7", False),
            ("us.anthropic.claude-opus-4-6-20250514", False), ("gpt-5.4", False),
            ("qwen3.5-plus", True), ("claude-3-5-haiku-20241022", False),
        ]
    ]

    # 2. Tool-schema conversion (nullable unions, duplicate names, cache_control).
    nullable = {
        "type": "object",
        "properties": {"q": {"anyOf": [{"type": "string"}, {"type": "null"}]}, "n": {"type": "integer"}},
        "required": ["n"],
    }
    f["tools"] = [
        {"tools": [], "expected": mc.convert_tools_to_anthropic([])},
        {
            "tools": [tool("read_file", "Read a file", {"type": "object", "properties": {"path": {"type": "string"}}})],
            "expected": mc.convert_tools_to_anthropic(
                [tool("read_file", "Read a file", {"type": "object", "properties": {"path": {"type": "string"}}})]
            ),
        },
        {"tools": [tool("search", parameters=nullable)], "expected": mc.convert_tools_to_anthropic([tool("search", parameters=nullable)])},
        {
            "tools": [tool("dup"), tool("dup")],
            "expected": mc.convert_tools_to_anthropic([tool("dup"), tool("dup")]),
        },
        {
            "tools": [tool("cached", **{"cache_control": {"type": "ephemeral"}})],
            "expected": mc.convert_tools_to_anthropic([tool("cached", **{"cache_control": {"type": "ephemeral"}})]),
        },
        {"tools": [tool("odd", parameters={"oneOf": [{"type": "string"}, {"type": "number"}]})],
         "expected": mc.convert_tools_to_anthropic([tool("odd", parameters={"oneOf": [{"type": "string"}, {"type": "number"}]})])},
    ]

    # 3. Message conversion. base_url/model decide the thinking-signature policy.
    cases = [
        {
            "name": "system_and_user",
            "messages": [
                {"role": "system", "content": "You are helpful."},
                {"role": "user", "content": "hello"},
            ],
        },
        {
            "name": "system_blocks_with_cache",
            "messages": [
                {"role": "system", "content": [
                    {"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}},
                ]},
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            ],
        },
        {
            "name": "assistant_text_and_tool_use",
            "messages": [
                {"role": "user", "content": "read it"},
                {"role": "assistant", "content": "sure", "tool_calls": [
                    {"id": "call 1!", "function": {"name": "read_file", "arguments": json.dumps({"path": "a.txt"})}},
                ]},
                {"role": "tool", "tool_call_id": "call 1!", "content": "body"},
            ],
        },
        {
            "name": "parallel_tool_results_merge",
            "messages": [
                {"role": "user", "content": "two"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "c1", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "c2", "function": {"name": "b", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "one"},
                {"role": "tool", "tool_call_id": "c2", "content": "two"},
            ],
        },
        {
            "name": "blank_and_empty",
            "messages": [
                {"role": "system", "content": ""},
                {"role": "assistant", "content": "   "},
                {"role": "user", "content": ""},
            ],
        },
        {
            "name": "role_merge",
            "messages": [
                {"role": "user", "content": "one"},
                {"role": "user", "content": "two"},
                {"role": "assistant", "content": "a"},
                {"role": "assistant", "content": "b"},
            ],
        },
        {
            "name": "orphan_tool_use_stripped",
            "messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "gone", "function": {"name": "a", "arguments": "{}"}},
                ]},
                {"role": "user", "content": "next"},
            ],
        },
        {
            "name": "signed_thinking_native",
            "messages": [
                {"role": "user", "content": "think"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "hmm", "signature": "sig"},
                    {"type": "text", "text": "done"},
                ]},
            ],
        },
    ]
    f["messages"] = []
    for case in cases:
        base_url = case.get("base_url", "https://api.anthropic.com/v1/messages")
        model = case.get("model", "claude-opus-4-6")
        route = tp.anthropic_thinking_route(base_url, model)
        system, messages = mc.convert_messages_to_anthropic(case["messages"], base_url=base_url, model=model)
        f["messages"].append({
            "name": case["name"], "messages": case["messages"], "base_url": base_url, "model": model,
            "route": route, "preserve_prior": tp.route_replays_prior_thinking(route, model),
            "expected_system": system, "expected_messages": messages,
        })

    # 4. Response normalization via the real transport (no client construction).
    transport = at.AnthropicTransport()

    def response(content, stop_reason="end_turn", usage=None, stop_details=None):
        return NS(content=content, stop_reason=stop_reason, usage=usage, stop_details=stop_details)

    def resp_case(name, content, *, stop_reason="end_turn", usage=None, stop_details=None, strip=False):
        raw = response(content, stop_reason=stop_reason, usage=usage, stop_details=stop_details)
        norm = transport.normalize_response(raw, strip_tool_prefix=strip)
        return {
            "name": name,
            "response": {
                "content": [vars(b) if isinstance(b, NS) else b for b in content],
                "stop_reason": stop_reason,
                "usage": vars(usage) if isinstance(usage, NS) else usage,
                "stop_details": stop_details,
            },
            "strip_tool_prefix": strip,
            "expected": {
                "content": norm.content,
                "tool_calls": [
                    {"id": tc.id, "name": tc.name, "arguments": tc.arguments}
                    for tc in (norm.tool_calls or [])
                ] or None,
                "finish_reason": norm.finish_reason,
                "reasoning": norm.reasoning,
                "provider_data": norm.provider_data,
            },
            "cache_stats": transport.extract_cache_stats(raw),
            "valid": transport.validate_response(raw),
            "finish": transport.response_finish_reason(raw),
        }

    f["responses"] = [
        resp_case("text", [NS(type="text", text="hello")]),
        resp_case("tool_use", [
            NS(type="text", text="using tool"),
            NS(type="tool_use", id="tu_1", name="read_file", input={"path": "a.txt"}),
        ], stop_reason="tool_use"),
        resp_case("thinking", [
            NS(type="thinking", thinking="reason", signature="sig"),
            NS(type="text", text="answer"),
        ]),
        resp_case("cache_stats", [NS(type="text", text="cached")],
                  usage=NS(cache_read_input_tokens=12, cache_creation_input_tokens=3)),
        resp_case("stop_reasons", [NS(type="text", text="x")], stop_reason="max_tokens"),
        resp_case("interleaved", [
            NS(type="thinking", thinking="one", signature="s1"),
            NS(type="tool_use", id="t1", name="a", input={}),
            NS(type="thinking", thinking="two", signature="s2"),
            NS(type="text", text="done"),
        ], stop_reason="tool_use"),
        resp_case("guardrail", [NS(type="text", text="blocked")], stop_reason="end_turn"),
    ]

    # 5. kwargs assembly (request body for anthropic.messages.create).
    f["kwargs"] = [
        {
            "name": "basic",
            "model": "claude-opus-4-6",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": None,
            "max_tokens": None,
            "reasoning_config": None,
            "base_url": "https://api.anthropic.com/v1/messages",
            "expected": ad.build_anthropic_kwargs(
                model="claude-opus-4-6", messages=[{"role": "user", "content": "hi"}], tools=None,
                max_tokens=None, reasoning_config=None, base_url="https://api.anthropic.com/v1/messages",
            ),
        },
        {
            "name": "tools_and_thinking",
            "model": "claude-opus-4-6",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [tool("read_file", "Read", {"type": "object", "properties": {"path": {"type": "string"}}})],
            "max_tokens": 1000,
            "reasoning_config": {"enabled": True, "effort": "high"},
            "tool_choice": "auto",
            "base_url": "https://api.anthropic.com/v1/messages",
            "expected": ad.build_anthropic_kwargs(
                model="claude-opus-4-6",
                messages=[{"role": "user", "content": "hi"}],
                tools=[tool("read_file", "Read", {"type": "object", "properties": {"path": {"type": "string"}}})],
                max_tokens=1000, reasoning_config={"enabled": True, "effort": "high"},
                tool_choice="auto", base_url="https://api.anthropic.com/v1/messages",
            ),
        },
    ]

    return f


def main() -> None:
    f = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
