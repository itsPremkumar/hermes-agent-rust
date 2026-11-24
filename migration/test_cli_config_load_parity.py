"""Python-side freshness guard for the CLI-config-load Rust decision-core replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, then checks every recorded case carries exactly the documented fact shape.
The Rust replay lives in ``rust/hermes_config/tests/cli_config_load_parity.rs``.
"""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_cli_config_load_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "cli_config_load.json"

# Exact allowlists of every fact and verdict key recorded in a case. Keep in sync
# with `FACT_KEYS` / `VERDICT_KEYS` in gen_cli_config_load_fixtures.py; the shape test
# rejects both missing and extra keys on every case.
FACT_KEYS = {
    "agent_max_turns",
    "delegation_max_iterations",
    "sandbox_image",
    "ignore_user_config",
    "config_exists",
    "file_config",
    "env",
    "managed",
    "cwd",
    "is_gateway",
    "env_present",
    "prefill_path",
    "prefill_exists",
    "prefill_parsed",
    "prefill_parse_error",
}

VERDICT_KEYS = {
    "defaults",
    "prefill",
    "loaded",
    "config",
    "mirror_writes",
    "file_has_terminal_config",
}

PREFILL_REASONS = {"empty_path", "missing", "parse_error", "not_array", "ok"}


def test_cli_config_load_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "cli_config_load.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_cli_config_load_fixture_shape() -> None:
    import json

    root = json.loads(FIXTURE.read_text(encoding="utf-8"))
    cases = root["cases"]
    assert 15 <= len(cases) <= 25
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names)
    for case in cases:
        assert set(case) == {"name", "facts", "expected"}, case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        facts = case["facts"]
        assert isinstance(facts["sandbox_image"], str)
        assert isinstance(facts["ignore_user_config"], bool)
        assert isinstance(facts["config_exists"], bool)
        assert isinstance(facts["env"], dict)
        assert all(isinstance(v, str) for v in facts["env"].values())
        assert isinstance(facts["env_present"], list)
        assert all(isinstance(v, str) for v in facts["env_present"])
        assert isinstance(facts["prefill_parse_error"], bool)

        expected = case["expected"]
        assert set(expected) == VERDICT_KEYS, case["name"]
        assert isinstance(expected["defaults"], dict)
        assert isinstance(expected["loaded"], dict)
        assert isinstance(expected["config"], dict)
        assert isinstance(expected["file_has_terminal_config"], bool)
        assert set(expected["prefill"]) == {"messages", "reason"}, case["name"]
        assert expected["prefill"]["reason"] in PREFILL_REASONS
        assert isinstance(expected["prefill"]["messages"], list)
        assert isinstance(expected["mirror_writes"], list)
        for write in expected["mirror_writes"]:
            assert set(write) == {"key", "value"}, case["name"]
            assert isinstance(write["key"], str) and isinstance(write["value"], str)

    by_name = {case["name"]: case for case in cases}
    assert by_name["prefill_valid"]["expected"]["prefill"]["reason"] == "ok"
    assert by_name["prefill_parse_error"]["expected"]["prefill"]["reason"] == "parse_error"
    assert any(
        write["key"] == "TERMINAL_CWD"
        for write in by_name["defaults_baseline"]["expected"]["mirror_writes"]
    )
    assert not any(
        write["key"] == "TERMINAL_CWD"
        for write in by_name["gateway_no_terminal_cwd"]["expected"]["mirror_writes"]
    )


def test_generator_allowlists_match_freshness_allowlists() -> None:
    assert set(gen.FACT_KEYS) == FACT_KEYS
    assert set(gen.VERDICT_KEYS) == VERDICT_KEYS
