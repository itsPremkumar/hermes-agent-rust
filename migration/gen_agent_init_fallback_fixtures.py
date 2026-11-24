"""Record deterministic F4 agent-init-fallback PURE decisions from pinned Python.

Source of truth: ``agent/agent_init_fallback.py``. The REAL helpers are imported and *executed*
on closed injected facts:

* ``_fallback_entries`` (:11-19) — the one genuinely pure helper in the module; recorded directly
  and cross-checked against the chain the real ``_init_fallback_chain`` builds.
* ``_init_fallback_chain`` (:22-40) — driven with a local ``SimpleNamespace`` agent; the impure
  collaborators (``sync_credential_pool_entry_id``, ``print``) are replaced/injected. The pure
  outputs recorded are the normalized chain, the legacy ``_fallback_model`` attribute, the preserved
  ``_fallback_activated`` flag and the exact banner string.
* ``recompute_init_fallback_api_mode`` (:43-62) — driven with an injected
  ``_fallback_api_mode_resolved`` that either returns a literal mode or raises, plus an injected
  transport cache. The pure outputs are the resulting ``api_mode`` and whether the cache would be
  cleared. No network, clock, env, filesystem, credential refresh, real agent or LLM is touched.

There is no Python helper named ``chain_notice`` / ``recompute_api_mode`` /
``init_fallback_verdict``: those are the Rust names for the pure slices above, inlined with the
same branch order (no invented rule). The Rust replay is
``rust/hermes_core/tests/agent_init_fallback_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_agent_init_fallback_fixtures.py
"""

from __future__ import annotations

import io
import json
import sys
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.agent_init_fallback as aif  # noqa: E402
import agent.agent_runtime_helpers as arh  # noqa: E402
import agent.chat_completion_helpers as cch  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "agent_init_fallback.json"


class CacheStub:
    """Stands in for ``agent._transport_cache``; records the :62 ``clear()`` side effect."""

    def __init__(self) -> None:
        self.cleared = False

    def clear(self) -> None:
        self.cleared = True


def _drive(facts: dict) -> dict:
    """Execute the two real (impure) functions over a local agent with injected collaborators."""
    agent = SimpleNamespace(
        quiet_mode=facts["quiet_mode"],
        _fallback_activated=facts["prior_fallback_activated"],
        api_mode=facts["primary_api_mode"],
        provider="fallback-provider",
        model="fallback-model",
    )
    cache = None
    if facts["has_transport_cache"]:
        cache = CacheStub()
        agent._transport_cache = cache

    fb_client = SimpleNamespace(base_url="https://example.test/v1")

    def resolved(*_args, **_kwargs) -> str:
        if not facts["detection_succeeded"]:
            raise RuntimeError("injected api_mode detection failure")
        return facts["resolved_api_mode"]

    captured = io.StringIO()
    with (
        patch.object(arh, "sync_credential_pool_entry_id", lambda *_a, **_kw: None),
        patch.object(cch, "_fallback_api_mode_resolved", resolved),
        patch.object(aif.logger, "debug"),
        redirect_stdout(captured),
    ):
        aif._init_fallback_chain(agent, facts["fallback_model"])
        aif.recompute_init_fallback_api_mode(agent, fb_client)

    return {
        "entries": agent._fallback_chain,
        "legacy_fallback_model": agent._fallback_model,
        "fallback_activated": agent._fallback_activated,
        "notice": captured.getvalue(),
        "api_mode": agent.api_mode,
        "transport_cache_cleared": cache.cleared if cache is not None else False,
    }


def _expected(facts: dict) -> dict:
    """Cross-check the observed chain against the real pure helper, then return the verdict."""
    observed = _drive(facts)
    assert observed["entries"] == aif._fallback_entries(facts["fallback_model"]), facts
    assert observed["legacy_fallback_model"] == (
        observed["entries"][0] if observed["entries"] else None
    ), facts
    return observed


def _case(
    name: str,
    fallback_model: object,
    **overrides: object,
) -> dict:
    facts = {
        "fallback_model": fallback_model,
        "quiet_mode": False,
        "prior_fallback_activated": False,
        "detection_succeeded": True,
        "resolved_api_mode": "chat_completions",
        "primary_api_mode": "codex_responses",
        "has_transport_cache": False,
    }
    facts.update(overrides)
    return {"name": name, "facts": facts}


CASES = [
    # 1-3. Chain normalization: legacy dict, one-entry list and an ordered multi-provider list.
    _case("legacy_single_dict_banner", {"provider": "openai", "model": "gpt-test"}),
    _case("single_item_list_banner", [{"provider": "anthropic", "model": "claude-test"}]),
    _case(
        "multi_item_chain_banner",
        [
            {"provider": "openai", "model": "m-a"},
            {"provider": "anthropic", "model": "m-b"},
            {"provider": "nous", "model": "m-c"},
        ],
    ),
    # 4-7. Every non-list / empty shape yields an empty chain and no banner.
    _case("empty_list_no_chain", []),
    _case("none_fallback_no_chain", None),
    _case("string_fallback_no_chain", "openai/gpt-test"),
    _case("integer_fallback_no_chain", 7),
    # 8-13. The truthy provider/model filter (`:18`): missing, empty, null and zero are out.
    _case("dict_missing_provider_filtered", {"model": "m"}),
    _case("dict_missing_model_filtered", {"provider": "p"}),
    _case("empty_provider_filtered", {"provider": "", "model": "m"}),
    _case("empty_model_filtered", {"provider": "p", "model": ""}),
    _case("null_provider_filtered", {"provider": None, "model": "m"}),
    _case("zero_provider_filtered", {"provider": 0, "model": "m"}),
    # 14-15. Mixed lists keep valid dicts in order; non-dicts are dropped.
    _case(
        "mixed_valid_invalid_entries",
        [
            None,
            "bad",
            {"provider": "p", "model": "m"},
            {"provider": "p2"},
            {"provider": "p3", "model": "m3"},
        ],
    ),
    _case("non_dict_entries_only_filtered", [None, 1, "x", [], {}]),
    # 16-17. quiet_mode suppresses only the banner; _fallback_activated is preserved.
    _case(
        "quiet_mode_suppresses_banner",
        [{"provider": "p", "model": "m"}],
        quiet_mode=True,
    ),
    _case(
        "prior_fallback_activated_preserved",
        {"provider": "p", "model": "m"},
        prior_fallback_activated=True,
    ),
    # 18-20. api_mode recompute: detection failure keeps the primary; success adopts the resolved
    # mode and clears the cache only when one is attached.
    _case(
        "detection_failure_keeps_primary",
        [{"provider": "p", "model": "m"}],
        detection_succeeded=False,
        resolved_api_mode="codex_responses",
        primary_api_mode="chat_completions",
        has_transport_cache=True,
    ),
    _case(
        "detection_success_no_cache",
        [{"provider": "p", "model": "m"}],
        resolved_api_mode="codex_responses",
        primary_api_mode="chat_completions",
    ),
    _case(
        "detection_success_clears_cache",
        [{"provider": "p", "model": "m"}],
        resolved_api_mode="anthropic_messages",
        primary_api_mode="codex_responses",
        has_transport_cache=True,
    ),
    # 21. Extra keys survive normalization (the helper returns the original dicts).
    _case(
        "extra_keys_preserved",
        [
            {"provider": "p", "model": "m", "api_mode": "codex_responses", "weight": 2},
            {"provider": "p2", "model": "m2"},
        ],
    ),
    # 22-23. Weird-but-valid api_mode values and quiet multi-entry chains.
    _case(
        "nous_codex_mode_recompute",
        [{"provider": "nous", "model": "m"}],
        resolved_api_mode="codex_responses",
        primary_api_mode="chat_completions",
        has_transport_cache=True,
    ),
    _case(
        "quiet_multi_chain_no_banner",
        [
            {"provider": "p", "model": "m"},
            {"provider": "p2", "model": "m2"},
        ],
        quiet_mode=True,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
