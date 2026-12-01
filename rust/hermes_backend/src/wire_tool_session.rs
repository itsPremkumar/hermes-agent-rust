#![deny(warnings)]

// Host-owned wire helpers for the remaining inert tool/session shells.
//
// The live shells in this crate (`live_web_tools`, `mcp_tool_bridge` +
// `mcp_transport`, `live_browser_runner`, `live_delegation`, `live_plugin_runner`,
// `live_session_authority`, `live_delivery_ledger`) are all deliberately inert
// until a host hands them their authority. This module is the thin glue that
// composes those shells into one tool `Registry` and one set of session store
// specs. It adds no policy decision of its own: every URL gate, MCP verdict,
// CDP verdict, spawn gate, plugin gate and store fence still lives in the shell.
//
// Invariants:
// - Every fact is injected. No env var, home derivation, config file, secret
//   store, wall clock or profile global is read here. `bound_profile` is an
//   already-bound owner stamp supplied by the caller; this module never
//   resolves one.
// - Web routes are ALWAYS gated by an injected `WebExecConfig`. With no opt-in
//   they go to `WebExecConfig::disabled`, so a host sink that happens to have a
//   live web route can never smuggle network access past this builder. Other
//   tool routes keep the host's own sink and its approval policy.
// - A missing or partial live fact leaves that seam on its fail-closed stub.
//   No placeholder transport, spawn closure, provider, capability or search
//   endpoint is ever fabricated. `DelegationConfig::default()` has zero fanout
//   and `BrowserSafetyFacts::default()` has no verified target, so an attached
//   shell with absent policy facts still refuses every call.
// - The plugin runner has no seam on `Registry::builtin_with_live_runners`.
//   `build_plugin_runner` is the attachment point the host calls from its
//   plugin path; with no executor it returns `PluginRunner::default()` (closed).
// - Session store paths are derived from the injected root home and profile,
//   following `live_config_writer::config_path_for`: `default` uses the root,
//   a named profile uses `root/profiles/<profile>`. The stores are opened once
//   here to prove the paths are usable, then the same paths are returned as the
//   `AuthoritySpec` / `DeliverySpec` that `gateway_server::serve` expects.
// - Every refusal is a closed, static sentence. No URL, credential, argv entry,
//   profile home, session id or store error text can ride along in a refusal.
//
// INERT until the parent adds `pub mod wire_tool_session;` to lib.rs and calls
// these helpers from main.rs. Nothing here runs at import time.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::gateway_approval::ApprovalHub;
use crate::gateway_browser::BrowserSafetyFacts;
use crate::gateway_profile_scope::valid_profile_id;
use crate::gateway_server::{AuthoritySpec, DeliveryBinding, DeliverySpec};
use crate::live_browser_runner::{BrowserTransport, DEFAULT_MAX_RESULT_CHARS};
use crate::live_delegation::DelegationConfig;
use crate::live_delivery_ledger::{DeliveryFacts, DeliveryLedger};
use crate::live_plugin_runner::{ExecFn, PluginRunner};
use crate::live_session_authority::{AuthorityFacts, SessionAuthority};
use crate::mcp_tool_bridge::{McpBridgeFacts, McpServerRegistration, McpTransport};
use crate::mcp_transport::LiveMcpTransport;
use crate::native_exec::{WebExecConfig, executor_with_web_config};
use crate::tools::{
    BrowserRunner, ChildClockFn, ChildSpawnFn, CommandSink, LiveBrowserRunner, LiveChildRunner,
    LiveChildWait, Registry, ToolContext, ToolGate,
};

const PROFILES_DIR: &str = "profiles";
const DEFAULT_PROFILE: &str = "default";
const AUTHORITY_FILE: &str = "session_authority.db";
const DELIVERY_FILE: &str = "delivery_ledger.db";

// --------------------------------------------------------------------------- //
// Closed refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireRefusal {
    InvalidProfile,
    MissingAllowedRoot,
    McpBridgeRefused,
    PathUnavailable,
    AuthorityUnavailable,
    DeliveryUnavailable,
}

impl WireRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidProfile => "invalid_profile",
            Self::MissingAllowedRoot => "missing_allowed_root",
            Self::McpBridgeRefused => "mcp_registration_refused",
            Self::PathUnavailable => "session_path_unavailable",
            Self::AuthorityUnavailable => "session_authority_unavailable",
            Self::DeliveryUnavailable => "delivery_ledger_unavailable",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::InvalidProfile => "refused: profile id is invalid",
            Self::MissingAllowedRoot => "refused: no workspace root was injected",
            Self::McpBridgeRefused => "refused: MCP registration failed policy validation",
            Self::PathUnavailable => "refused: session store path could not be prepared",
            Self::AuthorityUnavailable => "refused: session authority store is unavailable",
            Self::DeliveryUnavailable => "refused: delivery ledger store is unavailable",
        }
    }
}

impl fmt::Display for WireRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for WireRefusal {}

// --------------------------------------------------------------------------- //
// Injected tool-runtime facts
// --------------------------------------------------------------------------- //

// All values needed for one tool runtime. `home` and `read_max_chars` are part
// of `tools::ToolContext`; they are injected here because `Registry` does not
// expose its context. `child_spawn` / `child_clock` / `child_wait` must all be
// present together or delegation stays on its fail-closed stub. `plugin_exec`
// is consumed by `build_plugin_runner`, not by `Registry`.
pub struct ToolRuntimeFacts {
    pub bound_profile: String,
    pub allowed_root: PathBuf,
    pub home: PathBuf,
    pub read_max_chars: usize,
    pub web_opt_in: bool,
    pub web_search_url: String,
    pub mcp_registrations: Vec<McpServerRegistration>,
    pub browser_transport: Option<Arc<dyn BrowserTransport>>,
    pub child_spawn: Option<ChildSpawnFn>,
    pub child_clock: Option<ChildClockFn>,
    pub child_wait: Option<LiveChildWait>,
    pub plugin_exec: Option<Box<ExecFn>>,
}

impl Default for ToolRuntimeFacts {
    fn default() -> Self {
        Self {
            bound_profile: String::new(),
            allowed_root: PathBuf::new(),
            home: PathBuf::new(),
            read_max_chars: 100_000,
            web_opt_in: false,
            web_search_url: String::new(),
            mcp_registrations: Vec::new(),
            browser_transport: None,
            child_spawn: None,
            child_clock: None,
            child_wait: None,
            plugin_exec: None,
        }
    }
}

// The live runner's `ChildWait` owns `Arc` closures; make a fresh copy so one
// fact bundle can build more than one runtime without consuming the original.
fn clone_live_wait(wait: &LiveChildWait) -> LiveChildWait {
    match wait {
        LiveChildWait::Join(join) => LiveChildWait::Join(Arc::clone(join)),
        LiveChildWait::Poll { poll, max_polls } => LiveChildWait::Poll {
            poll: Arc::clone(poll),
            max_polls: *max_polls,
        },
    }
}

// Build one tool registry. `base` supplies the host's current builtin name set
// for MCP collision checks; the returned registry is rebuilt from the injected
// facts so no previously attached live seam survives by accident.
pub fn build_tool_runtime(
    facts: ToolRuntimeFacts,
    base: Registry,
    sink: CommandSink,
) -> Result<Registry, WireRefusal> {
    if !valid_profile_id(&facts.bound_profile) {
        return Err(WireRefusal::InvalidProfile);
    }
    if facts.allowed_root.as_os_str().is_empty() {
        return Err(WireRefusal::MissingAllowedRoot);
    }

    // Web routes always pass through `executor_with_web_config`: enabled when
    // the host opts in, disabled otherwise. Non-web routes keep the host sink.
    let web_config = if facts.web_opt_in {
        WebExecConfig::enabled(facts.web_search_url.clone())
    } else {
        WebExecConfig::disabled()
    };
    let web_sink =
        executor_with_web_config(facts.allowed_root.clone(), ApprovalHub::new(), web_config);
    let effective_sink: CommandSink =
        Arc::new(
            move |request: &crate::tools::SinkRequest| match request.tool {
                "web_search" | "web_extract" | "web_fetch" => web_sink(request),
                _ => sink(request),
            },
        );

    // All three spawn facts are required; a partial set is not a capability.
    let child_runner: Option<Arc<dyn crate::tools::ChildRunner>> =
        match (&facts.child_spawn, &facts.child_clock, &facts.child_wait) {
            (Some(spawn), Some(clock), Some(wait)) => Some(Arc::new(LiveChildRunner::new(
                DelegationConfig::default(),
                Arc::clone(spawn),
                Arc::clone(clock),
                clone_live_wait(wait),
            ))),
            _ => None,
        };

    // A transport without verified page facts is attached but refuses every
    // action; no safety fact is invented to make it look live.
    let browser_runner: Option<Arc<dyn BrowserRunner>> =
        facts.browser_transport.as_ref().map(|transport| {
            Arc::new(LiveBrowserRunner::with_transport(
                Arc::clone(transport),
                BrowserSafetyFacts::default(),
                DEFAULT_MAX_RESULT_CHARS,
            )) as Arc<dyn BrowserRunner>
        });

    let ctx = ToolContext {
        allowed_root: facts.allowed_root.clone(),
        home: facts.home.clone(),
        read_max_chars: facts.read_max_chars,
    };
    let mut registry = Registry::builtin_with_live_runners(
        ctx,
        effective_sink,
        child_runner,
        browser_runner,
        None,
        None,
    );

    // With no registrations there is no bridge at all, so no MCP tool appears.
    if !facts.mcp_registrations.is_empty() {
        let bridge_facts = McpBridgeFacts {
            registrations: facts.mcp_registrations.clone(),
            builtin_names: base
                .names()
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
        };
        let transport: Arc<dyn McpTransport> = Arc::new(LiveMcpTransport::new());
        registry = registry
            .with_mcp_facts(bridge_facts, Some(transport))
            .map_err(|_| WireRefusal::McpBridgeRefused)?;
    }

    // Profile-bound, turn-stable gate. An invalid profile was refused above;
    // admitting every current name keeps the existing surface byte-identical.
    let allowed: Vec<String> = registry.names().into_iter().map(str::to_string).collect();
    let gate = ToolGate::stable(facts.bound_profile, allowed);
    Ok(registry.with_gate(gate))
}

// The plugin runner has no `Registry` seam. The host calls this from its plugin
// path; with no injected executor the default runner refuses every invocation.
pub fn build_plugin_runner(plugin_exec: Option<Box<ExecFn>>) -> PluginRunner {
    match plugin_exec {
        Some(exec) => PluginRunner::new(exec),
        None => PluginRunner::default(),
    }
}

// --------------------------------------------------------------------------- //
// Session authority + delivery ledger bindings
// --------------------------------------------------------------------------- //

// The specs `gateway_server::ServeExtras` expects. Both are `Clone` so the host
// can hand them to `serve` after this builder has verified the store paths.
#[derive(Clone)]
pub struct SessionBindings {
    pub authority: AuthoritySpec,
    pub delivery: DeliverySpec,
}

// Derive a store path from only the injected root and profile. A named profile
// is validated first, so `..`, separators and control characters cannot escape
// the profile directory. `None` is a refusal, never a fallback to the launch
// profile's store.
fn db_path(root: &Path, profile: &str, file: &str) -> Option<PathBuf> {
    if !valid_profile_id(profile) {
        return None;
    }
    if profile == DEFAULT_PROFILE {
        Some(root.join(file))
    } else {
        Some(root.join(PROFILES_DIR).join(profile).join(file))
    }
}

// Create the parent directory so the injected db path can actually be opened.
fn ensure_parent(path: &Path) -> Result<(), WireRefusal> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            fs::create_dir_all(parent).map_err(|_| WireRefusal::PathUnavailable)
        }
        _ => Ok(()),
    }
}

// Open both durable stores at profile-scoped paths and return the boot specs.
// The ledger's facts are fail-closed by default (no alive owners, no deliverable
// platforms/targets), so boot recovery never fabricates a delivery.
pub fn build_session_bindings(
    root_home: &Path,
    profile: &str,
    now_ms: i64,
) -> Result<SessionBindings, WireRefusal> {
    if !valid_profile_id(profile) {
        return Err(WireRefusal::InvalidProfile);
    }
    let authority_path =
        db_path(root_home, profile, AUTHORITY_FILE).ok_or(WireRefusal::PathUnavailable)?;
    let delivery_path =
        db_path(root_home, profile, DELIVERY_FILE).ok_or(WireRefusal::PathUnavailable)?;

    let authority_facts = AuthorityFacts { now_ms };
    ensure_parent(&authority_path)?;
    SessionAuthority::open(&authority_path, &authority_facts)
        .map_err(|_| WireRefusal::AuthorityUnavailable)?;

    let delivery_facts = DeliveryFacts::new(now_ms, profile);
    ensure_parent(&delivery_path)?;
    DeliveryLedger::open_with_recovery(&delivery_path, &delivery_facts)
        .map_err(|_| WireRefusal::DeliveryUnavailable)?;

    Ok(SessionBindings {
        authority: AuthoritySpec {
            path: authority_path,
            profile: profile.to_string(),
            sessions: Vec::new(),
            now_ms,
        },
        delivery: DeliverySpec {
            path: delivery_path,
            facts: delivery_facts,
            binding: DeliveryBinding::default(),
        },
    })
}

// --------------------------------------------------------------------------- //
// Unit tests: injected fakes only; no socket, child process or ambient state
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::{Value, json};

    use crate::gateway_plugin_host::PluginHostFacts;
    use crate::live_browser_runner::BrowserError;
    use crate::live_delegation::{SubagentHandle, SubagentOutcome};
    use crate::live_mcp_client::McpClientConfig;
    use crate::live_plugin_runner::{ArgSchema, PluginRefusal, PluginRequest};
    use crate::mcp_tool_bridge::{McpTarget, McpToolFact};
    use crate::tools::{SinkRequest, no_executor};

    fn ctx() -> ToolContext {
        ToolContext {
            allowed_root: PathBuf::from("/tmp/hermes-work"),
            home: PathBuf::from("/tmp/hermes-home"),
            read_max_chars: 100_000,
        }
    }

    fn facts() -> ToolRuntimeFacts {
        ToolRuntimeFacts {
            bound_profile: "default".to_string(),
            allowed_root: PathBuf::from("/tmp/hermes-work"),
            home: PathBuf::from("/tmp/hermes-home"),
            ..ToolRuntimeFacts::default()
        }
    }

    fn recording_sink(seen: Arc<Mutex<Vec<String>>>) -> CommandSink {
        Arc::new(move |request: &SinkRequest| {
            seen.lock()
                .expect("recording lock")
                .push(request.tool.to_string());
            Ok(json!({"ok": true}))
        })
    }

    fn mcp_registration() -> McpServerRegistration {
        McpServerRegistration {
            server_name: "demo".to_string(),
            config: McpClientConfig {
                timeout: Duration::from_secs(5),
                max_output_bytes: 1_000_000,
                allowed_command_prefixes: vec!["python3".to_string()],
                allowed_urls: vec!["https://mcp.example.invalid/v1".to_string()],
            },
            target: McpTarget::Stdio {
                command: "python3".to_string(),
                args: vec!["server.py".to_string()],
            },
            tools: vec![McpToolFact {
                name: "echo".to_string(),
                description: "Echo a message".to_string(),
                parameters: json!({"type": "object", "properties": {}}),
            }],
        }
    }

    struct FakeBrowserTransport;

    impl BrowserTransport for FakeBrowserTransport {
        fn call(&self, _method: &str, _params: Value) -> Result<Value, BrowserError> {
            Ok(json!({"ok": true}))
        }
    }

    fn child_spawn() -> ChildSpawnFn {
        Arc::new(|request| {
            Ok(SubagentHandle {
                id: format!("child-{}", request.task_index),
                call_id: request.call_id,
                task_index: request.task_index,
                group: None,
                started_ms: 0,
                deadline_ms: request.deadline_ms,
            })
        })
    }

    fn child_clock() -> ChildClockFn {
        Arc::new(|| 1)
    }

    fn child_wait() -> LiveChildWait {
        LiveChildWait::Join(Arc::new(|handle| {
            Ok(SubagentOutcome {
                task_index: handle.task_index,
                summary: format!("summary-{}", handle.task_index),
                interrupted: false,
                stale_stop: false,
                failed: false,
                completed: true,
                usable_summary: true,
                missed_steer: None,
            })
        }))
    }

    #[test]
    fn default_inert_registry_is_unchanged() {
        let baseline = Registry::builtin(ctx());
        let expected_names: Vec<String> =
            baseline.names().into_iter().map(str::to_string).collect();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let registry = build_tool_runtime(facts(), baseline, recording_sink(seen.clone()))
            .expect("default facts are valid");

        let actual_names: Vec<String> = registry.names().into_iter().map(str::to_string).collect();
        assert_eq!(actual_names, expected_names);
        assert!(
            registry
                .names()
                .iter()
                .all(|name| !name.starts_with("mcp__"))
        );
        assert_eq!(registry.gate_refusal("echo"), None);

        // Web routes are gated by our disabled config, not the host sink.
        let web_error = registry
            .call("web_extract", r#"{"urls":["https://example.invalid/x"]}"#)
            .unwrap_err();
        assert!(web_error.to_string().contains("web:"), "{web_error}");
        assert!(
            !seen
                .lock()
                .expect("recording lock")
                .iter()
                .any(|tool| tool.starts_with("web_"))
        );

        // `echo` is a pure builtin and never touches the sink; a sink-routed non-web
        // tool proves every non-web route still reaches the host sink unchanged.
        registry
            .call("echo", r#"{"message":"hi"}"#)
            .expect("echo still works");
        registry
            .call("skills_list", "{}")
            .expect("skills_list reaches sink");
        assert!(
            seen.lock()
                .expect("recording lock")
                .iter()
                .any(|tool| tool == "skills_list")
        );
    }

    #[test]
    fn web_opt_in_attaches_live_web_routes() {
        let mut input = facts();
        input.web_opt_in = true;
        input.web_search_url = "https://search.example.invalid/q".to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let registry = build_tool_runtime(
            input,
            Registry::builtin(ctx()),
            recording_sink(seen.clone()),
        )
        .expect("opt-in facts are valid");

        // With no ambient Tokio runtime the live executor reports a typed
        // refusal in the page payload before any socket is opened; it is NOT
        // the disabled stub and it never reaches the host sink.
        let output = registry
            .call("web_extract", r#"{"urls":["https://example.invalid/x"]}"#)
            .expect("web sink answered");
        assert!(
            !output.contains("live network access is disabled"),
            "{output}"
        );
        assert!(output.contains("web: no async runtime"), "{output}");
        assert!(
            !seen
                .lock()
                .expect("recording lock")
                .iter()
                .any(|tool| tool.starts_with("web_"))
        );
    }

    #[test]
    fn mcp_registration_attaches() {
        let mut input = facts();
        input.mcp_registrations = vec![mcp_registration()];
        let registry = build_tool_runtime(input, Registry::builtin(ctx()), Arc::new(no_executor))
            .expect("valid registration attaches");

        assert!(registry.names().contains(&"mcp__demo__echo"));
        assert!(
            registry
                .specs()
                .iter()
                .any(|spec| spec.function.name == "mcp__demo__echo")
        );
        assert_eq!(registry.gate_refusal("mcp__demo__echo"), None);
    }

    #[test]
    fn browser_and_delegation_runners_attach() {
        let mut input = facts();
        input.browser_transport = Some(Arc::new(FakeBrowserTransport));
        input.child_spawn = Some(child_spawn());
        input.child_clock = Some(child_clock());
        input.child_wait = Some(child_wait());
        let registry = build_tool_runtime(input, Registry::builtin(ctx()), Arc::new(no_executor))
            .expect("live runner facts attach");

        // Browser error comes from the live runner, not the inert stub.
        let browser_error = registry
            .call(
                "browser_exec",
                r#"{"code":"await page.goto('https://example.invalid/')"}"#,
            )
            .unwrap_err();
        assert!(
            browser_error.to_string().contains("browser:"),
            "{browser_error}"
        );
        assert!(
            !browser_error.to_string().contains("no browser runner"),
            "{browser_error}"
        );

        // Delegation is attached but refuses with the zero-fanout default
        // config; no child is spawned and no provider is fabricated.
        let delegate_error = registry
            .call("delegate_task", r#"{"tasks":[{"goal":"do a job"}]}"#)
            .unwrap_err();
        assert!(
            delegate_error.to_string().contains("no_runtime"),
            "{delegate_error}"
        );
        assert!(
            !delegate_error.to_string().contains("no child runner"),
            "{delegate_error}"
        );
    }

    #[test]
    fn missing_facts_fail_closed() {
        let mut bad_profile = facts();
        bad_profile.bound_profile = "Not Valid!".to_string();
        let Err(refusal) =
            build_tool_runtime(bad_profile, Registry::builtin(ctx()), Arc::new(no_executor))
        else {
            panic!("expected invalid profile refusal");
        };
        assert_eq!(refusal, WireRefusal::InvalidProfile);

        let mut no_root = facts();
        no_root.allowed_root = PathBuf::new();
        let Err(refusal) =
            build_tool_runtime(no_root, Registry::builtin(ctx()), Arc::new(no_executor))
        else {
            panic!("expected missing allowed root refusal");
        };
        assert_eq!(refusal, WireRefusal::MissingAllowedRoot);

        // A partial spawn set leaves delegation on its fail-closed stub.
        let mut partial = facts();
        partial.child_spawn = Some(child_spawn());
        let registry = build_tool_runtime(partial, Registry::builtin(ctx()), Arc::new(no_executor))
            .expect("partial facts are not a refusal");
        let error = registry
            .call("delegate_task", r#"{"tasks":[{"goal":"do a job"}]}"#)
            .unwrap_err();
        assert!(error.to_string().contains("no child runner"), "{error}");

        // No plugin executor means the default runner refuses every invocation.
        let plugin = build_plugin_runner(None);
        let request = PluginRequest::new(
            "demo",
            "ping",
            json!({}),
            vec!["ping".to_string()],
            ArgSchema::default(),
        );
        assert_eq!(
            plugin
                .invoke(&request, &PluginHostFacts::default())
                .refusal(),
            Some(PluginRefusal::NoRunner)
        );
    }

    static NEXT_ROOT: AtomicUsize = AtomicUsize::new(0);

    fn temp_root() -> PathBuf {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "hermes-wire-tool-session-{}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn session_bindings_paths_are_scoped_to_the_profile() {
        let root = temp_root();
        let bindings = build_session_bindings(&root, "work", 1234).expect("stores open");
        assert_eq!(
            bindings.authority.path,
            root.join(PROFILES_DIR).join("work").join(AUTHORITY_FILE)
        );
        assert_eq!(
            bindings.delivery.path,
            root.join(PROFILES_DIR).join("work").join(DELIVERY_FILE)
        );
        assert_eq!(bindings.authority.profile, "work");
        assert_eq!(bindings.authority.now_ms, 1234);
        assert!(bindings.authority.sessions.is_empty());
        assert_eq!(bindings.delivery.facts.profile, "work");
        assert_eq!(bindings.delivery.facts.now_ms, 1234);
        assert_eq!(bindings.delivery.binding.platform, "");
        assert_eq!(bindings.delivery.binding.chat_id, "");
        drop(bindings);
        let _ = fs::remove_dir_all(&root);

        let default_root = temp_root();
        let default_bindings =
            build_session_bindings(&default_root, DEFAULT_PROFILE, 1).expect("default stores open");
        assert_eq!(
            default_bindings.authority.path,
            default_root.join(AUTHORITY_FILE)
        );
        assert_eq!(
            default_bindings.delivery.path,
            default_root.join(DELIVERY_FILE)
        );
        drop(default_bindings);
        let _ = fs::remove_dir_all(&default_root);
    }

    #[test]
    fn refusals_never_echo_injected_secrets() {
        let secret = "sk-WIRE-TOOL-SESSION-SECRET";

        let mut bad_profile = facts();
        bad_profile.bound_profile = format!("{secret}-profile");
        bad_profile.web_search_url = format!("https://user:{secret}@search.invalid/q");
        let Err(refusal) =
            build_tool_runtime(bad_profile, Registry::builtin(ctx()), Arc::new(no_executor))
        else {
            panic!("expected invalid profile refusal");
        };
        assert_eq!(refusal, WireRefusal::InvalidProfile);
        let rendered = format!("{:?} {} {}", refusal, refusal, refusal.as_str());
        assert!(!rendered.contains(secret), "{rendered}");

        let mut bad_mcp = facts();
        let mut registration = mcp_registration();
        registration.tools[0].description = format!("uses {secret}");
        bad_mcp.mcp_registrations = vec![registration];
        let Err(refusal) =
            build_tool_runtime(bad_mcp, Registry::builtin(ctx()), Arc::new(no_executor))
        else {
            panic!("expected mcp bridge refusal");
        };
        assert_eq!(refusal, WireRefusal::McpBridgeRefused);
        let rendered = format!("{:?} {} {}", refusal, refusal, refusal.as_str());
        assert!(!rendered.contains(secret), "{rendered}");

        let Err(refusal) = build_session_bindings(Path::new("/tmp"), &format!("{secret}!"), 1)
        else {
            panic!("expected invalid profile refusal");
        };
        assert_eq!(refusal, WireRefusal::InvalidProfile);
        let rendered = format!("{:?} {} {}", refusal, refusal, refusal.as_str());
        assert!(!rendered.contains(secret), "{rendered}");
    }
}
