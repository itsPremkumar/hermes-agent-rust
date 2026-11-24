//! Byte-equal replay of the recorded Python billing-usage fixtures.
//!
//! Fixture source: `migration/gen_billing_usage_fixtures.py` records the pinned
//! `agent/billing_usage.py` results into `migration/fixtures/billing_usage.json`.
//! The pure core lives in `hermes_providers::billing_usage`; every input is an
//! injected fact, so no network, clock, env or credentials are consulted.

use std::fs;
use std::path::PathBuf;

use hermes_providers::billing_usage::{
    BillingUsageFacts, BillingUsageVerdict, UsageBar, billing_usage_verdict, finite, fmt_usd,
    format_renews, usage_model_from_wire, usage_model_wire,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/billing_usage.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_billing_usage_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn as_values(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn name_of(case: &Value) -> &str {
    case["name"].as_str().unwrap_or("?")
}

fn assert_bar(bar: Option<&UsageBar>, expected: &Value, name: &str) {
    match bar {
        None => assert!(expected.is_null(), "{name}: expected no bar"),
        Some(bar) => {
            assert_eq!(
                Some(bar.kind.as_str()),
                expected["kind"].as_str(),
                "{name}: kind"
            );
            assert_eq!(
                Some(bar.remaining_usd),
                expected["remaining_usd"].as_f64(),
                "{name}: remaining_usd"
            );
            assert_eq!(
                Some(bar.total_usd),
                expected["total_usd"].as_f64(),
                "{name}: total_usd"
            );
            assert_eq!(
                Some(bar.spent_usd),
                expected["spent_usd"].as_f64(),
                "{name}: spent_usd"
            );
            assert_eq!(
                bar.pct_used(),
                expected["pct_used"].as_i64(),
                "{name}: pct_used"
            );
            assert_eq!(
                Some(bar.fill_fraction()),
                expected["fill_fraction"].as_f64(),
                "{name}: fill_fraction"
            );
        }
    }
}

fn assert_verdict(verdict: &BillingUsageVerdict, expected: &Value, name: &str) {
    assert_eq!(
        Some(verdict.available),
        expected["available"].as_bool(),
        "{name}: available"
    );
    assert_eq!(
        Some(verdict.status.as_str()),
        expected["status"].as_str(),
        "{name}: status"
    );
    assert_eq!(
        verdict.plan_name.as_deref(),
        expected["plan_name"].as_str(),
        "{name}: plan_name"
    );
    assert_eq!(
        verdict.renews_at.as_deref(),
        expected["renews_at"].as_str(),
        "{name}: renews_at"
    );
    assert_eq!(
        verdict.renews_display.as_deref(),
        expected["renews_display"].as_str(),
        "{name}: renews_display"
    );
    assert_eq!(
        verdict.subscription_remaining_usd,
        expected["subscription_remaining_usd"].as_f64(),
        "{name}: subscription_remaining_usd"
    );
    assert_eq!(
        verdict.topup_remaining_usd,
        expected["topup_remaining_usd"].as_f64(),
        "{name}: topup_remaining_usd"
    );
    assert_eq!(
        verdict.total_spendable_usd,
        expected["total_spendable_usd"].as_f64(),
        "{name}: total_spendable_usd"
    );
    assert_bar(verdict.plan_bar.as_ref(), &expected["plan_bar"], name);
    assert_bar(verdict.topup_bar.as_ref(), &expected["topup_bar"], name);
    assert_eq!(
        Some(verdict.has_topup()),
        expected["has_topup"].as_bool(),
        "{name}: has_topup"
    );
}

fn facts_of(case: &Value) -> BillingUsageFacts {
    let raw = &case["facts"];
    BillingUsageFacts {
        logged_in: raw["logged_in"].as_bool().unwrap_or(false),
        window_plan: raw["window_plan"].as_bool().unwrap_or(false),
        subscription_credits_remaining: raw["subscription_credits_remaining"].clone(),
        purchased_credits_remaining: raw["purchased_credits_remaining"].clone(),
        total_usable_credits: raw["total_usable_credits"].clone(),
        plan_name: raw["plan_name"].as_str().map(str::to_string),
        renews_at: raw["renews_at"].as_str().map(str::to_string),
        monthly_credits: raw["monthly_credits"].clone(),
        paid_service_access: raw["paid_service_access"].as_bool(),
    }
}

#[test]
fn finite_parity() {
    for case in as_values(&fixtures()["finite"]) {
        let name = name_of(&case);
        assert_eq!(
            finite(&case["value"]),
            case["expected"].as_f64(),
            "{name}: finite"
        );
    }
}

#[test]
fn fmt_usd_parity() {
    for case in as_values(&fixtures()["fmt_usd"]) {
        let name = name_of(&case);
        assert_eq!(
            fmt_usd(case["value"].as_f64()),
            case["expected"].as_str().expect("display"),
            "{name}: fmt_usd"
        );
    }
}

#[test]
fn renews_parity() {
    for case in as_values(&fixtures()["renews"]) {
        let name = name_of(&case);
        assert_eq!(
            format_renews(case["value"].as_str()).as_deref(),
            case["expected"].as_str(),
            "{name}: format_renews"
        );
    }
}

#[test]
fn bar_parity() {
    for case in as_values(&fixtures()["bar"]) {
        let name = name_of(&case);
        let bar = UsageBar {
            kind: case["kind"].as_str().expect("kind").to_string(),
            remaining_usd: case["remaining_usd"].as_f64().expect("remaining"),
            total_usd: case["total_usd"].as_f64().expect("total"),
            spent_usd: case["spent_usd"].as_f64().expect("spent"),
        };
        assert_bar(Some(&bar), &case["expected"], name);
    }
}

#[test]
fn model_parity() {
    for case in as_values(&fixtures()["model"]) {
        let name = name_of(&case);
        let verdict = billing_usage_verdict(&facts_of(&case));
        assert_verdict(&verdict, &case["expected"], name);
    }
}

#[test]
fn wire_parity() {
    for case in as_values(&fixtures()["wire"]) {
        let name = name_of(&case);
        let parsed = usage_model_from_wire(&case["wire_input"]);
        match &case["expected"] {
            Value::Null => assert!(parsed.is_none(), "{name}: expected no model"),
            expected => {
                let verdict = parsed
                    .as_ref()
                    .unwrap_or_else(|| panic!("{name}: model missing"));
                assert_verdict(verdict, expected, name);
            }
        }
        let rewire = parsed
            .as_ref()
            .and_then(usage_model_wire)
            .unwrap_or(Value::Null);
        assert_eq!(rewire, case["rewire"], "{name}: rewire");
    }
}

#[test]
fn fixture_shape_counts() {
    let data = fixtures();
    let counts = [
        as_values(&data["finite"]).len(),
        as_values(&data["fmt_usd"]).len(),
        as_values(&data["renews"]).len(),
        as_values(&data["bar"]).len(),
        as_values(&data["model"]).len(),
        as_values(&data["wire"]).len(),
    ];
    assert_eq!(counts, [4, 3, 6, 3, 7, 2]);
    assert_eq!(counts.iter().sum::<usize>(), 25);
}
