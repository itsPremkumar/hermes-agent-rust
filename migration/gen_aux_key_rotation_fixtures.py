"""Record deterministic auxiliary main-key-rotation fixtures from pinned Python (F3).

Every case is side-effect free: the published runtime snapshot, the revoked key
(``old``) and the replacement (``new``) are plain JSON values. The Rust port in
``rust/hermes_providers/src/aux_key_rotation.rs`` replays them byte-equal. No
ContextVar, env/fs reads, clock, HTTP or real credentials are involved: the one
real ContextVar lookup is replaced with an injected fake, and all fixture keys
are obviously fake ``sk-`` placeholders.

Sources (real helpers, not invented):
  * ``agent/auxiliary_key_rotation.py::rotate_runtime_main_api_key`` — the
    swap decision (is the runtime a dict still carrying ``old``?).
  * ``agent/auxiliary_custom_credentials.py::_normalize_api_key`` — the
    dependency the function calls to normalize ``new``.

The named Python source has no separate "schedule" helper; none is recorded.
"""

from __future__ import annotations

import copy
import json
from pathlib import Path
from typing import Any
from unittest.mock import patch

import agent.auxiliary_client as aux_client
from agent.auxiliary_custom_credentials import _normalize_api_key
from agent.auxiliary_key_rotation import rotate_runtime_main_api_key

OUT = Path(__file__).resolve().parent / "fixtures" / "aux_key_rotation.json"


class _InjectedRuntimeContext:
    """Stand-in for ``_RUNTIME_MAIN_CONTEXT`` returning an injected snapshot."""

    def __init__(self, runtime: Any) -> None:
        self._runtime = runtime

    def get(self) -> Any:
        return self._runtime


def _normalize_case(raw: Any) -> dict:
    return {"raw": raw, "expected": _normalize_api_key(raw)}


def _rotate_case(runtime: Any, old: Any, new: Any) -> dict:
    injected = copy.deepcopy(runtime)
    eligible = isinstance(runtime, dict) and runtime.get("api_key") == old
    with patch.object(aux_client, "_RUNTIME_MAIN_CONTEXT", _InjectedRuntimeContext(injected)):
        rotate_runtime_main_api_key(old, new)
    return {
        "runtime": runtime,
        "old": old,
        "new": new,
        "expected_eligible": eligible,
        "expected_changed": eligible,
        "expected_normalized_new": _normalize_api_key(new),
        "expected_runtime": injected,
    }


def main() -> None:
    f: dict = {
        "normalize": [
            _normalize_case("  sk-new-1  "),
            _normalize_case("sk-new-2"),
            _normalize_case(""),
            _normalize_case("   "),
            _normalize_case(None),
            _normalize_case(12345),
            _normalize_case(True),
            _normalize_case("\t sk-new-8 \n"),
        ],
        "rotate": [
            _rotate_case({"api_key": "sk-old-1"}, "sk-old-1", "  sk-new-1  "),
            _rotate_case({"api_key": "sk-old-2", "model": "m"}, "sk-old-2", "sk-new-2"),
            _rotate_case({"api_key": "different"}, "sk-old-3", "sk-new-3"),
            _rotate_case({"model": "m"}, None, "sk-new-4"),
            _rotate_case({"api_key": None}, None, "sk-new-5"),
            _rotate_case("not-a-dict", "x", "y"),
            _rotate_case(None, None, "z"),
            _rotate_case({"api_key": "sk-old"}, "sk-old", None),
            _rotate_case({"api_key": "sk-old"}, "sk-old", 123),
            _rotate_case({"api_key": "sk-old"}, "sk-old", "   "),
            _rotate_case({"api_key": "sk-old"}, "sk-OLD", "x"),
            _rotate_case(
                {"api_key": "sk-old", "base_url": "http://localhost:11434"},
                "sk-old",
                "sk-new-12",
            ),
            _rotate_case({}, "anything", "y"),
            _rotate_case({"other": "v"}, None, "sk-new-14"),
        ],
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    total = sum(len(cases) for cases in f.values())
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
