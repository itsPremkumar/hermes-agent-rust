//! F5-REAL-CLI — parity tests for the native dispatcher.
//!
//! Pins the exact machine output for the commands the Rust backend genuinely
//! serves, verifies config writes stay inside an explicitly injected path
//! (never the real home), and proves that catalogued-but-unimplemented
//! commands yield `NotImplemented` with no fabricated output.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use hermes_backend::cli::{self, CliContext, CliError, OutcomeKind};
use hermes_contracts::cli_catalog::SUBCOMMANDS;
use hermes_contracts::config_keys::CONFIG_KEYS;

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

/// A unique directory under the OS temp root. Every test owns and removes it;
/// nothing here touches the real user home.
fn temp_dir(tag: &str) -> PathBuf {
    let unique = format!(
        "hermes-cli-{tag}-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    );
    let path = std::env::temp_dir().join(unique);
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

fn ctx() -> CliContext {
    CliContext {
        home: PathBuf::from("/tmp/hermes-cli-test"),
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
            (
                "read_file".to_string(),
                "Read a text file with line numbers.".to_string(),
            ),
            (
                "write_file".to_string(),
                "Write content to a file.".to_string(),
            ),
        ],
    }
}

#[test]
fn version_output_is_exact() {
    let out = cli::dispatch("version", &[], &ctx()).expect("version is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "version");
    assert_eq!(
        out.render(),
        format!(
            "hermes-backend {}\nhome: /tmp/hermes-cli-test\nmodel: test-model\nmax turns: 12\ntools: 4\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn tools_output_is_the_full_name_and_description_listing() {
    let out = cli::dispatch("tools", &[], &ctx()).expect("tools is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "tools");
    assert_eq!(
        out.render(),
        concat!(
            "echo\n  Echo the provided text.\n",
            "current_time\n  Return the current time.\n",
            "read_file\n  Read a text file with line numbers.\n",
            "write_file\n  Write content to a file.\n",
        )
    );
}

#[test]
fn status_output_is_exact() {
    let out = cli::dispatch("status", &[], &ctx()).expect("status is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "status");
    assert_eq!(
        out.render(),
        "home: /tmp/hermes-cli-test\nprofile: work\nmodel: test-model\ntools: 4\n"
    );
}

#[test]
fn status_without_profile_defaults() {
    let mut context = ctx();
    context.profile = None;
    let out = cli::dispatch("status", &[], &context).expect("status is served");
    assert!(out.render().contains("profile: default\n"));
}

#[test]
fn help_lists_all_mirrored_subcommands_and_native_commands() {
    assert_eq!(SUBCOMMANDS.len(), 75, "mirrored catalog has 75 subcommands");
    let out = cli::dispatch("help", &[], &ctx()).expect("help is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "help");

    let mut expected = vec![format!("commands: {}", SUBCOMMANDS.len())];
    expected.extend(SUBCOMMANDS.iter().map(|name| format!("  {name}")));
    expected.push(
        "served natively: version, status, tools, sessions, config get, config set, \
         config unset, model, doctor, help"
            .to_string(),
    );
    assert_eq!(out.lines, expected);
}

#[test]
fn config_get_known_key_is_read_only_not_set() {
    assert_eq!(CONFIG_KEYS.len(), 1_141, "mirrored catalog has 1,141 keys");
    let key = CONFIG_KEYS[0].0;
    let out =
        cli::dispatch("config", &["get".into(), key.into()], &ctx()).expect("known key is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "config");
    assert_eq!(out.lines.len(), 1);
    assert!(
        out.lines[0].starts_with(&format!("{key} = <not set>")),
        "unexpected config output: {}",
        out.lines[0]
    );
}

#[test]
fn config_get_unknown_key_errors() {
    let err = cli::dispatch("config", &["get".into(), "does.not.exist".into()], &ctx())
        .expect_err("unknown key is a typed error");
    assert!(matches!(err, CliError::UnknownConfigKey(_)), "got {err:?}");
}

#[test]
fn config_set_writes_only_to_the_injected_path() {
    let dir = temp_dir("set");
    let home = dir.join("home"); // must never be written
    let config = dir.join("config.yaml");
    fs::write(&config, "# native config\nmodel: old-model\n").expect("seed config");

    let mut context = ctx();
    context.home = home.clone();
    context.config_path = Some(config.clone());

    let out = cli::dispatch(
        "config",
        &["set".into(), "model".into(), "new-model".into()],
        &context,
    )
    .expect("config set is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(
        out.render(),
        format!("set model = new-model in {}\n", config.display())
    );
    assert_eq!(
        fs::read_to_string(&config).expect("config readable"),
        "# native config\nmodel: new-model\n"
    );
    assert!(!home.exists(), "dispatcher must not create/write the home");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn config_set_appends_a_missing_key() {
    let dir = temp_dir("add");
    let config = dir.join("config.yaml");
    fs::write(&config, "# native config\n").expect("seed config");

    let mut context = ctx();
    context.config_path = Some(config.clone());
    cli::dispatch(
        "config",
        &["set".into(), "model".into(), "gpt-x".into()],
        &context,
    )
    .expect("config set is served");
    assert_eq!(
        fs::read_to_string(&config).expect("config readable"),
        "# native config\nmodel: gpt-x\n"
    );

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn config_set_without_injected_path_is_a_typed_error() {
    let err = cli::dispatch(
        "config",
        &["set".into(), "model".into(), "x".into()],
        &ctx(),
    )
    .expect_err("no config path is a typed error");
    assert!(matches!(err, CliError::NoConfigPath), "got {err:?}");
}

#[test]
fn config_set_unknown_key_errors() {
    let dir = temp_dir("badkey");
    let mut context = ctx();
    context.config_path = Some(dir.join("config.yaml"));
    let err = cli::dispatch(
        "config",
        &["set".into(), "does.not.exist".into(), "x".into()],
        &context,
    )
    .expect_err("unknown key is a typed error");
    assert!(matches!(err, CliError::UnknownConfigKey(_)), "got {err:?}");
    assert!(!dir.join("config.yaml").exists(), "no file on rejection");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn config_unset_removes_only_the_target_key() {
    let dir = temp_dir("unset");
    let config = dir.join("config.yaml");
    fs::write(&config, "# native config\nmodel: old\nother: keep\n").expect("seed config");

    let mut context = ctx();
    context.config_path = Some(config.clone());
    let out = cli::dispatch("config", &["unset".into(), "model".into()], &context)
        .expect("config unset is served");
    assert_eq!(
        out.render(),
        format!("unset model: removed in {}\n", config.display())
    );
    assert_eq!(
        fs::read_to_string(&config).expect("config readable"),
        "# native config\nother: keep\n"
    );

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn config_unset_without_injected_path_is_a_typed_error() {
    let err = cli::dispatch("config", &["unset".into(), "model".into()], &ctx())
        .expect_err("no config path is a typed error");
    assert!(matches!(err, CliError::NoConfigPath), "got {err:?}");
}

#[test]
fn model_output_notes_the_missing_catalog() {
    let out = cli::dispatch("model", &[], &ctx()).expect("model is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "model");
    assert_eq!(
        out.render(),
        "model: test-model\ncatalog: unavailable (no mirrored model metadata catalog; name not validated)\n"
    );

    let with_arg = cli::dispatch("model", &["requested-model".into()], &ctx())
        .expect("model with an argument is served");
    assert_eq!(
        with_arg.render(),
        "requested: requested-model\nmodel: test-model\ncatalog: unavailable (no mirrored model metadata catalog; name not validated)\n"
    );
}

#[test]
fn doctor_reports_only_real_checks() {
    let dir = temp_dir("doctor");
    let home = dir.join("home");
    let config = dir.join("config.yaml");
    fs::write(&config, "model: test-model\n").expect("seed config");

    let mut context = ctx();
    context.home = home.clone();
    context.config_path = Some(config.clone());
    let out = cli::dispatch("doctor", &[], &context).expect("doctor is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "doctor");

    let sessions = home.join("profiles").join("work").join("sessions");
    assert_eq!(
        out.render(),
        format!(
            "config: readable ({})\nsessions: creatable ({})\ntools: 4\n",
            config.display(),
            sessions.display()
        )
    );
    assert!(sessions.is_dir(), "doctor really created the sessions dir");
    assert!(
        !out.render().contains("http"),
        "doctor runs no network checks"
    );

    // With no injected path the config check is honestly skipped.
    context.config_path = None;
    let no_path = cli::dispatch("doctor", &[], &context).expect("doctor is served");
    assert!(no_path.lines[0] == "config: no path injected (skipped)");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn catalogued_but_unimplemented_command_is_not_fabricated() {
    // `gateway` is in the mirrored 75 subcommands but has no native handler.
    assert!(SUBCOMMANDS.contains(&"gateway"));
    let out = cli::dispatch("gateway", &[], &ctx()).expect("catalogued command is not an error");
    assert_eq!(out.kind, OutcomeKind::NotImplemented);
    assert_eq!(out.command, "gateway");
    assert!(out.is_not_implemented());
    assert!(out.lines.is_empty(), "no fabricated output");
    assert_eq!(out.render(), "");
}

#[test]
fn batch_b_commands_remain_not_implemented() {
    for name in ["auth", "plugins", "login", "logout"] {
        assert!(SUBCOMMANDS.contains(&name), "{name} should be catalogued");
        let out = cli::dispatch(name, &[], &ctx()).expect("catalogued command is not an error");
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{name} is unserved");
        assert!(out.lines.is_empty(), "{name} must not fabricate output");
    }
}

#[test]
fn unknown_command_is_a_typed_error() {
    let err = cli::dispatch("definitely-not-a-command", &[], &ctx())
        .expect_err("unknown command is an error");
    assert!(
        matches!(&err, CliError::UnknownCommand(name) if name == "definitely-not-a-command"),
        "got {err:?}"
    );
}
