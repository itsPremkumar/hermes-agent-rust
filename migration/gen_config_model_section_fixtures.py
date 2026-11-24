"""Record deterministic F1 config-model-section PURE-helper cases from pinned Python.

``hermes_cli/config_model_section.py`` defines exactly one function,
``_normalize_root_model_keys`` (already ported in ``config_effective.rs``). The
distinct real pure helpers recorded here are the ones that module imports/uses for
model + provider config decisions:

* ``hermes_cli/config_providers.py`` — ``_canonical_api_mode``,
  ``stringify_provider_map``, ``find_provider_entry``, ``_pick_provider_base_url``,
  ``_normalize_provider_models``, ``is_provider_enabled``, ``_coerce_ssl_verify``,
  ``normalize_extra_headers``.
* ``hermes_cli/config.py`` — ``split_model_config_default``.

All inputs are injected Python values; no filesystem, env, clock, network, real
secrets or user state are read. Header values in the fixtures are harmless test
strings; log-only warnings (unknown keys / invalid URLs) are not part of any
returned value and are not recorded.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config as hc
import hermes_cli.config_providers as cp

OUT = Path(__file__).resolve().parent / "fixtures" / "config_model_section.json"


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def verdict_of(facts: dict) -> dict:
    """Compose the same real helpers the Rust ``model_section_verdict`` composes."""
    found_key, found_entry = cp.find_provider_entry(facts["providers"], facts["provider_key"])
    models, discovered = cp._normalize_provider_models(facts["models"])
    split_model, split_provider = hc.split_model_config_default(facts["raw_default"])
    return {
        "canonical_api_mode": cp._canonical_api_mode(facts["api_mode"]),
        "stringified_providers": cp.stringify_provider_map(facts["providers"]),
        "found_key": found_key,
        "found_entry": found_entry,
        "base_url": cp._pick_provider_base_url(facts["entry"], ""),
        "models": models,
        "models_discovered": discovered,
        "provider_enabled": cp.is_provider_enabled(facts["provider_cfg"]),
        "ssl_verify": cp._coerce_ssl_verify(facts["ssl_verify"]),
        "extra_headers": cp.normalize_extra_headers(facts["extra_headers"]),
        "split_model": split_model,
        "split_provider": split_provider,
    }


def main() -> None:
    cases: list[dict] = []

    # ── api-mode alias canon: config_providers._canonical_api_mode ────────────────────────
    for raw in ("openai", " Responses ", "bedrock-converse"):
        cases.append(case(
            "canonical_api_mode", raw=raw, expected=cp._canonical_api_mode(raw)))

    # ── provider-map key coercion: config_providers.stringify_provider_map ────────────────
    providers = {2070: {"api": "https://a.test/v1"}, "": {"api": "https://b.test/v1"},
                 " openai ": {"api": "https://c.test/v1"}}
    cases.append(case(
        "stringify_provider_map", providers=providers,
        expected=cp.stringify_provider_map(providers)))
    cases.append(case(
        "stringify_provider_map", providers="not-a-mapping",
        expected=cp.stringify_provider_map("not-a-mapping")))

    # ── provider lookup: config_providers.find_provider_entry ─────────────────────────────
    lookup = {"2070": {"api": "https://a.test/v1"}, " openai ": {"api": "https://c.test/v1"}}
    key, entry = cp.find_provider_entry(lookup, " openai ")
    cases.append(case(
        "find_provider_entry", providers=lookup, key=" openai ",
        expected={"key": key, "entry": entry}))
    key, entry = cp.find_provider_entry(lookup, "")
    cases.append(case(
        "find_provider_entry", providers=lookup, key="",
        expected={"key": key, "entry": entry}))

    # ── address pick: config_providers._pick_provider_base_url ────────────────────────────
    for entry in (
        {"base_url": " https://api.test/v1 ", "url": "https://other.test/v1"},
        {"base_url": "   ", "url": "${REGION_ENDPOINT}", "api": "https://last.test/v1"},
        {"base_url": "not-a-url", "url": "", "api": "ftp://host"},
    ):
        cases.append(case(
            "provider_base_url", entry=entry,
            expected=cp._pick_provider_base_url(entry, "test")))

    # ── model list/dict normalization: config_providers._normalize_provider_models ───────
    for models in (
        {"gpt-4o": {"ctx": 128000}, "__discovered_model_catalog__": True,
         "__explicit_model_allowlist__": ["gpt-4o"]},
        [" gpt-4o ", {"id": "claude", "capabilities": {"tools": True}}, {"name": "gemini"}],
        [],
    ):
        normalized, discovered = cp._normalize_provider_models(models)
        cases.append(case(
            "normalize_provider_models", models=models,
            expected={"models": normalized, "discovered": discovered}))

    # ── enablement: config_providers.is_provider_enabled ──────────────────────────────────
    for provider_cfg in ({"enabled": False}, {"enabled": " NO "}, {}):
        cases.append(case(
            "is_provider_enabled", provider_cfg=provider_cfg,
            expected=cp.is_provider_enabled(provider_cfg)))

    # ── ssl tri-state: config_providers._coerce_ssl_verify ────────────────────────────────
    for raw in (" NO ", None):
        cases.append(case(
            "coerce_ssl_verify", raw=raw, expected=cp._coerce_ssl_verify(raw)))

    # ── headers: config_providers.normalize_extra_headers ─────────────────────────────────
    for raw in ({"Authorization": "Bearer-test-token", "X-Count": 3, "X-None": None}, "bad"):
        cases.append(case(
            "normalize_extra_headers", raw=raw,
            expected=cp.normalize_extra_headers(raw)))

    # ── model-default split: config.split_model_config_default ────────────────────────────
    for raw in (
        "openai/gpt-4o",
        {"model": " custom-id ", "provider": " custom "},
        {"default": "fallback-id"},
    ):
        model, provider = hc.split_model_config_default(raw)
        cases.append(case(
            "split_model_config_default", raw=raw,
            expected={"model": model, "provider": provider}))

    # ── composed verdict over injected facts ──────────────────────────────────────────────
    facts = {
        "api_mode": "chat-completions",
        "providers": {"2070": {"api": "https://a.test/v1"}},
        "provider_key": "2070",
        "entry": {"base_url": "https://a.test/v1", "url": "https://other.test/v1"},
        "models": ["gpt-4o", {"id": "claude", "capabilities": {"tools": True}}],
        "provider_cfg": {"enabled": "yes"},
        "ssl_verify": "off",
        "extra_headers": {"X-Test": "value"},
        "raw_default": {"model": "chosen", "provider": "custom"},
    }
    cases.append(case("model_section_verdict", facts=facts, expected=verdict_of(facts)))
    empty_facts = {
        "api_mode": "unknown-mode",
        "providers": [],
        "provider_key": "missing",
        "entry": {},
        "models": {},
        "provider_cfg": {},
        "ssl_verify": 42,
        "extra_headers": [],
        "raw_default": None,
    }
    cases.append(case(
        "model_section_verdict", facts=empty_facts, expected=verdict_of(empty_facts)))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
