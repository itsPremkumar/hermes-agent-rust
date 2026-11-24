"""Python-side freshness guard for the native primary-runtime-snapshot fixtures.

Re-runs the two REAL builders in ``agent/primary_runtime_snapshot.py`` over each recorded literal
case and checks the exact ``_primary_runtime`` dict, the injected owner provenance and the
Anthropic-branch decision still match ``migration/fixtures/primary_runtime_snapshot.json``. The Rust
replay is ``rust/hermes_core/tests/primary_runtime_snapshot_parity.rs``.

The generator is imported so a source change (or a changed collaborator contract) fails this guard
until the fixture is regenerated. Freshness only — no crate build, no config read, no env/clock,
no credential pool, no network, no filesystem writes beyond reading the fixture and no LLM.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.primary_runtime_snapshot as prs  # noqa: E402
from agent.custom_entry_pool import SNAPSHOT_OWNER_KEY  # noqa: E402
from gen_primary_runtime_snapshot_fixtures import CASES, _drive  # noqa: E402

FIXTURE = _HERE / "fixtures" / "primary_runtime_snapshot.json"

BASE_PER_TURN_KEYS = {
    "model",
    "provider",
    "requested_provider",
    SNAPSHOT_OWNER_KEY,
    "base_url",
    "api_mode",
    "api_key",
    "request_overrides",
    "client_kwargs",
    "use_prompt_caching",
    "use_native_cache_layout",
    "reasoning_echo_flag",
    "compressor_model",
    "compressor_base_url",
    "compressor_api_key",
    "compressor_provider",
    "compressor_context_length",
    "compressor_threshold_tokens",
}
BASE_SWITCH_KEYS = BASE_PER_TURN_KEYS | {
    "reasoning_config",
    "runtime_capabilities",
    "compressor_api_mode",
}
ANTHROPIC_KEYS = {"anthropic_api_key", "anthropic_base_url", "is_anthropic_oauth"}


def test_primary_runtime_snapshot_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        facts = case["facts"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _drive(source["facts"]), name
        assert case["expected"] == _drive(facts), name

        snapshot = case["expected"]["snapshot"]
        builder = facts["builder"]
        assert builder in ("per_turn", "switch"), name

        # The real builders use the injected `runtime_entry_owner` result verbatim, under the
        # shared SNAPSHOT_OWNER_KEY (custom_entry_pool.py:22,257-266).
        assert snapshot[SNAPSHOT_OWNER_KEY] == facts["owner"], name
        assert case["expected"]["owner"] == facts["owner"], name

        # Key sets are part of the contract: the switch record alone carries these three extra
        # fields (source :63, :69, :75), and neither record invents a key.
        base = BASE_PER_TURN_KEYS if builder == "per_turn" else BASE_SWITCH_KEYS
        assert set(snapshot) == base | (ANTHROPIC_KEYS if case["expected"]["anthropic_fields_added"] else set()), name

        # The Anthropic branch selector differs by builder: `_snapshot_primary_runtime` reads
        # `agent.api_mode` (:41); `_build_primary_runtime_snapshot` reads its `api_mode` argument (:78).
        selector = facts["api_mode"] if builder == "per_turn" else facts["switch_api_mode"]
        assert case["expected"]["anthropic_fields_added"] == (
            selector == "anthropic_messages"
        ), name
        if case["expected"]["anthropic_fields_added"]:
            assert snapshot["anthropic_api_key"] == facts["anthropic_api_key"], name
            assert snapshot["anthropic_base_url"] == facts["anthropic_base_url"], name
            assert snapshot["is_anthropic_oauth"] == facts["is_anthropic_oauth"], name


def test_getattr_defaults_and_compressor_fallbacks_are_pinned() -> None:
    """Missing attributes take the source's `getattr` defaults; missing engine attrs fall back."""
    cases = {case["name"]: case for case in json.loads(FIXTURE.read_text(encoding="utf-8"))}

    absent = cases["per_turn_api_key_attr_missing"]
    assert absent["expected"]["snapshot"]["api_key"] == "", "getattr(agent, 'api_key', '')"

    absent_overrides = cases["per_turn_request_overrides_attr_missing"]
    assert absent_overrides["expected"]["snapshot"]["request_overrides"] == {}
    null_overrides = cases["per_turn_request_overrides_null"]
    assert null_overrides["expected"]["snapshot"]["request_overrides"] == {}

    absent_echo = cases["per_turn_reasoning_echo_attr_missing"]
    assert absent_echo["expected"]["snapshot"]["reasoning_echo_flag"] is False

    for name in ("per_turn_compressor_attrs_missing", "switch_compressor_attrs_missing"):
        case = cases[name]
        facts = case["facts"]
        snapshot = case["expected"]["snapshot"]
        assert snapshot["compressor_model"] == facts["model"], name
        assert snapshot["compressor_base_url"] == facts["base_url"], name
        assert snapshot["compressor_api_key"] == "", name
        assert snapshot["compressor_provider"] == facts["provider"], name
        if name.startswith("switch_"):
            assert snapshot["compressor_api_mode"] == facts["api_mode"], name

    no_cc = cases["switch_no_compressor"]["expected"]["snapshot"]
    assert no_cc["compressor_context_length"] == 0
    assert no_cc["compressor_threshold_tokens"] == 0
    assert no_cc["compressor_model"] == cases["switch_no_compressor"]["facts"]["model"]

    for name in (
        "switch_reasoning_config_null",
        "switch_reasoning_config_attr_missing",
        "switch_reasoning_config_empty",
    ):
        assert cases[name]["expected"]["snapshot"]["reasoning_config"] is None, name
    assert cases["switch_runtime_capabilities_attr_missing"]["expected"]["snapshot"][
        "runtime_capabilities"
    ] == {}


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks, live objects or real secrets."""
    raw = FIXTURE.read_text(encoding="utf-8")
    lowered = raw.lower()
    assert "sk-" not in lowered
    assert "bearer " not in lowered

    cases = json.loads(raw)
    for case in cases:
        facts = case["facts"]
        assert isinstance(case["name"], str), case["name"]
        assert isinstance(facts["builder"], str)
        assert isinstance(facts["owner"], (dict, type(None)))
        for key in ("has_api_key_attr", "has_request_overrides_attr", "has_reasoning_config_attr",
                    "has_reasoning_echo_attr", "has_runtime_capabilities_attr",
                    "use_prompt_caching", "use_native_cache_layout", "is_anthropic_oauth"):
            assert isinstance(facts[key], bool), (case["name"], key)
        for key in ("api_key", "anthropic_api_key", "compressor"):
            if key == "compressor":
                value = facts["compressor"]["api_key"]
            else:
                value = facts[key]
            assert value is None or value == "" or (
                isinstance(value, str) and value.startswith("TEST-")
            ), (case["name"], key)
        assert set(case["expected"]) == {"snapshot", "owner", "anthropic_fields_added"}


def test_real_builder_functions_are_imported_not_reimplemented() -> None:
    """The guard exercises the actual pinned callables, with the owner lookup injected."""
    assert callable(prs._snapshot_primary_runtime)
    assert callable(prs._build_primary_runtime_snapshot)
    assert SNAPSHOT_OWNER_KEY == "custom_entry"
