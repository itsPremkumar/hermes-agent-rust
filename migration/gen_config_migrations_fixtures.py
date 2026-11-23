"""Record deterministic F1 config-migration PURE-helper cases from pinned Python.

Source of truth (every recorded answer comes from a real call into the pinned Python,
with all impure inputs injected — no filesystem, clock, network, real env or secrets):

* ``hermes_cli/config_migrations.py`` — ``MIGRATIONS``, ``LEGACY_KEY_STEPS``,
  ``STAMP_INDEPENDENT_STEPS``, ``SUPPORT_FLOOR_VERSION``, ``_lower_is``,
  ``_rewrite_stale_default`` (match), ``_rewrite_stale_defaults`` (due rows),
  ``run_migrations`` (version gate / stop-on-failure ladder), and the decision cores of
  steps 29, 33, 39 and 46 (invoked with an injected config and a captured write sink).
* ``hermes_cli/config_migrations_browser.py`` — ``_config_decided``,
  ``_backend_removed_note``, ``_browser_value_from_env`` and ``move_agent_browser_env``.
  ``_agent_browser_env`` (dotenv/process reads), ``_inside_pm_store`` (filesystem) and
  ``os.path`` are replaced by injected facts; a small fake ``os`` namespace makes the
  path answers deterministic on any host.

Log-only messages, ``quiet`` printing and the actual persistence step are not part of
the returned decisions and are not recorded. No secrets appear in the fixture: the
injected AGENT_BROWSER_* values are synthetic paths/toggles only.
"""

from __future__ import annotations

import copy
import json
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config_migrations as cm
import hermes_cli.config_migrations_browser as cb

OUT = Path(__file__).resolve().parent / "fixtures" / "config_migrations.json"

# Deterministic stand-ins for the host-dependent path answers `_browser_value_from_env`
# asks os.path about. The Rust port receives the same three facts explicitly.
FAKE_HOME = "/home/tester"
FAKE_CWD = "/work/hermes"
PM_STORE_PATHS = ("/opt/pm/store/chromium",)
PATH_FACTS = {"home": FAKE_HOME, "cwd": FAKE_CWD, "pm_store_paths": list(PM_STORE_PATHS)}
BROWSER_KEYS = tuple(key for _name, key in cb._AGENT_BROWSER_ENV_KEYS)


class _FakePath:
    @staticmethod
    def isabs(value: str) -> bool:
        return value.startswith(("/", "\\")) or (len(value) > 1 and value[1] == ":")

    @staticmethod
    def expanduser(value: str) -> str:
        if value == "~":
            return FAKE_HOME
        if value.startswith("~/"):
            return FAKE_HOME + "/" + value[2:]
        return value

    @staticmethod
    def abspath(value: str) -> str:
        if _FakePath.isabs(value):
            return value
        return FAKE_CWD.rstrip("/\\") + "/" + value


class _FakeOs:
    path = _FakePath


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def due_of(current: int, unversioned: bool) -> list[int]:
    """The two exact gates of `run_migrations` (lines 978-979), over pinned constants."""
    return [
        v
        for v, _fn in cm.MIGRATIONS
        if (current < v or v in cm.STAMP_INDEPENDENT_STEPS)
        and (v in cm.LEGACY_KEY_STEPS or not unversioned)
    ]


def ladder_of(current: int, unversioned: bool, failures: dict[int, str], stop: bool) -> dict:
    """Call the real `run_migrations` with every step replaced by a pure recorder.

    The recorder raises the injected exception text for a failing version; warnings,
    ``failed_step`` and ``failed_warning`` therefore come from the real function.
    """
    executed: list[int] = []

    def make_step(version: int):
        def step(results: dict, quiet: bool) -> None:
            executed.append(version)
            if version in failures:
                raise ValueError(failures[version])

        return step

    patched = tuple((v, make_step(v)) for v, _fn in cm.MIGRATIONS)
    results: dict = {"config_added": [], "warnings": []}
    with patch.object(cm, "MIGRATIONS", patched):
        failed = cm.run_migrations(
            current, results, True, unversioned=unversioned, stop_at_failure=stop
        )
    return {
        "due_steps": due_of(current, unversioned),
        "executed_steps": executed,
        "failed_step": failed,
        "failed_warning": results.get("failed_warning"),
    }


def step_of(step, config: dict) -> dict:
    """Run a real config step against an injected config; capture every write in memory."""
    captured: dict = {}
    results: dict = {"config_added": [], "warnings": []}
    with patch.object(cm, "read_raw_config", lambda: copy.deepcopy(config)), patch.object(
        cm, "_persist_migration", lambda written: captured.update(copy.deepcopy(written))
    ):
        step(results, True)
    return {"written": captured, "added": results["config_added"]}


def write_approval_of(config: dict) -> dict:
    written = step_of(cm._migrate_to_29, config)["written"]
    return {
        name: written[name]["write_approval"]
        for name in ("memory", "skills")
        if name in written and "write_approval" in written[name]
    }


def folded_async_of(config: dict) -> int | None:
    """The raised cap only when the real v33 step actually wrote one (its config_added note)."""
    added = step_of(cm._migrate_to_33, config)["added"]
    for message in added:
        if "folded from deprecated max_async_children" in message:
            return int(message.split("delegation.max_concurrent_children=", 1)[1].split(" ", 1)[0])
    return None


def cleaned_toolsets_of(config: dict) -> dict:
    """Only the sections the real v39 step changed (it writes whole mappings)."""
    written = step_of(cm._migrate_to_39, config)["written"]
    return {
        key: written[key]
        for key in ("platform_toolsets", "known_builtin_toolsets")
        if key in written and written[key] != config.get(key)
    }


def disabled_mcp_of(config: dict) -> list[str]:
    before = config.get("mcp_servers")
    if not isinstance(before, dict):
        return []
    written = step_of(cm._migrate_to_46, config)["written"]
    after = written.get("mcp_servers", {})
    return sorted(
        name
        for name, entry in before.items()
        if isinstance(entry, dict)
        and "disabled" in entry
        and isinstance(after.get(name), dict)
        and after[name].get("enabled") is False
        and "disabled" not in after[name]
    )


def browser_of(browser: dict, env: dict[str, str], paths: dict | None = None) -> dict:
    """Pure core of `move_agent_browser_env` with all three impure lookups injected."""
    facts = paths or PATH_FACTS
    with patch.object(cb, "os", _FakeOs), patch.object(
        cb, "_inside_pm_store", lambda value: value in facts["pm_store_paths"]
    ), patch.object(cb, "_agent_browser_env", lambda home: env):
        moved_browser = copy.deepcopy(browser)
        moved, pinned = cb.move_agent_browser_env(Path("."), moved_browser)
    return {"browser": moved_browser, "moved": moved, "pinned": pinned}


def browser_decided_of(browser: dict) -> dict:
    return {key: cb._config_decided(key, browser.get(key)) for key in BROWSER_KEYS}


def backend_note_of(browser: dict) -> str | None:
    if "backend" not in browser:
        return None
    return cb._backend_removed_note(browser["backend"])


def verdict_of(facts: dict) -> dict:
    """Compose every pure decision over one injected fact bundle (no ladder failures)."""
    current = facts["current_version"]
    unversioned = facts["unversioned"]
    config = facts["config"]
    browser = config.get("browser") if isinstance(config.get("browser"), dict) else {}
    ladder = ladder_of(current, unversioned, {}, True)
    moved = browser_of(browser, facts["agent_browser_env"], facts.get("paths"))
    return {
        "due_steps": ladder["due_steps"],
        "executed_steps": ladder["executed_steps"],
        "failed_step": ladder["failed_step"],
        "failed_warning": ladder["failed_warning"],
        "write_approval": write_approval_of(config),
        "folded_async_children": folded_async_of(config),
        "cleaned_toolsets": cleaned_toolsets_of(config),
        "disabled_mcp_servers": disabled_mcp_of(config),
        "browser_decided": browser_decided_of(browser),
        "backend_note": backend_note_of(browser),
        "browser": moved["browser"],
        "browser_moves": moved["moved"],
        "browser_pinned": moved["pinned"],
        "below_floor": current < cm.SUPPORT_FLOOR_VERSION,
    }


def browser_env(values: dict[str, str]) -> dict[str, str]:
    """Only the five real AGENT_BROWSER_* names, as `_agent_browser_env` would return."""
    return {
        name: values[name]
        for name, _key in cb._AGENT_BROWSER_ENV_KEYS
        if name in values
    }


def main() -> None:
    cases: list[dict] = []

    # ── frozen registry facts ───────────────────────────────────────────────────────────────
    cases.append(case(
        "registry",
        versions=[v for v, _fn in cm.MIGRATIONS],
        legacy_key_steps=sorted(cm.LEGACY_KEY_STEPS),
        stamp_independent_steps=sorted(cm.STAMP_INDEPENDENT_STEPS),
        support_floor=cm.SUPPORT_FLOOR_VERSION,
    ))
    for current in (11, 53):
        cases.append(case(
            "below_floor", current_version=current,
            expected=current < cm.SUPPORT_FLOOR_VERSION,
        ))

    # ── version gate: real constants + real run_migrations ──────────────────────────────────
    for current, unversioned in ((11, False), (52, False), (53, True)):
        cases.append(case(
            "due_steps", current_version=current, unversioned=unversioned,
            expected=due_of(current, unversioned),
        ))
    for current, unversioned, failures, stop in (
        (52, False, {}, True),
        (11, True, {}, True),
        (52, False, {46: "bad-46"}, True),
        (11, False, {33: "bad-33"}, False),
    ):
        cases.append(case(
            "run_migrations", current_version=current, unversioned=unversioned,
            failures=failures, stop_at_failure=stop, expected=ladder_of(current, unversioned, failures, stop),
        ))

    # ── rewrite predicates: real `_lower_is` / `_rewrite_stale_default` match ───────────────
    cases.append(case(
        "lower_is", word="auto", values=["auto", "  AUTO  ", "off", None, 1],
        expected=[cm._lower_is("auto")(v) for v in ("auto", "  AUTO  ", "off", None, 1)],
    ))
    pairs = [(True, 1), ("24", 24), (None, None), (24.0, 24)]
    cases.append(case(
        "matches_stale_default", pairs=[[old, new] for old, new in pairs],
        expected=[old == new for old, new in pairs],
    ))
    rows = cm._migrate_to_44.keywords["rows"]
    curator = {"stale_after_days": 30, "archive_after_days": 60}
    cases.append(case(
        "rewrite_stale_defaults_due", section=curator,
        rows=[[row[0], row[1]] for row in rows],
        expected=[i for i, row in enumerate(rows) if curator.get(row[0]) == row[1]],
    ))

    # ── real steps 29 / 33 / 39 / 46 over injected config dictionaries ──────────────────────
    cases.append(case(
        "write_approval",
        config={"memory": {"write_mode": "approve"}, "skills": {"write_mode": " OFF "}},
        expected=write_approval_of({"memory": {"write_mode": "approve"}, "skills": {"write_mode": " OFF "}}),
    ))
    for cfg in (
        {"delegation": {"max_async_children": "10", "max_concurrent_children": 4}},
        {"delegation": {"max_async_children": 2, "max_concurrent_children": 4}},
    ):
        cases.append(case("folded_async_children", config=cfg, expected=folded_async_of(cfg)))
    cfg = {
        "platform_toolsets": {"discord": ["terminal", "bfl", "files"], "slack": ["bfl"]},
        "known_builtin_toolsets": {"discord": ["bfl", "terminal"]},
    }
    cases.append(case("cleaned_toolsets", config=cfg, expected=cleaned_toolsets_of(cfg)))
    cfg = {
        "mcp_servers": {
            "a": {"disabled": True},
            "b": {"disabled": "false"},
            "c": {"enabled": True, "disabled": "yes"},
        }
    }
    cases.append(case("disabled_mcp_servers", config=cfg, expected=disabled_mcp_of(cfg)))

    # ── browser pure helpers ────────────────────────────────────────────────────────────────
    decided = {
        "engine": "auto", "headed": True, "executable_path": "", "chromium_args": [],
        "user_data_dir": "/logs/profile",
    }
    cases.append(case("config_decided", browser=decided, expected=browser_decided_of(decided)))
    backends = [False, "browser-use", "nous", "custom", None]
    cases.append(case(
        "backend_note", backends=backends,
        expected=[backend_note_of({"backend": value}) for value in backends],
    ))
    items = [
        ("chromium_args", "a, b\nc"),
        ("headed", "yes"),
        ("headed", "maybe"),
        ("engine", "CHROME"),
        ("engine", "bogus"),
        ("executable_path", "/opt/pm/store/chromium"),
        ("executable_path", "/opt/my/chrome"),
        ("user_data_dir", "profiles/wb/browser"),
        ("user_data_dir", "~/browser"),
    ]
    recorded = []
    with patch.object(cb, "os", _FakeOs), patch.object(
        cb, "_inside_pm_store", lambda value: value in PM_STORE_PATHS
    ):
        for key, value in items:
            recorded.append({"key": key, "value": value, "expected": cb._browser_value_from_env(key, value)})
    cases.append(case("browser_value_from_env", items=recorded, paths=dict(PATH_FACTS)))
    env = browser_env({
        "AGENT_BROWSER_EXECUTABLE_PATH": "/opt/chrome",
        "AGENT_BROWSER_PROFILE": "profiles/wb/browser",
        "AGENT_BROWSER_ENGINE": "CHROME",
        "AGENT_BROWSER_ARGS": "a, b",
    })
    cases.append(case(
        "move_agent_browser_env", browser={"engine": "auto"}, agent_browser_env=env,
        paths=PATH_FACTS, expected=browser_of({"engine": "auto"}, env),
    ))

    # ── composed verdicts over injected fact bundles ────────────────────────────────────────
    facts_a = {
        "current_version": 11,
        "unversioned": False,
        "config": {
            "memory": {"write_mode": "approve"},
            "delegation": {"max_async_children": 8, "max_concurrent_children": 3},
            "platform_toolsets": {"discord": ["terminal", "bfl"]},
            "mcp_servers": {"old": {"disabled": True}},
            "browser": {"engine": "auto", "backend": "browser-use"},
        },
        "agent_browser_env": browser_env({
            "AGENT_BROWSER_ENGINE": "lightpanda",
            "AGENT_BROWSER_HEADED": "yes",
        }),
        "paths": PATH_FACTS,
    }
    facts_b = {
        "current_version": 52,
        "unversioned": False,
        "config": {
            "skills": {"write_mode": "off"},
            "browser": {"engine": "chrome", "extension_control": True, "backend": "off"},
        },
        "agent_browser_env": browser_env({"AGENT_BROWSER_ENGINE": "lightpanda"}),
        "paths": PATH_FACTS,
    }
    facts_c = {
        "current_version": 12,
        "unversioned": True,
        "config": {"browser": {}},
        "agent_browser_env": {},
        "paths": PATH_FACTS,
    }
    for facts in (facts_a, facts_b, facts_c):
        cases.append(case("migration_verdict", **facts, expected=verdict_of(facts)))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
