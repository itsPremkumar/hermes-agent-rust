"""Record deterministic F1 config-language PURE-helper cases from pinned Python.

Source of truth (every impure input is injected, every called helper is real):

* ``hermes_cli/config_language.py::resolve_display_language`` — plugin discovery and
  cache reset are patched to no-ops; the decision it returns is the real
  ``agent/i18n.py::resolve_language_id``.
* ``hermes_cli/config_language.py::display_language_error`` — the user-facing
  refusal for ``hermes config set display.language <value>``.
* ``agent/i18n_layers.py::normalize_language_id`` — lowercase / ``_`` → ``-`` / trim.
* ``agent/i18n.py::supported_languages`` — bundled ∪ injected overlay/pack ids,
  ``en`` first then sorted. The only impure input, ``layered_languages(home)``, is
  injected; ``_current_home`` is pinned to a fake path that is never touched on disk.
* ``agent/i18n.py::_normalize_lang`` — canonical id or the ``en`` fallback.

No filesystem, environment, clock, network, plugin loading or user state is read.
No real secrets appear in the fixture.
"""

from __future__ import annotations

import json
from contextlib import contextmanager
from itertools import count
from pathlib import Path
from unittest.mock import patch

from agent import i18n, i18n_layers as layers
from hermes_cli import config_language as cl
from hermes_cli import plugins as hplugins

OUT = Path(__file__).resolve().parent / "fixtures" / "config_language.json"

_HOME_IDS = count()


@contextmanager
def injected_languages(layered):
    """Inject the overlay/pack language set; pin home to a path that is never read."""
    home = f"/fixture/config-language/{next(_HOME_IDS)}"
    with (
        patch.object(i18n, "_current_home", lambda: home),
        patch.object(layers, "layered_languages", lambda _home: frozenset(layered)),
        patch.object(i18n, "reset_language_cache", lambda: None),
        patch.object(hplugins, "discover_plugins", lambda: None),
    ):
        yield home


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def verdict_of(value, layered, home) -> dict:
    """Compose the recorded helpers; each field comes from a real pinned-Python call."""
    return {
        "supported": list(i18n.supported_languages(home)),
        "normalized": layers.normalize_language_id(value),
        "canonical": cl.resolve_display_language(value),
        "effective": i18n._normalize_lang(value, home),
        "error": cl.display_language_error(value),
    }


def main() -> None:
    cases: list[dict] = []

    # ── agent/i18n_layers.py::normalize_language_id ───────────────────────────────────────────
    for value in ("  ZH_TW ", "English", "français", 7, None):
        cases.append(case(
            "normalize_language_id",
            value=value,
            expected=layers.normalize_language_id(value),
        ))

    # ── agent/i18n.py::supported_languages over the injected layer set ────────────────────────
    for layered in ([], ["pl", "ar", "zz"]):
        with injected_languages(layered) as home:
            cases.append(case(
                "supported_languages",
                layered=layered,
                expected=list(i18n.supported_languages(home)),
            ))

    # ── hermes_cli/config_language.py::resolve_display_language ───────────────────────────────
    for value, layered in (
        ("zh_TW", []),           # regional alias -> bundled zh-hant
        ("pt-br", []),           # regional alias -> bundled pt
        ("pt-BR", ["pt-br"]),    # exact pack id wins over the alias
        ("klingon", []),         # no layer supplies it
        ("  JP  ", []),          # natural alias + whitespace
        ("xx-YY", ["xx"]),       # bare base subtag fallback
        (123, []),               # non-string normalizes to ""
    ):
        with injected_languages(layered):
            cases.append(case(
                "resolve_display_language",
                value=value,
                layered=layered,
                expected=cl.resolve_display_language(value),
            ))

    # ── hermes_cli/config_language.py::display_language_error ─────────────────────────────────
    for value, layered in (
        ("", []),                # empty = auto-detect, always accepted
        ("   ", []),             # whitespace-only = auto-detect
        ("pl", ["pl"]),          # a freshly installed pack is accepted
        ("klingon", []),         # refusal lists the bundled ids
        ("klingon", ["pl", "xx"]),  # refusal lists injected pack ids too
        (None, []),              # non-string truthy str(None) -> refusal with repr None
    ):
        with injected_languages(layered):
            cases.append(case(
                "display_language_error",
                value=value,
                layered=layered,
                expected=cl.display_language_error(value),
            ))

    # ── composed verdict over one injected fact bundle ────────────────────────────────────────
    for value, layered in (
        ("ZH_CN", []),
        ("klingon", ["pl"]),
        ("", []),
    ):
        with injected_languages(layered) as home:
            cases.append(case(
                "language_verdict",
                value=value,
                layered=layered,
                expected=verdict_of(value, layered, home),
            ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
