"""Record deterministic tool-dispatch contract data from pinned Python.

Legacy aliases (model_tools._LEGACY_TOOL_ALIASES) and schema-guided argument
coercion (tools.arg_coercion.coerce_tool_args). No side effects or user state.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from model_tools import _LEGACY_TOOL_ALIASES
from tools.arg_coercion import coerce_tool_args
from tools.registry import tool_error

OUT = _REPO / "migration" / "fixtures" / "dispatch.json"

CASES = [
    ("read_file", {"path": "a.txt", "offset": "2", "limit": "3"}),
    ("read_file", {"path": "a.txt", "offset": 2, "limit": 3}),
    ("read_file", {"path": "a.txt", "offset": "bad"}),
    ("echo", {"message": "hi"}),
    ("echo", {"message": "hi", "extra": "x"}),
    ("search_files", {"query": "foo", "paths": "[\"a\",\"b\"]"}),
]


def main() -> None:
    coercions = []
    for name, args in CASES:
        try:
            result = coerce_tool_args(name, dict(args))
        except Exception as e:  # record the failure contract, not the trace
            result = {"__error__": type(e).__name__}
        coercions.append({"name": name, "args": args, "expected": result})
    payload = {
        "aliases": dict(sorted(_LEGACY_TOOL_ALIASES.items())),
        "coercions": coercions,
        "tool_error": tool_error("boom", code="E"),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT}: {len(payload['aliases'])} aliases, {len(coercions)} coercion cases")


if __name__ == "__main__":
    main()
