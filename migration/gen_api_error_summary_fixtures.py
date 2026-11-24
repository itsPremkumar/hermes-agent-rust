"""Record deterministic API-error-summary decisions from the pinned Python.

F4-Loop port of the three module-level pure functions in ``agent/api_error_summary.py``. The REAL
Python helpers are imported and *executed* on injected facts:

* ``is_provider_stream_parse_error`` (``agent/api_error_summary.py:37-40``) plus the real
  ``PROVIDER_STREAM_PARSE_MARKERS`` table (``:18-34``).
* ``_is_xai_entitlement_text`` (``:63-69``).
* ``_http_prefix`` (``:72-74``).

The real exception's type and ``str(error).lower()`` are produced by the ``_real_exception`` /
``_derived`` adapters because Rust cannot make an ``isinstance`` check over an injected fact; the
lowercase text and the exception family are recorded as injected facts. The mixin methods
(``_summarize_api_error``, ``_is_entitlement_failure``, ``_decorate_xai_entitlement_error``,
``_coerce_api_error_detail``, ``_mask_api_key_for_logs``, ``_clean_error_message``) are NOT ported —
they are side-effectful / redaction / agent-bound and out of the three-def scope. The Rust replay
is ``rust/hermes_core/tests/api_error_summary_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_api_error_summary_fixtures.py
"""

from __future__ import annotations

import json
import ssl
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.api_error_summary import (  # noqa: E402
    PROVIDER_STREAM_PARSE_MARKERS,
    _http_prefix as real_http_prefix,
    _is_xai_entitlement_text as real_entitlement,
    is_provider_stream_parse_error as real_stream_parse,
)

OUT = _REPO / "migration" / "fixtures" / "api_error_summary.json"


# ---- injected-fact adapters over the REAL helpers --------------------------


def _real_exception(kind: str, message: str, status_code: int | None) -> BaseException:
    """Build the real exception family named by ``kind`` (the `isinstance` checks at :39-40)."""
    exc = {
        "value": lambda: ValueError(message),
        "type": lambda: TypeError(message),
        "unicode": lambda: UnicodeEncodeError("ascii", message, 0, 1, "bad"),
        "json": lambda: json.JSONDecodeError(message, "doc", 0),
        "ssl": lambda: ssl.SSLError(message),
        "other": lambda: RuntimeError(message),
    }[kind]()
    # `_http_prefix` reads `getattr(error, "status_code", None)` (:73); attach the injected fact.
    if status_code is not None:
        exc.status_code = status_code
    return exc


def _derived(facts: dict) -> dict:
    """The one Python read the Rust side cannot make itself: real `str(exc).lower()`."""
    exc = _real_exception(facts["error_kind"], facts["error_message"], facts["status_code"])
    return {"error_text_lower": str(exc).lower()}


def _expected(facts: dict) -> dict:
    exc = _real_exception(facts["error_kind"], facts["error_message"], facts["status_code"])
    assert str(exc).lower() == facts["error_text_lower"]
    return {
        "is_provider_stream_parse_error": real_stream_parse(exc),
        "is_xai_entitlement_text": real_entitlement(facts["error_text_lower"]),
        "http_prefix": real_http_prefix(exc),
    }


# ---- deterministic cases ---------------------------------------------------


def facts(
    name: str,
    error_kind: str,
    error_message: str,
    *,
    status_code: int | None = None,
) -> dict:
    source = {
        "error_kind": error_kind,
        "error_message": error_message,
        "status_code": status_code,
    }
    return {"name": name, "facts": {**source, **_derived(source)}}


CASES = [
    # 1-4. Representative jiter markers (the full 15-entry table is pinned in the freshness test).
    facts("value_expected_value_marker", "value", "Expected value at line 1 column 2"),
    facts("value_expected_ident_marker", "value", "expected ident at line 3 column 4"),
    facts("value_eof_parsing_value_marker", "value", "EOF while parsing a value at line 2"),
    facts(
        "value_found_while_parsing_string_marker",
        "value",
        "Control character found while parsing a string at line 1",
    ),
    # 5. A plain ValueError with no marker is not a stream-parse error.
    facts("value_no_marker", "value", "plain failure"),
    # 6-10. Non-ValueError families and the two explicitly excluded decode subclasses.
    facts("type_with_marker_not_value_error", "type", "Expected value at line 1"),
    facts("json_decode_excluded", "json", "Expected value at line 1 column 2"),
    facts("unicode_encode_excluded", "unicode", "Expected value at line 1"),
    facts("ssl_error_not_value_error", "ssl", "Expected value at line 1"),
    facts("runtime_error_with_marker", "other", "Expected value at line 1"),
    # 11-12. Marker scan is case-insensitive and substring-based.
    facts("mixed_case_marker", "value", "EXPECTED VALUE AT LINE 1"),
    facts(
        "embedded_marker_in_long_text",
        "value",
        "sdk wrapper: Expected value at line 9 column 3 (frame 2)",
    ),
    # 13-18. `_is_xai_entitlement_text` branches (all gated on the injected lowercase text).
    facts(
        "entitlement_active_grok_subscription",
        "value",
        "You do not have an active Grok subscription",
    ),
    facts(
        "entitlement_out_of_resources_with_grok",
        "value",
        "Out of available resources for grok this model",
    ),
    facts("entitlement_out_of_resources_no_grok", "value", "Out of available resources"),
    facts(
        "entitlement_permission_with_grok",
        "value",
        "The caller does not have permission to use grok",
    ),
    facts("entitlement_permission_no_grok", "value", "does not have permission"),
    facts("entitlement_unrelated", "value", "some other provider error"),
    # 19-24. `_http_prefix` truthiness: 0/None are falsy, any other int (incl. negative) is truthy.
    facts("http_401", "value", "unauthorized", status_code=401),
    facts(
        "http_403_entitlement",
        "value",
        "You do not have an active Grok subscription",
        status_code=403,
    ),
    facts("http_200", "value", "ok", status_code=200),
    facts("http_zero_falsy", "value", "x", status_code=0),
    facts("http_none", "value", "x", status_code=None),
    facts("http_negative_truthy", "value", "x", status_code=-1),
    # 25. All three helpers fire on one combined fact bundle.
    facts(
        "combined_stream_and_status",
        "value",
        "Expected value at line 1 column 2; does not have permission for grok",
        status_code=500,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    assert 15 <= len(cases) <= 25
    assert len(PROVIDER_STREAM_PARSE_MARKERS) == 15
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
