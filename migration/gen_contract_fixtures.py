"""Generate golden wire fixtures for `hermes_contracts` from the Python source of truth.

Run with the pinned test python:

    <test-venv python> migration/gen_contract_fixtures.py

Writes `migration/fixtures/contracts/*.json` (compact, byte-exact). The Rust
tests in `rust/hermes_contracts/tests/golden_fixtures.rs` re-serialize the
same payloads through serde and assert byte identity — the F1.5 golden-wire
gate. Method names come from the live `tui_gateway.contracts.registry`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"


def dump(name: str, payload) -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    text = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
    (OUT / name).write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {name} ({len(text)} bytes)")


def main() -> None:
    from tui_gateway.contracts.common import Usage
    from tui_gateway.contracts.registry import METHODS
    import model_tools

    # 1. Usage result: the Pydantic wire model, field order = declaration order.
    usage = Usage(
        model="zai/glm-5.3", input=10, output=5, reasoning=2, prompt=12,
        completion=5, total=17, calls=1, context_used=800, context_max=128000,
        context_percent=1, avg_latency_s=1.5, avg_tps=88.5, cost_usd=0.0001,
        plan_gauge={"id": "pro", "label": "Pro", "used_bp": 1234,
                    "resets_at_ms": 1732185600000},
    )
    usage_obj = json.loads(usage.model_dump_json())
    dump("usage_result.json", usage_obj)

    # 2. JSON-RPC 2.0 frames using real registry method names.
    request = {"jsonrpc": "2.0", "id": 7, "method": "session.status",
               "params": {"session_id": "20261118_101530_ab12cd"}}
    assert request["method"] in METHODS, "method must exist in the registry"
    dump("rpc_request.json", request)

    response = {"jsonrpc": "2.0", "id": 7,
                "result": {"session_id": "20261118_101530_ab12cd", "title": "demo",
                           "usage": usage_obj}}
    dump("rpc_response.json", response)

    error = {"jsonrpc": "2.0", "id": None,
             "error": {"code": -32601, "message": "Method not found",
                       "data": {"requested": "no.such.method"}}}
    dump("rpc_error.json", error)

    # 3. An OpenAI tool spec from the live registry.
    defs = model_tools.get_tool_definitions()
    spec = next(d for d in defs if d["function"]["name"] == "read_file")
    dump("tool_spec_read_file.json", spec)

    # 4. The method-name sample for the cross-check (frozen catalog tie).
    dump("method_names.json", sorted(METHODS))
    print(f"{len(METHODS)} methods in registry")


if __name__ == "__main__":
    main()
