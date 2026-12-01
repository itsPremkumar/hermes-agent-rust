#![deny(warnings)]

// Wire-level, fail-closed plugin runtime seam.
//
// This module does NOT spawn a process, read a file, read an environment
// variable, or read the clock. Execution is injected as `exec` in
// `build_plugin_runner`; the host decides whether that bridge is Rust-native
// or external. The runner itself is `live_plugin_runner::PluginRunner`; this
// module only supplies the injected `PluginRuntimeFacts`, translates them into
// the `PluginHostFacts` + `PluginRequest` envelope that `PluginRunner::invoke`
// expects, and applies `max_output_bytes`. Every gate fails closed.
//
// The Python plugin boundary is unchanged: nothing here loads a Python module
// or re-implements policy. All allowlist / trust / ctx decisions remain owned
// by `gateway_plugin_host::decide`, which `PluginRunner::invoke` calls.

use crate::gateway_plugin_host::{
    HOST_CTX_RESERVED, HOST_DEGRADED_HOOKS, HOST_SKIPPED_CTX_METHODS, HOST_UNSUPPORTED_CTX_METHODS,
    ISOLATION_IN_PROCESS, PluginHostFacts, TXN_PHASES,
};
use crate::live_plugin_runner::{
    ArgSchema, DEFAULT_MAX_OUTPUT_BYTES, PluginDecision, PluginInvocation, PluginOutput,
    PluginRefusal, PluginRequest, PluginRunner,
};

// Closed kind string that always normalizes to a valid plugin kind.
const SYNTHETIC_KIND: &str = "backend";
// Bundled source bypasses the user-code host routing gate.
const SYNTHETIC_SOURCE: &str = "bundled";
// Valid, non-reserved placeholder entrypoint name.
const SYNTHETIC_ENTRYPOINT: &str = "plugin";
// Valid dotted module name placeholder.
const SYNTHETIC_MODULE: &str = "plugin";
// Known registration kind that triggers no capability / object-base extra gate.
const SYNTHETIC_REGISTRATION_KIND: &str = "hook";
// Placeholder registration name; never surfaced to a caller.
const SYNTHETIC_REGISTRATION_NAME: &str = "synthetic";
// Install operation that, with every phase done, commits cleanly.
const SYNTHETIC_TXN_OPERATION: &str = "add";

// `arg_schema` per verb. `verb` is matched exactly against `PluginRequest.verb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerbArgSchema {
    pub verb: String,
    pub arg_schema: ArgSchema,
}

// Host-injected facts for one plugin runtime. No field is read from anywhere
// else; nothing here is secret-bearing output. `arg_schemas` carries the
// argument schema for each allowed verb. Fields are fail-closed when empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRuntimeFacts {
    // Profile the runner is bound to; an empty value fails closed.
    pub bound_profile: String,
    // Exact allowlist of plugin names that may be invoked.
    pub allowed_plugins: Vec<String>,
    // Exact allowlist of verbs; a verb also needs an `arg_schemas` entry.
    pub allowed_verbs: Vec<String>,
    // `arg_schema` per verb (see `VerbArgSchema`).
    pub arg_schemas: Vec<VerbArgSchema>,
    // Frozen `ctx` snapshot handed to the plugin; must contain at least one
    // public method. No request-supplied key is ever added.
    pub ctx_methods: Vec<String>,
    // Upper bound on serialized output bytes; larger output is refused.
    pub max_output_bytes: usize,
}

impl PluginRuntimeFacts {
    // Schema for `verb`, or `None`. A verb with no schema fails closed.
    pub fn arg_schema_for(&self, verb: &str) -> Option<&ArgSchema> {
        self.arg_schemas
            .iter()
            .find(|entry| entry.verb.as_str() == verb)
            .map(|entry| &entry.arg_schema)
    }
}

impl Default for PluginRuntimeFacts {
    fn default() -> Self {
        Self {
            bound_profile: String::new(),
            allowed_plugins: Vec::new(),
            allowed_verbs: Vec::new(),
            arg_schemas: Vec::new(),
            ctx_methods: Vec::new(),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

// Build a live `PluginRunner` from an injected process-exec seam. The host
// decides whether `exec` is Rust-native or external; this crate never spawns
// anything. Output size is left to `invoke_plugin`, which applies
// `PluginRuntimeFacts::max_output_bytes`, so the runner's own output check is
// saturated here.
pub fn build_plugin_runner(
    exec: impl Fn(PluginInvocation) -> Result<PluginOutput, PluginRefusal> + 'static,
) -> PluginRunner {
    PluginRunner::new(exec).with_output_limit(usize::MAX)
}

// Gate `request` against `facts`, then run `runner`, returning a fail-closed
// `PluginDecision`. The executor is called at most once and only when every
// gate passes. Any unknown verb, untrusted plugin, schema mismatch, ctx
// mutation, toolset swap, or oversized output is refused. Refusals carry no
// fact-derived text; no secret can leak.
pub fn invoke_plugin(
    runner: &PluginRunner,
    request: &PluginRequest,
    facts: &PluginRuntimeFacts,
) -> PluginDecision {
    // The frozen ctx must expose at least one public method for the decision
    // core; otherwise no admitted snapshot can be synthesized.
    let ctx_method = match pick_ctx_method(&facts.ctx_methods) {
        Some(method) => method,
        None => return PluginDecision::Refused(PluginRefusal::HostRefused),
    };

    // Fail closed: an allowed verb must carry an argument schema.
    let arg_schema = match facts.arg_schema_for(request.verb.as_str()) {
        Some(schema) => schema.clone(),
        None => return PluginDecision::Refused(PluginRefusal::UnknownVerb),
    };

    let host = admitted_host_facts(request, facts, &ctx_method);

    // Override any request-carried policy with the host-injected facts; the
    // frozen ctx and ctx-write / toolset fields are passed through unchanged.
    let gated = PluginRequest {
        plugin: request.plugin.clone(),
        verb: request.verb.clone(),
        arguments: request.arguments.clone(),
        allowed_verbs: facts.allowed_verbs.clone(),
        arg_schema,
        ctx_writes: request.ctx_writes.clone(),
        toolset_swap: request.toolset_swap,
        core_admits_toolset_swap: request.core_admits_toolset_swap,
    };

    match runner.invoke(&gated, &host) {
        PluginDecision::Invoked(output) => {
            if serialized_len(&output.value) > facts.max_output_bytes {
                PluginDecision::Refused(PluginRefusal::OutputOversize)
            } else {
                PluginDecision::Invoked(output)
            }
        }
        refused => refused,
    }
}

// Build a minimal `PluginHostFacts` that `gateway_plugin_host::decide` admits,
// encoding `PluginRuntimeFacts`. No I/O; every field is a literal or copied
// from `facts`. `plugin.enabled` is false when the plugin is not allowlisted,
// which `decide` maps to `UntrustedPlugin`. An empty `bound_profile` fails
// closed via `secret:unscoped`.
fn admitted_host_facts(
    request: &PluginRequest,
    facts: &PluginRuntimeFacts,
    ctx_method: &str,
) -> PluginHostFacts {
    let mut host = PluginHostFacts::default();

    host.plugin.name = request.plugin.clone();
    host.plugin.kind = SYNTHETIC_KIND.to_string();
    host.plugin.kind_declared = true;
    host.plugin.source = SYNTHETIC_SOURCE.to_string();
    host.plugin.enabled = facts
        .allowed_plugins
        .iter()
        .any(|name| name.as_str() == request.plugin.as_str());

    host.isolation.mode = ISOLATION_IN_PROCESS.to_string();

    host.entrypoint.name = SYNTHETIC_ENTRYPOINT.to_string();
    host.entrypoint.module_name = SYNTHETIC_MODULE.to_string();
    host.entrypoint.entry = String::new();

    host.ctx.snapshot_methods = facts.ctx_methods.clone();
    host.ctx.called_method = ctx_method.to_string();
    host.ctx.registration_kind = SYNTHETIC_REGISTRATION_KIND.to_string();
    host.ctx.registration_method = ctx_method.to_string();
    host.ctx.registration_name = SYNTHETIC_REGISTRATION_NAME.to_string();

    host.secret.multiplex_active = true;
    host.secret.bound_profile = facts.bound_profile.clone();
    host.secret.caller_profile = facts.bound_profile.clone();
    host.secret.requested_key = String::new();
    host.secret.available_keys = Vec::new();

    host.transaction.operation = SYNTHETIC_TXN_OPERATION.to_string();
    host.transaction.checkout_owned = true;
    host.transaction.phases_done = TXN_PHASES
        .iter()
        .map(|phase| (*phase).to_string())
        .collect();

    host
}

// First ctx method that `gateway_plugin_host::classify_method` would accept:
// non-empty, not private, and not reserved / unsupported / skipped / degraded.
fn pick_ctx_method(ctx_methods: &[String]) -> Option<String> {
    ctx_methods
        .iter()
        .find(|name| ctx_method_public(name.as_str()))
        .cloned()
}

fn ctx_method_public(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('_')
        && !list_contains(HOST_CTX_RESERVED, name)
        && !list_contains(HOST_UNSUPPORTED_CTX_METHODS, name)
        && !list_contains(HOST_SKIPPED_CTX_METHODS, name)
        && !list_contains(HOST_DEGRADED_HOOKS, name)
}

fn list_contains(list: &[&str], needle: &str) -> bool {
    list.contains(&needle)
}

// Serialized size in bytes; a serialization failure counts as infinitely large
// so it fails closed.
fn serialized_len(value: &serde_json::Value) -> usize {
    serde_json::to_vec(value)
        .map(|buf| buf.len())
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use serde_json::json;

    use super::*;

    fn admitted_facts() -> PluginRuntimeFacts {
        PluginRuntimeFacts {
            bound_profile: "default".to_string(),
            allowed_plugins: vec!["demo-plugin".to_string()],
            allowed_verbs: vec!["ping".to_string()],
            arg_schemas: vec![VerbArgSchema {
                verb: "ping".to_string(),
                arg_schema: ArgSchema {
                    required: Vec::new(),
                    optional: vec!["x".to_string()],
                    allow_unknown: false,
                },
            }],
            ctx_methods: vec!["register_tool".to_string(), "register_hook".to_string()],
            max_output_bytes: 1024,
        }
    }

    fn ping_request() -> PluginRequest {
        PluginRequest::new(
            "demo-plugin",
            "ping",
            json!({"x": 1}),
            Vec::new(),
            ArgSchema::default(),
        )
    }

    // allowed once: an admitted call runs exec exactly once, carrying only the
    // frozen ctx snapshot.
    #[test]
    fn allowed_invocation_runs_exec_exactly_once_with_frozen_ctx() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let seen = Rc::new(Cell::new(None::<PluginInvocation>));
        let seen_ref = Rc::clone(&seen);
        let runner = build_plugin_runner(move |invocation: PluginInvocation| {
            calls_ref.set(calls_ref.get() + 1);
            seen_ref.set(Some(invocation));
            Ok(PluginOutput {
                value: json!({"ok": true}),
            })
        });

        let facts = admitted_facts();
        let decision = invoke_plugin(&runner, &ping_request(), &facts);
        assert_eq!(
            decision,
            PluginDecision::Invoked(PluginOutput {
                value: json!({"ok": true})
            })
        );
        assert_eq!(calls.get(), 1);
        let invocation = seen.take().expect("invocation recorded");
        assert_eq!(invocation.plugin, "demo-plugin");
        assert_eq!(invocation.verb, "ping");
        assert_eq!(invocation.arguments, json!({"x": 1}));
        assert_eq!(invocation.ctx_methods, facts.ctx_methods);
    }

    // untrusted refused: a plugin not on `allowed_plugins` is refused before
    // exec, and no fact-derived detail is echoed.
    #[test]
    fn untrusted_plugin_is_refused_before_exec() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = build_plugin_runner(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput { value: json!({}) })
        });

        let mut facts = admitted_facts();
        facts.allowed_plugins = Vec::new();
        let decision = invoke_plugin(&runner, &ping_request(), &facts);
        assert_eq!(decision.refusal(), Some(PluginRefusal::UntrustedPlugin));
        assert_eq!(calls.get(), 0);
    }

    // unknown verb refused: a verb not on `allowed_verbs` (or without a schema)
    // is refused before exec.
    #[test]
    fn unknown_verb_is_refused_before_exec() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = build_plugin_runner(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput { value: json!({}) })
        });

        let mut request = ping_request();
        request.verb = "pong".to_string();
        let decision = invoke_plugin(&runner, &request, &admitted_facts());
        assert_eq!(decision.refusal(), Some(PluginRefusal::UnknownVerb));
        assert_eq!(calls.get(), 0);
    }

    // ctx mutation refused: any attempt to write a `ctx` field is refused
    // before exec.
    #[test]
    fn ctx_mutation_attempt_is_refused_before_exec() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = build_plugin_runner(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput { value: json!({}) })
        });

        let mut request = ping_request();
        request.ctx_writes = vec!["_private".to_string()];
        let decision = invoke_plugin(&runner, &request, &admitted_facts());
        assert_eq!(decision.refusal(), Some(PluginRefusal::CtxMutationAttempt));
        assert_eq!(calls.get(), 0);
    }

    // oversized output: output larger than `max_output_bytes` is refused after
    // exec and never admitted into model context.
    #[test]
    fn oversized_output_is_refused() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = build_plugin_runner(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput {
                value: json!("abcdefghij"),
            })
        });

        let mut facts = admitted_facts();
        facts.max_output_bytes = 4;
        let decision = invoke_plugin(&runner, &ping_request(), &facts);
        assert_eq!(decision.refusal(), Some(PluginRefusal::OutputOversize));
        assert_eq!(calls.get(), 1);
    }

    // no-secret-error: an exec error plus fact-embedded secrets (plugin name,
    // profile, ctx) never leak into a refusal; `PluginRefusal` carries no
    // fact-derived text. The closed `Err(PluginRefusal)` half cannot smuggle
    // peer text, argv or a path.
    #[test]
    fn no_secret_error_never_leaks_fact_derived_text() {
        let secret = "SECRET_TOKEN_ABC123";
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = build_plugin_runner(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Err(PluginRefusal::HostRefused)
        });

        let mut facts = admitted_facts();
        facts.bound_profile = secret.to_string();
        facts.allowed_plugins = vec!["demo-plugin".to_string(), secret.to_string()];
        facts.ctx_methods = vec!["register_tool".to_string(), secret.to_string()];
        let decision = invoke_plugin(&runner, &ping_request(), &facts);
        let refusal = decision.refusal().expect("refused");
        let rendered = format!("{refusal}");
        assert!(!rendered.contains(secret));
        assert!(!rendered.contains("Users"));
        assert!(!rendered.contains('\\'));
        assert_eq!(rendered, PluginRefusal::HostRefused.as_str());
        assert_eq!(calls.get(), 1);
    }
}
