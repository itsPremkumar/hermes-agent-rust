"""Record config-section-guard fixture cases from the pinned Python source of truth.

Regenerate with (pinned test python, from the repo root):
    <test python> migration/gen_config_section_guard_fixtures.py

Writes migration/fixtures/config_section_guard.json. The Rust module
`hermes_config::config_section_guard` replays these in
`rust/hermes_config/tests/config_section_guard_parity.rs`.

REAL Python function recorded here (nothing reimplemented in this generator):
  - `hermes_cli.config_section_guard._guard_section_overwrite` — the sole helper in
    the source module. It decides whether a single-segment `config set` key may
    overwrite a whole config section, redirects the bare `model` shorthand, and
    emits the exact refusal/notice copy.

The real helper is not pure: it `print`s notices to stdout/stderr and terminates
via `hermes_cli.config._exit_invalid` (stderr + `sys.exit(1)`) or `sys.exit(1)`.
This generator captures those side effects as data — `returned_key`, `stdout`,
`stderr`, `exit_code` — by redirecting `sys.stdout`/`sys.stderr` into `StringIO`
and catching `SystemExit`. The Rust port returns the same data as a `GuardVerdict`
instead of performing I/O or exiting. No collaborator is faked or reimplemented:
`_exit_invalid` is the real function, and its late import is left intact.

Every case input is a harmless literal. No secrets, credentials, file paths, env
values, clock reads or network calls are recorded.
"""

from __future__ import annotations

import io
import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli import config_section_guard as guardmod  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "config_section_guard.json"


def _record(key: str, value: object, user_config: dict, force: bool) -> dict:
    """Run the real helper, capturing its side effects as verdict data."""
    out, err = io.StringIO(), io.StringIO()
    returned: str | None = None
    exit_code: int | None = None
    with patch.object(sys, "stdout", out), patch.object(sys, "stderr", err):
        try:
            returned = guardmod._guard_section_overwrite(key, value, user_config, force)
        except SystemExit as exc:
            exit_code = exc.code
    return {
        "returned_key": returned,
        "stdout": out.getvalue(),
        "stderr": err.getvalue(),
        "exit_code": exit_code,
    }


# (name, key, value, user_config, force)
_CASES = (
    # --- pass-through: no section to overwrite -------------------------------
    ("model_scalar_no_section", "model", "gpt-4o", {}, False),
    ("other_scalar_no_section", "display", "dark", {}, False),
    ("dotted_key_with_section", "model.default", "x", {"model": {"default": "old"}}, False),
    ("existing_scalar_not_section", "display", "dark", {"display": "old"}, False),
    ("existing_null_not_section", "display", "dark", {"display": None}, False),
    ("existing_list_not_section", "display", "dark", {"display": ["a"]}, False),
    ("model_dict_no_existing_section", "model", {"default": "x"}, {}, False),

    # --- model container under the bare shorthand: fatal refusal ------------
    ("model_dict_over_section", "model", {"default": "x"}, {"model": {"provider": "openai", "default": "old"}}, False),
    ("model_list_over_section", "model", ["a", "b"], {"model": {"default": "old"}}, False),
    ("model_list_no_existing_section", "model", ["a"], {}, False),
    ("model_dict_over_empty_section", "model", {"a": 1}, {"model": {}}, False),

    # --- model shorthand on an existing section (redirect / force replace) --
    ("model_scalar_redirect", "model", "new-id", {"model": {"provider": "openai", "default": "old"}}, False),
    ("model_scalar_redirect_empty", "model", "x", {"model": {}}, False),
    ("model_scalar_force", "model", "new-id", {"model": {"provider": "openai", "default": "old"}}, True),
    ("model_dict_force", "model", {"default": "x"}, {"model": {"provider": "openai"}}, True),
    ("model_list_force", "model", ["a"], {"model": {"default": "old"}}, True),

    # --- other sections: fatal refusal for a scalar without --force ---------
    ("section_scalar_refused", "display", "dark", {"display": {"skin": "ares", "language": "en"}}, False),
    ("section_scalar_force", "display", "dark", {"display": {"skin": "ares"}}, True),
    ("section_empty_scalar_refused", "tools", "x", {"tools": {}}, False),
    ("section_many_subkeys", "gateway", "x", {"gateway": {f"k{i}": i for i in range(10)}}, False),
    ("section_list_value_refused", "agent", ["a", "b"], {"agent": {"foo": 1}}, False),
    ("section_dict_value_refused", "agent", {"x": 1}, {"agent": {"foo": 1}}, False),
    ("section_null_value_refused", "agent", None, {"agent": {"foo": 1}}, False),
    ("section_string_repr_quotes", "display", "it's", {"display": {"skin": "x"}}, False),
    ("section_string_repr_newline", "display", "line1\nline2", {"display": {"skin": "x"}}, False),
)


def collect() -> dict:
    cases = []
    for name, key, value, user_config, force in _CASES:
        cases.append(
            {
                "name": name,
                "facts": {
                    "key": key,
                    "value": value,
                    "user_config": user_config,
                    "force": force,
                },
                "expected": _record(key, value, user_config, force),
            }
        )
    return {
        "scope_notes": (
            "Pure section-presence/guard decisions replayed from the real "
            "hermes_cli.config_section_guard._guard_section_overwrite. Its stdout/stderr "
            "prints and SystemExit calls are captured as GuardVerdict data; the real "
            "_exit_invalid late import is left intact. No fs/env/clock/network."
        ),
        "source_function": "hermes_cli.config_section_guard._guard_section_overwrite",
        "cases": cases,
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(data['cases'])} cases)")


if __name__ == "__main__":
    main()
