//! F5 contract gate: the native catalogs of top-level and slash commands must
//! match the pinned Python CLI registries exactly.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::cli_catalog::{COMMANDS, SUBCOMMANDS};

#[test]
fn cli_catalog_matches_python_registries() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/cli_catalog.json");
    let text = fs::read_to_string(&path).expect("CLI catalog fixture exists");
    let fixture: serde_json::Value = serde_json::from_str(&text).expect("fixture is JSON");

    let subcommands: Vec<&str> = fixture["subcommands"]
        .as_array()
        .expect("subcommands array")
        .iter()
        .map(|v| v.as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        SUBCOMMANDS,
        subcommands.as_slice(),
        "subcommand catalog drifted"
    );

    let commands = fixture["commands"].as_array().expect("commands array");
    assert_eq!(
        COMMANDS.len(),
        commands.len(),
        "slash command count drifted"
    );
    for ((name, category, aliases, hint, cli_only, gateway_only, gate), expected) in
        COMMANDS.iter().zip(commands.iter())
    {
        assert_eq!(
            *name,
            expected["name"].as_str().unwrap_or(""),
            "command name drifted"
        );
        assert_eq!(
            *category,
            expected["category"].as_str().unwrap_or(""),
            "category drifted for {name}"
        );
        let expected_aliases: Vec<&str> = expected["aliases"]
            .as_array()
            .expect("aliases array")
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            *aliases,
            expected_aliases.as_slice(),
            "aliases drifted for {name}"
        );
        assert_eq!(
            *hint,
            expected["args_hint"].as_str().unwrap_or(""),
            "args_hint drifted for {name}"
        );
        assert_eq!(
            *cli_only,
            expected["cli_only"].as_bool().unwrap_or(false),
            "cli_only drifted for {name}"
        );
        assert_eq!(
            *gateway_only,
            expected["gateway_only"].as_bool().unwrap_or(false),
            "gateway_only drifted for {name}"
        );
        assert_eq!(
            *gate,
            expected["gateway_config_gate"].as_str(),
            "config gate drifted for {name}"
        );
    }
}
