"""Benchmark Wave 3.2: Python vs Rust FTS5/LIKE query-safety helpers."""

from __future__ import annotations

import random
import sys
import time
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

import hermes_rs
from persistence.sqlite.conversation._store import search as py

WORDS = [
    "alpha", "beta", "gamma", "TODO", "my-app.config.ts", "P2.2", '"docker networking"',
    "世界", "中文", "short", "NOT", "AND", "OR", "foo*", "%bar%", "a+b", "(c)",
]


def make_queries(n: int = 500) -> list[str]:
    rng = random.Random(7)
    return [" ".join(rng.choice(WORDS) for _ in range(rng.randint(1, 6))) for _ in range(n)]


def bench(label: str, fn, queries: list[str]) -> float:
    fn(queries[0])
    t0 = time.perf_counter()
    for q in queries:
        fn(q)
    elapsed = time.perf_counter() - t0
    print(f"{label:42s}: {elapsed * 1000:8.2f} ms  ({elapsed / len(queries) * 1e6:7.1f} us/query)")
    return elapsed


def main() -> None:
    queries = make_queries()
    print(f"queries={len(queries)}")
    py_time = bench("Python _sanitize_fts5_query", py._sanitize_fts5_query, queries)
    rs_time = bench("Rust   sanitize_fts5_query", hermes_rs.sanitize_fts5_query, queries)
    print(f"\nSpeedup: {py_time / max(rs_time, 1e-9):.2f}x")

    py_like = bench("Python _compile_like_boolean_query", py._compile_like_boolean_query, queries)
    rs_like = bench("Rust   compile_like_boolean_query", hermes_rs.compile_like_boolean_query, queries)
    print(f"\nLIKE compile speedup: {py_like / max(rs_like, 1e-9):.2f}x")


if __name__ == "__main__":
    main()
