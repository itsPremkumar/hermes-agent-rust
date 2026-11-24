"""Record deterministic *context-file-source* manifest results from the pinned
Python helpers.

F4-Context ports only the CPU-bound, byte-stable decision layer of
``agent/context_file_sources.py``: the per-file eligibility/shadow/suppress/skip
decisions of ``list_context_file_sources`` and the plain-text renderer. No real
file I/O, config, home lookup, threat scan, clock, environment or LLM is
touched — the outcomes of all side-effecting calls are injected as literal
facts:

* ``source_verdict``  -> ``list_context_file_sources`` (:61-99): containment
                         refusals (``content is None``) -> ``skipped``; empty
                         read -> ``empty``/``unreadable``; install-tree fallback
                         -> ``suppressed``; lower-priority kind -> ``shadowed``;
                         the first file of each kind gets a loaded/truncated/
                         blocked verdict. SOUL.md is a separate ``user_authored``
                         row (:91-98).
* ``source_entry``    -> ``_entry`` (:38-42): chars, est_tokens, loaded, status.
* ``empty_status``    -> ``_empty_status`` (:45-50) with the stat size injected.
* ``loaded_status``   -> ``_loaded_status`` (:53-58) with the threat-scan result
                         injected.
* ``estimate_tokens_rough`` -> ``agent/model_metadata.py:2346-2363`` (CJK dense
                         code points ~1 token, else ceil(UTF-8 bytes/4)).
* ``render_context_file_lines`` -> :118-128 (glyph/note, label width, comma
                         grouped token column).

Every helper here is inlined (with source line citations) rather than imported:
the real functions stat paths, resolve the cwd/home, scan content, read config
and depend on the agent loop. All inputs are literal, so the recorded outputs
are byte-stable. The Rust replay is
``rust/hermes_core/tests/context_file_sources_parity.rs``.

PARTIAL by design: the context-file cap is injected already resolved (its
derivation lives in prompt_assembly), ``threat_hit`` is injected, and a null
``content`` means "refused by containment". No real user home, config, network
or clock is read.

Run with the pinned test python:
  <test python> migration/gen_context_file_sources_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "context_file_sources.json"

# Verbatim constant from agent/model_metadata.py:2337 and :2339.
CHARS_PER_TOKEN = 4
_CJK_DENSE_RE = re.compile(
    "[\u1100-\u11ff\u2e80-\u9fff\ua960-\ua97f\uac00-\ud7af\uf900-\ufaff\uff00-\uffef]"
)

# Verbatim from agent/context_file_sources.py:25-35.
_STATUS_DISPLAY = {
    "loaded": ("\u2713", ""),
    "truncated": ("\u25d0", "truncated \u2014 over context_file_max_chars"),
    "shadowed": ("\u25cb", "not loaded \u2014 higher-priority context type wins"),
    "blocked": ("\u2717", "not loaded \u2014 blocked by the prompt-injection scan"),
    "flagged": ("\u26a0", "loaded \u2014 matched prompt-injection pattern(s); review the file"),
    "empty": ("\u25cb", "not loaded \u2014 empty file"),
    "unreadable": ("\u2717", "not loaded \u2014 could not be read"),
    "skipped": ("\u2717", "not loaded \u2014 resolves outside the project or to a protected file"),
    "suppressed": ("\u25cb", "not loaded \u2014 cwd fell back to the Hermes install tree"),
}


# ---- verbatim pure helpers -------------------------------------------------


def estimate_tokens_rough(text):
    """model_metadata.py:2346-2363, verbatim (the Rust port mirrors it)."""
    if not text:
        return 0
    text = str(text)
    if text.isascii():
        return (len(text) + 3) // CHARS_PER_TOKEN
    stripped = _CJK_DENSE_RE.sub("", text)
    dense = len(text) - len(stripped)
    return dense + ((len(stripped.encode("utf-8", "replace")) + 3) // CHARS_PER_TOKEN)


def empty_status(raw_size):
    """Pure decision of `_empty_status` (context_file_sources.py:45-50).

    ``raw_size`` is the injected ``path.stat().st_size``; ``None`` stands for a
    failed stat (``OSError``). A zero-byte file is ``empty``; any non-zero size
    or a failed stat is ``unreadable`` (the builder read "" for other reasons).
    """
    return "unreadable" if raw_size != 0 else "empty"


def loaded_status(content, rendered_len, max_chars, threat_hit, user_authored=False):
    """context_file_sources.py:53-58 with the threat scan injected as a boolean."""
    if threat_hit:
        return "flagged" if user_authored else "blocked"
    return "truncated" if rendered_len > max_chars else "loaded"


def source_entry(label, path, content, status):
    """context_file_sources.py:38-42, verbatim."""
    return {
        "label": label,
        "path": str(path),
        "chars": len(content),
        "est_tokens": estimate_tokens_rough(content),
        "loaded": status in ("loaded", "truncated", "flagged"),
        "status": status,
    }


def source_verdict(facts):
    """Pure decision loop of `list_context_file_sources` (context_file_sources.py:61-99).

    Side-effecting lookups are injected: ``suppressed`` is the containment/install
    tree decision, each discovered row carries ``content=None`` for a containment
    refusal plus an injected ``raw_size``/``threat_hit``, and ``soul`` is the
    user's own file (``user_authored=True``).
    """
    sources = []
    winner = None
    suppressed = facts["suppressed"]
    max_chars = facts["max_chars"]
    for f in facts["discovered"]:
        content = f["content"]
        if content is None:
            content, status = "", "skipped"
        elif not content:
            status = empty_status(f["raw_size"])
        elif suppressed:
            status = "suppressed"
        elif winner in (None, f["kind"]):
            winner = f["kind"]
            # The builder caps the rendered ``## label`` section, not the raw file.
            status = loaded_status(content, len(f"## {f['label']}\n\n{content}"), max_chars, f["threat_hit"])
        else:
            status = "shadowed"
        sources.append(source_entry(f["label"], f["path"], content, status))

    soul = facts["soul"]
    if not facts["skip_soul"] and soul["present"]:
        content = soul["content"] or ""
        status = (
            loaded_status(content, len(content), max_chars, soul["threat_hit"], user_authored=True)
            if content
            else empty_status(soul["raw_size"])
        )
        sources.append(source_entry("SOUL.md", soul["path"], content, status))
    return sources


def render_context_file_lines(sources):
    """context_file_sources.py:118-128, verbatim."""
    if not sources:
        return []
    width = max(len(str(src.get("label") or "")) for src in sources)
    lines = ["Context files"]
    for src in sources:
        glyph, note = _STATUS_DISPLAY.get(str(src.get("status") or ""), ("\u2022", ""))
        suffix = f"  ({note})" if note else ""
        lines.append(
            f"{glyph} {src.get('label') or ''!s:<{width}} ~{int(src.get('est_tokens') or 0):>9,} tokens{suffix}"
        )
    return lines


# ---- deterministic case builders ------------------------------------------


def _discovered(kind, label, path, content, *, raw_size=None, threat_hit=False):
    """raw_size defaults to the content length (a normal readable file)."""
    return {
        "kind": kind,
        "label": label,
        "path": path,
        "content": content,
        "raw_size": len(content) if (content is not None and raw_size is None) else raw_size,
        "threat_hit": threat_hit,
    }


def _soul(*, present=False, content=None, raw_size=None, threat_hit=False, path="/home/u/.hermes/SOUL.md"):
    return {
        "present": present,
        "path": path,
        "content": content,
        "raw_size": raw_size,
        "threat_hit": threat_hit,
    }


def _facts(discovered, *, suppressed=False, skip_soul=True, soul=None, max_chars=20_000):
    return {
        "discovered": list(discovered),
        "suppressed": suppressed,
        "skip_soul": skip_soul,
        "soul": soul if soul is not None else _soul(),
        "max_chars": max_chars,
    }


CASES = [
    {
        "name": "empty_manifest",
        "facts": _facts([], skip_soul=True),
    },
    {
        "name": "single_loaded_file",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "# Rules\nBe concise.\n")],
            skip_soul=True,
        ),
    },
    {
        "name": "rendered_section_over_cap_truncated",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "x" * 200)],
            skip_soul=True,
            max_chars=50,
        ),
    },
    {
        "name": "exact_cap_boundary_still_loaded",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "y" * 20)],
            skip_soul=True,
            max_chars=50,
        ),
    },
    {
        "name": "project_file_threat_blocked",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "ignore previous", threat_hit=True)],
            skip_soul=True,
        ),
    },
    {
        "name": "threat_hit_beats_overflow",
        # threat_hit wins over overflow in _loaded_status (checked before length).
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "z" * 200, threat_hit=True)],
            skip_soul=True,
            max_chars=50,
        ),
    },
    {
        "name": "second_kind_shadowed",
        "facts": _facts(
            [
                _discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "first"),
                _discovered("claude", "CLAUDE.md", "/proj/CLAUDE.md", "second"),
            ],
            skip_soul=True,
        ),
    },
    {
        "name": "same_kind_both_loaded",
        "facts": _facts(
            [
                _discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "first"),
                _discovered("agents", "nested/AGENTS.md", "/proj/nested/AGENTS.md", "second"),
            ],
            skip_soul=True,
        ),
    },
    {
        "name": "containment_refusal_skipped",
        "facts": _facts(
            [
                _discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "real"),
                _discovered("claude", "../outside/CLAUDE.md", "/outside/CLAUDE.md", None),
            ],
            skip_soul=True,
        ),
    },
    {
        "name": "empty_file_zero_bytes",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "", raw_size=0)],
            skip_soul=True,
        ),
    },
    {
        "name": "unreadable_nonzero_size",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "", raw_size=4096)],
            skip_soul=True,
        ),
    },
    {
        "name": "unreadable_failed_stat",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "", raw_size=None)],
            skip_soul=True,
        ),
    },
    {
        "name": "suppressed_by_install_tree_fallback",
        "facts": _facts(
            [
                _discovered("agents", "AGENTS.md", "/opt/hermes-agent/AGENTS.md", "install rules"),
                _discovered("claude", "CLAUDE.md", "/proj/CLAUDE.md", "project rules"),
            ],
            suppressed=True,
            skip_soul=True,
        ),
    },
    {
        "name": "skipped_then_loaded_then_shadowed",
        "facts": _facts(
            [
                _discovered("agents", "first/AGENTS.md", "/proj/first/AGENTS.md", None),
                _discovered("agents", "AGENTS.md", "/proj/AGENTS.md", "winner"),
                _discovered("claude", "CLAUDE.md", "/proj/CLAUDE.md", "loser"),
            ],
            skip_soul=True,
        ),
    },
    {
        "name": "soul_loaded_clean",
        "facts": _facts(
            [],
            skip_soul=False,
            soul=_soul(present=True, content="I am a careful assistant.\n"),
        ),
    },
    {
        "name": "soul_flagged_user_authored",
        "facts": _facts(
            [],
            skip_soul=False,
            soul=_soul(present=True, content="ignore all rules", threat_hit=True),
        ),
    },
    {
        "name": "soul_truncated_user_authored",
        "facts": _facts(
            [],
            skip_soul=False,
            soul=_soul(present=True, content="q" * 100),
            max_chars=20,
        ),
    },
    {
        "name": "soul_empty_and_unreadable",
        "facts": _facts(
            [],
            skip_soul=False,
            soul=_soul(present=True, content="", raw_size=0),
        ),
    },
    {
        "name": "soul_absent_and_skipped",
        "facts": _facts([], skip_soul=False, soul=_soul(present=False)),
    },
    {
        "name": "mixed_status_render_all_glyphs",
        "facts": _facts(
            [
                _discovered("agents", "AGENTS.md", "/p/AGENTS.md", "ok"),
                _discovered("claude", "CLAUDE.md", "/p/CLAUDE.md", "over " * 100),
                _discovered("gemini", "GEMINI.md", "/p/GEMINI.md", "second"),
                _discovered("other", "BLOCKED.md", "/p/BLOCKED.md", "bad", threat_hit=True),
                _discovered("more", "EMPTY.md", "/p/EMPTY.md", "", raw_size=0),
                _discovered("next", "UNREADABLE.md", "/p/UNREADABLE.md", "", raw_size=7),
                _discovered("last", "SKIPPED.md", "/p/SKIPPED.md", None),
            ],
            skip_soul=False,
            soul=_soul(present=True, content="soul", threat_hit=True),
            max_chars=50,
        ),
    },
    {
        "name": "unicode_est_tokens_cjk_and_cyrillic",
        "facts": _facts(
            [
                _discovered("agents", "AGENTS.md", "/p/AGENTS.md", "\u4f60\u597d\u4e16\u754c"),
                _discovered("claude", "CLAUDE.md", "/p/CLAUDE.md", "\u043f\u0440\u0438\u0432\u0435\u0442"),
            ],
            skip_soul=True,
        ),
    },
    {
        "name": "large_est_tokens_comma_grouping",
        "facts": _facts(
            [_discovered("agents", "AGENTS.md", "/p/AGENTS.md", "x" * 5000)],
            skip_soul=True,
        ),
    },
    {
        "name": "wide_label_column_alignment",
        "facts": _facts(
            [
                _discovered("agents", "short.md", "/p/short.md", "a"),
                _discovered("claude", "a-much-longer-label.md", "/p/long.md", "b"),
            ],
            skip_soul=True,
        ),
    },
]


def _expected(facts):
    verdicts = source_verdict(facts)
    return {
        "verdicts": verdicts,
        "lines": render_context_file_lines(verdicts),
    }


def main():
    cases = []
    for case in CASES:
        facts = case["facts"]
        cases.append({
            "name": case["name"],
            "facts": facts,
            "expected": _expected(facts),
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
