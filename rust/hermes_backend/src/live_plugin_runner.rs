//! Live, fail-closed plugin-runner seam for the native Rust gateway.
//!
//! This is the runnable half of the two pure host cores (`plugin_host.rs` freezes
//! the manifest / catalog / dispatch contract; `gateway_plugin_host.rs` freezes
//! the allowlist / capability / trust / `ctx` decision surface). It turns those
//! verdicts into a single invocation gate and hands an admitted call to a
//! host-supplied executor.
//!
//! # What this module owns and what it never does
//!
//! - It does **not** spawn a process, load a Python module, read a file, read an
//!   environment variable, or read the clock. The real bridge (host subprocess +
//!   framed JSON) is injected as `exec`; the host owns it.
//! - It does **not** reimplement policy. Every allowlist / capability / trust /
//!   registration decision is delegated to `gateway_plugin_host::decide`; this
//!   module only maps its verdict onto a closed refusal and enforces the
//!   structural envelope `decide` cannot express (verb, argument schema, output
//!   size, ctx-mutation attempt, prompt-cache stability).
//! - The `ctx` handed to a plugin is the exact frozen snapshot carried by the
//!   injected facts. No request-supplied `ctx` key is ever added to the handoff,
//!   and any write attempt is refused before the executor is called.
//! - `PluginRunner::default()` is explicitly fail-closed: it has no executor and
//!   every invocation returns `PluginRefusal::NoRunner` without any side effect.
//!
//! # Prompt-cache invariant
//!
//! A toolset swap in the middle of a conversation invalidates the cached prompt
//! prefix. Such a swap is refused unless the injected facts say the core
//! explicitly admitted it (`core_admits_toolset_swap`). The runner never grants
//! that admission on its own.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gateway_plugin_host::{PluginHostFacts, PluginHostVerdict, decide};

// ── Pinned limits ──────────────────────────────────────────────────────────────

/// Default upper bound on a serialized plugin result. A larger result is refused
/// with `PluginRefusal::OutputOversize` and never reaches model context.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_048_576;

// ── Closed refusal vocabulary ─────────────────────────────────────────────────

/// Every way an invocation can be refused. No variant carries a detail string:
/// injected facts contain plugin names, module paths, secret-key names and
/// denied-import strings, none of which may be echoed to a caller or a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginRefusal {
    /// No executor was injected (`PluginRunner::default()`).
    NoRunner,
    /// The core decision produced a fail-closed verdict we could not classify
    /// more narrowly; the caller must not infer any detail from it.
    HostRefused,
    /// A trust / enablement / isolation / entrypoint / boundary / secret-scope
    /// gate refused the plugin.
    UntrustedPlugin,
    /// A required capability was not granted to this plugin.
    MissingCapability,
    /// The verb is not on the host-injected allowlist for this plugin.
    UnknownVerb,
    /// Arguments do not satisfy the host-injected schema.
    ArgOutsideSchema,
    /// The result exceeded the output budget.
    OutputOversize,
    /// An attempt to write a `ctx` key (private, reserved or off-snapshot).
    CtxMutationAttempt,
    /// A mid-conversation toolset swap was requested without core admission.
    ToolsetSwapRefused,
}

impl PluginRefusal {
    /// Stable, machine-readable code. Declares no fact-derived text.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoRunner => "no_runner",
            Self::HostRefused => "host_refused",
            Self::UntrustedPlugin => "untrusted_plugin",
            Self::MissingCapability => "missing_capability",
            Self::UnknownVerb => "unknown_verb",
            Self::ArgOutsideSchema => "arg_outside_schema",
            Self::OutputOversize => "output_oversize",
            Self::CtxMutationAttempt => "ctx_mutation_attempt",
            Self::ToolsetSwapRefused => "toolset_swap_refused",
        }
    }
}

impl fmt::Display for PluginRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for PluginRefusal {}

// ── Wire shapes ────────────────────────────────────────────────────────────────

/// The structural schema an argument object must satisfy. Both lists are exact,
/// case-sensitive names supplied by the host; nothing is inferred here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgSchema {
    /// Keys that must be present.
    pub required: Vec<String>,
    /// Keys that may be present.
    pub optional: Vec<String>,
    /// When true, keys outside `required` / `optional` are tolerated. The
    /// fail-closed default is false, so unknown keys are refused.
    pub allow_unknown: bool,
}

/// One admitted invocation handed to the host executor. `ctx_methods` is the
/// frozen snapshot copied from the injected facts; it is the only `ctx` surface
/// a plugin sees and is never enriched from the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInvocation {
    pub plugin: String,
    pub verb: String,
    pub arguments: Value,
    pub ctx_methods: Vec<String>,
}

/// The result returned by the host executor. Serialized size is checked by the
/// runner before it is admitted into model context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginOutput {
    pub value: Value,
}

/// The structural envelope of a call, supplied by the host. All policy inside
/// `facts` is delegated to `gateway_plugin_host::decide`; these fields are the
/// parts that decision core does not model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRequest {
    /// Plugin identity the caller wants to invoke.
    pub plugin: String,
    /// Operation to perform.
    pub verb: String,
    /// Arguments, validated against `arg_schema`.
    pub arguments: Value,
    /// Verbs the host allows for this plugin (exact allowlist).
    pub allowed_verbs: Vec<String>,
    /// Schema the argument object must satisfy.
    pub arg_schema: ArgSchema,
    /// `ctx` fields the call attempts to write; any non-empty value is a
    /// mutation of the frozen snapshot and is refused.
    pub ctx_writes: Vec<String>,
    /// True when this call would swap the toolset mid-conversation.
    pub toolset_swap: bool,
    /// True only when the core has explicitly admitted that swap.
    pub core_admits_toolset_swap: bool,
}

impl PluginRequest {
    /// Build a plain request with an empty `ctx`-write set and no toolset swap.
    /// The caller still supplies the verb allowlist and argument schema; an
    /// empty allowlist fails closed with `UnknownVerb`.
    pub fn new(
        plugin: impl Into<String>,
        verb: impl Into<String>,
        arguments: Value,
        allowed_verbs: Vec<String>,
        arg_schema: ArgSchema,
    ) -> Self {
        Self {
            plugin: plugin.into(),
            verb: verb.into(),
            arguments,
            allowed_verbs,
            arg_schema,
            ctx_writes: Vec::new(),
            toolset_swap: false,
            core_admits_toolset_swap: false,
        }
    }
}

/// What an executor returns. The error half is the closed vocabulary so a host
/// bridge failure can never smuggle peer text, an argv entry or a path into a
/// decision.
pub type ExecResult = std::result::Result<PluginOutput, PluginRefusal>;
/// The injected host bridge. It receives only an admitted invocation.
pub type ExecFn = dyn Fn(PluginInvocation) -> ExecResult;

/// Outcome of one `PluginRunner::invoke` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginDecision {
    /// The executor ran and its result was within budget.
    Invoked(PluginOutput),
    /// The call was refused before, or because of, execution.
    Refused(PluginRefusal),
}

impl PluginDecision {
    pub fn output(&self) -> Option<&PluginOutput> {
        match self {
            Self::Invoked(output) => Some(output),
            Self::Refused(_) => None,
        }
    }

    pub fn refusal(&self) -> Option<PluginRefusal> {
        match self {
            Self::Invoked(_) => None,
            Self::Refused(refusal) => Some(*refusal),
        }
    }
}

// ── Pure structural gates ──────────────────────────────────────────────────────

/// An argument payload must be an object (or null, treated as empty) whose keys
/// are all declared and whose required keys are all present. Values are opaque
/// JSON: their contents are not inspected here, so no secret can be quoted in a
/// refusal.
pub fn arguments_match(arguments: &Value, schema: &ArgSchema) -> bool {
    let object = match arguments {
        Value::Null => return schema.required.is_empty(),
        Value::Object(map) => map,
        _ => return false,
    };
    if !schema.allow_unknown {
        let declared = |key: &String| {
            schema.required.iter().any(|name| name == key)
                || schema.optional.iter().any(|name| name == key)
        };
        if object.keys().any(|key| !declared(key)) {
            return false;
        }
    }
    schema
        .required
        .iter()
        .all(|key| object.contains_key(key.as_str()))
}

/// Map a fail-closed core verdict to a closed refusal. The `reasons` strings are
/// only pattern-matched, never propagated, so fact-derived names cannot leak.
fn refusal_from_verdict(verdict: &PluginHostVerdict) -> Option<PluginRefusal> {
    if !verdict.fail_closed {
        return None;
    }
    if !verdict.ctx.frozen_violations.is_empty() {
        return Some(PluginRefusal::CtxMutationAttempt);
    }
    let has = |prefix: &str| {
        verdict
            .reasons
            .iter()
            .any(|reason| reason.starts_with(prefix))
    };
    if has("registration:capability_not_granted") {
        return Some(PluginRefusal::MissingCapability);
    }
    if has("enable:")
        || has("kind:")
        || has("isolation:")
        || has("entrypoint:")
        || has("secret:")
        || has("boundary:")
        || has("transaction:")
    {
        return Some(PluginRefusal::UntrustedPlugin);
    }
    Some(PluginRefusal::HostRefused)
}

// ── The runner ─────────────────────────────────────────────────────────────────

/// Host-owned executor plus a fixed output budget. Construct with `new` to
/// install a real bridge, or use `default()` for the fail-closed no-op.
pub struct PluginRunner {
    exec: Box<ExecFn>,
    has_runner: bool,
    max_output_bytes: usize,
}

impl PluginRunner {
    /// Install the host-supplied executor. Accepts any `'static` closure, or a
    /// `Box<ExecFn>` when the bridge type must be erased. The default output
    /// budget applies; override it with `with_output_limit` if needed.
    pub fn new<F>(exec: F) -> Self
    where
        F: Fn(PluginInvocation) -> ExecResult + 'static,
    {
        Self {
            exec: Box::new(exec),
            has_runner: true,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    pub fn with_output_limit(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    /// Gate the call, then delegate execution to the injected bridge. No policy
    /// decision is made here beyond the structural envelope described above.
    pub fn invoke(&self, request: &PluginRequest, facts: &PluginHostFacts) -> PluginDecision {
        if !self.has_runner {
            return PluginDecision::Refused(PluginRefusal::NoRunner);
        }

        // Prompt-cache stability outranks every other gate: a swap that the core
        // did not admit is refused before any other fact is consulted.
        if request.toolset_swap && !request.core_admits_toolset_swap {
            return PluginDecision::Refused(PluginRefusal::ToolsetSwapRefused);
        }

        // The frozen ctx is read-only to a plugin; any write attempt is refused.
        if !request.ctx_writes.is_empty() {
            return PluginDecision::Refused(PluginRefusal::CtxMutationAttempt);
        }

        // The single authority for allowlist / capability / trust / argument
        // policy. Only admitted plugins reach the executor.
        if let Some(refusal) = refusal_from_verdict(&decide(facts)) {
            return PluginDecision::Refused(refusal);
        }

        if !request
            .allowed_verbs
            .iter()
            .any(|verb| verb == &request.verb)
        {
            return PluginDecision::Refused(PluginRefusal::UnknownVerb);
        }
        if !arguments_match(&request.arguments, &request.arg_schema) {
            return PluginDecision::Refused(PluginRefusal::ArgOutsideSchema);
        }

        // The handoff carries exactly the frozen snapshot; no request field can
        // add a ctx key to it.
        let invocation = PluginInvocation {
            plugin: request.plugin.clone(),
            verb: request.verb.clone(),
            arguments: request.arguments.clone(),
            ctx_methods: facts.ctx.snapshot_methods.clone(),
        };

        match (self.exec)(invocation) {
            Err(refusal) => PluginDecision::Refused(refusal),
            Ok(output) => {
                let bytes = serde_json::to_vec(&output.value)
                    .map(|buf| buf.len())
                    .unwrap_or(usize::MAX);
                if bytes > self.max_output_bytes {
                    PluginDecision::Refused(PluginRefusal::OutputOversize)
                } else {
                    PluginDecision::Invoked(output)
                }
            }
        }
    }
}

/// Fail-closed by construction: no bridge is installed, so nothing is invoked.
impl Default for PluginRunner {
    fn default() -> Self {
        Self {
            exec: Box::new(|_invocation| Err(PluginRefusal::NoRunner)),
            has_runner: false,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

// A boxed `dyn Fn` is not `Debug`/`Clone`; keep the runner opaque rather than
// deriving those traits and exposing the closure.

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use serde_json::json;

    use super::*;
    use crate::gateway_plugin_host::{
        CtxFact, EntrypointFact, IsolationFact, PluginFact, SecretFact, TXN_PHASES, TransactionFact,
    };

    // Facts that make `decide` return a clean, non-fail-closed verdict. Every
    // field is an injected literal; no plugin, file or process is involved.
    fn admitted_facts() -> PluginHostFacts {
        PluginHostFacts {
            plugin: PluginFact {
                name: "demo-plugin".to_string(),
                kind: "backend".to_string(),
                kind_declared: true,
                source: "bundled".to_string(),
                enabled: true,
                ..PluginFact::default()
            },
            isolation: IsolationFact {
                mode: "in_process".to_string(),
                ..IsolationFact::default()
            },
            entrypoint: EntrypointFact {
                name: "demo-plugin".to_string(),
                module_name: "demo_plugin".to_string(),
                entry: String::new(),
            },
            ctx: CtxFact {
                snapshot_methods: vec!["register_tool".to_string(), "register_hook".to_string()],
                called_method: "register_tool".to_string(),
                registration_kind: "tool".to_string(),
                registration_method: "register_tool".to_string(),
                registration_name: "demo_tool".to_string(),
                ..CtxFact::default()
            },
            secret: SecretFact {
                multiplex_active: true,
                bound_profile: "default".to_string(),
                caller_profile: "default".to_string(),
                requested_key: "demo_key".to_string(),
                available_keys: vec!["demo_key".to_string()],
                ..SecretFact::default()
            },
            transaction: TransactionFact {
                operation: "add".to_string(),
                phases_done: TXN_PHASES
                    .iter()
                    .map(|phase| (*phase).to_string())
                    .collect(),
                checkout_owned: true,
                ..TransactionFact::default()
            },
            ..PluginHostFacts::default()
        }
    }

    fn ping_request() -> PluginRequest {
        PluginRequest::new(
            "demo-plugin",
            "ping",
            json!({"x": 1}),
            vec!["ping".to_string()],
            ArgSchema {
                optional: vec!["x".to_string()],
                ..ArgSchema::default()
            },
        )
    }

    #[test]
    fn admitted_facts_are_accepted_by_the_decision_core() {
        assert!(!decide(&admitted_facts()).fail_closed);
    }

    #[test]
    fn admitted_invocation_is_routed_and_carries_only_the_frozen_ctx() {
        let calls = Rc::new(Cell::new(0usize));
        let seen = Rc::new(Cell::new(None::<PluginInvocation>));
        let calls_ref = Rc::clone(&calls);
        let seen_ref = Rc::clone(&seen);
        let runner = PluginRunner::new(Box::new(move |invocation: PluginInvocation| {
            calls_ref.set(calls_ref.get() + 1);
            seen_ref.set(Some(invocation.clone()));
            Ok(PluginOutput {
                value: json!({"ok": true}),
            })
        }));

        let facts = admitted_facts();
        let decision = runner.invoke(&ping_request(), &facts);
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
        assert_eq!(invocation.ctx_methods, facts.ctx.snapshot_methods);
    }

    #[test]
    fn refused_never_invokes_the_executor() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = PluginRunner::new(Box::new(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput { value: json!({}) })
        }));

        let mut request = ping_request();
        request.verb = "pong".to_string();
        assert_eq!(
            runner.invoke(&request, &admitted_facts()).refusal(),
            Some(PluginRefusal::UnknownVerb)
        );
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn oversize_output_is_refused_after_execution() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = PluginRunner::new(Box::new(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput {
                value: json!("abcdefghij"),
            })
        }))
        .with_output_limit(4);

        assert_eq!(
            runner.invoke(&ping_request(), &admitted_facts()).refusal(),
            Some(PluginRefusal::OutputOversize)
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn ctx_mutation_attempt_is_refused_from_request_and_from_facts() {
        let calls = Rc::new(Cell::new(0usize));
        let calls_ref = Rc::clone(&calls);
        let runner = PluginRunner::new(Box::new(move |_invocation| {
            calls_ref.set(calls_ref.get() + 1);
            Ok(PluginOutput { value: json!({}) })
        }));

        let mut request = ping_request();
        request.ctx_writes = vec!["_private".to_string()];
        assert_eq!(
            runner.invoke(&request, &admitted_facts()).refusal(),
            Some(PluginRefusal::CtxMutationAttempt)
        );

        let mut facts = admitted_facts();
        facts.ctx.written_fields = vec!["_private".to_string()];
        assert_eq!(
            runner.invoke(&ping_request(), &facts).refusal(),
            Some(PluginRefusal::CtxMutationAttempt)
        );
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn capability_gate_is_delegated_to_the_decision_core() {
        let mut facts = admitted_facts();
        facts.ctx.capability = "tools.override".to_string();
        assert_eq!(
            PluginRunner::default()
                .invoke(&ping_request(), &facts)
                .refusal(),
            // The default runner refuses before consulting facts; use a real
            // runner below to observe the delegated capability verdict.
            Some(PluginRefusal::NoRunner)
        );

        let runner = PluginRunner::new(Box::new(|_invocation| {
            Ok(PluginOutput { value: json!({}) })
        }));
        assert_eq!(
            runner.invoke(&ping_request(), &facts).refusal(),
            Some(PluginRefusal::MissingCapability)
        );
    }

    #[test]
    fn untrusted_plugin_is_refused_before_execution() {
        let mut facts = admitted_facts();
        facts.plugin.enabled = false;
        let runner = PluginRunner::new(Box::new(|_invocation| {
            Ok(PluginOutput { value: json!({}) })
        }));
        assert_eq!(
            runner.invoke(&ping_request(), &facts).refusal(),
            Some(PluginRefusal::UntrustedPlugin)
        );
    }

    #[test]
    fn toolset_swap_without_core_admission_is_refused() {
        let mut request = ping_request();
        request.toolset_swap = true;
        let runner = PluginRunner::new(Box::new(|_invocation| {
            Ok(PluginOutput { value: json!({}) })
        }));
        assert_eq!(
            runner.invoke(&request, &admitted_facts()).refusal(),
            Some(PluginRefusal::ToolsetSwapRefused)
        );

        request.core_admits_toolset_swap = true;
        assert!(matches!(
            runner.invoke(&request, &admitted_facts()),
            PluginDecision::Invoked(_)
        ));
    }

    #[test]
    fn default_runner_is_fail_closed() {
        assert_eq!(
            PluginRunner::default()
                .invoke(&ping_request(), &admitted_facts())
                .refusal(),
            Some(PluginRefusal::NoRunner)
        );
    }

    #[test]
    fn gate_order_is_deterministic_regardless_of_vector_order() {
        let runner = PluginRunner::new(Box::new(|_invocation| {
            Ok(PluginOutput { value: json!({}) })
        }));

        let mut first = ping_request();
        first.toolset_swap = true;
        first.ctx_writes = vec!["a".to_string(), "b".to_string()];
        first.verb = "not-allowed".to_string();
        first.allowed_verbs = vec!["ping".to_string(), "pong".to_string()];
        first.arg_schema = ArgSchema {
            required: vec!["x".to_string(), "y".to_string()],
            optional: vec!["z".to_string()],
            allow_unknown: false,
        };

        let mut second = first.clone();
        second.ctx_writes.reverse();
        second.allowed_verbs.reverse();
        second.arg_schema.required.reverse();
        second.arg_schema.optional.reverse();

        // Several gates fail at once; the fixed priority yields one answer.
        let expected = Some(PluginRefusal::ToolsetSwapRefused);
        assert_eq!(runner.invoke(&first, &admitted_facts()).refusal(), expected);
        assert_eq!(
            runner.invoke(&second, &admitted_facts()).refusal(),
            expected
        );
    }

    #[test]
    fn refusals_never_echo_fact_derived_secrets_or_paths() {
        let secret = "SECRET_TOKEN_ABC123";
        let mut facts = admitted_facts();
        facts.plugin.name = secret.to_string();
        facts.secret.requested_key = secret.to_string();
        facts.boundary.core_files_touched = vec![format!("C:\\Users\\private\\{secret}")];
        facts.plugin.enabled = false;

        let runner = PluginRunner::new(Box::new(|_invocation| {
            Ok(PluginOutput { value: json!({}) })
        }));
        let refusal = runner
            .invoke(&ping_request(), &facts)
            .refusal()
            .expect("refused");
        let rendered = format!("{refusal}");
        assert!(!rendered.contains(secret));
        assert!(!rendered.contains("Users"));
        assert!(!rendered.contains('\\'));
        assert_eq!(rendered, PluginRefusal::UntrustedPlugin.as_str());
    }

    #[test]
    fn arguments_match_enforces_exact_schema() {
        let schema = ArgSchema {
            required: vec!["x".to_string()],
            optional: vec!["y".to_string()],
            allow_unknown: false,
        };
        assert!(arguments_match(&json!({"x": 1}), &schema));
        assert!(arguments_match(&json!({"x": 1, "y": 2}), &schema));
        assert!(!arguments_match(&json!({"y": 2}), &schema));
        assert!(!arguments_match(&json!({"x": 1, "z": 3}), &schema));
        assert!(!arguments_match(&json!([1, 2]), &schema));
    }
}
