"""Record deterministic F1 config-defaults-auxiliary PURE-helper cases from pinned Python.

Source of truth (the sole real helper in the module):

* ``hermes_cli/config_defaults_auxiliary.py::_aux`` — the pure-data factory for the
  ``DEFAULT_CONFIG["auxiliary"]`` per-task blocks. It builds a standard model block,
  appends the ``reasoning_effort`` key only when the flag is truthy, then overlays the
  ``**extra`` keywords (which may override any standard key, including ``extra_body``).

Every case is a direct, side-effect-free call to ``_aux`` with fully injected facts
(timeout, reasoning flag, extra mapping). No filesystem, environment, clock, network,
real secrets or user state: the one ``api_key`` present is the literal ``"dummy-key"``
placeholder. The default-block cases mirror the real calls in
``hermes_cli/config_defaults.py`` (vision, compression, memory_query_rewrite, curator,
MoA, ...); the remaining cases pin override and pass-through behaviour.
"""

from __future__ import annotations

import json
from pathlib import Path

from hermes_cli.config_defaults_auxiliary import _aux

OUT = Path(__file__).resolve().parent / "fixtures" / "config_defaults_auxiliary.json"


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def call(timeout, reasoning_effort=True, extra=None) -> dict:
    """Invoke the real factory with injected facts only (no ambient state)."""
    return _aux(timeout, reasoning_effort=reasoning_effort, **(extra or {}))


# (tag, timeout, reasoning_effort, extra) — every entry is a real `_aux` call.
BLOCK_CASES = [
    # The standard block used across most auxiliary tasks.
    ("standard_block_120", 120, True, {}),
    ("approval_block_30", 30, True, {}),
    ("curator_block_600", 600, True, {}),
    ("monitor_block_60", 60, True, {}),
    # reasoning_effort=False omits the key entirely (MoA slots / memory rewrite).
    ("memory_query_rewrite_omit_effort", 8, False, {}),
    ("moa_reference_omit_effort", 900, False, {}),
    ("moa_aggregator_omit_effort", 900, False, {}),
    # **extra keys appended after the standard ones.
    ("vision_download_timeout", 120, True, {"download_timeout": 30}),
    ("compression_no_progress_none", 120, True, {"no_progress_timeout": None}),
    ("vision_provider_model_override", 120, True,
     {"provider": "openrouter", "model": "google/gemini-vision"}),
    ("managed_default_override", 600, True,
     {"provider": "nous", "model": "nous-small"}),
    ("extra_body_override", 30, True, {"extra_body": {"max_tokens": 64, "temperature": 0.2}}),
    ("base_url_and_empty_key", 60, True,
     {"base_url": "https://base.example/v1", "api_key": ""}),
    ("omit_effort_with_extra", 20, False, {"api_mode": "chat_completions"}),
    ("multiple_extra_keys", 180, True,
     {"foo": "bar", "baz": 123, "flag": True, "nothing": None}),
    ("nested_and_list_values", 120, True,
     {"weird-key": [1, 2, 3], "nested": {"a": {"b": False}}}),
    ("extra_bool_overrides", 1, True, {"enabled": False, "prefer_fast_model": True}),
    # timeout is assigned verbatim: edge shapes pin the no-coercion pass-through.
    ("zero_timeout", 0, True, {}),
    ("none_timeout_passthrough", None, True, {}),
    ("string_timeout_passthrough", "30", True, {}),
]

# Representative fact bundles for the composed verdict (k=2 subsets of the above).
VERDICT_CASES = [
    ("verdict_standard", 120, True, {}),
    ("verdict_omit_effort_with_extra", 900, False, {"provider": "nous", "model": "nous-small"}),
    ("verdict_full_override", 30, False,
     {"provider": "custom", "model": "vendor/x", "base_url": "https://b.example/v1",
      "api_key": "dummy-key", "extra_body": {"temperature": 0.2, "top_p": 0.9}}),
]


def main() -> None:
    cases: list[dict] = []

    for tag, timeout, reasoning_effort, extra in BLOCK_CASES:
        cases.append(case(
            "aux_block", tag=tag,
            timeout=timeout, reasoning_effort=reasoning_effort, extra=extra,
            expected=call(timeout, reasoning_effort, extra),
        ))

    for tag, timeout, reasoning_effort, extra in VERDICT_CASES:
        facts = {"timeout": timeout, "reasoning_effort": reasoning_effort, "extra": extra}
        cases.append(case(
            "aux_defaults_verdict", tag=tag, facts=facts,
            expected={"block": call(timeout, reasoning_effort, extra)},
        ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
