"""Freshness guard for the F9 session-search / file-upload safety core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_files_fixtures.py`` and compares it byte-for-byte with the
committed ``migration/fixtures/gateway_files.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_files_parity.rs`` (module
``rust/hermes_backend/src/gateway_files.rs``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_files_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_files.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_fiftyfive_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-files-v1"
    assert "no fs/db/socket/clock/env" in data["partial"]
    assert any("query_safety.rs" in src for src in data["source"])
    assert len(cases) == 55
    assert len({case["id"] for case in cases}) == 55  # unique ids

    expected_keys = {
        "query", "search_plan", "cursor", "path", "mime", "completion", "storage",
    }
    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == expected_keys
        assert set(case["expected"]["query"]) == {"verdict", "sanitized", "route"}
        assert set(case["expected"]["cursor"]) == {
            "verdict", "key", "segment", "through", "state", "whole", "effective_limit",
        }
        assert set(case["expected"]["path"]) == {"verdict", "normalized"}
        assert set(case["expected"]["mime"]) == {"verdict", "effective_mime"}
        assert set(case["expected"]["completion"]) == {"verdict", "root"}
        assert set(case["expected"]["storage"]) == {"verdict", "key"}


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["max_fts5_query_chars"] == 2048
    assert constants["fts_operators"] == ["AND", "NOT", "OR"]
    assert constants["search_default_limit"] == 20
    assert constants["search_max_limit"] == 100
    assert constants["snippet_before"] == 40
    assert constants["snippet_len"] == 120
    assert constants["context_chars"] == 200
    assert constants["context_batch"] == 500
    assert constants["search_fields"] == [
        "id", "session_id", "role", "snippet", "timestamp", "tool_name",
        "source", "model", "session_started", "context",
    ]
    assert constants["transcript_max_page_rows"] == 500
    assert constants["transcript_page_bytes"] == 2 * 1024 * 1024
    assert constants["transcript_cursor_tag"] == "t4"
    assert constants["transcript_cursor_tag_unscoped"] == "t3"
    assert constants["transcript_cursor_max_chars"] == 1024
    assert constants["transcript_int_max"] == 2**63
    assert constants["link_chain_max_hops"] == 40
    assert constants["managed_file_max_bytes"] == 100 * 1024 * 1024
    assert constants["chat_image_max_bytes"] == 25 * 1024 * 1024
    assert ".ssh" in constants["home_credential_dirs"]
    assert ".git-credentials" in constants["home_credential_files"]
    assert ".png" in constants["media_extensions"]
    assert ".webm" in constants["streamable_media_extensions"]


def test_query_safety_and_routing() -> None:
    by_id = _by_id(_committed())

    empty = by_id["empty_query_fails_closed"]["expected"]["query"]
    assert empty == {"verdict": "empty", "sanitized": "", "route": "empty"}
    nul = by_id["nul_byte_query_refused"]["expected"]["query"]
    assert nul["verdict"] == "unsafe"
    assert nul["sanitized"] == ""

    sanitized = by_id["special_chars_sanitized"]["expected"]["query"]
    assert sanitized["verdict"] == "safe"
    assert '"chat-send"' in sanitized["sanitized"]
    assert '"P2.2"' in sanitized["sanitized"]
    assert sanitized["route"] == "fts5"

    assert by_id["cjk_trigram_route"]["expected"]["query"]["route"] == "trigram"
    assert by_id["cjk_short_token_like_route"]["expected"]["query"]["route"] == "like_scan"
    assert by_id["cjk_trigram_unavailable_like_route"]["expected"]["query"]["route"] == "like_scan"
    assert by_id["tool_role_like_route"]["expected"]["query"]["route"] == "tool_like"

    newest = by_id["search_sort_newest"]["expected"]["search_plan"]["order_by"]
    assert newest == "ORDER BY m.timestamp DESC, rank"
    assert by_id["search_sort_oldest"]["expected"]["search_plan"]["order_by"] == (
        "ORDER BY m.timestamp ASC, rank"
    )
    clamped = by_id["search_limit_clamped"]["expected"]["search_plan"]
    assert clamped["limit"] == 100
    assert clamped["offset"] == 0
    assert clamped["overfetch"] == 500
    assert by_id["search_fields_canonical_order"]["expected"]["search_plan"]["fields"] == [
        "id", "role", "context",
    ]
    assert by_id["unknown_field_dropped"]["expected"]["search_plan"]["fields"] == ["id"]


def test_cursor_validation_fail_closed() -> None:
    by_id = _by_id(_committed())
    assert by_id["cursor_start"]["expected"]["cursor"]["verdict"] == "start"
    valid = by_id["cursor_valid_oldest"]["expected"]["cursor"]
    assert valid["verdict"] == "valid"
    assert valid["key"] == [3, 41]
    assert valid["through"] == 99
    assert valid["whole"] is True
    assert by_id["cursor_unscoped_t3_valid"]["expected"]["cursor"]["verdict"] == "valid"
    assert by_id["cursor_unscoped_t3_valid"]["expected"]["cursor"]["whole"] is None
    for case_id in (
        "cursor_foreign_session_invalid", "cursor_too_long_invalid",
        "cursor_short_key_invalid", "cursor_zero_sent_invalid",
    ):
        assert by_id[case_id]["expected"]["cursor"]["verdict"] == "invalid"
        assert by_id[case_id]["expected"]["cursor"]["key"] == []
    assert by_id["cursor_limit_clamped"]["expected"]["cursor"]["effective_limit"] == 500


def test_path_containment_fail_closed() -> None:
    by_id = _by_id(_committed())
    assert by_id["path_allowed"]["expected"]["path"]["verdict"] == "allowed"
    assert by_id["path_traversal_denied"]["expected"]["path"]["verdict"] == "traversal_denied"
    assert by_id["path_absolute_escape_denied"]["expected"]["path"]["verdict"] == (
        "absolute_escape_denied"
    )
    assert by_id["path_under_root_absolute_allowed"]["expected"]["path"]["verdict"] == "allowed"
    assert by_id["path_symlink_escape_denied"]["expected"]["path"]["verdict"] == (
        "symlink_escape_denied"
    )
    assert by_id["path_link_chain_too_long"]["expected"]["path"]["verdict"] == (
        "link_chain_too_long"
    )
    assert by_id["path_sensitive_denied"]["expected"]["path"]["verdict"] == "sensitive_denied"
    assert by_id["path_env_denied"]["expected"]["path"]["verdict"] == "sensitive_denied"
    assert by_id["path_foreign_profile_denied"]["expected"]["path"]["verdict"] == (
        "foreign_profile_denied"
    )
    assert by_id["path_unscoped_denied"]["expected"]["path"]["verdict"] == "foreign_profile_denied"
    assert by_id["path_directory_denied"]["expected"]["path"]["verdict"] == (
        "not_regular_file_denied"
    )


def test_upload_mime_size_gates() -> None:
    by_id = _by_id(_committed())
    assert by_id["upload_oversized_denied"]["expected"]["mime"]["verdict"] == "oversized"
    assert by_id["upload_chat_image_allowed"]["expected"]["mime"]["effective_mime"] == "image/png"
    assert by_id["upload_chat_image_wrong_mime"]["expected"]["mime"]["verdict"] == "mime_denied"
    assert by_id["upload_chat_image_magic_mismatch"]["expected"]["mime"]["verdict"] == (
        "magic_mismatch"
    )
    assert by_id["upload_chat_image_oversized"]["expected"]["mime"]["verdict"] == "oversized"
    assert by_id["upload_media_extension_allowed"]["expected"]["mime"]["verdict"] == "allowed"
    assert by_id["upload_media_extension_denied"]["expected"]["mime"]["verdict"] == "mime_denied"
    assert by_id["upload_text_write_binary_denied"]["expected"]["mime"]["verdict"] == (
        "binary_denied"
    )
    assert by_id["upload_text_write_oversized"]["expected"]["mime"]["verdict"] == "oversized"
    assert by_id["upload_text_preview_oversized"]["expected"]["mime"]["verdict"] == "oversized"


def test_complete_path_and_storage_scope() -> None:
    by_id = _by_id(_committed())
    assert by_id["completion_no_word"]["expected"]["completion"]["verdict"] == "no_word"
    assert by_id["completion_local_uses_gateway_host"]["expected"]["completion"]["verdict"] == (
        "gateway_host"
    )
    assert by_id["completion_ssh_uses_session_backend"]["expected"]["completion"]["verdict"] == (
        "session_backend"
    )
    assert by_id["completion_docker_uses_session_backend"]["expected"]["completion"]["verdict"] == (
        "session_backend"
    )
    assert by_id["completion_remote_launch_cwd_from_session"]["expected"]["completion"]["root"] == (
        "/workspace"
    )
    assert by_id["storage_own_key"]["expected"]["storage"] == {
        "verdict": "own", "key": "alpha:settings",
    }
    assert by_id["storage_inherited_key"]["expected"]["storage"]["key"] == "alpha:settings"
    assert by_id["storage_launch_profile_leak"]["expected"]["storage"]["key"] == ""
    assert by_id["storage_cross_profile_denied"]["expected"]["storage"]["verdict"] == (
        "cross_profile"
    )
    assert by_id["storage_unscoped_denied"]["expected"]["storage"]["verdict"] == "unscoped"

    # No verdict ever carries a secret-content carrier or a resolved foreign
    # path; only opaque normalized paths and profile-scoped keys are emitted.
    forbidden = {"content", "data_url", "bytes_data", "token", "secret_value", "password"}
    for case in _committed()["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
