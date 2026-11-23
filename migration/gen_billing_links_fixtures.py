"""Record F3 billing-links pure-helper fixtures from the pinned Python.

Source of truth (imported, never re-implemented here):
  * `agent/billing_links.py`: `is_nous_inference_route`, `_resolve_provider_link`,
    `build_billing_block` and the `BillingBlock.to_dict()` wire projection.
  * `utils/urls.py`: `base_url_host_matches` (the exact-host/subdomain predicate
    that backs both the Nous-route check and the provider host fallback).

Every input is a literal injected into a pure helper. No network, clock, env or
filesystem reads, and no real credentials: the single impure collaborator
(`agent.billing_links._nous_billing_url`, which lazily imports
`hermes_cli.nous_account`) is replaced with a deterministic fake portal URL
recorded verbatim in `facts["nous_billing_url"]`. The Rust port consumes that
injected fact directly instead of importing anything.

Regenerate with (pinned test python, from the repo root):
    <__HERMES_TEST_PYTHON> migration/gen_billing_links_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import billing_links as bl  # noqa: E402
from utils import urls  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "billing_links.json"

# Deterministic, non-secret stand-in for the real Nous portal URL. It is the
# only value the injected `_nous_billing_url` seam ever returns.
_FAKE_NOUS_URL = "https://portal.example.test/billing"

_SECTIONS = ("host_cases", "nous_route_cases", "link_cases", "block_cases")


def _host_cases() -> list[dict]:
    specs = (
        ("exact_host", "https://api.openai.com/v1", "api.openai.com"),
        ("subdomain_host", "https://eu.api.openai.com/v1", "api.openai.com"),
        # A lookalike host must NOT match: the helper compares parsed hostnames,
        # not substrings of the raw URL.
        ("lookalike_host", "https://api.openai.com.evil.example/v1", "api.openai.com"),
        ("bare_host_with_port", "api.x.ai:8080/v1", "api.x.ai"),
        ("uppercase_trailing_dot", "HTTPS://OPENROUTER.AI./v1", "openrouter.ai"),
    )
    return [
        {
            "name": name,
            "base_url": base_url,
            "domain": domain,
            "expected": urls.base_url_host_matches(base_url, domain),
        }
        for name, base_url, domain in specs
    ]


def _nous_route_cases() -> list[dict]:
    specs = (
        ("provider_nous", "Nous", "https://api.openai.com/v1"),
        ("provider_nous_padded", "  nous  ", "https://api.anthropic.com"),
        ("host_nous_gateway", "openai", "https://inference-api.nousresearch.com/v1"),
        ("host_nous_lookalike", "openai", "https://inference-api.nousresearch.com.evil.example/v1"),
    )
    return [
        {
            "name": name,
            "provider": provider,
            "base_url": base_url,
            "expected": bl.is_nous_inference_route(provider, base_url),
        }
        for name, provider, base_url in specs
    ]


def _link_cases() -> list[dict]:
    specs = (
        ("slug_openai", "openai", ""),
        ("slug_xai_oauth", "xai-oauth", ""),
        ("slug_gemini", "gemini", ""),
        ("host_fallback_together_xyz", "generic", "https://api.together.xyz/v1"),
        # Unknown slug with no matching host: readable label, no deep link.
        ("unknown_readable_label", "my-custom_provider", ""),
    )
    cases = []
    for name, slug, base_url in specs:
        label, url = bl._resolve_provider_link(slug, base_url)
        cases.append({
            "name": name,
            "slug": slug,
            "base_url": base_url,
            "expected": {"label": label, "url": url},
        })
    return cases


def _block_case(
    name: str,
    provider: str,
    base_url: str,
    model: str,
    message: str,
    nous_url: str | None,
) -> dict:
    """Record one real `build_billing_block` call with the impure URL injected."""
    with patch.object(bl, "_nous_billing_url", lambda: nous_url):
        block = bl.build_billing_block(
            provider=provider,
            base_url=base_url,
            model=model,
            message=message,
        )
    expected = block.to_dict()
    return {
        "name": name,
        "provider": provider,
        "base_url": base_url,
        "model": model,
        "message": message,
        "facts": {"nous_billing_url": nous_url},
        "expected": expected,
        # Compact JSON with dataclass field order pinned by `asdict()`.
        "wire": json.dumps(expected, separators=(",", ":"), ensure_ascii=False),
    }


def _block_cases() -> list[dict]:
    return [
        _block_case("nous_explicit", "nous", "https://api.openai.com/v1", "gpt-4o", "", _FAKE_NOUS_URL),
        _block_case(
            "nous_host_route",
            "openai",
            "https://inference-api.nousresearch.com/v1",
            "gpt-4o",
            "Add credits in Settings",
            _FAKE_NOUS_URL,
        ),
        _block_case("slug_mixed_case", "OpenAI", "", "gpt-4o-mini", "", None),
        _block_case("host_anthropic", "custom", "https://api.anthropic.com/v1", "claude", "", None),
        _block_case("unknown_provider", "my_provider", "", "some-model", "", None),
        _block_case("empty_provider", "", "", "", "", None),
        _block_case(
            "empty_provider_nous_host",
            "",
            "https://inference-api.nousresearch.com/v1",
            "",
            "",
            _FAKE_NOUS_URL,
        ),
        _block_case(
            "groq_message_passthrough",
            " groq ",
            "",
            "  llama-3  ",
            "Your Groq balance is empty — add credits.",
            None,
        ),
    ]


def collect() -> dict:
    return {
        "schema": 1,
        "source": "agent/billing_links.py + utils/urls.py",
        "scope_notes": (
            "Pure portal-link/URL construction and classification replayed from "
            "agent.billing_links (is_nous_inference_route, _resolve_provider_link, "
            "build_billing_block, BillingBlock.to_dict) and utils.urls."
            "base_url_host_matches; _nous_billing_url is injected as a fake fact."
        ),
        "host_cases": _host_cases(),
        "nous_route_cases": _nous_route_cases(),
        "link_cases": _link_cases(),
        "block_cases": _block_cases(),
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    total = sum(len(data[key]) for key in _SECTIONS)
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
