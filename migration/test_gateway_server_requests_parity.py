"""Freshness guard for SERVER→CLIENT REQUEST decision fixtures.

Re-reads the pinned Python/TS wire shapes at import time (the generator asserts them with
:mod:`ast`), recomputes every recorded verdict from its injected facts with the stdlib mirror, and
fails if the committed fixture bytes drift. No imports of a gateway service, no pydantic, no socket,
no clock, no store.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_server_requests_fixtures import (
    BATCH_OUTCOMES,
    CANCEL_REASONS,
    ID_HEX_LEN,
    MIRRORS,
    METHOD_REQUEST_CANCEL,
    NOT_SHOWN_CODE,
    NOT_SHOWN_MESSAGE,
    REGISTERED_METHODS,
    SERVER_REQUEST_METHODS,
    SRQ_PREFIX,
    STATUSES,
    build,
    cases,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_server_requests.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_and_ts_sources() -> None:
    schema = _load()["schema"]
    assert schema["module"] == "gateway_server_requests"
    assert schema["request_id_prefix"] == SRQ_PREFIX == "srq-"
    assert schema["request_id_hex_len"] == ID_HEX_LEN == 12
    assert schema["method_request_cancel"] == METHOD_REQUEST_CANCEL == "request.cancel"
    assert schema["not_shown_code"] == NOT_SHOWN_CODE == 4404
    assert schema["not_shown_message"] == NOT_SHOWN_MESSAGE
    assert schema["cancel_reasons"] == CANCEL_REASONS
    assert schema["statuses"] == STATUSES
    assert schema["batch_outcomes"] == BATCH_OUTCOMES
    assert schema["server_request_methods"] == SERVER_REQUEST_METHODS
    assert schema["python_registered_methods"] == sorted(REGISTERED_METHODS) == SERVER_REQUEST_METHODS
    assert schema["case_kinds"] == list(MIRRORS)


def test_case_count_and_unique_names() -> None:
    recorded = _load()["cases"]
    assert len(recorded) == 38
    assert len({case["name"] for case in recorded}) == 38
    assert {case["kind"] for case in recorded} == set(MIRRORS)


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert case["kind"] in MIRRORS, case["name"]
        assert MIRRORS[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_the_case_builder_is_deterministic() -> None:
    assert cases() == cases()
