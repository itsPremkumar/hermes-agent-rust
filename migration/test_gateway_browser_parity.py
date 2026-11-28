"""Python-side freshness guard for the native ``gateway_browser`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_browser_fixtures`` (the cited real
Python/TypeScript facts), asserts the committed fixture bytes still match, and re-reads every
constant/allowlist from the pinned sources with :mod:`ast` (and the desktop gates from their
Markdown/TypeScript contracts). The Rust replay lives in
``rust/hermes_backend/tests/gateway_browser_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_browser_fixtures import (
    ADVISORY,
    ALWAYS_BLOCKED_NETWORKS,
    BLOCKED_HOSTNAMES,
    BLOCKED_IPV6_SPECIAL_USE_NETWORKS,
    CDP_NON_FETCHING_METHODS,
    CDP_PRIVATE_PAGE_ALLOWED_METHODS,
    CGNAT_NETWORK,
    CONTAINMENT_ACTIONS,
    DEFAULT_TIMEOUT_S,
    DEVTOOLS_FILE,
    EPHEMERAL_ROOT_PARTS,
    FACT_KEYS,
    HTTP_SCHEMES,
    INTERNAL_TARGET_PREFIXES,
    KINDS,
    MAX_SSRF_CONNECT_IPS,
    MAX_TIMEOUT_S,
    METHOD_PARAM_GUARDS,
    METADATA_V4,
    MIN_TIMEOUT_S,
    OPEN_EXTERNAL_CHANNEL,
    ORIGINLESS_PAGE_PREFIXES,
    PAGE_URL_UNVERIFIED,
    PREVIEW_EXTERNAL_CHANNEL,
    PREVIEW_EXTERNAL_SCHEMES,
    PREVIEW_GUEST_PARTITION,
    PRIVATE_DIR_MODE_BITS,
    PRIVATE_HOST_SUFFIXES,
    SANDBOX_BYPASS_ARGS,
    SESSION_NAME_RE,
    TEXT_INPUT_METHOD_PREFIX,
    TRUSTED_PRIVATE_IP_HOSTS,
    URL_LITERAL_RE,
    VERDICT_KEYS,
    _build,
    _cases,
    _call_names,
    _CDP_TOOL,
    _DESKTOP_AGENTS,
    _DESKTOP_ENG,
    _GUEST_PRELOAD,
    _LAUNCHER,
    _LIFECYCLE,
    _MAIN_TS,
    _PRELOAD_ENTRY,
    _PREVIEW_EXTERNAL,
    _RECOMPUTE,
    _URL_POLICY,
    _URL_SAFETY,
    _USE_CLI,
    _WINDOW_POLICY,
    _dict_keys,
    _frozenset_literal,
    _int_constants,
    _ip_network_call,
    _literal_assign,
    _network_literal,
    _path_suffix_strings,
    _re_pattern,
    _text,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_browser.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "cdp_target": 10,
    "url_safety": 15,
    "cdp_call": 14,
    "open_external": 11,
    "guest_containment": 8,
    "download": 7,
    "teardown": 11,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Allowances are re-read from the pinned files, never from this test's constants."""
    assert _frozenset_literal(_URL_SAFETY, "_HTTP_SCHEMES") == HTTP_SCHEMES
    assert _frozenset_literal(_URL_SAFETY, "_BLOCKED_HOSTNAMES") == BLOCKED_HOSTNAMES
    assert tuple(_literal_assign(_URL_SAFETY, "_METADATA_V4")) == METADATA_V4
    assert _network_literal(_URL_SAFETY, "_ALWAYS_BLOCKED_NETWORKS") == ALWAYS_BLOCKED_NETWORKS
    assert (_network_literal(_URL_SAFETY, "_BLOCKED_IPV6_SPECIAL_USE_NETWORKS")
            == BLOCKED_IPV6_SPECIAL_USE_NETWORKS)
    assert _ip_network_call(_URL_SAFETY, "_CGNAT_NETWORK") == CGNAT_NETWORK
    assert _ip_network_call(_URL_POLICY, "_CGNAT") == CGNAT_NETWORK
    assert _frozenset_literal(_URL_SAFETY, "_TRUSTED_PRIVATE_IP_HOSTS") == TRUSTED_PRIVATE_IP_HOSTS
    assert _literal_assign(_URL_SAFETY, "_MAX_SSRF_CONNECT_IPS") == MAX_SSRF_CONNECT_IPS
    assert tuple(_literal_assign(_URL_POLICY, "_PRIVATE_HOST_SUFFIXES")) == PRIVATE_HOST_SUFFIXES

    assert tuple(sorted(_literal_assign(_CDP_TOOL, "_CDP_PRIVATE_PAGE_ALLOWED_METHODS"))) == CDP_PRIVATE_PAGE_ALLOWED_METHODS
    assert tuple(_literal_assign(_CDP_TOOL, "_ORIGINLESS_PAGE_PREFIXES")) == ORIGINLESS_PAGE_PREFIXES
    assert ORIGINLESS_PAGE_PREFIXES + ("file:",) == INTERNAL_TARGET_PREFIXES
    assert _literal_assign(_CDP_TOOL, "_PAGE_URL_UNVERIFIED") == PAGE_URL_UNVERIFIED
    assert _dict_keys(_CDP_TOOL, "_METHOD_PARAM_GUARDS") == METHOD_PARAM_GUARDS
    assert tuple(sorted(_frozenset_literal(_CDP_TOOL, "_CDP_NON_FETCHING_METHODS"))) == CDP_NON_FETCHING_METHODS
    assert _literal_assign(_CDP_TOOL, "_TEXT_INPUT_METHOD_PREFIX") == TEXT_INPUT_METHOD_PREFIX
    assert "max(1.0, min(safe_timeout, 300.0))" in _text(_CDP_TOOL)

    assert (_literal_assign(_USE_CLI, "_DEFAULT_TIMEOUT_S"),
            _literal_assign(_USE_CLI, "_MIN_TIMEOUT_S"),
            _literal_assign(_USE_CLI, "_MAX_TIMEOUT_S")) == (DEFAULT_TIMEOUT_S, MIN_TIMEOUT_S, MAX_TIMEOUT_S)
    assert _re_pattern(_USE_CLI, "_SESSION_RE") == SESSION_NAME_RE
    assert _re_pattern(_USE_CLI, "_URL_RE") == URL_LITERAL_RE

    assert _literal_assign(_LAUNCHER, "_DEVTOOLS_FILE") == DEVTOOLS_FILE
    assert tuple(_literal_assign(_LAUNCHER, "CHROMIUM_SANDBOX_BYPASS_ARGS")) == SANDBOX_BYPASS_ARGS
    assert _path_suffix_strings(_LAUNCHER, "_ephemeral_root") == EPHEMERAL_ROOT_PARTS
    assert tuple(sorted(
        set(_int_constants(_LAUNCHER, "_is_private_dir"))
        | set(_int_constants(_LAUNCHER, "_private_dir")))) == PRIVATE_DIR_MODE_BITS

    cleanup = _call_names(_LIFECYCLE, "cleanup_single_session")
    assert cleanup.index("stop_cdp_supervisor") < cleanup.index("pop")
    assert "release_session_backend" in cleanup
    release = _call_names(_LIFECYCLE, "release_session_backend")
    assert release.index("_close_cloud_session") < release.index("stop_browser")


def test_desktop_gates_still_match_real_source() -> None:
    """GHSA-9f4c-93c8-jc8g's three gates are text-asserted, not copied from this test."""
    agents, eng = _text(_DESKTOP_AGENTS), _text(_DESKTOP_ENG)
    window, preload = _text(_WINDOW_POLICY), _text(_GUEST_PRELOAD)
    assert ADVISORY in agents and ADVISORY in eng and ADVISORY in window
    assert "`setWindowOpenHandler` denies everything" in agents
    assert "no `allowpopups`" in agents
    assert PREVIEW_GUEST_PARTITION in agents and PREVIEW_GUEST_PARTITION in eng
    assert "`http:`/`https:` only" in agents
    assert "return { action: 'deny' }" in window
    assert "event.isTrusted !== true" in preload
    assert "event.button ?? 0) !== 0" in preload
    assert "closest('a[target=\"_blank\"]')" in preload
    assert "ipcRenderer.sendToHost" in _text(_PRELOAD_ENTRY)
    assert "file:" in eng and "shell.openPath" in eng
    assert f"ipcMain.handle('{OPEN_EXTERNAL_CHANNEL}'" in _text(_MAIN_TS)
    assert PREVIEW_EXTERNAL_CHANNEL == "preview-open-external"
    assert PREVIEW_EXTERNAL_SCHEMES == ("https:", "http:")


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 76
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["cdp_private_page_allowed_methods"] == list(CDP_PRIVATE_PAGE_ALLOWED_METHODS)
    assert schema["internal_target_prefixes"] == list(INTERNAL_TARGET_PREFIXES)
    assert schema["method_param_guards"] == list(METHOD_PARAM_GUARDS)
    assert schema["cdp_non_fetching_methods"] == list(CDP_NON_FETCHING_METHODS)
    assert schema["http_schemes"] == list(HTTP_SCHEMES)
    assert schema["blocked_hostnames"] == list(BLOCKED_HOSTNAMES)
    assert schema["metadata_v4"] == list(METADATA_V4)
    assert schema["always_blocked_networks"] == list(ALWAYS_BLOCKED_NETWORKS)
    assert schema["blocked_ipv6_special_use_networks"] == list(BLOCKED_IPV6_SPECIAL_USE_NETWORKS)
    assert schema["cgnat_network"] == CGNAT_NETWORK
    assert schema["trusted_private_ip_hosts"] == list(TRUSTED_PRIVATE_IP_HOSTS)
    assert schema["preview_guest_partition"] == PREVIEW_GUEST_PARTITION
    assert schema["preview_external_schemes"] == list(PREVIEW_EXTERNAL_SCHEMES)
    assert schema["open_external_channel"] == OPEN_EXTERNAL_CHANNEL
    assert schema["advisory"] == ADVISORY
    assert schema["containment_actions"] == list(CONTAINMENT_ACTIONS)
    assert schema["ephemeral_root_parts"] == list(EPHEMERAL_ROOT_PARTS)
    assert schema["private_dir_mode_bits"] == list(PRIVATE_DIR_MODE_BITS)


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert tuple(case["expected"]) == VERDICT_KEYS[case["kind"]], case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
