"""Record deterministic F1 config-read-errors PURE-helper cases from pinned Python.

Source of truth (every expected value comes from a REAL call into
``hermes_cli/config_read_errors.py``; every side-effecting seam is injected):

* ``_yaml_error_location`` — ``"line N"`` from a PyYAML problem/context mark.
  Marks on the injected fake exceptions carry only a ``line`` attribute.
* ``_yaml_error_details`` — the PyYAML ``problem``, else ``str(exc)``, collapsed
  to one whitespace-normalized line.
* ``_read_error_fix`` — permission fix vs. retry hint.
* ``format_config_parse_failure`` — user copy, OSError vs. formatting-error branch
  and fallback wording.
* ``_refuse_overwrite`` — fail-closed write-refusal message.
* ``_refuse_failed_read`` — OSError / ``SystemExit`` / bad-YAML refusal decision.
  ``_backups_dir_display`` (which reads the home) is patched to an injected path;
  ``ConfigBackendUnavailable`` is a ``SystemExit`` and is handled by its own branch.
* The composed verdict collects the real calls above; the refusal *label* mirrors
  the ``isinstance`` ladder of ``_refuse_failed_read`` (the message is the real
  ``RuntimeError`` text).

No filesystem, environment, clock, network, logger or real secret is touched.
Paths are synthetic injected strings passed straight to the helpers (they only
interpolate ``config_path``), so the fixture is platform-independent.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

from hermes_cli import config_read_errors as cr

OUT = Path(__file__).resolve().parent / "fixtures" / "config_read_errors.json"

PATH = "/INJECTED/home/.hermes/config.yaml"
BACKUPS = "/INJECTED/home/backups/config"


class Mark:
    """A truthy PyYAML-style mark, optionally carrying ``line``."""

    def __init__(self, line: int | None = None) -> None:
        if line is not None:
            self.line = line


class _WithMarks(Exception):
    def __init__(
        self,
        message: str = "",
        *,
        problem: str | None = None,
        problem_mark: object = None,
        context_mark: object = None,
    ) -> None:
        super().__init__(message)
        if problem is not None:
            self.problem = problem
        if problem_mark is not None:
            self.problem_mark = problem_mark
        if context_mark is not None:
            self.context_mark = context_mark


class ParseError(_WithMarks):
    """Stand-in for a PyYAML ``YAMLError`` (neither OSError nor SystemExit)."""


class BackendUnavailable(SystemExit):
    """Stand-in for ``ConfigBackendUnavailable`` (a SystemExit)."""

    def __init__(self, code: object) -> None:
        super().__init__(code)


def kind_of(exc: BaseException) -> str:
    """The classification the Rust port carries as ``ReadErrorKind``."""
    if isinstance(exc, PermissionError):
        return "PermissionError"
    if isinstance(exc, OSError):
        return "OSError"
    if isinstance(exc, SystemExit):
        return "SystemExit"
    return "ParseError"


def mark_facts(mark: object) -> dict:
    """The observable part of a mark: Python's truthy ``or`` operand + ``line``."""
    present = bool(mark)
    line = getattr(mark, "line", None) if present else None
    return {
        "present": present,
        "line": line if isinstance(line, int) and not isinstance(line, bool) else None,
    }


def facts_for(exc: BaseException, *, fallback: str = "defaults", failed_read: bool = False) -> dict:
    problem = getattr(exc, "problem", None)
    return {
        "config_path": PATH,
        "fallback": fallback,
        "error_kind": kind_of(exc),
        "message": str(exc),
        "problem": str(problem) if problem else None,
        "problem_mark": mark_facts(getattr(exc, "problem_mark", None)),
        "context_mark": mark_facts(getattr(exc, "context_mark", None)),
        "system_exit_code": str(exc.code) if isinstance(exc, SystemExit) else "",
        "backups_display": BACKUPS,
        "failed_read": failed_read,
    }


def case(kind: str, exc: BaseException, expected, **options) -> dict:
    return {
        "kind": kind,
        "facts": facts_for(exc, **{k: v for k, v in options.items() if k in ("fallback", "failed_read")}),
        "expected": expected,
        **{k: v for k, v in options.items() if k not in ("fallback", "failed_read")},
    }


def refusal_of(exc: BaseException, *, failed_read: bool = True) -> dict:
    """Run the real ``_refuse_failed_read`` with its home read injected."""
    if not failed_read:
        assert cr._refuse_failed_read(PATH, {}) is None
        return {"kind": "None", "message": ""}
    with patch.object(cr, "_backups_dir_display", lambda: BACKUPS):
        try:
            cr._refuse_failed_read(PATH, cr.FailedConfigRead({}, error=exc))
        except RuntimeError as err:
            message = str(err)
        else:
            message = ""
    if isinstance(exc, OSError):
        label = "ReadError"
    elif isinstance(exc, SystemExit):
        label = "BackendUnavailable"
    else:
        label = "FormattingError"
    return {"kind": label, "message": message}


def verdict_of(exc: BaseException, *, fallback: str, failed_read: bool) -> dict:
    return {
        "location": cr._yaml_error_location(exc),
        "details": cr._yaml_error_details(exc),
        "fix": cr._read_error_fix(exc) if isinstance(exc, OSError) else "",
        "parse_failure_message": cr.format_config_parse_failure(PATH, exc, fallback=fallback),
        "refusal": refusal_of(exc, failed_read=failed_read),
    }


def main() -> None:
    cases: list[dict] = []

    # ── _yaml_error_location (4) ────────────────────────────────────────────────────────────
    for exc in (
        ParseError("bad mapping", problem_mark=Mark(11)),
        ParseError("bad mapping", problem_mark=0, context_mark=Mark(4)),  # falsy mark → context
        ParseError("bad mapping", problem_mark=Mark(), context_mark=Mark(7)),  # truthy mark, no line
        ParseError("bad mapping"),  # no marks
    ):
        cases.append(case("yaml_error_location", exc, cr._yaml_error_location(exc)))

    # ── _yaml_error_details (3) ─────────────────────────────────────────────────────────────
    for exc in (
        ParseError(
            'while parsing a block mapping\n  in "x", line 1, column 1',
            problem="expected <block end>, but found '?'",
        ),
        ParseError("  line one\n\tline two  "),
        ParseError("ignored text", problem=""),
    ):
        cases.append(case("yaml_error_details", exc, cr._yaml_error_details(exc)))

    # ── _read_error_fix (2) ─────────────────────────────────────────────────────────────────
    for exc in (
        PermissionError(13, "Permission denied"),
        OSError(24, "Too many open files"),
    ):
        cases.append(case("read_error_fix", exc, cr._read_error_fix(exc)))

    # ── format_config_parse_failure (5) ─────────────────────────────────────────────────────
    for exc, fallback in (
        (ParseError("bad yaml", problem_mark=Mark(11)), "defaults"),
        (ParseError("bad yaml"), "last-known-good"),
        (ParseError("bad yaml", problem_mark=Mark(2)), "unrecognized"),
        (PermissionError(13, "Permission denied"), "refuse-write"),
        (OSError(24, "Too many open files"), "last-known-good-backup"),
    ):
        cases.append(case(
            "format_config_parse_failure",
            exc,
            cr.format_config_parse_failure(PATH, exc, fallback=fallback),
            fallback=fallback,
        ))

    # ── _refuse_overwrite (2) ───────────────────────────────────────────────────────────────
    yaml_fix = cr._FIX_YAML.format(backups=BACKUPS)
    for exc, reason, fix in (
        (
            ParseError("bad yaml", problem_mark=Mark(11)),
            "has a formatting error",
            yaml_fix,
        ),
        (PermissionError(13, "Permission denied"), "could not be read", cr._FIX_PERMS),
    ):
        cases.append(case(
            "refuse_overwrite",
            exc,
            str(cr._refuse_overwrite(PATH, reason, exc, fix)),
            reason=reason,
            fix=fix,
        ))

    # ── _refuse_failed_read (5) ─────────────────────────────────────────────────────────────
    for exc, failed_read in (
        (ParseError("bad yaml"), False),
        (PermissionError(13, "Permission denied"), True),
        (OSError(24, "Too many open files"), True),
        (BackendUnavailable(7), True),
        (ParseError("bad yaml", problem="expected <block end>", problem_mark=Mark(3)), True),
    ):
        cases.append(case(
            "refuse_failed_read",
            exc,
            refusal_of(exc, failed_read=failed_read),
            failed_read=failed_read,
        ))

    # ── composed verdict (3) ────────────────────────────────────────────────────────────────
    for exc, fallback, failed_read in (
        (PermissionError(13, "Permission denied"), "refuse-write", True),
        (ParseError("bad yaml", problem="expected <block end>", problem_mark=Mark(8)),
         "last-known-good", True),
        (BackendUnavailable("backend offline"), "defaults", False),
    ):
        cases.append(case(
            "read_error_verdict",
            exc,
            verdict_of(exc, fallback=fallback, failed_read=failed_read),
            fallback=fallback,
            failed_read=failed_read,
        ))

    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
