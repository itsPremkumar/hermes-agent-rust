"""Python-side freshness guard for the native Ollama init fixtures.

Re-runs the two REAL helpers (``_configure_ollama_num_ctx`` and
``_clamp_compressor_to_ollama_num_ctx``, imported from the real source by the generator) over
every recorded literal case and checks the verdict still matches
``migration/fixtures/agent_init_ollama.json``. A change to either Python body, its log strings or
the injected-boundary call shape fails this guard until the fixture is regenerated.

The side-effecting boundaries are recorded fakes; no HTTP, clock, env, config, user home, lock or
LLM is read. The Rust replay is ``rust/hermes_core/tests/agent_init_ollama_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_agent_init_ollama_fixtures import (  # noqa: E402
    CASES,
    _expected,
    _real_module,
)

FIXTURE = _HERE / "fixtures" / "agent_init_ollama.json"

FACT_KEYS = {
    "override",
    "is_local_server",
    "api_key_is_string",
    "api_key",
    "detected_num_ctx",
    "detection_raises",
    "config_context_length",
    "quiet_mode",
    "compressor_context_length",
    "base_url",
    "provider",
    "model",
    "api_mode",
}
NUM_CTX_KEYS = {
    "num_ctx",
    "invalid_override_logged",
    "detection_attempted",
    "detection_api_key",
    "detection_accepted",
    "detection_failed_logged",
    "cap_applied",
    "cap_from",
    "cap_to",
    "info_logged",
    "info_source",
}
CLAMP_KEYS = {"applied", "from", "to"}
BOOL_FACT_KEYS = {
    "is_local_server",
    "api_key_is_string",
    "detection_raises",
    "quiet_mode",
}
INT_FACT_KEYS = {"detected_num_ctx", "config_context_length", "compressor_context_length"}
STR_FACT_KEYS = {"api_key", "base_url", "provider", "model", "api_mode"}
BOOL_NUM_CTX_KEYS = NUM_CTX_KEYS - {
    "num_ctx",
    "detection_api_key",
    "cap_from",
    "cap_to",
    "info_source",
}
OPTIONAL_INT_NUM_CTX_KEYS = {"num_ctx", "cap_from"}
SOURCE_LABELS = {"model.ollama_num_ctx", "model max from Ollama /api/show"}


def test_agent_init_ollama_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [source["name"] for source in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no live objects, paths or secrets."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        facts = case["facts"]
        assert set(facts) == FACT_KEYS, case["name"]
        for key in BOOL_FACT_KEYS:
            assert isinstance(facts[key], bool), (case["name"], key)
        for key in INT_FACT_KEYS:
            assert isinstance(facts[key], int), (case["name"], key)
        for key in STR_FACT_KEYS:
            assert isinstance(facts[key], str), (case["name"], key)
        # The override is a JSON literal coerced by the real int() call, never a live object.
        assert facts["override"] is None or isinstance(
            facts["override"], (bool, int, float, str)
        ), case["name"]

        expected = case["expected"]
        assert set(expected) == {"num_ctx", "clamp"}, case["name"]
        assert set(expected["num_ctx"]) == NUM_CTX_KEYS, case["name"]
        assert set(expected["clamp"]) == CLAMP_KEYS, case["name"]
        for key in BOOL_NUM_CTX_KEYS:
            assert isinstance(expected["num_ctx"][key], bool), (case["name"], key)
        for key in OPTIONAL_INT_NUM_CTX_KEYS:
            assert expected["num_ctx"][key] is None or isinstance(
                expected["num_ctx"][key], int
            ), (case["name"], key)
        assert isinstance(expected["num_ctx"]["cap_to"], int), case["name"]
        key = expected["num_ctx"]["detection_api_key"]
        assert key is None or isinstance(key, str), case["name"]
        label = expected["num_ctx"]["info_source"]
        assert label is None or label in SOURCE_LABELS, case["name"]
        for key in CLAMP_KEYS:
            assert isinstance(expected["clamp"][key], int if key != "applied" else bool), (
                case["name"],
                key,
            )


def test_real_helper_rules_are_pinned() -> None:
    """The pivotal rules of both real helpers keep their recorded behaviour."""
    assert hasattr(_real_module, "_configure_ollama_num_ctx")
    assert hasattr(_real_module, "_clamp_compressor_to_ollama_num_ctx")

    by_name = {case["name"]: _expected(case["facts"]) for case in CASES}
    base = CASES[0]["facts"]

    def verdict(**changes: object) -> dict:
        return _expected({**base, **changes})

    # :14-19 — override blocks the probe; int() truncates floats and accepts bools/strings.
    assert verdict(override=8192, is_local_server=True)["num_ctx"]["num_ctx"] == 8192
    assert verdict(override=8192, is_local_server=True)["num_ctx"]["detection_attempted"] is False
    assert verdict(override=8192.9)["num_ctx"]["num_ctx"] == 8192
    assert verdict(override="16384")["num_ctx"]["num_ctx"] == 16384
    assert verdict(override=True)["num_ctx"]["num_ctx"] == 1
    assert verdict(override="bogus")["num_ctx"]["invalid_override_logged"] is True

    # :20-28 — only a local server probes; a callable api key is coerced to "".
    assert verdict(is_local_server=False, detected_num_ctx=8192)["num_ctx"]["num_ctx"] is None
    assert verdict(is_local_server=True, detected_num_ctx=8192)["num_ctx"]["num_ctx"] == 8192
    assert (
        verdict(is_local_server=True, api_key_is_string=False, detected_num_ctx=8192)["num_ctx"][
            "detection_api_key"
        ]
        == ""
    )
    assert verdict(is_local_server=True, detection_raises=True)["num_ctx"][
        "detection_failed_logged"
    ] is True

    # :31-41 — cap only a detected value; an override is never capped.
    assert verdict(is_local_server=True, detected_num_ctx=65536, config_context_length=8192)[
        "num_ctx"
    ]["num_ctx"] == 8192
    assert verdict(override=16384, config_context_length=8192)["num_ctx"]["num_ctx"] == 16384

    # :42-48 — the source label keys off override presence, even when the probe supplied the value.
    assert by_name["override_invalid_then_probe_success"]["num_ctx"]["info_source"] == (
        "model.ollama_num_ctx"
    )
    assert by_name["detected_capped"]["num_ctx"]["info_source"] == (
        "model max from Ollama /api/show"
    )
    assert verdict(override=4096, quiet_mode=True)["num_ctx"]["info_logged"] is False

    # :59-68 — clamp only when num_ctx is positive and strictly smaller than the compressor window.
    assert verdict(override=4096, compressor_context_length=8192)["clamp"] == {
        "applied": True,
        "from": 8192,
        "to": 4096,
    }
    assert verdict(override=4096, compressor_context_length=4096)["clamp"]["applied"] is False
    assert verdict(compressor_context_length=8192)["clamp"]["applied"] is False
