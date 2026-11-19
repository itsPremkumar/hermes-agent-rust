"""Record Codex endpoint/backend-quirk fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_codex_quirks_fixtures.py

Writes migration/fixtures/codex_quirks.json. Rust `hermes_providers::codex`
replays these in `rust/hermes_providers/tests/codex_quirks_parity.rs`.

Source of truth (no network, no credentials, no SDK client construction):
  - agent/transports/codex.py module-level predicates (_OPENAI_RESPONSES_HOSTS,
    _is_opencode_responses_backend, _is_perplexity_responses_backend,
    _reserves_tool_search, _is_openai_api_origin, _is_official_openai_responses_route,
    _sanitize_astra_request_kwargs)
  - agent/reasoning_effort.py (EFFORT_LADDER, XAI_GROK46_EFFORTS, XAI_LEGACY_EFFORTS,
    CODEX_ASTRA_EFFORTS, clamp_effort, is_astra_model)
  - agent/model_metadata.py (is_grok_46_family) and agent/codex_headers.py
    (is_official_codex_base_url); utils/urls.py base_url_hostname
  - hermes_cli/models.py opencode_provider_family

Every function is recorded with its facts INJECTED (provider id, base URL,
resolved web-search backend) — the Python reads none of config/env for these
inputs, and the Rust port reads nothing either.

Known PARTIAL slices (recorded here, not replayed in Rust):
  - the xAI/OpenAI tool-name aliasing machinery (`_alias_wire_tools`) and the
    web-search registry resolution chain (a runtime registry probe; the Rust
    port takes the resolved provider/backend as an argument);
  - the exception-driven fail-closed branch of `_xai_prefers_native_web_search`
    (a pure decision cannot raise; Rust always takes the resolution path);
  - SHA-256-backed pieces elsewhere in the transport (call-id clamp, prompt
    cache key) — unchanged PARTIALs of the F3 codec ledger.
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.codex_headers import is_official_codex_base_url
from agent.model_metadata import is_grok_46_family
from agent.reasoning_effort import (
    CODEX_ASTRA_EFFORTS,
    EFFORT_LADDER,
    XAI_GROK46_EFFORTS,
    XAI_LEGACY_EFFORTS,
    clamp_effort,
    is_astra_model,
)
from agent.transports.codex import (
    _OPENAI_RESPONSES_HOSTS,
    _is_official_openai_responses_route,
    _is_openai_api_origin,
    _is_opencode_responses_backend,
    _is_perplexity_responses_backend,
    _reserves_tool_search,
    _sanitize_astra_request_kwargs,
    _xai_prefers_native_web_search,
)
from utils.urls import base_url_hostname

OUT = Path(__file__).resolve().parent / "fixtures" / "codex_quirks.json"


def _xai_supported_efforts(model: str) -> list[str]:
    """The xAI branch of `_resolve_reasoning` (agent/transports/codex.py ~319):
    Grok 4.6 accepts xhigh; older Grok tops out at high."""
    return list(XAI_GROK46_EFFORTS if is_grok_46_family(model) else XAI_LEGACY_EFFORTS)


def xai_prefers_native_web_search(active_provider, legacy_backend) -> bool:
    """The pure decision of `_xai_prefers_native_web_search` with the two
    resolution facts injected: the web-search registry's active provider name
    (None = no provider resolved) and the legacy `_get_search_backend()` value.
    The Python `except Exception: return True` fail-closed branch is runtime
    scaffolding around these two reads, not part of the decision."""
    if active_provider is not None:
        return getattr(active_provider, "name", None) == "xai"
    return (legacy_backend or "").strip().lower() == "xai"


def collect() -> dict:
    f: dict = {
        "scope_notes": (
            "endpoint/backend predicates + effort clamping with injected facts; "
            "see generator docstring for PARTIAL list"
        ),
    }

    # 1. utils.urls.base_url_hostname — the host extractor every predicate shares.
    f["hostnames"] = [
        {"input": url, "expected": base_url_hostname(url)}
        for url in (
            "https://api.openai.com/v1",
            "https://API.OpenAI.COM/v1",
            "https://api.openai.com.example/v1",
            "https://proxy.test/api.openai.com/v1",
            "api.openai.com",
            "https://user@api.openai.com:8443/v1",
            "https://api.openai.com./v1",
            "",
            "   https://opencode.ai/zen/v1  ",
            "https://[::1]:8080/v1",
            "https://us.api.openai.com/v1",
            "https://opencode.ai/zen/go/v1",
            "https://api.perplexity.ai/v1",
            "https://chatgpt.com/backend-api/codex",
            "HTTPS://CHATGPT.COM/backend-api/codex",
            "https://evil.com/?x=chatgpt.com",
        )
    ]

    # 2. agent.codex_headers.is_official_codex_base_url — exact-host Codex route.
    f["official_codex_base_urls"] = [
        {"input": url, "expected": is_official_codex_base_url(url)}
        for url in (
            "https://chatgpt.com/backend-api/codex",
            "https://chatgpt.com/backend-api/codex/",
            "https://chatgpt.com/backend-api/codex/v1/responses",
            "https://chatgpt.com:443/backend-api/codex",
            "http://chatgpt.com/backend-api/codex",
            "https://chatgpt.com:8443/backend-api/codex",
            "https://proxy.example.com/backend-api/codex",
            "https://chatgpt.com/backend-api/codex2",
            "",
            "https://chatgpt.com:oops/backend-api/codex",
        )
    ]

    # 3. hermes_cli.models.opencode_provider_family — the family resolver the
    #    backend predicate keys off.
    from hermes_cli.models import opencode_provider_family

    f["opencode_families"] = [
        {"provider": provider, "expected": opencode_provider_family(provider)}
        for provider in (
            "opencode-zen",
            "opencode-go",
            "opencode",
            "zen",
            "go",
            "opencode-go-sub",
            "opencode-go-bridge",
            "opencode_zen",
            "OPENCODE-GO",
            "custom",
            None,
        )
    ]

    # 3b. _is_opencode_responses_backend(provider, base_url).
    f["opencode_backends"] = [
        {"provider": provider, "base_url": url, "expected": _is_opencode_responses_backend({"provider": provider, "base_url": url})}
        for provider, url in (
            (None, None),
            (None, "https://opencode.ai/zen/v1"),
            ("opencode-zen", "https://example.com/v1"),
            ("opencode-go", None),
            ("opencode-go-bridge", "https://example.com/v1"),
            ("zen", None),
            ("go", None),
            ("custom-relay", "https://proxy.test/opencode.ai/v1"),
            ("custom-relay", "https://OPCODE.ai/v1"),
            ("opencode_zen", None),
        )
    ]

    # 4. _is_perplexity_responses_backend(base_url).
    f["perplexity_backends"] = [
        {"base_url": url, "expected": _is_perplexity_responses_backend({"base_url": url})}
        for url in (
            "https://api.perplexity.ai/v1",
            "https://api.perplexity.ai.example/v1",
            "https://proxy.test/api.perplexity.ai",
            None,
            "https://api.perplexity.ai./",
        )
    ]

    # 5. _xai_prefers_native_web_search with the resolution facts injected.
    class _Provider:
        def __init__(self, name):
            self.name = name

    f["xai_native_web_search"] = [
        {"active_provider": active, "legacy_backend": legacy,
         "expected": xai_prefers_native_web_search(
             _Provider(active) if active is not None else None, legacy)}
        for active, legacy in (
            ("xai", None),
            ("tavily", "xai"),
            (None, "xai"),
            (None, " XAI "),
            (None, "firecrawl"),
            (None, None),
            ("XAI", None),
        )
    ]

    # 6. _reserves_tool_search(base_url, is_xai_responses, is_codex_backend).
    f["reserves_tool_search"] = [
        {"base_url": url, "is_xai_responses": xai, "is_codex_backend": codex,
         "expected": _reserves_tool_search({"base_url": url, "is_codex_backend": codex}, xai)}
        for url, xai, codex in (
            ("https://api.x.ai/v1", True, False),
            ("https://example.com/v1", True, False),
            ("https://example.com/v1", False, True),
            ("https://api.openai.com/v1", False, False),
            ("https://chatgpt.com/backend-api/codex", False, False),
            ("https://api.openai.com.example/v1", False, False),
            ("https://example.com/v1", False, False),
            (None, False, False),
        )
    ]

    # 7. _is_openai_api_origin(base_url).
    f["openai_api_origin"] = [
        {"base_url": url, "expected": _is_openai_api_origin(url)}
        for url in (
            "https://api.openai.com/v1",
            "https://api.openai.com",
            "https://api.openai.com.evil/v1",
            "https://proxy.test/api.openai.com/v1",
            "https://us.api.openai.com/v1",
            None,
        )
    ]

    # 8. _is_official_openai_responses_route(model, base_url).
    f["official_openai_route"] = [
        {"model": model, "base_url": url, "expected": _is_official_openai_responses_route(model, url)}
        for model, url in (
            ("gpt-6.2-astra", "https://api.openai.com/v1"),
            ("gpt-6.2-sol", "https://chatgpt.com/backend-api/codex"),
            ("gpt-6.2-sol", "https://us.api.openai.com/v1"),
            ("gpt-6.2-sol", "https://eu.api.openai.com/v1"),
            ("gpt-6.2-astra", "https://relay.example.com/v1"),
            ("vendor/gpt-6.2-astra", "https://api.openai.com/v1"),
            ("gpt-6-astra", "https://api.openai.com/v1"),
            ("gpt-6-astra", "https://chatgpt.com/backend-api/codex"),
            ("gpt-6-astra", "https://relay.example.com/v1"),
            ("gpt-5.4", "https://api.openai.com/v1"),
        )
    ]

    # 9. agent.reasoning_effort.is_astra_model.
    f["astra_models"] = [
        {"model": model, "expected": is_astra_model(model)}
        for model in (
            "gpt-6-astra",
            "gpt-6-astra-900k",
            "vendor/gpt-6-astra",
            "GPT-6-ASTRA",
            "gpt-6.2-astra",
            "gpt-6-astra-plus",
        )
    ]

    # 10. agent.model_metadata.is_grok_46_family + the xAI effort vocabulary.
    f["grok_46_family"] = [
        {"model": model, "expected": is_grok_46_family(model)}
        for model in (
            "grok-4.6",
            "grok-4.6-fast",
            "vendor/grok-4.6",
            "GROK_4_6_FAST",
            "grok-4.5",
            "grok-3",
        )
    ]
    f["xai_supported_efforts"] = [
        {"model": model, "expected": _xai_supported_efforts(model)}
        for model in ("grok-4.6", "grok-4.6-fast", "grok-4.5", "grok-3", "")
    ]

    # 11. _sanitize_astra_request_kwargs — applied only on the official route.
    def sanitize_case(model: str, url, kwargs: dict) -> dict:
        before = json.loads(json.dumps(kwargs))
        _sanitize_astra_request_kwargs(kwargs, model, url)
        return {
            "model": model, "base_url": url, "kwargs": before,
            "expected": {"kwargs": kwargs},
        }

    f["astra_sanitize"] = [
        sanitize_case("gpt-6-astra", "https://api.openai.com/v1", {
            "reasoning": {"effort": "none", "summary": "auto"},
            "temperature": 0.7, "top_p": 0.9, "logprobs": True,
            "prompt_cache_retention": "24h",
            "include": ["reasoning.encrypted_content", "response.logprobs"],
        }),
        sanitize_case("gpt-6-astra", "https://api.openai.com/v1", {
            "reasoning": {"effort": "ultra"},
        }),
        sanitize_case("gpt-6-astra", "https://api.openai.com/v1", {
            "reasoning": {},
        }),
        sanitize_case("gpt-6-astra", "https://api.openai.com/v1", {}),
        sanitize_case("gpt-6.2-sol", "https://chatgpt.com/backend-api/codex", {
            "reasoning": {"effort": "minimal"}, "top_logprobs": 3,
        }),
        sanitize_case("gpt-6-astra", "https://relay.example.com/v1", {
            "reasoning": {"effort": "none"}, "temperature": 1.0,
        }),
        sanitize_case("gpt-5.4", "https://api.openai.com/v1", {
            "reasoning": {"effort": "none"}, "temperature": 1.0,
        }),
    ]

    # 12. agent.reasoning_effort.clamp_effort — shared vocabulary clamp.
    clamps = [
        ("high", list(XAI_LEGACY_EFFORTS), None),
        ("ultra", list(XAI_LEGACY_EFFORTS), None),
        ("minimal", list(XAI_LEGACY_EFFORTS), None),
        ("xhigh", list(XAI_LEGACY_EFFORTS), None),
        ("xhigh", list(XAI_GROK46_EFFORTS), None),
        ("none", list(XAI_GROK46_EFFORTS), None),
        ("medium", ["low", "high", "max"], {"medium": "high"}),
        ("xhigh", ["low", "high", "max"], {"xhigh": "max"}),
        ("xhigh", ["low", "high", "max"], None),
        ("medium", ["low", "high", "max"], None),
        ("high", ["none", "low"], None),
        ("minimal", ["none"], None),
        ("low", list(CODEX_ASTRA_EFFORTS), None),
        ("none", list(CODEX_ASTRA_EFFORTS), None),
        ("turbo", list(XAI_LEGACY_EFFORTS), None),
        ("high", [], None),
        ("HIGH", ["high"], None),
        ("ultra", list(EFFORT_LADDER), None),
        ("  ultra ", ["low"], None),
        (None, list(XAI_LEGACY_EFFORTS), None),
    ]
    f["effort_clamps"] = [
        {"effort": effort, "supported": supported, "overrides": overrides,
         "expected": clamp_effort(effort, supported, overrides)}
        for effort, supported, overrides in clamps
    ]

    return f


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
