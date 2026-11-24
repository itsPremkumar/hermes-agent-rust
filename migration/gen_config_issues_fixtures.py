"""Record config-issue fixture cases from the pinned Python source of truth.

Regenerate with (pinned test python, from the repo root):
    <test python> migration/gen_config_issues_fixtures.py

Writes migration/fixtures/config_issues.json. The Rust module
`hermes_contracts::config_issues` replays these in
`rust/hermes_contracts/tests/config_issues_parity.rs`.

REAL Python functions recorded here (nothing reimplemented in this generator):
  - `hermes_cli.config_issues.ConfigIssue` / `_issue` — the severity-bearing issue
    record itself (serialized verbatim from the real dataclass).
  - `hermes_cli.config._require_fields` — the "is missing '<field>' field" message
    template + warning-severity classification.
  - `hermes_cli.config._validate_entry_list` — the `{i}`/`{type}` message-template
    expansion and per-entry severity rule.
  - `hermes_cli.config._validate_custom_providers` — the dict/list/scalar severity
    classification and the sorted-suspicious-root-keys message.
  - `hermes_cli.config._validate_fallback_model` — the dict/list/scalar severity
    classification and the " — fallback will be disabled" suffix rule.
  - `hermes_cli.config.validate_config_structure` — the pure structure composition
    (voice + custom_providers + fallback_model + misplaced-root-key rules). The two
    non-pure callees (`_validate_timezone` uses the host tz database,
    `_validate_quoted_containers` imports the config facade and PyYAML) are patched
    to no-ops at their source module so the recorded subset is deterministic.
  - `hermes_cli.config.print_config_warnings` — the ANSI severity marker rendering
    (`error` -> red cross, else yellow warning).
  - `hermes_cli.auth_error_copy.unknown_provider_hint` — the `[ERROR]`/`[WARNING]`
    severity label plus first-hint-line rendering. Its two impure collaborators
    (`provider_install_hint`, `validate_config_structure`) are faked with facts.

Everything in `facts` is injected. No secrets, credentials, file paths, env values,
clock reads or network calls are recorded: all case inputs are harmless literals.
"""

from __future__ import annotations

import io
import json
import sys
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli import auth_error_copy as aec  # noqa: E402
from hermes_cli import config as cfgmod  # noqa: E402
from hermes_cli import config_value_checks as cvchecks  # noqa: E402
from hermes_cli import left_core_migration as lcm  # noqa: E402
from hermes_cli.config_issues import ConfigIssue  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "config_issues.json"

_CP_FIELDS = [list(pair) for pair in cfgmod._CP_REQUIRED_FIELDS]
_FB_FIELDS = [list(pair) for pair in cfgmod._FB_REQUIRED_FIELDS]
_FB_SINGLE_FIELDS = [list(pair) for pair in cfgmod._FB_SINGLE_REQUIRED_FIELDS]

_CP_NON_DICT = ("warning", "custom_providers[{i}] is not a dict (got {type})", "Each entry should have at minimum: name, base_url")
_FB_NON_DICT = ("error", "fallback_model[{i}] should be a dict, got {type}", "Each entry needs provider + model")


def _issue_dict(issue: ConfigIssue) -> dict:
    return {"severity": issue.severity, "message": issue.message, "hint": issue.hint}


def _facts(config: dict | None = None) -> dict:
    """IssueFacts-shaped input: config plus the top-level key order Python saw."""
    cfg = config or {}
    return {"config": cfg, "config_key_order": list(cfg.keys())}


def _require(fields: list, *, entry: dict, label: str, suffix: str = "") -> list:
    issues: list[ConfigIssue] = []
    cfgmod._require_fields(issues, entry, label, tuple((f, h) for f, h in fields), suffix)
    return [_issue_dict(i) for i in issues]


def _entry_list(entries: list, *, label: str, fields: list, non_dict: tuple) -> list:
    issues: list[ConfigIssue] = []
    cfgmod._validate_entry_list(entries, label, issues, tuple((f, h) for f, h in fields), non_dict=non_dict)
    return [_issue_dict(i) for i in issues]


def _custom_providers(value: object) -> list:
    issues: list[ConfigIssue] = []
    cfgmod._validate_custom_providers(value, issues)
    return [_issue_dict(i) for i in issues]


def _fallback_model(value: object) -> list:
    issues: list[ConfigIssue] = []
    cfgmod._validate_fallback_model(value, issues)
    return [_issue_dict(i) for i in issues]


def _structure(config: dict) -> list:
    """Real validate_config_structure with only its two impure callees silenced."""
    with (
        patch.object(cvchecks, "_validate_timezone", lambda config, issues: None),
        patch.object(cvchecks, "_validate_quoted_containers", lambda config, issues: None),
    ):
        issues = cfgmod.validate_config_structure(config)
    return [_issue_dict(i) for i in issues]


def _render(issues: list) -> dict:
    """Both severity renderings, recorded from their real Python functions."""

    def fake_validate(config=None):
        return [ConfigIssue(i["severity"], i["message"], i["hint"]) for i in issues]

    stderr = io.StringIO()
    with patch.object(cfgmod, "validate_config_structure", fake_validate), redirect_stderr(stderr):
        cfgmod.print_config_warnings()
    warning_text = stderr.getvalue()

    with (
        patch.object(cfgmod, "validate_config_structure", fake_validate),
        patch.object(lcm, "provider_install_hint", lambda name: None),
    ):
        auth_hint_text = aec.unknown_provider_hint("unknown-provider-xyz")
    return {"warning_text": warning_text, "auth_hint_text": auth_hint_text}


def collect() -> dict:
    require_cases = []
    for name, entry, label, fields, suffix in (
        ("require_all_missing", {}, "custom_providers[0]", _CP_FIELDS, ""),
        ("require_with_suffix", {}, "fallback_model", _FB_SINGLE_FIELDS, " — fallback will be disabled"),
        ("require_partial", {"name": "my-provider"}, "custom_providers[0]", _CP_FIELDS, ""),
        ("require_falsy_values", {"name": "", "base_url": 0}, "custom_providers[1]", _CP_FIELDS, ""),
    ):
        require_cases.append(
            {"name": name, "entry": entry, "label": label, "fields": fields, "suffix": suffix,
             "expected": _require(fields, entry=entry, label=label, suffix=suffix)}
        )

    entry_list_cases = []
    for name, entries, label, fields, non_dict in (
        ("entry_non_dict_str", ["x"], "custom_providers", _CP_FIELDS, _CP_NON_DICT),
        ("entry_non_dict_types", [None, True, 3, 1.5, [], "x"], "fallback_model", _FB_FIELDS, _FB_NON_DICT),
        ("entry_dict_missing_fields", [{"name": "n"}, {}], "custom_providers", _CP_FIELDS, _CP_NON_DICT),
        ("entry_mixed", ["x", {"name": "n", "base_url": "u"}, {}], "custom_providers", _CP_FIELDS, _CP_NON_DICT),
    ):
        entry_list_cases.append(
            {"name": name, "entries": entries, "label": label, "fields": fields,
             "non_dict": {"severity": non_dict[0], "message": non_dict[1], "hint": non_dict[2]},
             "expected": _entry_list(entries, label=label, fields=fields, non_dict=non_dict)}
        )

    custom_providers_cases = []
    for name, value in (
        ("cp_dict", {"name": "x"}),
        ("cp_dict_suspicious", {"base_url": "https://example.invalid", "api_key": "placeholder", "model": "m"}),
        ("cp_list", [{"name": "a"}, "bad", {"name": "b", "base_url": "https://example.invalid"}]),
        ("cp_scalar_int", 42),
    ):
        custom_providers_cases.append(
            {"name": name, "facts": _facts(), "value": value, "expected": _custom_providers(value)}
        )

    fallback_model_cases = []
    for name, value in (
        ("fb_list_mixed", [{"provider": "openrouter"}, "bad", {"provider": "p", "model": "m"}]),
        ("fb_scalar_str", "nope"),
        ("fb_dict_missing", {"provider": "openrouter"}),
        ("fb_empty_dict", {}),
    ):
        fallback_model_cases.append(
            {"name": name, "facts": _facts(), "value": value, "expected": _fallback_model(value)}
        )

    structure_inputs = (
        ("structure_clean", {"voice": {"auto_tts_mode": "all", "submit_mode": "direct"}, "model": {"provider": "custom"}}),
        ("structure_misplaced_root", {"base_url": "x", "api_key": "y"}),
        ("structure_cp_without_model", {"custom_providers": [{"name": "n", "base_url": "u"}]}),
        ("structure_fallback_inside_cp", {"custom_providers": {"fallback_model": {"provider": "p"}}}),
        ("structure_voice_and_cp", {
            "voice": {"auto_tts_mode": "auto"},
            "custom_providers": [{"name": "n"}],
            "model": {"provider": "custom"},
        }),
    )
    structure_cases = [
        {"name": name, "facts": _facts(config), "expected": _structure(config)}
        for name, config in structure_inputs
    ]

    rendering_inputs = (
        ("render_error", [{"severity": "error", "message": "bad value", "hint": "fix it"}]),
        ("render_warning_multiline_hint", [
            {"severity": "warning", "message": "quoted value", "hint": "Line one\nLine two"}
        ]),
        ("render_empty_hint", [{"severity": "error", "message": "no hint", "hint": ""}]),
        ("render_mixed", [
            {"severity": "error", "message": "first", "hint": "fix first"},
            {"severity": "warning", "message": "second", "hint": "fix second"},
        ]),
    )
    rendering_cases = [
        {"name": name, "issues": issues, **_render(issues)}
        for name, issues in rendering_inputs
    ]

    return {
        "scope_notes": (
            "Pure config-issue helpers replayed from hermes_cli.config._require_fields / "
            "_validate_entry_list / _validate_custom_providers / _validate_fallback_model / "
            "validate_config_structure (pure subset: the tz-database and quoted-container "
            "validators are no-op patched), plus the severity renderings in "
            "config.print_config_warnings and auth_error_copy.unknown_provider_hint. "
            "config_issues.ConfigIssue/_issue and config_value_checks._validate_voice are "
            "already ported by config_diagnostics.rs and are reused there, not duplicated."
        ),
        "tables": {
            "known_root_keys": sorted(cfgmod._KNOWN_ROOT_KEYS),
            "custom_provider_like_fields": sorted(cfgmod._CUSTOM_PROVIDER_LIKE_FIELDS),
        },
        "require_cases": require_cases,
        "entry_list_cases": entry_list_cases,
        "custom_providers_cases": custom_providers_cases,
        "fallback_model_cases": fallback_model_cases,
        "structure_cases": structure_cases,
        "rendering_cases": rendering_cases,
    }


SECTIONS = (
    "require_cases",
    "entry_list_cases",
    "custom_providers_cases",
    "fallback_model_cases",
    "structure_cases",
    "rendering_cases",
)


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    total = sum(len(data[key]) for key in SECTIONS)
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
