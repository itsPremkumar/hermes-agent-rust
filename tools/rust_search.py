"""Optional Rust accelerator for BM25 tool-catalog search (Wave 3.1 cutover).

Design (see RUST_MIGRATION_PLAN.md §12):
  * OFF by default. Enable with ``HERMES_RUST_TOOL_SEARCH=1`` (instant rollback).
  * The catalog is rebuilt on every tool assembly, but the native index is
    CONTENT-ADDRESSED (sha256 of names + pre-tokenized tokens), so a rebuilt but
    identical catalog reuses the same native index. This preserves the "stateless
    catalog" invariant while avoiding repeated index construction.
  * This module NEVER raises. Any failure (extension missing, flag off, native
    error) returns ``None`` and the pure-Python implementation takes over.

No existing backend behaviour changes unless the flag is explicitly enabled.
"""

from __future__ import annotations

import hashlib
import logging
import os
import sys
import threading
from collections import OrderedDict
from pathlib import Path
from typing import Any, Optional

logger = logging.getLogger("tools.rust_search")

FLAG = "HERMES_RUST_TOOL_SEARCH"
_CACHE_SIZE = 8
_UNSET = object()
_rs: Any = _UNSET
_lock = threading.Lock()
_cache: OrderedDict[str, Any] = OrderedDict()
# Strong ref (lists are not weakref-able). Only one catalog is retained; the
# strong ref also guarantees its id cannot be recycled while cached.
_last_catalog: Any = None
_last_key: Optional[str] = None
_last_searcher: Any = None


def enabled() -> bool:
    """True only when the operator explicitly opts in (instant rollback)."""
    return os.environ.get(FLAG, "").strip().lower() in {"1", "true", "yes", "on", "auto"}


def _rust_module() -> Any:
    """Import the PyO3 extension, preferring an installed package over the
    in-repo build output. Cached; failures are logged once and treated as absent."""
    global _rs
    if _rs is not _UNSET:
        return _rs
    module = None
    try:
        import hermes_rs  # type: ignore[import-not-found]

        module = hermes_rs
    except Exception:
        native_dir = Path(__file__).resolve().parents[1] / "migration" / "_native"
        if str(native_dir) not in sys.path:
            sys.path.insert(0, str(native_dir))
        try:
            import hermes_rs  # type: ignore[import-not-found,no-redef]

            module = hermes_rs
        except Exception as exc:
            logger.debug("Rust tool-search accelerator unavailable: %s", exc)
    _rs = module
    return module


def _content_key(catalog: list[Any]) -> str:
    """Content hash of the catalog. Identical content always yields an identical
    key, regardless of which assembly rebuilt the list object."""
    digest = hashlib.sha256()
    for entry in catalog:
        digest.update(entry.name.encode("utf-8", "surrogatepass"))
        digest.update(b"\x00")
        for token in entry._tokens:
            digest.update(token.encode("utf-8", "surrogatepass"))
            digest.update(b"\x00")
        digest.update(b"\x1f")
    return digest.hexdigest()


def _searcher(catalog: list[Any], rs: Any) -> Any:
    """Return a cached native searcher for this catalog content.

    Fast path: consecutive queries normally reuse the SAME catalog list object
    within one assembly, so a weakref identity check avoids re-hashing thousands
    of tokens per query. If the list was rebuilt, the content hash still finds
    the native index, preserving the stateless-catalog invariant.
    """
    global _last_catalog, _last_key, _last_searcher
    with _lock:
        if _last_searcher is not None and _last_catalog is catalog:
            return _last_searcher

        key = _content_key(catalog)
        if key == _last_key and _last_searcher is not None:
            _last_catalog = catalog
            return _last_searcher

        searcher = _cache.get(key)
        if searcher is None:
            searcher = rs.PySearcher([(e.name, list(e._tokens)) for e in catalog])
            _cache[key] = searcher
            while len(_cache) > _CACHE_SIZE:
                _cache.popitem(last=False)
        else:
            _cache.move_to_end(key)

        _last_catalog = catalog
        _last_key = key
        _last_searcher = searcher
        return searcher


def search(catalog: list[Any], query: str, limit: int) -> Optional[list[int]]:
    """Return ranked catalog indices, or ``None`` to use the Python fallback."""
    if not enabled() or not catalog or limit <= 0:
        return None
    rs = _rust_module()
    if rs is None:
        return None
    try:
        return _searcher(catalog, rs).search(query, limit)
    except Exception as exc:
        # Bridge calls must never fail because of an optional accelerator.
        logger.debug("Rust tool-search failed; falling back to Python: %s", exc)
        return None


def cache_size() -> int:
    """Testing/observability helper."""
    with _lock:
        return len(_cache)


def clear_cache() -> None:
    """Testing/observability helper."""
    global _last_catalog, _last_key, _last_searcher
    with _lock:
        _cache.clear()
        _last_catalog = None
        _last_key = None
        _last_searcher = None
