"""Micro-benchmark: Python original vs Rust port of the tool-search BM25 core.

Run with the Hermes test-environment Python:
    python migration/bench.py
"""

from __future__ import annotations

import importlib.util
import math
import random
import sys
import time
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

import hermes_rs
from tools.tool_search_catalog import CatalogEntry, _corpus_stats, search_catalog

VOCAB = [
    "gmail", "github", "incident", "shell", "email", "issue", "create", "send",
    "read", "list", "run", "command", "python", "deploy", "docker", "search",
    "web", "file", "memory", "cron", "skill", "tool", "browser", "terminal",
]
QUERY_WORDS = ["send", "gmail", "email", "create", "github", "issue", "run", "shell"]


def make_catalog(n: int = 500) -> list[CatalogEntry]:
    rng = random.Random(1234)
    out = []
    for i in range(n):
        tokens = [rng.choice(VOCAB) for _ in range(12)]
        out.append(
            CatalogEntry(
                name=f"tool_{i}",
                description="",
                schema={},
                source="other",
                source_name="",
                _tokens=tokens,
            )
        )
    return out


def main() -> None:
    catalog = make_catalog()
    queries = [" ".join(random.Random(i).sample(QUERY_WORDS, 3)) for i in range(300)]

    py_catalog = catalog
    rs_catalog = [(e.name, list(e._tokens)) for e in catalog]

    py_stats = _corpus_stats(catalog)
    rs_searcher = hermes_rs.PySearcher(rs_catalog)

    # Warm up all paths.
    search_catalog(py_catalog, queries[0], limit=5)
    search_catalog(py_catalog, queries[0], limit=5, corpus_stats=py_stats)
    hermes_rs.search(rs_catalog, queries[0], 5)
    rs_searcher.search(queries[0], 5)

    def bench(label: str, fn) -> float:
        t0 = time.perf_counter()
        for q in queries:
            fn(q)
        elapsed = time.perf_counter() - t0
        print(f"{label:38s}: {elapsed * 1000:8.2f} ms  ({elapsed / len(queries) * 1e6:7.1f} us/query)")
        return elapsed

    print(f"catalog={len(catalog)} tools, queries={len(queries)}")
    bench("Python search_catalog (recomputes stats)", lambda q: search_catalog(py_catalog, q, limit=5))
    py_stats_time = bench("Python search_catalog (cached stats)", lambda q: search_catalog(py_catalog, q, limit=5, corpus_stats=py_stats))
    rs_ffi = bench("Rust free fn (catalog marshalled/call)", lambda q: hermes_rs.search(rs_catalog, q, 5))
    rs_persistent = bench("Rust PySearcher (index built once)", lambda q: rs_searcher.search(q, 5))

    print()
    print(f"free-function FFI overhead: {rs_ffi / max(rs_persistent, 1e-9):.1f}x slower than persistent Searcher")
    print(f"Speedup vs equivalent Python (cached stats): {py_stats_time / max(rs_persistent, 1e-9):.2f}x")
    print(f"Sanity: {math.isfinite(rs_persistent)}")

    # End-to-end through the real caller, including content-address hashing.
    import os

    from tools import rust_search

    def bench_caller(flag: str) -> float:
        if flag:
            os.environ[rust_search.FLAG] = flag
        else:
            os.environ.pop(rust_search.FLAG, None)
        rust_search.clear_cache()
        return bench(f"search_catalog [flag={flag or 'off'}]", lambda q: search_catalog(py_catalog, q, limit=5))

    caller_py = bench_caller("")
    caller_rs = bench_caller("1")
    os.environ.pop(rust_search.FLAG, None)
    print()
    print(f"END-TO-END caller speedup (Rust flag on vs Python): {caller_py / max(caller_rs, 1e-9):.2f}x")


if __name__ == "__main__":
    main()
