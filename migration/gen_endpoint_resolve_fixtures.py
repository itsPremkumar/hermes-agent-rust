"""Record deterministic endpoint/base-url helper results from the pinned Python.

Pure helpers only -- no network, no config reads, no user state. Every predicate
and normalizer is read straight from ``agent.anthropic_endpoints`` (plus the two
``utils.urls`` primitives it imports). The single impure seam in that module --
``hermes_cli.auth._nous_inference_env_override``, used by
``_is_nous_portal_endpoint`` / ``_requires_bearer_auth`` -- is *injected* here by
monkeypatching it to a fixed string (or ``None``) per case, so the recorded
values are deterministic and the Rust port can stay pure.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_endpoint_resolve_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

from agent import anthropic_endpoints as ae
from utils import base_url_host_matches, base_url_hostname

import hermes_cli.auth as _auth

OUT = Path(__file__).resolve().parent / "fixtures" / "endpoint_resolve.json"

_ORIGINAL_OVERRIDE = _auth._nous_inference_env_override


# ---- deterministic cases -----------------------------------------------------

NORMALIZE_TEXT_CASES = [
    ("strips-keeps-trailing-slash", "  https://api.minimax.io/anthropic/  "),
    ("falsy-empty", None),
]

NORMALIZED_LOWER_CASES = [
    ("rstrip-slash-lower", "https://API.KIMI.COM/coding/"),
    ("empty", None),
]

HOSTNAME_CASES = [
    ("userinfo-port-case-trailing-dot", "http://user:pw@Sub.OPENCODE.ai.:8080/v1"),
    ("bare-host-no-scheme", "api.deepseek.com"),
]

HOST_MATCH_CASES = [
    ("subdomain", "https://api.kimi.com/coding", "api.kimi.com"),
    ("lookalike-suffix", "https://api.kimi.com.evil.com/v1", "api.kimi.com"),
    ("path-mention", "https://evil.com/api.kimi.com/v1", "api.kimi.com"),
]

# (name, python func, base_url, model, nous_override)
PREDICATE_CASES = [
    ("third-party-anthropic", "_is_third_party_anthropic_endpoint", "https://api.anthropic.com/v1", None, None),
    ("kimi-coding", "_is_kimi_coding_endpoint", "https://api.kimi.com/coding/v1", None, None),
    ("opencode-host", "_is_opencode_endpoint", "https://api.opencode.ai/v1", None, None),
    ("kimi-model-vendor-prefix", "_model_name_is_kimi_family", None, "moonshotai/kimi-k2.5", None),
    ("kimi-family-private-gateway", "_is_kimi_family_endpoint", "https://gateway.private/v1", "k3", None),
    ("deepseek-thinking-model", "_model_name_is_deepseek_thinking", None, "deepseek-r1", None),
    ("deepseek-anthropic-path", "_is_deepseek_anthropic_endpoint", "https://api.deepseek.com/anthropic", None, None),
    ("nous-prod-host", "_is_nous_portal_endpoint", "https://inference-api.nousresearch.com/v1", None, None),
    ("nous-override-match", "_is_nous_portal_endpoint", "https://staging.nousresearch.com/v1", None, "https://staging.nousresearch.com/v1"),
    ("bearer-palantir-subdomain", "_requires_bearer_auth", "https://demo.palantirfoundry.com/v1", None, None),
    ("ctx1m-azure", "_base_url_needs_context_1m_beta", "https://x.services.ai.azure.com/anthropic", None, None),
    ("minimax-anthropic", "_is_minimax_anthropic_endpoint", "https://api.minimaxi.com/anthropic/v1", None, None),
    ("azure-anthropic", "_is_azure_anthropic_endpoint", "https://foo.services.ai.azure.net/anthropic", None, None),
    ("bedrock-runtime", "_is_bedrock_runtime_endpoint", "https://bedrock-runtime.us-east-1.amazonaws.com", None, None),
    ("vertex-ai", "_is_vertex_ai_endpoint", "https://us-central1-aiplatform.googleapis.com", None, None),
    ("claude-platform-azure", "_is_claude_platform_endpoint", "https://foo.openai.azure.com/anthropic", None, None),
]

_MODEL_ONLY_FUNCS = {
    "_model_name_is_kimi_family",
    "_model_name_is_deepseek_thinking",
}


def _set_override(value: str | None) -> None:
    """Inject the resolved NOUS override string instead of reading real env."""
    _auth._nous_inference_env_override = lambda: value


def _call_predicate(func_name: str, base_url: str | None, model: str | None) -> bool:
    fn = getattr(ae, func_name)
    if func_name in _MODEL_ONLY_FUNCS:
        return bool(fn(model))
    if func_name == "_is_kimi_family_endpoint":
        return bool(fn(base_url, model))
    return bool(fn(base_url))


def collect() -> dict:
    """Recompute the whole fixture from the pinned Python (deterministically)."""
    try:
        fixtures = {
            "normalize_text": [
                {
                    "name": name,
                    "base_url": base_url,
                    "expected": ae._normalize_base_url_text(base_url),
                }
                for name, base_url in NORMALIZE_TEXT_CASES
            ],
            "normalized_lower": [
                {
                    "name": name,
                    "base_url": base_url,
                    "expected": ae._normalized_lower(base_url),
                }
                for name, base_url in NORMALIZED_LOWER_CASES
            ],
            "hostnames": [
                {
                    "name": name,
                    "base_url": base_url,
                    "expected": base_url_hostname(base_url or ""),
                }
                for name, base_url in HOSTNAME_CASES
            ],
            "host_matches": [
                {
                    "name": name,
                    "base_url": base_url,
                    "domain": domain,
                    "expected": base_url_host_matches(base_url, domain),
                }
                for name, base_url, domain in HOST_MATCH_CASES
            ],
            "predicates": [],
        }
        for name, func, base_url, model, override in PREDICATE_CASES:
            _set_override(override)
            fixtures["predicates"].append(
                {
                    "name": name,
                    "func": func,
                    "base_url": base_url,
                    "model": model,
                    "nous_override": override,
                    "expected": _call_predicate(func, base_url, model),
                }
            )
        return fixtures
    finally:
        _auth._nous_inference_env_override = _ORIGINAL_OVERRIDE


def main() -> None:
    fixtures = collect()
    total = sum(len(v) for v in fixtures.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
