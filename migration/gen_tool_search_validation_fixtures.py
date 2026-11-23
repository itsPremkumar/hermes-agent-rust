"""Record deterministic deferred-tool validation decisions from the pinned Python.

F4 port of the pure validation layer around the ``tool_call`` bridge. The leaf helpers are
imported **directly** from the real module ``tools.tool_search_validation`` (they are genuinely
I/O-free), with source line citations:

* ``_schema_for_local_validation`` (19-41), ``_SCHEMA_LITERAL_KEYS`` (16).
* ``_schema_has_external_ref`` (44-54).
* ``_validation_path`` (57-65), ``_validation_error`` (68-71).
* ``normalize_tool_call_entries`` (141-192), ``BRIDGE_TOOL_NAMES``
  (``tools/tool_search_catalog.py:20-23``).
* ``local_batch_error`` (198-212), ``_ECHO_ARGS_MAX_CHARS`` (195).
* ``unavailable_in_session_reason`` (215-222).

The composed ``deferred`` decision below is an inlined port of the **pure prefix** of
``validate_deferred_call_args`` (85-107): the served schema is injected instead of fetched from
the registry and the decision stops where Python crosses into ``coerce_tool_args`` + ``jsonschema``.
``not_deferrable_error`` / ``session_unavailable_error`` are deliberately not ported — they call
the live registry and are not pure. Every case is a closed injected-fact dict: no real home, config,
network, clock, filesystem, lock or LLM. The Rust replay is
``rust/hermes_core/tests/tool_search_validation_parity.rs``.

All JSON dicts injected into the fixtures are key-sorted recursively, so Python's insertion-order
``json.dumps`` matches the Rust port's sorted ``serde_json::Map`` byte for byte.

Run with the pinned test python:
  <test python> migration/gen_tool_search_validation_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from tools.tool_search_catalog import BRIDGE_TOOL_NAMES  # noqa: E402
from tools.tool_search_validation import (  # noqa: E402
    _ECHO_ARGS_MAX_CHARS,
    _SCHEMA_LITERAL_KEYS,
    _schema_for_local_validation,
    _schema_has_external_ref,
    _validation_error,
    local_batch_error,
    normalize_tool_call_entries,
    unavailable_in_session_reason,
)

OUT = _REPO / "migration" / "fixtures" / "tool_search_validation.json"

FAIL_OPEN = "fail_open"
MISSING_REQUIRED = "missing_required"
VALIDATE = "validate"
VERDICT_VOCABULARY = (FAIL_OPEN, MISSING_REQUIRED, VALIDATE)


def _sorted(value: Any) -> Any:
    """Recursively canonicalize object key order (JSON dumps parity with Rust BTreeMap)."""
    if isinstance(value, dict):
        return {key: _sorted(value[key]) for key in sorted(value)}
    if isinstance(value, list):
        return [_sorted(item) for item in value]
    return value


def _params_of(schema: Any) -> Any:
    """The ``parameters`` dict ``validate_deferred_call_args:92-95`` reads."""
    if not isinstance(schema, dict):
        return None
    function = schema.get("function") if schema.get("type") == "function" else schema
    return function.get("parameters") if isinstance(function, dict) else None


def deferred_verdict(name: str, deferred_args: dict[str, Any], schema: Any) -> dict[str, Any]:
    """Pure prefix of ``validate_deferred_call_args`` (tool_search_validation.py:85-107)."""
    params = _params_of(schema)
    if not isinstance(params, dict):
        return {"verdict": FAIL_OPEN, "error": None}

    required = params.get("required")
    missing = ([r for r in required if isinstance(r, str) and r not in deferred_args]
               if isinstance(required, list) else [])
    if missing:
        message = (f"tool_call to '{name}' is missing required argument(s): "
                   f"{', '.join(missing)}. The tool was NOT invoked.")
        return {
            "verdict": MISSING_REQUIRED,
            "error": _validation_error(
                message, path="arguments", constraint="required", parameters=params),
        }

    validation_schema = _schema_for_local_validation(params)
    if _schema_has_external_ref(validation_schema):
        return {"verdict": FAIL_OPEN, "error": None}
    return {"verdict": VALIDATE, "error": None}


def case(
    name: str,
    *,
    tool_name: str = "read_file",
    args: dict[str, Any] | None = None,
    schema: Any = None,
    schema_node: Any = "__from_schema__",
    deferred_args: dict[str, Any] | None = None,
    batch_entries: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    args = _sorted(args if args is not None else {"calls": [{"name": tool_name, "arguments": {}}]})
    schema = _sorted(schema)
    entries, normalize_error = normalize_tool_call_entries(args)
    if deferred_args is None:
        deferred_args = entries[0]["arguments"] if entries else {}
    deferred_args = _sorted(deferred_args)
    if batch_entries is None:
        batch_entries = entries if entries else [{"name": tool_name, "arguments": {}}]
    batch_entries = _sorted(batch_entries)
    if schema_node == "__from_schema__":
        schema_node = _params_of(schema)
    schema_node = _sorted(schema_node)

    decision = deferred_verdict(tool_name, deferred_args, schema)
    return {
        "name": name,
        "tool_name": tool_name,
        "args": args,
        "deferred_args": deferred_args,
        "schema": schema,
        "schema_node": schema_node,
        "batch_entries": batch_entries,
        "expected": {
            "normalize_entries": entries,
            "normalize_error": normalize_error,
            "schema_for_local_validation": _schema_for_local_validation(schema_node),
            "schema_has_external_ref": _schema_has_external_ref(schema_node),
            "deferred_verdict": decision["verdict"],
            "deferred_error": decision["error"],
            "local_batch_error": local_batch_error(batch_entries),
            "unavailable_reason": unavailable_in_session_reason(tool_name),
        },
    }


def _fn_schema(params: Any) -> dict[str, Any]:
    return {"type": "function", "function": {"name": "x", "parameters": _sorted(params)}}


CASES = [
    case("batch_ok"),
    case("legacy_single", args={"name": "read_file", "arguments": {"path": "x"}}),
    case("legacy_no_name", args={"arguments": {}}),
    case("envelope_json_string",
         args={"calls": '[{"name":"read_file","arguments":{"path":"x"}}]'}),
    case("envelope_bad_json", args={"calls": "{bad"}),
    case("calls_empty_list", args={"calls": []}),
    case("calls_wrong_type", args={"calls": 5}),
    case("entry_not_dict", args={"calls": ["hello"]}),
    case("entry_no_name", args={"calls": [{"arguments": {}}]}),
    case("bridge_name", args={"calls": [{"name": "tool_search", "arguments": {}}]}),
    case("args_none", args={"calls": [{"name": "read_file"}]}),
    case("args_empty_string", args={"calls": [{"name": "read_file", "arguments": "   "}]}),
    case("args_json_string",
         args={"calls": [{"name": "read_file", "arguments": '{"path":"x"}'}]}),
    case("args_bad_json", args={"calls": [{"name": "read_file", "arguments": "not json"}]}),
    case("args_list", args={"calls": [{"name": "read_file", "arguments": [1, 2]}]}),
    case("calls_dict_shape", args={"calls": {"name": "read_file", "arguments": {}}}),
    case("two_entries", args={"calls": [
        {"name": "read_file", "arguments": {}},
        {"name": "write_file", "arguments": {"path": "y"}},
    ]}),
    case("missing_required", tool_name="write_file",
         schema=_fn_schema({"type": "object", "required": ["path", "content"]}),
         deferred_args={"path": "x"}),
    case("external_ref_fail_open",
         schema=_fn_schema({"type": "object", "properties": {"a": {"$ref": "http://x/y"}}}),
         deferred_args={}),
    case("nullable_schema_validate",
         schema=_fn_schema({"type": "object", "properties": {"a": {"type": "string", "nullable": True}}}),
         deferred_args={}),
    case("no_schema_fail_open", schema=None, deferred_args={}),
    case("malformed_schema_fail_open", schema={"type": "object"}, deferred_args={}),
    case("local_batch_long_args", batch_entries=[{
        "name": "read_file",
        "arguments": {"blob": "x" * 1600},
    }]),
    case("unicode_name", tool_name="caf\u00e9_tool",
         schema=_fn_schema({"type": "object"}), deferred_args={}),
]


def main() -> None:
    assert 15 <= len(CASES) <= 25, len(CASES)
    assert len({c["name"] for c in CASES}) == len(CASES)
    assert set(BRIDGE_TOOL_NAMES) == {"tool_search", "tool_describe", "tool_call"}
    assert _ECHO_ARGS_MAX_CHARS == 1500
    assert _SCHEMA_LITERAL_KEYS == frozenset({"const", "default", "enum", "example", "examples"})
    assert {c["expected"]["deferred_verdict"] for c in CASES} <= set(VERDICT_VOCABULARY)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(CASES, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(CASES)} cases)")


if __name__ == "__main__":
    main()
