"""Record deterministic F1 config-set-scalars PURE-helper cases from pinned Python.

Source of truth (every call below is side-effect-free with all facts injected):

* ``hermes_cli/config_set_scalars.py::_coerce_int`` — clean integer literals.
* ``hermes_cli/config_set_scalars.py::_coerce_float`` — round-trip-preserving
  floats; NaN/inf and over-precise decimals are rejected.
* ``hermes_cli/config_set_scalars.py::_SCALAR_WORDS`` / ``_quoted_bool`` — the
  bool/null word table and the shell-quoted boolean rescue.
* ``hermes_cli/config.py::_coerce_config_set_value`` — the composition order.
  Its three impure seams are injected, never reimplemented here:
  ``_default_value_for_key`` (returns an injected default of the chosen type),
  ``_looks_structured_value`` (returns the injected answer) and
  ``yaml.safe_load`` (returns the input string, i.e. the "quoted scalar"
  outcome). ``_exit_invalid`` is patched as a guard: with ``safe_load`` patched
  to a scalar it can never be reached. The real function is still the one that
  decides every recorded verdict.

No filesystem, environment, clock, network, logger or user state is read by the
recorded decisions. No real secrets appear in the fixture.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli import config as cfg  # noqa: E402
from hermes_cli import config_set_scalars as css  # noqa: E402

OUT = Path(__file__).resolve().parent / "fixtures" / "config_set_scalars.json"

# Concrete defaults standing in for ``_default_value_for_key``; only their
# isinstance(str)/isinstance(bool) shape matters to the real function.
_DEFAULTS = {"string": "example", "bool": False, "other": 0}


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def verdict_of(key: str, value: str, default_kind: str, value_is_structured: bool) -> dict:
    """Run the REAL ``_coerce_config_set_value`` with its three seams injected."""
    reached_yaml: list[bool] = []

    def fake_safe_load(text):
        reached_yaml.append(True)
        return text  # the "quoted literal" outcome: store the string verbatim

    def fail_invalid(msg):
        raise AssertionError(f"unexpected _exit_invalid: {msg}")

    with patch.object(cfg, "_default_value_for_key", lambda _key: _DEFAULTS[default_kind]), \
         patch.object(cfg, "_looks_structured_value", lambda _value: value_is_structured), \
         patch.object(cfg.yaml, "safe_load", fake_safe_load), \
         patch.object(cfg, "_exit_invalid", fail_invalid):
        stored = cfg._coerce_config_set_value(key, value)

    return {"value": stored, "deferred_to_yaml": bool(reached_yaml)}


def main() -> None:
    cases: list[dict] = []

    # ── _coerce_int ──────────────────────────────────────────────────────────────────────────
    for value in ("42", "-17", "1_000", " 23 ", "3.5"):
        cases.append(case("coerce_int", value=value, expected=css._coerce_int(value)))

    # ── _coerce_float ────────────────────────────────────────────────────────────────────────
    for value in (
        "3.14",
        "0.1",
        "1e3",
        "nan",
        # Exactly the binary value of 0.1 written out in full: Python keeps it a
        # string because float() would lose the written precision.
        "0.1000000000000000055511151231257827021181583404541015625",
        "1_000.5",
    ):
        cases.append(case("coerce_float", value=value, expected=css._coerce_float(value)))

    # ── _SCALAR_WORDS ────────────────────────────────────────────────────────────────────────
    for lower in ("true", "off", "null", "maybe"):
        cases.append(case(
            "scalar_word",
            lower=lower,
            expected={
                "matched": lower in css._SCALAR_WORDS,
                "value": css._SCALAR_WORDS.get(lower),
            },
        ))

    # ── _quoted_bool ─────────────────────────────────────────────────────────────────────────
    for stripped in ("'no'", '"TRUE"', "true"):
        cases.append(case("quoted_bool", stripped=stripped, expected=css._quoted_bool(stripped)))

    # ── composed _coerce_config_set_value scalar branch ──────────────────────────────────────
    for key, value, default_kind, structured in (
        # string defaults are stored verbatim, so "true" never becomes a bool
        ("model.default", "true", "string", False),
        # scalar words apply to every non-string default
        ("agent.max_turns", "true", "bool", False),
        # shell-quoted bool rescue only on a bool-typed key
        ("gateway.strict", '"true"', "bool", False),
        # int wins over float
        ("agent.max_turns", "42", "other", False),
        # float when int fails
        ("display.scale", "3.5", "other", False),
        # structured "model" literal bypasses the string-default fast path and
        # falls through to the (deferred) YAML branch
        ("model", "[1, 2]", "string", True),
    ):
        default = _DEFAULTS[default_kind]
        cases.append(case(
            "scalar_verdict",
            key=key,
            value=value,
            default_is_string=isinstance(default, str),
            default_is_bool=isinstance(default, bool),
            value_is_structured=structured,
            expected=verdict_of(key, value, default_kind, structured),
        ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
