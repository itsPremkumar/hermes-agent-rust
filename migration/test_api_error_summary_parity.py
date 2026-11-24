"""Python-side freshness guard for the native API-error-summary fixtures.

Re-runs the pinned helpers over each recorded literal case and checks the three pure decisions
(provider-stream-parse detection, xAI entitlement-text detection and the HTTP status prefix)
still match ``migration/fixtures/api_error_summary.json``. The Rust replay is
``rust/hermes_core/tests/api_error_summary_parity.rs``.

``is_provider_stream_parse_error``, ``_is_xai_entitlement_text`` and ``_http_prefix`` are imported
from the REAL pinned source; a change to any of them (including the 15-entry marker table) fails
this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config, network,
clock or lock held across calls. No real secrets are used.
"""

from __future__ import annotations

import json
import ssl
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.api_error_summary import (  # noqa: E402
    PROVIDER_STREAM_PARSE_MARKERS,
    _http_prefix as real_http_prefix,
    _is_xai_entitlement_text as real_entitlement,
    is_provider_stream_parse_error as real_stream_parse,
)
from gen_api_error_summary_fixtures import (  # noqa: E402
    CASES,
    _derived,
    _expected,
    _real_exception,
)

FIXTURE = _HERE / "fixtures" / "api_error_summary.json"

# Keep in sync with every recorded fact in gen_api_error_summary_fixtures.facts().
FACT_KEYS = {
    "error_kind",
    "error_message",
    "error_text_lower",
    "status_code",
}

# Keep in sync with every recorded output in _expected().
EXPECTED_KEYS = {
    "is_provider_stream_parse_error",
    "is_xai_entitlement_text",
    "http_prefix",
}


def test_api_error_summary_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

        facts = case["facts"]
        exc = _real_exception(facts["error_kind"], facts["error_message"], facts["status_code"])
        assert _derived(facts) == {"error_text_lower": str(exc).lower()}, name
        # Every recorded decision comes from the REAL named helper.
        assert case["expected"]["is_provider_stream_parse_error"] == real_stream_parse(exc), name
        assert case["expected"]["is_xai_entitlement_text"] == real_entitlement(
            facts["error_text_lower"]
        ), name
        assert case["expected"]["http_prefix"] == real_http_prefix(exc), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        assert case["facts"]["error_kind"] in {
            "value",
            "type",
            "unicode",
            "json",
            "ssl",
            "other",
        }, case["name"]
        assert isinstance(case["facts"]["error_message"], str), case["name"]
        assert isinstance(case["facts"]["error_text_lower"], str), case["name"]
        status = case["facts"]["status_code"]
        assert status is None or isinstance(status, int), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert isinstance(case["expected"]["is_provider_stream_parse_error"], bool), case["name"]
        assert isinstance(case["expected"]["is_xai_entitlement_text"], bool), case["name"]
        assert isinstance(case["expected"]["http_prefix"], str), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The ported helpers keep the real Python source behaviour (no invented rules)."""
    # The full real jiter marker table (api_error_summary.py:18-34) is what the Rust const mirrors.
    assert len(PROVIDER_STREAM_PARSE_MARKERS) == 15
    for marker in PROVIDER_STREAM_PARSE_MARKERS:
        assert real_stream_parse(ValueError(marker.upper())) is True, marker
        assert real_stream_parse(ValueError(f"wrapper: {marker} (frame 2)")) is True, marker
    assert real_stream_parse(ValueError("plain failure")) is False
    # :39-40 — non-ValueError families and the two excluded decode subclasses.
    assert real_stream_parse(TypeError("Expected value at line 1")) is False
    assert real_stream_parse(ssl.SSLError("Expected value at line 1")) is False
    assert real_stream_parse(json.JSONDecodeError("Expected value at line 1", "doc", 0)) is False
    assert real_stream_parse(UnicodeEncodeError("ascii", "Expected value at line 1", 0, 1, "bad")) is False

    # _is_xai_entitlement_text (:63-69) — all three branches and their 'grok' co-conditions.
    assert real_entitlement("do not have an active grok subscription") is True
    assert real_entitlement("out of available resources for grok") is True
    assert real_entitlement("out of available resources") is False
    assert real_entitlement("does not have permission for grok") is True
    assert real_entitlement("does not have permission") is False
    assert real_entitlement("unrelated") is False

    # _http_prefix (:72-74) — Python truthiness: 0/None falsy, other ints (incl. negative) truthy.
    assert real_http_prefix(_real_exception("value", "x", None)) == ""
    assert real_http_prefix(_real_exception("value", "x", 0)) == ""
    assert real_http_prefix(_real_exception("value", "x", 401)) == "HTTP 401: "
    assert real_http_prefix(_real_exception("value", "x", -1)) == "HTTP -1: "
