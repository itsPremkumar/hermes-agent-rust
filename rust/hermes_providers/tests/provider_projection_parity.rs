//! F3 provider-projection — byte-parity replay of the pure projection verdicts
//! against fixtures recorded from the pinned Python
//! (`migration/gen_provider_projection_fixtures.py`). The generator drives the
//! real `agent.provider_projection.py::splice_provider_projection` with a pure
//! `append_message` sink; this file replays the same injected facts through the
//! `hermes_providers::provider_projection` helpers.

use std::fs;
use std::path::PathBuf;

use hermes_providers::provider_projection::{
    ProjectionFacts, normalize_iterations, project, projected_row_count, projected_rows,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/provider_projection.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_provider_projection_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

/// Every recorded case: projected rows, normalized iteration value, verdict
/// kind, Python's return value and the resulting nudge counter must all agree.
#[test]
fn cases_match_python() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases array");
    assert_eq!(cases.len(), 25);

    for case in cases {
        let name = case["name"].as_str().unwrap_or("");
        let facts = ProjectionFacts {
            projected_messages: case.get("projected_messages").cloned(),
            provider_tool_iterations: case.get("provider_tool_iterations").cloned(),
        };
        let expected = &case["expected"];

        let rows = projected_rows(facts.projected_messages.as_ref());
        assert_eq!(
            Value::Array(rows.clone()),
            expected["rows"],
            "{name}: projected rows"
        );
        assert_eq!(
            projected_row_count(&facts),
            rows.len(),
            "{name}: projected row count"
        );

        assert_eq!(
            normalize_iterations(facts.provider_tool_iterations.as_ref()),
            expected["normalized"].as_i64().expect("normalized int"),
            "{name}: normalized iterations"
        );

        let verdict = project(&facts);
        assert_eq!(
            verdict.as_str(),
            expected["verdict"].as_str().unwrap_or(""),
            "{name}: verdict kind"
        );
        assert_eq!(
            verdict.spliced_count() as u64,
            expected["returned"].as_u64().expect("returned int"),
            "{name}: Python return value"
        );
        assert_eq!(
            verdict.iteration_delta(),
            expected["delta"].as_i64().expect("delta int"),
            "{name}: nudge delta"
        );

        // Python: `agent._iters_since_skill = getattr(agent, "_iters_since_skill", 0) + iterations`.
        assert_eq!(
            case["initial_counter"].as_i64().unwrap_or(0) + verdict.iteration_delta(),
            expected["after_counter"].as_i64().expect("after counter"),
            "{name}: resulting nudge counter"
        );
    }
}
