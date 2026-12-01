#![deny(warnings)]

// Host-owned wire bindings for JIT skill injection and slash dispatch.
//
// `SkillInjector` and `SlashRuntime` are inert until a host hands them their
// authority. This module is the thin glue that turns one injected host-state
// bundle into both live shells, without adding any policy decision of its own:
// the trust decision stays `gateway_skill_guard::decide`, the parse/gate stays
// in `live_slash_runtime`, and the per-turn projection stays in
// `live_skill_injector`.
//
// Invariants, enforced here rather than only documented:
//   * No direct file I/O, environment read, config read, clock read or profile
//     lookup. The catalog is read through the injected `Fn(&Path) -> Result<Value,
//     String>`; `now_ms` is an injected clock used only for snapshot expiry.
//   * A missing/unreadable catalog, a malformed or empty catalog, an expired
//     snapshot, an unbound profile or an empty command registry is a closed
//     `WireRefusal`. No placeholder catalog, ambient home, launch profile or
//     fallback command is ever fabricated.
//   * Every refusal is a payload-free enum with a static sentence. A catalog
//     reader error string, a skill body, a profile name, a command name and an
//     executor error can never ride along in a refusal, a log line or a message.
//   * Both builders accept `impl Borrow<SkillSlashFacts>`, so the host can pass
//     either the owned bundle or a shared `&bundle` to build both shells from
//     the same facts.
//
// INERT until the parent adds `pub mod wire_skill_slash;` to lib.rs and calls
// these builders from the gateway turn and slash paths. Nothing runs at import
// time and no socket, file or process is touched here.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::gateway_profile_scope::valid_profile_id;
use crate::gateway_skill_guard;
use crate::live_skill_injector::{ProfileScope, SkillInjector};
use crate::live_slash_runtime::{CommandSpec, SlashError, SlashRuntime};

// --------------------------------------------------------------------------- //
// Closed refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

// No variant carries text. The host learns the CLASS of a failed bind, never
// the injected string that caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireRefusal {
    UnboundProfile,
    MissingCatalog,
    EmptyCatalog,
    CatalogExpired,
    MissingCommands,
}

impl WireRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnboundProfile => "unbound_profile",
            Self::MissingCatalog => "missing_catalog",
            Self::EmptyCatalog => "empty_catalog",
            Self::CatalogExpired => "catalog_expired",
            Self::MissingCommands => "missing_commands",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::UnboundProfile => "refused: no bound profile was injected",
            Self::MissingCatalog => "refused: no readable skill catalog was injected",
            Self::EmptyCatalog => "refused: the skill catalog has no usable entries",
            Self::CatalogExpired => "refused: the skill catalog snapshot has expired",
            Self::MissingCommands => "refused: no usable slash commands were injected",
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
// Injected host facts
// --------------------------------------------------------------------------- //

// Everything both shells need, supplied by the host in the owning profile's
// scope. `allowed_commands` rows are (name, capability, profile) in the same
// order as `CommandSpec::new`; `None` means "no requirement".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillSlashFacts {
    pub catalog_path: Option<PathBuf>,
    pub bound_profile: String,
    pub home: PathBuf,
    pub project: String,
    pub allowed_commands: Vec<(String, Option<String>, Option<String>)>,
    pub now_ms: i64,
}

// A catalog is a bare array of entries or an object carrying `entries` plus an
// optional snapshot `expires_ms`, matching `live_skill_injector::catalog_entries`.
// This reader is only a build-time usability check; the injector still decides
// per turn which entries activate.
fn catalog_entries(catalog: &Value) -> Option<Vec<&Value>> {
    match catalog {
        Value::Array(items) => Some(items.iter().collect()),
        Value::Object(_) => catalog
            .get("entries")
            .and_then(Value::as_array)
            .map(|items| items.iter().collect()),
        _ => None,
    }
}

// Snapshot expiry uses the injected clock, never a live `SystemTime`. Entry-level
// expiry remains the injector's per-turn decision.
fn snapshot_expired(catalog: &Value, now_ms: i64) -> bool {
    let expires = catalog
        .get("expires_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    expires > 0 && now_ms >= expires
}

// --------------------------------------------------------------------------- //
// Builders
// --------------------------------------------------------------------------- //

// Bind one skill injector. The catalog is read ONLY through `read_catalog`; a
// path that is absent/empty, a reader error, a non-object entry set or an
// expired snapshot all refuse before a shell is constructed. The trust decider
// is the real pure core, never a fabricated verdict.
pub fn build_skill_injector<F>(
    facts: impl Borrow<SkillSlashFacts>,
    read_catalog: F,
) -> Result<SkillInjector, WireRefusal>
where
    F: Fn(&Path) -> Result<Value, String>,
{
    let facts: &SkillSlashFacts = facts.borrow();
    if !valid_profile_id(&facts.bound_profile) {
        return Err(WireRefusal::UnboundProfile);
    }
    let Some(path) = facts.catalog_path.as_deref() else {
        return Err(WireRefusal::MissingCatalog);
    };
    if path.as_os_str().is_empty() {
        return Err(WireRefusal::MissingCatalog);
    }
    let catalog = read_catalog(path).map_err(|_| WireRefusal::MissingCatalog)?;
    let entries = catalog_entries(&catalog).ok_or(WireRefusal::EmptyCatalog)?;
    if entries.is_empty() || !entries.iter().any(|entry| entry.is_object()) {
        return Err(WireRefusal::EmptyCatalog);
    }
    if snapshot_expired(&catalog, facts.now_ms) {
        return Err(WireRefusal::CatalogExpired);
    }
    let scope = ProfileScope {
        profile: facts.bound_profile.clone(),
        home: facts.home.to_string_lossy().into_owned(),
        project: facts.project.clone(),
    };
    Ok(SkillInjector::new(
        catalog,
        gateway_skill_guard::decide,
        scope,
        Vec::new(),
    ))
}

// Bind one slash runtime. The registry is rebuilt from the injected command
// rows so no host-side state survives by accident. An empty name or a duplicate
// canonical name refuses closed rather than silently overwriting a requirement.
// The executor is the only source of output and is called only after the pure
// gate admits the command.
pub fn build_slash_runtime<F>(
    facts: impl Borrow<SkillSlashFacts>,
    executor: F,
) -> Result<SlashRuntime, WireRefusal>
where
    F: Fn(&str, &[String], &str) -> Result<Value, SlashError> + Send + Sync + 'static,
{
    let facts: &SkillSlashFacts = facts.borrow();
    if !valid_profile_id(&facts.bound_profile) {
        return Err(WireRefusal::UnboundProfile);
    }
    if facts.allowed_commands.is_empty() {
        return Err(WireRefusal::MissingCommands);
    }
    let mut registry: BTreeMap<String, CommandSpec> = BTreeMap::new();
    for (name, capability, profile) in &facts.allowed_commands {
        let key = name.to_ascii_lowercase();
        let capability = capability.as_ref().cloned();
        let profile = profile.as_ref().cloned();
        if key.is_empty()
            || registry
                .insert(key, CommandSpec::new(capability, profile))
                .is_some()
        {
            return Err(WireRefusal::MissingCommands);
        }
    }
    Ok(SlashRuntime::new(
        facts.bound_profile.clone(),
        registry,
        executor,
    ))
}

// --------------------------------------------------------------------------- //
// Unit tests (fake catalog reader + fake executor; no ambient state)
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;

    use crate::live_skill_injector::TurnFacts;
    use crate::live_slash_runtime::{SlashFacts, SlashRefusal, SlashResult};
    use crate::llm::Message;

    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SECRET: &str = "sk-WIRE-SKILL-SLASH-SECRET";

    fn facts() -> SkillSlashFacts {
        SkillSlashFacts {
            catalog_path: Some(PathBuf::from("/injected/skill_catalog.json")),
            bound_profile: "default".to_string(),
            home: PathBuf::from("/homes/wire"),
            project: String::new(),
            allowed_commands: vec![
                ("echo".to_string(), None, None),
                (
                    "whoami".to_string(),
                    Some("session:read".to_string()),
                    Some("default".to_string()),
                ),
            ],
            now_ms: 100,
        }
    }

    fn skill(body: &str) -> Value {
        json!({
            "name": "deploy",
            "source": "official",
            "body": body,
            "home": "/homes/wire",
            "keywords": ["deploy"],
            "frontmatter": {
                "has_fence": true,
                "name": "deploy",
                "dir_name": "deploy",
                "description": "Do one useful thing.",
                "required_fields_present": true,
                "has_tags": true
            },
            "path": {
                "skill_root": "/homes/wire/skills/deploy",
                "relative_path": "SKILL.md"
            },
            "activation": { "platform": "win32" }
        })
    }

    fn reader(_path: &Path) -> Result<Value, String> {
        Ok(json!([skill("DEPLOY BODY")]))
    }

    fn turn_facts() -> TurnFacts {
        TurnFacts {
            turn_id: "turn-1".to_string(),
            now_ms: 100,
        }
    }

    #[test]
    fn injector_builds_and_applies_one_user_row() {
        let mut injector = build_skill_injector(facts(), reader).expect("injector built");
        let plan = injector.plan("please deploy now", &turn_facts());
        assert!(plan.should_inject());
        assert_eq!(plan.activated, vec!["deploy"]);

        let original = vec![
            Message::text("system", "SYS byte-stable"),
            Message::text("user", "please deploy now"),
        ];
        let out = injector.apply(original.clone(), &plan);
        assert_eq!(out.len(), original.len() + 1);
        assert_eq!(out[0].text_content(), "SYS byte-stable");
        assert_eq!(out[1].text_content(), "please deploy now");
        assert_eq!(out[2].role, "user");
        assert!(out[2].text_content().contains("DEPLOY BODY"));

        let replay = injector.apply(out.clone(), &plan);
        assert_eq!(replay.len(), out.len());
    }

    #[test]
    fn slash_runtime_builds_and_executes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let runtime = build_slash_runtime(facts(), move |name, args, profile| {
            seen.fetch_add(1, Ordering::SeqCst);
            assert_eq!(name, "echo");
            assert_eq!(args, &["payload".to_string()][..]);
            assert_eq!(profile, "default");
            Ok(json!({"ok": true}))
        })
        .expect("runtime built");

        let parse = runtime.parse("/echo payload");
        let result = runtime.execute(&parse, &SlashFacts::default());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            result,
            SlashResult::Executed {
                output: json!({"ok": true})
            }
        );
        assert_eq!(runtime.command_names(), vec!["echo", "whoami"]);
    }

    #[test]
    fn unknown_command_is_refused_before_the_executor_runs() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let runtime = build_slash_runtime(facts(), move |_, _, _| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(Value::Null)
        })
        .expect("runtime built");

        let parse = runtime.parse("/not-a-command");
        assert_eq!(
            runtime.execute(&parse, &SlashFacts::default()),
            SlashResult::Refused(SlashRefusal::UnknownCommand)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn missing_catalog_commands_and_profile_fail_closed() {
        let mut bad = facts();
        bad.catalog_path = None;
        assert_eq!(
            build_skill_injector(&bad, reader).unwrap_err(),
            WireRefusal::MissingCatalog
        );

        bad = facts();
        bad.catalog_path = Some(PathBuf::new());
        assert_eq!(
            build_skill_injector(&bad, reader).unwrap_err(),
            WireRefusal::MissingCatalog
        );

        bad = facts();
        assert_eq!(
            build_skill_injector(&bad, |_| Err("reader exploded".to_string())).unwrap_err(),
            WireRefusal::MissingCatalog
        );

        bad = facts();
        assert_eq!(
            build_skill_injector(&bad, |_| Ok(json!([]))).unwrap_err(),
            WireRefusal::EmptyCatalog
        );
        assert_eq!(
            build_skill_injector(&bad, |_| Ok(json!({"entries": []}))).unwrap_err(),
            WireRefusal::EmptyCatalog
        );
        assert_eq!(
            build_skill_injector(&bad, |_| Ok(
                json!({"entries": [skill("DEPLOY BODY")], "expires_ms": 5})
            ))
            .unwrap_err(),
            WireRefusal::CatalogExpired
        );

        bad = facts();
        bad.bound_profile = String::new();
        assert_eq!(
            build_skill_injector(&bad, reader).unwrap_err(),
            WireRefusal::UnboundProfile
        );

        bad = facts();
        bad.allowed_commands.clear();
        assert_eq!(
            build_slash_runtime(&bad, |_, _, _| Ok(Value::Null)).unwrap_err(),
            WireRefusal::MissingCommands
        );

        bad = facts();
        bad.bound_profile = "Not Valid!".to_string();
        assert_eq!(
            build_slash_runtime(&bad, |_, _, _| Ok(Value::Null)).unwrap_err(),
            WireRefusal::UnboundProfile
        );

        bad = facts();
        bad.allowed_commands.push(("echo".to_string(), None, None));
        assert_eq!(
            build_slash_runtime(&bad, |_, _, _| Ok(Value::Null)).unwrap_err(),
            WireRefusal::MissingCommands
        );
    }

    #[test]
    fn refusals_and_plans_never_echo_an_injected_secret() {
        let bad = facts();
        let Err(refusal) = build_skill_injector(&bad, |_| Err(SECRET.to_string())) else {
            panic!("catalog reader error must refuse");
        };
        assert_eq!(refusal, WireRefusal::MissingCatalog);
        let rendered = format!(
            "{refusal:?} {refusal} {} {}",
            refusal.as_str(),
            refusal.message()
        );
        assert!(!rendered.contains(SECRET), "{rendered}");

        let mut untrusted = skill(SECRET);
        untrusted["source"] = json!("someone/random");
        untrusted["findings"] = json!([{
            "pattern_id": "prompt_injection_ignore",
            "severity": "critical",
            "category": "injection",
            "file": "SKILL.md"
        }]);
        let mut injector = build_skill_injector(facts(), |_| Ok(json!([untrusted])))
            .expect("catalog shape is usable");
        let plan = injector.plan("please deploy now", &turn_facts());
        assert!(!plan.should_inject());
        let encoded = serde_json::to_string(&plan).unwrap_or_default();
        assert!(!encoded.contains(SECRET), "{encoded}");
        assert!(!format!("{:?}", plan.error_codes()).contains(SECRET));
        assert_eq!(
            injector.apply(Vec::new(), &plan).len(),
            0,
            "a refused plan appends no row"
        );
    }
}
