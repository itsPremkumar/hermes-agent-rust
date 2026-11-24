"""Record deterministic F1 config-backups PURE-helper cases from pinned Python.

Source of truth: ``hermes_cli/config_backups.py`` — ``list_config_backups`` (filter /
sort), ``backup_config`` (destination naming, skip/dedup/retention/securing decisions)
and ``_sweep_legacy_siblings`` (legacy-name eligibility). ``load_newest_good_backup``
contributes the ``good``-backup discovery decision; its YAML parsing is out of scope.

The Python functions touch the filesystem, clock and config backend, so each case is
recorded in a fresh temp dir with the impure seams injected: ``supports_file_tooling``,
``time.strftime``, ``drop_other_access`` and ``config._secure_file`` are patched fakes.
Every fact written to the fixture is derived from that temp dir; the observed
``list_config_backups`` outputs and ``backup_config`` return value / kept files are
READ BACK FROM THE REAL FUNCTIONS, then cross-checked against the source-copied
decision expressions that the Rust port mirrors.

Cases that need a symlink fact (planted-link refusal, sweeping a symlinked legacy
file) are recorded on Windows-safe regular files with ``is_symlink`` injected in the
fact set, because creating real symlinks is not portable; the expected verdict is
then computed from the source condition and flagged in the case ``note``.

No real secrets, no user state: every config body is a harmless ``model: ...`` string.
"""

from __future__ import annotations

import fnmatch
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import hermes_cli.config as hc
import hermes_cli.config_backend as cbe
import hermes_cli.config_backups as cb

OUT = Path(__file__).resolve().parent / "fixtures" / "config_backups.json"
STAMP = "20260101-000000"


def snapshot(root: Path) -> list[dict]:
    """Deterministically list a directory's entries as injected backup facts."""
    out = []
    for path in sorted(root.iterdir(), key=lambda item: item.name):
        is_file = path.is_file()
        try:
            text = path.read_text(encoding="utf-8") if is_file else ""
        except OSError:
            text = ""
        out.append(
            {"name": path.name, "is_file": is_file, "is_symlink": path.is_symlink(), "text": text}
        )
    return out


def source_list(config_name: str, reason: str, entries: list[dict]) -> list[str]:
    """Source-copied decision of ``list_config_backups`` (lines 34-41)."""
    prefix = f"{config_name}.{reason}." if reason else f"{config_name}."
    return sorted(
        (e["name"] for e in entries if e["is_file"] and e["name"].startswith(prefix)),
        reverse=True,
    )


def source_legacy(name: str) -> bool:
    """Literal ``_LEGACY_SIBLING_GLOBS`` match (line 27)."""
    return any(
        fnmatch.fnmatchcase(name, pattern) for pattern in cb._LEGACY_SIBLING_GLOBS
    )


def record(
    case_id: str,
    *,
    config_name: str = "config.yaml",
    reason: str = "pre-setup",
    stamp: str = STAMP,
    keep: int = cb.DEFAULT_KEEP,
    file_tooling: bool = True,
    config_text: str | None = "model: a\n",
    backups: tuple[tuple[str, str], ...] = (),
    dirs: tuple[str, ...] = (),
    siblings: tuple[str, ...] = (),
    symlink_entries: tuple[str, ...] = (),
    dest_state: str = "none",
    note: str = "",
) -> dict:
    with TemporaryDirectory(prefix="hermes-backups-") as tmp:
        home = Path(tmp)
        cfg = home / config_name
        if config_text is not None:
            cfg.write_text(config_text, encoding="utf-8")
        root = cb.backups_dir(cfg)
        root.mkdir(parents=True, exist_ok=True)
        for name, text in backups:
            (root / name).write_text(text, encoding="utf-8")
        for name in dirs:
            (root / name).mkdir()
        for name in siblings:
            (home / name).write_text("old", encoding="utf-8")
        dest_name = f"{config_name}.{reason}.{stamp}"
        if dest_state == "file":
            (root / dest_name).write_text("planted", encoding="utf-8")

        # Snapshot the decision-time state BEFORE backup_config mutates the dir.
        entries = snapshot(root)
        sibling_entries = [
            {"name": p.name, "is_file": p.is_file(), "is_symlink": p.is_symlink(), "text": ""}
            for p in sorted(home.iterdir(), key=lambda item: item.name)
            if p.name != config_name
        ]

        # Real, impure calls with every external seam injected.
        real_listed = [p.name for p in cb.list_config_backups(cfg)]
        real_reason = [p.name for p in cb.list_config_backups(cfg, reason)]
        real_good = [p.name for p in cb.list_config_backups(cfg, "good")]
        with (
            patch.object(cbe, "supports_file_tooling", lambda: file_tooling),
            patch.object(cb.time, "strftime", lambda _fmt: stamp),
            patch.object(cbe, "drop_other_access", lambda _path: None),
            patch.object(hc, "_secure_file", lambda _path: None),
        ):
            real_result = cb.backup_config(cfg, reason, keep=keep)

        # Inject symlink facts (portable substitute for a real symlink-to-file).
        for entry in entries:
            if entry["name"] in symlink_entries:
                entry["is_symlink"] = True

        # Source-copied decisions, cross-checked against the real observations.
        listed = source_list(config_name, "", entries)
        listed_reason = source_list(config_name, reason, entries)
        assert listed == real_listed, (case_id, "listed", listed, real_listed)
        assert listed_reason == real_reason, (case_id, "listed_reason", listed_reason, real_reason)

        by_name = {entry["name"]: entry for entry in entries}
        config_size = 0 if config_text is None else len(config_text.encode("utf-8"))
        past_guard = file_tooling and config_text is not None and config_size > 0
        dest_exists = dest_state == "file" or any(entry["name"] == dest_name for entry in entries)
        dest_is_symlink = dest_state == "symlink"

        if not file_tooling:
            action = "SkipNoFileTooling"
        elif config_text is None or config_size == 0:
            action = "SkipMissingOrEmpty"
        elif listed_reason and by_name[listed_reason[0]]["text"] == (config_text or ""):
            action = "SkipDuplicate"
        elif dest_is_symlink or dest_exists:
            action = "SkipDestExists"
        else:
            action = "Create"

        # A symlink fact cannot be reproduced on a Windows-safe fs, so only assert
        # created/skipped parity against the real call for non-symlink-dest cases.
        if dest_state != "symlink":
            assert (action == "Create") == (real_result is not None), (
                case_id, "action", action, real_result
            )

        to_secure = (
            [name for name in real_listed if not by_name[name]["is_symlink"]] if past_guard else []
        )
        ordered = [dest_name, *real_reason]
        stale = ordered[keep:] if action == "Create" else []
        if action == "Create":
            kept_now = [p.name for p in cb.list_config_backups(cfg, reason)]
            assert set(kept_now) == set(ordered) - set(stale), (case_id, "retention", kept_now, stale)

        newest_good = real_good[0] if real_good else None
        legacy = [
            entry["name"]
            for entry in sibling_entries
            if entry["is_file"] and not entry["is_symlink"] and source_legacy(entry["name"])
        ]

        facts = {
            "config_name": config_name,
            "reason": reason,
            "stamp": stamp,
            "keep": keep,
            "file_tooling": file_tooling,
            "config_is_file": config_text is not None,
            "config_size": config_size,
            "config_text": config_text or "",
            "entries": entries,
            "dest_exists": dest_exists,
            "dest_is_symlink": dest_is_symlink,
            "siblings": sibling_entries,
        }
        expected = {
            "listed": listed,
            "listed_reason": listed_reason,
            "dest_name": dest_name,
            "action": action,
            "to_secure": to_secure,
            "stale_to_delete": stale,
            "newest_good": newest_good,
            "legacy_to_sweep": legacy,
        }
        return {"kind": "backup_facts", "id": case_id, "facts": facts, "expected": expected, "note": note}


def main() -> None:
    cases: list[dict] = []

    # ── discovery / naming (list_config_backups filter + sort, dest f-string) ────────────
    plain = (
        ("config.yaml.pre-setup.20260101-000000", "model: a\n"),
        ("config.yaml.good.20251231-235959", "model: good\n"),
        ("config.yaml.bak.123", "model: legacy\n"),
    )
    cases.append(record(
        "list_all", backups=plain, dirs=("config.yaml.not-a-file",),
        note="list_config_backups lines 34-41: files only, name descending; dir excluded",
    ))
    cases.append(record(
        "list_reason", backups=plain, reason="pre-setup", note="reason filter keeps one backup",
    ))
    cases.append(record(
        "list_good", backups=plain, reason="good", note="good reason + newest_good discovery",
    ))
    cases.append(record(
        "list_empty", note="empty backups dir → no listed backups",
    ))
    cases.append(record(
        "list_empty_reason", backups=plain, reason="", note="if reason: empty string → no reason filter",
    ))
    cases.append(record(
        "list_custom_name", config_name="config-dev.yaml",
        backups=(("config-dev.yaml.pre-setup.20260101-000000", "model: x\n"),
                 ("config.yaml.pre-setup.20260101-000000", "model: other\n")),
        note="filter is anchored on config_path.name",
    ))
    cases.append(record(
        "dest_naming_pre_setup", note="backup_config line 72 f-string; stamp injected",
    ))
    cases.append(record(
        "dest_naming_good", reason="good", stamp="20261124-093000",
        note="destination embeds reason and injected strftime output",
    ))
    cases.append(record(
        "dest_naming_dotted", reason="pre-migrate-xai", note="dotted reason preserved verbatim",
    ))

    # ── backup_config eligibility / dedup gates ───────────────────────────────────────────
    cases.append(record("create_fresh", note="no existing backup → Create"))
    cases.append(record(
        "create_other_reason_only",
        backups=(("config.yaml.good.20260101-000001", "model: different\n"),),
        note="dedup compares only the newest same-reason backup",
    ))
    cases.append(record(
        "dedup_identical",
        backups=(("config.yaml.pre-setup.20260101-000001", "model: a\n"),),
        note="identical newest same-reason bytes → SkipDuplicate",
    ))
    cases.append(record(
        "same_size_edit", config_text="model: b\n",
        backups=(("config.yaml.pre-setup.20260101-000001", "model: a\n"),),
        note="byte compare, not (size, mtime) signature → Create",
    ))
    cases.append(record("skip_missing", config_text=None, note="config file absent → SkipMissingOrEmpty"))
    cases.append(record("skip_empty", config_text="", note="zero-byte config → SkipMissingOrEmpty"))
    cases.append(record("skip_no_file_tooling", file_tooling=False, note="no file tooling → SkipNoFileTooling"))
    cases.append(record(
        "dest_exists_file", dest_state="file", note="planted destination file → SkipDestExists",
    ))
    cases.append(record(
        "dest_is_symlink", dest_state="symlink",
        note="planted destination symlink → SkipDestExists (fact injected; no real symlink on Windows)",
    ))

    # ── retention / securing / legacy sweep ───────────────────────────────────────────────
    three = (
        ("config.yaml.pre-setup.20260101-000001", "model: 1\n"),
        ("config.yaml.pre-setup.20260101-000002", "model: 2\n"),
        ("config.yaml.pre-setup.20260101-000003", "model: 3\n"),
    )
    cases.append(record("retention_keep2", backups=three, keep=2, note="[dest, *existing][keep:] retention"))
    cases.append(record("retention_keep0", backups=three, keep=0, note="keep=0 deletes every pre-existing copy"))
    cases.append(record("retention_keep10", backups=three, keep=10, note="keep above count deletes nothing"))
    cases.append(record(
        "secure_skips_symlink",
        backups=(("config.yaml.pre-setup.20260101-000001", "model: old\n"),),
        symlink_entries=("config.yaml.pre-setup.20260101-000001",),
        note="step 4 secures only non-symlink backups (is_symlink injected)",
    ))
    cases.append(record(
        "newest_good_multi",
        backups=(("config.yaml.good.20260101-000001", "model: g1\n"),
                 ("config.yaml.good.20251231-000000", "model: g0\n"),
                 ("config.yaml.pre-setup.20260102-000000", "model: p\n")),
        note="load_newest_good_backup picks the newest good copy only",
    ))
    cases.append(record(
        "legacy_sweep_mixed",
        siblings=("config.yaml.bak.1778718391", "config.yaml.corrupt.20260729-093706.bak",
                  "config.yaml.bak-pre-migrate-xai-20260515-120000", "config.yaml.bak-my-note",
                  "README.md"),
        note="only the three literal legacy globs are swept; hand-named copies stay",
    ))

    assert 15 <= len(cases) <= 25, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
