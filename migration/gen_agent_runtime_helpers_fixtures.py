"""Record deterministic pure runtime-helper decisions from the pinned Python.

F4 port of twelve genuinely pure `def`s in ``agent/agent_runtime_helpers.py`` (found by grep;
no invented helpers). The REAL functions are imported from the real source and executed over
injected literal facts only:

* ``_flatten_content_text`` / ``_trajectory_gpt_prefix`` / ``_with_think_block`` /
  ``_merge_user_content`` -> injected content/shape values;
* ``cache_ttl_means_disabled`` -> injected TTL value;
* ``_has_litellm_token`` / ``_is_litellm_route`` -> injected provider id + hostname
  (``utils.base_url_hostname`` is patched to return the injected hostname, so no URL parsing
  and no config/network read happens);
* ``looks_like_degenerate_final`` -> injected text + already-flattened user text (plain strings
  make the real ``_summarize_user_message_for_log`` an identity);
* ``tool_results_this_turn`` -> injected message rows;
* ``trailing_continue_intent`` / ``_duration_string_seconds`` -> injected text;
* ``intent_ack_continuation_mode`` -> injected mode/model/api_mode on a tiny namespace.

No env, filesystem, clock, network, LLM, credential, config or agent-object read is performed.
The verdict is reconstructed purely from the real functions' return values, never from a
re-implementation. Set-derived ordering does not arise in these twelve outputs; if a future case
introduces one it must be sorted before recording.

Rust port: ``rust/hermes_backend/src/agent_runtime_helpers.rs``.
Replay: ``rust/hermes_backend/tests/agent_runtime_helpers_parity.rs``.
Freshness: ``migration/test_agent_runtime_helpers_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_agent_runtime_helpers_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.agent_runtime_helpers as runtime  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "agent_runtime_helpers.json"

SCHEMA = "hermes-agent-runtime-helpers-v1"
SOURCE = "agent/agent_runtime_helpers.py"
PARTIAL = (
    "no env/fs/clock/network/LLM/config/secret reads; side-effect-only helpers documented "
    "not ported; dead-connection slices stay in hermes_core::dead_connections"
)

HELPERS = [
    "flatten_content_text",
    "trajectory_gpt_prefix",
    "with_think_block",
    "merge_user_content",
    "cache_ttl_means_disabled",
    "has_litellm_token",
    "is_litellm_route",
    "looks_like_degenerate_final",
    "tool_results_this_turn",
    "trailing_continue_intent",
    "duration_string_seconds",
    "intent_ack_continuation_mode",
]

EXPECTED_KEYS = (
    "flatten_content_text",
    "trajectory_gpt_prefix",
    "with_think_block",
    "merge_user_content",
    "cache_ttl_disabled",
    "litellm_provider_token",
    "litellm_host_token",
    "litellm_route",
    "degenerate_final",
    "tool_results_this_turn",
    "trailing_continue_intent",
    "duration_seconds",
    "intent_ack_mode",
)


# ---- deterministic cases: every fact key is always present -------------------


DEFAULT_FACTS: dict[str, Any] = {
    "content": "plain text",
    "trajectory_reasoning": None,
    "think_content": "visible answer",
    "merge_prev": "first",
    "merge_cur": "second",
    "cache_ttl": "5m",
    "litellm_provider_lower": "openrouter",
    "litellm_hostname": "openrouter.ai",
    "degenerate_text": "Done.",
    "degenerate_user_text": "please check the repo",
    "tool_turn_messages": [
        {"role": "system", "content": "sys"},
        {"role": "user", "content": "run it"},
        {"role": "assistant", "content": "ok"},
        {"role": "tool", "content": "one"},
        {"role": "tool", "content": "two"},
        {"role": "user", "content": "again"},
        {"role": "tool", "content": "three"},
    ],
    "trailing_text": "All set.",
    "duration_text": "5m",
    "intent_mode": "auto",
    "intent_model": "gpt-4o-mini",
    "intent_api_mode": "chat_completions",
}


def case(case_id: str, **overrides: Any) -> dict[str, Any]:
    facts = dict(DEFAULT_FACTS)
    for key, value in overrides.items():
        if key not in DEFAULT_FACTS:
            raise KeyError(f"unknown fact key {key!r} in case {case_id!r}")
        facts[key] = value
    return {"id": case_id, "facts": facts}


CASES = [
    case("baseline"),
    case("flatten_string", content="only a string"),
    case(
        "flatten_list_blocks",
        content=[
            {"type": "text", "text": "visible "},
            {"type": "thinking", "text": "SECRET-THINK"},
            {"type": "reasoning", "text": "SECRET-REASON"},
            {"type": "REDACTED_THINKING", "text": "SECRET-REDACTED"},
            "plain part",
            {"type": "text", "text": "tail"},
        ],
    ),
    case("flatten_dict_text", content={"type": "text", "text": "dict text"}),
    case(
        "trajectory_reasoning_present",
        trajectory_reasoning="  because  ",
    ),
    case("trajectory_reasoning_blank", trajectory_reasoning="   "),
    case("think_block_already_present", think_content="<think>\nold\n</think>\ntext"),
    case("think_block_added_empty", think_content=""),
    case("merge_strings_both", merge_prev="first", merge_cur="second"),
    case("merge_strings_empty_side", merge_prev="", merge_cur="second"),
    case(
        "merge_list_plus_string",
        merge_prev=[{"type": "text", "text": "p"}],
        merge_cur="c",
    ),
    case("merge_unmergeable", merge_prev=7, merge_cur="x"),
    case("cache_ttl_off", cache_ttl="OFF"),
    case("cache_ttl_valid_1h", cache_ttl="1h"),
    case("cache_ttl_bool_false", cache_ttl=False),
    case(
        "litellm_provider_token",
        litellm_provider_lower="custom-litellm:route",
        litellm_hostname="example.com",
    ),
    case(
        "litellm_host_token",
        litellm_provider_lower="openrouter",
        litellm_hostname="litellm.proxy.net",
    ),
    case(
        "litellm_boundary_negative",
        litellm_provider_lower="notlitellmroute",
        litellm_hostname="mylitellm.example",
    ),
    case(
        "degenerate_leading_punct",
        degenerate_text="?warming up",
        degenerate_user_text="hello there",
    ),
    case(
        "degenerate_unicode_answer",
        degenerate_text="是",
        degenerate_user_text="你好世界",
    ),
    case("tool_results_count"),
    case("trailing_continue_true", trailing_text="Sure. Let me now run the suite."),
    case("duration_components", duration_text="1h2m3s"),
    case(
        "intent_mode_list_match",
        intent_mode=["gpt", "claude"],
        intent_model="gpt-4o-mini",
    ),
    case(
        "intent_mode_codex_auto",
        intent_mode="auto",
        intent_api_mode="codex_responses",
    ),
]


# ---- expected values, produced by executing the REAL helpers -----------------


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    reasoning = facts["trajectory_reasoning"]
    message = {"reasoning": reasoning} if reasoning is not None else {}

    # The real `_is_litellm_route` calls `utils.base_url_hostname`; inject its result.
    with patch.object(
        runtime,
        "base_url_hostname",
        lambda _url: facts["litellm_hostname"],
    ):
        route = runtime._is_litellm_route(
            facts["litellm_provider_lower"], "injected://host"
        )

    provider_token = runtime._has_litellm_token(
        facts["litellm_provider_lower"], ":-_/"
    )
    host_token = runtime._has_litellm_token(facts["litellm_hostname"], ".-")

    agent = types.SimpleNamespace(
        _intent_ack_continuation=facts["intent_mode"],
        model=facts["intent_model"],
        api_mode=facts["intent_api_mode"],
    )

    merged = runtime._merge_user_content(facts["merge_prev"], facts["merge_cur"])
    if merged is runtime._UNMERGEABLE:
        merged = None  # Python's private sentinel; the Rust port models it as Option::None.

    return {
        "flatten_content_text": runtime._flatten_content_text(facts["content"]),
        "trajectory_gpt_prefix": runtime._trajectory_gpt_prefix(message),
        "with_think_block": runtime._with_think_block(facts["think_content"]),
        "merge_user_content": merged,
        "cache_ttl_disabled": runtime.cache_ttl_means_disabled(facts["cache_ttl"]),
        "litellm_provider_token": provider_token,
        "litellm_host_token": host_token,
        "litellm_route": route,
        "degenerate_final": runtime.looks_like_degenerate_final(
            facts["degenerate_text"], facts["degenerate_user_text"]
        ),
        "tool_results_this_turn": runtime.tool_results_this_turn(
            facts["tool_turn_messages"]
        ),
        "trailing_continue_intent": runtime.trailing_continue_intent(
            facts["trailing_text"]
        ),
        "duration_seconds": runtime._duration_string_seconds(facts["duration_text"]),
        "intent_ack_mode": runtime.intent_ack_continuation_mode(agent),
    }


def _verify_python_contract() -> None:
    """Pin the real names and the two constants the hand-rolled ports mirror."""
    for name in (
        "_flatten_content_text",
        "_trajectory_gpt_prefix",
        "_with_think_block",
        "_merge_user_content",
        "cache_ttl_means_disabled",
        "_has_litellm_token",
        "_is_litellm_route",
        "looks_like_degenerate_final",
        "tool_results_this_turn",
        "trailing_continue_intent",
        "_duration_string_seconds",
        "intent_ack_continuation_mode",
    ):
        assert hasattr(runtime, name), name
    assert runtime.VALID_CACHE_TTLS == ("5m", "1h")
    assert runtime._DEGENERATE_FINAL_MAX_CHARS == 24
    assert runtime._TRAILING_CONTINUE_INTENT_MAX_CHARS == 400
    assert runtime._INTENT_ACK_ON == {"true", "always", "yes", "on"}
    assert runtime._INTENT_ACK_OFF == {"false", "never", "no", "off"}


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    return {
        "schema": SCHEMA,
        "source": SOURCE,
        "partial": PARTIAL,
        "helpers": list(HELPERS),
        "cases": [
            {"id": source["id"], "facts": source["facts"], "expected": _expected(source["facts"])}
            for source in CASES
        ],
    }


def main() -> None:
    payload = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(payload['cases'])} cases)")


if __name__ == "__main__":
    main()
