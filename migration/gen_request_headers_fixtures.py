"""Record deterministic request-header helper results from the pinned Python.

Pure helpers only -- no network, no config reads, no user state, no clock.
Every API key / token is an injected opaque placeholder; no real credential is
ever materialized into a fixture. The Rust port in
``hermes_providers::request_headers`` replays these byte-for-byte in
``rust/hermes_providers/tests/request_headers_parity.rs``.

Sources of truth (all real functions in the repo):
  - agent/redact_headers.py::redact_header_credentials, ::SECRET_HEADER_NAME_LIST
    (imported directly -- pure, only depends on ``re``).
  - hermes_cli/config_providers.py::normalize_extra_headers (imported directly).
  - agent/transports/codex.py::_merge_extra_headers (imported directly).
  - agent/anthropic_adapter.py::_beta_header / ::_attribution_headers,
    agent/turn_api_request.py::_set_extra_header,
    agent/model_metadata.py::_auth_headers -- those modules import ``ruamel``
    at module scope, so their tiny pure bodies are mirrored verbatim below
    (with the version / token injected instead of reading env or key sources).

Regenerate with:
    <test python> migration/gen_request_headers_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from agent.redact_headers import SECRET_HEADER_NAME_LIST, redact_header_credentials
from hermes_cli.config_providers import normalize_extra_headers
from agent.transports.codex import _merge_extra_headers as python_merge_extra_headers

OUT = Path(__file__).resolve().parent / "fixtures" / "request_headers.json"


# ---- mirrors of the real pure helpers in ruamel-dependent modules ----------

def _beta_header(betas: list) -> dict:
    """agent/anthropic_adapter.py::_beta_header (verbatim pure body)."""
    return {"anthropic-beta": ",".join(betas)} if betas else {}


def _attribution_headers(version: str) -> dict:
    """agent/anthropic_adapter.py::_attribution_headers with version injected."""
    return {
        "HTTP-Referer": "https://hermes-agent.nousresearch.com",
        "X-Title": "Hermes Agent",
        "User-Agent": f"HermesAgent/{version}",
    }


def _set_extra_header(headers: dict, key: str, value: str) -> dict:
    """agent/turn_api_request.py::_set_extra_header (copy-on-write)."""
    updated = dict(headers or {})
    updated[key] = value
    return updated


def _auth_headers(token: object = "") -> dict:
    """agent/model_metadata.py::_auth_headers with an injected opaque token."""
    return {"Authorization": f"Bearer {token}"} if token else {}


def _merge(existing: dict, additions: dict) -> dict:
    """Call the real agent/transports/codex.py::_merge_extra_headers (mutates)."""
    kwargs: dict[str, Any] = {"extra_headers": existing}
    python_merge_extra_headers(kwargs, **additions)
    return kwargs["extra_headers"]


# ---- deterministic cases ---------------------------------------------------

CONSTRUCTION_CASES = [
    ("normalize-mixed", "normalize_extra_headers",
     {"A": "b", "N": None, "Num": 1, "Bool": True},
     lambda a: normalize_extra_headers(a)),
    ("normalize-non-dict", "normalize_extra_headers", "not a dict",
     lambda a: normalize_extra_headers(a)),
    ("merge-most-specific-wins", "merge_extra_headers",
     {"existing": {"A": "old", "keep": 1, "": "drop"}, "additions": {"A": "new", "X": "y"}},
     lambda a: _merge(a["existing"], a["additions"])),
    ("set-header-copy-on-write", "set_extra_header",
     {"headers": {"A": "old"}, "key": "A", "value": "new"},
     lambda a: _set_extra_header(a["headers"], a["key"], a["value"])),
    ("beta-header-two", "beta_header", ["a", "b"],
     lambda a: _beta_header(a)),
    ("beta-header-empty", "beta_header", [],
     lambda a: _beta_header(a)),
    ("attribution-headers", "attribution_headers", "1.2.3",
     lambda a: _attribution_headers(a)),
    ("bearer-token", "bearer_auth_headers", "OPAQUE-TOKEN",
     lambda a: _auth_headers(a)),
    ("bearer-empty", "bearer_auth_headers", "",
     lambda a: _auth_headers(a)),
]

REDACTION_CASES = [
    ("raw-line-lower", "x-api-key: sk-SECRET123"),
    ("raw-line-upper", "X-API-KEY: sk-SECRET123"),
    ("raw-line-indented", "  x-api-key: sk-SECRET123"),
    ("inline-midline", "prefix x-api-key: sk-SECRET123 suffix"),
    ("curl-double-quoted", 'curl -H "x-api-key: sk-SECRET123" https://x'),
    ("curl-single-quoted", "curl -H 'x-auth-token: tok-SECRET' https://y"),
    ("curl-unquoted", "curl -H x-api-key:sk-SECRET123 https://x"),
    ("cookie-raw-line", "Cookie: sid=SESSION123; other=1"),
    ("cookie-inline-midline", "the cookie: sid=SESSION123 here"),
    ("json-form-untouched", '"x-api-key": "sk-SECRET123"'),
    ("already-masked-untouched", "x-api-key: *** see docs"),
    ("multiline-crlf", "line1\r\nx-api-key: sk-SECRET\r\nline3"),
    ("lookalike-name-untouched", "my-x-api-key-extra: sk-SECRET"),
]

HEADER_NAME_CASES = [
    ("secret-lower", "x-api-key"),
    ("secret-upper", "X-API-KEY"),
    ("not-a-secret", "x-custom-key"),
]


def collect() -> dict:
    """Recompute the whole fixture from the pinned Python (deterministically)."""
    return {
        "construction": [
            {
                "name": name,
                "func": func,
                "input": inp,
                "expected": call(inp),
            }
            for name, func, inp, call in CONSTRUCTION_CASES
        ],
        "redaction": [
            {
                "name": name,
                "input": text,
                "expected": redact_header_credentials(text),
            }
            for name, text in REDACTION_CASES
        ],
        "header_names": [
            {
                "name": name,
                "input": value,
                "expected": value.lower() in SECRET_HEADER_NAME_LIST,
            }
            for name, value in HEADER_NAME_CASES
        ],
    }


def main() -> None:
    fixtures = collect()
    total = sum(len(v) for v in fixtures.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
