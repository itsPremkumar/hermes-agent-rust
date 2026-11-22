//! F5 CLI — parity tests for the remaining catalogued top-level commands.
//!
//! Replays the Python-side contract recorded in `cli_dispatch.json` (generated
//! by `migration/gen_cli_dispatch_fixtures.py`) against the native dispatcher.
//! Fact-backed commands render only caller-supplied lines; unserved variants
//! and live-only commands are `NotImplemented` with no output. The dispatcher
//! never opens a browser, runs a chat/REPL, changes credentials, writes config,
//! extracts a backup or touches the ESTOP sentinel.

use std::collections::BTreeMap;
use std::path::PathBuf;

use hermes_backend::cli::{self, CliContext, CliError, OutcomeKind};
use hermes_contracts::cli_catalog::SUBCOMMANDS;
use serde_json::Value;

static FIXTURE: &str = include_str!("../../../migration/fixtures/cli_dispatch.json");

fn contract() -> Value {
    serde_json::from_str(FIXTURE).expect("cli_dispatch.json must be valid JSON")
}

fn cases() -> Vec<Value> {
    contract()["cases"]
        .as_array()
        .expect("cli_dispatch.json.cases is an array")
        .clone()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("expected an array of strings")
        .iter()
        .map(|entry| entry.as_str().expect("expected a string").to_string())
        .collect()
}

fn ctx() -> CliContext {
    CliContext {
        home: PathBuf::from("/tmp/hermes-cli-f5-test"),
        profile: Some("work".to_string()),
        model: "test-model".to_string(),
        max_turns: 12,
        tool_count: 4,
        config_path: None,
        tool_specs: vec![
            ("echo".to_string(), "Echo the provided text.".to_string()),
            (
                "current_time".to_string(),
                "Return the current time.".to_string(),
            ),
        ],
        usage_facts: None,
        insights_facts: None,
        injected_facts: None,
    }
}

/// A context with one canonical command's facts injected. No other facts are
/// supplied, so a wrong key still fails closed with `NoFacts`.
fn ctx_with_fact(key: &str, lines: &[&str]) -> CliContext {
    let mut context = ctx();
    let mut facts = BTreeMap::new();
    facts.insert(
        key.to_string(),
        lines.iter().map(|line| line.to_string()).collect(),
    );
    context.injected_facts = Some(facts);
    context
}

fn label(command: &str, args: &[String]) -> String {
    match args.first() {
        Some(first) => format!("{command} {first}"),
        None => command.to_string(),
    }
}

#[test]
fn fixture_covers_exactly_the_18_catalogued_commands() {
    let data = contract();
    assert_eq!(data["schema"].as_str(), Some("hermes-cli-dispatch-f5-v1"));
    assert_eq!(data["case_count"].as_u64(), Some(18));
    assert_eq!(
        data["catalog_count"].as_u64(),
        Some(SUBCOMMANDS.len() as u64),
        "fixture catalog count must track the mirrored catalog"
    );

    let cases = cases();
    assert_eq!(cases.len(), 18);
    let expected = [
        "browser",
        "chat",
        "clipboard",
        "codex-runtime",
        "computer-use",
        "console",
        "desktop",
        "gui",
        "import",
        "login",
        "logout",
        "memory-graph",
        "pause",
        "prompt-size",
        "resume",
        "setup",
        "whatsapp",
        "whatsapp-cloud",
    ];
    for name in expected {
        assert!(
            cases
                .iter()
                .any(|case| case["command"].as_str() == Some(name)),
            "fixture is missing {name}"
        );
        assert!(SUBCOMMANDS.contains(&name), "{name} must be catalogued");
    }

    let fact_backed = cases
        .iter()
        .filter(|case| case["kind"].as_str() == Some("fact_backed"))
        .count();
    let status_only = cases
        .iter()
        .filter(|case| case["kind"].as_str() == Some("status_only"))
        .count();
    assert_eq!(fact_backed, 9, "nine read-only fact-backed commands");
    assert_eq!(status_only, 9, "nine live-only status-only commands");
}

#[test]
fn every_catalogued_command_has_a_dispatch_route() {
    // No catalogued top-level command may fall through as UnknownCommand.
    for name in SUBCOMMANDS {
        let result = cli::dispatch(name, &[], &ctx());
        if let Err(CliError::UnknownCommand(_)) = result {
            panic!("{name} is catalogued but unknown to the dispatcher");
        }
    }
}

#[test]
fn fact_backed_forms_render_only_injected_lines() {
    for case in cases() {
        if case["kind"].as_str() != Some("fact_backed") {
            continue;
        }
        let name = case["command"].as_str().expect("command").to_string();
        let args = strings(&case["served_args"]);
        match case["facts_key"].as_str() {
            Some(key) => {
                let context = ctx_with_fact(key, &["alpha", "beta"]);
                let out = cli::dispatch(&name, &args, &context)
                    .unwrap_or_else(|err| panic!("{name} is served: {err:?}"));
                assert_eq!(out.kind, OutcomeKind::Served, "{name}");
                assert_eq!(out.command, name, "{name}");
                assert_eq!(out.render(), "alpha\nbeta\n", "{name}");
            }
            None => {
                // prompt-size: pure calculation over injected tool specs, so it
                // needs no injected facts; a bare call is still served.
                let out = cli::dispatch(&name, &args, &ctx())
                    .unwrap_or_else(|err| panic!("{name} is served: {err:?}"));
                assert_eq!(out.kind, OutcomeKind::Served, "{name}");
                assert_eq!(out.command, name, "{name}");
                assert!(out.render().contains("tools: 2\n"), "{name}");
            }
        }
    }
}

#[test]
fn fact_backed_forms_without_facts_are_typed_errors() {
    for case in cases() {
        if case["kind"].as_str() != Some("fact_backed") {
            continue;
        }
        let Some(key) = case["facts_key"].as_str() else {
            continue; // prompt-size is a pure calculation, not fact-backed
        };
        let name = case["command"].as_str().expect("command").to_string();
        let args = strings(&case["served_args"]);
        let err = cli::dispatch(&name, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing == key),
            "{name}: got {err:?}"
        );
    }
}

#[test]
fn fact_backed_probe_variants_are_not_implemented_even_with_facts() {
    for case in cases() {
        if case["kind"].as_str() != Some("fact_backed") {
            continue;
        }
        let name = case["command"].as_str().expect("command").to_string();
        let args = strings(&case["probe_args"]);
        let expected = label(&name, &args);
        let key = case["facts_key"].as_str().unwrap_or(name.as_str());
        for context in [ctx(), ctx_with_fact(key, &["x"])] {
            let out = cli::dispatch(&name, &args, &context)
                .unwrap_or_else(|err| panic!("{expected} is catalogued: {err:?}"));
            assert_eq!(out.kind, OutcomeKind::NotImplemented, "{expected}");
            assert_eq!(out.command, expected, "{expected}");
            assert!(out.lines.is_empty(), "{expected} must not fabricate output");
            assert_eq!(out.render(), "", "{expected}");
        }
    }
}

#[test]
fn status_only_commands_never_run_or_render_facts() {
    for case in cases() {
        if case["kind"].as_str() != Some("status_only") {
            continue;
        }
        let name = case["command"].as_str().expect("command").to_string();
        // Injecting facts must not change a status-only outcome: rendering them
        // would claim a run that the dispatcher never performed.
        let context = ctx_with_fact(&name, &["injected", "lines"]);
        for args in [Vec::<String>::new(), strings(&case["probe_args"])] {
            let expected = label(&name, &args);
            let out = cli::dispatch(&name, &args, &context)
                .unwrap_or_else(|err| panic!("{expected} is catalogued: {err:?}"));
            assert_eq!(out.kind, OutcomeKind::NotImplemented, "{expected}");
            assert_eq!(out.command, expected, "{expected}");
            assert!(out.lines.is_empty(), "{expected} must not fabricate output");
            assert!(!out.render().contains("injected"), "{expected}");
            assert_eq!(out.render(), "", "{expected}");
        }
    }
}

#[test]
fn browser_close_profile_is_status_only() {
    let out =
        cli::dispatch("browser", &["close-profile".into()], &ctx()).expect("browser is catalogued");
    assert_eq!(out.kind, OutcomeKind::NotImplemented);
    assert_eq!(out.command, "browser close-profile");
    assert!(out.lines.is_empty(), "no destructive browser close");
    assert_eq!(out.render(), "");
}

#[test]
fn clipboard_projection_never_writes_a_file() {
    let dir = std::env::temp_dir().join(format!("hermes-f5-clipboard-{}", std::process::id()));
    let png = dir.join("clip.png");

    let context = ctx_with_fact("clipboard", &["image: png", "bytes: 42"]);
    let out = cli::dispatch("clipboard", &["image".into()], &context).expect("served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.render(), "image: png\nbytes: 42\n");

    let args = vec![
        "image".to_string(),
        "--out".to_string(),
        png.to_string_lossy().into_owned(),
    ];
    let out = cli::dispatch("clipboard", &args, &context).expect("variant is catalogued");
    assert_eq!(out.kind, OutcomeKind::NotImplemented);
    assert_eq!(out.command, "clipboard image");
    assert!(!png.exists(), "the dispatcher never writes a clipboard PNG");
}

#[test]
fn pause_and_resume_projections_never_touch_the_estop_sentinel() {
    for name in ["pause", "resume"] {
        let context = ctx_with_fact(name, &["state: read-only projection"]);
        let out = cli::dispatch(name, &[], &context).expect("served");
        assert_eq!(out.kind, OutcomeKind::Served, "{name}");
        assert_eq!(out.render(), "state: read-only projection\n", "{name}");

        let args = vec!["--reason".to_string()];
        let out = cli::dispatch(name, &args, &context).expect("variant is catalogued");
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{name}");
        assert_eq!(out.command, format!("{name} --reason"));
        assert!(out.lines.is_empty(), "{name} must not fabricate output");
    }
    assert!(
        !PathBuf::from("/tmp/hermes-cli-f5-test/ESTOP").exists(),
        "the dispatcher never writes an ESTOP sentinel"
    );
}

#[test]
fn prompt_size_other_flags_are_not_implemented() {
    let out = cli::dispatch(
        "prompt-size",
        &["--platform".into(), "telegram".into()],
        &ctx(),
    )
    .expect("catalogued variant is not an error");
    assert_eq!(out.kind, OutcomeKind::NotImplemented);
    assert_eq!(out.command, "prompt-size --platform");
    assert!(out.lines.is_empty());
}
