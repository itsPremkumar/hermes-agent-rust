"""Record deterministic F1 config-credential-values PURE-helper cases from pinned Python.

Source of truth (every expected value below comes from a real call into
``hermes_cli/config_credential_values.py``, plus the two pure helpers it imports
from ``hermes_cli/config.py``):

* ``_mask_candidate`` / ``_is_marker_word`` / ``_is_bare_mask`` /
  ``_is_masked_token`` / ``is_redacted_credential_value`` — recognizing Hermes's
  own redaction/display masks (``sk-p...7890``, ``***``, ``«redacted:sk-…»``).
* ``_is_password_name`` / ``_may_be_mask`` / ``_is_mask_write_back`` /
  ``_credential_leaves`` / ``_holds_mask`` / ``_list_item_identity`` /
  ``_split_key_path`` — the structural helpers behind the refusal gates.
* ``_check_non_ascii_credential`` — only its pure ASCII-strip transform; the
  ``stderr`` warning is not recorded.
* ``refuse_redacted_env_value`` / ``refuse_redacted_config_credentials`` /
  ``refuse_redacted_config_sets`` — their pure gates, with the three seams that
  read external state replaced by injected facts: ``_masks_of`` (the
  ``agent.redact`` maskers), ``_is_credential_env_name`` (``OPTIONAL_ENV_VARS``)
  and ``_stored_env_values`` (``.env`` / scoped process env). ``read_old()`` is
  an injected document. No file, process env, clock, network or real secret is
  touched.

Deliberately out of scope: the ``raise ValueError`` / ``ConfigValueError`` side
effects and the ``stderr`` warning. Fixture values are obvious placeholders,
never credentials.
"""

from __future__ import annotations

import io
import json
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config as config
import hermes_cli.config_credential_values as ccv

OUT = Path(__file__).resolve().parent / "fixtures" / "config_credential_values.json"

# Placeholders only — these strings are not, and never were, secrets.
FAKE_KEY = "sk-proj-FAKEFAKEFAKEFAKE1234"
FAKE_PWD = "MySecret2026!"

# Injected `_masks_of` results (sorted for deterministic JSON). Membership is all
# the decision uses, so sorting loses nothing.
MASKS_OF: dict[str, list[str]] = {
    value: sorted(ccv._masks_of(value)) for value in (FAKE_KEY, FAKE_PWD)
}


def case(kind: str, expected, **fields) -> dict:
    return {"kind": kind, **fields, "expected": expected}


def verdict(facts: dict) -> dict:
    """Compose the pure verdict using the real Python helpers and injected seams."""
    key = facts["key"]
    value = facts["value"]
    shapes = facts.get("shapes", True)
    masks_of = {name: set(forms) for name, forms in facts["masks_of"].items()}
    stored = facts["stored_env_values"]

    def masks_for(values, target):
        out: set[str] = set()
        for old in values:
            if old == target:
                continue
            if isinstance(old, str):
                out |= masks_of.get(old, set())
        return out

    candidate = ccv._mask_candidate(value)
    password = ccv._is_password_name(key)
    may = ccv._may_be_mask(key, value)
    write_back = ccv._is_mask_write_back(key, value, stored)
    refuse_env = may and facts["is_credential_env_name"] and write_back

    def build_sets(sets):
        doc: dict = {}
        for dotted, val in sets.items():
            *parents, leaf = config._split_key_path(dotted) or [dotted]
            node = doc
            for part in parents:
                child = node.setdefault(part, {})
                node = child if isinstance(child, dict) else {}
            node[leaf] = val
        return doc

    def bad_paths(doc):
        masked = [l for l in ccv._credential_leaves(doc) if ccv._may_be_mask(l[0], l[2])]
        on_disk: dict[tuple, list] = {}
        for _, where, old in ccv._credential_leaves(facts["old_doc"]):
            on_disk.setdefault(where, []).append(old)
        bad = []
        for path, where, old_value in masked:
            values = on_disk.get(where, ())
            if old_value not in values and ccv._is_mask_write_back(path, old_value, values):
                bad.append(path)
        return bad

    config_bad = bad_paths(facts["new_doc"])
    sets_bad = bad_paths(build_sets(facts["sets"]))

    masked_paths = [
        leaf[0]
        for leaf in ccv._credential_leaves(facts["new_doc"])
        if ccv._may_be_mask(leaf[0], leaf[2])
    ]
    with redirect_stderr(io.StringIO()):  # warning is a side effect, not part of the verdict
        sanitized = ccv._check_non_ascii_credential(key, value) if isinstance(value, str) else ""
    return {
        "mask_candidate": candidate,
        "is_marker_word": ccv._is_marker_word(candidate),
        "is_bare_mask": ccv._is_bare_mask(candidate, shapes=shapes),
        "is_masked_token": ccv._is_masked_token(candidate, shapes),
        "is_redacted": ccv.is_redacted_credential_value(value, shapes=shapes),
        "is_password_name": password,
        "may_be_mask": may,
        "is_mask_write_back": write_back,
        "would_refuse_env": refuse_env,
        "masked_paths": masked_paths,
        "bad_paths": config_bad,
        "would_refuse_config": bool(config_bad),
        "holds_mask": any(ccv._holds_mask(v, k) for k, v in facts["sets"].items()),
        "sets_bad_paths": sets_bad,
        "would_refuse_sets": bool(sets_bad),
        "sanitized": sanitized,
    }


def verdict_case(facts: dict) -> dict:
    return case("credential_value_verdict", verdict(facts), facts=facts)


def main() -> None:
    cases: list[dict] = []

    cases.append(case("mask_candidate", ccv._mask_candidate("  'sk-****WXYZ'  "), value="  'sk-****WXYZ'  "))
    cases.append(case("mask_candidate", ccv._mask_candidate("${MY_API_KEY}"), value="${MY_API_KEY}"))
    cases.append(case("mask_candidate", ccv._mask_candidate(12345), value=12345))

    cases.append(case("is_marker_word", ccv._is_marker_word("[REDACTED]"), candidate="[REDACTED]"))
    cases.append(case("is_marker_word", ccv._is_marker_word("MyRedactedPassword123!"), candidate="MyRedactedPassword123!"))
    cases.append(case("is_marker_word", ccv._is_marker_word("****redacted****"), candidate="****redacted****"))

    cases.append(case("is_bare_mask", ccv._is_bare_mask("sk-pro...WXYZ", shapes=True), candidate="sk-pro...WXYZ", shapes=True))
    cases.append(case("is_bare_mask", ccv._is_bare_mask("sk-pro...WXYZ", shapes=False), candidate="sk-pro...WXYZ", shapes=False))

    cases.append(case("is_masked_token", ccv._is_masked_token("sk-****WXYZ", True), candidate="sk-****WXYZ", shapes=True))
    cases.append(case("is_masked_token", ccv._is_masked_token("realkey1234", True), candidate="realkey1234", shapes=True))

    cases.append(case("is_redacted_credential_value", ccv.is_redacted_credential_value("*** sk-pro...WXYZ"), value="*** sk-pro...WXYZ", shapes=True))
    cases.append(case("is_redacted_credential_value", ccv.is_redacted_credential_value(FAKE_KEY), value=FAKE_KEY, shapes=True))

    cases.append(case("is_password_name", ccv._is_password_name("dashboard.basic_auth.password"), key="dashboard.basic_auth.password"))
    cases.append(case("is_password_name", ccv._is_password_name("api_key"), key="api_key"))

    cases.append(case("may_be_mask", ccv._may_be_mask("SUDO_PASSWORD", "Hello...2026"), key="SUDO_PASSWORD", value="Hello...2026"))

    cases.append(case("list_item_identity", ccv._list_item_identity({"name": "provider-a", "api_key": "x"}), item={"name": "provider-a", "api_key": "x"}))

    holds_doc = {"providers": {"x": {"api_key": "***"}}}
    cases.append(case("holds_mask", ccv._holds_mask(holds_doc, "root"), value=holds_doc, key="root"))

    with redirect_stderr(io.StringIO()):  # capture the warning; only the transform is recorded
        sanitized = ccv._check_non_ascii_credential("MY_KEY", "sk-proj-ABC…DEF")
    cases.append(case("sanitize_non_ascii_credential", sanitized, value="sk-proj-ABC…DEF"))

    mask_forms = MASKS_OF[FAKE_KEY]
    cases.append(case("mask_write_back", ccv._is_mask_write_back("SUDO_PASSWORD", "sk-p...1234", [FAKE_KEY]), key="SUDO_PASSWORD", value="sk-p...1234", masks=mask_forms))

    # Composed verdicts: a stored-mask write-back refusal on a password env name.
    cases.append(verdict_case({
        "key": "SUDO_PASSWORD",
        "value": "sk-p...1234",
        "shapes": True,
        "is_credential_env_name": True,
        "stored_env_values": [FAKE_KEY],
        "new_doc": {},
        "old_doc": {},
        "sets": {},
        "masks_of": MASKS_OF,
    }))
    # Same value with no stored secret to compare against: a real password may hold `...`.
    cases.append(verdict_case({
        "key": "SUDO_PASSWORD",
        "value": "sk-p...1234",
        "shapes": True,
        "is_credential_env_name": True,
        "stored_env_values": [],
        "new_doc": {},
        "old_doc": {},
        "sets": {},
        "masks_of": MASKS_OF,
    }))
    # Whole-document write-back: a mask at a new custom-provider location.
    cases.append(verdict_case({
        "key": "custom_providers.0.api_key",
        "value": "sk-p...1234",
        "shapes": True,
        "is_credential_env_name": False,
        "stored_env_values": [],
        "new_doc": {"custom_providers": [{"name": "one", "api_key": "sk-p...1234"}]},
        "old_doc": {"custom_providers": [{"name": "one", "api_key": FAKE_KEY}]},
        "sets": {},
        "masks_of": MASKS_OF,
    }))
    # Keyed writes: `model.api_key` set to a mask of the value already on disk.
    cases.append(verdict_case({
        "key": "model.api_key",
        "value": "sk-p...1234",
        "shapes": True,
        "is_credential_env_name": False,
        "stored_env_values": [],
        "new_doc": {},
        "old_doc": {"model": {"api_key": FAKE_KEY}},
        "sets": {"model.api_key": "sk-p...1234"},
        "masks_of": MASKS_OF,
    }))
    # Benign verdict: a real-looking placeholder credential everywhere.
    cases.append(verdict_case({
        "key": "api_key",
        "value": FAKE_KEY,
        "shapes": True,
        "is_credential_env_name": True,
        "stored_env_values": [],
        "new_doc": {"model": {"api_key": FAKE_KEY}},
        "old_doc": {"model": {"api_key": FAKE_KEY}},
        "sets": {},
        "masks_of": MASKS_OF,
    }))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
