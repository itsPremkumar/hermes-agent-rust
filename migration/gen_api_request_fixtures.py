"""Record deterministic API-request assembly decisions from the pinned Python.

F4 API-request port (Loop-A) of the CPU-bound decision layer of
``agent/turn_api_request.py``: the copy-on-write per-request header set, the tool-schema override,
the Codex preflight gate, the OpenRouter empty-response cache bypass, the one-shot user-turn
attribution headers, the LLM-middleware fallback and the MoA prepared-request attachment. Every
read is injected as a literal fact — no clock, env, filesystem, network, LLM, plugin or config read.

The REAL named pure helper used here (with source citation) is imported and *executed* on injected
facts:

* ``agent/turn_api_request.py`` — ``_set_extra_header`` (:36-40), the copy-on-write
  ``api_kwargs["extra_headers"]`` set. It is called for the OpenRouter bypass (:155-157) and for
  every user-turn route header (:53-57).

There is no Python helper named ``build_request_decision``. That is the pure slice of the real
side-effecting ``build_request_payload`` (:113-179), ``_apply_user_turn_request_headers`` (:43-57)
and the tail of ``build_api_request`` (:206-222), inlined here with the same branch order/literals
and source citations rather than inventing a new rule. Every side effect (stream reset, reasoning
echo, cache re-decoration, image strip, ``_build_api_kwargs``, sanitization, transport preflight,
middleware, hook, debug dump, ``route_answer``) is represented only by injected facts, and every
side-effect product (payload, trace, result dict) is deliberately absent.

The Rust replay is ``rust/hermes_core/tests/api_request_parity.rs``

Run with the pinned test python:
  <test python> migration/gen_api_request_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.turn_api_request import _set_extra_header as real_set_extra_header  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "api_request.json"


# ---- real named pure helper, executed on injected facts ---------------------


def _real_set_extra_header(headers: list[list[str]], key: str, value: str) -> list[list[str]]:
    """Execute the real `_set_extra_header` (:36-40) on injected header pairs.

    The Python body copies ``api_kwargs.get("extra_headers") or {}`` and rebinds it, so the
    ``api_kwargs`` dict is a local, fully injected container — no agent, config or transport.
    """
    api_kwargs = {"extra_headers": {name: val for name, val in headers}}
    real_set_extra_header(api_kwargs, key, value)
    return [[name, val] for name, val in api_kwargs["extra_headers"].items()]


# ---- inlined pure decision slices of the request-assembly functions ---------


def _expected(facts: dict) -> dict:
    """The observable decisions of build_request_payload / _apply_user_turn_request_headers /
    build_api_request, in original source order."""
    extra = [list(pair) for pair in facts["base_extra_headers"]]

    # :155-157 — OpenRouter replays empty responses; a retry must bypass the cache.
    openrouter = facts["empty_content_retries"] > 0 and facts["is_openrouter_url"]
    if openrouter:
        extra = _real_set_extra_header(extra, "X-OpenRouter-Cache", "false")

    # :43-57 — the one-shot turn flag is consumed even when the route returns no headers.
    consumed = bool(facts["is_user_initiated_turn"])
    if consumed:
        for key, value in facts["request_headers"]:
            extra = _real_set_extra_header(extra, key, value)

    # :146-152 — the preflight kwargs are observed only on the Codex route.
    codex = facts["api_mode"] == "codex_responses"

    return {
        "action": "fallthrough",  # ApiRequestBuild.action (:24-33, :177, :222)
        "extra_headers": extra,
        "pass_tools_override": not facts["tools_for_api_is_agent_tools"],  # :139-142
        "codex_preflight": codex,  # :146
        "drop_replay_item_ids": codex and facts["drops_replay_item_ids"],  # :150
        "sanitize_harmony_tokens": codex and facts["is_codex_backend"],  # :151
        "openrouter_cache_bypass": openrouter,  # :155-157
        "consumed_user_turn_flag": consumed,  # :49-51
        "middleware_fallback": not facts["middleware_succeeded"],  # :158-173
        "attach_moa_prepared_request": (  # :206-222
            facts["moa_prepared_request_present"]
            and facts["provider"] == "moa"
            and facts["moa_client_consumes_prepared_request"]
        ),
    }


# ---- deterministic cases ---------------------------------------------------


def facts(
    name: str,
    *,
    provider: str = "generic",
    api_mode: str = "chat_completions",
    base_url: str = "https://provider.invalid/v1",
    model: str = "fixture-model",
    base_extra_headers: list[list[str]] | None = None,
    tools_for_api_is_agent_tools: bool = True,
    empty_content_retries: int = 0,
    is_openrouter_url: bool = False,
    drops_replay_item_ids: bool = False,
    is_codex_backend: bool = False,
    is_user_initiated_turn: bool = False,
    request_headers: list[list[str]] | None = None,
    middleware_succeeded: bool = True,
    moa_prepared_request_present: bool = False,
    moa_client_consumes_prepared_request: bool = False,
) -> dict:
    return {
        "name": name,
        "facts": {
            "provider": provider,
            "api_mode": api_mode,
            "base_url": base_url,
            "model": model,
            "base_extra_headers": base_extra_headers or [],
            "tools_for_api_is_agent_tools": tools_for_api_is_agent_tools,
            "empty_content_retries": empty_content_retries,
            "is_openrouter_url": is_openrouter_url,
            "drops_replay_item_ids": drops_replay_item_ids,
            "is_codex_backend": is_codex_backend,
            "is_user_initiated_turn": is_user_initiated_turn,
            "request_headers": request_headers or [],
            "middleware_succeeded": middleware_succeeded,
            "moa_prepared_request_present": moa_prepared_request_present,
            "moa_client_consumes_prepared_request": moa_client_consumes_prepared_request,
        },
    }


CASES = [
    # 1-3. Tool-schema decision (:139-142).
    facts("default_plain_fallthrough"),
    facts("tools_override_custom", tools_for_api_is_agent_tools=False),
    facts("tools_alias_no_override", tools_for_api_is_agent_tools=True),
    # 4-6. Codex preflight gate (:146-152) — both kwargs are route-gated.
    facts("codex_preflight_default", api_mode="codex_responses"),
    facts(
        "codex_preflight_with_args",
        api_mode="codex_responses",
        drops_replay_item_ids=True,
        is_codex_backend=True,
    ),
    facts(
        "codex_args_ignored_on_chat_mode",
        drops_replay_item_ids=True,
        is_codex_backend=True,
    ),
    # 7-10. OpenRouter empty-response cache bypass (:155-157).
    facts(
        "openrouter_retry_cache_bypass",
        empty_content_retries=2,
        is_openrouter_url=True,
    ),
    facts("openrouter_no_retry", is_openrouter_url=True),
    facts("openrouter_retry_wrong_url", empty_content_retries=3),
    facts(
        "openrouter_overwrites_existing_cache_header",
        base_extra_headers=[["X-OpenRouter-Cache", "true"], ["X-Keep", "1"]],
        empty_content_retries=1,
        is_openrouter_url=True,
    ),
    # 11-15. One-shot user-turn attribution headers (:43-57), via the real helper.
    facts(
        "user_turn_single_header",
        is_user_initiated_turn=True,
        request_headers=[["X-Trace", "abc"]],
    ),
    facts(
        "user_turn_no_flag_ignores_headers",
        is_user_initiated_turn=False,
        request_headers=[["X-Trace", "abc"]],
    ),
    facts(
        "user_turn_multiple_headers",
        is_user_initiated_turn=True,
        request_headers=[["X-Trace", "abc"], ["X-Tenant", "t-7"]],
    ),
    facts(
        "user_turn_overwrites_existing_header",
        base_extra_headers=[["X-Trace", "old"], ["X-Keep", "1"]],
        is_user_initiated_turn=True,
        request_headers=[["X-Trace", "new"]],
    ),
    facts(
        "user_turn_empty_headers_consumes_flag",
        is_user_initiated_turn=True,
        request_headers=[],
    ),
    # 16. Combined header order: OpenRouter first, then user-turn headers (:155 then :157).
    facts(
        "combined_header_order",
        base_extra_headers=[["X-Trace", "old"]],
        empty_content_retries=1,
        is_openrouter_url=True,
        is_user_initiated_turn=True,
        request_headers=[["X-Trace", "new"], ["X-Tenant", "t-7"]],
    ),
    # 17-18. LLM middleware fallback (:158-173).
    facts("middleware_success_uses_payload", middleware_succeeded=True),
    facts("middleware_failure_uses_original", middleware_succeeded=False),
    # 19-22. MoA prepared-request attachment (:206-222) — all three gates.
    facts(
        "moa_prepared_attached",
        provider="moa",
        moa_prepared_request_present=True,
        moa_client_consumes_prepared_request=True,
    ),
    facts(
        "moa_prepared_client_rejects",
        provider="moa",
        moa_prepared_request_present=True,
        moa_client_consumes_prepared_request=False,
    ),
    facts(
        "moa_prepared_other_provider",
        provider="openai",
        moa_prepared_request_present=True,
        moa_client_consumes_prepared_request=True,
    ),
    facts("moa_no_prepared_request", provider="moa"),
    # 23. Every decision on at once — combined ordering and all gates.
    facts(
        "all_decisions_combined",
        provider="moa",
        api_mode="codex_responses",
        drops_replay_item_ids=True,
        is_codex_backend=True,
        tools_for_api_is_agent_tools=False,
        empty_content_retries=4,
        is_openrouter_url=True,
        base_extra_headers=[["X-Trace", "old"]],
        is_user_initiated_turn=True,
        request_headers=[["X-Trace", "new"]],
        middleware_succeeded=False,
        moa_prepared_request_present=True,
        moa_client_consumes_prepared_request=True,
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
