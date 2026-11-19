"""Python-side freshness guard for the native ``browser_exec`` /
``browser_vault`` / ``vision_analyze`` fixtures.

Re-records every section from the pinned Python with the same stubs the
generator uses (no browser, CDP endpoint, download or model call; the process
runs against a throwaway ``HERMES_HOME`` and workdir) and asserts the committed
fixture bytes still match. The recording embeds the generator's throwaway
roots in two message families (browser workspace paths, the credential-file
refusal path); those are substituted before comparing, exactly like the Rust
parity test does.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

from gen_browser_vision_fixtures import (
    _HERMES_HOME,
    _WORKDIR,
    _browser_exec_cases,
    _browser_vault_cases,
    _derivations,
    _live_definitions,
    _pin_vault_backends,
    _prepare_workdir,
    _python_only_cases,
    _vision_cases,
    _vision_schema,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "browser_vision.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _fresh() -> dict:
    """Re-record every replayed section with the generator's own stubs."""
    # The generator sets HERMES_HOME at import time; sibling fixture generators
    # do the same, and pytest imports every test module before running any —
    # the last import wins, so this module's re-record would silently embed a
    # sibling's throwaway home. Re-pin before recording.
    os.environ["HERMES_HOME"] = _HERMES_HOME
    _prepare_workdir()
    with _pin_vault_backends():
        return {
            "schemas": _live_definitions(),
            "vision_schema": _vision_schema(),
            "derivations": _derivations(),
            "cases": _browser_exec_cases() + _browser_vault_cases() + _vision_cases(),
            "python_only_cases": _python_only_cases(),
        }


def _substitute(value, replacements):
    if isinstance(value, str):
        for old, new in replacements:
            value = value.replace(old, new)
        return value
    if isinstance(value, list):
        return [_substitute(item, replacements) for item in value]
    if isinstance(value, dict):
        return {key: _substitute(item, replacements) for key, item in value.items()}
    return value


def _expected() -> dict:
    """The committed fixture with the recording roots swapped for this run's.

    The recorded tool results are JSON documents, so their path bytes are
    backslash-escaped and the substitution matches the escaped form.
    """
    doc = _load()
    meta = doc["meta"]

    def json_escaped(path: str) -> str:
        return path.replace("\\", "\\\\")

    replacements = [
        (json_escaped(meta["hermes_home"]), json_escaped(_HERMES_HOME)),
        (json_escaped(meta["workdir"]), json_escaped(_WORKDIR)),
    ]
    return _substitute({key: value for key, value in doc.items() if key != "meta"}, replacements)


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    by_tool = {}
    for case in cases:
        by_tool.setdefault(case["tool"], []).append(case)
    assert len(by_tool["browser_exec"]) == 18
    assert len(by_tool["browser_vault"]) == 11
    assert len(by_tool["vision_analyze"]) == 33
    assert len(cases) == 62
    assert len(doc["python_only_cases"]) == 7
    assert set(doc["schemas"]) == {"browser_exec", "browser_vault"}
    assert set(doc["vision_schema"]) == {"name", "description", "parameters"}
    assert doc["vision_schema"]["name"] == "vision_analyze"
    assert set(doc["derivations"]) == {
        "clamp_timeout",
        "session_name_valid",
        "task_id_safe_names",
        "legacy_cloud_config",
        "code_url_verdict_default_hermetic",
        "code_url_verdict_cloud_backend",
        "code_url_verdict_hybrid_sidecar",
        "code_url_verdict_website_policy",
    }


def test_schemas_match_pinned_definitions() -> None:
    doc = _expected()
    fresh = _fresh()
    assert fresh["schemas"] == doc["schemas"]
    assert fresh["vision_schema"] == doc["vision_schema"]


def test_derivations_match_python_source() -> None:
    doc = _expected()
    assert _fresh()["derivations"] == doc["derivations"]


def test_cases_match_python_source() -> None:
    doc = _expected()
    recorded = {(case["tool"], case["name"]): case for case in doc["cases"]}
    fresh_cases = _fresh()["cases"]
    assert {(case["tool"], case["name"]) for case in fresh_cases} == set(recorded)
    for case in fresh_cases:
        recorded_case = recorded[(case["tool"], case["name"])]
        assert case["args"] == recorded_case["args"], case["name"]
        assert case["expected"] == recorded_case["expected"], case["name"]
        assert case.get("raw") == recorded_case.get("raw"), case["name"]


def test_python_only_cases_match_python_source() -> None:
    doc = _expected()
    fresh = {(case["tool"], case["name"], case["expected"]) for case in _fresh()["python_only_cases"]}
    recorded = {
        (case["tool"], case["name"], case["expected"]) for case in doc["python_only_cases"]
    }
    assert fresh == recorded
