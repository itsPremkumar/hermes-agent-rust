"""Record deterministic reasoning-effort helper results from the pinned Python.

Pure helpers only -- no network, no credentials, no config-file reads. Every value below
comes from ``agent.reasoning_effort`` (or from the small inlined, deterministic adapters
named ``_normalize`` / ``_route_supported`` / ``_supports`` below, which mirror the exact
source lines they wrap).

* ``normalize`` -> ``str(value or "").strip().lower() or None`` -- the normalization step
  shared by Python's ``requested_effort`` and ``clamp_effort`` (there is no standalone
  Python function with this exact signature).
* ``clamp`` -> ``agent.reasoning_effort.clamp_effort``.
* ``model_efforts`` -> ``codex_supported_efforts`` / ``kimi_supported_efforts``.
* ``route`` / ``supports`` -> ``_route_supported`` / ``_supports`` below, which are Python's
  ``route_supported_efforts`` with the single non-pure dependency
  (``managed_reasoning_efforts``) injected as ``managed_local`` data.
* the request-field sections call the real Python functions directly.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_reasoning_effort_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.reasoning_effort import (
    OPENAI_COMPAT_WIRE_EFFORTS,
    clamp_effort,
    clamp_reasoning_config,
    codex_supported_efforts,
    dashscope_preserve_thinking_extras,
    generic_nested_reasoning,
    kimi_supported_efforts,
    ox_alpha_reasoning_extras,
    requested_effort,
    thinking_toggle_extras,
    tokenhub_effort,
)

OUT = Path(__file__).resolve().parent / "fixtures" / "reasoning_effort.json"


# ---- deterministic adapters (mirrored verbatim in Rust) ----------------------

def _normalize(value: str | None) -> str | None:
    """Python's `str(value or "").strip().lower() or None`."""
    return str(value or "").strip().lower() or None


def _route_supported(
    provider: str | None,
    model: str | None,
    api_mode: str | None,
    managed_local: tuple[str, ...] | list[str] | None,
) -> tuple[str, ...]:
    """Python `route_supported_efforts` with the managed-catalog answer injected.

    The real function late-imports ``managed_reasoning_efforts(provider, base_url, model)``;
    here its return value is supplied as ``managed_local`` so the replay stays pure.
    """
    if (provider or "").strip().lower() == "openai-codex":
        supported = codex_supported_efforts(model)
        return (
            (*supported, "ultra")
            if api_mode == "codex_app_server" and "max" in supported
            else supported
        )
    return ("none", *managed_local) if managed_local else OPENAI_COMPAT_WIRE_EFFORTS


def _supports(
    model: str | None,
    effort: str | None,
    provider: str | None,
    api_mode: str | None,
    managed_local: tuple[str, ...] | list[str] | None,
) -> bool:
    """Membership test the request-field decisions perform (`clamped in efforts`)."""
    return str(effort or "").strip().lower() in _route_supported(
        provider, model, api_mode, managed_local
    )


# ---- deterministic cases -----------------------------------------------------

NORMALIZE_CASES = [
    ("spacey-mixed-case", "  HiGH  "),
    ("empty-whitespace", "   "),
    ("none-level", "none"),
]

# name, effort, supported, overrides, expected
CLAMP_CASES = [
    ("verbatim-supported", "high", ["low", "medium", "high"], {}, "high"),
    ("nearest-weaker", "xhigh", ["low", "medium", "high"], {}, "high"),
    ("floor-when-nothing-weaker", "low", ["high", "max"], {}, "high"),
    ("declared-override", "medium", ["low", "high", "max"], {"medium": "high"}, "high"),
    ("none-not-a-target", "minimal", ["none", "low", "medium"], {}, "low"),
]

# name, kind, model
MODEL_EFFORT_CASES = [
    ("astra", "codex", "gpt-6-astra"),
    ("gpt56", "codex", "gpt-5.6-luna"),
    ("legacy", "codex", "gpt-5"),
    ("kimi-k3", "kimi", "k3-256k"),
    ("kimi-k2-era", "kimi", "kimi-k2.6"),
]

# name, provider, model, api_mode, managed_local
ROUTE_CASES = [
    ("codex-app-server-adds-ultra", "openai-codex", "gpt-6-sol", "codex_app_server", None),
    ("managed-local-prefixes-none", "custom", "local-qwen", None, ["low", "high"]),
]

# name, provider, model, api_mode, managed_local, effort
SUPPORTS_CASES = [
    ("ultra-on-app-server", "openai-codex", "gpt-6-sol", "codex_app_server", None, "ultra"),
    ("none-not-on-astra", "openai-codex", "gpt-6-astra", None, None, "none"),
]

# name, config
REQUESTED_CASES = [
    ("disabled", {"enabled": False}),
]

# name, requested
TOKENHUB_CASES = [
    ("unset-defaults-high", None),
]

# name, config
GENERIC_CASES = [
    ("enabled-defaults-medium", {"enabled": True}),
]

# name, config, supported
CLAMP_CONFIG_CASES = [
    ("ultra-clamps-to-max", {"enabled": True, "effort": "ultra"}, list(OPENAI_COMPAT_WIRE_EFFORTS)),
]

# name, config, efforts, overrides, always_emit_toggle
THINKING_CASES = [
    ("disabled", {"enabled": False}, ["low", "medium", "high"], {}, False),
    ("effort-replaces-toggle", {"enabled": True, "effort": "medium"}, ["low", "medium", "high"], {}, False),
]

# name, model
DASHSCOPE_CASES = [
    ("kimi-k26-preserve", "moonshotai/kimi-k2.6"),
]

# name, config, model
OX_ALPHA_CASES = [
    ("xhigh-rounds-up", {"enabled": True, "effort": "xhigh"}, "opencode/x-preview-f-free"),
]


def main() -> None:
    fixtures = {
        "normalize": [
            {"name": name, "value": value, "expected": _normalize(value)}
            for name, value in NORMALIZE_CASES
        ],
        "clamp": [
            {
                "name": name,
                "effort": effort,
                "supported": supported,
                "overrides": overrides,
                "expected": clamp_effort(effort, supported, overrides or None),
            }
            for name, effort, supported, overrides, _expected in CLAMP_CASES
        ],
        "model_efforts": [
            {
                "name": name,
                "kind": kind,
                "model": model,
                "expected": (
                    codex_supported_efforts(model)
                    if kind == "codex"
                    else kimi_supported_efforts(model)
                ),
            }
            for name, kind, model in MODEL_EFFORT_CASES
        ],
        "route": [
            {
                "name": name,
                "provider": provider,
                "model": model,
                "api_mode": api_mode,
                "managed_local": list(managed_local) if managed_local else None,
                "expected": list(_route_supported(provider, model, api_mode, managed_local)),
            }
            for name, provider, model, api_mode, managed_local in ROUTE_CASES
        ],
        "supports": [
            {
                "name": name,
                "provider": provider,
                "model": model,
                "api_mode": api_mode,
                "managed_local": list(managed_local) if managed_local else None,
                "effort": effort,
                "expected": _supports(model, effort, provider, api_mode, managed_local),
            }
            for name, provider, model, api_mode, managed_local, effort in SUPPORTS_CASES
        ],
        "requested": [
            {"name": name, "config": config, "expected": requested_effort(config)}
            for name, config in REQUESTED_CASES
        ],
        "tokenhub": [
            {"name": name, "requested": requested, "expected": tokenhub_effort(requested)}
            for name, requested in TOKENHUB_CASES
        ],
        "generic_nested": [
            {"name": name, "config": config, "expected": generic_nested_reasoning(config)}
            for name, config in GENERIC_CASES
        ],
        "clamp_config": [
            {
                "name": name,
                "config": config,
                "supported": supported,
                "expected": clamp_reasoning_config(config, supported),
            }
            for name, config, supported in CLAMP_CONFIG_CASES
        ],
        "thinking_toggle": [
            {
                "name": name,
                "config": config,
                "efforts": efforts,
                "overrides": overrides,
                "always_emit_toggle": always,
                "extra_body": thinking_toggle_extras(config, efforts, overrides or None, always_emit_toggle=always)[0],
                "top_level": thinking_toggle_extras(config, efforts, overrides or None, always_emit_toggle=always)[1],
            }
            for name, config, efforts, overrides, always in THINKING_CASES
        ],
        "dashscope": [
            {"name": name, "model": model, "expected": dashscope_preserve_thinking_extras(model)}
            for name, model in DASHSCOPE_CASES
        ],
        "ox_alpha": [
            {
                "name": name,
                "config": config,
                "model": model,
                "extra_body": ox_alpha_reasoning_extras(config, model)[0],
                "top_level": ox_alpha_reasoning_extras(config, model)[1],
            }
            for name, config, model in OX_ALPHA_CASES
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
