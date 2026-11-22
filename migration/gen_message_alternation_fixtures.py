"""Record deterministic strict-role-alternation / tool-round / metadata results.

F4 port of the CPU-bound, no-I/O subset of the message-flow invariants documented in
``agent/AGENTS.md`` § Message-flow invariants. The REAL Python helpers whose rules are
inlined here (with source line citations):

* ``session_rules/turns.py`` — ``_merge_consecutive_assistants`` (1193-1216),
  ``_merge_consecutive_users`` (1304-1352), ``_drop_stray_tool_results`` (1219-1261),
  ``_prune_unanswered_tool_calls`` (1264-1301), ``repair_message_sequence`` (1403),
  ``coalesce_tool_call_id`` (895-903).
* ``agent/moa_alternation.py`` — ``merge_same_role_messages`` (32-50).
* ``agent/agent_runtime_helpers.py`` — ``_classify_tool_call_orphans`` (2331-2354),
  ``_pair_tool_calls_positionally`` (2463-2534).
* ``agent/message_sanitization.py`` — ``_orphaned_tool_calls`` (809-822),
  ``_anthropic_thinking_fate`` (825-846), ``coerce_tool_name`` (49-59),
  ``normalize_finish_reason`` (338-348), ``_sanitize_surrogates`` (34-40).
* ``agent/turn_iteration_prep.py`` — ``_inject_steer_after_newest_tool_result`` (284-295);
  ``agent/prompt_builder.py`` — ``format_steer_marker`` / ``steer_user_row`` / ``STEER_DISPLAY_KIND``
  (578-592).
* ``agent/message_metadata.py`` — ``without_persistence_fields`` (183-187),
  ``data_use_requirement`` (69-71), ``stamped_reasoning_tokens`` (150-158), ``typed_ask_text``
  (103-105), ``WITHHELD_PROMPT`` / ``TYPED_ASK`` (87-95); ``session_rules/turns.py:233-237``
  (``_display_metadata_str``).

There is no Python helper literally named ``validate_alternation``, ``pair_tool_results``,
``is_legal_steer_injection`` or ``sanitize_metadata``: each is a pure composition of the above,
inlined with the same rules. Every input is a literal injected fact — no real user home, config,
network, clock, filesystem, lock or LLM call. The Rust replay is
``rust/hermes_core/tests/message_alternation_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_message_alternation_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "message_alternation.json"

# ---- constants (verbatim values from the cited Python) ----------------------

# message_metadata.py:48-56 + session_rules/turns.py:908-915 — sorted for determinism.
PERSISTENCE_ONLY_FIELDS = sorted({
    "timestamp", "display_kind", "display_metadata", "_row_id", "_submit_row_session_id",
    "_merged_turn_prefix", "message_uid", "_absorbed_message_uids", "_tool_call_uids",
    "_tool_call_uid", "_merged_durable_rows", "_unnamed_durable_rows", "_retired_durable_rows",
    "_db_row_snapshot", "_canonical_row", "_restored_from_store",
})

# session_rules/turns.py:94 / prompt_builder.py:583
STEER_DISPLAY_KIND = "steer"
# message_metadata.py:87,95 / session_rules/turns.py:225,230
WITHHELD_PROMPT = "withheld_prompt"
TYPED_ASK = "typed_ask"
# message_metadata.py:132,136
REPLAYED_REASONING_TOKENS = "reasoning_tokens"
REQUEST_REASONING_TOKENS = "_replayed_reasoning_tokens"

_VALID_TOOL_NAME_RE = re.compile(r"[A-Za-z0-9_-]{1,64}")  # message_sanitization.py:46


# ---- verbatim pure ports ---------------------------------------------------


def pairing_key(raw):
    """session_rules/turns.py:895-903 (coalesce_tool_call_id) — pairing half of an id.

    Composite Responses ids (``call_x|fc_y``) collide on the part before ``|``.
    """
    trimmed = (raw or "").strip()
    if not trimmed:
        return None
    primary = trimmed.split("|", 1)[0].strip()
    return primary or trimmed


def _declared_ids(message):
    """The effective ids of an assistant's tool_calls, as MessageFact::from_value builds them."""
    return [key for key in (pairing_key(call) for call in message.get("tool_calls", [])) if key]


def _result_id(message):
    """The effective pairing id of a tool result, as MessageFact::from_value builds it."""
    return pairing_key(message.get("call_id"))


def is_legal_steer_injection(prev_roles):
    """Strict-alternation invariant (agent/AGENTS.md:64-68) + turn_iteration_prep.py:284-295.

    A standalone user (/steer) row is legal only after an assistant(tool_calls) -> tool run:
    the trailing contiguous tool run must be preceded by an assistant. With no tool row the
    real helper re-queues the steer for later delivery, so it is rejected here.
    """
    trailing = 0
    for role in reversed(prev_roles):
        if role != "tool":
            break
        trailing += 1
    if trailing == 0:
        return False
    before = prev_roles[:len(prev_roles) - trailing]
    return bool(before) and before[-1] == "assistant"


_VIOLATION_ORDER = {
    "consecutive_assistant": 0,
    "consecutive_user": 1,
    "orphan_tool_result": 2,
    "synthetic_user_mid_loop": 3,
    "unanswered_tool_call": 4,
}


def validate_alternation(messages):
    """Ordered violation codes from the real alternation-repair passes.

    system/unknown rows are skipped (message_sanitization.py:834-846); consecutive
    assistant/user rows are violations (turns.py:1193-1216, 1304-1352); a tool row with no
    open call run is a stray (1219-1261); a declared call unanswered in its run is pruned
    (1264-1301); a synthetic user row outside assistant -> tool -> user is rejected.
    """
    out = []
    roles_before = []
    prev = None
    prev_was_steer = False
    declared = []
    answered = set()
    declared_at = 0

    def flush(at):
        for _call in [call for call in declared if call not in answered]:
            out.append({"code": "unanswered_tool_call", "index": at})

    for i, message in enumerate(messages):
        role = message["role"]
        if role in ("system", "unknown"):
            continue
        if role == "assistant":
            flush(declared_at)
            declared = []
            answered = set()
            if prev == "assistant":
                out.append({"code": "consecutive_assistant", "index": i})
            for call in _declared_ids(message):
                if call not in declared:
                    declared.append(call)
            declared_at = i
            prev = "assistant"
            prev_was_steer = False
            roles_before.append("assistant")
        elif role == "tool":
            key = _result_id(message)
            if key is not None and key in declared:
                answered.add(key)
            else:
                out.append({"code": "orphan_tool_result", "index": i})
            prev = "tool"
            prev_was_steer = False
            roles_before.append("tool")
        elif role == "user":
            flush(declared_at)
            declared = []
            answered = set()
            if message.get("is_steer", False):
                if not is_legal_steer_injection(roles_before):
                    out.append({"code": "synthetic_user_mid_loop", "index": i})
            elif prev == "user" and not prev_was_steer:
                out.append({"code": "consecutive_user", "index": i})
            prev = "user"
            prev_was_steer = bool(message.get("is_steer", False))
            roles_before.append("user")
    flush(declared_at)
    out.sort(key=lambda violation: (violation["index"], _VIOLATION_ORDER[violation["code"]]))
    return out


def pair_tool_results(messages):
    """agent_runtime_helpers.py:2463-2534 (_pair_tool_calls_positionally) + 2331-2354.

    Results must immediately follow the assistant declaring them. Orphans (indices), paired
    ``(call id, result index)`` and missing declarations are reported; alias reduction uses
    pairing_key (PARTIAL: full variant expansion not ported).
    """
    paired = []
    orphan_results = []
    missing_calls = []
    declared = []
    consumed = set()

    def record_missing():
        missing_calls.extend(call for call in declared if call not in consumed)

    for i, message in enumerate(messages):
        role = message["role"]
        if role in ("system", "unknown"):
            continue
        if role == "assistant":
            record_missing()
            declared = []
            consumed = set()
            for call in _declared_ids(message):
                if call not in declared:
                    declared.append(call)
        elif role == "tool":
            key = _result_id(message)
            if key is not None and key in declared and key not in consumed:
                consumed.add(key)
                paired.append([key, i])
            else:
                orphan_results.append(i)
        elif role == "user":
            record_missing()
            declared = []
            consumed = set()
    record_missing()
    return {
        "paired": paired,
        "orphan_results": orphan_results,
        "missing_calls": missing_calls,
    }


def coerce_tool_name(name, fallback="invalid_tool_call"):
    """message_sanitization.py:49-59 — replayed names must match ^[A-Za-z0-9_-]{1,64}$."""
    if not isinstance(name, str):
        return fallback
    if _VALID_TOOL_NAME_RE.fullmatch(name):
        return name
    coerced = re.sub(r"_+", "_", re.sub(r"[^A-Za-z0-9_-]", "_", name.strip())).strip("_")
    return coerced[:64] or fallback


_FINISH_REASON_ALIASES = {  # message_sanitization.py:331-335
    "max_tokens": "length",
    "end": "stop",
    "function_call": "tool_calls",
}


def normalize_finish_reason(raw):
    """message_sanitization.py:338-348."""
    if not isinstance(raw, str) or not raw:
        return raw
    lowered = raw.lower()
    return _FINISH_REASON_ALIASES.get(lowered, lowered)


def _positive_int(value):
    """message_metadata.py:152-158 — positive non-bool int, else 0."""
    return value if isinstance(value, int) and not isinstance(value, bool) and value > 0 else 0


def sanitize_metadata(message):
    """message_metadata.py + message_sanitization.py metadata extraction/sanitation.

    Reports the persistence-only keys ``without_persistence_fields`` would strip, the typed-ask
    / withheld / data-use / reasoning-token metadata that rides ``display_metadata``, coerced
    replay tool names and the normalized finish reason. Surrogate repair is a no-op here:
    Python inputs are valid Unicode (no lone surrogates), matching a valid Rust ``String``.
    """
    stripped_keys = sorted(k for k in message if k in PERSISTENCE_ONLY_FIELDS)
    remaining_keys = sorted(k for k in message if k not in PERSISTENCE_ONLY_FIELDS)
    display = message.get("display_metadata")
    display = display if isinstance(display, dict) else {}
    typed = display.get(TYPED_ASK)
    withheld = display.get(WITHHELD_PROMPT)
    data_use = sorted({r for r in (message.get("data_use") or []) if isinstance(r, str)})
    reasoning = _positive_int(message.get(REQUEST_REASONING_TOKENS)) or _positive_int(
        display.get(REPLAYED_REASONING_TOKENS)
    )
    coerced_names = []
    for call in message.get("tool_calls") or []:
        if isinstance(call, dict) and isinstance(call.get("function"), dict):
            name = call["function"].get("name")
            if isinstance(name, str):
                coerced_names.append(coerce_tool_name(name))
    return {
        "stripped_keys": stripped_keys,
        "remaining_keys": remaining_keys,
        "needed_copy": bool(stripped_keys),
        "display_kind": message.get("display_kind")
        if isinstance(message.get("display_kind"), str)
        else None,
        "typed_ask": typed if isinstance(typed, str) else None,
        "withheld_prompt_present": isinstance(withheld, str),
        "data_use": data_use,
        "reasoning_tokens": reasoning,
        "coerced_tool_names": coerced_names,
        "normalized_finish_reason": normalize_finish_reason(message.get("finish_reason")),
        "content_surrogates_repaired": False,
    }


# ---- deterministic cases ---------------------------------------------------


def m(role, **overrides):
    """One injected message fact (role + optional call_id/tool_calls/is_steer)."""
    message = {"role": role}
    message.update(overrides)
    return message


def raw(**overrides):
    """One injected raw message dict for metadata sanitation."""
    message = {"role": "assistant", "content": "ok"}
    message.update(overrides)
    return message


def case(name, messages, steer_context, metadata):
    return {
        "name": name,
        "messages": messages,
        "steer_context": steer_context,
        "metadata": metadata,
    }


CASES = [
    case("empty_messages_clean", [], [], raw()),
    case(
        "simple_user_assistant_clean",
        [m("user"), m("assistant")],
        [],
        raw(),
    ),
    case(
        "full_tool_round_clean",
        [m("user"), m("assistant", tool_calls=["call_1"]), m("tool", call_id="call_1"), m("user")],
        ["assistant", "tool"],
        raw(),
    ),
    case(
        "consecutive_user_violation",
        [m("user"), m("user"), m("assistant")],
        [],
        raw(),
    ),
    case(
        "consecutive_assistant_violation",
        [m("user"), m("assistant"), m("assistant")],
        [],
        raw(),
    ),
    case(
        "steer_after_tool_legal",
        [m("user"), m("assistant", tool_calls=["call_2"]), m("tool", call_id="call_2"),
         m("user", is_steer=True)],
        ["assistant", "tool"],
        raw(display_kind="steer"),
    ),
    case(
        "steer_mid_loop_rejected",
        [m("user"), m("assistant"), m("user", is_steer=True)],
        ["assistant"],
        raw(),
    ),
    case(
        "steer_context_all_tools_rejected",
        [],
        ["tool", "tool"],
        raw(),
    ),
    case(
        "orphan_tool_result",
        [m("user"), m("tool", call_id="call_x"), m("assistant")],
        [],
        raw(),
    ),
    case(
        "unanswered_tool_call",
        [m("user"), m("assistant", tool_calls=["call_3"]), m("user")],
        [],
        raw(),
    ),
    case(
        "partial_answer_two_calls",
        [m("user"), m("assistant", tool_calls=["call_a", "call_b"]),
         m("tool", call_id="call_a"), m("user")],
        [],
        raw(),
    ),
    case(
        "parallel_tool_results_clean",
        [m("user"), m("assistant", tool_calls=["call_a", "call_b"]),
         m("tool", call_id="call_a"), m("tool", call_id="call_b"), m("user")],
        ["assistant", "tool", "tool"],
        raw(),
    ),
    case(
        "composite_id_pairing",
        [m("user"), m("assistant", tool_calls=["call_abc|fc_1"]),
         m("tool", call_id="call_abc"), m("user")],
        ["assistant", "tool"],
        raw(),
    ),
    case(
        "stray_result_after_user",
        [m("user"), m("assistant", tool_calls=["call_4"]), m("tool", call_id="call_4"),
         m("user"), m("tool", call_id="call_5")],
        [],
        raw(),
    ),
    case(
        "normal_user_then_steer_rejected",
        [m("user"), m("assistant"), m("user"), m("user", is_steer=True)],
        ["assistant", "user"],
        raw(),
    ),
    case(
        "steer_then_normal_user_clean",
        [m("user"), m("assistant", tool_calls=["call_6"]), m("tool", call_id="call_6"),
         m("user", is_steer=True), m("user")],
        ["assistant", "tool"],
        raw(),
    ),
    case(
        "system_rows_skipped",
        [m("system"), m("user"), m("assistant"), m("system"), m("user")],
        [],
        raw(),
    ),
    case(
        "unknown_role_skipped",
        [m("user"), m("custom_role"), m("assistant")],
        [],
        raw(),
    ),
    case(
        "duplicate_result_dropped",
        [m("user"), m("assistant", tool_calls=["call_7"]),
         m("tool", call_id="call_7"), m("tool", call_id="call_7")],
        ["assistant", "tool"],
        raw(),
    ),
    case(
        "metadata_persistence_strip",
        [],
        [],
        raw(
            role="user", display_kind="steer", timestamp=12.5, message_uid="uid-1",
            _row_id=3, _db_row_snapshot="snap", _canonical_row={"role": "user"},
            _restored_from_store=True, _merged_durable_rows=2,
            display_metadata={TYPED_ASK: "my ask", WITHHELD_PROMPT: "vetoed",
                              REPLAYED_REASONING_TOKENS: 64},
        ),
    ),
    case(
        "metadata_coerce_tool_names",
        [],
        [],
        raw(
            tool_calls=[
                {"function": {"name": "read_file"}},
                {"function": {"name": "multi tool..call//// bubble"}},
                {"function": {"name": "!!!unknown!!!tool"}},
                {"function": {"name": "x" * 70}},
                {"function": {"name": "bad\x00name"}},
                {},
            ]
        ),
    ),
    case(
        "metadata_finish_reason_aliases",
        [],
        [],
        raw(finish_reason="MAX_TOKENS"),
    ),
    case(
        "metadata_reasoning_and_data_use",
        [],
        [],
        raw(
            data_use=["b", "a", "b", "c"],
            _replayed_reasoning_tokens=0,
            display_metadata={REPLAYED_REASONING_TOKENS: 128, "unused": "ignored"},
            finish_reason="function_call",
        ),
    ),
    case(
        "metadata_no_persistence_keys",
        [],
        [],
        raw(role="user", display_metadata={TYPED_ASK: "plain ask"}, finish_reason="STOP"),
    ),
]


def _expected(case):
    return {
        "validate_alternation": validate_alternation(case["messages"]),
        "pair_tool_results": pair_tool_results(case["messages"]),
        "is_legal_steer_injection": is_legal_steer_injection(case["steer_context"]),
        "sanitize_metadata": sanitize_metadata(case["metadata"]),
    }


def main() -> None:
    cases = [{**case, "expected": _expected(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
