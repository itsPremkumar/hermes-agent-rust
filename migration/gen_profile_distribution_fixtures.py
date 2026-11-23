"""Record profile-distribution pure-helper fixtures from pinned Python.

This generator calls the REAL helpers in ``hermes_cli/profile_distribution.py``:

  * ``_looks_like_git_url`` — source-kind verdict;
  * ``_parse_semver`` and ``check_hermes_requires`` — version parsing and the
    bare-version-means-``>=`` compatibility verdict;
  * ``_is_installer_owned_path`` — which paths a distribution never writes;
  * ``_owned_entries`` — the per-entry include/exclude decision for legacy and
    explicit-allowlist manifests;
  * ``_merges_per_root`` — merge-vs-replace for an owned root;
  * ``_env_template_from_manifest`` — the secret-free ``.env.template`` body.

Every filesystem/credential-path answer is injected: there is no git clone, no
file read/write, no clock, no environment read and no real secret value. The
``profile_path_is_private`` / ``profile_path_contains_private_store`` and
``_is_container`` seams are supplied as injected facts to the real helpers.

Writes ``migration/fixtures/profile_distribution.json``. The Rust replay is
``rust/hermes_backend/tests/profile_distribution_parity.rs``; the freshness guard
is ``migration/test_profile_distribution_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_profile_distribution_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
if str(_REPO) not in sys.path:
    sys.path.insert(0, str(_REPO))

# The pinned 3.14 test env has ruamel. A minimal interpreter used only to
# (re)record these fixtures may not: `hermes_yaml` is an unused import of the
# pinned helpers below, so stub it rather than fabricating any helper. No
# recorded value depends on YAML.
try:
    import hermes_yaml  # noqa: F401
except ModuleNotFoundError:
    _stub = types.ModuleType("hermes_yaml")
    _stub.safe_load = lambda *args, **kwargs: {}
    _stub.YAML = object
    sys.modules["hermes_yaml"] = _stub

import hermes_cli.profile_distribution as dist
from hermes_cli.profiles import (
    profile_path_contains_private_store,
    profile_path_is_private,
)

OUT = _REPO / "migration" / "fixtures" / "profile_distribution.json"
SCHEMA = "hermes-profile-distribution-v1"
SOURCE = (
    "hermes_cli/profile_distribution.py::_looks_like_git_url|_parse_semver|"
    "check_hermes_requires|_is_installer_owned_path|_owned_entries|"
    "_merges_per_root|_env_template_from_manifest"
)
PARTIAL = (
    "pure decisions only; no git/network, no fs reads or writes, no clock, no env reads, "
    "no real secret values. fs answers and credential-path classification are injected facts"
)


def facts(
    *,
    source: str = "",
    hermes_requires: str = "",
    current_version: str = "0.1.0",
    path_parts: list[str] | None = None,
    path_is_private: bool | None = None,
    path_contains_private_store: bool | None = None,
    path_is_dir: bool = False,
    path_is_container: bool = False,
    distribution_owned_present: bool = False,
    entry_present: bool = False,
    env_requires: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    parts = tuple(path_parts or ())
    return {
        "source": source,
        "hermes_requires": hermes_requires,
        "current_version": current_version,
        "path_parts": list(parts),
        "path_is_private": (
            profile_path_is_private(parts)
            if path_is_private is None
            else path_is_private
        ),
        "path_contains_private_store": (
            profile_path_contains_private_store(parts)
            if path_contains_private_store is None
            else path_contains_private_store
        ),
        "path_is_dir": path_is_dir,
        "path_is_container": path_is_container,
        "distribution_owned_present": distribution_owned_present,
        "entry_present": entry_present,
        "env_requires": env_requires or [],
    }


def _case(
    case_id: str, op: str, case_facts: dict[str, Any], expected: dict[str, Any]
) -> dict[str, Any]:
    return {"id": case_id, "op": op, "facts": case_facts, "expected": expected}


def _git_case(case_id: str, source: str) -> dict[str, Any]:
    return _case(
        case_id,
        "git_url",
        facts(source=source),
        {"git": dist._looks_like_git_url(source)},
    )


def _semver_case(case_id: str, version: str) -> dict[str, Any]:
    try:
        parsed: list[int] | None = list(dist._parse_semver(version))
    except dist.DistributionError:
        parsed = None
    return _case(
        case_id,
        "semver",
        facts(current_version=version),
        {"parsed": parsed},
    )


def _requires_verdict(spec: str, current: str) -> str:
    if not spec or not spec.strip():
        return "not_required"
    try:
        dist.check_hermes_requires(spec, current)
        return "satisfied"
    except dist.DistributionError:
        pass
    # Distinguish an unsupported comparison from an unparseable version.
    match = dist._VERSION_OP_RE.match(spec)
    op, target = match.groups() if match else (">=", spec.strip())
    try:
        dist._parse_semver(target)
        dist._parse_semver(current)
    except dist.DistributionError:
        return "unparseable_version"
    assert op in dist._VERSION_OPS
    return "unsatisfied"


def _requires_case(case_id: str, spec: str, current: str) -> dict[str, Any]:
    return _case(
        case_id,
        "requires",
        facts(hermes_requires=spec, current_version=current),
        {"verdict": _requires_verdict(spec, current)},
    )


def _owned_case(case_id: str, parts: list[str]) -> dict[str, Any]:
    return _case(
        case_id,
        "owned",
        facts(path_parts=parts),
        {"installer_owned": dist._is_installer_owned_path(tuple(parts))},
    )


class _FakePath:
    def __init__(self, present: bool, is_dir: bool = False) -> None:
        self._present = present
        self._is_dir = is_dir

    def exists(self) -> bool:
        return self._present

    def is_dir(self) -> bool:
        return self._is_dir


class _FakeEntry:
    def __init__(self, name: str) -> None:
        self.name = name


class _FakeStaged:
    def __init__(self, names: list[str], present: dict[tuple[str, ...], bool]) -> None:
        self._names = names
        self._present = present

    def iterdir(self):
        return iter(_FakeEntry(name) for name in self._names)

    def joinpath(self, *parts: str) -> _FakePath:
        return _FakePath(self._present.get(tuple(parts), False))


def _owned_entry_case(
    case_id: str,
    parts: list[str],
    *,
    explicit: bool = False,
    present: bool = True,
) -> dict[str, Any]:
    rel = tuple(parts)
    manifest = dist.DistributionManifest(
        name="opaque-dist",
        distribution_owned=["/".join(parts)] if explicit else [],
    )
    if explicit:
        staged = _FakeStaged([], {rel: present})
    else:
        staged = _FakeStaged([rel[0]], {})
    yielded = [yielded_parts for _, yielded_parts in dist._owned_entries(staged, manifest)]
    return _case(
        case_id,
        "owned_entry",
        facts(
            path_parts=parts,
            distribution_owned_present=explicit,
            entry_present=present,
        ),
        {"included": rel in yielded},
    )


def _merges_case(
    case_id: str,
    parts: list[str],
    *,
    is_dir: bool,
    container: bool,
) -> dict[str, Any]:
    src = _FakePath(True, is_dir=is_dir)
    with patch.object(dist, "_is_container", side_effect=lambda _src, _rel: container):
        merges = dist._merges_per_root(src, tuple(parts))
    return _case(
        case_id,
        "merges",
        facts(path_parts=parts, path_is_dir=is_dir, path_is_container=container),
        {"merge": merges},
    )


def _env_requires_fact(req: dist.EnvRequirement) -> dict[str, Any]:
    return {
        "name": req.name,
        "description": req.description,
        "required": req.required,
        "default": req.default,
    }


def _env_case(
    case_id: str, requirements: list[dist.EnvRequirement]
) -> dict[str, Any]:
    manifest = dist.DistributionManifest(name="opaque-dist", env_requires=requirements)
    return _case(
        case_id,
        "env_template",
        facts(env_requires=[_env_requires_fact(req) for req in requirements]),
        {"body": dist._env_template_from_manifest(manifest)},
    )


def collect() -> dict[str, Any]:
    """Re-record every deterministic case from the pinned Python helpers."""
    cases = [
        # Source-kind verdict (`_looks_like_git_url`).
        _git_case("git-https-url", "https://github.com/u/r"),
        _git_case("git-ssh-shorthand", "git@github.com:u/r.git"),
        _git_case("git-github-short", "github.com/u/r"),
        _git_case("git-local-directory", "/opaque/local/dist"),
        # Version parsing (`_parse_semver`).
        _semver_case("semver-plain", "0.12.0"),
        _semver_case("semver-prerelease-v-prefix", "v1.2.3-rc1+abc"),
        _semver_case("semver-unparseable", "not.a.version"),
        # Compatibility verdict (`check_hermes_requires`).
        _requires_case("requires-empty-spec", "", "0.1.0"),
        _requires_case("requires-bare-satisfied", "0.10.0", "0.12.0"),
        _requires_case("requires-bare-unsatisfied", "2.0.0", "0.12.0"),
        _requires_case("requires-explicit-le", "<=1.5.0", "1.2.0"),
        # Path exclusion (`_is_installer_owned_path`).
        _owned_case("owned-private-store", ["platforms", "pairing"]),
        _owned_case("owned-cron-jobs-store", ["cron", "jobs.json"]),
        _owned_case("owned-cron-runtime-state", ["cron", "state.json"]),
        _owned_case("owned-skill-dot-entry", ["skills", ".hub"]),
        # Per-entry inclusion (`_owned_entries`).
        _owned_entry_case("entry-legacy-user-owned-root", ["memories"]),
        _owned_entry_case("entry-legacy-dist-root", ["SOUL.md"]),
        _owned_entry_case("entry-explicit-present", ["skills", "research"], explicit=True),
        # Merge-vs-replace (`_merges_per_root`).
        _merges_case("merges-top-level-dir", ["skills"], is_dir=True, container=False),
        _merges_case(
            "merges-category-container", ["skills", "research"], is_dir=True, container=True
        ),
        _merges_case(
            "merges-store-ancestor", ["platforms"], is_dir=True, container=False
        ),
        # Secret-free `.env.template` generation (`_env_template_from_manifest`).
        _env_case(
            "env-template-required-and-optional",
            [
                dist.EnvRequirement(
                    name="API_KEY",
                    description="opaque key description",
                    required=True,
                    default=None,
                ),
                dist.EnvRequirement(
                    name="PORT",
                    required=False,
                    default="opaque-default",
                ),
            ],
        ),
        _env_case("env-template-empty", []),
    ]
    return {
        "schema": SCHEMA,
        "source": SOURCE,
        "partial": PARTIAL,
        "user_owned_exclude": sorted(dist.USER_OWNED_EXCLUDE),
        "cases": cases,
    }


def main() -> None:
    document = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(document, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"wrote {OUT} ({len(document['cases'])} cases)")


if __name__ == "__main__":
    main()
