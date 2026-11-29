"""Freshness guard for the presentation / formatting pure decision core.

Re-derives every case from the pinned real Python/TS/AGENTS sources in
``gen_gateway_presentation_fixtures.py`` and compares it with the committed
fixture. The Rust replay is
``rust/hermes_backend/tests/gateway_presentation_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_presentation_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_presentation.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def test_fixture_matches_current_sources() -> None:
    assert _committed() == gen.build_fixture()


def test_fixture_is_deterministic() -> None:
    assert gen.build_fixture() == gen.build_fixture()


def test_fortytwo_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-presentation-v1"
    assert "no env" in data["partial"]
    assert len(cases) == 42
    assert len({case["id"] for case in cases}) == 42

    prefixes = {
        "sanitize": 0, "truncate": 0, "activity": 0,
        "skin": 0, "role": 0, "spinner": 0,
    }
    for case in cases:
        head = case["id"].split("_", 1)[0]
        assert head in prefixes, case["id"]
        prefixes[head] += 1
    assert prefixes == {
        "sanitize": 9, "truncate": 7, "activity": 9,
        "skin": 5, "role": 5, "spinner": 7,
    }


def test_pinned_source_constants_are_still_real() -> None:
    const = _committed()["constants"]
    assert const["ellipsis"] == "..."
    assert const["cell_ellipsis"] == "…"
    assert const["tool_prefix"] == "┊"
    assert const["verb_width"] == 9
    assert const["clear_line_min"] == 40
    assert const["clear_line_slop"] == 5
    assert const["partial_preview_len"] == 60
    assert const["status_max_len"] == 49
    assert const["skin_css_max"] == 32768
    assert const["search_connector"] == " for "
    assert const["default_connector"] == " "
    assert "web_search" in const["curated_verbs"]
    assert const["no_preview_tools"] == ["session_search", "skills_list"]
    assert const["search_connector_tools"] == ["search_files", "web_search"]
    assert const["role_glyphs"] == {"system": "·", "tool": "⚡"}
    assert const["branding_keys"] == sorted(const["branding_keys"])
    assert const["web_protocols"] == ["http:", "https:", "mailto:"]
    assert const["render_modes"] == ["plain", "markdown", "raw"]
    assert len(const["skin_payload_keys"]) == 10
    assert "customCSS" in const["skin_payload_keys"]
    payloads = const["event_payload_fields"]
    assert set(payloads) == {
        "MessageDeltaPayload", "MessageCompletePayload",
        "ToolStartPayload", "ToolCompletePayload",
    }
    assert "text" in payloads["MessageDeltaPayload"]
    assert "tool_id" in payloads["ToolStartPayload"]
    assert "duration_s" in payloads["ToolCompletePayload"]


def test_unsafe_controls_and_schemes_fail_closed() -> None:
    by_id = _by_id(_committed())
    for cid, reason in (
        ("sanitize_refuse_erase_eol", "erase_to_eol"),
        ("sanitize_refuse_control", "forbidden_control"),
        ("sanitize_refuse_scheme", "unsafe_scheme"),
    ):
        verdict = by_id[cid]["expected"]["sanitize"]
        assert verdict["action"] == "refused"
        assert verdict["reason"] == reason
        assert verdict["text"] == "<refused>"
        assert verdict["refused"] is True
        wire = json.dumps(by_id[cid]["expected"], ensure_ascii=False)
        assert "\\u001b" not in wire and "\\u0000" not in wire

    allowed = by_id["sanitize_web_url_allowed"]["expected"]["sanitize"]
    assert allowed["refused"] is False
    assert allowed["url"] == "web"
    assert by_id["sanitize_styled_keeps_sgr"]["expected"]["sanitize"]["action"] == "styled"
    assert by_id["sanitize_markdown_strips_markers"]["expected"]["sanitize"]["text"] == "OPAQUE bold label"


def test_truncation_modes_are_distinct() -> None:
    by_id = _by_id(_committed())
    assert by_id["truncate_tail_cap"]["expected"]["truncate"]["text"] == "ab..."
    assert by_id["truncate_tail_tiny"]["expected"]["truncate"]["text"] == ".."
    assert by_id["truncate_tail_unlimited"]["expected"]["truncate"]["truncated"] is False
    assert by_id["truncate_head_path"]["expected"]["truncate"]["text"] == "...h.txt"
    cells = by_id["truncate_cells_wide"]["expected"]["truncate"]
    assert cells["text"] == "你…" and cells["ellipsis"] == "…"
    assert by_id["truncate_url_salvage"]["expected"]["truncate"]["url"] == "https://example/x"


def test_activity_phrasing_and_grouping_follow_real_rules() -> None:
    by_id = _by_id(_committed())
    status = by_id["activity_status_search_verb"]["expected"]["activity"]
    assert status["connector"] == " for "
    assert status["verb_used"] is True
    assert status["phrase"].startswith("is searching the web for ")
    assert status["phrase"].endswith("…")
    assert status["lead_gap"] is False  # a user row paints its own trailing gap

    dropped = by_id["activity_label_no_preview"]["expected"]["activity"]
    assert dropped["preview_dropped"] is True
    assert dropped["phrase"] == "Listing skills"

    assert by_id["activity_group_model_after_note"]["expected"]["activity"]["lead_gap"] is True
    hidden = by_id["activity_group_trail_hidden"]["expected"]["activity"]
    assert hidden["renders"] is False and hidden["lead_gap"] is False
    assert hidden["group"] == "trail"
    intro = by_id["activity_group_self_spaced"]["expected"]["activity"]
    assert intro["group"] == "intro" and intro["lead_gap"] is False


def test_skin_role_and_spinner_are_closed_projections() -> None:
    by_id = _by_id(_committed())
    skin = by_id["skin_branding_whitelist"]["expected"]["skin"]
    assert skin["dropped_keys"] == 1
    assert skin["help_header"] == "OPAQUE_HELP"
    assert "OPAQUE_SECRET" not in json.dumps(skin, ensure_ascii=False)
    assert by_id["skin_failed_load"]["expected"]["skin"]["projected"] is False
    assert len(by_id["skin_css_clipped"]["expected"]["skin"]["custom_css"]) == 32768

    assert by_id["role_system"]["expected"]["role"]["glyph"] == "·"
    assert by_id["role_tool"]["expected"]["role"]["glyph"] == "⚡"
    assert by_id["role_group_image_trail"]["expected"]["role"]["group"] == "trail"
    assert by_id["role_assistant"]["expected"]["role"]["group"] == "model"

    for case in _committed()["cases"]:
        emitted = case["expected"]["spinner"]["emitted"]
        assert "\x1b" not in emitted, case["id"]
        assert "\x1b[K" not in emitted, case["id"]
    assert by_id["spinner_clear_only"]["expected"]["spinner"]["clear_only"] is True
    assert " " * 40 in by_id["spinner_clear_only"]["expected"]["spinner"]["emitted"]
    assert by_id["spinner_refuse_erase"]["expected"]["spinner"]["refused"] is True


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
