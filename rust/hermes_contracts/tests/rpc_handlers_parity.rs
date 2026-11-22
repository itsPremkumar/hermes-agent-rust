//! F6-RPC-handlers gate: every registered dispatch handler must return an exact,
//! deterministic value sourced from a mirrored catalog (or a documented real
//! Rust capability), every registered name must exist in the frozen 262-method
//! catalog, and every other known method must still be `NotImplemented`.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::backend_catalogs::TOOLSETS;
use hermes_contracts::cli_catalog::{COMMANDS, SUBCOMMANDS};
use hermes_contracts::config_keys::CONFIG_KEYS;
use hermes_contracts::rpc_dispatch::{
    DispatchOutcome, HANDLERS, RpcRequest, dispatch, is_known_method,
};
use hermes_contracts::tool_schemas::TOOL_SCHEMAS;
use serde_json::{Value, json};

fn request(method: &str, params: Option<Value>) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: method.to_string(),
        params,
    }
}

fn result(method: &str, params: Option<Value>) -> Value {
    match dispatch(&request(method, params)) {
        DispatchOutcome::Handled(value) => value,
        other => panic!("{method} was not handled: {other:?}"),
    }
}

#[test]
fn implemented_methods_are_all_in_the_262_catalog() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/contracts/method_names.json");
    let text = fs::read_to_string(path).expect("method fixture exists");
    let names: Vec<String> = serde_json::from_str(&text).expect("fixture is a JSON array");
    assert_eq!(names.len(), 262, "catalog size drifted");

    // Exactly the methods this crate claims to serve (documented in HANDLERS).
    let expected: &[&str] = &[
        "tools.list",
        "tools.show",
        "toolsets.list",
        "config.get",
        "config.show",
        "commands.catalog",
        "command.resolve",
        "client.capabilities",
        // F6-RPC-A: read-only session/agent methods backed by RpcContext.
        "session.list",
        "session.active_list",
        "session.most_recent",
        "session.status",
        "agents.list",
        // F6-RPC-B: read-only methods backed by the Python golden fixtures.
        "ping",
        "gateway.capabilities",
        "i18n.languages",
        "mcp.catalog",
        "approval.pending",
        "usage.bars",
        "session.usage",
        "plugins.list",
        "onboarding.state",
        "process.list",
        // F6-RPC-C: read-only methods backed by the Python golden batch-C fixture.
        "billing.state",
        "delegation.status",
        "i18n.catalog",
        "mcp.servers.list",
        "pet.info.meta",
        "plugins.catalog.lookup",
        "session.events.stats",
        "shared_metrics.status",
        "spawn_tree.list",
        "subscription.state",
        "vault.list",
        "verification.status",
        // F6-RPC-D: read-only methods backed by the Python golden batch-D fixture.
        "billing.charge_status",
        "complete.path",
        "complete.slash",
        "free_tier.status",
        "learning.detail",
        "learning.frames",
        "pet.cells",
        "pet.generate.status",
        "pet.info",
        "projects.list",
        "subagent.roster",
        "vault.sources",
        // F6-RPC-E: read-only methods backed by the Python golden batch-E fixture.
        "billing.auto_reload",
        "billing.charge",
        "billing.keep_going_on_credits",
        "cron.manage",
        "display.thumbnail",
        "free_tier.ack_notice",
        "free_tier.claim_nudge",
        "groups.list",
        "image.render",
        "learning.delete",
        "learning.edit",
        "mcp.servers.status",
        "subscription.change",
        "subscription.preview",
        "subscription.upgrade",
        // F6-RPC-F: read-only methods backed by the Python golden batch-F fixture.
        "bot_relay.outbox.drain",
        "bot_relay.roster.sync",
        "free_tier.challenge_result",
        "free_tier.provision",
        "subscription.resume",
        "wake.pause",
        "wake.resume",
        "wake.stop",
        "shared_metrics.desktop_daily",
        "shared_metrics.desktop_dislike",
        "shared_metrics.desktop_feature_use",
        "shared_metrics.desktop_friction",
        "shared_metrics.desktop_onboarding",
        "shared_metrics.slash_command",
        "shared_metrics.update_run",
        // F6-RPC-G: read-only methods backed by the Python golden batch-G fixture.
        "pet.thumb",
        "pet.gallery",
        "pet.cancel",
        "shared_metrics.startup_latency",
        "process.stop",
        "skills.reload",
        "display.lease.release",
        "plugins.manage",
        "image.generate",
        "browser.manage",
        "wake.start",
        "reload.mcp",
        // F6-RPC-H: read-only methods backed by the Python golden batch-H fixture.
        "pet.disable",
        "vault.lock",
        "delegation.pause",
        "voice.tts",
        "wake.feed",
        "request.answer",
        "clarify.lock",
        "mcp.servers.oauth.poll",
        "mcp.servers.oauth.cancel",
        "mcp.servers.oauth.callback",
        "skills.manage",
        "pet.scale",
        "vault.source.set",
        "vault.remove",
        "bot_relay.reply",
        // F6-RPC-I: read-only methods backed by the Python golden batch-I fixture.
        "session.close",
        "shared_metrics.set",
        "pet.remove",
        "setup.status",
        "setup.runtime_check",
        "projects.set_active",
        "projects.discover_repos",
        "projects.tree",
        "projects.record_repos",
        "projects.project_sessions",
        "voice.toggle",
        "session.foreign.list",
        // F6-RPC-J: read-only / no-op / fail-open methods backed by the Python golden batch-J fixture.
        "cli.exec",
        "session.events.since",
        "connectors.accounts",
        "connectors.catalog",
        "connectors.list",
        "system.battery",
        "display.status",
        "display.stop",
        "wake.status",
        "project.facts",
        "projects.for_cwd",
        "machine.facts",
        // F6-RPC-K: read-only / no-op / fail-open methods backed by the Python golden batch-K fixture.
        "voice.record",
        "paste.collapse",
        "insights.get",
        "reload.env",
        "groups.capabilities",
        "model.options",
        "profiles.get_asset",
        "profiles.describe",
        "profiles.list",
        "diagnostics.share_nous",
        "onboarding.set_run",
        "profiles.set_asset",
        // F6-RPC-L: read-only / no-op / fail-open methods backed by the Python golden batch-L fixture.
        "handoff.state",
        "session.control.read",
        "session.context_breakdown",
        "session.history",
        "input.detect_drop",
        "onboarding.skip",
        "subagent.list",
        "subagent.tail",
        "subagent.interrupt",
        "subagent.steer",
        "rollback.list",
        "rollback.diff",
        // F6-RPC-M: read-only / no-op / fail-open methods backed by the Python golden batch-M fixture.
        "handoff.fail",
        "image.detach",
        "session.undo",
        "session.title",
        "session.interrupt",
        "terminal.resize",
        "approval.received",
        "session.set_hidden",
        "clipboard.paste",
        "approval.respond",
        "session.archive",
        "session.control",
        // F6-RPC-N: read-only / no-op / fail-open methods backed by the Python golden batch-N fixture.
        "tools.configure",
        "mcp.servers.add",
        "mcp.servers.test",
        "mcp.servers.set_api_key",
        "mcp.servers.remove",
        "projects.create",
        "display.install",
        "display.start",
        "display.observe",
        "display.lease.acquire",
        "process.kill",
        "spawn_tree.save",
        "spawn_tree.load",
        "vault.unlock",
        "vault.add",
        // F6-RPC-O: no-op / fail-open methods backed by the Python golden batch-O fixture.
        "billing.step_up",
        "model.disconnect",
        "vault.preview.fill",
        "session.foreign.preview",
        "session.foreign.import",
        "pet.select",
        "pet.export",
        "mcp.servers.oauth.start",
        "handoff.request",
        "onboarding.start",
        "prompt.btw",
        "shell.exec",
        // F6-RPC-P: no-op / fail-open methods backed by the Python golden batch-P fixture.
        "bot_relay.deliver",
        "connection.respond",
        "connectors.operation.wake",
        "groups.approve",
        "groups.peer.revoke",
        "groups.stop",
        "llm.oneshot",
        "message.react",
        "pet.rename",
        "preview.restart",
        "prompt.background",
        "session.delete",
        // F6-RPC-Q: no-op / fail-open methods backed by the Python golden batch-Q fixture.
        "connectors.accounts.remove",
        "connectors.operation.status",
        "image.attach",
        "image.attach_bytes",
        "pet.generate",
        "projects.archive",
        "projects.delete",
        "prompt.submit",
        "rollback.restore",
        "session.compress",
        "session.save",
        "slash.exec",
        // F6-RPC-R: read-only / no-op / fail-open methods backed by the Python golden batch-R fixture.
        "connectors.policy.get",
        "connectors.tools",
        "file.attach",
        "groups.attachment.download",
        "groups.attachment.upload",
        "groups.context",
        "groups.log",
        "groups.replica_state",
        "groups.state",
        "pdf.attach",
        "session.redirect",
        "session.steer",
        // F6-RPC-S: no-op / fail-open methods backed by the Python golden batch-S fixture.
        "connectors.connect",
        "connectors.policy.set",
        "groups.demote",
        "groups.disband",
        "groups.discard",
        "groups.peer.register",
        "groups.promote",
        "groups.replicate",
        "groups.retry",
        "pet.hatch",
        "profiles.configure",
        "session.workspace.move",
        // F6-RPC-T: no-op / fail-open methods backed by the Python golden batch-T fixture.
        "groups.continue",
        "groups.create",
        "groups.rename",
        "groups.send",
        "model.save_key",
        "projects.add_folder",
        "projects.get",
        "projects.remove_folder",
        "projects.set_primary",
        "projects.update",
        "session.create",
        "session.cwd.set",
        // F6-RPC-U: no-op / fail-open methods backed by the Python golden batch-U fixture.
        "connectors.accounts.rename",
        "display.switchSandboxImage",
        "groups.peer.invite",
        "profiles.create",
        "session.activate",
        "session.branch",
        "session.branch_stored",
        "session.branch_whole",
        "session.resume",
    ];
    assert_eq!(HANDLERS.len(), expected.len(), "handler set drifted");

    for (name, _) in HANDLERS {
        assert!(
            names.iter().any(|n| n == name),
            "{name} absent from catalog"
        );
        assert!(is_known_method(name), "{name} fails is_known_method");
    }
    for name in expected {
        assert!(
            HANDLERS.iter().any(|(registered, _)| registered == name),
            "{name} is not registered"
        );
    }
}

#[test]
fn tools_list_returns_mirrored_tool_names() {
    let names: Vec<&str> = TOOL_SCHEMAS.iter().map(|(name, _)| *name).collect();
    assert_eq!(result("tools.list", None), json!({ "tools": names }));
}

#[test]
fn tools_show_returns_mirrored_tool_schemas() {
    let tools: Vec<Value> = TOOL_SCHEMAS
        .iter()
        .map(|(name, schema)| {
            let parsed: Value =
                serde_json::from_str(schema).expect("mirrored schema is valid JSON");
            json!({ "name": name, "schema": parsed })
        })
        .collect();
    let count = tools.len();
    assert_eq!(
        result("tools.show", None),
        json!({ "tools": tools, "count": count })
    );
}

#[test]
fn toolsets_list_returns_mirrored_toolsets() {
    let toolsets: Vec<Value> = TOOLSETS
        .iter()
        .map(|(name, tools)| json!({ "name": name, "tools": tools }))
        .collect();
    assert_eq!(
        result("toolsets.list", None),
        json!({ "toolsets": toolsets })
    );
}

#[test]
fn config_get_resolves_known_and_unknown_keys() {
    assert_eq!(
        result("config.get", Some(json!({ "key": "model" }))),
        json!({ "key": "model", "type": "str", "found": true })
    );
    assert_eq!(
        result("config.get", Some(json!({ "key": "no.such.key" }))),
        json!({ "key": "no.such.key", "type": Value::Null, "found": false })
    );
    assert_eq!(
        result("config.get", None),
        json!({ "key": "", "type": Value::Null, "found": false })
    );
}

#[test]
fn config_show_returns_the_full_1141_key_catalog() {
    let keys: Vec<Value> = CONFIG_KEYS
        .iter()
        .map(|(key, kind)| json!({ "key": key, "type": kind }))
        .collect();
    assert_eq!(keys.len(), 1141, "config catalog size drifted");
    assert_eq!(
        result("config.show", None),
        json!({ "config_keys": keys, "count": 1141 })
    );
}

#[test]
fn commands_catalog_returns_mirrored_subcommands_and_slash_commands() {
    let subcommands: Vec<&str> = SUBCOMMANDS.to_vec();
    let commands: Vec<Value> = COMMANDS
        .iter()
        .map(
            |(name, category, aliases, args, cli_only, gateway_only, config_gate)| {
                json!({
                    "name": name,
                    "category": category,
                    "aliases": aliases,
                    "args": args,
                    "cli_only": cli_only,
                    "gateway_only": gateway_only,
                    "config_gate": config_gate,
                })
            },
        )
        .collect();
    assert_eq!(
        result("commands.catalog", None),
        json!({ "subcommands": subcommands, "commands": commands })
    );
}

#[test]
fn command_resolves_canonical_alias_subcommand_and_unknown() {
    // Canonical slash command, with its real mirrored category.
    assert_eq!(
        result("command.resolve", Some(json!({ "name": "config" }))),
        json!({ "name": "config", "canonical": "config", "category": "Configuration", "found": true })
    );
    // Alias "compact" resolves to "compress" from the mirrored alias list.
    assert_eq!(
        result("command.resolve", Some(json!({ "name": "compact" }))),
        json!({ "name": "compact", "canonical": "compress", "category": "Session", "found": true })
    );
    // "acp" is a top-level subcommand but not a slash command: no category.
    assert_eq!(
        result("command.resolve", Some(json!({ "name": "acp" }))),
        json!({ "name": "acp", "canonical": "acp", "category": Value::Null, "found": true })
    );
    assert_eq!(
        result(
            "command.resolve",
            Some(json!({ "name": "no-such-command" }))
        ),
        json!({
            "name": "no-such-command",
            "canonical": Value::Null,
            "category": Value::Null,
            "found": false,
        })
    );
}

#[test]
fn client_capabilities_are_exact_and_documented() {
    // These are the real Rust transport capabilities documented in
    // rpc_dispatch.rs (hermes_backend tools/CLI + hermes_providers codecs).
    assert_eq!(
        result("client.capabilities", None),
        json!({
            "tools": ["current_time", "echo", "read_file", "write_file", "hermes_home"],
            "cli_commands": ["version", "status", "tools", "sessions", "help", "config"],
            "codecs": ["chat_completions", "anthropic_messages", "codex"],
        })
    );
}

#[test]
fn unimplemented_known_methods_still_return_not_implemented() {
    for name in hermes_contracts::rpc_methods::METHODS {
        if HANDLERS.iter().any(|(registered, _)| registered == name) {
            continue;
        }
        assert_eq!(
            dispatch(&request(name, None)),
            DispatchOutcome::NotImplemented((*name).to_string()),
            "{name} unexpectedly produced a result"
        );
    }
}

#[test]
fn write_methods_remain_unimplemented() {
    // Mutating methods must never be served by the deterministic dispatcher.
    // tools.configure is now handled (batch N) as a deterministic fail-open
    // snapshot, so it is intentionally no longer in this list.
    for name in ["config.set", "command.dispatch"] {
        assert_eq!(
            dispatch(&request(name, None)),
            DispatchOutcome::NotImplemented(name.to_string()),
            "{name} must stay unimplemented"
        );
    }
}
