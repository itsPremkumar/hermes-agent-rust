//! F5-REAL-CLI — parity tests for the native dispatcher.
//!
//! Pins the exact machine output for the commands the Rust backend genuinely
//! serves, verifies config writes stay inside an explicitly injected path
//! (never the real home), and proves that catalogued-but-unimplemented
//! commands yield `NotImplemented` with no fabricated output.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use hermes_backend::cli::{
    self, CliContext, CliError, OutcomeKind, gateway_visible_commands, is_catalogued,
    resolve_slash, slash_commands_by_category,
};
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
        usage_facts: None,
        insights_facts: None,
        injected_facts: None,
    }
}

/// A context with one canonical command's facts injected. No other facts are
/// supplied, so a wrong key still fails closed with `NoFacts`.
fn ctx_with_fact(key: &str, lines: &[&str]) -> CliContext {
    let mut context = ctx();
    let mut facts = std::collections::BTreeMap::new();
    facts.insert(
        key.to_string(),
        lines.iter().map(|line| line.to_string()).collect(),
    );
    context.injected_facts = Some(facts);
    context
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
         config unset, model, doctor, help, logs, plugins list, usage, insights, \
         prompt-size, completion, verify, checkpoints list, profile list, \
         monitoring status, memory-graph stats, lsp status, egress status, security status, \
         auth status, backup list, bundles list, hooks list, skin list, vault list, \
         webhook list, pairing list, connectors list, cron list, mcp list, worktree list, \
         curator status, memory pending, journey list, debug, acp --check, \
         approvals suggest, dump, fallback list, project list, skills list, gateway status, \
         proxy status, computer-use status, moa list, dashboard --status, update --check, \
         uninstall --gui-summary, migrate xai, codex-runtime migrate --dry-run, \
         kanban list, learning list, peer list, pets list, portal info, slack manifest, \
         verify --detect-only, checkpoints status, acp --version, profile show, \
         sessions list, serve --status, send --list, \
         secrets bitwarden/onepassword status"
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
    // `chat` is in the mirrored 75 subcommands but has no native handler: it
    // launches an interactive agent turn, which this dispatcher never does.
    assert!(SUBCOMMANDS.contains(&"chat"));
    let out = cli::dispatch("chat", &[], &ctx()).expect("catalogued command is not an error");
    assert_eq!(out.kind, OutcomeKind::NotImplemented);
    assert_eq!(out.command, "chat");
    assert!(out.is_not_implemented());
    assert!(out.lines.is_empty(), "no fabricated output");
    assert_eq!(out.render(), "");
}

#[test]
fn batch_b_commands_remain_not_implemented() {
    // `auth` is now served through its `status` subcommand (see below), so it
    // is covered by the fact-backed tests instead of this unserved list.
    for name in ["plugins", "login", "logout"] {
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

#[test]
fn logs_lists_only_files_under_the_injected_home() {
    let dir = temp_dir("logs");
    let home = dir.join("home");
    let logs = home.join("logs");
    fs::create_dir_all(&logs).expect("create logs dir");
    fs::write(logs.join("agent.log"), "one\n").expect("seed log");
    fs::write(logs.join("gateway.log"), "two\nthree\n").expect("seed log");
    fs::create_dir_all(logs.join("archive")).expect("seed subdir");
    fs::write(logs.join("notes.txt"), "ignore\n").expect("seed non-log file");

    let mut context = ctx();
    context.home = home.clone();
    let out = cli::dispatch("logs", &[], &context).expect("logs is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "logs");
    assert_eq!(out.render(), "agent.log  4\ngateway.log  10\n");
    assert!(!out.render().contains("notes.txt"));
    assert!(!out.render().contains("archive"));
    assert!(!home.join("sessions").exists(), "no real-home side effects");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn logs_reads_a_named_file_from_the_injected_home() {
    let dir = temp_dir("logread");
    let home = dir.join("home");
    let logs = home.join("logs");
    fs::create_dir_all(&logs).expect("create logs dir");
    fs::write(logs.join("agent.log"), "line one\nline two\n").expect("seed log");

    let mut context = ctx();
    context.home = home;
    let out =
        cli::dispatch("logs", &["agent.log".to_string()], &context).expect("log read is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.render(), "line one\nline two\n");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn logs_rejects_traversal_and_missing_files() {
    let dir = temp_dir("logerr");
    let mut context = ctx();
    context.home = dir.join("home"); // no logs directory at all
    let traversal = cli::dispatch("logs", &["../secret".to_string()], &context)
        .expect_err("traversal is rejected");
    assert!(
        matches!(traversal, CliError::InvalidLogName(_)),
        "got {traversal:?}"
    );
    let missing = cli::dispatch("logs", &["nope.log".to_string()], &context)
        .expect_err("a missing log is a typed error");
    assert!(
        matches!(missing, CliError::LogNotFound(_)),
        "got {missing:?}"
    );

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn plugins_list_plain_matches_the_mirrored_catalog() {
    assert!(SUBCOMMANDS.contains(&"plugins"));
    let out = cli::dispatch("plugins", &["list".into(), "--plain".into()], &ctx())
        .expect("plugins list --plain is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "plugins");
    assert_eq!(
        out.lines.first().expect("at least one plugin"),
        "enabled      bundled  1.0.0    browser-browser-use"
    );
    assert!(
        out.lines
            .contains(&"not enabled  bundled  2.0.0    disk-cleanup".to_string())
    );
    assert!(
        out.lines.len() > 50,
        "mirrored catalog has many bundled plugins"
    );
}

#[test]
fn plugins_only_serves_the_plain_machine_format() {
    let bare = cli::dispatch("plugins", &[], &ctx()).expect("bare plugins is catalogued");
    assert!(bare.is_not_implemented());
    let json = cli::dispatch("plugins", &["list".into(), "--json".into()], &ctx())
        .expect("the rich/json variants are catalogued");
    assert!(json.is_not_implemented());
    assert!(json.lines.is_empty(), "no fabricated plugin JSON");
}

#[test]
fn usage_uses_only_injected_facts() {
    let mut context = ctx();
    context.usage_facts = Some(vec![
        ("requests".to_string(), "42".to_string()),
        ("tokens".to_string(), "1234".to_string()),
    ]);
    let out = cli::dispatch("usage", &[], &context).expect("usage is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "usage");
    assert_eq!(out.render(), "requests: 42\ntokens: 1234\n");

    let err = cli::dispatch("usage", &[], &ctx()).expect_err("no facts is a typed error");
    assert!(matches!(err, CliError::NoUsageFacts), "got {err:?}");
}

#[test]
fn insights_uses_only_injected_facts() {
    let mut context = ctx();
    context.insights_facts = Some(vec!["peak day: Monday".to_string(), "avg: 12".to_string()]);
    let out = cli::dispatch("insights", &[], &context).expect("insights is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "insights");
    assert_eq!(out.render(), "peak day: Monday\navg: 12\n");

    let err = cli::dispatch("insights", &[], &ctx()).expect_err("no facts is a typed error");
    assert!(matches!(err, CliError::NoInsightsFacts), "got {err:?}");
}

#[test]
fn prompt_size_is_a_pure_calculation_over_injected_tool_specs() {
    let out = cli::dispatch("prompt-size", &[], &ctx()).expect("prompt-size is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "prompt-size");
    assert_eq!(
        out.render(),
        concat!(
            "tools: 4\n",
            "tool names bytes: 35\n",
            "tool descriptions bytes: 106\n",
            "tool schema bytes: 141\n",
            "scope: tool schemas only (system prompt is not available to the dispatcher)\n",
        )
    );
}

#[test]
fn completion_generates_scripts_from_the_mirrored_catalog() {
    let out = cli::dispatch("completion", &[], &ctx()).expect("completion is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "completion");
    assert_eq!(out.lines.len(), 3);
    assert_eq!(out.lines[0], "# native hermes completion (bash)");
    assert!(out.lines[1].starts_with("_hermes_commands=\""));
    assert!(out.lines[1].contains("plugins"));
    assert_eq!(out.lines[2], "complete -W \"$_hermes_commands\" hermes");

    let fish = cli::dispatch("completion", &["fish".to_string()], &ctx())
        .expect("fish completion is served");
    assert_eq!(fish.lines[0], "complete -c hermes -f");
    assert_eq!(fish.lines.len(), 1 + SUBCOMMANDS.len());

    let zsh = cli::dispatch("completion", &["zsh".to_string()], &ctx())
        .expect("zsh completion is served");
    assert_eq!(zsh.lines[0], "#compdef hermes");
}

#[test]
fn completion_unknown_shell_is_a_typed_error() {
    let err = cli::dispatch("completion", &["powershell".to_string()], &ctx())
        .expect_err("unsupported shell is a typed error");
    assert!(matches!(err, CliError::UnsupportedShell(_)), "got {err:?}");
}

/// (top-level command, served subcommand arguments, injected-facts key).
const FACT_COMMANDS: &[(&str, &[&str], &str)] = &[
    ("verify", &[], "verify"),
    ("monitoring", &["status"], "monitoring"),
    ("memory-graph", &["stats"], "memory-graph"),
    ("lsp", &["status"], "lsp"),
    ("egress", &["status"], "egress"),
    ("security", &["status"], "security"),
];

#[test]
fn fact_backed_commands_render_only_injected_lines() {
    for (command, sub, key) in FACT_COMMANDS {
        let args: Vec<String> = sub.iter().map(|value| value.to_string()).collect();
        let context = ctx_with_fact(key, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command}");
        assert_eq!(&out.command, command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command}");
    }
}

#[test]
fn fact_backed_commands_without_facts_are_typed_errors() {
    for (command, sub, key) in FACT_COMMANDS {
        let args: Vec<String> = sub.iter().map(|value| value.to_string()).collect();
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing == key),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key also fails closed.
    let context = ctx_with_fact("verify", &["x"]);
    let err = cli::dispatch("lsp", &["status".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "lsp"),
        "got {err:?}"
    );
}

#[test]
fn fact_backed_commands_reject_unserved_subcommands() {
    let unserved: &[(&str, &[&str], &str)] = &[
        ("monitoring", &["export"], "monitoring export"),
        ("memory-graph", &[], "memory-graph"),
        ("lsp", &["servers"], "lsp servers"),
        ("egress", &[], "egress"),
        ("security", &["audit"], "security audit"),
        ("verify", &["--all"], "verify --all"),
    ];
    for (command, sub, label) in unserved {
        let args: Vec<String> = sub.iter().map(|value| value.to_string()).collect();
        // No facts are injected: an unserved subcommand must be NotImplemented
        // (never a NoFacts error, and never fabricated output).
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(&out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn checkpoints_list_reads_only_the_injected_profile_home() {
    let dir = temp_dir("checkpoints");
    let home = dir.join("home");
    let checkpoints = home.join("profiles").join("work").join("checkpoints");
    fs::create_dir_all(&checkpoints).expect("create checkpoints dir");
    fs::write(checkpoints.join("snap-b.json"), "{}").expect("seed checkpoint");
    fs::write(checkpoints.join("snap-a.json"), "{}").expect("seed checkpoint");
    fs::write(checkpoints.join(".gitkeep"), "").expect("seed hidden file");
    // A decoy at the home root must be ignored when a profile is active.
    let root = home.join("checkpoints");
    fs::create_dir_all(&root).expect("create root decoy dir");
    fs::write(root.join("decoy"), "no").expect("seed decoy");

    let mut context = ctx();
    context.home = home.clone();
    for args in [vec![], vec!["list".to_string()]] {
        let out =
            cli::dispatch("checkpoints", &args, &context).expect("checkpoints list is served");
        assert_eq!(out.kind, OutcomeKind::Served);
        assert_eq!(out.command, "checkpoints");
        assert_eq!(out.render(), "snap-a.json\nsnap-b.json\n");
        assert!(!out.render().contains("decoy"));
        assert!(!out.render().contains(".gitkeep"));
    }

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn checkpoints_list_without_profile_uses_the_home_root() {
    let dir = temp_dir("checkpoints-root");
    let home = dir.join("home");
    let checkpoints = home.join("checkpoints");
    fs::create_dir_all(&checkpoints).expect("create checkpoints dir");
    fs::write(checkpoints.join("only.json"), "{}").expect("seed checkpoint");

    let mut context = ctx();
    context.home = home;
    context.profile = None;
    let out = cli::dispatch("checkpoints", &["list".into()], &context)
        .expect("checkpoints list is served");
    assert_eq!(out.render(), "only.json\n");

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn checkpoints_unserved_subcommand_is_not_implemented() {
    let out = cli::dispatch("checkpoints", &["restore".into()], &ctx())
        .expect("catalogued subcommand is not an error");
    assert_eq!(out.kind, OutcomeKind::NotImplemented);
    assert_eq!(out.command, "checkpoints restore");
    assert!(out.lines.is_empty());
}

#[test]
fn profile_list_lists_only_live_profiles_and_marks_the_active_one() {
    let dir = temp_dir("profiles");
    let home = dir.join("home");
    let root = home.join("profiles");
    // Two live profiles (each carries an identity marker).
    fs::create_dir_all(root.join("work")).expect("create work profile");
    fs::write(root.join("work").join("config.yaml"), "model: x\n").expect("seed marker");
    fs::create_dir_all(root.join("personal")).expect("create personal profile");
    fs::write(root.join("personal").join("SOUL.md"), "hi").expect("seed marker");
    // A marker-less directory and a hidden directory must be skipped.
    fs::create_dir_all(root.join("stray")).expect("create stray dir");
    fs::create_dir_all(root.join(".hidden")).expect("create hidden dir");
    fs::write(root.join(".hidden").join(".env"), "X=1\n").expect("seed hidden marker");

    let mut context = ctx(); // profile = Some("work")
    context.home = home.clone();
    let out = cli::dispatch("profile", &["list".into()], &context).expect("profile list is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "profile");
    assert_eq!(out.render(), "personal\nwork (active)\n");
    assert!(!out.render().contains("stray"));
    assert!(!out.render().contains(".hidden"));

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn profile_list_unserved_invocation_is_not_implemented() {
    for (args, label) in [
        (vec![], "profile"),
        (vec!["delete".to_string()], "profile delete"),
    ] {
        let out =
            cli::dispatch("profile", &args, &ctx()).expect("catalogued invocation is not an error");
        assert_eq!(out.kind, OutcomeKind::NotImplemented);
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty());
    }
}

/// (top-level command, served subcommand, one unserved subcommand). Each is a
/// catalogued, read-only command whose state cannot be observed from the
/// injected home, so it renders only caller-supplied facts.
const FACT_SUB_COMMANDS: &[(&str, &str, &str)] = &[
    ("auth", "status", "list"),
    ("backup", "list", "restore"),
    ("bundles", "list", "install"),
    ("hooks", "list", "test"),
    ("skin", "list", "set"),
    ("vault", "list", "add"),
    ("webhook", "list", "add"),
    ("pairing", "list", "approve"),
];

#[test]
fn fact_backed_sub_commands_are_catalogued() {
    for (command, _, _) in FACT_SUB_COMMANDS {
        assert!(
            SUBCOMMANDS.contains(command),
            "{command} must be in the mirrored 75"
        );
    }
}

#[test]
fn fact_backed_sub_commands_render_only_injected_lines() {
    for (command, sub, _) in FACT_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let context = ctx_with_fact(command, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command}");
    }
}

#[test]
fn fact_backed_sub_commands_without_facts_are_typed_errors() {
    for (command, sub, _) in FACT_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing.as_str() == *command),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key also fails closed.
    let context = ctx_with_fact("auth", &["x"]);
    let err = cli::dispatch("vault", &["list".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key.as_str() == "vault"),
        "got {err:?}"
    );
}

#[test]
fn fact_backed_sub_commands_reject_unserved_variants() {
    for (command, _, unserved) in FACT_SUB_COMMANDS {
        let label = format!("{command} {unserved}");
        let args = vec![unserved.to_string()];
        // No facts injected: an unserved variant must be NotImplemented —
        // never a NoFacts error and never fabricated output.
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");

        // Even with facts injected, an unserved variant stays unimplemented.
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn fact_backed_sub_commands_reject_bare_invocation() {
    for (command, _, _) in FACT_SUB_COMMANDS {
        let out = cli::dispatch(command, &[], &ctx())
            .unwrap_or_else(|err| panic!("{command} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert!(out.lines.is_empty(), "{command} must not fabricate output");
    }
}

/// (top-level command, served subcommand, one unserved subcommand). Each is a
/// catalogued, read-only command whose state cannot be observed from the
/// injected home, so it renders only caller-supplied facts.
const READ_ONLY_SUB_COMMANDS: &[(&str, &str, &str)] = &[
    ("connectors", "list", "connect"),
    ("cron", "list", "add"),
    ("mcp", "list", "add"),
    ("worktree", "list", "new"),
    ("curator", "status", "run"),
    ("memory", "pending", "approve"),
    ("journey", "list", "delete"),
];

#[test]
fn read_only_sub_commands_are_catalogued() {
    for (command, _, _) in READ_ONLY_SUB_COMMANDS {
        assert!(
            SUBCOMMANDS.contains(command),
            "{command} must be in the mirrored 75"
        );
    }
}

#[test]
fn read_only_sub_commands_render_only_injected_lines() {
    for (command, sub, _) in READ_ONLY_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let context = ctx_with_fact(command, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command}");
    }
}

#[test]
fn read_only_sub_commands_without_facts_are_typed_errors() {
    for (command, sub, _) in READ_ONLY_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing.as_str() == *command),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key also fails closed.
    let context = ctx_with_fact("connectors", &["x"]);
    let err = cli::dispatch("mcp", &["list".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key.as_str() == "mcp"),
        "got {err:?}"
    );
}

#[test]
fn read_only_sub_commands_reject_unserved_variants() {
    for (command, _, unserved) in READ_ONLY_SUB_COMMANDS {
        let label = format!("{command} {unserved}");
        let args = vec![unserved.to_string()];
        // No facts injected: an unserved variant must be NotImplemented —
        // never a NoFacts error and never fabricated output.
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");

        // Even with facts injected, an unserved variant stays unimplemented.
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn read_only_sub_commands_reject_bare_invocation() {
    for (command, _, _) in READ_ONLY_SUB_COMMANDS {
        let out = cli::dispatch(command, &[], &ctx())
            .unwrap_or_else(|err| panic!("{command} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert!(out.lines.is_empty(), "{command} must not fabricate output");
    }
}

#[test]
fn debug_renders_only_injected_facts() {
    assert!(SUBCOMMANDS.contains(&"debug"));
    let context = ctx_with_fact("debug", &["version: 1", "keys: 42"]);
    let out = cli::dispatch("debug", &[], &context).expect("debug is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "debug");
    assert_eq!(out.render(), "version: 1\nkeys: 42\n");

    let err = cli::dispatch("debug", &[], &ctx()).expect_err("no facts is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "debug"),
        "got {err:?}"
    );

    let upload = cli::dispatch("debug", &["upload".into()], &ctx())
        .expect("catalogued debug variant is not an error");
    assert!(upload.is_not_implemented());
    assert_eq!(upload.command, "debug upload");
    assert!(upload.lines.is_empty(), "no fabricated debug output");
}

// ── Next batch of read-only CLI commands (injected facts only) ─────────────

/// (top-level command, served subcommand, one unserved subcommand). Each is a
/// catalogued, read-only command whose state cannot be observed from the
/// injected home, so it renders only caller-supplied facts. `acp` uses a
/// flag-like subcommand (`--check`), which the dispatcher treats as the served
/// argument exactly like the others.
const NEW_FACT_SUB_COMMANDS: &[(&str, &str, &str)] = &[
    ("fallback", "list", "add"),
    ("skills", "list", "install"),
    ("project", "list", "create"),
    ("approvals", "suggest", "test"),
    ("acp", "--check", "--setup"),
];

#[test]
fn new_fact_sub_commands_are_catalogued() {
    for (command, _, _) in NEW_FACT_SUB_COMMANDS {
        assert!(
            SUBCOMMANDS.contains(command),
            "{command} must be in the mirrored 75"
        );
    }
}

#[test]
fn new_fact_sub_commands_render_only_injected_lines() {
    for (command, sub, _) in NEW_FACT_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let context = ctx_with_fact(command, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command}");
    }
}

#[test]
fn new_fact_sub_commands_without_facts_are_typed_errors() {
    for (command, sub, _) in NEW_FACT_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing.as_str() == *command),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key also fails closed.
    let context = ctx_with_fact("fallback", &["x"]);
    let err = cli::dispatch("skills", &["list".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key.as_str() == "skills"),
        "got {err:?}"
    );
}

#[test]
fn new_fact_sub_commands_reject_unserved_variants() {
    for (command, _, unserved) in NEW_FACT_SUB_COMMANDS {
        let label = format!("{command} {unserved}");
        let args = vec![unserved.to_string()];
        // No facts injected: an unserved variant must be NotImplemented —
        // never a NoFacts error and never fabricated output.
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");

        // Even with facts injected, an unserved variant stays unimplemented.
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn new_fact_sub_commands_reject_bare_invocation() {
    for (command, _, _) in NEW_FACT_SUB_COMMANDS {
        let out = cli::dispatch(command, &[], &ctx())
            .unwrap_or_else(|err| panic!("{command} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert!(out.lines.is_empty(), "{command} must not fabricate output");
    }
}

#[test]
fn dump_renders_only_injected_facts() {
    assert!(SUBCOMMANDS.contains(&"dump"));
    let context = ctx_with_fact("dump", &["version: 1", "plugins: 42"]);
    let out = cli::dispatch("dump", &[], &context).expect("dump is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "dump");
    assert_eq!(out.render(), "version: 1\nplugins: 42\n");

    let err = cli::dispatch("dump", &[], &ctx()).expect_err("no facts is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "dump"),
        "got {err:?}"
    );

    let show_keys = cli::dispatch("dump", &["--show-keys".into()], &ctx())
        .expect("catalogued dump variant is not an error");
    assert!(show_keys.is_not_implemented());
    assert_eq!(show_keys.command, "dump --show-keys");
    assert!(show_keys.lines.is_empty(), "no fabricated dump output");
}

// ── Next batch of read-only CLI commands (injected facts only) ─────────────

/// (top-level command, served subcommand, one unserved subcommand). Each is a
/// catalogued, read-only command whose state cannot be observed from the
/// injected home, so it renders only caller-supplied facts. Flag-like served
/// arguments (`--status`, `--check`, `--gui-summary`) are treated exactly like
/// subcommands — the dispatcher never launches a server, update or uninstall.
const NEXT_FACT_SUB_COMMANDS: &[(&str, &str, &str)] = &[
    ("gateway", "status", "start"),
    ("proxy", "status", "start"),
    ("computer-use", "status", "install"),
    ("moa", "list", "configure"),
    ("dashboard", "--status", "register"),
    ("update", "--check", "--plan"),
    ("uninstall", "--gui-summary", "--dry-run"),
    ("migrate", "xai", "relay"),
];

#[test]
fn next_fact_sub_commands_are_catalogued() {
    for (command, _, _) in NEXT_FACT_SUB_COMMANDS {
        assert!(
            SUBCOMMANDS.contains(command),
            "{command} must be in the mirrored 75"
        );
    }
}

#[test]
fn next_fact_sub_commands_render_only_injected_lines() {
    for (command, sub, _) in NEXT_FACT_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let context = ctx_with_fact(command, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command}");
    }
}

#[test]
fn next_fact_sub_commands_without_facts_are_typed_errors() {
    for (command, sub, _) in NEXT_FACT_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing.as_str() == *command),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key also fails closed.
    let context = ctx_with_fact("gateway", &["x"]);
    let err = cli::dispatch("moa", &["list".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key.as_str() == "moa"),
        "got {err:?}"
    );
}

#[test]
fn next_fact_sub_commands_reject_unserved_variants() {
    for (command, _, unserved) in NEXT_FACT_SUB_COMMANDS {
        let label = format!("{command} {unserved}");
        let args = vec![unserved.to_string()];
        // No facts injected: an unserved variant must be NotImplemented —
        // never a NoFacts error and never fabricated output. This keeps a bare
        // `update`/`uninstall`/`dashboard` from installing, deleting or serving.
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");

        // Even with facts injected, an unserved variant stays unimplemented.
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn next_fact_sub_commands_reject_bare_invocation() {
    for (command, _, _) in NEXT_FACT_SUB_COMMANDS {
        let out = cli::dispatch(command, &[], &ctx())
            .unwrap_or_else(|err| panic!("{command} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert!(out.lines.is_empty(), "{command} must not fabricate output");
    }
}

// ── F5 slash-command registry (contract only, no REPL / no execution) ──────

/// The mirrored slash registry has exactly 105 commands across five categories.
#[test]
fn slash_registry_is_the_mirrored_105_commands() {
    let categories = ["Session", "Configuration", "Tools & Skills", "Info", "Exit"];
    let all: Vec<_> = categories
        .iter()
        .flat_map(|category| slash_commands_by_category(category))
        .collect();
    assert_eq!(all.len(), 105, "mirrored catalog has 105 slash commands");
    for command in &all {
        assert!(!command.name.is_empty());
        assert!(
            categories.contains(&command.category.as_str()),
            "unexpected category: {}",
            command.category
        );
    }
    assert_eq!(slash_commands_by_category("Exit").len(), 1);
}

#[test]
fn resolve_slash_resolves_names_aliases_slashes_and_case() {
    for (query, expected) in [
        ("agents", "agents"),
        ("tasks", "agents"),
        ("/COMPRESS", "compress"),
        ("compact", "compress"),
        ("new", "new"),
        ("reset", "new"),
    ] {
        let command = resolve_slash(query).unwrap_or_else(|| panic!("{query} resolves"));
        assert_eq!(command.name, expected, "{query}");
    }
    assert!(resolve_slash("agents").expect("agents").is_alias("tasks"));
    assert!(
        resolve_slash("/COMPRESS")
            .expect("case/slash insensitive")
            .is_alias("compact")
    );
    assert_eq!(resolve_slash("agents").expect("agents").category, "Session");
}

#[test]
fn resolve_slash_unknown_and_is_catalogued_are_distinct() {
    assert!(resolve_slash("definitely-not-a-command").is_none());
    assert!(!is_catalogued("definitely-not-a-command"));

    // `is_catalogued` checks canonical names only; aliases resolve but are not
    // themselves catalog names. `slash` is a new dispatch verb, not a catalog
    // entry, and `acp` is a subcommand with no slash-command counterpart.
    assert!(resolve_slash("compact").is_some());
    assert!(!is_catalogued("compact"));
    assert!(is_catalogued("compress"));
    assert!(!is_catalogued("slash"));
    assert!(is_catalogued("acp"));
    assert!(resolve_slash("acp").is_none());
}

#[test]
fn slash_commands_by_category_filters_the_registry() {
    let exit = slash_commands_by_category("Exit");
    assert_eq!(exit.len(), 1);
    assert_eq!(exit[0].name, "quit");
    assert!(exit[0].is_alias("exit"));

    let config = slash_commands_by_category("Configuration");
    assert!(config.iter().any(|command| command.name == "approvals"));
    assert!(config.iter().any(|command| command.name == "verbose"));
    assert!(!config.iter().any(|command| command.name == "quit"));

    let skills = slash_commands_by_category("Tools & Skills");
    assert!(skills.iter().any(|command| command.name == "skills"));
    assert!(!skills.iter().any(|command| command.name == "agents"));
    assert!(slash_commands_by_category("No Such Category").is_empty());
}

#[test]
fn gateway_visibility_honours_cli_only_and_config_gates() {
    let closed = gateway_visible_commands(false);
    let open = gateway_visible_commands(true);
    let has =
        |list: &[&cli::SlashCommand], name: &str| list.iter().any(|command| command.name == name);

    // A cli-only command without a config gate is never advertised.
    assert!(!has(&closed, "clear"));
    assert!(!has(&open, "clear"));
    assert!(!has(&closed, "quit"));
    assert!(!has(&open, "quit"));

    // The two gated cli-only commands appear only when the gate is open.
    assert!(!has(&closed, "skills"));
    assert!(has(&open, "skills"));
    assert!(!has(&closed, "verbose"));
    assert!(has(&open, "verbose"));
    assert_eq!(open.len() - closed.len(), 2);

    // Non-cli-only commands (including gateway-only ones) are always visible.
    assert!(has(&closed, "approve"));
    assert!(has(&open, "approve"));
    assert!(has(&closed, "status"));
}

#[test]
fn slash_dispatch_never_executes_catalogued_commands() {
    for (name, label) in [
        ("status", "slash status"),
        ("compact", "slash compact"),
        ("/agents", "slash /agents"),
    ] {
        let args = vec![name.to_string()];
        let out = cli::dispatch("slash", &args, &ctx())
            .unwrap_or_else(|err| panic!("{name} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{name}");
        assert_eq!(out.command, label, "{name}");
        assert!(out.lines.is_empty(), "{name} must not fabricate output");
        assert_eq!(out.render(), "", "{name}");
    }

    // Extra arguments never turn a contract description into an execution.
    let args = vec!["model".to_string(), "gpt-x".to_string()];
    let out = cli::dispatch("slash", &args, &ctx()).expect("catalogued");
    assert!(out.is_not_implemented());
    assert_eq!(out.command, "slash model");
    assert!(out.lines.is_empty());
}

#[test]
fn slash_dispatch_typed_errors_for_missing_and_unknown() {
    let missing = cli::dispatch("slash", &[], &ctx()).expect_err("missing name is a typed error");
    assert!(
        matches!(&missing, CliError::MissingArgument { command, expected }
            if command == "slash" && expected.contains("<command>")),
        "got {missing:?}"
    );

    let unknown = cli::dispatch("slash", &["definitely-not-a-command".into()], &ctx())
        .expect_err("unknown slash command is a typed error");
    assert!(
        matches!(&unknown, CliError::UnknownCommand(name) if name == "definitely-not-a-command"),
        "got {unknown:?}"
    );
}

// ── Next batch of read-only CLI commands (injected facts only) ─────────────

/// (top-level command, served read-only subcommand, one unserved subcommand).
/// All six are catalogued subcommands whose read-only listing/status variant
/// cannot be observed from the injected home, so they render caller-supplied
/// facts only. Write-bearing / interactive variants stay `NotImplemented`.
const MORE_READ_ONLY_SUB_COMMANDS: &[(&str, &str, &str)] = &[
    ("kanban", "list", "create"),
    ("learning", "list", "delete"),
    ("peer", "list", "add"),
    ("pets", "list", "install"),
    ("portal", "info", "login"),
    ("slack", "manifest", "manifest --write"),
];

#[test]
fn more_read_only_sub_commands_are_catalogued() {
    for (command, _, _) in MORE_READ_ONLY_SUB_COMMANDS {
        assert!(
            SUBCOMMANDS.contains(command),
            "{command} must be in the mirrored 75"
        );
    }
}

#[test]
fn more_read_only_sub_commands_render_only_injected_lines() {
    for (command, sub, _) in MORE_READ_ONLY_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let context = ctx_with_fact(command, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command}");
    }
}

#[test]
fn more_read_only_sub_commands_without_facts_are_typed_errors() {
    for (command, sub, _) in MORE_READ_ONLY_SUB_COMMANDS {
        let args = vec![sub.to_string()];
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing.as_str() == *command),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key also fails closed.
    let context = ctx_with_fact("kanban", &["x"]);
    let err = cli::dispatch("pets", &["list".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key.as_str() == "pets"),
        "got {err:?}"
    );
}

#[test]
fn more_read_only_sub_commands_reject_unserved_variants() {
    for (command, _, unserved) in MORE_READ_ONLY_SUB_COMMANDS {
        let args: Vec<String> = unserved.split_whitespace().map(str::to_string).collect();
        // Labels use only the first argument, mirroring `subcommand_label`.
        let label = format!(
            "{command} {}",
            args.first().map(String::as_str).unwrap_or(*command)
        );
        // No facts injected: an unserved variant must be NotImplemented —
        // never a NoFacts error and never fabricated output.
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");

        // Even with facts injected, an unserved variant stays unimplemented.
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn more_read_only_sub_commands_reject_bare_invocation() {
    for (command, _, _) in MORE_READ_ONLY_SUB_COMMANDS {
        let out = cli::dispatch(command, &[], &ctx())
            .unwrap_or_else(|err| panic!("{command} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{command}");
        assert_eq!(out.command.as_str(), *command);
        assert!(out.lines.is_empty(), "{command} must not fabricate output");
    }
}

#[test]
fn codex_runtime_serves_only_the_read_only_dry_run() {
    assert!(SUBCOMMANDS.contains(&"codex-runtime"));

    // The read-only dry-run renders only injected facts.
    let context = ctx_with_fact("codex-runtime", &["would write: mcp_servers", "errors: 0"]);
    let args = vec!["migrate".to_string(), "--dry-run".to_string()];
    let out = cli::dispatch("codex-runtime", &args, &context)
        .expect("codex-runtime migrate --dry-run is served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "codex-runtime");
    assert_eq!(out.render(), "would write: mcp_servers\nerrors: 0\n");

    // Without facts it fails closed.
    let err = cli::dispatch("codex-runtime", &args, &ctx()).expect_err("no facts is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "codex-runtime"),
        "got {err:?}"
    );

    // Every unserved variant — including the write-bearing `migrate` — is
    // NotImplemented even with facts injected, so no config is ever touched.
    for (argv, label) in [
        (vec![], "codex-runtime"),
        (vec!["migrate".to_string()], "codex-runtime migrate"),
        (
            vec!["migrate".to_string(), "--json".to_string()],
            "codex-runtime migrate",
        ),
        (vec!["--setup".to_string()], "codex-runtime --setup"),
    ] {
        let out = cli::dispatch("codex-runtime", &argv, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

// ── Final batch of read-only CLI command variants ───────────────────────────

/// (top-level command, read-only served flag, one mutating unserved variant).
/// Each served invocation is a read-only probe whose state cannot be observed
/// from the injected home, so it renders only caller-supplied facts.
const FINAL_FACT_VARIANTS: &[(&str, &str, &str)] = &[
    ("serve", "--status", "--stop"),
    ("send", "--list", "--to"),
    ("verify", "--detect-only", "--save"),
    ("acp", "--version", "--setup"),
];

#[test]
fn final_batch_commands_are_catalogued() {
    for name in [
        "serve",
        "send",
        "secrets",
        "verify",
        "checkpoints",
        "acp",
        "profile",
        "sessions",
    ] {
        assert!(
            SUBCOMMANDS.contains(&name),
            "{name} must be in the mirrored 75"
        );
    }
}

#[test]
fn final_fact_variants_render_only_injected_lines() {
    for (command, sub, _) in FINAL_FACT_VARIANTS {
        let args = vec![sub.to_string()];
        let context = ctx_with_fact(command, &["alpha", "beta"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{command} {sub} is served: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::Served, "{command} {sub}");
        assert_eq!(&out.command, command);
        assert_eq!(out.render(), "alpha\nbeta\n", "{command} {sub}");
    }
}

#[test]
fn final_fact_variants_without_facts_are_typed_errors() {
    for (command, sub, _) in FINAL_FACT_VARIANTS {
        let args = vec![sub.to_string()];
        let err = cli::dispatch(command, &args, &ctx()).expect_err("no facts is a typed error");
        assert!(
            matches!(&err, CliError::NoFacts(missing) if missing.as_str() == *command),
            "got {err:?}"
        );
    }
    // A facts map that exists but lacks the requested key still fails closed.
    let context = ctx_with_fact("serve", &["x"]);
    let err = cli::dispatch("send", &["--list".into()], &context)
        .expect_err("a missing key is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "send"),
        "got {err:?}"
    );
}

#[test]
fn final_fact_variants_reject_unserved_variants() {
    for (command, _, unserved) in FINAL_FACT_VARIANTS {
        let label = format!("{command} {unserved}");
        let args = vec![unserved.to_string()];
        // No facts injected: a mutating variant must be NotImplemented — never
        // a NoFacts error and never fabricated output. This keeps a bare
        // `serve`/`send` from starting a server or sending a message.
        let out = cli::dispatch(command, &args, &ctx())
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");

        // Even with facts injected, a mutating variant stays unimplemented.
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &args, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn bare_serve_and_send_are_not_implemented() {
    // Bare `serve` starts a server and bare `send` delivers a message; neither
    // is read-only, so both stay unimplemented even with facts injected.
    for command in ["serve", "send"] {
        let context = ctx_with_fact(command, &["x"]);
        let out = cli::dispatch(command, &[], &context)
            .unwrap_or_else(|err| panic!("{command} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{command}");
        assert_eq!(out.command, command);
        assert!(out.lines.is_empty(), "{command} must not fabricate output");
    }
}

#[test]
fn secrets_status_renders_only_injected_facts() {
    assert!(SUBCOMMANDS.contains(&"secrets"));
    // All canonical backend names and the aliases the real CLI accepts.
    for backend in ["bitwarden", "bw", "onepassword", "op", "1password"] {
        let args = vec![backend.to_string(), "status".to_string()];
        let context = ctx_with_fact("secrets", &["source: bitwarden", "token: valid"]);
        let out = cli::dispatch("secrets", &args, &context).expect("status is served");
        assert_eq!(out.kind, OutcomeKind::Served, "{backend}");
        assert_eq!(out.command, "secrets");
        assert_eq!(out.render(), "source: bitwarden\ntoken: valid\n");
    }

    let err = cli::dispatch("secrets", &["bitwarden".into(), "status".into()], &ctx())
        .expect_err("no facts is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "secrets"),
        "got {err:?}"
    );

    // Setup/enable/bare variants stay unimplemented even with facts injected.
    for (argv, label) in [
        (vec![], "secrets"),
        (vec!["bitwarden".into()], "secrets bitwarden"),
        (
            vec!["bitwarden".into(), "setup".into()],
            "secrets bitwarden",
        ),
        (
            vec!["onepassword".into(), "enable".into()],
            "secrets onepassword",
        ),
    ] {
        let context = ctx_with_fact("secrets", &["x"]);
        let out = cli::dispatch("secrets", &argv, &context)
            .unwrap_or_else(|err| panic!("{label} is catalogued: {err:?}"));
        assert_eq!(out.kind, OutcomeKind::NotImplemented, "{label}");
        assert_eq!(out.command, label);
        assert!(out.lines.is_empty(), "{label} must not fabricate output");
    }
}

#[test]
fn profile_show_and_info_render_only_injected_facts() {
    let context = ctx_with_fact("profile", &["name: work", "home: /tmp/hermes-cli-test"]);
    for sub in ["show", "info"] {
        let out = cli::dispatch("profile", &[sub.into()], &context).expect("served");
        assert_eq!(out.kind, OutcomeKind::Served, "{sub}");
        assert_eq!(out.command, "profile");
        assert_eq!(out.render(), "name: work\nhome: /tmp/hermes-cli-test\n");
    }

    let err =
        cli::dispatch("profile", &["show".into()], &ctx()).expect_err("no facts is a typed error");
    assert!(
        matches!(&err, CliError::NoFacts(key) if key == "profile"),
        "got {err:?}"
    );
}

#[test]
fn sessions_list_reads_only_the_injected_home() {
    let dir = temp_dir("sess-list");
    let home = dir.join("home");
    let sessions = home.join("profiles").join("work").join("sessions");
    fs::create_dir_all(&sessions).expect("create sessions dir");
    fs::write(sessions.join("b.json"), "{}").expect("seed session");
    fs::write(sessions.join("a.json"), "{}").expect("seed session");

    let mut context = ctx();
    context.home = home;
    for args in [vec![], vec!["list".to_string()]] {
        let out = cli::dispatch("sessions", &args, &context).expect("sessions is served");
        assert_eq!(out.kind, OutcomeKind::Served);
        assert_eq!(out.command, "sessions");
        assert_eq!(out.render(), "a\nb\n");
    }

    let unserved = cli::dispatch("sessions", &["delete".into()], &ctx())
        .expect("catalogued sessions variant is not an error");
    assert_eq!(unserved.kind, OutcomeKind::NotImplemented);
    assert_eq!(unserved.command, "sessions delete");
    assert!(unserved.lines.is_empty());

    fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn checkpoints_status_is_the_read_only_list_alias() {
    let dir = temp_dir("ckpt-status");
    let home = dir.join("home");
    let checkpoints = home.join("profiles").join("work").join("checkpoints");
    fs::create_dir_all(&checkpoints).expect("create checkpoints dir");
    fs::write(checkpoints.join("snap-b.json"), "{}").expect("seed checkpoint");
    fs::write(checkpoints.join("snap-a.json"), "{}").expect("seed checkpoint");

    let mut context = ctx();
    context.home = home;
    let out = cli::dispatch("checkpoints", &["status".into()], &context).expect("served");
    assert_eq!(out.kind, OutcomeKind::Served);
    assert_eq!(out.command, "checkpoints");
    assert_eq!(out.render(), "snap-a.json\nsnap-b.json\n");

    fs::remove_dir_all(&dir).expect("cleanup");
}
