"""Record deterministic curator/learning-loop *decision* results in Python.

This is the Python half of the F8-Skill curator parity pair. The Rust slice
(``rust/hermes_core/src/skill_curator.rs``) ports the deterministic part of
``agent/curator.py::apply_automatic_transitions`` (active/stale/archived by
inactivity) and the ``curator:`` config-threshold logic of
``agent/curator.py::get_*`` / ``hermes_cli/config_defaults.py``. It also plans
merges from injected similarity facts (the LLM consolidation pass supplies
those facts; no text is analysed).

The pure helpers below are inlined (with source-line citations) rather than
imported from ``agent.curator``: that module's import chain pulls config,
``hermes_constants`` and ``agent.idle_schedule`` and its real transitions write
``.usage.json``. Only config-threshold logic is needed here, so all inputs are
literals — no real user home, config file, clock, network, LLM or skill writes.

Run with the pinned test python:
  <test python> migration/gen_skill_curator_fixtures.py
"""

from __future__ import annotations

import json
import math
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "skill_curator.json"

# ---- constants (cited from the pinned Python source) -------------------------

DAY_MS = 86_400_000
HOUR_MS = 3_600_000
# agent/curator.py line 30-31, hermes_cli/config_defaults.py lines 1450-1453
DEFAULT_STALE_AFTER_DAYS = 14.0
DEFAULT_ARCHIVE_AFTER_DAYS = 30.0
DEFAULT_MIN_IDLE_HOURS = 2.0
DEFAULT_INTERVAL_HOURS = 24 * 7  # 168
# Local decision threshold; Rust's MIN_SIMILARITY_MILLI must match.
MIN_SIMILARITY_MILLI = 500

# tools/skill_usage.py: created_by values; only "agent" opts into curation.
_MANAGED_SOURCE = "agent"
_CANONICAL_SOURCES = {"agent", "bundled", "installed", "learn"}


# ---- inlined pure helpers (verbatim ports of the Rust slice) -----------------

def parse_source(raw: str) -> str:
    """`created_by` provenance, canonicalised like Rust `UsageSource::parse`."""
    if not isinstance(raw, str):
        return "unknown"
    value = raw.strip()
    return value if value in _CANONICAL_SOURCES else "unknown"


def _config_f64(config: dict, key: str, default: float, floor_one: bool) -> float:
    """`agent/curator.py::_config_number` + `_bounded_count` (lines 98-134)."""
    raw = config.get(key, default)
    if isinstance(raw, bool):
        return default
    if isinstance(raw, (int, float)):
        value = float(raw)
    elif isinstance(raw, str):
        try:
            value = float(raw)
        except ValueError:
            return default
    else:
        return default
    if not math.isfinite(value) or (floor_one and value < 1):
        return default
    return value


def curator_config(config: dict) -> dict:
    """Resolve the four injected `curator:` thresholds with Python fallbacks."""
    parsed = {
        "stale_after_days": _config_f64(
            config, "stale_after_days", DEFAULT_STALE_AFTER_DAYS, True
        ),
        "archive_after_days": _config_f64(
            config, "archive_after_days", DEFAULT_ARCHIVE_AFTER_DAYS, True
        ),
        "min_idle_hours": _config_f64(
            config, "min_idle_hours", DEFAULT_MIN_IDLE_HOURS, False
        ),
        "interval_hours": _config_f64(
            config, "interval_hours", float(DEFAULT_INTERVAL_HOURS), True
        ),
    }
    # Inverted thresholds would mass-archive; keep archive >= stale.
    if parsed["archive_after_days"] < parsed["stale_after_days"]:
        parsed["archive_after_days"] = parsed["stale_after_days"]
    return parsed


def classify_staleness(usage: dict, now_ms: int, config: dict) -> str:
    """Pure active/stale/archived classification from injected facts.

    Mirrors `agent/curator.py::apply_automatic_transitions` lines 204-251 with
    millisecond time instead of datetimes. No filesystem, clock or LLM.
    """
    last_used = usage["last_used_ms"]
    if last_used <= 0:
        return "active"  # first sight: seed the clock and defer
    idle_ms = max(0, now_ms - last_used)
    min_idle_ms = max(0, int(config["min_idle_hours"] * HOUR_MS))
    if idle_ms < min_idle_ms:
        return "active"
    idle_days = idle_ms / DAY_MS
    # use_count == 0 is absence of evidence, not staleness: never age out a
    # never-used skill younger than stale_after_days (curator.py lines 239-244).
    if usage["use_count"] == 0 and idle_days < config["stale_after_days"]:
        return "active"
    if idle_days >= config["archive_after_days"]:
        return "archived"
    if idle_days >= config["stale_after_days"]:
        return "stale"
    return "active"


def _decide(usage: dict, staleness: str) -> str:
    """Map a usage + staleness to one of keep/archive/prune/merge_suggest."""
    if parse_source(usage.get("source")) != _MANAGED_SOURCE:
        return "keep"
    if staleness == "archived":
        return "archive"
    if staleness == "stale":
        return "prune" if usage["use_count"] == 0 else "merge_suggest"
    return "keep"


def plan_curation(usages: list[dict], now_ms: int, config: dict) -> list[dict]:
    """One decision per usage, ordered by (name, kind) for stable output."""
    resolved = curator_config(config)
    actions = []
    for usage in usages:
        staleness = classify_staleness(usage, now_ms, resolved)
        actions.append(
            {
                "name": usage["name"],
                "kind": _decide(usage, staleness),
                "staleness": staleness,
            }
        )
    actions.sort(key=lambda action: (action["name"], action["kind"]))
    return actions


def plan_merge(candidates: list[dict], threshold: int = MIN_SIMILARITY_MILLI) -> dict:
    """Deduplication plan from injected similarity facts only (no text read)."""
    accepted: dict[tuple[str, str], int] = {}
    rejected: set[str] = set()
    for fact in candidates:
        source, target, score = (
            fact["source"],
            fact["target"],
            fact["score_milli"],
        )
        if (
            not source
            or not target
            or source == target
            or score < threshold
            or score > 1000
        ):
            rejected.add(source)
            continue
        key = (source, target)
        accepted[key] = max(accepted.get(key, 0), score)
    merges = [
        {"source": source, "target": target, "score_milli": score}
        for (source, target), score in accepted.items()
    ]
    merges.sort(key=lambda merge: (merge["target"], merge["source"]))
    return {
        "merges": merges,
        "umbrellas": sorted({merge["target"] for merge in merges}),
        "rejected": sorted(rejected),
    }


# ---- deterministic cases -----------------------------------------------------

NOW = 1_800_000_000_000


def usage(name: str, idle_days: float, count: int, source: str = "agent") -> dict:
    return {
        "name": name,
        "last_used_ms": int(NOW - idle_days * DAY_MS),
        "use_count": count,
        "source": source,
    }


def curation(name: str, config: dict, usages: list[dict]) -> dict:
    return {
        "name": name,
        "case_type": "curation",
        "now_ms": NOW,
        "config": config,
        "usages": usages,
    }


def merge(name: str, candidates: list[dict]) -> dict:
    return {
        "name": name,
        "case_type": "merge",
        "candidates": candidates,
    }


CASES: list[dict] = [
    curation(
        "defaults_all_fresh",
        {},
        [usage("alpha", 1, 3), usage("beta", 5, 1), usage("gamma", 13, 2)],
    ),
    curation(
        "stale_used_suggests_merge",
        {},
        [usage("just-stale", 14, 1), usage("stale-used", 20, 4)],
    ),
    curation(
        "stale_never_used_prunes",
        {},
        [usage("zero-use", 20, 0), usage("zero-use-14", 15, 0)],
    ),
    curation(
        "archived_after_threshold",
        {},
        [usage("ancient", 45, 9), usage("exactly-30", 30, 1)],
    ),
    curation(
        "never_used_young_and_boundary",
        {},
        [usage("young-unused", 5, 0), usage("at-stale-boundary", 14, 0)],
    ),
    curation(
        "min_idle_floor_defers",
        {"min_idle_hours": 48, "stale_after_days": 1, "archive_after_days": 3},
        [usage("floor-blocks", 1.5, 2), usage("past-floor", 2.5, 2)],
    ),
    curation(
        "unanchored_defers",
        {},
        [
            {"name": "no-anchor", "last_used_ms": 0, "use_count": 0, "source": "agent"},
            {"name": "negative-anchor", "last_used_ms": -5, "use_count": 3, "source": "agent"},
        ],
    ),
    curation(
        "protected_sources",
        {},
        [
            usage("agent-control", 60, 5, "agent"),
            usage("bundled-old", 60, 5, "bundled"),
            usage("installed-old", 60, 5, "installed"),
            usage("learn-old", 60, 5, "learn"),
            usage("unknown-old", 60, 5, "unknown"),
        ],
    ),
    curation(
        "custom_thresholds",
        {"stale_after_days": 7, "archive_after_days": 10, "min_idle_hours": 1},
        [
            usage("a-old", 12, 2),
            usage("fresh", 6, 2),
            usage("s-used", 8, 3),
            usage("s-zero", 8, 0),
        ],
    ),
    curation(
        "invalid_config_falls_back",
        {
            "stale_after_days": 0,
            "archive_after_days": -5,
            "interval_hours": "bad",
            "min_idle_hours": "oops",
        },
        [usage("stale-used", 20, 3)],
    ),
    curation(
        "inverted_thresholds_clamped",
        {"stale_after_days": 30, "archive_after_days": 10},
        [usage("mid", 25, 1), usage("old", 35, 1)],
    ),
    merge(
        "merge_basic",
        [
            {"source": "a", "target": "umbrella", "score_milli": 900},
            {"source": "b", "target": "umbrella", "score_milli": 800},
            {"source": "c", "target": "umbrella", "score_milli": 400},
            {"source": "umbrella", "target": "umbrella", "score_milli": 950},
        ],
    ),
    merge(
        "merge_dedup_max_score",
        [
            {"source": "x", "target": "u", "score_milli": 700},
            {"source": "x", "target": "u", "score_milli": 850},
            {"source": "y", "target": "u", "score_milli": 500},
        ],
    ),
    merge(
        "merge_invalid_and_multi_target",
        [
            {"source": "z", "target": "alpha", "score_milli": 600},
            {"source": "a", "target": "beta", "score_milli": 700},
            {"source": "bad-high", "target": "alpha", "score_milli": 1001},
            {"source": "", "target": "alpha", "score_milli": 800},
            {"source": "empty-target", "target": "", "score_milli": 900},
        ],
    ),
]


def expected_for(case: dict) -> dict:
    """Recompute the expected block from a case's literal inputs."""
    if case["case_type"] == "curation":
        config = curator_config(case["config"])
        return {
            "config": config,
            "staleness": [
                {
                    "name": row["name"],
                    "staleness": classify_staleness(row, case["now_ms"], config),
                }
                for row in case["usages"]
            ],
            "actions": plan_curation(case["usages"], case["now_ms"], case["config"]),
        }
    if case["case_type"] == "merge":
        return plan_merge(case["candidates"])
    raise ValueError(f"unknown case_type: {case['case_type']}")


def main() -> None:
    cases = [{**case, "expected": expected_for(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
