"""Record deterministic F1 config-defaults-voice PURE-helper cases from pinned Python.

Sources of truth (both real, both side-effect-free):

* ``hermes_cli/config_defaults_voice.py::VOICE_DEFAULTS`` — the module has **no functions**;
  this mapping is its entire content and is the canonical voice defaults block. It is ported
  as ``voice_defaults_block``.
* ``hermes_cli/voice.py`` — ``voice_record_key_from_config``,
  ``normalize_voice_record_key_for_prompt_toolkit``, ``pt_key_to_sequence`` and
  ``format_voice_record_key_for_status`` are the closest real pure helpers that decide the
  shipped voice default ``record_key = "ctrl+b"`` over injected facts. These are the helpers
  the Rust module ports for the "decisions over injected facts" part of the slice.

Every case is a direct call to a real Python helper with fully injected inputs. No filesystem,
environment, clock, network, real secrets or user state. The one platform-dependent input in
the pinned normalizer (``sys.platform == "darwin"``) is recorded as the real fact observed on
this host and injected into the Rust port; it is never faked here.
"""

from __future__ import annotations

import copy
import json
import sys
from pathlib import Path
from typing import Any

from hermes_cli.config_defaults_voice import VOICE_DEFAULTS
from hermes_cli.voice import (
    format_voice_record_key_for_status,
    normalize_voice_record_key_for_prompt_toolkit,
    pt_key_to_sequence,
    voice_record_key_from_config,
)

OUT = Path(__file__).resolve().parent / "fixtures" / "config_defaults_voice.json"

# Real host fact; the pinned normalizer reads sys.platform internally for Alt+C/D/L.
IS_DARWIN = sys.platform == "darwin"


def case(kind: str, tag: str, **fields: Any) -> dict:
    return {"kind": kind, "tag": tag, **fields}


# The canonical defaults block (recorded once; the Python object is pure data).
DEFAULT_BLOCK_CASES = ["canonical_defaults"]

# (tag, injected cfg mapping) — every entry is a real voice_record_key_from_config call.
RECORD_KEY_CASES = [
    ("normal", {"voice": {"record_key": "ctrl+b"}}),
    ("nested_extra_keys", {"voice": {"record_key": "alt+space", "beep_enabled": False}, "model": "x"}),
    ("override_non_string", {"voice": {"record_key": 7}}),
    ("missing_voice_section", {}),
    ("scalar_voice_bool", {"voice": True}),
    ("scalar_voice_string", {"voice": "ctrl+b"}),
]

# (tag, injected raw value) — every entry is a real normalizer call.
NORMALIZE_CASES = [
    ("shipped_default", "ctrl+b"),
    ("control_alias_space", "control+space"),
    ("return_alias", "ctrl+return"),
    ("alt_space", "alt+space"),
    ("opt_delete_alias", "opt+delete"),
    ("alt_c_reserved_off_host", "alt+c"),
    ("ctrl_c_always_reserved", "ctrl+c"),
    ("super_family_fallback", "cmd+b"),
    ("typo_named_key", "ctrl+spcae"),
    ("non_string_fallback", 7),
]

# (tag, injected pt key) — every entry is a real pt_key_to_sequence call.
PT_SEQUENCE_CASES = [
    ("ctrl_key", "c-b"),
    ("alt_key", "a-v"),
    ("alt_empty_key", "a-"),
]

# (tag, injected raw value) — every entry is a real format_voice_record_key_for_status call.
FORMAT_CASES = [
    ("default_label", "ctrl+b"),
    ("alt_space_label", "alt+space"),
    ("named_key_label", "ctrl+return"),
]

# (tag, cfg, record_key, pt_key) — composed from the real helpers above.
VERDICT_CASES = [
    ("shipped_defaults", {"voice": {"record_key": "ctrl+b"}}, "ctrl+b", "c-b"),
    ("alt_binding", {"voice": {"record_key": "alt+space"}}, "alt+space", "a-v"),
]


def verdict(config: Any, record_key: Any, pt_key: Any) -> dict:
    """Compose the four real pure helpers into the Rust verdict shape."""
    return {
        "defaults_block": copy.deepcopy(VOICE_DEFAULTS),
        "config_record_key": voice_record_key_from_config(config),
        "normalized_pt_key": normalize_voice_record_key_for_prompt_toolkit(record_key),
        "pt_sequence": list(pt_key_to_sequence(pt_key)),
        "status_label": format_voice_record_key_for_status(record_key),
    }


def main() -> None:
    cases: list[dict] = []

    for tag in DEFAULT_BLOCK_CASES:
        cases.append(case("voice_defaults_block", tag, expected=copy.deepcopy(VOICE_DEFAULTS)))

    for tag, config in RECORD_KEY_CASES:
        cases.append(case(
            "voice_record_key_from_config", tag,
            config=config, expected=voice_record_key_from_config(config),
        ))

    for tag, raw in NORMALIZE_CASES:
        cases.append(case(
            "normalize_voice_record_key_for_prompt_toolkit", tag,
            record_key=raw, is_darwin=IS_DARWIN,
            expected=normalize_voice_record_key_for_prompt_toolkit(raw),
        ))

    for tag, pt_key in PT_SEQUENCE_CASES:
        cases.append(case(
            "pt_key_to_sequence", tag,
            pt_key=pt_key, expected=list(pt_key_to_sequence(pt_key)),
        ))

    for tag, raw in FORMAT_CASES:
        cases.append(case(
            "format_voice_record_key_for_status", tag,
            record_key=raw, is_darwin=IS_DARWIN,
            expected=format_voice_record_key_for_status(raw),
        ))

    for tag, config, record_key, pt_key in VERDICT_CASES:
        cases.append(case(
            "voice_defaults_verdict", tag,
            facts={
                "config": config,
                "record_key": record_key,
                "pt_key": pt_key,
                "is_darwin": IS_DARWIN,
            },
            expected=verdict(config, record_key, pt_key),
        ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
