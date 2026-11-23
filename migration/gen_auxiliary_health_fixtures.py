"""Record deterministic F3 auxiliary-health PURE decisions from pinned Python.

Every case drives a REAL helper from ``agent/auxiliary_health.py`` with all
impure facts injected: the active profile key (``hermes_home_key``), the runtime
custom endpoint (``_current_custom_base_url``), the provider-alias resolution
(``_resolves_to_custom`` / ``_get_named_custom_provider``) and the cross-module
model normalization (``_normalize_resolved_model``). The chain-label alias table
(``agent.auxiliary_client._normalize_chain_label``) and the route-URL
canonicalizer (``hermes_cli.route_identity.normalize_route_base_url``) are pure
and run for real. Nothing reads a real clock, env, filesystem, network, config
or credential. No real secrets are written to the fixture.

Pinned Python helpers actually used (no invented API):

* ``agent/auxiliary_health.py::_custom_health_base_url`` — custom-endpoint
  classification.
* ``agent/auxiliary_health.py::_unhealthy_cache_key`` — profile/endpoint/model
  quarantine key.
* ``agent/auxiliary_health.py::fallback_candidate_quarantine_ttl`` — the
  per-unavailable-reason hold table.
* ``agent/auxiliary_client.py::_normalize_chain_label`` — dependency, pure.
* ``hermes_cli.route_identity.normalize_route_base_url`` — dependency, pure.

Run with the pinned test python:
    <test python> migration/gen_auxiliary_health_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_client as ac  # noqa: E402
import agent.auxiliary_health as ah  # noqa: E402
import hermes_cli.route_identity as route_identity  # noqa: E402
import hermes_cli.runtime_provider as runtime_provider  # noqa: E402
import hermes_constants  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "auxiliary_health.json"


@contextmanager
def _health_ctx(
    *,
    home_key: str = "profile-A",
    current_custom_base_url: str = "",
    resolves_to_custom: bool = False,
    named_custom_base_url: str | None = None,
    normalized_model: str | None = None,
):
    """Inject every impure seam the two health helpers reach lazily."""
    with (
        patch.object(hermes_constants, "hermes_home_key", lambda: home_key),
        patch.object(ac, "_current_custom_base_url", lambda: current_custom_base_url),
        patch.object(ac, "_normalize_resolved_model", lambda model, provider: normalized_model),
        patch.object(runtime_provider, "_resolves_to_custom", lambda label: resolves_to_custom),
        patch.object(
            runtime_provider,
            "_get_named_custom_provider",
            lambda provider: {"base_url": named_custom_base_url}
            if named_custom_base_url is not None
            else None,
        ),
    ):
        yield


def _key_verdict(key: list[str]) -> str:
    """Classify a real cache key's scope (the Rust `HealthVerdict` names)."""
    endpoint_scoped = len(key) >= 3 and key[1] == "custom-endpoint"
    model_scoped = (len(key) == 4) if endpoint_scoped else (len(key) == 3)
    return {
        (False, False): "provider_wide",
        (False, True): "provider_wide_model",
        (True, False): "endpoint_scoped",
        (True, True): "endpoint_model_scoped",
    }[(endpoint_scoped, model_scoped)]


def _ttl_verdict(ttl: float | None) -> str:
    """Classify the two distinct values the real TTL table can return."""
    return "transient" if ttl is not None else "long_default"


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── quarantine TTL table (8) ────────────────────────────────────────────────
    ttl_inputs = [
        ("none_reason", None),
        ("payment_credit", "payment / credit error"),
        ("rate_limit", "rate limit"),
        ("connection_error", "connection error"),
        ("invalid_provider_response", "invalid provider response"),
        ("provider_overloaded", "provider overloaded"),
        ("server_error", "server error"),
        ("unknown_case_sensitive", "Rate Limit"),
    ]
    f["quarantine_ttl"] = []
    for name, reason in ttl_inputs:
        ttl = ah.fallback_candidate_quarantine_ttl(reason)
        f["quarantine_ttl"].append(
            {
                "name": name,
                "facts": {"reason": reason},
                "expected": {"ttl": ttl, "verdict": _ttl_verdict(ttl)},
            }
        )

    # ── chain-label alias classification (5) ───────────────────────────────────
    label_inputs = [
        ("empty", ""),
        ("custom_alias", "Custom"),
        ("local_custom", "local/custom"),
        ("codex_alias", "codex"),
        ("openrouter_mixed_case", " OpenRouter "),
    ]
    f["chain_label"] = [
        {
            "name": name,
            "facts": {"provider": provider},
            "expected": {"label": ac._normalize_chain_label(provider)},
        }
        for name, provider in label_inputs
    ]

    # ── custom endpoint classification (6) ─────────────────────────────────────
    # (name, provider, explicit, current_custom, resolves_to_custom, named_entry)
    url_cases = [
        ("local_custom_explicit", "local/custom", "https://llm.example.test/v1", "", False, None),
        ("local_custom_current", "local/custom", None, "http://127.0.0.1:11434/v1", False, None),
        ("custom_prefix_explicit", "custom:my-llm", " https://override.example.test/v1 ", "", False, "https://named.example.test/v1"),
        ("custom_prefix_named", "custom:my-llm", None, "", False, "https://named.example.test/v1"),
        ("resolves_to_custom_current", "ollama", None, "http://localhost:11434", True, None),
        ("stock_provider_none", "openrouter", None, "", False, None),
    ]
    f["custom_base_url"] = []
    for name, provider, explicit, current, resolves, named in url_cases:
        with _health_ctx(
            current_custom_base_url=current,
            resolves_to_custom=resolves,
            named_custom_base_url=named,
        ):
            url = ah._custom_health_base_url(provider, explicit)
        f["custom_base_url"].append(
            {
                "name": name,
                "facts": {
                    "provider": provider,
                    "base_url": explicit,
                    "current_custom_base_url": current,
                    "resolves_to_custom": resolves,
                    "named_custom_base_url": named,
                },
                "expected": {"url": url},
            }
        )

    # ── quarantine key identity (6) ────────────────────────────────────────────
    # model is the raw input; normalized_model is the injected output of
    # `_normalize_resolved_model` (a cross-module seam, not this module's code).
    key_cases = [
        {
            "name": "stock_provider_model",
            "provider": "openrouter",
            "base_url": None,
            "model": "gpt-x",
            "home_key": "profile-A",
            "current_custom_base_url": "",
            "resolves_to_custom": False,
            "named_custom_base_url": None,
            "normalized_model": "openrouter/gpt-x",
        },
        {
            "name": "custom_endpoint_model",
            "provider": "local/custom",
            "base_url": "HTTPS://LLM.EXAMPLE.TEST:443/v1/",
            "model": "m1",
            "home_key": "profile-A",
            "current_custom_base_url": "",
            "resolves_to_custom": False,
            "named_custom_base_url": None,
            "normalized_model": "custom/m1",
        },
        {
            "name": "named_custom_endpoint",
            "provider": "my-llm",
            "base_url": None,
            "model": None,
            "home_key": "profile-B",
            "current_custom_base_url": "",
            "resolves_to_custom": False,
            "named_custom_base_url": "https://named.example.test/v1",
            "normalized_model": None,
        },
        {
            "name": "explicit_overrides_named",
            "provider": "my-llm",
            "base_url": "https://explicit.example.test/v1",
            "model": None,
            "home_key": "profile-B",
            "current_custom_base_url": "",
            "resolves_to_custom": False,
            "named_custom_base_url": "https://named.example.test/v1",
            "normalized_model": None,
        },
        {
            "name": "blank_model_no_suffix",
            "provider": "nous",
            "base_url": None,
            "model": "   ",
            "home_key": "profile-A",
            "current_custom_base_url": "",
            "resolves_to_custom": False,
            "named_custom_base_url": None,
            "normalized_model": "   ",
        },
        {
            "name": "model_case_and_whitespace",
            "provider": "codex",
            "base_url": None,
            "model": "GPT-X",
            "home_key": "profile-A",
            "current_custom_base_url": "",
            "resolves_to_custom": False,
            "named_custom_base_url": None,
            "normalized_model": "  OpenAI/GPT-X  ",
        },
    ]
    f["unhealthy_cache_key"] = []
    for case in key_cases:
        with _health_ctx(
            home_key=case["home_key"],
            current_custom_base_url=case["current_custom_base_url"],
            resolves_to_custom=case["resolves_to_custom"],
            named_custom_base_url=case["named_custom_base_url"],
            normalized_model=case["normalized_model"],
        ):
            raw_url = ah._custom_health_base_url(case["provider"], case["base_url"])
            key = ah._unhealthy_cache_key(case["provider"], case["base_url"], case["model"])
        key_parts = list(key)
        f["unhealthy_cache_key"].append(
            {
                "name": case["name"],
                "facts": {
                    **case,
                    "normalized_model": case["normalized_model"],
                },
                "expected": {
                    "key": key_parts,
                    "verdict": _key_verdict(key_parts),
                    "custom_base_url": raw_url,
                    "endpoint": route_identity.normalize_route_base_url(raw_url),
                },
            }
        )

    total = sum(len(v) for v in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
