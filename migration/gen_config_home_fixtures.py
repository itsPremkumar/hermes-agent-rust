"""Record deterministic F1 config-home PURE-helper cases from pinned Python.

Source of truth (every expected value comes from a REAL call into
``hermes_cli/config_home.py``; all side-effecting seams are injected fakes — no real
filesystem writes, process env, clock, network or secrets):

* ``_directory_links`` — ordered symlink components (root -> leaf) of a path. Its
  only impure primitive, ``Path.is_symlink``, is replaced by an injected fact set.
* ``_operator_owned_links`` — which of those links make the operator the permission
  owner of ``home``. Already pure: equality/ancestry on injected path objects only.
* ``_ensure_directory`` — the two pure validation gates inside that impure writer:
  the unavailable-mount/link refusal and the ``secure and not operator_owned``
  decision. ``Path.is_dir``, ``make_user_dir`` and ``hermes_cli.config._secure_dir``
  are injected fakes; the recorded outcome is whether each seam fired.
* ``initialize_home`` — the managed/unmanaged skeleton derivation (required
  subdirs, create/secure flags, the extra ``logs/curator`` dir, the umask 0o007
  decision, the SOUL.md ensure). Every fs seam and ``is_managed`` are injected.
* ``config_load_issue`` — the exception -> ConfigIssue classification
  (``isinstance(exc, (HomeInitializationError, OSError))``), driven by real
  exception instances with INJECTED-* placeholder messages.

Paths are stored canonically with ``/`` separators so the fixture is
platform-independent; both the facts and the recorded results are canonicalized.

HX001: no hardcoded ``~/.hermes`` — every home/path in this fixture is an injected
synthetic path string (``/hermes/home``), never a real user home.
"""

from __future__ import annotations

import json
import re
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config as hc
import hermes_cli.config_home as ch

OUT = Path(__file__).resolve().parent / "fixtures" / "config_home.json"


def canon(path) -> str:
    """Canonical, platform-independent spelling of a path for the fixture."""
    return str(path).replace("\\", "/")


def case(kind: str, expected, **facts) -> dict:
    return {"kind": kind, **facts, "expected": expected}


def canon_set(paths) -> list[str]:
    return sorted({canon(Path(p)) for p in paths})


@contextmanager
def injected_fs(symlinks=(), dirs=()):
    """Replace the only fs predicates config_home's pure cores consult."""
    syms = {canon(Path(p)) for p in symlinks}
    available = {canon(Path(p)) for p in dirs}

    def fake_is_symlink(self) -> bool:
        return canon(self) in syms

    def fake_is_dir(self) -> bool:
        return canon(self) in available

    def fake_readlink(self) -> str:
        return "INJECTED-LINK-TARGET"

    with (
        patch.object(Path, "is_symlink", fake_is_symlink),
        patch.object(Path, "is_dir", fake_is_dir),
        patch.object(Path, "readlink", fake_readlink),
    ):
        yield


@contextmanager
def injected_ensure(symlinks=(), dirs=()):
    """Run the real ``_ensure_directory`` with its two write seams faked."""
    created: list[str] = []
    secured: list[str] = []
    with (
        injected_fs(symlinks, dirs),
        patch.object(ch, "make_user_dir", lambda path, **kw: created.append(canon(path))),
        patch.object(hc, "_secure_dir", lambda path: secured.append(canon(path))),
    ):
        yield created, secured


def directory_links_case(path: str, symlinks) -> dict:
    with injected_fs(symlinks):
        expected = [canon(link) for link in ch._directory_links(Path(path))]
    return case("directory_links", expected, path=path, symlinks=canon_set(symlinks))


def operator_case(home: str, links) -> dict:
    links = canon_set(links)
    expected = [
        canon(link) for link in ch._operator_owned_links([Path(x) for x in links], Path(home))
    ]
    return case("operator_owned_links", expected, home=home, links=links)


def ensure_case(path: str, home: str, symlinks, dirs, *, create: bool, secure: bool) -> dict:
    with injected_ensure(symlinks, dirs) as (created, secured):
        links = [canon(link) for link in ch._directory_links(Path(path))]
        owned = [
            canon(link)
            for link in ch._operator_owned_links([Path(x) for x in links], Path(home))
        ]
        try:
            ch._ensure_directory(Path(path), create=create, secure=secure, home=Path(home))
            error = None
        except ch.HomeInitializationError as exc:
            error = str(exc)

    unavailable = None
    missing = False
    failure = ""
    if error is not None:
        match = re.search(r"Directory link is unavailable: ([^.]+)\.", error)
        if match:
            failure = "unavailable_link"
            unavailable = canon(match.group(1))
        elif "Required directory does not exist" in error:
            failure = "missing_required_dir"
            missing = True

    expected = {
        "links": links,
        "operator_owned_links": owned,
        "unavailable_link": unavailable,
        "would_secure": bool(secured),
        "would_create": bool(created),
        "missing_required_dir": missing,
        "failed": error is not None,
        "failure": failure,
    }
    return case(
        "ensure_directory_verdict",
        expected,
        path=path,
        home=home,
        symlinks=canon_set(symlinks),
        available_dirs=canon_set(dirs),
        create=create,
        secure=secure,
    )


def issue_case(kind: str, message: str = "INJECTED-FAILURE") -> dict:
    exc = ch.HomeInitializationError(message) if kind == "HomeInitializationError" else {
        "OSError": OSError,
        "FileNotFoundError": FileNotFoundError,
        "PermissionError": PermissionError,
        "ValueError": ValueError,
        "RuntimeError": RuntimeError,
    }[kind](message)
    result = ch.config_load_issue(exc)
    expected = {
        "severity": result.severity,
        "message": result.message,
        "hint": result.hint,
        "is_storage": isinstance(exc, (ch.HomeInitializationError, OSError)),
    }
    return case(
        "config_load_issue",
        expected,
        exception_kind=kind,
        exception_message=message,
    )


def home_case(managed: bool, subdirs, exc_kind: str, exc_message: str) -> dict:
    calls: list[tuple[str, bool, bool]] = []
    masks: list[int] = []
    souls: list[str] = []

    def fake_ensure(path, *, create, secure, home):
        calls.append((canon(path), create, secure))

    def fake_umask(mask: int) -> int:
        masks.append(mask)
        return 0o022

    with (
        patch.object(ch, "_ensure_directory", fake_ensure),
        patch.object(hc, "is_managed", lambda: managed),
        patch.object(hc, "_ensure_default_soul_md", lambda home: souls.append(canon(home))),
        patch.object(ch.os, "umask", fake_umask),
        patch.object(Path, "resolve", lambda self: self),
    ):
        ensured: set[str] = set()
        ch.initialize_home(Path("/hermes/home"), tuple(subdirs), ensured)

    home_path = "/hermes/home"
    required = [canon(Path(p).relative_to(Path(home_path))) for p, _, _ in calls[1:]
                if not canon(Path(p)).startswith(home_path + "/logs/curator")]
    curator = [c for c in calls if canon(Path(c[0])).endswith("/logs/curator")]
    issue_result = issue_case(exc_kind, exc_message)["expected"]
    expected = {
        "required_subdirs": required,
        "managed": managed,
        "home_create": calls[0][1],
        "home_secure": calls[0][2],
        "subdir_create": calls[1][1] if len(calls) > 1 else False,
        "subdir_secure": calls[1][2] if len(calls) > 1 else False,
        "curator_created": bool(curator and curator[0][1]),
        "curator_secured": bool(curator and curator[0][2]),
        "umask_0007_set": 0o007 in masks,
        "ensures_default_soul_md": bool(souls),
        "issue": issue_result,
    }
    return case(
        "home_verdict",
        expected,
        subdirs=list(subdirs),
        managed=managed,
        exception_kind=exc_kind,
        exception_message=exc_message,
    )


def main() -> None:
    cases: list[dict] = []

    # _directory_links: root -> leaf order, only injected symlink components.
    cases.append(directory_links_case("/hermes/home/logs", ["/hermes/home"]))
    cases.append(directory_links_case(
        "/private/tmp/hermes/home/logs", ["/private", "/private/tmp"]
    ))
    cases.append(directory_links_case(
        "/hermes/home/logs", ["/hermes/home", "/hermes/home/logs"]
    ))
    cases.append(directory_links_case("/hermes/home", []))
    cases.append(directory_links_case("home/logs", ["home"]))

    # _operator_owned_links: link == home or home is a proper ancestor.
    cases.append(operator_case("/hermes/home", ["/hermes/home"]))
    cases.append(operator_case("/hermes/home", [
        "/hermes/home/logs", "/hermes/home/sessions", "/hermes",
    ]))
    cases.append(operator_case("/hermes/home", [
        "/tmp", "/var", "/private/tmp", "/hermes/home/logs/curator",
    ]))
    cases.append(operator_case("/hermes/home", []))

    # _ensure_directory: fail-closed on an unavailable link, then create/secure gates.
    cases.append(ensure_case(
        "/hermes/home/logs", "/hermes/home", ["/hermes/home"],
        ["/hermes/home/logs"], create=True, secure=True,
    ))
    # An aliased parent ABOVE the home (/tmp -> /private/tmp) is not operator-owned:
    # the real helper still calls _secure_dir when no link under home is a symlink.
    cases.append(ensure_case(
        "/private/tmp/hermes/home/logs", "/private/tmp/hermes/home", ["/private/tmp"],
        ["/private/tmp", "/private/tmp/hermes/home/logs"], create=True, secure=True,
    ))
    cases.append(ensure_case(
        "/hermes/home/logs", "/hermes/home", [], ["/hermes/home/logs"],
        create=False, secure=True,
    ))
    cases.append(ensure_case(
        "/hermes/home/logs", "/hermes/home", [], [], create=False, secure=True,
    ))

    # config_load_issue: isinstance(HomeInitializationError, OSError) classification.
    cases.append(issue_case("HomeInitializationError", "INJECTED-STORAGE-ERROR"))
    cases.append(issue_case("OSError", "INJECTED-OS-ERROR"))
    cases.append(issue_case("FileNotFoundError", "INJECTED-MOUNT-ERROR"))
    cases.append(issue_case("ValueError", "INJECTED-VALUE-ERROR"))
    cases.append(issue_case("RuntimeError", "INJECTED-RUNTIME-ERROR"))

    # home_verdict: composed initialize_home skeleton + issue classification.
    cases.append(home_case(True, ("custom",), "OSError", "INJECTED-OS-ERROR"))
    cases.append(home_case(False, ("cron", "sessions"), "ValueError", "INJECTED-VALUE-ERROR"))
    cases.append(home_case(True, (), "HomeInitializationError", "INJECTED-STORAGE-ERROR"))
    cases.append(home_case(False, ("logs", "memories"), "FileNotFoundError", "INJECTED-MOUNT"))
    cases.append(home_case(False, ("cron",), "RuntimeError", "INJECTED-RUNTIME-ERROR"))
    cases.append(home_case(True, ("sessions", "custom"), "PermissionError", "INJECTED-PERM"))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
