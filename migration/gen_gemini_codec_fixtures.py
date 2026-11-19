"""Record Gemini native (``generateContent``) wire-codec fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_gemini_codec_fixtures.py

Writes migration/fixtures/gemini_codec.json. Rust `hermes_providers::gemini`
replays these byte-for-byte in `rust/hermes_providers/tests/gemini_codec_parity.rs`.

Source of truth (pure data transforms only — no SDK client, no HTTP, no credentials):
  - agent/gemini_native_adapter.py  (request build, contents/tools conversion,
    response translation, native stream translation, prompt-block predicate,
    finish-reason map)
  - agent/transports/chat_completions.py::_build_gemini_thinking_config
    (reasoning_config -> thinking_config projection used by the profile)

The Rust codec deliberately implements the *native generateContent* slice. The
Interactions wire (plugins/model-providers/gemini/interactions.py: typed steps,
long-decode hops, StreamState) is a separate protocol and is PARTIAL here — see
the generator docstring and the F3-Gemini report. `prompts/usage` and the
envelope's generated id/created fields are projected out; `projected_out_keys`
documents what is not replayed.
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace as NS

from agent import gemini_native_adapter as gna
from agent.transports.chat_completions import _build_gemini_thinking_config

OUT = Path(__file__).resolve().parent / "fixtures" / "gemini_codec.json"


def jsonable(value):
    if isinstance(value, NS):
        return {k: jsonable(v) for k, v in vars(value).items()}
    if isinstance(value, dict):
        return {k: jsonable(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [jsonable(v) for v in value]
    return value


def tool(name: str, description: str = "", parameters: dict | None = None, **extra):
    fn = {"name": name, "description": description}
    if parameters is not None:
        fn["parameters"] = parameters
    return {"type": "function", "function": {**fn, **extra}}


def finish_for(raw: dict) -> str:
    """Candidate-level finishReason -> OpenAI finish_reason (no candidates -> stop)."""
    candidates = raw.get("candidates") or []
    cand = candidates[0] if isinstance(candidates, list) and candidates and isinstance(candidates[0], dict) else {}
    return gna._FINISH_REASON_MAP.get(str(cand.get("finishReason") or "").upper(), "stop")


def normalized(resp: dict, model: str = "gemini-3.8-flash") -> dict:
    """Project the chat.completion envelope into the shared normalized shape."""
    env = gna.translate_gemini_response(resp, model)
    choice = env.choices[0]
    msg = choice.message
    calls = [
        {
            "id": tc.id,
            "name": tc.function.name,
            "arguments": tc.function.arguments,
            "provider_data": getattr(tc, "extra_content", None),
        }
        for tc in (msg.tool_calls or [])
    ] or None
    return {
        "content": msg.content,
        "tool_calls": calls,
        "finish_reason": choice.finish_reason,
        "reasoning": msg.reasoning,
        "provider_data": msg.extra_content,
    }


def stream_chunk(chunk) -> dict:
    """Project one native stream chunk into the comparable StreamDelta shape."""
    choice = chunk.choices[0]
    delta = choice.delta
    calls = [
        {
            "index": tc.index,
            "id": tc.id,
            "name": tc.function.name,
            "arguments": tc.function.arguments,
            "extra_content": getattr(tc, "extra_content", None),
        }
        for tc in (delta.tool_calls or [])
    ] or None
    extra = delta.extra_content
    sig = (extra.get("google") or {}).get("thought_signature") if isinstance(extra, dict) else None
    return {
        "content": delta.content,
        "reasoning": delta.reasoning,
        "tool_calls": calls,
        "text_signature": sig,
        "finish_reason": choice.finish_reason,
        "usage": jsonable(chunk.usage) if getattr(chunk, "usage", None) is not None else None,
    }


def prompt_blocked(payload: dict) -> bool:
    """The actual predicate behind raise_on_prompt_block (exception -> True)."""
    try:
        gna.raise_on_prompt_block(payload)
    except gna.GeminiAPIError:
        return True
    return False


def collect() -> dict:
    f: dict = {
        "scope_notes": "native generateContent slice; Interactions wire is PARTIAL (see generator docstring)",
        "projected_out_keys": ["id", "created", "object", "model", "usage in normalized responses"],
    }

    # 1. Tools: chat-completions tools -> Gemini function declarations (4).
    nullable = {
        "type": "object",
        "properties": {"n": {"type": ["integer", "null"]}, "q": {"type": "string"}},
        "required": ["n", "ghost"],
    }
    simple = {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
    tool_cases = [
        {"tools": [], "expected": gna._translate_tools_to_gemini([])},
        {"tools": [tool("read_file", "Read a file", simple)],
         "expected": gna._translate_tools_to_gemini([tool("read_file", "Read a file", simple)])},
        {"tools": [tool("search", "Search", nullable)],
         "expected": gna._translate_tools_to_gemini([tool("search", "Search", nullable)])},
        {"tools": [{"type": "function", "function": {"name": ""}}, tool("dup"), tool("dup")],
         "expected": gna._translate_tools_to_gemini(
             [{"type": "function", "function": {"name": ""}}, tool("dup"), tool("dup")])},
    ]
    f["tools"] = [
        {"name": name, "tools": c["tools"], "expected": c["expected"]}
        for name, c in zip(
            ("empty", "basic", "type_array_and_required", "invalid_and_duplicate"), tool_cases
        )
    ]

    # 2. Messages: chat history -> Gemini contents + system instruction (6).
    def msg_case(name, messages, *, include_ids=False, is_gemini3=False):
        contents, system = gna._build_gemini_contents(
            messages, include_tool_call_ids=include_ids, is_gemini3=is_gemini3
        )
        return {
            "name": name,
            "messages": messages,
            "include_ids": include_ids,
            "is_gemini3": is_gemini3,
            "expected": {"contents": contents, "system_instruction": system},
        }

    arg1 = json.dumps({"path": "a.txt"})
    f["messages"] = [
        msg_case("system_and_user", [
            {"role": "system", "content": "Be terse."},
            {"role": "user", "content": "hello"},
        ]),
        msg_case("tool_pair", [
            {"role": "user", "content": "read it"},
            {"role": "assistant", "content": "sure", "tool_calls": [
                {"id": "call_1", "function": {"name": "read_file", "arguments": arg1}},
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "body"},
        ]),
        msg_case("gemini3_ids_and_structured_result", [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "c1", "function": {"name": "a", "arguments": "{}"}},
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": json.dumps({"ok": True})},
        ], include_ids=True, is_gemini3=True),
        msg_case("assistant_text_signature_replay", [
            {"role": "user", "content": "think"},
            {"role": "assistant", "content": "done",
             "extra_content": {"google": {"thought_signature": "sig1"}}},
        ]),
        msg_case("multimodal_user", [
            {"role": "user", "content": [
                {"type": "text", "text": "what is this"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
            ]},
        ]),
        msg_case("adjacent_roles_and_interrupted", [
            {"role": "user", "content": "one"},
            {"role": "user", "content": "two"},
            {"role": "assistant", "content": "a"},
            {"role": "assistant", "content": "b"},
            {"role": "tool", "tool_call_id": "c1", "name": "old", "content": "result"},
            {"role": "user", "content": "after tool"},
        ]),
    ]

    usage = {
        "promptTokenCount": 50, "candidatesTokenCount": 100, "thoughtsTokenCount": 20,
        "totalTokenCount": 170, "cachedContentTokenCount": 5,
    }
    f["responses"] = [
        {"name": name, "response": raw, "expected": normalized(raw), "finish": finish_for(raw)}
        for name, raw in [
            ("text", {"candidates": [{"content": {"parts": [{"text": "answer"}]}, "finishReason": "STOP"}],
                      "usageMetadata": usage}),
            ("thought_and_text", {"candidates": [{"content": {"parts": [
                {"text": "reason", "thought": True}, {"text": "answer"}], }, "finishReason": "STOP"}]}),
            ("tool_call_with_signature", {"candidates": [{"content": {"parts": [
                {"functionCall": {"name": "read_file", "args": {"path": "a.txt"}, "id": "fc_sig"},
                 "thoughtSignature": "sig2"},
            ]}, "finishReason": "STOP"}]}),
            ("thought_only", {"candidates": [{"content": {"parts": [
                {"text": "hidden", "thought": True}], }, "finishReason": "MAX_TOKENS"}]}),
            ("no_candidates", {}),
            ("safety_finish", {"candidates": [{"content": {"parts": [{"text": "partial"}]},
                                               "finishReason": "SAFETY"}]}),
            ("multi_part_text_and_call", {"candidates": [{"content": {"parts": [
                {"text": "using tool"},
                {"functionCall": {"name": "a", "args": {"x": 1}, "id": "fc_1"}},
            ]}, "finishReason": "STOP"}]}),
            ("recitation_finish", {"candidates": [{"content": {"parts": [{"text": "x"}]},
                                                   "finishReason": "RECITATION"}]}),
        ]
    ]

    # 5. Finish-reason map (the six native statuses).
    f["finish_reasons"] = [
        {"status": status, "expected": gna._FINISH_REASON_MAP[status]}
        for status in ("STOP", "MAX_TOKENS", "SAFETY", "RECITATION", "OTHER", "CONTINUATION")
    ]

    # 6. Native stream translation (4): state is tool_call_indices, keyed by JSON string.
    def stream_case(name, event, indices_before):
        indices = json.loads(json.dumps(indices_before))
        chunks = gna.translate_stream_event(event, "gemini-3.8-flash", indices)
        return {
            "name": name,
            "event": event,
            "indices_before": indices_before,
            "expected": [stream_chunk(c) for c in chunks],
            "indices_after": indices,
        }

    f["stream"] = [
        stream_case("text_delta", {"candidates": [{"content": {"parts": [{"text": "hello"}]}}]}, {}),
        stream_case("thought_delta", {"candidates": [{"content": {"parts": [
            {"text": "thinking", "thought": True}]}}]}, {}),
        stream_case("function_call_delta", {"candidates": [{"content": {"parts": [
            {"functionCall": {"name": "a", "args": {"x": 1}, "id": "fc_9"}}]}}]}, {}),
        stream_case("finish_with_usage", {"candidates": [{"content": {"parts": []}, "finishReason": "STOP"}],
                                          "usageMetadata": usage}, {}),
    ]

    # 7. Prompt-feedback safety predicate (2).
    f["prompt_feedback"] = [
        {"name": "safety_block", "raw": {"promptFeedback": {"blockReason": "SAFETY"}},
         "blocked": prompt_blocked({"promptFeedback": {"blockReason": "SAFETY"}})},
        {"name": "no_block", "raw": {"candidates": [{"content": {"parts": [{"text": "ok"}]}}]},
         "blocked": prompt_blocked({"candidates": [{"content": {"parts": [{"text": "ok"}]}}]})},
    ]

    # 8. Request assembly: reasoning_config -> thinking_config -> native request (4).
    def request_case(name, model, messages, tools, reasoning_config):
        thinking = _build_gemini_thinking_config(model, reasoning_config)
        expected = gna.build_gemini_request(
            model=model, messages=messages, tools=tools, thinking_config=thinking
        )
        return {
            "name": name, "model": model, "messages": messages, "tools": tools,
            "reasoning_config": reasoning_config, "expected": expected,
        }

    f["requests"] = [
        request_case("basic", "gemini-3.8-flash", [{"role": "user", "content": "hi"}], None, None),
        request_case("high", "gemini-3.8-flash", [{"role": "user", "content": "hi"}], None,
                     {"enabled": True, "effort": "high"}),
        request_case("disabled_2_5", "gemini-2.5-pro", [{"role": "user", "content": "hi"}], None,
                     {"enabled": False}),
        request_case("tools_gemma", "gemma-3", [{"role": "user", "content": "hi"}],
                     [tool("read_file", "Read", simple)], {"enabled": True, "effort": "high"}),
    ]
    return f


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
