"""Record config-diagnostics fixtures from the pinned Python source of truth.

Regenerate with (pinned test python, from the repo root):
    <test python> migration/gen_config_diagnostics_fixtures.py

Writes migration/fixtures/config_diagnostics.json. Rust
`hermes_contracts::config_diagnostics` replays these in
`rust/hermes_contracts/tests/config_diagnostics_parity.rs`.

Real functions recorded (no reimplementation in this generator):
  - `hermes_cli.config_check_diagnostics.config_check_diagnostics` — the whole
    composition and BOTH message renderings (`"{message}. {hint}."` and the
    disabled-platform-plugin line). Its four local-import collaborators are
    patched with fact-backed fakes so the function reads no real config, plugin
    manifest, .env value or clock.
  - `hermes_cli.config_issues.ConfigIssue` / `_issue` — the severity-bearing
    issue record (serialized verbatim from the real dataclass).
  - `hermes_cli.config_value_checks._validate_voice` — pure voice issue
    classification (called by the real function above).
  - `hermes_cli.toolset_validation.validate_platform_toolsets` — pure toolset
    warning classification; its registry-facing helpers (`_platform_default_toolset`,
    `_platform_default_is_valid`, `is_known_platform_bundle`) are patched with
    fact-backed fakes; `parse_platform_toolsets_value` runs for real.

Everything in `facts` is injected. No secrets are recorded: env values are fake
markers such as "set"/"" and every fixture is deterministic.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli import config as cfgmod  # noqa: E402
from hermes_cli import plugins_discovery as pdisc  # noqa: E402
from hermes_cli import toolset_validation as tv  # noqa: E402
from hermes_cli.config_check_diagnostics import config_check_diagnostics  # noqa: E402
from hermes_cli.config_issues import ConfigIssue  # noqa: E402
from hermes_cli.config_value_checks import _validate_voice  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "config_diagnostics.json"

_REAL_VALIDATE_TOOLSETS = tv.validate_platform_toolsets


def _facts(config: dict | None = None, **overrides) -> dict:
    """A complete DiagnosticsFacts-shaped dictionary with harmless defaults."""
    facts: dict = {
        "config": config or {},
        "valid_toolsets": [],
        "allowed_toolsets": [],
        "platform_defaults": {},
        "known_platforms": [],
        "registered_platforms": [],
        "bundled_platforms": [],
        "disabled_plugins": [],
        "env_values": {},
    }
    facts.update(overrides)
    return facts


def _issue_dict(issue: ConfigIssue) -> dict:
    return {"severity": issue.severity, "message": issue.message, "hint": issue.hint}


def _voice(facts: dict) -> dict:
    issues: list[ConfigIssue] = []
    _validate_voice(facts["config"], issues)
    return {
        "issues": [_issue_dict(i) for i in issues],
        "lines": [f"{i.message}. {i.hint}." for i in issues],
    }


def _toolset_warnings(facts: dict) -> list[str]:
    """Call the REAL validate_platform_toolsets with injected registry facts."""
    valid = set(facts["valid_toolsets"])
    allowed_pairs = {tuple(pair) for pair in facts["allowed_toolsets"]}
    defaults = facts["platform_defaults"]
    known = set(facts["known_platforms"])
    registered = set(facts["registered_platforms"])

    def default_toolset(platform: object) -> str:
        return defaults.get(str(platform), f"hermes-{platform}")

    def is_known_bundle(platform: object, name: str) -> bool:
        return name == default_toolset(platform) and str(platform) in known

    def default_is_valid(platform, default_toolset_name, is_valid_toolset, is_allowed_for_platform) -> bool:
        if is_valid_toolset(default_toolset_name) and is_allowed_for_platform(default_toolset_name, str(platform)):
            return True
        return str(platform) in registered

    with (
        patch.object(tv, "_platform_default_toolset", default_toolset),
        patch.object(tv, "_platform_default_is_valid", default_is_valid),
        patch.object(tv, "is_known_platform_bundle", is_known_bundle),
    ):
        return _REAL_VALIDATE_TOOLSETS(
            facts["config"].get("platform_toolsets"),
            lambda name: name in valid,
            lambda name, platform: (name, str(platform)) in allowed_pairs,
        )


def _full(facts: dict) -> list[str]:
    """Call the REAL config_check_diagnostics end-to-end with injected facts."""
    valid = set(facts["valid_toolsets"])
    allowed_pairs = {tuple(pair) for pair in facts["allowed_toolsets"]}
    defaults = facts["platform_defaults"]
    known = set(facts["known_platforms"])
    registered = set(facts["registered_platforms"])
    values = facts["env_values"]

    def default_toolset(platform: object) -> str:
        return defaults.get(str(platform), f"hermes-{platform}")

    def is_known_bundle(platform: object, name: str) -> bool:
        return name == default_toolset(platform) and str(platform) in known

    def default_is_valid(platform, default_toolset_name, is_valid_toolset, is_allowed_for_platform) -> bool:
        if is_valid_toolset(default_toolset_name) and is_allowed_for_platform(default_toolset_name, str(platform)):
            return True
        return str(platform) in registered

    def validate_wrapper(platform_toolsets, is_valid_toolset, is_allowed_for_platform=None):
        with (
            patch.object(tv, "_platform_default_toolset", default_toolset),
            patch.object(tv, "_platform_default_is_valid", default_is_valid),
            patch.object(tv, "is_known_platform_bundle", is_known_bundle),
        ):
            return _REAL_VALIDATE_TOOLSETS(
                platform_toolsets,
                is_valid_toolset,
                lambda name, platform: (name, str(platform)) in allowed_pairs,
            )

    def manifests(source: str):
        assert source == "bundled"
        for row in facts["bundled_platforms"]:
            manifest = {"name": row["manifest_name"]}
            yield row["name"], manifest

    def manifest_entries(manifest, optional: bool):
        assert optional is False
        row = next(r for r in facts["bundled_platforms"] if str(r["manifest_name"]) == str(manifest.get("name")))
        return [(env, "", {}) for env in row["required_env"]]

    with (
        patch.object(cfgmod, "_platform_plugin_manifests", manifests),
        patch.object(cfgmod, "_platform_manifest_env_entries", manifest_entries),
        patch.object(pdisc, "_get_disabled_plugins", lambda: set(facts["disabled_plugins"])),
        patch.object(tv, "saved_toolset_resolver", lambda config: lambda name: name in valid),
        patch.object(tv, "validate_platform_toolsets", validate_wrapper),
    ):
        return config_check_diagnostics(facts["config"], lambda env: values.get(env))


def collect() -> dict:
    voice_cases = []
    for name, config in (
        ("voice_valid_all_direct", {"voice": {"auto_tts_mode": "all", "submit_mode": "direct"}}),
        ("voice_normalized_spaces_case", {"voice": {"auto_tts_mode": " VOICE_ONLY ", "submit_mode": " DRAFT "}}),
        ("voice_bad_auto_mode", {"voice": {"auto_tts_mode": "auto", "submit_mode": "direct"}}),
        ("voice_bad_submit_mode", {"voice": {"auto_tts_mode": "all", "submit_mode": "send"}}),
        ("voice_both_bad_null_and_int", {"voice": {"auto_tts_mode": None, "submit_mode": 42}}),
        ("voice_missing_keys", {"voice": {}}),
        ("voice_non_string_modes", {"voice": {"auto_tts_mode": True, "submit_mode": ["draft"]}}),
        ("voice_not_a_dict", {"voice": "all"}),
    ):
        facts = _facts(config)
        voice_cases.append({"name": name, "facts": facts, **_voice(facts)})

    toolset_cases = []
    toolset_inputs = (
        ("toolsets_empty_mapping", {}, {}),
        ("toolsets_not_a_mapping", {"platform_toolsets": ["x"]}, {}),
        (
            "toolsets_valid_list",
            {"platform_toolsets": {"cli": ["web", "terminal"]}},
            {"valid_toolsets": ["web", "terminal"], "allowed_toolsets": [["web", "cli"], ["terminal", "cli"]]},
        ),
        (
            "toolsets_unknown_name",
            {"platform_toolsets": {"cli": ["nope"]}},
            {"valid_toolsets": ["web"], "platform_defaults": {"cli": "hermes-cli"}, "known_platforms": ["cli"]},
        ),
        ("toolsets_empty_list", {"platform_toolsets": {"cli": []}}, {}),
        ("toolsets_null_raw", {"platform_toolsets": {"cli": None}}, {}),
        (
            "toolsets_string_list",
            {"platform_toolsets": {"cli": '["web", "terminal"]'}},
            {"valid_toolsets": ["web", "terminal"], "allowed_toolsets": [["web", "cli"], ["terminal", "cli"]]},
        ),
        ("toolsets_invalid_string", {"platform_toolsets": {"cli": "[oops"}}, {}),
        (
            "toolsets_not_allowed_for_platform",
            {"platform_toolsets": {"cli": ["web"]}},
            {"valid_toolsets": ["web"]},
        ),
    )
    for name, config, overrides in toolset_inputs:
        facts = _facts(config, **overrides)
        toolset_cases.append({"name": name, "facts": facts, "expected": _toolset_warnings(facts)})

    platform_cases = []
    platform_inputs = (
        (
            "platform_disabled_with_creds",
            {
                "bundled_platforms": [
                    {"name": "telegram", "manifest_name": "platform-telegram", "required_env": ["TELEGRAM_TOKEN"]}
                ],
                "disabled_plugins": ["platforms/telegram"],
                "env_values": {"TELEGRAM_TOKEN": "set"},
            },
        ),
        (
            "platform_enabled_with_creds",
            {
                "bundled_platforms": [
                    {"name": "telegram", "manifest_name": "platform-telegram", "required_env": ["TELEGRAM_TOKEN"]}
                ],
                "disabled_plugins": [],
                "env_values": {"TELEGRAM_TOKEN": "set"},
            },
        ),
        (
            "platform_disabled_missing_creds",
            {
                "bundled_platforms": [
                    {"name": "telegram", "manifest_name": "platform-telegram", "required_env": ["TELEGRAM_TOKEN"]}
                ],
                "disabled_plugins": ["platforms/telegram"],
                "env_values": {"TELEGRAM_TOKEN": ""},
            },
        ),
        (
            "platform_disabled_by_manifest_name",
            {
                "bundled_platforms": [
                    {"name": "telegram", "manifest_name": "platform-telegram", "required_env": ["TELEGRAM_TOKEN"]},
                    {"name": "slack", "manifest_name": "platform-slack", "required_env": []},
                ],
                "disabled_plugins": ["platform-telegram", "platforms/slack"],
                "env_values": {"TELEGRAM_TOKEN": "set"},
            },
        ),
    )
    for name, overrides in platform_inputs:
        facts = _facts({}, **overrides)
        platform_cases.append({"name": name, "facts": facts, "expected": _full(facts)})

    full_cases = []
    full_inputs = (
        (
            "full_all_sections",
            _facts(
                {"voice": {"auto_tts_mode": "nope", "submit_mode": "draft"}, "platform_toolsets": {"cli": ["nope"]}},
                valid_toolsets=["web"],
                platform_defaults={"cli": "hermes-cli"},
                known_platforms=["cli"],
                bundled_platforms=[
                    {"name": "telegram", "manifest_name": "platform-telegram", "required_env": ["TELEGRAM_TOKEN"]}
                ],
                disabled_plugins=["platforms/telegram"],
                env_values={"TELEGRAM_TOKEN": "set"},
            ),
        ),
        ("full_clean", _facts({"voice": {"auto_tts_mode": "all", "submit_mode": "direct"}})),
        (
            "full_multi_platform",
            _facts(
                {"platform_toolsets": {"cli": ["web"], "discord": ["nope"]}},
                valid_toolsets=["web"],
                allowed_toolsets=[["web", "cli"]],
                platform_defaults={"cli": "hermes-cli", "discord": "hermes-discord"},
                known_platforms=["cli", "discord"],
            ),
        ),
        ("full_no_config", _facts({})),
    )
    for name, facts in full_inputs:
        full_cases.append({"name": name, "facts": facts, "expected": _full(facts)})

    return {
        "scope_notes": (
            "Pure config diagnostics replayed from hermes_cli.config_check_diagnostics + "
            "config_issues (+ their pure callees config_value_checks._validate_voice and "
            "toolset_validation.validate_platform_toolsets); every registry/env/config input injected."
        ),
        "voice_cases": voice_cases,
        "toolset_cases": toolset_cases,
        "platform_cases": platform_cases,
        "full_cases": full_cases,
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    total = sum(len(data[key]) for key in ("voice_cases", "toolset_cases", "platform_cases", "full_cases"))
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
