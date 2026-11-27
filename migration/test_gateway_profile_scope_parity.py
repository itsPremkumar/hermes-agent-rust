"""Freshness guard for the gateway profile-scope fixtures.

Re-reads the pinned allowlists from the real Python sources with :mod:`ast`,
recomputes every recorded verdict from its injected facts with the stdlib
mirror in :mod:`gen_gateway_profile_scope_fixtures`, and fails if the committed
fixture bytes drift. No service, config, env or socket is imported.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_profile_scope_fixtures import (
    ADMINISTRATORS_SID,
    AUTO_MIGRATION_GUARD_ORDER,
    BINDING_FIELDS,
    CHANNEL_FACT_KEYS,
    CHANNEL_FIELDS,
    GATEWAY_OWNER_KEYS,
    GATEWAY_POLICY_ID,
    GATEWAY_POLICY_KEYS,
    IDENTITY_MARKERS,
    MIGRATION_FACT_KEYS,
    MODULE,
    PLATFORM_PREFIX_ALIASES,
    POLICY_MARKERS,
    PROFILE_ID_PATTERN,
    RESOLVE_FACT_KEYS,
    RESOLVE_FIELDS,
    SERVE_FACT_KEYS,
    SERVE_FIELDS,
    SHARED_WITH_TOOLS,
    TOMBSTONE_DIR,
    binding_mirror,
    build,
    channel_strip_mirror,
    migration_blockers_mirror,
    resolve_mirror,
    serve_mirror,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_profile_scope.json"
FAMILIES = {
    "serve_cases": (SERVE_FACT_KEYS, serve_mirror, ("entries", "skipped", "count")),
    "resolve_cases": (RESOLVE_FACT_KEYS, None, ("binding", "verdict")),
    "channel_cases": (CHANNEL_FACT_KEYS, channel_strip_mirror, CHANNEL_FIELDS),
    "migration_cases": (MIGRATION_FACT_KEYS, migration_blockers_mirror, ("findings",)),
}
EXPECTED_COUNTS = {
    "serve_cases": 8,
    "resolve_cases": 11,
    "channel_cases": 11,
    "migration_cases": 9,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_sources() -> None:
    schema = _load()["schema"]
    assert schema["module"] == MODULE == "gateway_profile_scope"
    assert schema["launch_profile"] == "default"
    assert schema["identity_markers"] == list(IDENTITY_MARKERS)
    assert schema["tombstone_dir"] == TOMBSTONE_DIR == ".deleted"
    assert schema["profile_id_pattern"] == PROFILE_ID_PATTERN
    assert schema["gateway_policy_id"] == GATEWAY_POLICY_ID == "gateway"
    assert schema["gateway_policy_keys"] == list(GATEWAY_POLICY_KEYS)
    assert schema["policy_markers"] == list(POLICY_MARKERS)
    assert schema["gateway_owner_keys"] == list(GATEWAY_OWNER_KEYS)
    assert schema["platform_prefix_aliases"] == {k: list(v) for k, v in PLATFORM_PREFIX_ALIASES.items()}
    assert schema["shared_with_tools"] == {k: list(v) for k, v in SHARED_WITH_TOOLS.items()}
    assert schema["auto_migration_guard_order"] == list(AUTO_MIGRATION_GUARD_ORDER)
    assert schema["administrators_sid"] == ADMINISTRATORS_SID == "S-1-5-32-544"
    assert schema["fact_keys"]["serve"] == list(SERVE_FACT_KEYS)
    assert schema["fact_keys"]["resolve"] == list(RESOLVE_FACT_KEYS)
    assert schema["fact_keys"]["channel"] == list(CHANNEL_FACT_KEYS)
    assert schema["fact_keys"]["migration"] == list(MIGRATION_FACT_KEYS)
    assert schema["verdict_fields"]["serve"] == list(SERVE_FIELDS)
    assert schema["verdict_fields"]["binding"] == list(BINDING_FIELDS)
    assert schema["verdict_fields"]["resolve"] == list(RESOLVE_FIELDS)
    assert schema["verdict_fields"]["channel"] == list(CHANNEL_FIELDS)


def test_case_counts_and_unique_names() -> None:
    doc = _load()
    assert set(doc) == {"schema", *FAMILIES}
    for family, count in EXPECTED_COUNTS.items():
        cases = doc[family]
        assert len(cases) == count, family
        assert len({case["name"] for case in cases}) == count, family


def test_every_case_recomputes_from_injected_facts() -> None:
    doc = _load()
    for family, (fact_keys, mirror, verdict_fields) in FAMILIES.items():
        for case in doc[family]:
            assert tuple(case["input"]) == fact_keys, (family, case["name"])
            assert tuple(case["expected"]) == verdict_fields, (family, case["name"])
            if family == "resolve_cases":
                expected = {
                    "binding": binding_mirror(case["input"]),
                    "verdict": resolve_mirror(case["input"]),
                }
                assert tuple(expected["binding"]) == BINDING_FIELDS, case["name"]
                assert tuple(expected["verdict"]) == RESOLVE_FIELDS, case["name"]
            else:
                expected = mirror(case["input"])
            assert expected == case["expected"], (family, case["name"])


def test_fail_closed_cases_are_recorded() -> None:
    """The leak paths must stay in the fixture so Rust cannot regress silently."""
    doc = _load()
    resolve = {case["name"]: case for case in doc["resolve_cases"]}
    assert resolve["named_unscoped_denied"]["expected"]["verdict"]["verdict"] == "unscoped_denied"
    assert resolve["named_unscoped_denied"]["expected"]["verdict"]["home"] == ""
    assert resolve["foreign_bound_scope_denied"]["expected"]["verdict"]["verdict"] == "cross_profile_denied"
    assert resolve["default_is_launch_home_unscoped"]["expected"]["verdict"]["home"] == "/home/launch"
    channel = {case["name"]: case for case in doc["channel_cases"]}
    assert channel["shared_tool_key_kept_when_adapter_inactive"]["expected"]["kept"] == [
        "TWILIO_ACCOUNT_SID"
    ]
    assert channel["shared_tool_key_stripped_when_explicitly_enabled"]["expected"]["removed"] == [
        {"key": "TWILIO_ACCOUNT_SID", "platform": "sms"}
    ]
