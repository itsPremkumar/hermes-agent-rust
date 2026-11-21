"""Record provider-profile pure-helper fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_profile_helpers_fixtures.py

Writes migration/fixtures/profile_helpers.json. The Rust port in
`hermes_providers::profile_helpers` replays these byte-for-byte in
`rust/hermes_providers/tests/profile_helpers_parity.rs`.

Source of truth (pure; no network, SDK, credentials or user state):
  - providers/base.py `ProviderProfile` fields and hook defaults: `api_mode`,
    the `supports_streaming` None/False/True tri-state, `supports_vision`,
    `supports_model_listing`, `supports_prompt_cache_key`, `supports_health_check`,
    `api_mode_for_model`, `normalize_model_id`, `build_extra_body`,
    `reasoning_payload`, `request_headers`.
  - agent/provider_route_hooks.py::model_api_mode — the per-model answer and the
    declared-`api_mode` fallback used by resolution.
  - agent/turn_api_call.py::_should_stream — the profile-only part of the
    streaming decision (external-process providers must explicitly opt in).
  - hermes_cli/model_normalize.py::_strip_matching_provider_prefix,
    _dots_to_hyphens, _normalize_for_deepseek — the generic prefix/version
    normalization rules applied when a profile has no id-space answer.

Every fact is injected as a literal dict; no config, env, registry or catalog is
read. Header facts record presence/shape only (``bearer`` / ``literal:<value>``) —
no token is materialized into a fixture.

Known PARTIAL (recorded as out of scope, not faked in Rust):
  - live-catalog normalization via ``api_key`` (I/O), ``fetch_models``,
    ``create_client``, host-based route probing, plugin-hook memoization and the
    sticky-failure policy, and real Authorization header *values*.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from agent.provider_route_hooks import model_api_mode
from hermes_cli.model_normalize import (
    _dots_to_hyphens,
    _normalize_for_deepseek,
    _strip_matching_provider_prefix,
)
from providers.base import ProviderProfile

OUT = Path(__file__).resolve().parent / "fixtures" / "profile_helpers.json"


def _reasoning(template: dict | None, config: dict | None) -> dict | None:
    """Pure profile-owned reasoning answer (mirrors the base hook contract)."""
    if not template or config is None:
        return None
    if config.get("enabled") is False:
        return None
    out = dict(template)
    out.update(config)
    return out or None


class InjectedProfile(ProviderProfile):
    """A profile whose pure hooks answer from injected facts (no I/O)."""

    def api_mode_for_model(self, model, *, api_key=None):
        return self._facts["model_api_modes"].get(model)

    def normalize_model_id(self, model, *, api_key=""):
        return self._facts["model_id_aliases"].get(model.split("/", 1)[-1])

    def build_extra_body(self, *, session_id=None, **context):
        body = dict(self._facts["extra_body"])
        key = self._facts["session_id_key"]
        if session_id and key:
            body[key] = session_id
        return body

    def reasoning_payload(self, model, reasoning_config, *, base_url):
        return _reasoning(self._facts["reasoning_template"], reasoning_config)

    def request_headers(self, *, base_url, model="", user_initiated=False):
        headers = dict(self._facts["header_shapes"])
        if user_initiated:
            headers.update(self._facts["attribution_shapes"])
        return headers


def _profile(facts: dict[str, Any]) -> InjectedProfile:
    """Instantiate the pinned `ProviderProfile` with declarative facts injected."""
    profile = InjectedProfile(
        name=facts["name"],
        api_mode=facts.get("api_mode", "chat_completions"),
        supports_streaming=facts.get("supports_streaming"),
        supports_vision=facts.get("supports_vision", False),
        supports_model_listing=facts.get("supports_model_listing", True),
        supports_prompt_cache_key=facts.get("supports_prompt_cache_key", False),
        supports_health_check=facts.get("supports_health_check", True),
    )
    profile._facts = {
        "model_api_modes": dict(facts.get("model_api_modes") or {}),
        "model_id_aliases": dict(facts.get("model_id_aliases") or {}),
        "extra_body": dict(facts.get("extra_body") or {}),
        "session_id_key": facts.get("session_id_key") or "",
        "reasoning_template": dict(facts.get("reasoning_template") or {}),
        "header_shapes": dict(facts.get("header_shapes") or {}),
        "attribution_shapes": dict(facts.get("attribution_shapes") or {}),
    }
    return profile


def _should_stream(facts: dict[str, Any]) -> bool:
    """Profile-only part of `agent.turn_api_call._should_stream`."""
    streaming = facts.get("supports_streaming")
    if streaming is False:
        return False
    if facts.get("external_process") and streaming is not True:
        return False
    return True


def _generic_model_id(facts: dict[str, Any], model: str) -> str:
    """Generic prefix/version normalization when the profile has no id answer."""
    name = (model or "").strip()
    if not name:
        return name
    provider = facts["name"]
    rules = facts.get("generic_rules") or {}
    if rules.get("deepseek"):
        bare = _strip_matching_provider_prefix(name, provider)
        return bare if "/" in bare else _normalize_for_deepseek(bare)
    if rules.get("dot_to_hyphen"):
        bare = _strip_matching_provider_prefix(name, provider)
        return bare if "/" in bare else _dots_to_hyphens(bare)
    if rules.get("lowercase"):
        return _strip_matching_provider_prefix(name, provider).lower()
    if rules.get("strip_provider_prefix"):
        stripped = _strip_matching_provider_prefix(name, provider)
        if stripped == name and name.startswith(("openai/", "openai:")):
            return name[len("openai/") :]
        return stripped
    return name


# (id, profile facts, model, reasoning config, session id)
CASES: list[tuple[str, dict, str, dict | None, str | None]] = [
    ("base-defaults", {"name": "openai"}, "gpt-5.4", None, None),
    (
        "per-model-override-hit",
        {
            "name": "wirefake",
            "model_api_modes": {"gpt-5-lite": "chat_completions"},
        },
        "gpt-5-lite",
        None,
        None,
    ),
    (
        "per-model-override-miss",
        {
            "name": "wirefake",
            "model_api_modes": {"gpt-5-lite": "chat_completions"},
        },
        "gpt-5.4",
        None,
        None,
    ),
    (
        "per-model-override-responses",
        {
            "name": "router",
            "api_mode": "chat_completions",
            "model_api_modes": {"gpt-5.6": "responses"},
        },
        "gpt-5.6",
        None,
        None,
    ),
    (
        "alias-table-hit-prefixed",
        {
            "name": "idspace",
            "model_id_aliases": {"fancy-4-5": "fancy-4.5"},
        },
        "vendor/fancy-4-5",
        None,
        None,
    ),
    (
        "alias-table-miss",
        {
            "name": "idspace",
            "model_id_aliases": {"fancy-4-5": "fancy-4.5"},
        },
        "plain-1",
        None,
        None,
    ),
    (
        "dots-to-hyphens",
        {
            "name": "anthropic",
            "generic_rules": {"dot_to_hyphen": True},
        },
        "claude-sonnet-4.6",
        None,
        None,
    ),
    (
        "dots-to-hyphens-prefixed-bare",
        {
            "name": "anthropic",
            "generic_rules": {"dot_to_hyphen": True},
        },
        "vendor/claude-sonnet-4.6",
        None,
        None,
    ),
    (
        "strip-own-provider-prefix",
        {
            "name": "anthropic",
            "generic_rules": {"dot_to_hyphen": True},
        },
        "anthropic/claude-sonnet-4.6",
        None,
        None,
    ),
    (
        "matching-prefix-strip",
        {
            "name": "zai",
            "generic_rules": {"strip_provider_prefix": True},
        },
        "zai/glm-5.1",
        None,
        None,
    ),
    (
        "non-matching-prefix-kept",
        {
            "name": "zai",
            "generic_rules": {"strip_provider_prefix": True},
        },
        "other/glm-5.1",
        None,
        None,
    ),
    (
        "openai-codex-colon-strip",
        {
            "name": "openai-codex",
            "generic_rules": {"strip_provider_prefix": True},
        },
        "openai:gpt-5.4",
        None,
        None,
    ),
    (
        "deepseek-retired-alias",
        {
            "name": "deepseek",
            "generic_rules": {"deepseek": True},
        },
        "deepseek-chat",
        None,
        None,
    ),
    (
        "deepseek-current-id",
        {
            "name": "deepseek",
            "generic_rules": {"deepseek": True},
        },
        "deepseek-v4.1-flash",
        None,
        None,
    ),
    (
        "lowercase-ids",
        {
            "name": "xiaomi",
            "generic_rules": {"lowercase": True},
        },
        "MiMo-V2.5-Pro",
        None,
        None,
    ),
    (
        "streaming-explicit-false",
        {
            "name": "proc-off",
            "supports_streaming": False,
        },
        "m",
        None,
        None,
    ),
    (
        "streaming-none-external-process",
        {
            "name": "proc-none",
            "supports_streaming": None,
            "external_process": True,
        },
        "m",
        None,
        None,
    ),
    (
        "streaming-true-external-process",
        {
            "name": "proc-on",
            "supports_streaming": True,
            "external_process": True,
        },
        "m",
        None,
        None,
    ),
    (
        "capability-tri-state",
        {
            "name": "caps",
            "supports_vision": True,
            "supports_model_listing": False,
            "supports_prompt_cache_key": True,
            "supports_health_check": False,
        },
        "m",
        None,
        None,
    ),
    (
        "reasoning-enabled-merge",
        {
            "name": "reasoner",
            "reasoning_template": {"effort": "medium", "summary": "auto"},
        },
        "m",
        {"enabled": True, "effort": "high"},
        None,
    ),
    (
        "reasoning-disabled",
        {
            "name": "reasoner",
            "reasoning_template": {"effort": "medium"},
        },
        "m",
        {"enabled": False, "effort": "high"},
        None,
    ),
    (
        "reasoning-no-template",
        {"name": "plain"},
        "m",
        {"effort": "high"},
        None,
    ),
    (
        "extra-body-session-id",
        {
            "name": "scheduled",
            "extra_body": {"provider": {"ignore": ["x"]}},
            "session_id_key": "session_id",
        },
        "m",
        None,
        "cron_42",
    ),
    (
        "header-shapes-and-attribution",
        {
            "name": "attributed",
            "header_shapes": {
                "Authorization": "bearer",
                "X-Wire": "literal:1",
            },
            "attribution_shapes": {"X-Attr": "literal:user"},
        },
        "m",
        None,
        None,
    ),
    (
        "empty-model-passthrough",
        {
            "name": "custom",
            "generic_rules": {"strip_provider_prefix": True},
        },
        "",
        None,
        None,
    ),
]


def _expected(case: tuple[str, dict, str, dict | None, str | None]) -> dict:
    _, facts, model, config, session_id = case
    profile = _profile(facts)
    answer = model_api_mode(profile, model)
    normalized = profile.normalize_model_id(model)
    generic = _generic_model_id(facts, model)
    base_url = facts.get("base_url", "")
    return {
        "api_mode": answer,
        "effective_api_mode": answer or profile.api_mode or "chat_completions",
        "normalize_model_id": normalized,
        "generic_model_id": generic,
        "normalized_model_id": normalized or generic,
        "streaming": _should_stream(facts),
        "supports_vision": profile.supports_vision,
        "supports_model_listing": profile.supports_model_listing,
        "supports_prompt_cache_key": profile.supports_prompt_cache_key,
        "supports_health_check": profile.supports_health_check,
        "reasoning_payload": profile.reasoning_payload(model, config, base_url=base_url),
        "build_extra_body": profile.build_extra_body(session_id=session_id),
        "request_headers": profile.request_headers(base_url=base_url, model=model),
        "request_headers_attributed": profile.request_headers(
            base_url=base_url, model=model, user_initiated=True
        ),
    }


def collect() -> dict:
    return {
        "scope_notes": (
            "pure provider-profile helpers with injected facts; "
            "no network/SDK/secret values (header facts are shapes only)"
        ),
        "cases": [
            {
                "id": case[0],
                "profile": case[1],
                "model": case[2],
                "config": case[3],
                "session_id": case[4],
                "expected": _expected(case),
            }
            for case in CASES
        ],
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(data['cases'])} cases)")


if __name__ == "__main__":
    main()
