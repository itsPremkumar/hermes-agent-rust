"""Freshness guard for the F9-localization / message-copy pure decision core.

Re-derives every case from the pinned real Python/TS/YAML sources in
``gen_gateway_i18n_fixtures.py`` and compares it with the committed fixture. The
Rust replay is ``rust/hermes_backend/tests/gateway_i18n_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_i18n_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_i18n.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the pinned-Python harness."""
    assert _committed() == gen.build_fixture()


def test_fixture_is_deterministic() -> None:
    assert gen.build_fixture() == gen.build_fixture()


def test_fortyfour_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-i18n-v1"
    assert "no env" in data["partial"]
    assert len(cases) == 44
    assert len({case["id"] for case in cases}) == 44

    prefixes = {
        "resolve": 0, "validate": 0, "message": 0,
        "plural": 0, "format": 0, "copy": 0,
    }
    for case in cases:
        head = case["id"].split("_", 1)[0]
        assert head in prefixes, case["id"]
        prefixes[head] += 1
    assert prefixes == {
        "resolve": 12, "validate": 4, "message": 10,
        "plural": 4, "format": 7, "copy": 7,
    }


def test_pinned_source_constants_are_still_real() -> None:
    data = _committed()
    const = data["constants"]
    assert const["default_language"] == "en"
    assert const["surfaces"] == ["core", "tui", "desktop"]
    assert const["supported_languages"][0] == "en"
    assert len(const["supported_languages"]) == 17
    assert dict(const["aliases"])["zh-tw"] == "zh-hant"
    assert dict(const["aliases"])["pt-br"] == "pt"
    assert const["language_id_re"] == r"^[a-z]{2,3}(-[a-z0-9]{2,8})*$"
    assert const["rtl_locales"] == ["ar"]
    assert const["bundled_language_info"]["ar"] == ["العربية", True]
    assert const["plural_suffixes"] == ["_one", "_other"]
    assert dict(const["storage_codes"])["unknown"] == "storage_unavailable"


def test_unknown_keys_and_locales_fail_closed() -> None:
    by_id = _by_id(_committed())

    miss = by_id["message_core_key_miss"]["expected"]
    assert miss["message"]["status"] == "key_miss"
    assert miss["message"]["text"] == "gateway.unknown.key"
    assert miss["copy"]["disposition"] == "bare_key"

    unknown = by_id["validate_unknown_locale"]["expected"]
    assert unknown["validation"]["verdict"] == "unknown_locale"
    assert unknown["validation"]["canonical"] is None

    invalid = by_id["validate_invalid_id"]["expected"]
    assert invalid["validation"]["verdict"] == "invalid_id"

    empty = by_id["validate_empty"]["expected"]
    assert empty["validation"]["verdict"] == "empty"

    fallback = by_id["resolve_invalid_explicit_falls_to_default"]["expected"]
    assert fallback["language"]["lang"] == "en"
    assert fallback["language"]["source"] == "default"
    assert fallback["language"]["resolution"] == "fell_back_default"

    env_fallback = by_id["resolve_unknown_env_falls_to_default"]["expected"]
    assert env_fallback["language"]["lang"] == "en"
    assert env_fallback["language"]["source"] == "default"


def test_copy_separation_never_emits_user_content_or_secrets() -> None:
    by_id = _by_id(_committed())
    for cid in (
        "copy_diagnostic_secret_like_refused",
        "copy_diagnostic_user_content_refused",
    ):
        case = by_id[cid]
        detail = case["facts"]["copy"]["raw_detail"]
        verdict = case["expected"]["copy"]
        assert verdict["emits_detail"] is False
        assert detail not in json.dumps(case["expected"], ensure_ascii=False)
        assert verdict["channel"] == "diagnostic"
    assert by_id["copy_diagnostic_secret_like_refused"]["expected"]["copy"]["emitted"] == "***"
    assert (
        by_id["copy_diagnostic_user_content_refused"]["expected"]["copy"]["emitted"]
        == "<withheld>"
    )

    user = by_id["copy_user_known_bucket"]["expected"]["copy"]
    assert user["code"] == "storage_locked"
    assert user["emits_detail"] is False
    assert by_id["copy_user_unknown_bucket"]["expected"]["copy"]["code"] == "storage_unavailable"


def test_format_flags_and_plural_selects_follow_real_rules() -> None:
    by_id = _by_id(_committed())
    ar = by_id["format_ar_bundled_rtl"]["expected"]["format"]
    assert ar["rtl"] is True and ar["dir"] == "rtl" and ar["source"] == "bundled"

    pack = by_id["format_bundled_beats_pack_rtl"]["expected"]["format"]
    assert pack["rtl"] is True  # bundled endonym/rtl wins over a pack's false
    assert pack["source"] == "plugin"

    ordered = by_id["format_surfaces_ordered"]["expected"]["format"]["surfaces"]
    assert ordered == ["core", "tui", "desktop"]

    one = by_id["plural_one_explicit"]["expected"]["plural"]
    assert one == {"category": "one", "selected_key": "branch.branched_one"}
    for cid in ("plural_other_zero", "plural_other_many", "plural_other_negative"):
        assert by_id[cid]["expected"]["plural"]["category"] == "other"


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
