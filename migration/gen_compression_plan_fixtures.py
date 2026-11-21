"""Record deterministic context-compression *planning* results from the pinned
Python helpers.

F4-Context ports only the CPU-bound, no-LLM *planning* logic out of
``agent/context_compressor.py``:

* ``tail_protection_span``       -> ``_prune_boundary`` (lines 3034-3044) with a
                                    token-budget walk over injected prices.
* ``select_compression_boundary`` -> ``_walk_tail_budget`` (3004-3022) +
                                    ``_align_boundary_backward`` / ``_align_boundary_forward``
                                    (4224-4232 / 4218-4222): the earliest whole-row cut that
                                    never lands inside a tool loop.
* ``prune_old_tool_results``      -> the deterministic passes of ``_prune_old_tool_results``
                                    (3166-3204): dedup identical tool outputs, then demote old
                                    tool-result bodies before the prune boundary. Returns keep
                                    flags, not rewritten messages.

Every helper here is inlined (with source line citations) rather than imported:
the real methods are instance methods that depend on model configuration, a
token pricer, a redaction service and the live loop. Instead, each fact the
helpers need (role, token estimate, tool-result/tool-call flags, content length,
dedup key) is injected per message. All inputs are literal message lists — no
real user home, config, network, clock or LLM call.

PARTIAL by design: no summary generation, no prompt-cache break, no live-loop
integration, and no image-retirement / pressure-demotion passes (those need
wire content and model config). Token prices are injected, not computed. The
recorded outputs are the *plan* only. The injected ``is_tool_result`` flag stands
in for the source's ``role == "tool"`` checks (identical in normal transcripts;
one case exercises the override for an envelope row), so this is a faithful
subset rather than a literal import of the bound methods.

Run with the pinned test python:
  <test python> migration/gen_compression_plan_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "compression_plan.json"

# agent/context_compressor.py constants (verbatim values).
MAX_TAIL_MESSAGE_FLOOR = 8  # line 1068
PRUNE_MIN_CHARS = 200  # line 779

# Default policy mirrors protect_last_n=20 (run_agent default) capped by
# _MAX_TAIL_MESSAGE_FLOOR, and _PRUNE_MIN_CHARS.
DEFAULT_POLICY = {
    "protect_tail_count": 20,
    "max_tail_message_floor": MAX_TAIL_MESSAGE_FLOOR,
    "min_prune_chars": PRUNE_MIN_CHARS,
}


def m(msg_id, role, tokens, *, tool_result=None, tool_call=False, chars=0, dedup=None):
    """Build one injected-fact row. ``is_tool_result`` defaults to ``role == 'tool'``."""
    return {
        "id": msg_id,
        "role": role,
        "token_estimate": tokens,
        "is_tool_result": (role == "tool") if tool_result is None else tool_result,
        "is_tool_call": tool_call,
        "content_chars": chars,
        "dedup_key": dedup,
    }


# ---- verbatim pure helpers (ported from agent/context_compressor.py) --------


def _walk_tail_budget(messages, head_end, ceiling, min_tail, cut_at_break):
    """context_compressor.py:3004-3022 with the price injected per row.

    Accumulate message tokens newest-first until ``ceiling`` once ``min_tail``
    rows are kept. Returns ``(cut_idx, accumulated)``; ``cut_idx`` is the first
    protected index. On the budget break the cut stays at the last accepted row,
    or moves onto the breaking row when ``cut_at_break``.
    """
    n = len(messages)
    accumulated = 0
    cut = n
    for i in range(n - 1, head_end - 1, -1):
        msg_tokens = messages[i]["token_estimate"]
        if accumulated + msg_tokens > ceiling and (n - i) >= min_tail:
            return (i if cut_at_break else cut), accumulated
        accumulated += msg_tokens
        cut = i
    return cut, accumulated


def _prune_boundary(messages, protect_tail_count, protect_tail_tokens, max_floor):
    """context_compressor.py:3034-3044. First index of the protected tail; a
    positive token budget beats the (floored) message-count floor."""
    if protect_tail_tokens is None or protect_tail_tokens <= 0:
        return len(messages) - protect_tail_count
    min_protect = min(protect_tail_count, len(messages), max_floor)
    boundary, _ = _walk_tail_budget(
        messages, 0, protect_tail_tokens, min_protect, True
    )
    return min(boundary, len(messages) - min_protect)


def _align_boundary_forward(messages, idx):
    """context_compressor.py:4218-4222. Push a cut forward past orphan tool
    results so a summary never starts on a result whose parent is not included."""
    while idx < len(messages) and messages[idx]["role"] == "tool":
        idx += 1
    return idx


def _align_boundary_backward(messages, idx):
    """context_compressor.py:4224-4232. Pull a cut back so a tool group is not
    split: if the preceding non-tool row is an assistant with tool_calls, land
    before that whole group."""
    if idx <= 0 or idx >= len(messages):
        return idx
    check = next(
        (i for i in range(idx - 1, -1, -1) if messages[i]["role"] != "tool"), -1
    )
    if (
        check >= 0
        and messages[check]["role"] == "assistant"
        and messages[check].get("is_tool_call", False)
    ):
        return check
    return idx


# ---- public pure API (mirrors the Rust surface) ----------------------------


def tail_protection_span(messages, protect_tokens):
    """Which trailing rows must be kept verbatim.

    ``_prune_boundary`` pinned to the capped count floor (protect_tail_count >=
    floor, so ``min_protect = min(len, floor)``). Clamped into ``[0, n]`` so the
    result is a valid ``Range<usize>`` in Rust.
    """
    n = len(messages)
    start = _prune_boundary(
        messages, MAX_TAIL_MESSAGE_FLOOR, protect_tokens, MAX_TAIL_MESSAGE_FLOOR
    )
    return (max(0, min(start, n)), n)


def select_compression_boundary(messages, target_tokens, protect_tokens):
    """Earliest safe compress-start boundary, or ``None``.

    The protected tail (from ``tail_protection_span``) is immutable. Within the
    prefix before it, ``_walk_tail_budget`` with ``cut_at_break=False`` and a
    zero count floor picks the smallest whole-row cut whose newest slice fits
    ``target_tokens``. Tool-loop alignment then guarantees the cut never splits
    a tool group or starts on an orphan tool result. ``None`` when there is no
    non-empty compressible middle.

    The live agent prunes old tool results before picking boundaries; this pure
    layer holds prices fixed, so callers wanting pruned prices inject the reduced
    ``token_estimate`` values after running ``prune_old_tool_results``.
    """
    n = len(messages)
    tail_start, _ = tail_protection_span(messages, protect_tokens)
    if tail_start <= 0:
        return None
    cut, _ = _walk_tail_budget(
        messages[:tail_start], 0, target_tokens, 0, False
    )
    boundary = _align_boundary_backward(messages, cut)
    boundary = _align_boundary_forward(messages, boundary)
    if boundary <= 0 or boundary >= tail_start:
        return None
    return min(boundary, tail_start)


def prune_old_tool_results(messages, budget, policy):
    """Keep flags (in message order) for the deterministic prune passes.

    ``budget`` is ``protect_tail_tokens`` (``None`` / ``0`` -> count-only floor).
    ``policy`` injects ``protect_tail_count``, ``max_tail_message_floor`` and
    ``min_prune_chars``. Pass 1 keeps the newest copy of identical tool outputs;
    pass 2 demotes old tool-result bodies strictly before the prune boundary.
    """
    n = len(messages)
    keep = [True] * n
    if n == 0:
        return keep
    boundary = max(
        0,
        _prune_boundary(
            messages,
            policy["protect_tail_count"],
            budget,
            policy["max_tail_message_floor"],
        ),
    )

    # Pass 1 — _dedupe_tool_results (3046-3062): newest copy wins.
    seen = set()
    for i in range(n - 1, -1, -1):
        msg = messages[i]
        key = msg.get("dedup_key")
        if (
            msg["is_tool_result"]
            and key is not None
            and msg["content_chars"] >= policy["min_prune_chars"]
        ):
            if key in seen:
                keep[i] = False
            seen.add(key)

    # Pass 2 — _demote_tool_result_at (3064-3093): old, long tool bodies only.
    for i in range(0, boundary):
        msg = messages[i]
        if (
            msg["is_tool_result"]
            and msg["content_chars"] > policy["min_prune_chars"]
            and keep[i]
        ):
            keep[i] = False
    return keep


# ---- deterministic cases ---------------------------------------------------

# A 200-char body is the dedup threshold (>=), a 201-char body is demotable (>).
BODY = 500
EDGE_BODY = PRUNE_MIN_CHARS

CASES = [
    {
        "name": "empty",
        "messages": [],
        "protect_tokens": 40,
        "target_tokens": 20,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "single_user",
        "messages": [m("m0", "user", 5, chars=12)],
        "protect_tokens": 40,
        "target_tokens": 20,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "ten_users_huge_budget_no_compressible_middle",
        "messages": [m(f"m{i}", "user", 5, chars=20) for i in range(10)],
        "protect_tokens": 1000,
        "target_tokens": 1000,
        "prune_budget": 1000,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "tail_floor_capped_at_eight",
        "messages": [m(f"m{i}", "user", 5, chars=20) for i in range(12)],
        "protect_tokens": 40,
        "target_tokens": 7,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "tool_loop_backward_alignment",
        "messages": [
            m("m0", "user", 5, chars=30),
            m("m1", "assistant", 5, tool_call=True),
            m("m2", "tool", 200, chars=BODY, dedup="A"),
            m("m3", "tool", 200, chars=BODY, dedup="B"),
            m("m4", "assistant", 5, chars=40),
            m("m5", "user", 5, chars=30),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(6, 14)],
        "protect_tokens": 40,
        "target_tokens": 12,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "orphan_tool_result_forward_alignment",
        "messages": [
            m("m0", "user", 5, chars=30),
            m("m1", "tool", 5, chars=20),
            m("m2", "assistant", 5, chars=40),
            m("m3", "user", 5, chars=30),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(4, 12)],
        "protect_tokens": 40,
        "target_tokens": 12,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "dedupe_newest_copy_wins",
        "messages": [
            m("m0", "user", 5, chars=30),
            m("m1", "assistant", 5, tool_call=True),
            m("m2", "tool", 200, chars=BODY, dedup="SAME"),
            m("m3", "tool", 200, chars=BODY, dedup="SAME"),
            m("m4", "tool", 200, chars=BODY, dedup="OTHER"),
            m("m5", "assistant", 5, chars=40),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(6, 15)],
        "protect_tokens": 40,
        "target_tokens": 20,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "min_prune_chars_exact_boundaries",
        "messages": [
            m("m0", "tool", 10, chars=EDGE_BODY - 1),
            m("m1", "tool", 10, chars=EDGE_BODY),
            m("m2", "tool", 10, chars=EDGE_BODY + 1),
            m("m3", "tool", 10, chars=0),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(4, 14)],
        "protect_tokens": 40,
        "target_tokens": 20,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "dedup_applies_inside_protected_tail",
        "messages": [m(f"m{i}", "user", 5, chars=20) for i in range(6)]
        + [
            m("m6", "tool", 100, chars=BODY, dedup="LIVE"),
            m("m7", "assistant", 5, chars=40),
            m("m8", "tool", 100, chars=BODY, dedup="LIVE"),
        ],
        "protect_tokens": 8,
        "target_tokens": 20,
        "prune_budget": 8,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "zero_budget_count_only_floor",
        "messages": [m(f"m{i}", "tool", 5, chars=BODY) for i in range(12)],
        "protect_tokens": 0,
        "target_tokens": 20,
        "prune_budget": 0,
        "policy": {"protect_tail_count": 4, "max_tail_message_floor": 8, "min_prune_chars": PRUNE_MIN_CHARS},
    },
    {
        "name": "zero_token_estimates",
        "messages": [m(f"m{i}", "user", 0, chars=20) for i in range(11)],
        "protect_tokens": 10,
        "target_tokens": 1,
        "prune_budget": 10,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "huge_tokens_force_early_break",
        "messages": [
            m("m0", "user", 5, chars=20),
            m("m1", "assistant", 5, tool_call=True),
            m("m2", "tool", 900, chars=BODY),
            m("m3", "assistant", 5, chars=40),
        ] + [m(f"m{i}", "user", 500, chars=20) for i in range(4, 13)],
        "protect_tokens": 40,
        "target_tokens": 30,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "system_head_and_mixed_roles",
        "messages": [
            m("sys", "system", 30, chars=100),
            m("m1", "user", 5, chars=30),
            m("m2", "assistant", 5, tool_call=True),
            m("m3", "tool", 60, chars=BODY),
            m("m4", "assistant", 5, chars=40),
            m("m5", "user", 5, chars=30),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(6, 14)],
        "protect_tokens": 40,
        "target_tokens": 12,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "dedup_and_old_prune_combined",
        "messages": [
            m("m0", "assistant", 5, tool_call=True),
            m("m1", "tool", 100, chars=BODY, dedup="X"),
            m("m2", "tool", 100, chars=BODY, dedup="X"),
            m("m3", "assistant", 5, chars=40),
            m("m4", "tool", 100, chars=BODY, dedup="Y"),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(5, 16)],
        "protect_tokens": 30,
        "target_tokens": 20,
        "prune_budget": 30,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "is_tool_result_override_on_assistant",
        "messages": [
            m("m0", "assistant", 10, tool_result=True, chars=BODY, dedup="ENV"),
            m("m1", "user", 5, chars=30),
            m("m2", "tool", 10, chars=BODY, dedup="ENV"),
        ] + [m(f"m{i}", "user", 5, chars=20) for i in range(3, 13)],
        "protect_tokens": 40,
        "target_tokens": 20,
        "prune_budget": 40,
        "policy": DEFAULT_POLICY,
    },
    {
        "name": "floor_larger_than_message_count",
        "messages": [
            m("m0", "tool", 5, chars=BODY),
            m("m1", "user", 5, chars=20),
            m("m2", "assistant", 5, chars=40),
        ],
        "protect_tokens": 40,
        "target_tokens": 20,
        "prune_budget": 40,
        "policy": {"protect_tail_count": 20, "max_tail_message_floor": 8, "min_prune_chars": PRUNE_MIN_CHARS},
    },
]


def _expected(case):
    messages = case["messages"]
    policy = case["policy"]
    return {
        "tail_protection_span": list(
            tail_protection_span(messages, case["protect_tokens"])
        ),
        "select_compression_boundary": select_compression_boundary(
            messages, case["target_tokens"], case["protect_tokens"]
        ),
        "prune_old_tool_results": prune_old_tool_results(
            messages, case["prune_budget"], policy
        ),
    }


def main():
    cases = []
    for case in CASES:
        cases.append(
            {
                "name": case["name"],
                "messages": case["messages"],
                "protect_tokens": case["protect_tokens"],
                "target_tokens": case["target_tokens"],
                "prune_budget": case["prune_budget"],
                "policy": case["policy"],
                "expected": _expected(case),
            }
        )

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
