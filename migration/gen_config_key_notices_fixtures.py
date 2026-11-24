"""Record deterministic F1 config-key-notices PURE-helper cases from pinned Python.

Source of truth (every expected value comes from a REAL call; nothing invented):

* ``hermes_cli/config_key_notices.py::unknown_subkey_refusal`` — the sole helper
  in that module; the pre-write refusal for a wrong-prefix config key.
* ``hermes_cli/colors.py::color`` — the ANSI rendering seam the module calls.
  Its impure ``should_use_color()`` (NO_COLOR/TERM/isatty) is patched to the
  injected ``use_color`` fact, so both the plain and coloured byte output are
  recorded without touching the process environment or a TTY.
* ``hermes_cli/config.py::_print_unknown_key_notice`` — the sibling post-write
  notice in the same feature area. Its ``print`` calls are captured as data;
  the ``len(_split_key_path(key)) == 1`` branch is recorded as ``top_level``.

No filesystem, environment, clock, network, logger or real secret is touched.
Keys and suggestions are synthetic injected strings, so fixtures are
platform-independent. No real credentials appear anywhere in the output.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

from hermes_cli import colors, config as cfg
from hermes_cli import config_key_notices as ckn

OUT = Path(__file__).resolve().parent / "fixtures" / "config_key_notices.json"

CODE_OF = {
    "Red": colors.Colors.RED,
    "Yellow": colors.Colors.YELLOW,
    "Dim": colors.Colors.DIM,
}


def with_color(use_color: bool, fn, *args):
    """Run a real helper with its only impure decision injected."""
    with patch.object(colors, "should_use_color", lambda: use_color):
        return fn(*args)


def facts_for(
    key: str,
    suggestion: str | None = None,
    use_color: bool = False,
    top_level: bool = False,
) -> dict:
    return {
        "key": key,
        "suggestion": suggestion,
        "use_color": use_color,
        "top_level": top_level,
    }


def refusal_case(key: str, suggestion: str | None, use_color: bool) -> dict:
    facts = facts_for(key, suggestion, use_color)
    return {
        "kind": "unknown_subkey_refusal",
        "facts": facts,
        "expected": with_color(use_color, ckn.unknown_subkey_refusal, key, suggestion),
    }


def verdict_case(key: str, suggestion: str | None, use_color: bool) -> dict:
    """Collect both notices from one injected fact bundle."""
    top_level = len(cfg._split_key_path(key)) == 1
    with patch("builtins.print") as printed:
        refusal = with_color(use_color, ckn.unknown_subkey_refusal, key, suggestion)
        with patch.object(colors, "should_use_color", lambda: use_color):
            cfg._print_unknown_key_notice(key, suggestion)
        notice_lines = [call.args[0] for call in printed.call_args_list]
    return {
        "kind": "notice_verdict",
        "facts": facts_for(key, suggestion, use_color, top_level),
        "expected": {
            "refusal": refusal,
            "refusal_lines": refusal.split("\n"),
            "has_suggestion": bool(suggestion),
            "notice_lines": notice_lines,
        },
    }


def main() -> None:
    cases: list[dict] = []

    # ── notice_line: the color seam, 6 cases ─────────────────────────────────────────────
    for color_name in ("Red", "Yellow", "Dim"):
        for use_color in (False, True):
            text = "  Did you mean: stt.provider" if color_name == "Yellow" else "sample line"
            cases.append({
                "kind": "notice_line",
                "color": color_name,
                "text": text,
                "use_color": use_color,
                "expected": with_color(use_color, colors.color, text, CODE_OF[color_name]),
            })

    # ── unknown_subkey_refusal: 12 cases ──────────────────────────────────────────────────
    for key, suggestion, use_color in (
        ("gateway.discord.foo", "discord.foo", False),   # the #112003 wrong-prefix case
        ("gateway.discord.foo", "discord.foo", True),    # byte-exact ANSI variant
        ("agent.gateway.strict", "gateway.strict", False),
        ("model.temperature", None, False),              # no did-you-mean line
        ("custom_root", None, True),
        ("custom_root", "", False),                     # empty suggestion is falsy
        ("stt.providr", "stt.provider", False),
        ("weird 'quoted' key", "quoted.key", True),      # verbatim quote interpolation
        ("emoji.🔑", "emoji.key", False),                 # unicode key
        ("my\\.key", None, False),                       # CLI escaped-dot syntax, displayed raw
        ("", "x", False),                                # empty key is still interpolated
        ("line\nbreak", "ok", True),                     # newline inside an injected key
    ):
        cases.append(refusal_case(key, suggestion, use_color))

    # ── notice_verdict: composed cases, 4 ─────────────────────────────────────────────────
    for key, suggestion, use_color in (
        ("gateway.discord.foo", "discord.foo", False),
        ("custom_root", None, False),                    # top-level footer
        ("custom_root", "custm_root", True),
        ("stt.providr", "stt.provider", True),           # nested footer, coloured
    ):
        cases.append(verdict_case(key, suggestion, use_color))

    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"cases": cases}, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
