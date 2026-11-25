"""Record deterministic Anthropic *adapter* decisions from the pinned Python.

Source of truth: ``agent/anthropic_adapter.py`` (all 40 real top-level ``def``s;
the four nested ``to_wire`` / ``__init__`` / ``__getattr__`` / ``__iter__`` defs
are not separate helpers). This generator records the genuinely pure decision
cores only, with EVERY impure input injected, so each case is a closed
injected-fact record the Rust port can evaluate without env, config, clock,
filesystem, subprocess, SDK, network or credentials.

Real Python helpers actually driven here (no invented API):

* ``_is_claude_model``, ``_model_matches``, ``_get_anthropic_max_output``,
  ``_resolve_positive_anthropic_max_tokens``,
  ``_resolve_anthropic_messages_max_tokens``, ``_supports_adaptive_thinking``,
  ``_supports_xhigh_effort``, ``_accepts_thinking_disable``,
  ``_is_pre_thinking_haiku``, ``_forbids_sampling_params``,
  ``_supports_fast_mode`` -- model/capability decisions.
* ``_apply_oauth_prose_aliases``, ``_normalize_to_mcp_wire``,
  ``_oauth_wire_namer`` (its ``to_wire``), ``_apply_claude_code_identity`` --
  OAuth wire-name/prose transforms (the Python in-place mutation is captured
  as a returned triple).
* ``_common_betas_for_base_url``, ``_beta_header``, ``_attribution_headers``,
  ``_client_timeout``, ``_base_client_kwargs``, ``_auth_style`` and the header
  decision core of ``_new_sdk_client`` (SDK construction replaced by a fake).
* ``_thinking_kwargs``, ``sanitize_anthropic_kwargs`` and
  ``buffer_anthropic_tool_input`` decision cores, ``_is_stream_unavailable_error``.

Deliberately NOT recorded (side-effect-only or already ported): see the PARTIAL
table in ``rust/hermes_providers/src/anthropic_adapter.rs``. In particular the
wire codec in ``rust/hermes_providers/src/anthropic.rs`` is NOT duplicated.

Endpoint predicates, the fast-mode catalog, the version stamp, the Claude
version parser and the Bedrock streaming-error predicate are injected as
literal booleans/objects by temporarily rebinding the names the adapter looks
up at call time. All secret-shaped values are obvious placeholders.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_anthropic_adapter_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import contextmanager
from copy import deepcopy
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Iterator
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import anthropic_adapter as aa
from agent import anthropic_thinking_policy as tp
from agent import model_metadata as mm
from agent import bedrock_adapter as bedrock

OUT = _REPO / "migration" / "fixtures" / "anthropic_adapter.json"

# Fact keys recorded for every case. Keep in sync with the Rust `from_value`
# defaults and the freshness allowlist in test_anthropic_adapter_parity.py.
FACT_KEYS = (
    "model",
    "requested_max_tokens",
    "claude_version",
    "prose_text",
    "base_url",
    "drop_context_1m_beta",
    "timeout",
    "version_base",
    "api_key",
    "credential_field",
    "client_headers",
    "route_base_url",
    "custom_extra_headers",
    "anthropic_tools",
    "anthropic_messages",
    "wire_name_inputs",
    "system",
    "reasoning_config",
    "api_kwargs",
    "stream_error_text",
    "is_oauth",
    "model_is_kimi_family",
    "base_url_needs_context_1m_beta",
    "is_minimax_anthropic_endpoint",
    "is_azure_anthropic_endpoint",
    "is_kimi_coding_endpoint",
    "requires_bearer_auth",
    "is_third_party_anthropic_endpoint",
    "is_oauth_token",
    "fast_mode_supported",
    "bedrock_streaming_access_denied",
)

EXPECTED_KEYS = (
    "is_claude_model",
    "model_output_limit",
    "positive_max_tokens",
    "resolved_max_tokens",
    "max_tokens_error",
    "supports_adaptive_thinking",
    "supports_xhigh_effort",
    "accepts_thinking_disable",
    "is_pre_thinking_haiku",
    "forbids_sampling_params",
    "supports_fast_mode",
    "oauth_prose_text",
    "common_betas",
    "beta_header",
    "attribution_headers",
    "client_timeout",
    "base_client_kwargs",
    "auth_style",
    "sdk_headers",
    "wire_names",
    "claude_code_identity",
    "thinking_kwargs",
    "sanitized_kwargs",
    "leaked_kwargs",
    "buffered_kwargs",
    "stream_unavailable",
)

INJECTED_PREDICATES = {
    "_model_name_is_kimi_family": "model_is_kimi_family",
    "_base_url_needs_context_1m_beta": "base_url_needs_context_1m_beta",
    "_is_minimax_anthropic_endpoint": "is_minimax_anthropic_endpoint",
    "_is_azure_anthropic_endpoint": "is_azure_anthropic_endpoint",
    "_is_kimi_coding_endpoint": "is_kimi_coding_endpoint",
    "_requires_bearer_auth": "requires_bearer_auth",
    "_is_third_party_anthropic_endpoint": "is_third_party_anthropic_endpoint",
    "_is_oauth_token": "is_oauth_token",
}


def _defaults() -> dict[str, Any]:
    return {
        "model": "claude-opus-4-6",
        "requested_max_tokens": None,
        "claude_version": None,
        "prose_text": "Use session_search, not session_search_tool; see hermes-agent docs.",
        "base_url": None,
        "drop_context_1m_beta": False,
        "timeout": None,
        "version_base": "0.9.9",
        "api_key": "PLACEHOLDER-KEY",
        "credential_field": "none",
        "client_headers": {},
        "route_base_url": None,
        "custom_extra_headers": {},
        "anthropic_tools": [],
        "anthropic_messages": [],
        "wire_name_inputs": [],
        "system": None,
        "reasoning_config": {},
        "api_kwargs": {},
        "stream_error_text": "",
        "is_oauth": False,
        "model_is_kimi_family": False,
        "base_url_needs_context_1m_beta": False,
        "is_minimax_anthropic_endpoint": False,
        "is_azure_anthropic_endpoint": False,
        "is_kimi_coding_endpoint": False,
        "requires_bearer_auth": False,
        "is_third_party_anthropic_endpoint": False,
        "is_oauth_token": False,
        "fast_mode_supported": False,
        "bedrock_streaming_access_denied": False,
    }


def _version_fact(model: str) -> dict[str, Any] | None:
    parsed = tp.claude_family_version(model)
    if parsed is None:
        return None
    family, (major, minor) = parsed
    return {"family": family, "major": major, "minor": minor}


def _facts(name: str, **overrides: Any) -> dict[str, Any]:
    """Build one closed fact record: every key present, defaults injected."""
    defaults = _defaults()
    unknown = set(overrides) - set(defaults)
    if unknown:
        raise AssertionError(f"unknown fact keys in {name}: {sorted(unknown)}")
    defaults.update(overrides)
    # The version parser is already ported in Rust (`anthropic_thinking_policy`);
    # record its result so the adapter port stays a decision over injected facts.
    if "claude_version" not in overrides:
        defaults["claude_version"] = _version_fact(defaults["model"])
    return {"name": name, "facts": defaults}


_TYPED_TOOL = {"name": "session_search", "description": "search a session", "input_schema": {}}


# --- deterministic cases ------------------------------------------------------
# 25 cases grouped by the decision core they primarily exercise; every case
# records all 26 outputs so the Rust `evaluate` is replayed byte-for-byte.
CASES: list[dict[str, Any]] = [
    # Model / token decisions (8).
    _facts("opus-4-6-default-max", credential_field="api_key"),
    _facts("opus-4-6-positive-int-max", requested_max_tokens=4096),
    _facts("opus-4-6-float-truncates", requested_max_tokens=2048.9),
    _facts("opus-4-6-zero-falls-back", requested_max_tokens=0),
    _facts("opus-4-6-negative-falls-back", requested_max_tokens=-1),
    _facts("opus-4-6-fraction-falls-back", requested_max_tokens=0.5),
    _facts("opus-4-6-string-falls-back", requested_max_tokens="8192"),
    _facts("opus-4-6-bool-falls-back", requested_max_tokens=True),
    # Thinking / capability decisions (6).
    _facts("haiku-4-5-pre-thinking", model="claude-haiku-4-5", reasoning_config={"enabled": True, "effort": "high"}),
    _facts("sonnet-5-5-between-tools-off", model="claude-sonnet-5-5", reasoning_config={"enabled": False}),
    _facts("opus-4-6-thinking-disabled", reasoning_config={"enabled": False}),
    _facts("fable-mandatory-thinking-off", model="claude-fable-5-2", reasoning_config={"enabled": False}),
    _facts("opus-4-6-xhigh-downgrades", reasoning_config={"enabled": True, "effort": "xhigh"}),
    _facts("unknown-claude-adaptive-max-effort", model="claude-future-9", reasoning_config={"enabled": True, "effort": "ultra"}),
    # Beta headers / client construction / auth style (5).
    _facts(
        "minimax-betas-filtered",
        base_url="https://api.minimax.io/anthropic/v1/",
        is_minimax_anthropic_endpoint=True,
        base_url_needs_context_1m_beta=True,
        requires_bearer_auth=True,
        api_key="PLACEHOLDER-OAT",
        is_oauth_token=True,
    ),
    _facts(
        "azure-v1-stripped-default-query",
        base_url="https://example.openai.azure.com/anthropic/v1/",
        is_azure_anthropic_endpoint=True,
        timeout=12.5,
    ),
    _facts(
        "kimi-coding-auth-style",
        base_url="https://api.kimi.com/coding/v1",
        is_kimi_coding_endpoint=True,
        client_headers={"HTTP-Referer": "https://hermes-agent.nousresearch.com"},
    ),
    _facts(
        "oauth-token-style",
        base_url="https://api.anthropic.com",
        is_oauth_token=True,
        credential_field="auth_token",
        client_headers={"anthropic-beta": "claude-code-20250219"},
    ),
    _facts(
        "third-party-key-wins-over-oauth-shape",
        base_url="https://relay.example.test/v1",
        is_third_party_anthropic_endpoint=True,
        is_oauth_token=True,
        api_key="PLACEHOLDER-OAT",
    ),
    # OAuth identity, boundary guards, stream fallback (3).
    _facts(
        "oauth-identity-rewrites",
        is_oauth=True,
        system="Hermes Agent by Nous Research uses session_search at hermes-agent.",
        anthropic_tools=[_TYPED_TOOL, {"name": "mcp_server_thing", "description": "memory of session_search"}, {"name": "memory"}],
        anthropic_messages=[
            {"role": "assistant", "content": [{"type": "tool_use", "id": "x", "name": "session_search", "input": {}}]}
        ],
        wire_name_inputs=["session_search", "memory", "mcp_server_thing", "mcp__already", "plain_tool"],
        custom_extra_headers={"X-Custom": "PLACEHOLDER-EXTRA"},
        reasoning_config={"enabled": True},
    ),
    _facts(
        "sanitize-and-buffer",
        base_url="https://api.anthropic.com",
        api_kwargs={
            "model": "claude-opus-4-6",
            "instructions": "leak",
            "input": [1],
            "store": True,
            "parallel_tool_calls": False,
            "tools": [{"name": "read_file"}, {"name": "write_file"}],
        },
    ),
    _facts("stream-unavailable-bedrock", stream_error_text="InvokeModelWithResponseStream access denied", bedrock_streaming_access_denied=True),
    # Edge coverage: fast mode, dropped 1M beta, plain stream-unavailable text (3).
    _facts(
        "fast-mode-native",
        base_url="https://api.anthropic.com",
        fast_mode_supported=True,
        model="claude-opus-4-8",
        credential_field="api_key",
        reasoning_config={"enabled": True, "effort": "high"},
    ),
    _facts(
        "context-1m-beta-dropped",
        base_url="https://example.openai.azure.com/anthropic",
        base_url_needs_context_1m_beta=True,
        drop_context_1m_beta=True,
    ),
    _facts("stream-not-supported-plain", stream_error_text="This gateway says STREAM is NOT SUPPORTED"),
]


class _Omit:
    """Sentinel shape for the SDK's Omit() default header (JSON: '<OMIT>')."""

    def __repr__(self) -> str:
        return "<OMIT>"


@contextmanager
def _injected_predicates(facts: dict[str, Any]) -> Iterator[None]:
    """Rebind imported predicates/catalogs to the recorded boolean facts."""
    originals: dict[tuple[Any, str], Any] = []
    targets = [
        (aa, name, key) for name, key in INJECTED_PREDICATES.items()
    ] + [
        (mm, "is_anthropic_fast_mode_model", "fast_mode_supported"),
        (bedrock, "is_streaming_access_denied_error", "bedrock_streaming_access_denied"),
    ]
    try:
        for module, name, key in targets:
            originals.append((module, name, getattr(module, name)))
            value = facts[key]
            setattr(module, name, lambda *args, _v=value, **kwargs: _v)
        with patch.object(aa, "get_version_info", return_value=SimpleNamespace(base_version=facts["version_base"])):
            yield
    finally:
        for module, name, original in originals:
            setattr(module, name, original)


def _sdk_headers(facts: dict[str, Any], client_kwargs: dict[str, Any]) -> dict[str, Any]:
    """Capture ``_new_sdk_client``'s header decision with a fake SDK."""
    sdk = SimpleNamespace(Omit=_Omit, Anthropic=lambda **kwargs: kwargs)
    kwargs = dict(client_kwargs)
    if facts["credential_field"] in ("api_key", "auth_token"):
        kwargs[facts["credential_field"]] = "PLACEHOLDER-KEY"
    with patch.object(aa, "_custom_provider_extra_headers", return_value=dict(facts["custom_extra_headers"])):
        out = aa._new_sdk_client(sdk, kwargs, dict(facts["client_headers"]), route=facts["route_base_url"])
    default_headers = out.get("default_headers", {})
    return {
        "omitted": sorted(k for k, v in default_headers.items() if isinstance(v, _Omit)),
        "default_headers": {k: ("<OMIT>" if isinstance(v, _Omit) else v) for k, v in default_headers.items()},
    }


def _identity(facts: dict[str, Any]) -> dict[str, Any]:
    """Capture ``_apply_claude_code_identity`` as a returned pure triple."""
    system = deepcopy(facts["system"])
    tools = deepcopy(facts["anthropic_tools"])
    messages = deepcopy(facts["anthropic_messages"])
    to_wire = aa._oauth_wire_namer(tools)
    if facts["is_oauth"]:
        new_system = aa._apply_claude_code_identity(system, tools, messages, to_wire)
    else:
        new_system = system
    names = [
        block["name"]
        for msg in messages
        for block in (msg.get("content") if isinstance(msg.get("content"), list) else [])
        if isinstance(block, dict) and block.get("type") == "tool_use" and "name" in block
    ]
    return {"system": new_system, "tools": tools, "tool_use_names": names}


def _sanitize(facts: dict[str, Any]) -> tuple[Any, list[str]]:
    kwargs = deepcopy(facts["api_kwargs"])
    before = set(kwargs) if isinstance(kwargs, dict) else set()
    result = aa.sanitize_anthropic_kwargs(kwargs)
    return result, sorted(before - (set(result) if isinstance(result, dict) else set()))


def _buffer(facts: dict[str, Any]) -> Any:
    kwargs = deepcopy(facts["api_kwargs"])
    aa.buffer_anthropic_tool_input(kwargs, facts["base_url"])
    return kwargs


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute every output through the REAL helpers with injected facts."""
    with _injected_predicates(facts):
        model = facts["model"]
        requested = facts["requested_max_tokens"]
        is_claude = aa._is_claude_model(model)
        limit = aa._get_anthropic_max_output(model)
        positive = aa._resolve_positive_anthropic_max_tokens(requested)
        try:
            resolved = aa._resolve_anthropic_messages_max_tokens(requested, model)
            error = None
        except ValueError as exc:
            resolved, error = None, str(exc)
        betas = aa._common_betas_for_base_url(
            facts["base_url"], drop_context_1m_beta=facts["drop_context_1m_beta"]
        )
        timeout = aa._client_timeout(facts["timeout"])
        normalized, client_kwargs = aa._base_client_kwargs(facts["base_url"], facts["timeout"])
        to_wire = aa._oauth_wire_namer(facts["anthropic_tools"])
        wire_names = [to_wire(name) for name in facts["wire_name_inputs"]]
        thinking = aa._thinking_kwargs(
            facts["reasoning_config"], model, resolved if resolved is not None else limit
        )
        sanitized, leaked = _sanitize(facts)
        buffered = _buffer(facts)
        stream_unavailable = aa._is_stream_unavailable_error(Exception(facts["stream_error_text"]))
        result = {
            "is_claude_model": is_claude,
            "model_output_limit": limit,
            "positive_max_tokens": positive,
            "resolved_max_tokens": resolved,
            "max_tokens_error": error,
            "supports_adaptive_thinking": aa._supports_adaptive_thinking(model),
            "supports_xhigh_effort": aa._supports_xhigh_effort(model),
            "accepts_thinking_disable": aa._accepts_thinking_disable(model),
            "is_pre_thinking_haiku": aa._is_pre_thinking_haiku(model),
            "forbids_sampling_params": aa._forbids_sampling_params(model),
            "supports_fast_mode": aa._supports_fast_mode(model),
            "oauth_prose_text": aa._apply_oauth_prose_aliases(facts["prose_text"]),
            "common_betas": betas,
            "beta_header": aa._beta_header(betas),
            "attribution_headers": aa._attribution_headers(),
            "client_timeout": {"read_seconds": timeout.read, "connect_seconds": timeout.connect},
            "base_client_kwargs": {
                "timeout": {"read_seconds": timeout.read, "connect_seconds": timeout.connect},
                **{k: v for k, v in client_kwargs.items() if k != "timeout"},
            },
            "auth_style": aa._auth_style(facts["api_key"], facts["base_url"], normalized),
            "sdk_headers": _sdk_headers(facts, client_kwargs),
            "wire_names": wire_names,
            "claude_code_identity": _identity(facts),
            "thinking_kwargs": thinking,
            "sanitized_kwargs": sanitized,
            "leaked_kwargs": leaked,
            "buffered_kwargs": buffered,
            "stream_unavailable": stream_unavailable,
        }
    assert tuple(result) == EXPECTED_KEYS
    return result


def build_cases() -> list[dict[str, Any]]:
    """Rebuild the whole deterministic fixture from the pinned Python."""
    return [{**case, "expected": _expected(case["facts"])} for case in CASES]


def _verify_python_contract() -> None:
    """Pin the real helpers' semantics (a source change must fail the guard)."""
    assert aa._is_claude_model("CLAUDE-opus-4-6") is True
    assert aa._is_claude_model("gpt-4o") is False
    assert aa._model_matches("Claude-Opus-4-6", ("claude-opus-4-6",)) is True
    assert aa._get_anthropic_max_output("claude-opus-4.6") == 128_000
    assert aa._get_anthropic_max_output("qwen3.5-plus") == 65_536
    assert aa._get_anthropic_max_output("totally-unknown") == 128_000
    assert aa._resolve_positive_anthropic_max_tokens(True) is None
    assert aa._resolve_positive_anthropic_max_tokens(0.5) is None
    assert aa._resolve_positive_anthropic_max_tokens(7.9) == 7
    assert aa._resolve_positive_anthropic_max_tokens("7") is None
    assert aa._normalize_to_mcp_wire("mcp_server_tool") == "mcp__server_tool"
    assert aa._normalize_to_mcp_wire("mcp__already") == "mcp__already"
    assert aa._normalize_to_mcp_wire("plain") == "mcp__plain"
    assert aa._beta_header([]) == {}
    assert aa._beta_header(["a", "b"]) == {"anthropic-beta": "a,b"}
    assert aa._apply_oauth_prose_aliases("session_search_tool session_search") == "session_search_tool chat_history_lookup"
    assert set(aa._RESPONSES_ONLY_KWARGS) == {"instructions", "input", "store", "parallel_tool_calls"}
    assert set(aa._OAUTH_TOOL_NAME_ALIASES) == {"session_search", "memory"}
    assert aa._CLAUDE_CODE_SYSTEM_PREFIX.startswith("You are Claude Code")
    assert set(aa._COMMON_BETAS) == {"interleaved-thinking-2025-05-14", "fine-grained-tool-streaming-2025-05-14"}


def main() -> None:
    _verify_python_contract()
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
