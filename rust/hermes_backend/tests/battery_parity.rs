//! F8 battery — parity for the pure status-bar gating decisions.
//!
//! Replays `migration/fixtures/battery.json` (generated from the real
//! `agent.battery` helpers by `gen_battery_fixtures.py`). Nothing here reads an
//! OS battery API, the environment, a clock, the filesystem or the network:
//! every input is an injected fact and every status object is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::battery::{
    BatteryFacts, BatteryStatus, BatteryVerdict, CACHE_TTL_SECONDS, GLYPH_CHARGING,
    GLYPH_DISCHARGING, RawPercent, battery_category, battery_glyph, clear_cache_decision,
    format_battery, from_raw_reading, read_battery_decision, read_battery_status,
};
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/battery.json");
    let text = fs::read_to_string(&path).expect("battery fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

fn verdict(name: &str) -> BatteryVerdict {
    [
        BatteryVerdict::Good,
        BatteryVerdict::Warn,
        BatteryVerdict::Bad,
        BatteryVerdict::Critical,
        BatteryVerdict::Dim,
        BatteryVerdict::CacheHit,
        BatteryVerdict::Refresh,
        BatteryVerdict::Cleared,
    ]
    .into_iter()
    .find(|candidate| candidate.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

fn assert_status(actual: &BatteryStatus, expected: &Value, label: &str) {
    assert_eq!(
        actual.available,
        expected["available"].as_bool().expect("available bool"),
        "{label}: available"
    );
    assert_eq!(
        actual.percent,
        expected["percent"].as_i64().map(|value| value as i32),
        "{label}: percent"
    );
    assert_eq!(
        actual.plugged,
        expected["plugged"].as_bool(),
        "{label}: plugged"
    );
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 24);
    assert_eq!(doc["schema"].as_str(), Some("hermes-battery-v1"));
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("no OS battery API")
    );
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .starts_with("agent.battery::")
    );

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = BatteryFacts::from_value(&case["facts"]);
        let expected = &case["expected"];

        // `BatteryStatus.charging`
        assert_eq!(
            facts.status.charging(),
            expected["charging"].as_bool().expect("charging bool"),
            "charging for {id}"
        );

        // `battery_category`
        let category = expected["category"].as_str().expect("category string");
        assert_eq!(
            battery_category(&facts.status).as_str(),
            category,
            "category for {id}"
        );
        assert_eq!(battery_category(&facts.status), verdict(category));

        // `battery_glyph` / `format_battery`
        assert_eq!(
            battery_glyph(&facts.status),
            expected["glyph"].as_str().expect("glyph string"),
            "glyph for {id}"
        );
        assert_eq!(
            format_battery(&facts.status),
            expected["format"].as_str().expect("format string"),
            "format for {id}"
        );

        // `_read_battery_uncached` decision core
        assert_status(
            &from_raw_reading(&facts.raw),
            &expected["from_raw"],
            &format!("from_raw for {id}"),
        );

        // `read_battery` cache decision + returned status
        let cache_hit = expected["read"]["cache_hit"]
            .as_bool()
            .expect("cache_hit bool");
        let expected_decision = if cache_hit {
            BatteryVerdict::CacheHit
        } else {
            BatteryVerdict::Refresh
        };
        assert_eq!(
            read_battery_decision(&facts.cache),
            expected_decision,
            "read decision for {id}"
        );
        assert_status(
            &read_battery_status(&facts.cache),
            &expected["read"]["status"],
            &format!("read status for {id}"),
        );

        // `clear_cache` decision core
        let cleared = expected["clear"].as_str().expect("clear string");
        assert_eq!(clear_cache_decision(&facts.cache).as_str(), cleared);
        assert_eq!(verdict(cleared), BatteryVerdict::Cleared);
    }
}

#[test]
fn category_and_glyph_follow_injected_facts() {
    let doc = fixture();

    // Discharging levels, inclusive boundaries and the good tail.
    for (id, expected) in [
        ("critical_low_discharging", BatteryVerdict::Critical),
        ("critical_boundary_10", BatteryVerdict::Critical),
        ("bad_11", BatteryVerdict::Bad),
        ("bad_boundary_20_stale_cache", BatteryVerdict::Bad),
        ("warn_21_stale_cache", BatteryVerdict::Warn),
        ("warn_boundary_50_no_cache", BatteryVerdict::Warn),
        ("good_51", BatteryVerdict::Good),
        ("good_full_100", BatteryVerdict::Good),
        ("zero_percent_negative_clamp", BatteryVerdict::Critical),
    ] {
        let facts = BatteryFacts::from_value(&find_case(&doc, id)["facts"]);
        assert_eq!(battery_category(&facts.status), expected, "{id}");
        assert_eq!(battery_glyph(&facts.status), GLYPH_DISCHARGING, "{id}");
    }

    // On AC power the level is not a concern; the glyph is still a bolt.
    for id in ["charging_low_good", "charging_full_over_clamp"] {
        let facts = BatteryFacts::from_value(&find_case(&doc, id)["facts"]);
        assert_eq!(
            battery_category(&facts.status),
            BatteryVerdict::Good,
            "{id}"
        );
        assert_eq!(battery_glyph(&facts.status), GLYPH_CHARGING, "{id}");
    }

    // Dim wins over charging/unknown, but the glyph still tracks `plugged`.
    let dim_none = BatteryFacts::from_value(&find_case(&doc, "dim_none_percent_charging")["facts"]);
    assert_eq!(battery_category(&dim_none.status), BatteryVerdict::Dim);
    assert_eq!(battery_glyph(&dim_none.status), GLYPH_CHARGING);
    assert_eq!(format_battery(&dim_none.status), "");

    let dim_off =
        BatteryFacts::from_value(&find_case(&doc, "dim_unavailable_plugged_glyph")["facts"]);
    assert_eq!(battery_category(&dim_off.status), BatteryVerdict::Dim);
    assert_eq!(battery_glyph(&dim_off.status), GLYPH_CHARGING);
    assert_eq!(format_battery(&dim_off.status), "");

    let unavail = BatteryFacts::from_value(&find_case(&doc, "unavailable_dim")["facts"]);
    assert_eq!(battery_glyph(&unavail.status), GLYPH_CHARGING);
    assert_eq!(format_battery(&unavail.status), "");
}

#[test]
fn raw_reading_covers_round_clamp_and_unavailable() {
    let doc = fixture();

    // Python's `round()` is half-to-even: 82.5 -> 82, 83.5 -> 84.
    for (id, percent) in [
        ("raw_banker_825", 82),
        ("raw_banker_835", 84),
        ("raw_banker_95", 10),
        ("raw_banker_105", 10),
        ("raw_percent_numeric_string", 82),
        ("raw_percent_over_100_string", 100),
        ("zero_percent_negative_clamp", 0),
    ] {
        let facts = BatteryFacts::from_value(&find_case(&doc, id)["facts"]);
        let status = from_raw_reading(&facts.raw);
        assert!(status.available, "{id}");
        assert_eq!(status.percent, Some(percent), "{id}");
    }

    for id in [
        "unavailable_dim",
        "dim_unavailable_plugged_glyph",
        "raw_read_exception",
    ] {
        let facts = BatteryFacts::from_value(&find_case(&doc, id)["facts"]);
        assert_eq!(
            from_raw_reading(&facts.raw),
            BatteryStatus::unavailable(),
            "{id}"
        );
    }

    let invalid = BatteryFacts::from_value(&find_case(&doc, "raw_percent_invalid_string")["facts"]);
    let invalid_status = from_raw_reading(&invalid.raw);
    assert!(invalid_status.available);
    assert_eq!(invalid_status.percent, None);

    let true_plugged =
        BatteryFacts::from_value(&find_case(&doc, "raw_plugged_true_explicit")["facts"]);
    assert_eq!(from_raw_reading(&true_plugged.raw).plugged, Some(true));
}

#[test]
fn cache_decision_uses_strict_ttl_and_use_cache() {
    let doc = fixture();

    // now - timestamp < ttl -> cached reading returned.
    for id in [
        "critical_low_discharging",
        "critical_boundary_10",
        "charging_low_good",
    ] {
        let facts = BatteryFacts::from_value(&find_case(&doc, id)["facts"]);
        assert_eq!(
            read_battery_decision(&facts.cache),
            BatteryVerdict::CacheHit,
            "{id}"
        );
        let entry = facts.cache.cached.as_ref().expect("cached entry");
        assert_eq!(
            read_battery_status(&facts.cache),
            entry.status.clone(),
            "{id}"
        );
    }

    // == ttl is NOT fresh, stale entries refresh, and use_cache=false bypasses.
    for id in [
        "bad_boundary_20_stale_cache",
        "warn_21_stale_cache",
        "warn_boundary_50_no_cache",
        "good_51",
    ] {
        let facts = BatteryFacts::from_value(&find_case(&doc, id)["facts"]);
        assert_eq!(
            read_battery_decision(&facts.cache),
            BatteryVerdict::Refresh,
            "{id}"
        );
        assert_eq!(
            read_battery_status(&facts.cache),
            facts.cache.fresh_status.clone(),
            "{id}"
        );
    }
}

#[test]
fn from_value_matches_python_defaults() {
    // Optional facts omitted entirely: Python BatteryStatus defaults
    // `percent=None`, `plugged=None`; `read_battery` defaults `use_cache=True`
    // and TTL 8.0; an absent psutil reading is not "present".
    let minimal = serde_json::json!({
        "status": {"available": true},
        "raw": {"battery_present": false},
        "cache": {}
    });
    let facts = BatteryFacts::from_value(&minimal);
    assert!(facts.status.available);
    assert_eq!(facts.status.percent, None);
    assert_eq!(facts.status.plugged, None);
    assert_eq!(facts.raw.raw_percent, RawPercent::Absent);
    assert_eq!(facts.raw.raw_plugged, None);
    assert!(facts.cache.use_cache);
    assert_eq!(facts.cache.ttl, CACHE_TTL_SECONDS);
    assert!(facts.cache.cached.is_none());
    assert_eq!(facts.cache.fresh_status, BatteryStatus::unavailable());
    assert_eq!(from_raw_reading(&facts.raw), BatteryStatus::unavailable());
}

#[test]
fn verdict_vocabulary_and_serialization_are_stable() {
    let all = [
        BatteryVerdict::Good,
        BatteryVerdict::Warn,
        BatteryVerdict::Bad,
        BatteryVerdict::Critical,
        BatteryVerdict::Dim,
        BatteryVerdict::CacheHit,
        BatteryVerdict::Refresh,
        BatteryVerdict::Cleared,
    ];
    let names = [
        "good",
        "warn",
        "bad",
        "critical",
        "dim",
        "cache_hit",
        "refresh",
        "cleared",
    ];
    for (verdict_value, name) in all.iter().zip(names) {
        assert_eq!(verdict_value.as_str(), name);
        assert_eq!(verdict(name), *verdict_value);
        // Serialization is derived so a host may send the verdict over the wire.
        let encoded = serde_json::to_string(verdict_value).expect("verdict serializes");
        assert!(encoded.starts_with('"'));
    }
}
