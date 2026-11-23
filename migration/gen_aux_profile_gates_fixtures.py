"""Record deterministic F3 auxiliary profile-gate PURE decisions from pinned Python.

Every case drives a REAL helper from ``agent/auxiliary_profile_gates.py``. That
module has exactly two functions and one constant (verified by grep):

* ``PROFILE_REASONING_KEYS`` — the reasoning wire-control key set.
* ``contains_profile_reasoning_fields`` — the recursive, dict-only membership
  test whose inline rule is ``str(key).strip().lower() in PROFILE_REASONING_KEYS``.
* ``profile_forwards_max_tokens`` — the provider-profile ``max_tokens`` gate.
  Its only impure seam is the lazy ``providers.get_provider_profile`` lookup,
  which is injected as a fixed result/raiser here; nothing reads config, env,
  clock, filesystem, network or credentials.

Run with the pinned test python:
    <test python> migration/gen_aux_profile_gates_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_profile_gates as apg  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_profile_gates.json"


def _forwards(kind: str) -> bool:
    """Drive the real ``profile_forwards_max_tokens`` with an injected lookup."""
    import providers  # imported lazily so this generator stays light at import time

    if kind == "raises":
        ctx = patch.object(providers, "get_provider_profile", side_effect=RuntimeError("injected discovery failure"))
    elif kind == "none":
        ctx = patch.object(providers, "get_provider_profile", return_value=None)
    elif kind == "yes":
        ctx = patch.object(
            providers, "get_provider_profile", return_value=SimpleNamespace(forwards_max_tokens=True)
        )
    elif kind == "no":
        ctx = patch.object(
            providers, "get_provider_profile", return_value=SimpleNamespace(forwards_max_tokens=False)
        )
    else:  # pragma: no cover - generator input guard
        raise ValueError(f"unknown lookup kind: {kind}")
    with ctx:
        return apg.profile_forwards_max_tokens("demo-provider")


def _verdict_name(contains: bool, forwards: bool) -> str:
    return {
        (False, False): "none",
        (True, False): "reasoning_only",
        (False, True): "max_tokens_only",
        (True, True): "both",
    }[(contains, forwards)]


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── reasoning-key rules (8) ─────────────────────────────────────────────────
    # No standalone helper exists for the inline rule; drive it through the real
    # recursive helper with {key: None} so the expectation comes from pinned code.
    key_cases = [
        ("exact_reasoning", "reasoning"),
        ("normalize_case_and_whitespace", "  ReasonIng_Effort  "),
        ("upper_thinking", "THINKING"),
        ("thinking_config", "thinking_config"),
        ("compact_thinkingconfig", "THINKINGCONFIG"),
        ("enable_thinking", "enable_thinking"),
        ("non_key_max_tokens", "max_tokens"),
        ("empty_after_strip", "  "),
    ]
    f["reasoning_key_rules"] = [
        {
            "name": name,
            "facts": {"key": key},
            "expected": {"is_reasoning_key": apg.contains_profile_reasoning_fields({key: None})},
        }
        for name, key in key_cases
    ]

    # ── recursive payload checks (8) ────────────────────────────────────────────
    payloads = [
        ("empty_object", {}),
        ("non_dict_list", [{"reasoning": 1}]),
        ("non_dict_string", "reasoning"),
        ("flat_no_reasoning", {"max_tokens": 128, "temperature": 0.7}),
        ("flat_reasoning", {"reasoning": {"effort": "high"}}),
        ("nested_thinking_budget", {"extra_body": {"THINKING_BUDGET": 512}}),
        ("deep_verbosity", {"a": {"b": {"c": {"verbosity": "high"}}}}),
        ("list_not_recursed", {"items": [{"reasoning": 1}], "max_tokens": 8}),
    ]
    f["contains_reasoning_fields"] = [
        {
            "name": name,
            "facts": {"value": value},
            "expected": {"contains": apg.contains_profile_reasoning_fields(value)},
        }
        for name, value in payloads
    ]

    # ── profile max_tokens gate (4) ─────────────────────────────────────────────
    forward_cases = [
        ("lookup_raises", "raises", False, False, False),
        ("no_profile", "none", True, False, False),
        ("forwards_true", "yes", True, True, True),
        ("forwards_false", "no", True, True, False),
    ]
    f["forwards_max_tokens_gate"] = [
        {
            "name": name,
            "facts": {
                "profile_lookup_ok": lookup_ok,
                "profile_present": present,
                "forwards_max_tokens": forwards,
            },
            "expected": {"forwards": _forwards(kind)},
        }
        for name, kind, lookup_ok, present, forwards in forward_cases
    ]

    # ── combined gate verdict (4) ───────────────────────────────────────────────
    combined = [
        ("both", {"reasoning": {"effort": "high"}}, "yes", True, True, True),
        ("none", {"max_tokens": 10}, "no", True, True, False),
        ("reasoning_only", {"think": True}, "none", True, False, False),
        ("max_tokens_only", {"temperature": 0.5}, "yes", True, True, True),
    ]
    f["combined_verdict"] = []
    for name, payload, kind, lookup_ok, present, forwards in combined:
        contains = apg.contains_profile_reasoning_fields(payload)
        gated = _forwards(kind)
        f["combined_verdict"].append(
            {
                "name": name,
                "facts": {
                    "payload": payload,
                    "provider_norm": "demo-provider",
                    "profile_lookup_ok": lookup_ok,
                    "profile_present": present,
                    "profile_forwards_max_tokens": forwards,
                },
                "expected": {
                    "contains_reasoning_fields": contains,
                    "forwards_max_tokens": gated,
                    "verdict": _verdict_name(contains, gated),
                },
            }
        )

    total = sum(len(v) for v in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
