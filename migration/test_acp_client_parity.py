"""Python-side freshness guard for the native ACP client fixtures.

Re-runs all 17 real helpers from ``agent/acp_client.py`` over each recorded injected fact row and
checks ``migration/fixtures/acp_client.json`` still matches. The Rust replay is
``rust/hermes_core/tests/acp_client_parity.rs``.

Freshness only — no subprocess, clock, filesystem write, user home, config or LLM call: every case
is a closed injected-fact dict and side-effectful helpers run against local fakes.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from types import SimpleNamespace

from agent.acp_client import (  # noqa: E402
    _effective_timeout,
    _jsonrpc_error,
    _jsonrpc_result,
    _model_config_option,
    _never_disabled,
    _render_message_content,
)
from gen_acp_client_fixtures import CASES, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "acp_client.json"

# Keep in sync with every fact the generator records (and with Rust `AcpClientFacts::from_value`).
FACT_KEYS = {
    "acp_supported",
    "resolve_home_dir",
    "build_subprocess_env",
    "jsonrpc_result",
    "jsonrpc_error",
    "never_disabled",
    "enabled_id_list",
    "model_config_option",
    "session_model_ids",
    "legacy_session_model_ids",
    "model_selection_request",
    "format_messages",
    "render_message_content",
    "ensure_path",
    "effective_timeout",
    "fs_read",
    "fs_write",
}

FACT_SHAPES = {
    "acp_supported": {"args", "cache", "probe"},
    "resolve_home_dir": {"home_env", "expanded_home", "pwd_dir", "temp_dir"},
    "build_subprocess_env": {"base_env", "resolved_home", "home_overrides"},
    "jsonrpc_result": {"message_id", "result"},
    "jsonrpc_error": {"message_id", "code", "message"},
    "never_disabled": {"entry"},
    "enabled_id_list": {"entries", "key", "disabled_entries"},
    "model_config_option": {"session"},
    "session_model_ids": {"session", "disabled_entries"},
    "legacy_session_model_ids": {"session", "disabled_entries"},
    "model_selection_request": {"session", "requested_model", "placeholder", "disabled_entries"},
    "format_messages": {"messages", "bridge_sections"},
    "render_message_content": {"content"},
    "ensure_path": {
        "path_text", "cwd", "verb", "nt_error", "path_is_absolute", "resolved_path", "resolved_root",
    },
    "effective_timeout": {"timeout"},
    "fs_read": {
        "params", "cwd", "path_error", "resolved_path", "read_block_error",
        "file_content", "line", "limit", "redacted_content",
    },
    "fs_write": {
        "params", "cwd", "path_error", "resolved_path", "write_denied_error", "approval_required",
    },
}

EXPECTED_KEYS = {
    "acp_supported",
    "resolve_home_dir",
    "build_subprocess_env",
    "jsonrpc_result",
    "jsonrpc_error",
    "never_disabled",
    "enabled_id_list",
    "model_config_option",
    "session_model_ids",
    "legacy_session_model_ids",
    "model_selection_request",
    "format_messages_as_prompt",
    "render_message_content",
    "ensure_path_within_cwd",
    "effective_timeout",
    "fs_read_text_file",
    "fs_write_text_file",
}


def test_acp_client_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        facts = case["facts"]
        assert isinstance(name, str), name
        assert set(facts) == FACT_KEYS, name
        for key, shape in FACT_SHAPES.items():
            assert isinstance(facts[key], dict), (name, key)
            assert set(facts[key]) == shape, (name, key)

        assert isinstance(facts["acp_supported"]["args"], list), name
        assert facts["acp_supported"]["cache"] is None or isinstance(
            facts["acp_supported"]["cache"], bool
        ), name
        assert isinstance(facts["build_subprocess_env"]["base_env"], dict), name
        assert isinstance(facts["build_subprocess_env"]["home_overrides"], dict), name
        assert isinstance(facts["jsonrpc_error"]["code"], int), name
        assert isinstance(facts["enabled_id_list"]["entries"], list), name
        assert isinstance(facts["enabled_id_list"]["disabled_entries"], list), name
        assert isinstance(facts["model_selection_request"]["placeholder"], str), name
        assert isinstance(facts["format_messages"]["messages"], list), name
        assert isinstance(facts["format_messages"]["bridge_sections"], list), name
        assert isinstance(facts["ensure_path"]["path_is_absolute"], bool), name
        assert isinstance(facts["effective_timeout"]["timeout"], (dict, int, float)) or facts[
            "effective_timeout"
        ]["timeout"] is None, name
        assert isinstance(facts["fs_read"]["params"], dict), name
        assert isinstance(facts["fs_write"]["approval_required"], bool), name

        assert set(case["expected"]) == EXPECTED_KEYS, name
        assert case["expected"]["acp_supported"] is None or isinstance(
            case["expected"]["acp_supported"], bool
        ), name
        assert isinstance(case["expected"]["format_messages_as_prompt"], str), name
        assert isinstance(case["expected"]["render_message_content"], str), name
        assert isinstance(case["expected"]["effective_timeout"], float), name
        for key in ("build_subprocess_env", "jsonrpc_result", "jsonrpc_error",
                    "ensure_path_within_cwd", "fs_read_text_file", "fs_write_text_file"):
            assert isinstance(case["expected"][key], (dict, type(None))), (name, key)


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented API)."""
    assert _jsonrpc_result(1, {"ok": True}) == {
        "jsonrpc": "2.0", "id": 1, "result": {"ok": True}
    }
    assert _jsonrpc_error(2, -32000, "auth") == {
        "jsonrpc": "2.0", "id": 2, "error": {"code": -32000, "message": "auth"}
    }
    assert _never_disabled({"vendor": {"locked": True}}) is False
    assert _model_config_option({"configOptions": [{"id": "model", "options": []}]}) == {
        "id": "model", "options": []
    }
    assert _model_config_option({"configOptions": [{"id": "tools"}]}) is None
    assert _effective_timeout(SimpleNamespace(read=1, connect=9, pool=3)) == 9.0
    assert _effective_timeout(None) == 900.0
    assert _render_message_content({"a": 1, "b": 2}) == '{"a": 1, "b": 2}'
    assert _render_message_content({"text": "  hi  "}) == "hi"
