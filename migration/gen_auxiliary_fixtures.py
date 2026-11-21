"""Record deterministic auxiliary-routing fixtures from pinned Python helpers (F3-Aux).

Every case is side-effect free: the config, messages, tools and completion body
are injected as plain values so the Rust port in
``rust/hermes_providers/src/auxiliary.rs`` can replay them byte-equal. No live
LLM, credential store, filesystem, clock or network is exercised — the real
fallback chains / credential pools are out of scope for this pure subset.

The resolver below is a pure reference for the documented precedence of
``agent.auxiliary_client._resolve_task_provider_model`` and the read-time
``auxiliary.<task>`` cascade in ``agent.auxiliary_task_config``. The task block
shape is the one pinned by ``hermes_cli.config_defaults_auxiliary._aux``; the
``"auto"``/empty sentinels mean "inherit" (fall through), as documented on
``DEFAULT_CONFIG["auxiliary"]`` in ``hermes_cli.config_defaults``.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

OUT = Path(__file__).resolve().parent / "fixtures" / "auxiliary.json"

# Rung order; higher wins. Mirrors the Rust `RouteSource` discriminants.
_SOURCE_RANK = {"unresolved": 0, "main_model": 1, "aux_default": 2, "task_override": 3}


def _aux(timeout, *, reasoning_effort=True, **extra):
    """Mirror of ``hermes_cli.config_defaults_auxiliary._aux`` (pure data)."""
    block = {"provider": "auto", "model": "", "base_url": "", "api_key": "", "timeout": timeout, "extra_body": {}}
    if reasoning_effort:
        block["reasoning_effort"] = ""
    block.update(extra)
    return block


def _meaningful(value, *, allow_auto: bool):
    """Trimmed, non-empty value; provider/model also reject the ``auto`` sentinel."""
    if not isinstance(value, str):
        return None
    text = value.strip()
    if not text or (allow_auto and text.lower() == "auto"):
        return None
    return text


def _pick(blocks, key: str, *, allow_auto: bool):
    for block, source in blocks:
        if isinstance(block, dict):
            picked = _meaningful(block.get(key), allow_auto=allow_auto)
            if picked is not None:
                return picked, source
    return None, None


def resolve_route(task: str, config: dict) -> dict:
    """Pure precedence: auxiliary.<task> > auxiliary.default > model (main)."""
    aux = config.get("auxiliary")
    aux = aux if isinstance(aux, dict) else {}
    task_block = aux.get(task)
    default_block = aux.get("default")
    if not isinstance(default_block, dict):
        default_block = aux  # top-level auxiliary.* scalars act as the default rung
    main = config.get("model")
    main = main if isinstance(main, dict) else {}

    blocks = [
        (task_block, "task_override"),
        (default_block, "aux_default"),
        (main, "main_model"),
    ]
    provider, p_source = _pick(blocks, "provider", allow_auto=True)
    model, m_source = _pick(blocks, "model", allow_auto=True)
    base_url, b_source = _pick(blocks, "base_url", allow_auto=False)

    contributing = [s for s in (p_source, m_source, b_source) if s]
    source = max(contributing, key=lambda s: _SOURCE_RANK[s]) if contributing else "unresolved"
    return {
        "task": task,
        "provider": provider,
        "model": model,
        "base_url": base_url,
        "source": source,
    }


def build_request(task: str, config: dict, messages: list, tools: list) -> dict:
    """Canonical funnel record: wire fields + the route info published with them."""
    route = resolve_route(task, config)
    return {
        "task": task,
        "source": route["source"],
        "provider": route["provider"],
        "model": route["model"],
        "base_url": route["base_url"],
        "messages": messages,
        "tools": tools if isinstance(tools, list) else [],
    }


def parse_completion(response: dict) -> dict:
    """Mirror of the chat-completion content extraction in `_validate_llm_response`."""
    if response.get("status") != 200:
        return {"kind": "failed"}
    choices = response.get("body", {}).get("choices")
    if not isinstance(choices, list) or not choices:
        return {"kind": "failed"}
    content = choices[0].get("message", {}).get("content")
    if not isinstance(content, str) or not content:
        return {"kind": "failed"}
    return {"kind": "success", "text": content}


def main() -> None:
    f: dict = {}

    # ── routes (10): precedence rungs, sentinels and fail-closed ────────────────
    f["routes"] = [
        {
            "task": "compression",
            "config": {
                "auxiliary": {"compression": {"provider": "anthropic", "model": "claude-haiku-4-5", "base_url": "https://api.anthropic.com"}},
                "model": {"provider": "openai", "model": "gpt-main", "base_url": "https://api.openai.com"},
            },
            "expected": resolve_route("compression", {
                "auxiliary": {"compression": {"provider": "anthropic", "model": "claude-haiku-4-5", "base_url": "https://api.anthropic.com"}},
                "model": {"provider": "openai", "model": "gpt-main", "base_url": "https://api.openai.com"},
            }),
        },
        {
            "task": "vision",
            "config": {
                "auxiliary": {"default": {"provider": "nous", "base_url": "https://api.nousresearch.com"}, "vision": {"model": "vision-small"}},
                "model": {"provider": "openai", "model": "gpt-main"},
            },
            "expected": resolve_route("vision", {
                "auxiliary": {"default": {"provider": "nous", "base_url": "https://api.nousresearch.com"}, "vision": {"model": "vision-small"}},
                "model": {"provider": "openai", "model": "gpt-main"},
            }),
        },
        {
            "task": "vision",
            "config": {
                "auxiliary": {"vision": {"provider": "auto", "model": "", "base_url": ""}, "default": {"provider": "gemini", "model": "gemini-flash", "base_url": ""}},
                "model": {"provider": "openai", "model": "gpt-main"},
            },
            "expected": resolve_route("vision", {
                "auxiliary": {"vision": {"provider": "auto", "model": "", "base_url": ""}, "default": {"provider": "gemini", "model": "gemini-flash", "base_url": ""}},
                "model": {"provider": "openai", "model": "gpt-main"},
            }),
        },
        {
            "task": "curator",
            "config": {
                "auxiliary": {"default": _aux(600, provider="nous", model="nous-small")},
                "model": {"provider": "openai", "model": "gpt-main", "base_url": "https://main"},
            },
            "expected": resolve_route("curator", {
                "auxiliary": {"default": _aux(600, provider="nous", model="nous-small")},
                "model": {"provider": "openai", "model": "gpt-main", "base_url": "https://main"},
            }),
        },
        {
            "task": "title_generation",
            "config": {"model": {"provider": "openai", "model": "gpt-main", "base_url": "https://api.openai.com"}},
            "expected": resolve_route("title_generation", {"model": {"provider": "openai", "model": "gpt-main", "base_url": "https://api.openai.com"}}),
        },
        {
            "task": "embeddings",
            "config": {},
            "expected": resolve_route("embeddings", {}),
        },
        {
            "task": "embeddings",
            "config": {
                "auxiliary": {"embeddings": {"base_url": "http://localhost:11434"}, "default": {"provider": "ollama", "model": "llama"}},
                "model": {"provider": "openai", "model": "gpt-main"},
            },
            "expected": resolve_route("embeddings", {
                "auxiliary": {"embeddings": {"base_url": "http://localhost:11434"}, "default": {"provider": "ollama", "model": "llama"}},
                "model": {"provider": "openai", "model": "gpt-main"},
            }),
        },
        {
            "task": "monitor",
            "config": {
                "auxiliary": {"monitor": {"provider": "  AUTO  ", "model": "   ", "base_url": "  "}, "default": {"provider": " gemini ", "model": " gemini-flash "}},
                "model": {"provider": "openai", "model": "gpt-main"},
            },
            "expected": resolve_route("monitor", {
                "auxiliary": {"monitor": {"provider": "  AUTO  ", "model": "   ", "base_url": "  "}, "default": {"provider": " gemini ", "model": " gemini-flash "}},
                "model": {"provider": "openai", "model": "gpt-main"},
            }),
        },
        {
            "task": "vision",
            "config": {
                "auxiliary": {"vision": _aux(120, provider="openrouter", model="google/gemini-vision"), "default": {"provider": "nous", "model": "nous-small"}},
                "model": {"provider": "openai", "model": "gpt-main"},
            },
            "expected": resolve_route("vision", {
                "auxiliary": {"vision": _aux(120, provider="openrouter", model="google/gemini-vision"), "default": {"provider": "nous", "model": "nous-small"}},
                "model": {"provider": "openai", "model": "gpt-main"},
            }),
        },
        {
            "task": "session_search",
            "config": {"model": {"provider": "anthropic"}},
            "expected": resolve_route("session_search", {"model": {"provider": "anthropic"}}),
        },
    ]

    # ── requests (5): canonical funnel shape from injected facts ───────────────
    f["requests"] = [
        {
            "task": "compression",
            "config": {"auxiliary": {"compression": {"provider": "anthropic", "model": "claude-haiku-4-5"}}, "model": {"provider": "openai", "model": "gpt-main"}},
            "messages": [{"role": "user", "content": "summarize this conversation"}],
            "tools": [],
            "expected": build_request("compression", {"auxiliary": {"compression": {"provider": "anthropic", "model": "claude-haiku-4-5"}}, "model": {"provider": "openai", "model": "gpt-main"}}, [{"role": "user", "content": "summarize this conversation"}], []),
        },
        {
            "task": "vision",
            "config": {"auxiliary": {"vision": {"provider": "openrouter", "model": "google/gemini-vision"}}, "model": {"provider": "openai", "model": "gpt-main"}},
            "messages": [{"role": "user", "content": [{"type": "text", "text": "describe"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]}],
            "tools": [{"type": "function", "function": {"name": "vision_analyze", "parameters": {"type": "object"}}}],
            "expected": build_request("vision", {"auxiliary": {"vision": {"provider": "openrouter", "model": "google/gemini-vision"}}, "model": {"provider": "openai", "model": "gpt-main"}}, [{"role": "user", "content": [{"type": "text", "text": "describe"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]}], [{"type": "function", "function": {"name": "vision_analyze", "parameters": {"type": "object"}}}]),
        },
        {
            "task": "title_generation",
            "config": {"model": {"provider": "openai", "model": "gpt-main", "base_url": "https://api.openai.com"}},
            "messages": [{"role": "user", "content": "generate a title"}],
            "tools": [],
            "expected": build_request("title_generation", {"model": {"provider": "openai", "model": "gpt-main", "base_url": "https://api.openai.com"}}, [{"role": "user", "content": "generate a title"}], []),
        },
        {
            "task": "curator",
            "config": {},
            "messages": [{"role": "system", "content": "review skill usage"}],
            "tools": [],
            "expected": build_request("curator", {}, [{"role": "system", "content": "review skill usage"}], []),
        },
        {
            "task": "approval",
            "config": {"auxiliary": {"default": {"provider": "nous", "model": "nous-small"}}, "model": {"provider": "openai", "model": "gpt-main"}},
            "messages": [{"role": "user", "content": "classify this request"}],
            "tools": [{"type": "function", "function": {"name": "memory", "parameters": {}}}],
            "expected": build_request("approval", {"auxiliary": {"default": {"provider": "nous", "model": "nous-small"}}, "model": {"provider": "openai", "model": "gpt-main"}}, [{"role": "user", "content": "classify this request"}], [{"type": "function", "function": {"name": "memory", "parameters": {}}}]),
        },
    ]

    # ── completions (3): typed result from an injected response ────────────────
    f["completions"] = [
        {
            "response": {"status": 200, "body": {"choices": [{"message": {"content": "done"}}]}},
            "expected": parse_completion({"status": 200, "body": {"choices": [{"message": {"content": "done"}}]}}),
        },
        {
            "response": {"status": 500, "body": {"error": "boom"}},
            "expected": parse_completion({"status": 500, "body": {"error": "boom"}}),
        },
        {
            "response": {"status": 200, "body": {"choices": []}},
            "expected": parse_completion({"status": 200, "body": {"choices": []}}),
        },
    ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in f.values())} cases)")


if __name__ == "__main__":
    main()
