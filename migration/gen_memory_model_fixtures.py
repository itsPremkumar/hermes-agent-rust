"""Record deterministic memory **model** results from the pinned Python source.

Pure model only — no real file I/O, no env/clock reads, no LLM, no provider
lifecycle. Everything is injected as literal section texts / op lists / config
values:

* ``parse_sections``  -> ``tools/memory_tool_store.py::MemoryStore._parse_entries``
  with ``ENTRY_DELIMITER = "\\n§\\n"`` (splits on the FULL delimiter so a bare
  ``§`` inside an entry survives), stripped + non-empty, tagged with the store
  section/target it was injected from.
* ``format_injection`` -> ``MemoryStore._render_block`` + ``_usage_pct`` with the
  exact ``═``*46 / ``MEMORY (your personal notes)`` / ``USER PROFILE (who the
  user is)`` header, the ``%, — n/n chars`` usage indicator (thousands separated)
  and the full joined content. Python *warns* on an oversized store but never
  truncates it; this port is faithful to that (see PARTIAL notes in Rust).
* ``classify_flush`` -> the dedupe (``dict.fromkeys``) from ``load_from_disk``,
  the 2200/1375 char caps from ``agent/agent_init.py``, and the exact / unique-
  substring / typography-folded replacement rules of ``_find_unique_match`` /
  ``_substring_matches`` / ``_normalize_for_match``.
* ``merge_entries`` -> ``MemoryStore.apply_batch``'s atomic, all-or-nothing
  add / patch / remove walk against the FINAL budget (plus ``_locate`` /
  ``_patch_entry`` / ``_span_occurrences``), reported as a success outcome or a
  tagged error.

The helpers below are verbatim ports of those functions (source citations in
docstrings), inlined rather than imported because importing ``tools.memory_tool``
drags in the config/YAML chain that the fixture interpreter does not need. Only
deterministic cases are recorded.

Run with the pinned test python:
  <test python> migration/gen_memory_model_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "memory_model.json"

# tools/memory_tool_store.py::ENTRY_DELIMITER / MEMORY_BLOCK_HEADERS
ENTRY_DELIMITER = "\n§\n"
MEMORY_HEADER = "MEMORY (your personal notes)"
USER_HEADER = "USER PROFILE (who the user is)"
# tools/memory_tool_store.py::MemoryStore.__init__ + agent/agent_init.py lines 1180-1181
MEMORY_CHAR_LIMIT = 2200
USER_CHAR_LIMIT = 1375

# tools/memory_tool_store.py::_MATCH_FOLD (quote/backtick -> "'", dash/minus -> "-")
_MATCH_FOLD = str.maketrans({
    **dict.fromkeys("\"`\u2018\u2019\u201a\u201b\u201c\u201d\u201e\u201f", "'"),
    **dict.fromkeys("\u2010\u2011\u2012\u2013\u2014\u2015\u2212", "-"),
})


# ---- verbatim pure helpers ---------------------------------------------------

def parse_sections(text: str, section: str = "memory") -> list[dict]:
    """MemoryStore._parse_entries (lines 701-704) with the store tag attached."""
    s = "user" if section == "user" else "memory"
    return [
        {"section": s, "text": e, "target": s}
        for e in (x.strip() for x in text.split(ENTRY_DELIMITER))
        if e
    ]


def format_injection(entries: list[dict], char_budget: int) -> str:
    """MemoryStore._render_block (lines 675-681) + _usage_pct (lines 323-325)."""
    if not entries:
        return ""
    content = ENTRY_DELIMITER.join(e["text"] for e in entries)
    current = len(content)
    pct = min(100, int((current / char_budget) * 100)) if char_budget > 0 else 0
    title = USER_HEADER if entries[0]["section"] == "user" else MEMORY_HEADER
    sep = "═" * 46
    return f"{sep}\n{title} [{pct}% — {current:,}/{char_budget:,} chars]\n{sep}\n{content}"


def _limit(section: str, config: dict) -> int:
    key = "user_char_limit" if section == "user" else "memory_char_limit"
    default = USER_CHAR_LIMIT if section == "user" else MEMORY_CHAR_LIMIT
    try:
        return int(config.get(key, default))
    except (TypeError, ValueError):
        return default


def _normalize_for_match(text: str) -> str:
    """tools/memory_tool_store.py::_normalize_for_match (lines 80-85)."""
    return " ".join(str(text).replace("\\n", " ").translate(_MATCH_FOLD).split())


def _substring_matches(entries: list[str], old_text: str) -> list[int]:
    """tools/memory_tool_store.py::_substring_matches (lines 88-95)."""
    if exact := [i for i, e in enumerate(entries) if old_text in e]:
        return exact
    needle = _normalize_for_match(old_text)
    if not any(c.isalnum() for c in needle):
        return []
    return [i for i, e in enumerate(entries) if needle in _normalize_for_match(e)]


def _locate(entries: list[str], old_text: str) -> int | None | str:
    """tools/memory_tool_store.py::_find_unique_match (lines 98-109).

    Returns an index, ``None`` (no match) or the string ``"ambiguous"``.
    """
    exact = [i for i, e in enumerate(entries) if e == old_text]
    matches = exact or _substring_matches(entries, old_text)
    if len({entries[i] for i in matches}) > 1:
        return "ambiguous"
    return matches[0] if matches else None


def _dedupe(entries: list[dict]) -> list[dict]:
    """load_from_disk's ``list(dict.fromkeys(...))``, keyed on (section, text)."""
    seen: set[tuple[str, str]] = set()
    out = []
    for e in entries:
        key = (e["section"], e["text"])
        if key not in seen:
            seen.add(key)
            out.append(e)
    return out


def _span_occurrences(text: str, span: str) -> int:
    """tools/memory_tool_store.py::_span_occurrences (lines 142-144)."""
    return sum(text.startswith(span, i) for i in range(len(text) - len(span) + 1))


def classify_flush(candidates: list[dict], existing: list[dict], config: dict) -> list:
    """Per-candidate flush decision (dedupe + cap + replacement rules)."""
    live = _dedupe(existing)
    out: list = []
    for cand in candidates:
        text = cand["text"].strip()
        section = cand["section"]
        if not text:
            out.append("invalid")
            continue
        same = [e for e in live if e["section"] == section]
        if any(e["text"] == text for e in same):
            out.append("duplicate")
            continue
        texts = [e["text"] for e in same]
        loc = _locate(texts, text)
        if loc == "ambiguous":
            out.append("ambiguous")
            continue
        if loc is not None:
            original = next(
                i for i, e in enumerate(existing)
                if e["section"] == section and e["text"] == texts[loc]
            )
            out.append({"replace": {"index": original}})
            continue
        limit = _limit(section, config)
        needed = len(ENTRY_DELIMITER.join(texts + [text]))
        out.append(
            {"over_budget": {"needed": needed, "limit": limit}}
            if needed > limit else "add"
        )
    return out


def merge_entries(existing: list[dict], ops: list[dict], config: dict) -> dict:
    """MemoryStore.apply_batch's atomic add/patch/remove against the final cap."""
    section = existing[0]["section"] if existing else "memory"
    limit = _limit(section, config)
    original = [e["text"] for e in existing if e["section"] == section]
    working = list(original)
    if not ops:
        return {"error": {"invalid": "empty operations"}}

    for op in ops:
        act = op["action"]
        if act == "add":
            text = op["text"].strip()
            if not text:
                return {"error": "empty_content"}
            if text not in working:  # idempotent duplicate add
                working.append(text)
        elif act == "replace":
            old, new = op["old_text"].strip(), op["text"].strip()
            if not old:
                return {"error": {"invalid": "old_text required"}}
            if not new:
                return {"error": "empty_content"}
            loc = _locate(working, old)
            if loc == "ambiguous":
                return {"error": {"ambiguous": old}}
            if loc is None:
                return {"error": {"no_match": old}}
            working[loc] = new
        elif act == "remove":
            old = op["old_text"].strip()
            if not old:
                return {"error": {"invalid": "old_text required"}}
            loc = _locate(working, old)
            if loc == "ambiguous":
                return {"error": {"ambiguous": old}}
            if loc is None:
                return {"error": {"no_match": old}}
            del working[loc]
        elif act == "patch":
            old = op["old_text"]
            loc = _locate(working, old)
            if loc == "ambiguous":
                return {"error": {"ambiguous": old}}
            if loc is None:
                return {"error": {"no_match": old}}
            span, new_span = op["old_span"], op["new_span"]
            if _span_occurrences(working[loc], span) > 1:
                return {"error": {"invalid": "repeated span"}}
            patched = working[loc].replace(span, new_span, 1)
            if patched == working[loc]:
                return {"error": {"invalid": "no-op patch"}}
            working[loc] = patched
        else:
            return {"error": {"invalid": "unknown action"}}

    if original and not working and not (len(ops) == 1 and ops[0]["action"] == "remove"):
        return {"error": "would_empty"}
    used = len(ENTRY_DELIMITER.join(working))
    grows = not (
        all(op["action"] == "remove" for op in ops)
        or (len(ops) == 1 and working == original)
    )
    if grows and used > limit:
        return {"error": {"over_budget": {"used": used, "limit": limit}}}

    result: list[dict] = []
    it = iter(working)
    for e in existing:
        if e["section"] == section:
            text = next(it, None)
            if text is not None:
                result.append({"section": section, "text": text, "target": e["target"]})
        else:
            result.append(e)
    for text in it:
        result.append({"section": section, "text": text, "target": section})
    return {"ok": {"entries": result, "used": used, "limit": limit}}


# ---- deterministic cases -----------------------------------------------------

DEFAULT_CONFIG = {"memory_char_limit": MEMORY_CHAR_LIMIT, "user_char_limit": USER_CHAR_LIMIT}
TIGHT_CONFIG = {"memory_char_limit": 40, "user_char_limit": 40}
TIGHTER_CONFIG = {"memory_char_limit": 20, "user_char_limit": 20}

PARSE_CASES = [
    ("empty_store", "memory", "", 2200),
    ("single_entry", "memory", "User prefers dark mode", 2200),
    ("bare_section_survives", "memory", "alpha\n§\nbeta § gamma\n§\n  delta  ", 2200),
    ("user_profile_header", "user", "Name: Ada\n§\nTimezone: UTC", 1375),
    ("unicode_and_padding", "memory", "  café 🚀 — notes  \n§\n\t日本語\t", 2200),
    ("oversize_not_truncated", "memory", "Z" * 2250, 2200),
]

FLUSH_CASES = [
    ("new_fact_adds", DEFAULT_CONFIG, ["Prefers dark mode"], ["Uses Linux"]),
    ("exact_duplicate", DEFAULT_CONFIG, ["Uses Linux"], ["Uses Linux"]),
    ("unique_substring_replaces", DEFAULT_CONFIG, ["dark mode"], ["Prefers dark mode", "Uses Linux"]),
    (
        "typography_fold_match",
        DEFAULT_CONFIG,
        ["She said \"hello\" - often"],
        ["She said \u201chello\u201d \u2014 often"],
    ),
    ("over_budget", DEFAULT_CONFIG, ["new fact"], ["Z" * 2190]),
    (
        "ambiguous_and_invalid",
        DEFAULT_CONFIG,
        ["fact", "   "],
        ["one fact here", "another fact there"],
    ),
]

MERGE_CASES = [
    (
        "add_only", DEFAULT_CONFIG, [],
        [{"action": "add", "text": "first"}, {"action": "add", "text": "second"}],
    ),
    (
        "replace_unique", DEFAULT_CONFIG,
        ["Prefers dark mode", "Uses Linux"],
        [{"action": "replace", "old_text": "dark mode", "text": "Prefers light mode"}],
    ),
    (
        "patch_span", DEFAULT_CONFIG,
        ["Meet at 5pm on Friday"],
        [{"action": "patch", "old_text": "5pm", "old_span": "5pm", "new_span": "6pm"}],
    ),
    (
        "remove_then_add", TIGHT_CONFIG,
        ["stale"],
        [{"action": "remove", "old_text": "stale"}, {"action": "add", "text": "fresh"}],
    ),
    (
        "over_budget_abort", TIGHTER_CONFIG,
        ["one"],
        [{"action": "add", "text": "this is a very long new entry"}],
    ),
    (
        "ambiguous_abort", DEFAULT_CONFIG,
        ["one fact", "two fact"],
        [{"action": "remove", "old_text": "fact"}],
    ),
    (
        "would_empty_abort", DEFAULT_CONFIG,
        ["alpha"],
        [{"action": "remove", "old_text": "alpha"}, {"action": "add", "text": "beta"},
         {"action": "remove", "old_text": "beta"}],
    ),
]


def main() -> None:
    parse_out = []
    for name, section, raw, budget in PARSE_CASES:
        entries = parse_sections(raw, section)
        parse_out.append({
            "name": name,
            "section": section,
            "raw": raw,
            "char_budget": budget,
            "expected_entries": entries,
            "expected_injection": format_injection(entries, budget),
        })

    flush_out = []
    for name, config, candidates, existing in FLUSH_CASES:
        cand_entries = [{"section": "memory", "text": t, "target": "memory"} for t in candidates]
        existing_entries = [{"section": "memory", "text": t, "target": "memory"} for t in existing]
        flush_out.append({
            "name": name,
            "config": config,
            "candidates": candidates,
            "existing": existing,
            "expected": classify_flush(cand_entries, existing_entries, config),
        })

    merge_out = []
    for name, config, existing, ops in MERGE_CASES:
        existing_entries = [{"section": "memory", "text": t, "target": "memory"} for t in existing]
        merge_out.append({
            "name": name,
            "config": config,
            "existing": existing,
            "ops": ops,
            "expected": merge_entries(existing_entries, ops, config),
        })

    cases = {"parse": parse_out, "flush": flush_out, "merge": merge_out}
    total = len(parse_out) + len(flush_out) + len(merge_out)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases: {len(parse_out)} parse / "
          f"{len(flush_out)} flush / {len(merge_out)} merge)")


if __name__ == "__main__":
    main()
