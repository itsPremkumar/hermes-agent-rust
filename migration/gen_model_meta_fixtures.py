"""Record deterministic model-metadata helper results from the pinned Python.

Pure helpers only -- no network, no credentials, no user state. Four of the five
sections are read straight from the pinned Python source of truth:

* ``context_length`` -> ``agent.model_metadata.DEFAULT_CONTEXT_LENGTHS`` looked
  up with ``_longest_key_match(DEFAULT_CONTEXT_LENGTHS, model.lower())`` (the
  same call the provider-aware resolver makes).
* ``fast_mode`` -> ``agent.model_metadata.is_anthropic_fast_mode_model``.
* ``tokens`` -> ``agent.model_metadata.estimate_tokens_rough``.

The remaining two sections (``family``, ``capability``) have no single canonical
Python function; Python expresses them as scattered prefix checks (reasoning
timeouts, vision probes, provider profiles). They are defined here as small
inlined, deterministic model-id prefix classifiers and mirrored verbatim in
``rust/hermes_providers/src/model_meta.rs`` so the parity replay is exact.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_model_meta_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.model_metadata import (
    DEFAULT_CONTEXT_LENGTHS,
    _longest_key_match,
    estimate_tokens_rough,
    is_anthropic_fast_mode_model,
)

OUT = Path(__file__).resolve().parent / "fixtures" / "model_meta.json"


# ---- inlined deterministic classifiers (mirrored in Rust) --------------------

def _bare(model: str | None) -> str:
    """Lowercase, drop ``:tag`` then anything before the last ``/``."""
    return str(model or "").strip().lower().split(":", 1)[0].rsplit("/", 1)[-1]


def model_family(model: str) -> str:
    name = _bare(model)
    if name.startswith("claude"):
        return "claude"
    if name.startswith("deepseek"):
        return "deepseek"
    if name.startswith("kimi"):
        return "kimi"
    if name.startswith("gemini") or name.startswith("gemma"):
        return "gemini"
    if name.startswith("llama"):
        return "llama"
    if (
        name.startswith("gpt")
        or name.startswith("chatgpt")
        or name.startswith("o1")
        or name.startswith("o3")
        or name.startswith("o4")
    ):
        return "gpt"
    return "other"


_REASONING_PREFIXES = (
    "o1", "o3", "o4", "gpt-5", "gpt-6", "claude", "gemini", "gemma-4",
    "deepseek-r1", "deepseek-reasoner", "deepseek-v4", "deepseek-flash",
    "qwen3", "kimi-k3", "kimi-k2.5-thinking",
)
_NON_REASONING_PREFIXES = ("gpt-3.5", "gpt-4", "chatgpt")
_VISION_PREFIXES = (
    "claude", "gemini", "gpt-4o", "gpt-4.1", "gpt-5", "gpt-6",
    "grok-4", "gemma-4", "llama-4", "qwen3-vl", "kimi-k2.5",
)


def reasoning_capable(model: str) -> bool:
    name = _bare(model)
    if any(name.startswith(p) for p in _NON_REASONING_PREFIXES):
        return False
    return any(name.startswith(p) for p in _REASONING_PREFIXES)


def vision_capable(model: str) -> bool:
    name = _bare(model)
    return any(name.startswith(p) for p in _VISION_PREFIXES)


# ---- deterministic cases -----------------------------------------------------

CONTEXT_CASES = [
    ("claude-exact", "claude-opus-5"),
    ("gpt-longest-key-wins", "gpt-5.4"),
    ("relay-version-normalized", "z-ai-glm-5-3"),
    ("solar-boundary-generation", "solar-pro-3"),
    ("claude-catch-all", "claude-2"),
    ("unknown-no-match", "totally-unknown-model-xyz"),
]

FAMILY_CASES = [
    ("claude", "anthropic/claude-opus-5"),
    ("gpt", "openai/gpt-5.4"),
    ("gemini", "gemini-2.5-pro"),
    ("kimi", "moonshotai/kimi-k2.5"),
    ("deepseek", "deepseek-r1"),
    ("llama", "meta-llama/Llama-3-8b"),
    ("other", "totally-unknown-model-xyz"),
]

FAST_MODE_CASES = [
    ("bare-id", "claude-opus-5"),
    ("vendor-prefix-and-dot", "anthropic/claude-opus-5.5"),
    ("dated-variant", "claude-opus-4-8-20260601"),
    ("not-in-list", "claude-opus-4-6"),
]

CAPABILITY_CASES = [
    ("claude", "claude-opus-5"),
    ("gpt4o-vision", "gpt-4o"),
    ("deepseek-r1", "deepseek-r1"),
    ("llama", "llama-3-8b"),
]

TOKEN_CASES = [
    ("empty", ""),
    ("ascii-400", "a" * 400),
    ("cjk", "漢字"),
    ("cyrillic", "русский текст"),
]


def _context_length(model: str) -> int | None:
    hit = _longest_key_match(DEFAULT_CONTEXT_LENGTHS, model.lower())
    return hit[1] if hit is not None else None


def main() -> None:
    fixtures = {
        "context_length": [
            {
                "name": name,
                "model": model,
                "expected": _context_length(model),
            }
            for name, model in CONTEXT_CASES
        ],
        "family": [
            {"name": name, "model": model, "expected": model_family(model)}
            for name, model in FAMILY_CASES
        ],
        "fast_mode": [
            {"name": name, "model": model, "expected": is_anthropic_fast_mode_model(model)}
            for name, model in FAST_MODE_CASES
        ],
        "capability": [
            {
                "name": name,
                "model": model,
                "reasoning": reasoning_capable(model),
                "vision": vision_capable(model),
            }
            for name, model in CAPABILITY_CASES
        ],
        "tokens": [
            {"name": name, "text": text, "expected": estimate_tokens_rough(text)}
            for name, text in TOKEN_CASES
        ],
    }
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
