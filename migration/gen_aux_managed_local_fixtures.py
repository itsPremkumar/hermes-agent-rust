"""Record deterministic managed-local auxiliary decisions from pinned Python.

Source of truth: ``agent/auxiliary_managed_local.py``. It has exactly two defs,
both verified present by reading the module (no helpers are invented here):

  * ``_managed_local_netloc`` (`:14-31`) — TTL-cached parse of the supervisor
    state file's ``base_url`` into a lowercased netloc.
  * ``_is_managed_local_endpoint`` (`:34-44`) — compares an endpoint's netloc
    to that managed netloc.

The impure seams are replaced with in-memory fakes only:

  * the late import ``hermes_cli.local_runtime.supervisor.state_path`` is a
    stub whose ``read_text`` returns the injected ``state_text`` (or raises
    ``OSError`` when it is ``None``) — no file, env, network or subprocess;
  * ``time.monotonic`` is patched to the injected ``now``;
  * ``_managed_local_cache`` is seeded with the injected ``(cache_ts,
    cache_netloc)``.

All recorded values are obviously fake hostnames/ports/JSON. No output is
set-derived (no sets are iterated; the only netloc ordering is the single
string produced by ``urlparse``), so the fixture is byte-stable for a pinned
Python. The Rust replay lives in
``rust/hermes_core/tests/aux_managed_local_parity.rs`` and the decision core
in ``rust/hermes_core/src/aux_managed_local.rs`` (an honest PARTIAL port: the
state-file provider and cache lifecycle stay Python-side).

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_aux_managed_local_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
import types
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_managed_local as aml  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_managed_local.json"

# Freshness fact-shape allowlist. Every recorded fact conforms exactly to this
# shape (all scalars); the freshness test keeps these in lockstep.
FACT_SHAPE: dict[str, set[str] | None] = {
    "base_url": None,
    "state_text": None,
    "now": None,
    "cache_ts": None,
    "cache_netloc": None,
}

VERDICT_KEYS = {
    "netloc",
    "is_managed_local",
    "cache_hit",
    "state_netloc",
    "endpoint_netloc",
}

# Python's _managed_local_cache initial value and a deterministic clock sample.
DEFAULT_FACTS: dict = {
    "base_url": None,
    "state_text": '{"base_url": "http://127.0.0.1:8080/v1"}',
    "now": 100.0,
    "cache_ts": 0.0,
    "cache_netloc": "",
}


def _merge(base: dict, override: dict) -> dict:
    out = copy.deepcopy(base)
    out.update(copy.deepcopy(override))
    return out


class _FakeStatePath:
    """Injected stand-in for ``state_path()``: no filesystem, only injected text."""

    def __init__(self, text: str | None) -> None:
        self._text = text

    def read_text(self, encoding: str | None = None) -> str:
        if self._text is None:
            raise OSError("no supervisor state file")
        return self._text


def _fake_modules(state_text: str | None) -> dict[str, types.ModuleType]:
    """Fake the late-imported supervisor module in sys.modules."""
    supervisor = types.ModuleType("hermes_cli.local_runtime.supervisor")
    supervisor.state_path = lambda: _FakeStatePath(state_text)
    runtime = types.ModuleType("hermes_cli.local_runtime")
    runtime.supervisor = supervisor
    return {
        "hermes_cli.local_runtime": runtime,
        "hermes_cli.local_runtime.supervisor": supervisor,
    }


def _state_netloc(state_text: str | None) -> str:
    """The real parse block of ``_managed_local_netloc`` with the read injected."""
    if state_text is None:  # OSError branch
        return ""
    try:
        base = str((json.loads(state_text) or {}).get("base_url", ""))
        from urllib.parse import urlparse

        return urlparse(base).netloc.lower()
    except (ValueError, AttributeError):
        return ""


def _endpoint_netloc(base_url: str | None) -> str:
    """The real netloc comparison operand of ``_is_managed_local_endpoint``."""
    if not base_url:
        return ""
    try:
        from urllib.parse import urlparse

        return urlparse(str(base_url)).netloc.lower()
    except ValueError:
        return ""


def _compute(facts: dict) -> dict:
    """Call the real Python helpers with every impure seam injected."""
    base_url = facts["base_url"]
    state_text = facts["state_text"]
    now = facts["now"]
    cache_ts = facts["cache_ts"]
    cache_netloc = facts["cache_netloc"]

    with patch.dict(sys.modules, _fake_modules(state_text)), patch.object(
        aml, "_managed_local_cache", (cache_ts, cache_netloc)
    ), patch.object(aml.time, "monotonic", return_value=now):
        netloc = aml._managed_local_netloc()
        is_managed = aml._is_managed_local_endpoint(base_url)

    return {
        "netloc": netloc,
        "is_managed_local": is_managed,
        "cache_hit": (now - cache_ts) < aml._MANAGED_LOCAL_STATE_TTL_S,
        "state_netloc": _state_netloc(state_text),
        "endpoint_netloc": _endpoint_netloc(base_url),
    }


CASES: list[tuple[str, dict]] = [
    (
        "cache_hit_uses_cached_netloc",
        {
            "base_url": "http://cached.local:1111/v1",
            "state_text": '{"base_url": "http://state.local:2222/v1"}',
            "now": 100.0,
            "cache_ts": 99.0,
            "cache_netloc": "cached.local:1111",
        },
    ),
    (
        "stale_cache_reads_supervisor_state",
        {
            "base_url": "http://state.local:2222/v1",
            "state_text": '{"base_url": "http://state.local:2222/v1"}',
            "now": 100.0,
            "cache_ts": 50.0,
            "cache_netloc": "stale.local:9",
        },
    ),
    (
        "no_state_file_with_stale_cache",
        {
            "base_url": "http://x.local:1",
            "state_text": None,
            "now": 100.0,
            "cache_ts": 0.0,
            "cache_netloc": "",
        },
    ),
    (
        "no_state_file_but_fresh_cache",
        {
            "base_url": "http://x.local:1",
            "state_text": None,
            "now": 100.0,
            "cache_ts": 100.0,
            "cache_netloc": "x.local:1",
        },
    ),
    ("malformed_state_json", {"base_url": "http://x:1", "state_text": "not json at all"}),
    ("null_state_json", {"base_url": "http://x:1", "state_text": "null"}),
    ("empty_object_state", {"base_url": "http://x:1", "state_text": "{}"}),
    ("state_json_string_not_object", {"state_text": '"just a string"'}),
    ("state_json_array", {"state_text": "[1, 2, 3]"}),
    ("base_url_number_in_state", {"state_text": '{"base_url": 12345}'}),
    ("base_url_null_in_state", {"state_text": '{"base_url": null}'}),
    (
        "state_ipv6_case_insensitive_match",
        {
            "base_url": "HTTP://[FE80::1%25ETH0]:8080/v1",
            "state_text": '{"base_url": "http://[fe80::1%25eth0]:8080/v1"}',
        },
    ),
    (
        "state_base_url_unbalanced_bracket",
        {
            "base_url": "http://[::1]:80",
            "state_text": '{"base_url": "http://[::1"}',
        },
    ),
    (
        "endpoint_port_mismatch",
        {
            "base_url": "http://state.local:2223/v1",
            "state_text": '{"base_url": "http://state.local:2222/v1"}',
        },
    ),
    (
        "endpoint_path_query_fragment_differ",
        {
            "base_url": "http://state.local:2222/other?x=1#f",
            "state_text": '{"base_url": "http://state.local:2222/v1"}',
        },
    ),
    (
        "endpoint_uppercase_host",
        {
            "base_url": "http://STATE.local:2222/v1",
            "state_text": '{"base_url": "http://state.local:2222/v1"}',
        },
    ),
    ("endpoint_empty_string", {"base_url": ""}),
    ("endpoint_none", {"base_url": None}),
    (
        "bare_host_port_state_has_no_netloc",
        {
            "base_url": "localhost:11434",
            "state_text": '{"base_url": "localhost:11434"}',
        },
    ),
    (
        "endpoint_userinfo_and_fragment",
        {
            "base_url": "http://user:pw@HOST:9999/b?x=1#f",
            "state_text": '{"base_url": "http://user:pw@host:9999/a"}',
        },
    ),
    (
        "cache_ttl_boundary_stale",
        {
            "base_url": "http://x:1",
            "state_text": '{"base_url": "http://fresh:7"}',
            "now": 100.0,
            "cache_ts": 85.0,
            "cache_netloc": "old:9",
        },
    ),
    (
        "cache_ttl_boundary_fresh",
        {
            "base_url": "http://fresh:7",
            "state_text": '{"base_url": "http://other:8"}',
            "now": 100.0,
            "cache_ts": 85.5,
            "cache_netloc": "fresh:7",
        },
    ),
    (
        "cache_clock_moved_backwards",
        {
            "base_url": "http://future:1",
            "state_text": None,
            "now": 50.0,
            "cache_ts": 100.0,
            "cache_netloc": "future:1",
        },
    ),
    (
        "endpoint_relative_path",
        {
            "base_url": "/relative/path",
            "state_text": '{"base_url": "http://state.local:2222/v1"}',
        },
    ),
]


def collect() -> list[dict]:
    """Recompute the whole fixture from the pinned Python (deterministically)."""
    cases = []
    for name, override in CASES:
        facts = _merge(DEFAULT_FACTS, override)
        cases.append({"name": name, "facts": facts, "expected": _compute(facts)})
    return cases


def main() -> None:
    cases = collect()
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
