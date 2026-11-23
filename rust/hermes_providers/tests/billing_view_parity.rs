//! Byte-equal replay of the recorded Python billing-view fixtures.
//!
//! Fixture source: `migration/gen_billing_view_fixtures.py` records the pinned
//! `agent/billing_view.py` results into `migration/fixtures/billing_view.json`.
//! The pure core lives in `hermes_providers::billing_view`; every input is an
//! injected fact (payload / raw value / amount), so no network, clock, env or
//! credentials are consulted.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    BillingFacts, BillingState, billing_verdict, format_money, parse_card, parse_money,
    validate_charge_amount,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/billing_view.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_billing_view_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn as_values(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn name_of(case: &Value) -> &str {
    case["name"].as_str().unwrap_or("?")
}

#[test]
fn money_parity() {
    for case in as_values(&fixtures()["money"]) {
        let name = name_of(&case);
        let parsed = parse_money(&case["value"]);
        let expected = &case["expected"];
        assert_eq!(
            parsed.as_ref().map(|money| money.to_wire_string()),
            expected["wire"].as_str(),
            "{name}: parse_money wire"
        );
        assert_eq!(
            format_money(parsed.as_ref(), false),
            expected["display"].as_str().expect("display"),
            "{name}: format_money"
        );
        assert_eq!(
            format_money(parsed.as_ref(), true),
            expected["grouped"].as_str().expect("grouped"),
            "{name}: format_money grouped"
        );
    }
}

#[test]
fn card_display_parity() {
    for case in as_values(&fixtures()["card"]) {
        let name = name_of(&case);
        let card = parse_card(&case["raw"]).unwrap_or_else(|| panic!("{name}: malformed card"));
        let expected = &case["expected"];
        assert_eq!(
            card.masked(),
            expected["masked"].as_str().expect("masked"),
            "{name}: masked"
        );
        assert_eq!(
            card.provenance(),
            expected["provenance"].as_str(),
            "{name}: provenance"
        );
        assert_eq!(
            card.display(),
            expected["display"].as_str().expect("display"),
            "{name}: display"
        );
    }
}

#[test]
fn status_parity() {
    for case in as_values(&fixtures()["status"]) {
        let name = name_of(&case);
        let state = BillingState {
            role: case["role"].as_str().map(str::to_string),
            can_change_plan_raw: case["can_change_plan"].as_bool(),
            cli_billing_enabled: case["cli_billing_enabled"].as_bool().unwrap_or(false),
            ..BillingState::default()
        };
        let expected = &case["expected"];
        assert_eq!(
            Some(state.is_admin()),
            expected["is_admin"].as_bool(),
            "{name}: is_admin"
        );
        assert_eq!(
            Some(state.can_change_plan()),
            expected["can_change_plan"].as_bool(),
            "{name}: can_change_plan"
        );
        assert_eq!(
            Some(state.can_charge()),
            expected["can_charge"].as_bool(),
            "{name}: can_charge"
        );
    }
}

#[test]
fn validate_parity() {
    for case in as_values(&fixtures()["validate"]) {
        let name = name_of(&case);
        let min = parse_money(&case["min"]);
        let max = parse_money(&case["max"]);
        let raw = case["raw"].as_str().expect("raw string");
        let result = validate_charge_amount(raw, min.as_ref(), max.as_ref());
        let expected = &case["expected"];
        assert_eq!(Some(result.ok), expected["ok"].as_bool(), "{name}: ok");
        assert_eq!(
            result.amount_wire.as_deref(),
            expected["amount_wire"].as_str(),
            "{name}: amount_wire"
        );
        assert_eq!(
            result.error.as_deref(),
            expected["error"].as_str(),
            "{name}: error"
        );
    }
}

#[test]
fn state_verdict_parity() {
    for case in as_values(&fixtures()["state"]) {
        let name = name_of(&case);
        let facts = BillingFacts {
            payload: case["payload"].clone(),
            portal_url: case["portal_url"].as_str().map(str::to_string),
        };
        let verdict = billing_verdict(&facts);
        let expected = &case["expected"];
        assert_eq!(
            Some(verdict.logged_in),
            expected["logged_in"].as_bool(),
            "{name}: logged_in"
        );
        assert_eq!(
            Some(verdict.is_admin),
            expected["is_admin"].as_bool(),
            "{name}: is_admin"
        );
        assert_eq!(
            Some(verdict.can_change_plan),
            expected["can_change_plan"].as_bool(),
            "{name}: can_change_plan"
        );
        assert_eq!(
            Some(verdict.can_charge),
            expected["can_charge"].as_bool(),
            "{name}: can_charge"
        );
        assert_eq!(
            verdict.balance_wire.as_deref(),
            expected["balance_wire"].as_str(),
            "{name}: balance_wire"
        );
        assert_eq!(
            Some(verdict.balance_display.as_str()),
            expected["balance_display"].as_str(),
            "{name}: balance_display"
        );
        assert_eq!(
            verdict.card_masked.as_deref(),
            expected["card_masked"].as_str(),
            "{name}: card_masked"
        );
        assert_eq!(
            verdict.card_provenance.as_deref(),
            expected["card_provenance"].as_str(),
            "{name}: card_provenance"
        );
        assert_eq!(
            verdict.card_display.as_deref(),
            expected["card_display"].as_str(),
            "{name}: card_display"
        );
        assert_eq!(
            verdict.payment_method_kind.as_deref(),
            expected["payment_method_kind"].as_str(),
            "{name}: payment_method_kind"
        );
        assert_eq!(
            verdict.monthly_cap_limit_display.as_deref(),
            expected["monthly_cap_limit_display"].as_str(),
            "{name}: monthly_cap_limit_display"
        );
        assert_eq!(
            verdict.auto_reload_threshold_display.as_deref(),
            expected["auto_reload_threshold_display"].as_str(),
            "{name}: auto_reload_threshold_display"
        );
        assert_eq!(
            verdict.auto_reload_target_display.as_deref(),
            expected["auto_reload_target_display"].as_str(),
            "{name}: auto_reload_target_display"
        );
        let expected_presets_values = as_values(&expected["charge_presets_display"]);
        let expected_presets: Vec<&str> = expected_presets_values
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let presets: Vec<&str> = verdict
            .charge_presets_display
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(presets, expected_presets, "{name}: charge_presets_display");
        assert_eq!(
            verdict.min_wire.as_deref(),
            expected["min_wire"].as_str(),
            "{name}: min_wire"
        );
        assert_eq!(
            verdict.max_wire.as_deref(),
            expected["max_wire"].as_str(),
            "{name}: max_wire"
        );
        assert_eq!(
            verdict.keep_going_on_credits,
            expected["keep_going_on_credits"].as_bool(),
            "{name}: keep_going_on_credits"
        );
    }
}

#[test]
fn fixture_shape_counts() {
    let data = fixtures();
    let counts = [
        as_values(&data["money"]).len(),
        as_values(&data["card"]).len(),
        as_values(&data["status"]).len(),
        as_values(&data["validate"]).len(),
        as_values(&data["state"]).len(),
    ];
    assert_eq!(counts, [8, 4, 4, 5, 3]);
    assert_eq!(counts.iter().sum::<usize>(), 24);
}
