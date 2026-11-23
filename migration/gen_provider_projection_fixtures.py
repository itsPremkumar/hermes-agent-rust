"""Record provider-projection fixtures from the pinned Python source.

Regenerate with:
  <test python> migration/gen_provider_projection_fixtures.py

Writes migration/fixtures/provider_projection.json. Rust replays these in
`rust/hermes_providers/tests/provider_projection_parity.rs`.

Source of truth: `agent/provider_projection.py::splice_provider_projection` — the
module's only public helper. It is *not* pure: it appends rows via
`agent.message_metadata.append_message` (which stamps a timestamp), logs, and
mutates `agent._iters_since_skill`. This generator drives the REAL function with
a pure `append_message` sink and a fake response/agent, so the recorded rows,
return value and post-counter come from the real implementation without clock or
filesystem I/O. The one pure intermediate the function does not expose — the
normalized `int(...)` value — is transcribed verbatim from source lines 40–43 in
`_normalized_iterations` below (negative values are swallowed by `if iterations >
0`, so they are otherwise unobservable).

Injected facts only: no config, env, network, SDK client or credential is read.
A JSON `null` for either attribute means absent-or-None: Python's `getattr`
default and an explicit None collapse to the same outcome.

PARTIAL (not replayed in Rust): the `append_message` stamp/append itself, the
debug log, and the agent attribute assignment are side effects that stay
Python-owned; the Rust port stops at the verdict (rows + normalized delta) that
drives them. Non-ASCII decimal digits in iteration strings are outside the wire
slice, as are Python integers beyond i64.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import agent.provider_projection as pp

OUT = Path(__file__).resolve().parent / "fixtures" / "provider_projection.json"


class _Response:
    pass


class _Agent:
    def __init__(self, provider: str, counter: int, has_counter: bool) -> None:
        self.provider = provider
        if has_counter:
            self._iters_since_skill = counter


def _normalized_iterations(response: _Response) -> int:
    """Verbatim transcription of provider_projection.py lines 40–43."""
    try:
        return int(getattr(response, "hermes_provider_tool_iterations", 0) or 0)
    except (TypeError, ValueError):
        return 0


def _run_case(
    name: str,
    projected: Any,
    iterations: Any,
    *,
    initial_counter: int = 0,
    has_counter: bool = True,
    absent_projected: bool = False,
    absent_iterations: bool = False,
) -> dict:
    response = _Response()
    if not absent_projected:
        response.hermes_projected_messages = projected
    if not absent_iterations:
        response.hermes_provider_tool_iterations = iterations
    agent = _Agent("acp-cli", initial_counter, has_counter)
    messages: list[dict] = []
    appended: list[dict] = []

    original = pp.append_message

    def _recorder(msgs: list, row: dict, **_kwargs: Any) -> dict:
        # Mirror append_message's append, minus its timestamp/fs side effects.
        appended.append(row)
        msgs.append(row)
        return row

    pp.append_message = _recorder
    try:
        returned = pp.splice_provider_projection(agent, response, messages)
    finally:
        pp.append_message = original

    normalized = _normalized_iterations(response)
    delta = normalized if normalized > 0 else 0
    if not appended and delta == 0:
        kind = "noop"
    elif appended and delta == 0:
        kind = "rows"
    elif not appended and delta:
        kind = "tick"
    else:
        kind = "rows_and_tick"

    return {
        "name": name,
        "projected_messages": projected,
        "provider_tool_iterations": iterations,
        "initial_counter": initial_counter,
        "has_initial_counter": has_counter,
        "absent_projected": absent_projected,
        "absent_iterations": absent_iterations,
        "expected": {
            "rows": appended,
            "normalized": normalized,
            "delta": delta,
            "verdict": kind,
            "returned": returned,
            "after_counter": getattr(agent, "_iters_since_skill", 0),
        },
    }


def _row(role: str, text: str) -> dict:
    return {"role": role, "content": text}


def collect() -> dict:
    cases = [
        # --- no projection at all ------------------------------------------------
        _run_case(
            "absent_attributes", None, None,
            absent_projected=True, absent_iterations=True,
        ),
        _run_case("none_attributes", None, None, initial_counter=5),
        _run_case("empty_projected_list", [], None),
        _run_case("non_list_projected_dict", _row("user", "hi"), None),
        _run_case("non_list_projected_string", "not a list", None),
        # --- projected rows only --------------------------------------------------
        _run_case("one_row", [_row("user", "hi")], None),
        _run_case("two_rows", [_row("user", "hi"), _row("assistant", "ok")], None),
        _run_case(
            "mixed_rows_dicts_only",
            [_row("user", "hi"), "junk", 7, None, [], _row("tool", "done")],
            None,
        ),
        _run_case("non_dict_rows_only", ["junk", 7, None, []], None),
        _run_case("zero_iterations_with_row", [_row("tool", "done")], 0),
        _run_case("negative_iterations_with_row", [_row("tool", "done")], -3, initial_counter=10),
        # --- tick only ------------------------------------------------------------
        _run_case("tick_integer", [], 4),
        _run_case("tick_numeric_string", [], "5"),
        _run_case("tick_whitespace_string", [], " 7 "),
        _run_case("tick_underscore_string", [], "5_0"),
        _run_case("tick_float_truncates", [], 2.7),
        _run_case("tick_bool_true", [], True),
        _run_case("tick_missing_initial_counter", [], 3, has_counter=False),
        # --- no tick (normalized to zero or rejected) -----------------------------
        _run_case("garbage_string", [], "abc", initial_counter=6),
        _run_case("float_string", [], "5.0", initial_counter=6),
        _run_case("negative_float", [], -2.7, initial_counter=6),
        _run_case("bool_false", [], False, initial_counter=6),
        _run_case("nonempty_list_iterations", [], [1], initial_counter=6),
        _run_case("nonempty_dict_iterations", [], {"n": 1}, initial_counter=6),
        # --- both -----------------------------------------------------------------
        _run_case(
            "rows_and_tick",
            [_row("assistant", "ran tools")],
            3,
            initial_counter=2,
        ),
    ]
    return {
        "scope_notes": (
            "pure projection decisions of agent.provider_projection.py::"
            "splice_provider_projection; append_message/log/agent mutation stay "
            "Python-owned; JSON null = absent-or-None"
        ),
        "cases": cases,
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes, {len(data['cases'])} cases)")


if __name__ == "__main__":
    main()
