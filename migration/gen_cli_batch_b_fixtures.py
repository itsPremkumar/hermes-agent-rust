"""Record hermetic CLI output shapes for the F5 batch-B commands.

Covers ``hermes setup|auth|profile|plugins|skills`` — the exact stdout, stderr and
exit code the pinned Python produces for representative invocations, including the
refusal wordings for side-effectful/interactive subcommands.

Writes migration/fixtures/cli_batch_b.json. No credentials, network or user state
is touched: every case runs in a fresh temp HERMES_HOME (seeded, see _seed_home)
with credential-shaped env vars stripped, TERM removed, COLUMNS/NO_COLOR pinned,
stdin replaced by a non-TTY stream (the headless surfaces these recordings pin)
and cwd set to the temp home. Output text is normalised so the committed bytes
never embed a recorder-specific path.

Run with the pinned test python:
  <test python> migration/gen_cli_batch_b_fixtures.py
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "cli_batch_b.json"

_CREDENTIAL_ENV_MARKERS = ("KEY", "TOKEN", "SECRET", "PASSWORD")
# Environment knobs that change Rich/prompt-toolkit/argparse rendering.
_DROPPED_ENV_VARS = ("TERM", "FORCE_COLOR", "CLICOLOR", "CLICOLOR_FORCE", "MSYS")

# Pinned so the recorded bytes never depend on the recorder's terminal.
_PINNED_ENV = {
    "COLUMNS": "80",
    "NO_COLOR": "1",
    "PYTHONUTF8": "1",
    "PYTHONIOENCODING": "utf-8",
}

USER_PLUGIN_YAML = """name: demo
version: 0.1.0
kind: standalone
description: Demo plugin for fixture recording
author: Hermes Migration
"""

USER_SKILL_MD = """---
name: demo
description: Demo skill for fixture recording.
---

# Demo

Fixture body line.
"""

WORK_PROFILE_CONFIG = """model:
  default: test-model
  provider: custom
"""

AUTH_POOL_JSON = json.dumps({
    "version": 3,
    "providers": {},
    "credential_pool": {
        "openai": [{
            "provider": "openai", "id": "fixture-1", "label": "Fixture Key",
            "auth_type": "api_key", "priority": 0, "source": "manual",
            "access_token": "sk-fixture-dummy-not-a-real-credential",
        }],
    },
}, indent=2) + "\n"

# argv (relative to `hermes`) per recorded case, with the home seed it runs in.
CASES: list[dict] = [
    # ---- setup: the wizard refuses to run without a TTY -------------------
    {"id": "setup_bare", "argv": ["setup"], "seed": "empty"},
    {"id": "setup_section_model", "argv": ["setup", "model"], "seed": "empty"},
    {"id": "setup_non_interactive_flag", "argv": ["setup", "--non-interactive"], "seed": "empty"},
    {"id": "setup_unknown_section", "argv": ["setup", "bogus"], "seed": "empty"},

    # ---- auth: listings use presence booleans, never secret values --------
    {"id": "auth_bare_non_interactive", "argv": ["auth"], "seed": "empty"},
    {"id": "auth_list_empty", "argv": ["auth", "list"], "seed": "empty"},
    {"id": "auth_list_pool_entry", "argv": ["auth", "list"], "seed": "auth_pool"},
    {"id": "auth_list_provider_filter", "argv": ["auth", "list", "openai"], "seed": "auth_pool"},
    {"id": "auth_status_openai_logged_out", "argv": ["auth", "status", "openai"], "seed": "empty"},
    {"id": "auth_status_anthropic_dotenv", "argv": ["auth", "status", "anthropic"], "seed": "anthropic_env"},
    {"id": "auth_status_anthropic_logged_out", "argv": ["auth", "status", "anthropic"], "seed": "empty"},
    {"id": "auth_status_nous_fresh", "argv": ["auth", "status", "nous"], "seed": "empty"},
    {"id": "auth_status_missing_provider", "argv": ["auth", "status"], "seed": "empty"},
    {"id": "auth_add_non_interactive", "argv": ["auth", "add", "openai"], "seed": "empty"},
    {"id": "auth_add_unknown_provider", "argv": ["auth", "add", "not-a-provider"], "seed": "empty"},
    {"id": "auth_remove_empty_pool", "argv": ["auth", "remove", "openai", "1"], "seed": "empty"},
    {"id": "auth_reset_empty_pool", "argv": ["auth", "reset", "openai"], "seed": "empty"},
    {"id": "auth_refresh_empty_pool", "argv": ["auth", "refresh", "openai"], "seed": "empty"},
    {"id": "auth_logout_logged_out", "argv": ["auth", "logout", "openai"], "seed": "empty"},

    # ---- profile: list reads the profiles root; create/delete refuse ------
    {"id": "profile_bare_status", "argv": ["profile"], "seed": "profile_work"},
    {"id": "profile_list_default_only", "argv": ["profile", "list"], "seed": "empty"},
    {"id": "profile_list_two", "argv": ["profile", "list"], "seed": "profile_work"},
    {"id": "profile_show_work", "argv": ["profile", "show", "work"], "seed": "profile_work"},
    {"id": "profile_show_missing", "argv": ["profile", "show", "nosuch"], "seed": "empty"},
    {"id": "profile_create_invalid_name", "argv": ["profile", "create", "Bad Name!"], "seed": "empty"},
    {"id": "profile_create_reserved", "argv": ["profile", "create", "tmp"], "seed": "empty"},
    {"id": "profile_delete_missing", "argv": ["profile", "delete", "nosuch", "-y"], "seed": "empty"},
    {"id": "profile_use_missing", "argv": ["profile", "use", "nosuch"], "seed": "empty"},
    {"id": "profile_describe_no_args", "argv": ["profile", "describe"], "seed": "empty"},
    {"id": "profile_rename_missing", "argv": ["profile", "rename", "nosuch", "other"], "seed": "empty"},
    {"id": "profile_alias_missing", "argv": ["profile", "alias", "nosuch"], "seed": "empty"},

    # ---- plugins: plain/json listings read the same manifest rules --------
    {"id": "plugins_bare_non_interactive", "argv": ["plugins"], "seed": "empty"},
    {"id": "plugins_list_bundled_plain", "argv": ["plugins", "list", "--plain"], "seed": "empty"},
    {"id": "plugins_list_plain_with_user", "argv": ["plugins", "list", "--plain"], "seed": "plugin_demo"},
    {"id": "plugins_list_json_empty", "argv": ["plugins", "list", "--json"], "seed": "empty"},
    {"id": "plugins_list_json_with_user", "argv": ["plugins", "list", "--json"], "seed": "plugin_demo"},
    {"id": "plugins_list_rich_bundled", "argv": ["plugins", "list"], "seed": "empty"},
    {"id": "plugins_show_demo", "argv": ["plugins", "show", "demo"], "seed": "plugin_demo"},
    {"id": "plugins_info_demo", "argv": ["plugins", "info", "demo"], "seed": "plugin_demo"},
    {"id": "plugins_show_missing", "argv": ["plugins", "show", "nosuch"], "seed": "plugin_demo"},
    {"id": "plugins_remove_missing", "argv": ["plugins", "remove", "nosuch"], "seed": "plugin_demo"},
    {"id": "plugins_enable_missing", "argv": ["plugins", "enable", "nosuch"], "seed": "plugin_demo"},
    {"id": "plugins_disable_missing", "argv": ["plugins", "disable", "nosuch"], "seed": "plugin_demo"},
    {"id": "plugins_install_no_args", "argv": ["plugins", "install"], "seed": "empty"},

    # ---- skills: list walks the skills dirs with the pinned frontmatter ---
    {"id": "skills_bare_usage", "argv": ["skills"], "seed": "empty"},
    {"id": "skills_list_empty", "argv": ["skills", "list"], "seed": "empty"},
    {"id": "skills_list_local_skill", "argv": ["skills", "list"], "seed": "skill_demo"},
    {"id": "skills_list_enabled_only", "argv": ["skills", "list", "--enabled-only"], "seed": "skill_demo"},
    {"id": "skills_list_source_local", "argv": ["skills", "list", "--source", "local"], "seed": "skill_demo"},
    {"id": "skills_check_empty", "argv": ["skills", "check"], "seed": "empty"},
    {"id": "skills_audit_empty", "argv": ["skills", "audit"], "seed": "empty"},
    {"id": "skills_uninstall_missing_yes", "argv": ["skills", "uninstall", "nosuch", "--yes"], "seed": "skill_demo"},
    {"id": "skills_uninstall_missing", "argv": ["skills", "uninstall", "nosuch"], "seed": "skill_demo"},
    {"id": "skills_list_modified_json", "argv": ["skills", "list-modified", "--json"], "seed": "empty"},
    {"id": "skills_diff_missing", "argv": ["skills", "diff", "nosuch"], "seed": "empty"},
    {"id": "skills_install_no_args", "argv": ["skills", "install"], "seed": "empty"},
    {"id": "skills_tap_list", "argv": ["skills", "tap", "list"], "seed": "empty"},
]


def _seed_home(home: Path, seed: str) -> None:
    """Materialise one seed kind into a fresh temp dir."""
    home.mkdir(parents=True, exist_ok=True)
    if seed == "empty":
        return
    if seed == "anthropic_env":
        (home / ".env").write_text(
            "ANTHROPIC_API_KEY=sk-ant-fixture-dummy-not-a-real-credential\n", encoding="utf-8")
        return
    if seed == "profile_work":
        work = home / "profiles" / "work"
        work.mkdir(parents=True, exist_ok=True)
        (work / "config.yaml").write_text(WORK_PROFILE_CONFIG, encoding="utf-8")
        return
    if seed == "plugin_demo":
        demo = home / "plugins" / "demo"
        demo.mkdir(parents=True, exist_ok=True)
        (demo / "plugin.yaml").write_text(USER_PLUGIN_YAML, encoding="utf-8")
        return
    if seed == "auth_pool":
        (home / "auth.json").write_text(AUTH_POOL_JSON, encoding="utf-8")
        return
    if seed == "skill_demo":
        demo = home / "skills" / "demo"
        demo.mkdir(parents=True, exist_ok=True)
        (demo / "SKILL.md").write_text(USER_SKILL_MD, encoding="utf-8")
        return
    raise ValueError(f"unknown home seed kind: {seed}")


# Runs INSIDE the recording subprocess: parse each argv with the real top-level
# parser and dispatch through the real handler, capturing stdout/stderr/exit.
# stdin is replaced with a non-TTY stream BEFORE hermes is imported: these cases
# pin the headless (non-interactive) surfaces, which is also what a backend
# process sees.
_COLLECT_CODE = r"""
import contextlib, io, json, sys

repo, cases_path, out_path = sys.argv[1], sys.argv[2], sys.argv[3]
sys.stdin = io.StringIO()
sys.path.insert(0, repo)

from hermes_cli.main import _build_cli_parser

cases = json.load(open(cases_path, encoding="utf-8"))
parser, _subparsers = _build_cli_parser()

results = []
for case in cases:
    out, err = io.StringIO(), io.StringIO()
    code = 0
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            args = parser.parse_args(case["argv"])
            func = getattr(args, "func", None)
            rc = func(args) if func is not None else None
            if isinstance(rc, int) and rc != 0:
                code = rc
    except SystemExit as exc:
        raw = exc.code
        if isinstance(raw, int):
            code = raw
        elif raw:
            # The interpreter prints a non-int SystemExit payload to stderr.
            err.write(str(raw))
            if not str(raw).endswith("\n"):
                err.write("\n")
            code = 1
    except BaseException as exc:  # recorded verbatim: a crash is a real surface
        err.write(f"__exception__: {type(exc).__name__}: {exc}\n")
        code = 1
    results.append({
        "id": case["id"],
        "exit_code": code,
        "stdout": out.getvalue(),
        "stderr": err.getvalue(),
    })
with open(out_path, "w", encoding="utf-8") as fh:
    json.dump(results, fh, ensure_ascii=False)
"""


def _normalize(text: str, home: Path, case_id: str) -> str:
    """Make the recorded bytes machine-independent: temp-home paths (absolute or
    ``~``-displayed) become ``<HERMES_HOME>`` with the remainder re-slashed to
    ``/`` and repo paths become ``<REPO>``. JSON payloads keep their escaping
    (flattening ``\\`` would corrupt ``json.dumps`` escape sequences)."""
    for variant in {str(home), str(home).replace("\\", "/"), home.as_posix()}:
        text = text.replace(variant, "<HERMES_HOME>")
    # display_hermes_home() renders the temp home as `~/...` under the recorder's
    # real user profile; the scratch dir name is random per run.
    text = re.sub(
        r"~[\\/][^\s\"']*hermes-batchb-[A-Za-z0-9_]+[\\/]home-" + re.escape(case_id),
        "<HERMES_HOME>", text)
    for variant in {str(_REPO), str(_REPO).replace("\\", "/"), _REPO.as_posix()}:
        text = text.replace(variant, "<REPO>")
    text = re.sub(r"<HERMES_HOME>[\\/]", "<HERMES_HOME>/", text)
    text = re.sub(r"<REPO>[\\/]", "<REPO>/", text)
    if _looks_like_json(text):
        # JSON payloads keep their escaping verbatim: flattening ``\`` would
        # corrupt json.dumps escape sequences (\" \n \u2014 ...).
        return text
    return text.replace("\\", "/")


def _looks_like_json(text: str) -> bool:
    return text.lstrip()[:1] in {"[", "{"}


def _record_one(case: dict, base_env: dict[str, str], scratch: str) -> dict:
    home = Path(scratch) / f"home-{case['id']}"
    _seed_home(home, case["seed"])
    env = dict(base_env)
    env["HERMES_HOME"] = str(home)
    cases_path = Path(scratch) / f"cases-{case['id']}.json"
    out_path = Path(scratch) / f"out-{case['id']}.json"
    cases_path.write_text(json.dumps([case]), encoding="utf-8")
    proc = subprocess.run(
        [sys.executable, "-I", "-c", _COLLECT_CODE, str(_REPO),
         str(cases_path), str(out_path)],
        env=env, cwd=str(home), capture_output=True, text=True,
        encoding="utf-8", stdin=subprocess.DEVNULL, timeout=600)
    if proc.returncode != 0:
        raise RuntimeError(
            f"hermetic recording failed for {case['id']}:\n{proc.stderr[-2000:]}")
    recorded = json.loads(out_path.read_text(encoding="utf-8"))[0]
    return {
        "id": case["id"],
        "argv": case["argv"],
        "home_seed": case["seed"],
        "exit_code": recorded["exit_code"],
        "stdout": _normalize(recorded["stdout"], home, case["id"]),
        "stderr": _normalize(recorded["stderr"], home, case["id"]),
    }


def _collect_cases() -> list[dict]:
    env = {k: v for k, v in os.environ.items()
           if not any(marker in k.upper() for marker in _CREDENTIAL_ENV_MARKERS)
           and k not in _DROPPED_ENV_VARS}
    env.update(_PINNED_ENV)
    with tempfile.TemporaryDirectory(prefix="hermes-batchb-") as scratch:
        # One child per case: import caches must not leak state between homes.
        # A small worker pool keeps a full re-recording under a few minutes.
        with ThreadPoolExecutor(max_workers=4) as pool:
            futures = [pool.submit(_record_one, case, env, scratch) for case in CASES]
            results = [future.result() for future in futures]
    results.sort(key=lambda r: CASES.index(next(c for c in CASES if c["id"] == r["id"])))
    return results


def _collect_auth_providers() -> list[dict]:
    """Declared provider registry rows (id, auth_type, env var names) the Rust
    `auth status` presence checks mirror. Never contains secret values."""
    code = (
        "import json, os, sys, tempfile;"
        "os.environ['HERMES_HOME'] = tempfile.mkdtemp(prefix='hermes-batchb-prov-');"
        f"sys.path.insert(0, {str(_REPO)!r});"
        "from hermes_cli.auth_plugin_providers import canonical_registry_rows;"
        "print(json.dumps([{'id': pid, 'name': pc.name, 'auth_type': pc.auth_type,"
        " 'env': list(pc.api_key_env_vars)} for pid, pc in canonical_registry_rows()],"
        " ensure_ascii=False))"
    )
    proc = subprocess.run([sys.executable, "-I", "-c", code], capture_output=True,
                          text=True, encoding="utf-8", stdin=subprocess.DEVNULL, timeout=300)
    if proc.returncode != 0:
        raise RuntimeError("provider registry collection failed:\n" + proc.stderr[-2000:])
    return json.loads(proc.stdout.strip().splitlines()[-1])


def main(write_fixture: bool = True) -> dict:
    results = _collect_cases()
    fixture = {
        "schema": "hermes-cli-batch-b-v1",
        "recorded_by": "migration/gen_cli_batch_b_fixtures.py",
        "pinned_env": dict(sorted(_PINNED_ENV.items())),
        # Declared providers (id -> auth_type + env var names) for `auth status`.
        "auth_providers": _collect_auth_providers(),
        # Bundled plugin rows for `plugins list` (from the empty-home --json case).
        "bundled_plugins": _bundled_plugin_rows(results),
        "cases": results,
    }
    if write_fixture:
        FIXTURE.parent.mkdir(parents=True, exist_ok=True)
        FIXTURE.write_text(json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
                           encoding="utf-8", newline="\n")
        print(f"wrote {FIXTURE} ({len(results)} cases, {FIXTURE.stat().st_size} bytes)")
    return fixture


def _bundled_plugin_rows(results: list[dict]) -> list[dict]:
    """The bundled portion of `plugins list --json` recorded in the empty home."""
    case = next(c for c in results if c["id"] == "plugins_list_json_empty")
    rows = json.loads(case["stdout"])
    bundled = [row for row in rows if row["source"] == "bundled"]
    if not bundled:
        raise RuntimeError("no bundled plugins recorded; discovery contract changed")
    return bundled


if __name__ == "__main__":
    main()
