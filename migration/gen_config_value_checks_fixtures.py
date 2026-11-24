"""Record config-value-check fixture cases from the pinned Python source of truth.

Regenerate with (pinned test python, from the repo root):
    <test python> migration/gen_config_value_checks_fixtures.py

Writes migration/fixtures/config_value_checks.json. The Rust module
`hermes_contracts::config_value_checks` replays these in
`rust/hermes_contracts/tests/config_value_checks_parity.rs`.

REAL Python functions recorded here (nothing reimplemented in this generator):
  - `hermes_cli.config_value_checks._validate_timezone` — the type/error classifier,
    its messages and its hint copy. The host tz database is replaced by an injected
    `zoneinfo.ZoneInfo` fake (the real function's `import zoneinfo` is left intact).
  - `hermes_cli.config_value_checks._container_slots` — the recursive dotted-key ->
    "list"/"mapping" walk, including the `_KNOWN_CONTAINER_TYPES` overlay. The two
    late-imported config tables are injected as small deterministic fixtures.
  - `hermes_cli.config_value_checks._validate_quoted_containers` — the slot skip,
    dotted lookup, structured-string gate and warning copy. Its impure collaborators
    are faked: `_container_slots` (would read the config facade) is injected as a
    small ordered table and `hermes_yaml.safe_load` as a deterministic kind lookup.
    `shlex.quote`, `_looks_structured_value` and `cfg_get` are the REAL functions.
  - `hermes_cli.config_issues.ConfigIssue` — the severity-bearing verdict record.

`_validate_voice` is deliberately NOT recorded: it is already ported as
`config_diagnostics::validate_voice` and reused there.

Everything in `facts` is injected. No secrets, credentials, file paths, env values,
clock reads or network calls are recorded: every case input is a harmless literal.
"""

from __future__ import annotations

import json
import sys
import zoneinfo
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import hermes_yaml  # noqa: E402
from hermes_cli import config as cfgmod  # noqa: E402
from hermes_cli import config_value_checks as cvchecks  # noqa: E402
from hermes_cli.config_issues import ConfigIssue  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "config_value_checks.json"

# Small deterministic stand-in for the real `_container_slots()` table. Order is
# significant: `_validate_quoted_containers` iterates it in insertion order.
_SMALL_SLOTS = [
    ("agent.disabled_toolsets", "list"),
    ("plugins.enabled", "list"),
    ("model.aliases", "mapping"),
    ("some.section", "mapping"),
]
_YAML_KINDS = {
    '["a","b"]': "list",
    '{"x": 1}': "mapping",
    '[unclosed': "error",
    '["ignored"]': "list",
    '"scalar"': "other",
    "plain string": "other",
}


def _issue_dict(issue: ConfigIssue) -> dict:
    return {"severity": issue.severity, "message": issue.message, "hint": issue.hint}


def _timezone(config: dict, *, valid: tuple[str, ...], db_available: bool = True) -> list:
    """Real `_validate_timezone`, with only the host tz database injected as a fake."""

    class FakeZoneInfo:
        def __init__(self, name: str) -> None:
            if not db_available or name not in valid:
                raise KeyError(name)

    issues: list[ConfigIssue] = []
    with patch.object(zoneinfo, "ZoneInfo", FakeZoneInfo):
        cvchecks._validate_timezone(config, issues)
    return [_issue_dict(i) for i in issues]


def _slots(default_config: dict, known: dict) -> dict:
    """Real `_container_slots` with its two late-imported tables injected."""
    with (
        patch.object(cfgmod, "DEFAULT_CONFIG", default_config),
        patch.object(cfgmod, "_KNOWN_CONTAINER_TYPES", known),
    ):
        return dict(cvchecks._container_slots())


def _quoted(config: dict, slots: list[tuple[str, str]]) -> list:
    """Real `_validate_quoted_containers`, with only its impure table/parser faked."""

    def fake_safe_load(value: str) -> object:
        kind = _YAML_KINDS[value]
        if kind == "error":
            raise hermes_yaml.YAMLError("invalid YAML")
        if kind == "list":
            return ["a", "b"]
        if kind == "mapping":
            return {"a": "b"}
        return "scalar"

    issues: list[ConfigIssue] = []
    with (
        patch.object(cvchecks, "_container_slots", lambda: dict(slots)),
        patch.object(hermes_yaml, "safe_load", side_effect=fake_safe_load),
    ):
        cvchecks._validate_quoted_containers(config, issues)
    return [_issue_dict(i) for i in issues]


def _quoted_facts(config: dict) -> dict:
    return {
        "config": config,
        "container_slots": [list(pair) for pair in _SMALL_SLOTS],
        "scalar_as_one_item_list_keys": sorted(cfgmod._SCALAR_AS_ONE_ITEM_LIST_KEYS),
        "yaml_parse_kinds": _YAML_KINDS,
    }


def collect() -> dict:
    tz_cases = []
    for (
        name,
        config,
        valid,
        db_available,
    ) in (
        ("tz_absent", {}, (), True),
        ("tz_null", {"timezone": None}, (), True),
        ("tz_valid", {"timezone": "America/New_York"}, ("UTC", "America/New_York", "Asia/Tokyo"), True),
        ("tz_whitespace_strip", {"timezone": "  Asia/Tokyo \n"}, ("UTC", "Asia/Tokyo"), True),
        ("tz_non_string_int", {"timezone": 5}, ("UTC",), True),
        ("tz_non_string_bool", {"timezone": True}, ("UTC",), True),
        ("tz_unknown_name", {"timezone": "Mars/Olympus"}, ("UTC",), True),
        ("tz_no_database", {"timezone": "America/New_York"}, (), False),
    ):
        tz_cases.append(
            {
                "name": name,
                "facts": {
                    "config": config,
                    "tz_db_available": db_available,
                    "valid_timezones": list(valid),
                },
                "expected": _timezone(config, valid=valid, db_available=db_available),
            }
        )

    slot_cases = []
    for name, default_config, known in (
        ("slots_empty", {}, {}),
        (
            "slots_nested",
            {
                "model": {"aliases": {}, "default": "x"},
                "plugins": {"enabled": [], "disabled": []},
                "agent": {"temperature": 0.3},
            },
            {"custom_providers": "list", "model.aliases": "mapping"},
        ),
        ("slots_known_override", {"x": []}, {"x": "mapping", "y": "list"}),
    ):
        slot_cases.append(
            {
                "name": name,
                "default_config": default_config,
                "known_container_types": known,
                "expected": _slots(default_config, known),
            }
        )

    quoted_inputs = (
        ("quoted_none", {}),
        ("quoted_list", {"plugins": {"enabled": '["a","b"]'}}),
        ("quoted_mapping", {"model": {"aliases": '{"x": 1}'}}),
        ("quoted_scalar_key_skipped", {"agent": {"disabled_toolsets": '["ignored"]'}}),
        ("quoted_invalid_yaml", {"some": {"section": "[unclosed"}}),
        (
            "quoted_mixed",
            {
                "plugins": {"enabled": '["a","b"]'},
                "model": {"aliases": '{"x": 1}'},
                "some": {"section": '"scalar"'},
            },
        ),
    )
    quoted_cases = [
        {
            "name": name,
            "facts": _quoted_facts(config),
            "expected": _quoted(config, _SMALL_SLOTS),
        }
        for name, config in quoted_inputs
    ]

    verdict_inputs = (
        ("verdict_error", "error", "timezone bad is not a valid IANA zone name", "Use an IANA zone name"),
        ("verdict_warning", "warning", "plugins.enabled is the quoted string", "Run: hermes config set"),
        ("verdict_multiline_hint", "warning", "msg", "line one\nline two"),
    )
    verdict_cases = [
        {
            "name": name,
            "verdict": _issue_dict(ConfigIssue(severity, message, hint)),
        }
        for name, severity, message, hint in verdict_inputs
    ]

    return {
        "scope_notes": (
            "Pure config-value helpers replayed from hermes_cli.config_value_checks "
            "_validate_timezone / _container_slots / _validate_quoted_containers with their "
            "host tz database, config tables and YAML parser injected as deterministic facts. "
            "shlex.quote, _looks_structured_value, cfg_get and the ConfigIssue verdict copy are "
            "the real Python functions. _validate_voice is excluded: already ported by "
            "config_diagnostics.rs and reused there."
        ),
        "timezone_cases": tz_cases,
        "container_slots_cases": slot_cases,
        "quoted_containers_cases": quoted_cases,
        "verdict_cases": verdict_cases,
    }


SECTIONS = (
    "timezone_cases",
    "container_slots_cases",
    "quoted_containers_cases",
    "verdict_cases",
)


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    total = sum(len(data[key]) for key in SECTIONS)
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
