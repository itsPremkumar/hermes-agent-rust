"""Regenerate `migration/fixtures/command_dispatch.json` (Slice 1 Part B).

The recorded fixture is produced by the REAL Rust `command.dispatch` mapping
(`hermes_backend::wire_gateway_bindings::command_dispatch`), not hand-edited.
No secrets; no side effects; no real `~/.hermes`; no `state.db`; no temp homes
needed (registry + executor are injected in-memory); no dual side effects.

Runs `cargo test -p hermes_backend --test command_dispatch_golden` with
`REGENERATE_COMMAND_DISPATCH_FIXTURE=1`, which rewrites the committed fixture,
then re-runs freshness to prove it matches.

Env (dedicated target; don't kill; jobs=1 on the 6GB box):
  CARGO_TARGET_DIR=...\\rust\\target-hermes CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
_RUST = _REPO / "rust"
_TARGET = _RUST / "target-hermes"

TEST = ["cargo", "test", "-p", "hermes_backend", "--test", "command_dispatch_golden"]
FRESHNESS = TEST + ["freshness_regenerate_matches_committed", "--", "--exact"]


def _env(regenerate: bool) -> dict[str, str]:
    env = dict(os.environ)
    env.setdefault("CARGO_TARGET_DIR", str(_TARGET))
    env.setdefault("CARGO_BUILD_JOBS", "1")
    env.setdefault("CARGO_INCREMENTAL", "0")
    if regenerate:
        env["REGENERATE_COMMAND_DISPATCH_FIXTURE"] = "1"
    return env


def main() -> int:
    # [1/2] regenerate the committed fixture through the real Rust mapping.
    regen = subprocess.run(
        TEST + ["freshness_regenerate_matches_committed", "--", "--exact"],
        cwd=_RUST,
        env=_env(regenerate=True),
        check=False,
    )
    if regen.returncode != 0:
        print("regeneration failed", file=sys.stderr)
        return regen.returncode
    # [2/2] prove freshness without the regenerate flag.
    check = subprocess.run(FRESHNESS, cwd=_RUST, env=_env(regenerate=False), check=False)
    if check.returncode != 0:
        print("freshness check failed", file=sys.stderr)
        return check.returncode
    print("regenerated + freshness OK: migration/fixtures/command_dispatch.json")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
