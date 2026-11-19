"""Record AWS Bedrock Converse wire-codec fixtures from the pinned Python source.

Regenerate with (pinned test python):
  <test python> migration/gen_bedrock_codec_fixtures.py

Writes migration/fixtures/bedrock_codec.json. Rust `hermes_providers::bedrock`
replays these byte-for-byte in `rust/hermes_providers/tests/bedrock_codec_parity.rs`.

Source of truth (pure data transforms only — no boto3 client, no HTTP, no creds):
  - agent/bedrock_adapter.py  (convert_tools_to_converse, convert_messages_to_converse,
    normalize_converse_response, _STOP_REASON_TO_FINISH_REASON, profile prefixes,
    anthropic_response_guardrail_intervened)
  - agent/transports/bedrock.py  (_STOP_REASON_MAP — identical to the adapter's map)

Every input is a literal dict / SimpleNamespace; the only helpers invoked are
deterministic. Where the live adapter would carry raw bytes (data-URL images,
redacted reasoning), fixtures project them as base64 strings via ``jsonable``;
the Rust codec emits the same base64 string. No boto3 import is needed.

PARTIAL (not in the pure codec): prompt cachePoint injection, guardrailConfig /
additionalModelRequestFields (reasoning switches), application-inference-profile
ARN resolution (needs a live control-plane call), the InvokeModel ``model_extra``
envelope, and `anthropic_content_blocks` tool-argument re-sourcing. These depend
on process state, network or a boto3 client and are never fabricated here.
"""

from __future__ import annotations

import base64
import json
from pathlib import Path
from types import SimpleNamespace as NS

from agent import bedrock_adapter as ba

OUT = Path(__file__).resolve().parent / "fixtures" / "bedrock_codec.json"

# _BEDROCK_PROFILE_PREFIXES plus the OpenAI-only India "in" geo prefix — the
# same set the Rust codec uses (mirrors _BEDROCK_OPENAI_PROFILE_PREFIXES).
PREFIXES = tuple(ba._BEDROCK_PROFILE_PREFIXES) + ("in",)


def jsonable(value):
    if isinstance(value, NS):
        return {k: jsonable(v) for k, v in vars(value).items()}
    if isinstance(value, dict):
        return {k: jsonable(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [jsonable(v) for v in value]
    if isinstance(value, (bytes, bytearray)):
        return base64.b64encode(bytes(value)).decode("ascii")
    return value


def region_prefix_for(model_id: str) -> str:
    normalized = str(model_id or "").strip().lower()
    prefix, sep, _rest = normalized.partition(".")
    return prefix if sep and prefix in PREFIXES else ""


def normalize_model_id(model_id: str) -> str:
    normalized = str(model_id or "").strip().lower()
    prefix, sep, rest = normalized.partition(".")
    return rest if sep and prefix in PREFIXES else normalized


def guardrail_intervened(raw: dict) -> bool:
    stop = str((raw.get("stopReason") or ""))
    if stop in ("guardrail_intervened", "content_filtered"):
        return True
    action = raw.get(ba.GUARDRAIL_ACTION_FIELD) or (raw.get("model_extra") or {}).get(
        ba.GUARDRAIL_ACTION_FIELD
    )
    return str(action or "").upper() == "INTERVENED"


def tool(name: str, description: str = "", parameters: dict | None = None, **extra):
    fn = {"name": name, "description": description}
    if parameters is not None:
        fn["parameters"] = parameters
    return {"type": "function", "function": {**fn, **extra}}


def build_expected_request(model_id, messages, tools, inference_config):
    """Pure mirror of Rust `build_request` (the cachePoint/guardrail/reasoning
    slice of build_converse_kwargs is PARTIAL and deliberately excluded)."""
    system, converse_messages = ba.convert_messages_to_converse(messages, model=model_id)
    request = {"modelId": model_id, "messages": converse_messages}
    if system:
        request["system"] = system
    converse_tools = ba.convert_tools_to_converse(tools) if tools else []
    if converse_tools:
        request["toolConfig"] = {"tools": converse_tools}
    if inference_config:
        request["inferenceConfig"] = inference_config
    return request


def normalized(resp: dict) -> dict:
    """Project the OpenAI-shaped envelope into the comparable normalized shape."""
    env = ba.normalize_converse_response(resp)
    choice = env.choices[0]
    msg = choice.message
    calls = [
        {
            "id": tc.id,
            "name": tc.function.name,
            "arguments": tc.function.arguments,
        }
        for tc in (msg.tool_calls or [])
    ] or None
    return {
        "content": msg.content,
        "tool_calls": calls,
        "finish_reason": choice.finish_reason,
        "reasoning": msg.reasoning_content,
        "reasoning_details": jsonable(msg.reasoning_details),
        "usage": jsonable(env.usage),
        "model": env.model,
        "bedrock_content_blocks": jsonable(msg.bedrock_content_blocks),
    }


def finish_for(raw: dict) -> str:
    stop = str(raw.get("stopReason") or "end_turn")
    return ba._STOP_REASON_TO_FINISH_REASON.get(stop, "stop")


def collect() -> dict:
    f: dict = {
        "scope_notes": "Converse request/response slice; cachePoints, guardrailConfig, reasoning switches and ARN resolution are PARTIAL",
        "projected_out_keys": ["raw boto3 bytes (images/redacted) projected as base64 strings"],
    }

    # 1. Tools: OpenAI tool defs -> Converse tool specs (4).
    simple = {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
    tool_cases = [
        {"tools": [], "expected": ba.convert_tools_to_converse([])},
        {"tools": [tool("read_file", "Read a file", simple)],
         "expected": ba.convert_tools_to_converse([tool("read_file", "Read a file", simple)])},
        {"tools": [tool("no_params")],
         "expected": ba.convert_tools_to_converse([tool("no_params")])},
        {"tools": [{"type": "function", "function": {"name": ""}}, tool("a"), tool("a")],
         "expected": ba.convert_tools_to_converse(
             [{"type": "function", "function": {"name": ""}}, tool("a"), tool("a")])},
    ]
    f["tools"] = [
        {"name": name, "tools": case["tools"], "expected": case["expected"]}
        for name, case in zip(("empty", "basic", "default_schema", "invalid_and_duplicate"), tool_cases)
    ]

    # 2. Messages: OpenAI messages -> (system, Converse messages) (6).
    def msg_case(name, model, messages):
        system, converse = ba.convert_messages_to_converse(messages, model=model)
        return {
            "name": name,
            "model": model,
            "messages": messages,
            "expected": {"system": jsonable(system), "messages": jsonable(converse)},
        }

    arg1 = json.dumps({"path": "a.txt"})
    claude = "anthropic.claude-3-5-sonnet-20241022-v2:0"
    f["messages"] = [
        msg_case("system_and_user", claude, [
            {"role": "system", "content": [{"type": "text", "text": "Be terse."}]},
            {"role": "user", "content": "hello"},
        ]),
        msg_case("tool_pair", claude, [
            {"role": "user", "content": "read it"},
            {"role": "assistant", "content": "sure", "tool_calls": [
                {"id": "call_1", "function": {"name": "read_file", "arguments": arg1}},
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "body"},
        ]),
        msg_case("assistant_reasoning_details", claude, [
            {"role": "user", "content": "think"},
            {"role": "assistant", "content": "done", "reasoning_details": [
                {"type": "thinking", "thinking": "hmm", "signature": "sig1"},
            ]},
        ]),
        msg_case("multimodal_user", claude, [
            {"role": "user", "content": [
                {"type": "text", "text": "what is this"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
                {"type": "image_url", "image_url": {"url": "https://example.com/x.png"}},
            ]},
        ]),
        msg_case("adjacent_roles_and_padding", claude, [
            {"role": "assistant", "content": "a"},
            {"role": "assistant", "content": "b"},
            {"role": "user", "content": "one"},
            {"role": "user", "content": "two"},
        ]),
        msg_case("assistant_ordered_blocks_replay", claude, [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": None, "bedrock_content_blocks": [
                {"text": "hi"},
                {"reasoningContent": {"text": "why", "signature": "s"}},
                {"toolUse": {"toolUseId": "t1", "name": "f", "input": {"x": 1}}},
            ]},
        ]),
    ]

    usage = {
        "inputTokens": 50, "outputTokens": 100,
        "cacheReadInputTokens": 5, "cacheWriteInputTokens": 7,
    }
    # 3. Responses: raw Converse -> normalized shape (8).
    def response_case(name, raw):
        return {"name": name, "response": raw, "expected": normalized(raw), "finish": finish_for(raw)}

    f["responses"] = [
        response_case("text", {
            "output": {"message": {"content": [{"text": "answer"}]}},
            "usage": usage, "stopReason": "end_turn", "modelId": claude,
        }),
        response_case("tool_use", {
            "output": {"message": {"content": [
                {"text": "using tool"},
                {"toolUse": {"toolUseId": "t1", "name": "read_file", "input": {"path": "a.txt"}}},
            ]}},
            "usage": usage, "stopReason": "tool_use", "modelId": claude,
        }),
        response_case("reasoning_text", {
            "output": {"message": {"content": [
                {"reasoningContent": {"reasoningText": {"text": "let me think", "signature": "s1"}}},
                {"text": "answer"},
            ]}},
            "usage": usage, "stopReason": "end_turn", "modelId": claude,
        }),
        response_case("redacted_reasoning", {
            "output": {"message": {"content": [
                {"reasoningContent": {"redactedContent": "iVBORw0KGgo="}},
                {"text": "ok"},
            ]}},
            "usage": usage, "stopReason": "end_turn", "modelId": claude,
        }),
        response_case("tool_use_with_reasoning", {
            "output": {"message": {"content": [
                {"reasoningContent": {"reasoningText": {"text": "plan"}}},
                {"toolUse": {"toolUseId": "t2", "name": "run", "input": {"cmd": "ls"}}},
            ]}},
            "usage": usage, "stopReason": "tool_use", "modelId": claude,
        }),
        response_case("guardrail_stop", {
            "output": {"message": {"content": [{"text": "blocked"}]}},
            "usage": usage, "stopReason": "guardrail_intervened", "modelId": claude,
        }),
        response_case("max_tokens", {
            "output": {"message": {"content": [{"text": "partial"}]}},
            "usage": usage, "stopReason": "max_tokens", "modelId": claude,
        }),
        response_case("empty_content", {
            "output": {"message": {"content": []}},
            "usage": {}, "stopReason": "end_turn", "modelId": "",
        }),
    ]

    # 4. Finish-reason map (6).
    f["finish_reasons"] = [
        {"stop_reason": reason, "expected": expected}
        for reason, expected in ba._STOP_REASON_TO_FINISH_REASON.items()
    ]

    # 5. Model-id / region prefix helpers (6).
    f["model_region"] = [
        {
            "model_id": model_id,
            "region_prefix": region_prefix_for(model_id),
            "normalized": normalize_model_id(model_id),
        }
        for model_id in (
            "us.openai.gpt-5.4",
            "GLOBAL.OpenAI.GPT-5.4",
            "anthropic.claude-3-5-sonnet-20241022-v2:0",
            "EU.meta.llama-3-3-70b-instruct",
            "openai.gpt-5.4",
            "apac.amazon.nova-pro-v1:0",
        )
    ]

    # 6. Guardrail predicate (2).
    f["guardrail"] = [
        {
            "name": "converse_intervened",
            "raw": {"stopReason": "guardrail_intervened",
                    "output": {"message": {"content": [{"text": "blocked"}]}}},
            "intervened": guardrail_intervened({"stopReason": "guardrail_intervened"}),
        },
        {
            "name": "invoke_model_action",
            "raw": {ba.GUARDRAIL_ACTION_FIELD: "INTERVENED",
                    "output": {"message": {"content": [{"text": "…"}]}}},
            "intervened": guardrail_intervened({ba.GUARDRAIL_ACTION_FIELD: "INTERVENED"}),
        },
    ]

    # 7. Request assembly: build_request end-to-end (4) — the wired output of
    # message/tool conversion plus an injected inferenceConfig.
    def request_case(name, model, messages, tools, inference_config):
        return {
            "name": name,
            "model": model,
            "messages": messages,
            "tools": tools,
            "inference_config": inference_config,
            "expected": jsonable(build_expected_request(model, messages, tools, inference_config)),
        }

    f["requests"] = [
        request_case("basic", claude, [{"role": "user", "content": "hi"}], None, {"maxTokens": 100}),
        request_case("with_tools", claude, [{"role": "user", "content": "go"}],
                     [tool("read_file", "Read", simple)], {"maxTokens": 512, "temperature": 0.7}),
        request_case("system_and_history", claude, [
            {"role": "system", "content": "Be terse."},
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": "hi there"},
            {"role": "user", "content": "again"},
        ], None, {"maxTokens": 64, "stopSequences": ["END"]}),
        request_case("empty_inference", claude, [{"role": "user", "content": "hi"}], None, {}),
    ]

    return f


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
