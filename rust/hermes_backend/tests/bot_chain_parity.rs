//! F8 bot-chain / relay routing — parity for the pure decisions and decision cores.
//!
//! Replays `migration/fixtures/bot_chain.json`, generated from the real
//! `agent.bot_chain` helpers by `gen_bot_chain_fixtures.py`. Nothing here reads
//! the environment, a clock, the filesystem, the network or a config file:
//! every input is an injected fact and every identity is opaque.

use std::fs;
use std::path::PathBuf;

use hermes_backend::bot_chain::{
    BotChainFacts, BotChainVerdict, admit_send, carry_chain, envelope, hops, release, turn_start,
};
use serde::Serialize;
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/bot_chain.json");
    let text = fs::read_to_string(&path).expect("bot_chain fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn assert_value<T: Serialize>(actual: &T, expected: &Value, label: &str) {
    let produced = serde_json::to_value(actual).expect("outcome serializes");
    assert_eq!(&produced, expected, "{label}");
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = doc["cases"].as_array().expect("cases array");
    assert_eq!(all.len(), 25);
    assert_eq!(doc["schema"].as_str(), Some("hermes-bot-chain-v1"));
    assert!(doc["partial"].as_str().expect("partial").contains("no fs"));
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .starts_with("agent.bot_chain::")
    );

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let op = case["op"].as_str().expect("op");
        let facts = BotChainFacts::from_value(&case["facts"]);
        let expected = &case["expected"];

        match op {
            "hops" => {
                let actual = hops(facts.agent.turn_author.as_ref());
                assert_eq!(Value::from(actual), expected["hops"], "hops for {id}");
            }
            "envelope" => assert_value(&envelope(facts.envelope_hop), &expected["envelope"], id),
            "carry_chain" => assert_value(&carry_chain(&facts), expected, id),
            "turn_start" => assert_value(&turn_start(&facts), expected, id),
            "admit_send" => assert_value(&admit_send(&facts), expected, id),
            "release" => assert_value(&release(&facts), expected, id),
            other => panic!("unknown op {other} for {id}"),
        }
    }
}

#[test]
fn verdict_vocabulary_is_stable() {
    for (verdict, name) in [
        (BotChainVerdict::Fork, "fork"),
        (BotChainVerdict::Disabled, "disabled"),
        (BotChainVerdict::BotTurn, "bot_turn"),
        (BotChainVerdict::Machinery, "machinery"),
        (BotChainVerdict::Human, "human"),
        (BotChainVerdict::Idle, "idle"),
        (BotChainVerdict::MaxHops, "max_hops"),
        (BotChainVerdict::Admitted, "admitted"),
    ] {
        assert_eq!(verdict.as_str(), name);
        assert_eq!(
            serde_json::to_value(verdict).expect("verdict serializes"),
            Value::from(name)
        );
    }
}
