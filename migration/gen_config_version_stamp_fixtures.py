"""Record deterministic F1 config-version-stamp PURE-helper cases from pinned Python.

Source of truth (every recorded answer comes from a real call into the pinned Python,
with all impure inputs injected — no filesystem, clock, network, real env or secrets):

* ``hermes_cli/config_version_stamp.py`` — ``_coerce_config_version``,
  ``read_config_version_stamp``, ``check_config_version``, ``newer_stamp_message``,
  ``note_first_stamp`` and ``stamp_missing_config``. The ``get_config_path``,
  ``config_exists``, ``read_config_doc``, ``_warn_config_parse_failure``,
  ``worker_config_snapshot``, ``LEFT_CORE``/``record_core_use``,
  ``adopt_agent_browser_env``, ``is_managed`` and ``atomic_config_write`` lookups are
  replaced by injected facts and in-memory recorders. No default value, path or host
  fact other than the injected ones reaches the fixture.
* ``hermes_cli/config.py::migrate_config`` (lines 1184-1220) — the version-stamp
  *disposition* decision (``has_explicit_version`` / ``floor_refused`` / ``newer`` /
  ``stamp_to``). There is NO named helper for this inline decision; the generator
  reproduces its exact expressions over injected facts and calls the real
  ``newer_stamp_message`` for the newer-build warning. The floor warning text is
  injected as a synthetic string because the real ``support_floor_message()``
  embeds a host-specific home path.

The Rust port is a pure decision layer: no filesystem, environment, clock, network
or logs. No secrets appear in the fixture.
"""

from __future__ import annotations

import copy
import json
from pathlib import Path, PurePosixPath
from types import SimpleNamespace
from unittest.mock import patch

import agent.safe_worker_policy as swp
import hermes_cli.config as cfg
import hermes_cli.config_backend as cb
import hermes_cli.config_migrations_browser as cbm
import hermes_cli.config_version_stamp as cvs
import hermes_cli.left_core_migration as lcm
from hermes_cli.config_defaults import DEFAULT_CONFIG

OUT = Path(__file__).resolve().parent / "fixtures" / "config_version_stamp.json"

FAKE_PATH = "/fake/home/config.yaml"
FAKE_HOME = "/fake/home"
FLOOR_MSG = "FLOOR_MESSAGE (injected)"


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def document(kind: str, value=None, error: str = "") -> dict:
    """Injected `read_config_doc` outcome."""
    return {"failed": kind == "parse_error", "error": error, "value": value}


def read_of(facts: dict) -> dict:
    """Call the real `read_config_version_stamp` with every impure lookup injected."""
    doc = facts["document"]
    path = PurePosixPath(facts["config_path"])
    if doc["failed"]:
        def reader(_path):
            raise ValueError(doc["error"])
    else:
        def reader(_path):
            return copy.deepcopy(doc["value"])

    with patch.object(cvs, "DEFAULT_CONFIG", {"_config_version": facts["latest_version"]}), \
         patch.object(cfg, "get_config_path", lambda: path), \
         patch.object(cfg, "_warn_config_parse_failure", lambda p, e: None), \
         patch.object(cb, "config_exists", lambda p: facts["config_exists"]), \
         patch.object(cb, "read_config_doc", reader):
        try:
            stamp, latest = cvs.read_config_version_stamp(
                raise_on_parse_error=facts["raise_on_parse_error"]
            )
            refusal = None
        except Exception as e:  # InvalidUserConfigError on strict refusal
            stamp, latest, refusal = None, None, str(e)
    fallback = (not facts["config_exists"]) or doc["failed"] or not isinstance(doc["value"], dict)
    return {
        "stamp": stamp,
        "latest": latest,
        "refusal": refusal,
        "reads_as_latest": refusal is None and fallback,
    }


def check_of(stamp, latest) -> list:
    with patch.object(cvs, "read_config_version_stamp", lambda **_kw: (stamp, latest)):
        return list(cvs.check_config_version())


def newer_of(stamp: int, latest: int) -> str:
    with patch.object(cvs, "DEFAULT_CONFIG", {"_config_version": latest}):
        return cvs.newer_stamp_message(stamp)


def first_of(on_disk, to_write, worker_frozen, left_versions, moves) -> dict:
    """Call the real `note_first_stamp` with its three impure lookups injected."""
    recorded: list[int] = []
    fake_left = [SimpleNamespace(left_at=version) for version in left_versions]
    with patch.object(swp, "worker_config_snapshot", lambda: object() if worker_frozen else None), \
         patch.object(lcm, "LEFT_CORE", fake_left), \
         patch.object(lcm, "record_core_use", lambda home, cfg_out, version: recorded.append(version)), \
         patch.object(cbm, "adopt_agent_browser_env", lambda home, cfg_out: list(moves)):
        result = cvs.note_first_stamp(PurePosixPath(FAKE_HOME), copy.deepcopy(on_disk), copy.deepcopy(to_write))
    return {"browser_moves": result, "core_versions": recorded}


def missing_of(config_exists, managed, moves, latest) -> dict:
    """Call the real `stamp_missing_config` with all fs/config lookups injected."""
    writes: list[dict] = []
    fake_path = SimpleNamespace(parent=SimpleNamespace(mkdir=lambda **_kw: None))
    with patch.object(cvs, "note_first_stamp", lambda home, on_disk, to_write: list(moves)), \
         patch.object(cvs, "DEFAULT_CONFIG", {"_config_version": latest}), \
         patch.object(cfg, "get_config_path", lambda: fake_path), \
         patch.object(cfg, "is_managed", lambda: managed), \
         patch.object(cfg, "_secure_file", lambda path: None), \
         patch.object(cfg, "atomic_config_write", lambda path, config: writes.append(copy.deepcopy(config))), \
         patch.object(cb, "config_exists", lambda path: config_exists):
        wrote = cvs.stamp_missing_config()
    return {"wrote": wrote, "config": writes[0] if writes else None}


def disposition_of(stamp, latest, floor, failed, newer_msg, floor_msg) -> dict:
    """Exact inline expressions of `config.py::migrate_config` lines 1185, 1203-1220."""
    has_explicit = stamp is not None
    current = 0 if stamp is None else stamp
    floor_refused = has_explicit and current < floor and current < latest
    newer = has_explicit and current > latest
    warning = None
    if floor_refused or newer:
        warning = newer_msg if newer else floor_msg
    stamp_to = latest if failed is None else (max(current, failed - 1) if has_explicit else None)
    return {
        "has_explicit_version": has_explicit,
        "floor_refused": floor_refused,
        "newer": newer,
        "warning": warning,
        "stamp_to": stamp_to,
    }


def verdict_of(facts: dict) -> dict:
    """Compose the real helpers over one injected fact bundle (no ladder failures)."""
    latest = facts["latest_version"]
    read = read_of(facts)
    stamp = read["stamp"]
    first = first_of({}, {"_config_version": latest}, facts["worker_frozen"],
                     facts["left_core_versions"], facts["first_stamp_browser_moves"])
    newer_msg = newer_of(stamp, latest) if stamp is not None and stamp > latest else None
    disp = disposition_of(stamp, latest, facts["support_floor"], facts["failed_step"],
                          newer_msg, facts["support_floor_message"])
    missing = missing_of(facts["config_exists"], facts["managed"], first["browser_moves"], latest)
    return {
        "stamp": stamp,
        "latest": latest,
        "current_version": 0 if stamp is None else stamp,
        "unversioned": stamp is None,
        "reads_as_latest": read["reads_as_latest"],
        "refusal": read["refusal"],
        "newer_message": newer_msg,
        "floor_refused": disp["floor_refused"],
        "newer": disp["newer"],
        "refusal_warning": disp["warning"],
        "stamp_to": disp["stamp_to"],
        "first_stamp_core_versions": first["core_versions"],
        "first_stamp_browser_moves": first["browser_moves"],
        "wrote_missing_stamp": missing["wrote"],
        "first_stamp_config": missing["config"],
    }


def main() -> None:
    cases: list[dict] = []
    latest = cvs._coerce_config_version(DEFAULT_CONFIG.get("_config_version", 1)) or 1

    # ── frozen constant: DEFAULT_CONFIG["_config_version"] coerced with `or 1` ────────────
    defaults = (latest, 0, "bogus")
    cases.append(case(
        "latest", default_values=list(defaults),
        expected=[cvs._coerce_config_version(value) or 1 for value in defaults],
    ))

    # ── _coerce_config_version over injected JSON-shaped values ───────────────────────────
    values = [53, "24", "  +7  ", "1_0", 24.9, -5, 0, True, False, None, "abc", [], {}]
    cases.append(case("coerce", values=values,
                      expected=[cvs._coerce_config_version(value) for value in values]))

    # ── read_config_version_stamp decision tree ───────────────────────────────────────────
    for label, facts in (
        ("no_file", dict(config_exists=False, document=document("parsed", None), raise_on_parse_error=True)),
        ("parse_error_tolerant", dict(config_exists=True, document=document("parse_error", error="bad: yaml"), raise_on_parse_error=False)),
        ("parse_error_strict", dict(config_exists=True, document=document("parse_error", error="bad: yaml"), raise_on_parse_error=True)),
        ("non_mapping_strict", dict(config_exists=True, document=document("parsed", "scalar"), raise_on_parse_error=True)),
        ("no_key", dict(config_exists=True, document=document("parsed", {"model": "x"}), raise_on_parse_error=True)),
        ("explicit_string", dict(config_exists=True, document=document("parsed", {"_config_version": " 24 "}), raise_on_parse_error=True)),
    ):
        full = {"config_path": FAKE_PATH, "latest_version": latest, **facts}
        cases.append(case("read_stamp", label=label, **full, expected=read_of(full)))

    # ── check_config_version composition ──────────────────────────────────────────────────
    cases.append(case("check_version", stamp=None, latest=latest, expected=check_of(None, latest)))
    cases.append(case("check_version", stamp=24, latest=latest, expected=check_of(24, latest)))

    # ── newer_stamp_message uses the real function (latest injected via DEFAULT_CONFIG) ────
    stamps = [52, 53, 54, 999]
    cases.append(case("newer_message", stamps=stamps, latest=latest,
                      expected=[newer_of(s, latest) for s in stamps]))

    # ── note_first_stamp pure core ─────────────────────────────────────────────────────────
    for label, on_disk, to_write, frozen, left, moves in (
        ("already_stamped", {"_config_version": 1}, {"model": "x"}, False, [52], ["m1"]),
        ("frozen_worker", {}, {"_config_version": latest}, True, [52], ["m1"]),
        ("first_stamp", {}, {"_config_version": latest}, False, [52, 12], ["m1", "m2"]),
    ):
        cases.append(case("note_first_stamp", label=label, on_disk=on_disk, to_write=to_write,
                          worker_frozen=frozen, left_core_versions=left,
                          provided_browser_moves=moves,
                          expected=first_of(on_disk, to_write, frozen, left, moves)))

    # ── stamp_missing_config decision core ─────────────────────────────────────────────────
    for label, exists, managed, moves in (
        ("managed", False, True, ["m1"]),
        ("no_browser_moves", False, False, []),
        ("first_stamp_written", False, False, ["m1"]),
    ):
        cases.append(case("stamp_missing_config", label=label, config_exists=exists, managed=managed,
                          first_stamp_browser_moves=moves, latest_version=latest,
                          expected=missing_of(exists, managed, moves, latest)))

    # ── migrate_config stamp disposition (inline decision, faithfully reproduced) ─────────
    for label, stamp, floor, failed in (
        ("unversioned", None, 12, None),
        ("below_floor", 8, 12, None),
        ("newer_build", 54, 12, None),
        ("migration_done", 40, 12, None),
        ("migration_failed", 40, 12, 46),
    ):
        newer_msg = newer_of(stamp, latest) if stamp is not None and stamp > latest else None
        cases.append(case("disposition", label=label, stamp=stamp, latest_version=latest,
                          support_floor=floor, failed_step=failed,
                          support_floor_message=FLOOR_MSG,
                          expected=disposition_of(stamp, latest, floor, failed, newer_msg, FLOOR_MSG)))

    # ── composed verdicts over injected fact bundles ───────────────────────────────────────
    base = dict(config_path=FAKE_PATH, latest_version=latest, support_floor=12,
                raise_on_parse_error=True, worker_frozen=False, left_core_versions=[52],
                managed=False, failed_step=None, support_floor_message=FLOOR_MSG)
    facts_a = dict(base, config_exists=True,
                   document=document("parsed", {"model": "x", "_config_version": 40}),
                   first_stamp_browser_moves=["m1"])
    facts_b = dict(base, config_exists=True,
                   document=document("parsed", {"model": "x"}),
                   first_stamp_browser_moves=[], failed_step=46, worker_frozen=True)
    for facts in (facts_a, facts_b):
        cases.append(case("stamp_verdict", **facts, expected=verdict_of(facts)))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
