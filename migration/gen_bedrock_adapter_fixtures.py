"""Record deterministic AWS Bedrock *adapter* decisions from the pinned Python.

Regenerate with (pinned test python, PYTHONPATH = repo root):
    <test python> migration/gen_bedrock_adapter_fixtures.py

Writes ``migration/fixtures/bedrock_adapter.json``. Rust replays it byte-for-byte
in ``rust/hermes_providers/tests/bedrock_adapter_parity.rs``; the port is
``rust/hermes_providers/src/bedrock_adapter.rs`` (reported for wiring into
``lib.rs`` by the owning agent -- this generator never edits Rust files).

Source of truth: ``agent/bedrock_adapter.py``. This is the DISTINCT pure half
that the already-ported wire codec ``hermes_providers::bedrock`` does NOT
implement: Mantle/OpenAI model-id + endpoint routing, AWS auth/region/guardrail
config decisions from an injected env/config, tool/cache capability gates,
cachePoint + redacted-reasoning self-heal strip decisions, exception predicates,
and discovery/reasoning helpers. The wire codec (message/tool conversion,
request assembly, response normalization, finish-reason map, region-prefix
model-id helpers, guardrail predicate) is deliberately NOT duplicated here.

Every input is a closed injected fact. Impure leaves are replaced with literal
facts by temporarily rebinding the names the adapter resolves at call time:
  * ``_boto3_chain_has_credentials`` -> ``iam_role_available``
  * ``botocore.session.get_session`` -> ``configured_region``
  * ``botocore.exceptions.ClientError`` -> ``is_client_error`` / ``client_error_code``
  * ``_resolve_inference_profile_model_id`` -> ``profile_resolved_model``
  * ``_stale_error_types`` + ``traceback.walk_tb`` -> ``stale_exception_type`` /
    ``stale_traceback_modules``
No real env, fs, clock, network, LLM, boto3 or credential is read. Secret-shaped
values are obvious ``PLACEHOLDER`` strings. Set-derived order is normalized to
sorted where Python uses a set; list order is preserved.

PARTIAL (documented in the Rust module, not faked here): boto3 client caching /
SigV4 signing / control-plane calls / live discovery / probe / InvokeModel
streaming, the full static context-length table (already in ``model_meta.rs``),
and the Claude ``_claude_converse_reasoning`` branch (delegates to the ported
``_thinking_kwargs`` in ``anthropic_adapter.rs``).
"""

from __future__ import annotations

import json
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path
from types import ModuleType, SimpleNamespace
from typing import Any, Iterator
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import bedrock_adapter as ba

OUT = _REPO / "migration" / "fixtures" / "bedrock_adapter.json"

# Exact fact key set for every case. Keep in sync with the Rust `from_value`
# defaults and the freshness allowlist in test_bedrock_adapter_parity.py.
FACT_KEYS = (
    "model_id",
    "region",
    "base_url",
    "env",
    "iam_role_available",
    "configured_region",
    "runtime_region",
    "config",
    "error_text",
    "kwargs",
    "placement",
    "rejected_placements",
    "profile_resolved_model",
    "is_client_error",
    "client_error_code",
    "stale_exception_type",
    "stale_traceback_modules",
    "openai_model_ids",
    "reasoning_config",
    "max_tokens",
    "arn",
    "model_name",
    "provider",
    "input_modalities",
    "output_modalities",
)

EXPECTED_KEYS = (
    "parsed_openai_model",
    "is_openai_bedrock_model",
    "uses_mantle",
    "merged_openai_model_ids",
    "is_anthropic_bedrock_model",
    "mantle_region",
    "mantle_path",
    "is_bedrock_openai_base_url",
    "openai_base_url",
    "runtime_url_region",
    "aws_auth_source",
    "has_aws_credentials",
    "bearer_token",
    "resolved_region",
    "guardrail_config",
    "guardrail_headers",
    "supports_tool_use",
    "supports_prompt_cache",
    "cache_point_allowed",
    "cache_point_placement",
    "strip_cache_points_result",
    "cache_points_stripped",
    "strip_redacted_result",
    "redacted_stripped",
    "cache_point_retry",
    "redacted_retry",
    "streaming_access_denied",
    "stale_connection_error",
    "provider_from_arn",
    "model_entry",
    "nova_fields",
    "nova_inference",
)


def _defaults() -> dict[str, Any]:
    return {
        "model_id": "",
        "region": "",
        "base_url": "",
        "env": {},
        "iam_role_available": False,
        "configured_region": None,
        "runtime_region": "",
        "config": {},
        "error_text": "",
        "kwargs": {},
        "placement": "",
        "rejected_placements": [],
        "profile_resolved_model": None,
        "is_client_error": False,
        "client_error_code": "",
        "stale_exception_type": "",
        "stale_traceback_modules": [],
        "openai_model_ids": [],
        "reasoning_config": {},
        "max_tokens": None,
        "arn": "",
        "model_name": "",
        "provider": "",
        "input_modalities": [],
        "output_modalities": [],
    }


def _facts(name: str, **overrides: Any) -> dict[str, Any]:
    """Build one closed fact record: every key present, Python defaults applied."""
    defaults = _defaults()
    unknown = set(overrides) - set(defaults)
    if unknown:
        raise AssertionError(f"unknown fact keys in {name}: {sorted(unknown)}")
    defaults.update(overrides)
    return {"name": name, "facts": defaults}


_CACHE_TOOL_KWARGS = {
    "modelId": "m-tool",
    "toolConfig": {"tools": [{"cachePoint": {"type": "default"}}]},
}
_CACHE_SYSTEM_KWARGS = {
    "modelId": "m-sys",
    "system": [{"text": "s"}, {"cachePoint": {"type": "default"}}],
}
_REDACTED_KWARGS = {
    "modelId": "m-redacted",
    "messages": [
        {"role": "user", "content": [{"reasoningContent": {"redactedContent": "PLACEHOLDER-B64"}}]},
        {"role": "assistant", "content": [{"text": "ok"}]},
    ],
}


# 25 deterministic cases covering every decision core.
CASES: list[dict[str, Any]] = [
    _facts("mantle-profile-model", model_id="us.openai.gpt-5.4"),
    _facts("mantle-bare-model", model_id="openai.gpt-5.4"),
    _facts("merged-models", openai_model_ids=["us.OpenAI.GPT-5.4", "keep"]),
    _facts("anthropic-bedrock-model", model_id="us.anthropic.claude-3-5-sonnet"),
    _facts(
        "mantle-url-ok",
        base_url="https://bedrock-mantle.us-east-1.api.aws/openai/v1/",
        region="us-west-2",
    ),
    _facts("runtime-url-region", base_url="https://bedrock-runtime.eu-central-1.amazonaws.com"),
    _facts(
        "auth-bearer",
        env={"AWS_BEARER_TOKEN_BEDROCK": "  PLACEHOLDER-TOKEN  "},
    ),
    _facts(
        "auth-keypair-incomplete",
        env={"AWS_ACCESS_KEY_ID": "PLACEHOLDER-ID", "AWS_SECRET_ACCESS_KEY": "  "},
    ),
    _facts("auth-iam-role", env={}, iam_role_available=True),
    _facts(
        "region-explicit",
        env={"AWS_REGION": "  eu-central-1  ", "AWS_DEFAULT_REGION": "us-east-1"},
    ),
    _facts("region-configured", env={}, configured_region="eu-west-1"),
    _facts(
        "guardrail-config-full",
        config={"bedrock": {"guardrail": {
            "guardrail_identifier": "gr-1", "guardrail_version": "2", "trace": "ENABLED",
        }}},
    ),
    _facts("capability-claude", model_id="anthropic.claude-3-5-sonnet"),
    _facts("capability-non-tool", model_id="stability.sd3"),
    _facts(
        "profile-arn-cache",
        model_id="arn:aws:bedrock:us-east-1:123:application-inference-profile/abc",
        profile_resolved_model="anthropic.claude-3",
    ),
    _facts(
        "cache-point-tools",
        error_text="#/toolConfig/tools/0: extraneous key [cachePoint] is not permitted",
        kwargs=_CACHE_TOOL_KWARGS,
        placement="tools",
        rejected_placements=["system"],
    ),
    _facts(
        "cache-point-system",
        error_text="#/system/1: cachePoint not permitted",
        kwargs=_CACHE_SYSTEM_KWARGS,
        placement="system",
    ),
    _facts(
        "cache-point-none",
        error_text="some unrelated validation error",
        kwargs={"modelId": "m-plain", "messages": [{"role": "user", "content": [{"text": "x"}]}]},
        placement="messages",
    ),
    _facts(
        "redacted-reasoning",
        error_text="ValidationException: redacted content is sealed",
        kwargs=_REDACTED_KWARGS,
    ),
    _facts(
        "streaming-denied-code",
        error_text="denied InvokeModelWithResponseStream for this principal",
        is_client_error=True,
        client_error_code="AccessDeniedException",
    ),
    _facts(
        "streaming-denied-msg",
        error_text="not authorized to perform bedrock:InvokeModelWithResponseStream",
    ),
    _facts(
        "stale-connection",
        error_text="pool is closed",
        stale_exception_type="ProtocolError",
    ),
    _facts(
        "discovery-helpers",
        arn="arn:aws:bedrock:us-east-1:123:foundation-model/anthropic.claude-v2",
        model_name="  Claude v2  ",
        provider="anthropic",
        input_modalities=["TEXT"],
        output_modalities=["TEXT"],
    ),
    _facts(
        "nova-high-effort",
        model_id="amazon.nova-2-lite",
        reasoning_config={"effort": "high"},
        max_tokens=100,
    ),
    _facts(
        "nova-medium-effort",
        model_id="amazon.nova-2-lite",
        reasoning_config={"effort": "medium"},
        max_tokens=100,
    ),
]


def _fake_botocore(configured_region: str, is_client_error: bool, code: str) -> tuple:
    """In-memory botocore stand-ins so no real boto3/urllib3 is imported."""
    root = ModuleType("botocore")

    session_mod = ModuleType("botocore.session")

    class _Session:
        def get_config_variable(self, name: str) -> str:
            return configured_region

    session_mod.get_session = lambda: _Session()  # type: ignore[attr-defined]
    root.session = session_mod

    exceptions_mod = ModuleType("botocore.exceptions")

    class ClientError(Exception):
        def __init__(self, message: str, response: dict | None = None) -> None:
            super().__init__(message)
            self.response = response or {}

    exceptions_mod.ClientError = ClientError  # type: ignore[attr-defined]
    root.exceptions = exceptions_mod
    return root, session_mod, exceptions_mod, ClientError


@contextmanager
def _injected(facts: dict[str, Any]) -> Iterator[dict[str, Any]]:
    """Rebind every impure leaf to the recorded literal facts."""
    botocore, session_mod, exceptions_mod, client_error_cls = _fake_botocore(
        facts["configured_region"] or "us-east-1",
        facts["is_client_error"],
        facts["client_error_code"],
    )
    stale_names = ("ConnectionError", "HTTPClientError", "ProtocolError", "NewConnectionError")
    stale_type = facts["stale_exception_type"]
    stale_cls = type(stale_type, (Exception,), {}) if stale_type in stale_names else None
    stale_types = (stale_cls,) if stale_cls is not None else ()
    if stale_type == "AssertionError":
        stale_exc: BaseException = AssertionError(facts["error_text"])
    elif stale_cls is not None:
        stale_exc = stale_cls(facts["error_text"])
    else:
        stale_exc = ValueError(facts["error_text"])

    frames = [
        (SimpleNamespace(f_globals={"__name__": module}), 0)
        for module in facts["stale_traceback_modules"]
    ]
    if facts["is_client_error"]:
        stream_exc: BaseException = client_error_cls(
            facts["error_text"], {"Error": {"Code": facts["client_error_code"]}}
        )
    else:
        stream_exc = Exception(facts["error_text"])

    with ExitStack() as stack:
        stack.enter_context(patch.dict(sys.modules, {
            "botocore": botocore,
            "botocore.session": session_mod,
            "botocore.exceptions": exceptions_mod,
        }))
        stack.enter_context(patch.object(
            ba, "_boto3_chain_has_credentials", return_value=facts["iam_role_available"]
        ))
        stack.enter_context(patch.object(
            ba, "_resolve_inference_profile_model_id", return_value=facts["profile_resolved_model"]
        ))
        stack.enter_context(patch.object(
            ba, "_stale_error_types", return_value=stale_types
        ))
        stack.enter_context(patch.object(ba.traceback, "walk_tb", return_value=frames))
        stack.enter_context(patch.object(ba, "_CACHE_POINT_REJECTIONS", {
            facts["model_id"].lower(): set(facts["rejected_placements"]),
        }))
        stack.enter_context(patch.object(
            ba, "resolve_bedrock_runtime_region", return_value=facts["runtime_region"]
        ))
        yield {
            "stream_exc": stream_exc,
            "stale_exc": stale_exc,
            "cache_exc": Exception(facts["error_text"]),
        }


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute every output through the REAL helpers with injected facts."""
    with _injected(facts) as injected:
        model = facts["model_id"]
        env = facts["env"]
        parsed = ba.parse_bedrock_openai_model_id(model)
        parsed_wire = None if parsed is None else {"bare_id": parsed[0], "prefix": parsed[1]}
        auth_source = ba.resolve_aws_auth_env_var(env, instance_metadata=False)
        # Cache-point state is injected; evaluate `allowed` BEFORE the recovery
        # helper records a new verdict into the patched dict.
        allowed = ba.cache_point_allowed(model, facts["placement"])
        # Python signal: the SAME object is returned when nothing was stripped.
        kwargs_arg = dict(facts["kwargs"])
        stripped = ba.strip_cache_points(kwargs_arg, facts["placement"])
        redacted_arg = dict(facts["kwargs"])
        redacted = ba.strip_redacted_reasoning(redacted_arg)
        nova_fields, nova_inference = ba._nova_converse_reasoning(
            model, facts["reasoning_config"], facts["max_tokens"]
        )
        entry = ba._model_entry(
            model, facts["model_name"], facts["provider"],
            facts["input_modalities"], facts["output_modalities"],
        )
        result = {
            "parsed_openai_model": parsed_wire,
            "is_openai_bedrock_model": parsed is not None,
            "uses_mantle": parsed is not None and not parsed[1],
            "merged_openai_model_ids": ba.merge_bedrock_openai_model_ids(facts["openai_model_ids"]),
            "is_anthropic_bedrock_model": ba.is_anthropic_bedrock_model(model),
            "mantle_region": ba.bedrock_openai_region_from_base_url(facts["base_url"]),
            "mantle_path": ba._mantle_url_parts(facts["base_url"])[1],
            "is_bedrock_openai_base_url": ba.is_bedrock_openai_base_url(facts["base_url"]),
            "openai_base_url": ba.bedrock_openai_base_url(facts["region"]),
            "runtime_url_region": ba.bedrock_region_from_runtime_url(facts["base_url"]),
            "aws_auth_source": auth_source,
            "has_aws_credentials": auth_source is not None,
            "bearer_token": ba.resolve_bedrock_bearer_token(env),
            "resolved_region": ba.resolve_bedrock_region(env),
            "guardrail_config": ba.bedrock_guardrail_config(facts["config"]),
            "guardrail_headers": ba.bedrock_guardrail_headers(facts["config"]),
            "supports_tool_use": ba._model_supports_tool_use(model),
            "supports_prompt_cache": ba._model_supports_prompt_cache(model),
            "cache_point_allowed": allowed,
            "cache_point_placement": ba.cache_point_rejection_placement(injected["cache_exc"]),
            "strip_cache_points_result": stripped,
            "cache_points_stripped": stripped is not kwargs_arg,
            "strip_redacted_result": redacted,
            "redacted_stripped": redacted is not redacted_arg,
            "cache_point_retry": ba.recover_from_cache_point_rejection(
                injected["cache_exc"], dict(facts["kwargs"])
            ),
            "redacted_retry": ba.recover_from_redacted_reasoning_rejection(
                injected["cache_exc"], dict(facts["kwargs"])
            ),
            "streaming_access_denied": ba.is_streaming_access_denied_error(injected["stream_exc"]),
            "stale_connection_error": ba.is_stale_connection_error(injected["stale_exc"]),
            "provider_from_arn": ba._extract_provider_from_arn(facts["arn"]),
            "model_entry": entry,
            "nova_fields": nova_fields,
            "nova_inference": nova_inference,
        }
    assert tuple(result) == EXPECTED_KEYS
    return result


def _verify_python_contract() -> None:
    """Pin real helper semantics; a source change must fail the guard."""
    assert ba.parse_bedrock_openai_model_id("us.openai.gpt-5.4") == ("openai.gpt-5.4", "us")
    assert ba.parse_bedrock_openai_model_id("openai.gpt-5.4") == ("openai.gpt-5.4", "")
    assert ba.parse_bedrock_openai_model_id("anthropic.claude-3") is None
    assert ba.bedrock_openai_uses_mantle("us.openai.gpt-5.4") is False
    assert ba.bedrock_openai_uses_mantle("openai.gpt-5.4") is True
    assert ba.is_anthropic_bedrock_model("us.anthropic.claude-3") is True
    assert ba.is_anthropic_bedrock_model("openai.gpt-5.4") is False
    assert ba._mantle_url_parts("https://bedrock-mantle.us-east-1.api.aws/openai/v1/") == (
        "us-east-1", "/openai/v1"
    )
    assert ba.bedrock_region_from_runtime_url("https://bedrock-runtime.ap-south-1.amazonaws.com") == "ap-south-1"
    assert ba.cache_point_rejection_placement(Exception("#/toolConfig/tools/0: extraneous key [cachePoint]")) == "tools"
    assert ba.cache_point_rejection_placement(Exception("#/system: cachePoint not permitted")) == "system"
    assert ba.cache_point_rejection_placement(Exception("unrelated")) is None
    assert ba._extract_provider_from_arn("arn:aws:bedrock:us-east-1:1:foundation-model/anthropic.claude-v2") == "anthropic"
    assert ba._nova_converse_reasoning("amazon.nova-2-lite", {"effort": "high"}, 10) == (
        {"reasoningConfig": {"type": "enabled", "maxReasoningEffort": "high"}},
        {"temperature": None, "topP": None, "maxTokens": None},
    )


def build_cases() -> list[dict[str, Any]]:
    """Rebuild the whole deterministic fixture from the pinned Python."""
    return [{**case, "expected": _expected(case["facts"])} for case in CASES]


def main() -> None:
    _verify_python_contract()
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases, {OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
