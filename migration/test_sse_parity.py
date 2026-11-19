"""F3 parity: the committed SSE fixtures match the Python originals.

The Rust gate (`rust/hermes_providers/tests/sse_parity.rs`) replays these
fixtures through the Rust parser; this test keeps them honest on the Python
side by regenerating the record and comparing byte-for-byte.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))

FIXTURES = _REPO_ROOT / "migration" / "fixtures" / "sse_parity.json"

pytest.importorskip("agent.chat_completion_helpers")


def _record() -> list[dict]:
    from agent.chat_completion_helpers import (
        _parse_provider_sse_events,
        _provider_stream_error_from_text,
    )

    sse_texts = [
        'data: {"choices": [{"delta": {"content": "hi"}}]}\n\n',
        'event: error\ndata: {"error": {"message": "boom", "code": 429}}\n\n',
        "data: [DONE]\n\n",
        ": keepalive\n\n",
        "data:\n\n",
        "event: ping\ndata: {} id: x\n\n",
        'data: {"error": {"message": "quota", "status_code": 402}}\n\ndata: tail\n\n',
        "id: 7\nretry: 250\ndata: {\"x\": 1}\n\n",
        "HTTP_STATUS/503 upstream\ndata: {}\n\n",
        "data: not-json\n\n",
    ]
    cases = []
    for text in sse_texts:
        cases.append(
            {"kind": "sse", "text": text, "events": _parse_provider_sse_events(text)}
        )
    err_texts = [
        ("error", 'event: error\ndata: {"message": "rate limited", "code": 429}\n\n'),
        ("error", 'data: {"message": "unauthorized", "status_code": 401}\n\n'),
        ("error", "data: plain provider meltdown\n\n"),
        ("error", ": only comments\n\n"),
        ("stop", 'data: {"choices": [{"finish_reason": "stop"}]}\n\n'),
        ("error", 'data: {"error": {"message": "no code but message", "extra": 1}}\n\n'),
    ]
    for finish, text in err_texts:
        exc = _provider_stream_error_from_text(text, finish)
        cases.append(
            {
                "kind": "error_text",
                "text": text,
                "finish": finish,
                "result": None
                if exc is None
                else {
                    "status_code": exc.status_code,
                    "body": exc.body,
                    "raw_text": exc.raw_text,
                },
            }
        )
    return cases


def test_sse_fixtures_current():
    committed = json.loads(FIXTURES.read_text(encoding="utf-8"))
    assert committed == _record(), (
        "SSE parity fixtures are stale — re-run migration/gen_sse_fixtures-style record "
        "(see test body) and commit the result"
    )
