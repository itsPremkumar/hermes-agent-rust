#![deny(warnings)]

// Live slash command runtime: parse -> authorize -> execute.
//
// This module is the narrow live shell around the parity-verified pure core in
// `crate::gateway_slash_exec`. The pure core is a projection over injected facts
// (it answers what a replayed Python decision would say); a live runtime needs
// a DIFFERENT authority: a registry injected by the host (name -> capability /
// profile requirements) and an executor injected by the host. Nothing here
// reads a file, an environment variable, a clock, a config or a profile home.
//
// Invariants, enforced in code rather than documented only:
//   * `authorize`/`gate` is a PURE gate: no I/O, no executor call, no mutation.
//     Its closed vocabulary mirrors the pure core's routes
//     (`invalid_params`, `unsupported_command`, `profile_mismatch`,
//     `permission_denied`), and it is the single admission path `execute` uses.
//   * `execute` calls the injected executor EXACTLY ONCE, only after admission,
//     and returns its `Value` verbatim. It never fabricates, repairs or caches
//     output, and it never calls the executor on a refusal.
//   * Every refusal and error is closed: a typed value with a static string.
//     No command text, argument, profile name, secret or executor error text is
//     ever echoed. Arguments reach only the injected executor, by design.
//   * All ordering is deterministic: the registry is a `BTreeMap` (sorted keys),
//     capabilities are a `BTreeSet`, and the gate checks run in a fixed order.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

// ---------------------------------------------------------------------------
// Closed refusal / error vocabulary
// ---------------------------------------------------------------------------

// Every way the pure admission gate can refuse. No variant carries text: the
// caller learns the CLASS of refusal, never the input that caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SlashRefusal {
    EmptyCommand,
    Malformed,
    UnknownCommand,
    WrongProfile,
    MissingCapability,
}

impl SlashRefusal {
    // The pure-core route spelling this refusal corresponds to. Static strings
    // only: no input is interpolated.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyCommand | Self::Malformed => "invalid_params",
            Self::UnknownCommand => "unsupported_command",
            Self::WrongProfile => "profile_mismatch",
            Self::MissingCapability => "permission_denied",
        }
    }
}

impl fmt::Display for SlashRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// The only errors an injected executor can report, and the only ones the
// runtime propagates. Both are static: an executor that captured a secret in
// its own error state cannot leak it through this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SlashError {
    ExecutorFailed,
    ExecutorRefused,
}

impl fmt::Display for SlashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ExecutorFailed => "slash executor failed",
            Self::ExecutorRefused => "slash executor refused",
        })
    }
}

impl std::error::Error for SlashError {}

// The single, closed outcome of `execute`. `output` is the injected executor's
// value verbatim; refusals and failures carry no text at all.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum SlashResult {
    Executed { output: Value },
    Refused(SlashRefusal),
    Failed(SlashError),
}

impl SlashResult {
    pub fn is_executed(&self) -> bool {
        matches!(self, Self::Executed { .. })
    }
    pub fn is_refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
    pub fn output(&self) -> Option<&Value> {
        match self {
            Self::Executed { output } => Some(output),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Injected data
// ---------------------------------------------------------------------------

// One registry row. `None` means "no requirement"; `Some` is an exact match
// against the bound profile / the injected capability set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CommandSpec {
    pub capability: Option<String>,
    pub profile: Option<String>,
}

impl CommandSpec {
    pub fn new(capability: Option<String>, profile: Option<String>) -> Self {
        Self {
            capability,
            profile,
        }
    }

    pub fn any() -> Self {
        Self::new(None, None)
    }

    pub fn for_capability(capability: impl Into<String>) -> Self {
        Self::new(Some(capability.into()), None)
    }

    pub fn for_profile(profile: impl Into<String>) -> Self {
        Self::new(None, Some(profile.into()))
    }
}

// Per-call authority facts. `actor_profile`, when supplied, must equal the
// runtime's bound profile (the multiplex "one identity per event" rule):
// a stale or foreign actor cannot borrow the launch profile's authority.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SlashFacts {
    pub capabilities: BTreeSet<String>,
    pub actor_profile: Option<String>,
}

// A parsed slash line. `leading_slash` records whether the user typed `/`;
// `valid` is false for an empty command or an unterminated quote. Tokens are
// grouped by quotes only -- no shell expansion, globbing, command splitting,
// backslash escaping or substitution is performed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SlashParse {
    pub raw: String,
    pub command: String,
    pub args: Vec<String>,
    pub leading_slash: bool,
    pub valid: bool,
}

// The injected executor. It receives the canonical (lowercase, slash-free)
// command name, the parsed argument tokens and the bound profile. It is the
// ONLY source of output and of its own failure class.
pub type SlashExecutor = dyn Fn(&str, &[String], &str) -> Result<Value, SlashError> + Send + Sync;

// ---------------------------------------------------------------------------
// Pure parse + pure admission gate
// ---------------------------------------------------------------------------

// Split a command line into a command token and its raw argument tail. Leading
// slashes and surrounding whitespace are stripped; the command is the first
// whitespace-delimited token.
fn split_command(text: &str) -> (&str, &str) {
    let body = text.trim().trim_start_matches('/');
    let body = body.trim_start();
    match body.find(char::is_whitespace) {
        Some(index) => (&body[..index], &body[index..]),
        None => (body, ""),
    }
}

// Quote-aware grouping with NO shell interpretation. Single and double quotes
// group whitespace into one token; empty quotes produce an empty token;
// backslashes, `$`, globs, backticks and `;|&` stay literal characters. An
// unterminated quote fails closed (`None`) rather than silently swallowing the
// rest of the line.
fn tokenize(rest: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for ch in rest.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
                started = true;
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started {
                        args.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                c => {
                    current.push(c);
                    started = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        args.push(current);
    }
    Some(args)
}

// Parse one slash line. Total function: any byte string (valid UTF-8 `str`)
// yields a `SlashParse`; malformed input is marked invalid, never panics.
pub fn parse_slash(text: &str) -> SlashParse {
    let leading_slash = text.trim().starts_with('/');
    let (command, rest) = split_command(text);
    let tokenized = tokenize(rest);
    let valid = !command.is_empty() && tokenized.is_some();
    SlashParse {
        raw: text.to_string(),
        command: command.to_string(),
        args: tokenized.unwrap_or_default(),
        leading_slash,
        valid,
    }
}

// The pure admission gate. It is the shared decision path for both `authorize`
// and `execute`: it reads only its arguments, calls nothing, and returns the
// canonical registry key plus the matched spec on admission. Checks run in a
// fixed order so a given (parse, facts, profile, registry) always answers the
// same refusal.
pub fn gate<'a>(
    parse: &SlashParse,
    facts: &SlashFacts,
    profile: &str,
    registry: &'a BTreeMap<String, CommandSpec>,
) -> Result<(&'a str, &'a CommandSpec), SlashRefusal> {
    if parse.command.is_empty() {
        return Err(SlashRefusal::EmptyCommand);
    }
    if !parse.valid {
        return Err(SlashRefusal::Malformed);
    }
    if facts
        .actor_profile
        .as_deref()
        .is_some_and(|actor| actor != profile)
    {
        return Err(SlashRefusal::WrongProfile);
    }
    let key = parse.command.to_ascii_lowercase();
    let Some((canonical, spec)) = registry.get_key_value(&key) else {
        return Err(SlashRefusal::UnknownCommand);
    };
    if let Some(required) = &spec.profile {
        if required != profile {
            return Err(SlashRefusal::WrongProfile);
        }
    }
    if let Some(capability) = &spec.capability {
        if !facts.capabilities.contains(capability) {
            return Err(SlashRefusal::MissingCapability);
        }
    }
    Ok((canonical.as_str(), spec))
}

/// A `command.dispatch` admission target: canonical command + parsed arg tokens.
///
/// `command.dispatch` (`name`/`arg`) is dispatched instead of `slash.exec`
/// (`command`). This is ONLY the pure admission half; it does NOT claim
/// execution. Real execution is [`SlashRuntime::execute`] (injected executor,
/// called exactly once after the same `gate`). Mutating-method admission is
/// intentionally NOT served by `hermes_contracts::rpc_dispatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandDispatchTarget {
    pub canonical: String,
    pub args: Vec<String>,
}

/// Resolve a `command.dispatch`-style call to an admitted target WITHOUT running
/// anything. Reuses [`parse_slash`] + [`gate`]; no I/O, no executor, no secret
/// echo. `name` + optional `arg` are combined into a single slash line.
pub fn command_dispatch_admission(
    name: &str,
    arg: &str,
    facts: &SlashFacts,
    profile: &str,
    registry: &BTreeMap<String, CommandSpec>,
) -> Result<CommandDispatchTarget, SlashRefusal> {
    let trimmed_name = name.trim();
    let combined = if arg.is_empty() {
        format!("/{trimmed_name}")
    } else {
        format!("/{trimmed_name} {arg}")
    };
    let parse = parse_slash(&combined);
    let (canonical, _spec) = gate(&parse, facts, profile, registry)?;
    Ok(CommandDispatchTarget {
        canonical: canonical.to_string(),
        args: parse.args,
    })
}

// ---------------------------------------------------------------------------
// Live runtime
// ---------------------------------------------------------------------------

// The runtime binds ONE profile and an injected registry + executor. Cloning
// shares the executor via `Arc`; it never re-reads state.
#[derive(Clone)]
pub struct SlashRuntime {
    profile: String,
    registry: BTreeMap<String, CommandSpec>,
    executor: Arc<SlashExecutor>,
}

impl std::fmt::Debug for SlashRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlashRuntime")
            .field("profile", &self.profile)
            .field("commands", &self.registry.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl SlashRuntime {
    pub fn new<F>(
        profile: impl Into<String>,
        registry: BTreeMap<String, CommandSpec>,
        executor: F,
    ) -> Self
    where
        F: Fn(&str, &[String], &str) -> Result<Value, SlashError> + Send + Sync + 'static,
    {
        Self {
            profile: profile.into(),
            registry,
            executor: Arc::new(executor),
        }
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    // Sorted by construction (BTreeMap): deterministic for completion / tests.
    pub fn command_names(&self) -> Vec<&str> {
        self.registry.keys().map(String::as_str).collect()
    }

    // Read-only view of the injected name -> requirement registry. The same table
    // `gate` consults; exposed so pure callers (e.g. `command_dispatch_admission`)
    // can reuse this runtime's authority without a second registry.
    pub fn registry(&self) -> &BTreeMap<String, CommandSpec> {
        &self.registry
    }

    // Pure parse: no registry, facts or executor involvement.
    pub fn parse(&self, text: &str) -> SlashParse {
        parse_slash(text)
    }

    // Pure admission decision: the gate, with this runtime's injected profile
    // and registry. Callers can probe admission without running the executor.
    pub fn authorize(&self, parse: &SlashParse, facts: &SlashFacts) -> Result<(), SlashRefusal> {
        gate(parse, facts, &self.profile, &self.registry).map(|_| ())
    }

    // Admit through the SAME pure gate, then call the executor exactly once.
    // A refusal or an executor error is closed; output is never fabricated.
    pub fn execute(&self, parse: &SlashParse, facts: &SlashFacts) -> SlashResult {
        let (canonical, _spec) = match gate(parse, facts, &self.profile, &self.registry) {
            Ok(admitted) => admitted,
            Err(refusal) => return SlashResult::Refused(refusal),
        };
        match (self.executor)(canonical, &parse.args, &self.profile) {
            Ok(output) => SlashResult::Executed { output },
            Err(_) => SlashResult::Failed(SlashError::ExecutorFailed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn registry() -> BTreeMap<String, CommandSpec> {
        let mut registry = BTreeMap::new();
        registry.insert("echo".to_string(), CommandSpec::any());
        registry.insert(
            "whoami".to_string(),
            CommandSpec::new(
                Some("session:read".to_string()),
                Some("default".to_string()),
            ),
        );
        registry.insert("status".to_string(), CommandSpec::any());
        registry
    }

    fn facts(capabilities: &[&str], actor: Option<&str>) -> SlashFacts {
        SlashFacts {
            capabilities: capabilities.iter().map(|cap| (*cap).to_string()).collect(),
            actor_profile: actor.map(str::to_string),
        }
    }

    #[test]
    fn parse_splits_quoted_args_without_shell_interpretation() {
        let runtime = SlashRuntime::new("default", registry(), |_, _, _| Ok(Value::Null));
        let parsed = runtime.parse("/echo   hello  \"two words\"  'three four'  $HOME  a;b  `id`");
        assert!(parsed.leading_slash);
        assert_eq!(parsed.command, "echo");
        assert_eq!(
            parsed.args,
            vec!["hello", "two words", "three four", "$HOME", "a;b", "`id`"]
        );

        let bare = runtime.parse("echo 'single quoted'");
        assert!(!bare.leading_slash);
        assert_eq!(bare.command, "echo");
        assert_eq!(bare.args, vec!["single quoted"]);

        let empty_quoted = runtime.parse("/echo \"\" tail");
        assert_eq!(empty_quoted.args, vec!["", "tail"]);
    }

    #[test]
    fn unknown_command_is_refused_before_executor_runs() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let runtime = SlashRuntime::new("default", registry(), move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Value::Null)
        });
        let parse = runtime.parse("/does-not-exist");
        assert_eq!(
            runtime.authorize(&parse, &facts(&[], None)),
            Err(SlashRefusal::UnknownCommand)
        );
        assert_eq!(
            runtime.execute(&parse, &facts(&[], None)),
            SlashResult::Refused(SlashRefusal::UnknownCommand)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn wrong_profile_is_refused() {
        let runtime = SlashRuntime::new("other", registry(), |_, _, _| Ok(Value::Null));
        let parse = runtime.parse("/whoami");
        assert_eq!(
            runtime.authorize(&parse, &facts(&["session:read"], None)),
            Err(SlashRefusal::WrongProfile)
        );

        let runtime = SlashRuntime::new("default", registry(), |_, _, _| Ok(Value::Null));
        let parse = runtime.parse("/whoami");
        let foreign_actor = facts(&["session:read"], Some("other"));
        assert_eq!(
            runtime.authorize(&parse, &foreign_actor),
            Err(SlashRefusal::WrongProfile)
        );
        assert_eq!(
            runtime.execute(&parse, &foreign_actor),
            SlashResult::Refused(SlashRefusal::WrongProfile)
        );
    }

    #[test]
    fn missing_capability_is_refused() {
        let runtime = SlashRuntime::new("default", registry(), |_, _, _| Ok(Value::Null));
        let restricted = runtime.parse("/whoami");
        assert_eq!(
            runtime.authorize(&restricted, &facts(&[], None)),
            Err(SlashRefusal::MissingCapability)
        );
        assert_eq!(
            runtime.execute(&restricted, &facts(&[], None)),
            SlashResult::Refused(SlashRefusal::MissingCapability)
        );

        let open = runtime.parse("/echo");
        assert_eq!(runtime.authorize(&open, &facts(&[], None)), Ok(()));
        assert_eq!(
            runtime.execute(&restricted, &facts(&["session:read"], None)),
            SlashResult::Executed {
                output: Value::Null
            }
        );
    }

    #[test]
    fn executor_is_called_once_and_output_is_verbatim() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let runtime = SlashRuntime::new("default", registry(), move |name, args, profile| {
            counter.fetch_add(1, Ordering::SeqCst);
            assert_eq!(name, "echo");
            assert_eq!(args, &["payload".to_string()][..]);
            assert_eq!(profile, "default");
            Ok(json!({"ok": true, "echo": args[0]}))
        });
        let parse = runtime.parse("/echo payload");
        let admitted = facts(&[], None);
        assert!(runtime.authorize(&parse, &admitted).is_ok());
        let result = runtime.execute(&parse, &admitted);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            result,
            SlashResult::Executed {
                output: json!({"ok": true, "echo": "payload"})
            }
        );
    }

    #[test]
    fn executor_error_propagates_closed() {
        let runtime = SlashRuntime::new("default", registry(), |_, _, _| {
            Err(SlashError::ExecutorFailed)
        });
        let secret = "sk-LIVE-SLASH-SECRET";
        let parse = runtime.parse(&format!("/echo {secret}"));
        let result = runtime.execute(&parse, &facts(&[], None));
        assert_eq!(result, SlashResult::Failed(SlashError::ExecutorFailed));
        assert!(!format!("{result:?}").contains(secret));
        assert!(!format!("{}", SlashError::ExecutorFailed).contains(secret));
        assert!(!format!("{:?}", SlashRefusal::MissingCapability).contains(secret));
    }

    #[test]
    fn command_dispatch_admission_reuses_gate_without_executing() {
        // command.dispatch (name/arg) admission is pure; no executor, no claim.
        let runtime_registry = registry();
        let admitted = facts(&[], None);
        // known + name/arg split + quote-aware tokens
        let ok = command_dispatch_admission(
            "echo",
            "hello \"two words\"",
            &admitted,
            "default",
            &runtime_registry,
        );
        assert_eq!(
            ok,
            Ok(CommandDispatchTarget {
                canonical: "echo".to_string(),
                args: vec!["hello".to_string(), "two words".to_string()]
            })
        );
        // bare name, empty arg
        assert_eq!(
            command_dispatch_admission("status", "", &admitted, "default", &runtime_registry),
            Ok(CommandDispatchTarget {
                canonical: "status".to_string(),
                args: vec![]
            })
        );
        // case-insensitive canonicalization (gate lowercases)
        assert!(
            command_dispatch_admission("ECHO", "x", &admitted, "default", &runtime_registry)
                .is_ok()
        );
        // unknown -> UnknownCommand; malformed quote -> Malformed; secret not echoed
        assert_eq!(
            command_dispatch_admission("nope", "", &admitted, "default", &runtime_registry),
            Err(SlashRefusal::UnknownCommand)
        );
        let malformed = command_dispatch_admission(
            "echo",
            "\"unterminated sk-SECRET",
            &admitted,
            "default",
            &runtime_registry,
        );
        assert_eq!(malformed, Err(SlashRefusal::Malformed));
        assert!(!format!("{malformed:?}").contains("sk-SECRET"));
        // profile/capability still enforced by the SAME gate
        assert_eq!(
            command_dispatch_admission("whoami", "", &admitted, "default", &runtime_registry),
            Err(SlashRefusal::MissingCapability)
        );
        assert_eq!(
            command_dispatch_admission(
                "whoami",
                "",
                &facts(&["session:read"], None),
                "default",
                &runtime_registry
            ),
            Ok(CommandDispatchTarget {
                canonical: "whoami".to_string(),
                args: vec![]
            })
        );
        assert_eq!(
            command_dispatch_admission(
                "whoami",
                "",
                &facts(&["session:read"], Some("other")),
                "default",
                &runtime_registry
            ),
            Err(SlashRefusal::WrongProfile)
        );
    }

    #[test]
    fn ordering_is_deterministic() {
        let mut scrambled = BTreeMap::new();
        scrambled.insert("whoami".to_string(), CommandSpec::any());
        scrambled.insert("echo".to_string(), CommandSpec::any());
        scrambled.insert("status".to_string(), CommandSpec::any());
        let runtime =
            SlashRuntime::new("default", scrambled, |name, _, _| Ok(json!({"name": name})));
        assert_eq!(runtime.command_names(), vec!["echo", "status", "whoami"]);
        let parse = runtime.parse("/status");
        let admitted = facts(&[], None);
        let first = runtime.execute(&parse, &admitted);
        let second = runtime.execute(&parse, &admitted);
        assert_eq!(first, second);
        assert_eq!(first.output(), Some(&json!({"name": "status"})));
    }

    #[test]
    fn empty_command_and_malformed_quotes_refuse_closed() {
        let runtime = SlashRuntime::new("default", registry(), |_, _, _| Ok(Value::Null));
        let admitted = facts(&[], None);
        assert_eq!(
            runtime.authorize(&runtime.parse(""), &admitted),
            Err(SlashRefusal::EmptyCommand)
        );
        assert_eq!(
            runtime.authorize(&runtime.parse("/"), &admitted),
            Err(SlashRefusal::EmptyCommand)
        );
        let malformed = runtime.parse("/echo \"unterminated sk-LIVE-SLASH-SECRET");
        assert!(!malformed.valid);
        assert_eq!(
            runtime.execute(&malformed, &admitted),
            SlashResult::Refused(SlashRefusal::Malformed)
        );
        assert!(!format!("{:?}", SlashRefusal::Malformed).contains("sk-LIVE-SLASH-SECRET"));
    }
}
