"""Record deterministic *prompt-assembly* pure-helper results from the pinned
Python helpers.

F4-Context ports only the CPU-bound, byte-stable subset of
``agent/prompt_builder.py`` and ``agent/subdirectory_hints.py`` that assembles
system-prompt sections and bounds context/hint text. No real file I/O, config,
clock, environment or LLM is touched:

* ``effective_context_cap``  -> ``_get_context_file_max_chars`` /
                                ``_dynamic_context_file_max_chars``
                                (prompt_builder.py:1040-1061): explicit
                                ``context_file_max_chars`` wins, else the
                                window-derived cap clamped to [20K, 500K].
* ``apply_context_cap``      -> ``_truncate_content`` head/tail rule
                                (prompt_builder.py:1470-1501): keep 70% head +
                                20% tail, insert a stable middle marker that
                                lists omitted markdown headings.
* ``compose_system_sections``-> ``build_context_files_prompt``
                                (prompt_builder.py:1799-1800): the fixed
                                project-context header + ``"\\n".join``.
* ``is_context_path_allowed``-> ``_resolved_hint_target`` /
                                ``_containment_root`` (subdirectory_hints.py:40-80)
                                plus the install-tree AGENTS.md guard
                                (prompt_builder.py:1705-1712): reject paths that
                                escape the working dir, ``~`` home paths, and
                                the Hermes install tree's root AGENTS.md.
* ``merge_hint_into_tool_result`` -> ``check_tool_call``'s hint append
                                (tool_executor.py:1153-1159) with the hint's
                                ``_truncate_content(..., queue_warning=False)``
                                cap (subdirectory_hints.py:26, 329-331):
                                head+tail truncation past 32K that is logged,
                                never queued as a chat status warning (the flag
                                records that "logged, not queued" outcome).

Every helper here is inlined (with source line citations) rather than imported:
the real functions read config, resolve paths against the live filesystem, log,
or depend on the agent loop. All inputs are literal values; outputs are recorded
byte-for-byte from these pure ports. The Rust replay is
``rust/hermes_core/tests/prompt_assembly_parity.rs``.

PARTIAL by design: path checks are lexical (no symlink resolution / real FS);
the install-tree guard recognises the canonical ``hermes-agent`` repo directory
name; the hint marker uses a fixed label because the pure helper has no filename
argument. No time/env value is injected into any composed prompt — identical
inputs always produce identical bytes (the prompt-cache invariant).

Run with the pinned test python:
  <test python> migration/gen_prompt_assembly_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "prompt_assembly.json"

# Verbatim constants from agent/prompt_builder.py and agent/subdirectory_hints.py.
CONTEXT_FILE_MAX_CHARS = 20_000  # line 1040
CONTEXT_TRUNCATE_HEAD_RATIO = 0.7  # line 1041
CONTEXT_TRUNCATE_TAIL_RATIO = 0.2  # line 1042
_CONTEXT_FILE_WINDOW_FRACTION = 0.06  # line 1046
_CONTEXT_FILE_DYNAMIC_CEILING = 500_000  # line 1047
CHARS_PER_TOKEN = 4  # agent/model_metadata.py:2337
MAX_HINT_CHARS = 32_000  # subdirectory_hints.py:26
HINT_LABEL = "subdirectory hint"  # fixed label: pure helper has no filename

PROJECT_CONTEXT_HEADER = (
    "# Project Context\n\nThe following project context files have been loaded "
    "and should be followed:\n\n"
)  # prompt_builder.py:1799-1800


# ---- verbatim pure helpers -------------------------------------------------


def dynamic_context_file_max_chars(context_length):
    """prompt_builder.py:1050-1055. Char cap from the model window, clamped."""
    if not isinstance(context_length, int) or context_length <= 0:
        return CONTEXT_FILE_MAX_CHARS
    budget = int(context_length * CHARS_PER_TOKEN * _CONTEXT_FILE_WINDOW_FRACTION)
    return max(CONTEXT_FILE_MAX_CHARS, min(budget, _CONTEXT_FILE_DYNAMIC_CEILING))


def effective_context_cap(cap, dynamic_cap):
    """prompt_builder.py:1058-1061. Explicit config cap wins, else dynamic."""
    return int(cap) if cap and cap > 0 else dynamic_context_file_max_chars(dynamic_cap)


def _is_heading(stripped):
    """The source's ``re.match(r"#{1,6} \\S", stripped)`` (line 1514)."""
    return re.match(r"#{1,6} \S", stripped) is not None


def _omitted_headings(content, start, end, limit=15):
    """prompt_builder.py:1504-1517, verbatim (str.splitlines keepends = True)."""
    headings, offset, fenced = [], 0, False
    for line in content.splitlines(keepends=True):
        stripped = line.strip()
        if stripped.startswith(("```", "~~~")):
            fenced = not fenced
        elif not fenced and start <= offset < end and _is_heading(stripped):
            headings.append(stripped.lstrip("#").strip())
        offset += len(line)
    return headings[:limit] + (["..."] if len(headings) > limit else [])


def truncate_content(content, filename, read_path, max_chars):
    """prompt_builder.py:1470-1501 head/tail rule (returned bytes only).

    The logged warning / ContextVar queue are side effects and are omitted; the
    returned marker text is byte-identical to the source. ``filename`` is the
    label and ``read_path`` is what the agent is told to read (``or filename``).
    """
    if len(content) <= max_chars:
        return content
    head_chars = int(max_chars * CONTEXT_TRUNCATE_HEAD_RATIO)
    tail_chars = int(max_chars * CONTEXT_TRUNCATE_TAIL_RATIO)
    omitted = _omitted_headings(content, head_chars, len(content) - tail_chars)
    sections = f" Omitted sections: {'; '.join(omitted)}." if omitted else ""
    marker = (
        f"\n\n[...truncated {filename}: kept {head_chars}+{tail_chars} of {len(content)} chars. The middle is "
        f"omitted.{sections} If you need the full instructions, read the complete file with the read_file "
        f"tool: {read_path or filename}]\n\n"
    )
    return content[:head_chars] + marker + content[-tail_chars:]


def apply_context_cap(files, cap, dynamic_cap):
    """Cap each ``{path, content}`` file with the effective head/tail budget."""
    effective = effective_context_cap(cap, dynamic_cap)
    return [
        {"path": f["path"], "content": truncate_content(f["content"], f["path"], f["path"], effective)}
        for f in files
    ]


def compose_system_sections(sections):
    """prompt_builder.py:1799-1800. Empty -> "", else header + ``\\n``-join."""
    if not sections:
        return ""
    return PROJECT_CONTEXT_HEADER + "\n".join(sections)


# ---- lexical path guard (no filesystem I/O) --------------------------------


def _norm(path):
    """Lexically normalise separators, '.', '..' and a drive prefix (no FS)."""
    p = path.replace("\\", "/")
    drive = ""
    m = re.match(r"^([A-Za-z]):/", p)
    if m:
        drive = m.group(1).lower() + ":"
        p = p[3:]
    absolute = p.startswith("/") or bool(drive)
    parts = []
    for part in p.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            if parts and parts[-1] != "..":
                parts.pop()
            elif not absolute:
                parts.append("..")
            continue
        parts.append(part)
    body = "/".join(parts)
    if drive:
        return drive + "/" + body
    return ("/" if absolute else "") + body


def _is_within(path, root):
    if path == root:
        return True
    if root == "/":
        return path.startswith("/")
    return path.startswith(root + "/")


def is_context_path_allowed(path, cwd):
    """Pure containment + install-tree AGENTS.md guard.

    Reject ``~`` (home is outside the working dir), paths that resolve outside
    cwd, and the Hermes install tree's root AGENTS.md (canonical repo dir name
    ``hermes-agent``). This is the no-FS subset of subdirectory_hints.py:52-80.
    """
    if path.startswith("~"):
        return False
    cwd_n = _norm(cwd)
    if re.match(r"^[A-Za-z]:/", path.replace("\\", "/")) or path.startswith("/"):
        path_n = _norm(path)
    else:
        path_n = _norm(cwd_n.rstrip("/") + "/" + path)
    if not _is_within(path_n, cwd_n):
        return False
    name = path_n.rsplit("/", 1)[-1]
    parent = path_n.rsplit("/", 1)[0] or "/"
    cwd_last = cwd_n.rstrip("/").rsplit("/", 1)[-1].lower()
    if name in ("AGENTS.md", "agents.md", "AGENTS.override.md"):
        if parent.rstrip("/").lower() == cwd_n.rstrip("/").lower() and cwd_last == "hermes-agent":
            return False
    return True


# ---- logged-not-queued hint merge -----------------------------------------


def merge_hint_into_tool_result(result, hint, max_chars):
    """tool_executor.py:1153-1159 + subdirectory_hints.py:329-331.

    The hint is head/tail truncated past ``max_chars`` with the logged, never
    queued marker; the boolean records that outcome (a flag in the result).
    """
    if not hint:
        return {"text": result, "hint_truncated": False}
    truncated = truncate_content(hint, HINT_LABEL, HINT_LABEL, max_chars)
    return {
        "text": result + truncated,
        "hint_truncated": truncated != hint,
    }


# ---- deterministic cases --------------------------------------------------

BODY_WITH_HEADINGS = (
    "# Intro\nfirst line\n\n## Kept section\nbody\n\n"
    "## Omitted one\nsecret a\n\n## Omitted two\nsecret b\n\n"
    "### Tail heading\ntail body\n"
)

CASES = [
    {
        "name": "empty_all",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "single_short_file_no_truncation",
        "files": [{"path": "AGENTS.md", "content": "# Rules\nBe concise.\n"}],
        "cap": 0, "dynamic_cap": 0,
        "sections": ["## AGENTS.md\n\n# Rules\nBe concise.\n"],
        "path_checks": [
            {"path": "AGENTS.md", "cwd": "/proj", "allowed": True},
        ],
        "result": "ok", "hint": "\n\n## AGENTS.md\n\nshort", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "explicit_cap_truncates_with_headings",
        "files": [{"path": "docs/AGENTS.md", "content": BODY_WITH_HEADINGS}],
        "cap": 60, "dynamic_cap": 0,
        "sections": ["## docs/AGENTS.md\n\n" + BODY_WITH_HEADINGS],
        "path_checks": [],
        "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "tiny_cap_head_and_tail",
        "files": [{"path": "CLAUDE.md", "content": "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"}],
        "cap": 10, "dynamic_cap": 0, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "exact_boundary_no_truncation",
        "files": [{"path": "AGENTS.md", "content": "x" * 40}],
        "cap": 40, "dynamic_cap": 0, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "dynamic_cap_from_window",
        "files": [{"path": "AGENTS.md", "content": "short"}],
        "cap": 0, "dynamic_cap": 100000, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "dynamic_cap_clamped_floor",
        "files": [], "cap": 0, "dynamic_cap": 1000, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "dynamic_cap_clamped_ceiling",
        "files": [], "cap": 0, "dynamic_cap": 10_000_000, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "fenced_code_heading_ignored",
        "files": [{
            "path": "src/AGENTS.md",
            "content": "## Real one\nbegin\n\n```md\n## Not a heading\n```\n\n## Real two\nend\n",
        }],
        "cap": 40, "dynamic_cap": 0, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "compose_two_sections_ordered",
        "files": [], "cap": 0, "dynamic_cap": 0,
        "sections": ["## A\n\nalpha", "## B\n\nbeta", "## C\n\ngamma"],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "compose_empty_sections",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "path_allowed_inside_working_dir",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [
            {"path": "src/AGENTS.md", "cwd": "/proj", "allowed": True},
            {"path": "src/../docs/CLAUDE.md", "cwd": "/proj", "allowed": True},
            {"path": "C:/proj/sub/agents.md", "cwd": "C:/proj", "allowed": True},
        ],
        "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "path_rejected_dotdot_escape",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [
            {"path": "../AGENTS.md", "cwd": "/proj/src", "allowed": False},
            {"path": "C:/proj/../../secret.md", "cwd": "C:/proj", "allowed": False},
        ],
        "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "path_rejected_home_and_install_tree",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [
            {"path": "~/.codex/AGENTS.md", "cwd": "/proj", "allowed": False},
            {"path": "~/.claude/CLAUDE.md", "cwd": "C:/proj", "allowed": False},
            {"path": "C:/repos/hermes-agent/AGENTS.md", "cwd": "C:/repos/hermes-agent", "allowed": False},
            {"path": "/repos/hermes-agent/agents.md", "cwd": "/repos/hermes-agent", "allowed": False},
        ],
        "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "path_rejected_other_drive_and_absolute",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [
            {"path": "D:/AGENTS.md", "cwd": "C:/proj", "allowed": False},
            {"path": "/etc/AGENTS.md", "cwd": "/proj", "allowed": False},
        ],
        "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "merge_no_truncation",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [],
        "result": "file content\n",
        "hint": "\n\n## AGENTS.md\n\nbe careful\n", "max_chars": MAX_HINT_CHARS,
    },
    {
        "name": "merge_truncation_logged_not_queued",
        "files": [], "cap": 0, "dynamic_cap": 0, "sections": [],
        "path_checks": [],
        "result": "file content\n",
        "hint": BODY_WITH_HEADINGS, "max_chars": 60,
    },
    {
        "name": "unicode_head_tail_char_budget",
        "files": [{"path": "AGENTS.md", "content": "你" * 30 + "A" * 5 + "界" * 30}],
        "cap": 40, "dynamic_cap": 0, "sections": [],
        "path_checks": [], "result": "", "hint": "", "max_chars": MAX_HINT_CHARS,
    },
]


def _expected(case):
    return {
        "effective_cap": effective_context_cap(case["cap"], case["dynamic_cap"]),
        "capped_files": apply_context_cap(case["files"], case["cap"], case["dynamic_cap"]),
        "composed": compose_system_sections(case["sections"]),
        "path_allowed": [
            is_context_path_allowed(pc["path"], pc["cwd"]) for pc in case["path_checks"]
        ],
        "merged": merge_hint_into_tool_result(case["result"], case["hint"], case["max_chars"]),
    }


def main():
    cases = []
    for case in CASES:
        cases.append({
            "name": case["name"],
            "files": case["files"],
            "cap": case["cap"],
            "dynamic_cap": case["dynamic_cap"],
            "sections": case["sections"],
            "path_checks": case["path_checks"],
            "result": case["result"],
            "hint": case["hint"],
            "max_chars": case["max_chars"],
            "expected": _expected(case),
        })

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
