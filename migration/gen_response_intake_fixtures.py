"""Record deterministic response-intake results from the pinned Python pure helpers.

F4 port of the CPU-bound, no-I/O intake core of ``normalize_model_response``. The REAL Python
helpers whose rules are inlined here (with source line citations):

* ``agent/turn_response_intake.py`` — ``_coerce_content_text`` (48-63), the inline-reasoning core
  of ``_reasoning_preview`` (116-136), the first-line logic of ``_relay_thinking`` (139-144), the
  ``_REASONING_TAG_RE`` / ``_INLINE_REASONING_RE`` patterns (24-31), and the action core of
  ``normalize_model_response`` (170-252) with its ``ResponseIntakeVerdict`` vocabulary (34-45).
* ``agent/think_scrubber.py`` — ``THINK_TAG_NAMES`` (24-27), the shared reasoning tag list.
* ``agent/trajectory.py`` — ``has_incomplete_scratchpad`` (75-77), the scratchpad guard.
* ``agent/turn_truncation.py`` — ``CODEX_FALLBACK_ACTIVATED`` (560), the injected third outcome of
  ``continue_codex_incomplete`` (563-...).

The helpers are inlined, not imported: the real call sites bind agents, hooks, callbacks, locks,
clocks and DB handles. Every case is a closed injected-fact dict — no real user home, config,
network, clock, filesystem, lock or LLM call. The Rust replay is
``rust/hermes_core/tests/response_intake_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_response_intake_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "response_intake.json"

# ---- constants / patterns (verbatim values from the cited Python) -------------------

THINK_TAG_NAMES = (  # think_scrubber.py:24-27
    "think", "thinking", "reasoning", "thought", "REASONING_SCRATCHPAD",
    "思考", "反思", "推理", "推敲", "mm:think",
)
_THINK_TAG_ALT = "|".join(re.escape(name) for name in THINK_TAG_NAMES)  # :26
_REASONING_TAG_RE = re.compile(rf'</?(?:{_THINK_TAG_ALT})>', re.IGNORECASE)  # :27
_INLINE_REASONING_RE = re.compile(  # :28-31
    rf'<(?:{_THINK_TAG_ALT})>(.*?)</(?:{_THINK_TAG_ALT})>',
    re.DOTALL | re.IGNORECASE,
)

FALLTHROUGH = "fallthrough"  # turn_response_intake.py:36-39
CONTINUE = "continue"
RETURN = "return"
CODEX_FALLBACK_ACTIVATED = "codex_fallback_activated"  # turn_truncation.py:560


# ---- verbatim pure ports ---------------------------------------------------


def coerce_content_text(raw):
    """_coerce_content_text (turn_response_intake.py:48-63)."""
    if isinstance(raw, dict):
        return raw.get("text", "") or raw.get("content", "") or json.dumps(raw)
    if isinstance(raw, list):
        parts = []
        for part in raw:
            if isinstance(part, str):
                parts.append(part)
            elif isinstance(part, dict) and part.get("type") == "text":
                parts.append(part.get("text", ""))
            elif isinstance(part, dict) and "text" in part:
                parts.append(str(part["text"]))
        return "\n".join(parts)
    return str(raw)


def reasoning_tags_stripped(content):
    """The pure first half of _relay_thinking (turn_response_intake.py:143)."""
    return _REASONING_TAG_RE.sub('', (content or "").strip()).strip()


def thinking_first_line(content):
    """The first-line preview of _relay_thinking (turn_response_intake.py:143-144)."""
    think_text = reasoning_tags_stripped(content)
    return think_text.split('\n')[0][:80] if think_text else ""


def reasoning_preview(extracted, content):
    """Pure core of _reasoning_preview (turn_response_intake.py:116-136).

    ``extracted`` is injected in place of ``agent._extract_reasoning(assistant_message)``; ``None``
    models 'no callable extractor / no assistant message'.
    """
    if isinstance(extracted, str) and extracted.strip():
        return extracted.strip()
    if not content:
        return ""
    return "\n\n".join(
        block.strip() for block in _INLINE_REASONING_RE.findall(content) if block and block.strip()
    )


def has_incomplete_scratchpad(content):
    """has_incomplete_scratchpad (trajectory.py:75-77)."""
    return bool(content) and "<REASONING_SCRATCHPAD>" in content and "</REASONING_SCRATCHPAD>" not in content


def response_intake_verdict(facts):
    """Action core of normalize_model_response (turn_response_intake.py:170-252)."""
    if has_incomplete_scratchpad(facts.get("content") or ""):
        retries = facts.get("incomplete_scratchpad_retries", 0) + 1
        if retries <= 2:
            return CONTINUE
        return RETURN
    if facts.get("api_mode") == "codex_responses" and facts.get("finish_reason") == "incomplete":
        result = facts.get("codex_result")
        if result == CODEX_FALLBACK_ACTIVATED:
            return CONTINUE
        if result is not None:
            return RETURN
        return CONTINUE
    return FALLTHROUGH


# ---- deterministic cases ---------------------------------------------------

_UNSET = object()


def case(name, content, *, raw_content=_UNSET, extracted=None, **fact_overrides):
    facts = {
        "content": content,
        "finish_reason": "stop",
        "api_mode": "chat_completions",
        "incomplete_scratchpad_retries": 0,
        "codex_result": None,
    }
    facts.update(fact_overrides)
    return {
        "name": name,
        "content": content,
        "raw_content": content if raw_content is _UNSET else raw_content,
        "extracted_reasoning": extracted,
        "facts": facts,
    }


CASES = [
    case("plain_text_fallthrough", "Here is the answer."),
    case(
        "content_dict_text_wins", "text wins",
        raw_content={"text": "from text", "content": "from content"},
    ),
    case(
        "content_dict_content_fallback", "content wins",
        raw_content={"text": "", "content": "from content"},
    ),
    case(
        "content_dict_json_dumps_fallback", "dumped",
        raw_content={"weird": "shape"},
    ),
    case("content_list_of_strings", "alpha\nbeta", raw_content=["alpha", "beta"]),
    case(
        "content_list_text_parts", "hello\nworld",
        raw_content=[{"type": "text", "text": "hello"}, {"type": "text", "text": "world"}],
    ),
    case(
        "content_list_mixed_and_ignored", "first\nsecond\n",
        raw_content=[
            "first",
            {"type": "image_url", "image_url": {"url": "https://invalid.example/x"}},
            {"text": "second"},
            {"type": "text"},
        ],
    ),
    case("content_null_scalar", "None", raw_content=None),
    case("content_number_scalar", "42", raw_content=42),
    case("reasoning_inline_think", "before <think>the reasoning</think> after"),
    case(
        "reasoning_inline_multiple_blocks",
        "<thinking>first\nline</thinking> mid <reasoning>second</reasoning>",
    ),
    case(
        "reasoning_structured_extractor_wins", "<think>inline</think>",
        extracted="  native reasoning  ",
    ),
    case(
        "reasoning_blank_extractor_falls_back", "<thought>inline thought</thought>",
        extracted="   ",
    ),
    case("reasoning_cjk_and_namespaced_tags", "<思考>中文思路</思考> <mm:think>ns</mm:think>"),
    case("reasoning_no_tags_plain_reply", "just the final answer"),
    case("reasoning_whitespace_block_filtered", "<think>   </think><reasoning>kept</reasoning>"),
    case(
        "scratchpad_open_retry_once", "text <REASONING_SCRATCHPAD>partial",
        incomplete_scratchpad_retries=0,
    ),
    case(
        "scratchpad_open_retry_twice", "<REASONING_SCRATCHPAD>partial",
        incomplete_scratchpad_retries=1,
    ),
    case(
        "scratchpad_open_exhausted", "<REASONING_SCRATCHPAD>partial",
        incomplete_scratchpad_retries=2,
    ),
    case("scratchpad_closed_fallthrough", "<REASONING_SCRATCHPAD>done</REASONING_SCRATCHPAD>"),
    case(
        "codex_incomplete_none_continues", "<think>thinking</think>",
        api_mode="codex_responses", finish_reason="incomplete", codex_result=None,
    ),
    case(
        "codex_incomplete_fallback_activated", "",
        api_mode="codex_responses", finish_reason="incomplete",
        codex_result=CODEX_FALLBACK_ACTIVATED,
    ),
    case(
        "codex_incomplete_terminal_returns", "partial answer",
        api_mode="codex_responses", finish_reason="incomplete", codex_result="partial_result",
    ),
    case(
        "codex_completed_fallthrough", "done",
        api_mode="codex_responses", finish_reason="completed",
    ),
    case(
        "chat_incomplete_fallthrough", "mid-sentence",
        api_mode="chat_completions", finish_reason="incomplete",
    ),
]


def _expected(case):
    facts = case["facts"]
    return {
        "coerce_content_text": coerce_content_text(case["raw_content"]),
        "reasoning_preview": reasoning_preview(case["extracted_reasoning"], case["content"]),
        "reasoning_tags_stripped": reasoning_tags_stripped(case["content"]),
        "thinking_first_line": thinking_first_line(case["content"]),
        "has_incomplete_scratchpad": has_incomplete_scratchpad(facts["content"]),
        "response_intake_verdict": response_intake_verdict(facts),
    }


def main() -> None:
    assert 15 <= len(CASES) <= 25
    rows = [{**case, "expected": _expected(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(rows, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(rows)} cases)")


if __name__ == "__main__":
    main()
