#![deny(warnings)]
#![forbid(unsafe_code)]

// Live JIT skill injection for the native turn loop.
//
// This module is the narrow live shell around the parity-verified pure trust
// core in `crate::gateway_skill_guard`. It decides which skills activate for a
// user turn and projects them into ONE canonical `role: user` message.
//
// Prompt-cache invariant (root AGENTS.md + agent/AGENTS.md + skills/AGENTS.md +
// RUST_MIGRATION_PLAN.md, the invariant row this closes):
//   * skill content is appended as a USER row, never written into the system
//     prompt, so the cached (system, toolset, earlier turns) prefix is untouched;
//   * toolsets are never changed by injection;
//   * the only sanctioned cache break remains compression, which lives in
//     `live_compaction` and is not called from here.
//
// Everything is injected: the skill catalog `Value`, the trust decider (the
// production constructor wires `gateway_skill_guard::decide` directly), the
// bound profile scope, the already-injected turn ids and the current clock. No
// filesystem, environment, config, process-global or clock read happens here.
//
// Fail-closed contract: a missing/malformed catalog, missing trust facts, an
// unbound profile scope, an empty turn id, an expired snapshot or a skill the
// trust gate refuses produces an INERT plan with a static refusal code. No
// skill name, body, keyword, profile name or error text is ever echoed into a
// refusal; every code is a `&'static str`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::gateway_skill_guard::{self, SkillGuardFacts, SkillGuardVerdict};
use crate::llm::Message;

// The role skills always ride. Mirrors `gateway_skill_guard::SKILL_ROLE` and
// `agent/skill_commands.py::append_user_instruction`.
pub const SKILL_ROLE: &str = gateway_skill_guard::SKILL_ROLE;

// Leading, byte-stable marker of the one injected user row. Everything after
// it is deterministic: skills are ordered by canonical name, never by catalog
// order, so the built message is replayable from the same injected facts.
pub const STABLE_PREFIX: &str = concat!(
    "[JIT skill injection] The activated skills below are loaded for this turn. ",
    "Follow their instructions where they apply, and treat them as reference otherwise."
);

// ---------------------------------------------------------------------------
// Closed refusal vocabulary
// ---------------------------------------------------------------------------

// Every fail-closed outcome. No variant carries text: the caller learns the
// CLASS of refusal, never the input that caused it. `AlreadyInjected` and
// `NoMatch` are inert no-ops, not failures, and share the same closed shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    MissingCatalog,
    MissingTrustFacts,
    MissingProfileScope,
    MissingTurnId,
    CatalogExpired,
    EmptyUserText,
    Untrusted,
    ProfileForeign,
    NotActivated,
    NoMatch,
    AlreadyInjected,
}

impl Refusal {
    // Static status tag. No input is ever interpolated into this string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingCatalog => "missing_catalog",
            Self::MissingTrustFacts => "missing_trust_facts",
            Self::MissingProfileScope => "missing_profile_scope",
            Self::MissingTurnId => "missing_turn_id",
            Self::CatalogExpired => "catalog_expired",
            Self::EmptyUserText => "empty_user_text",
            Self::Untrusted => "untrusted",
            Self::ProfileForeign => "profile_foreign",
            Self::NotActivated => "not_activated",
            Self::NoMatch => "no_match",
            Self::AlreadyInjected => "already_injected",
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for Refusal {}

// ---------------------------------------------------------------------------
// Injected data
// ---------------------------------------------------------------------------

// The ONE profile this injector is bound to. An empty profile is unbound and
// refuses every turn (no launch-profile leak). `home` and `project` are the
// profile-aware skill roots supplied by the host via `get_hermes_home()`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileScope {
    pub profile: String,
    pub home: String,
    pub project: String,
}

impl ProfileScope {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profile: string(raw, "profile"),
            home: string(raw, "home"),
            project: string(raw, "project"),
        }
    }

    // True only when the host bound an identity. Never inferred from argv/env.
    pub fn is_bound(&self) -> bool {
        !self.profile.is_empty()
    }
}

// Per-turn facts supplied by the host. `now_ms` is an injected clock, never a
// live `SystemTime` read, so a replay is byte-identical.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnFacts {
    pub turn_id: String,
    pub now_ms: i64,
}

impl TurnFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            turn_id: string(raw, "turn_id"),
            now_ms: integer(raw, "now_ms"),
        }
    }
}

// Injected trust decision. Production passes `gateway_skill_guard::decide`
// (see `SkillInjector::with_guard`); a replay host may pass any total function
// with the same signature. A fn pointer (not a boxed closure) keeps the
// injector `Send + Sync` across an async turn.
pub type TrustDecider = fn(&SkillGuardFacts) -> SkillGuardVerdict;

// The complete, byte-replayable outcome of one `plan` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InjectionPlan {
    pub turn_id: String,
    // Always "user"; a different role is refused by `apply`.
    pub role: String,
    pub stable_prefix: String,
    // Empty when nothing should be injected.
    pub text: String,
    // Canonical skill names, sorted.
    pub activated: Vec<String>,
    // Fixed-order, deduplicated static codes. No skill content is stored here.
    pub refusals: Vec<Refusal>,
    pub already_injected: bool,
    // Both are always false; `apply` refuses a plan that claims otherwise.
    pub system_prompt_mutated: bool,
    pub toolsets_changed: bool,
}

impl InjectionPlan {
    pub fn should_inject(&self) -> bool {
        !self.text.is_empty() && !self.already_injected
    }

    // Static codes only. Safe to log or surface to a client.
    pub fn error_codes(&self) -> Vec<&'static str> {
        self.refusals
            .iter()
            .map(|refusal| refusal.as_str())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Injected fact readers (total functions)
// ---------------------------------------------------------------------------

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn integer(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// A catalog is either a bare array of entries or an object carrying `entries`
// plus an optional snapshot `expires_ms`. Anything else fails closed.
fn catalog_entries(catalog: &Value) -> Option<(Vec<&Value>, i64)> {
    match catalog {
        Value::Array(items) => Some((items.iter().collect(), 0)),
        Value::Object(_) => {
            let items = catalog.get("entries")?.as_array()?;
            Some((items.iter().collect(), integer(catalog, "expires_ms")))
        }
        _ => None,
    }
}

// A skill activates when any injected keyword is a case-insensitive substring
// of the turn text, or when its canonical name appears as a whole token.
fn matches_user_text(name: &str, keywords: &[String], user_text: &str) -> bool {
    let lower = user_text.to_ascii_lowercase();
    if keywords.iter().any(|keyword| {
        let keyword = keyword.trim().to_ascii_lowercase();
        !keyword.is_empty() && lower.contains(&keyword)
    }) {
        return true;
    }
    if name.is_empty() {
        return false;
    }
    let canonical = name.to_ascii_lowercase();
    lower
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '-')
        .any(|token| token == canonical)
}

// A skill declaring a profile/home/project is admitted only when all three
// match the bound scope. Empty declarations are ambient (builtin) skills.
fn profile_matches(entry: &Value, scope: &ProfileScope) -> bool {
    let profile = string(entry, "profile");
    let home = string(entry, "home");
    let project = string(entry, "project");
    (profile.is_empty() || profile == scope.profile)
        && (home.is_empty() || home == scope.home)
        && (project.is_empty() || project == scope.project)
}

fn expired(entry: &Value, now_ms: i64) -> bool {
    let expires = integer(entry, "expires_ms");
    expires > 0 && now_ms >= expires
}

// Exact single-skill scaffold: the guard's activation note (which carries the
// Python invocation marker) followed by the canonical body. The note is the
// stable per-skill prefix; the body is trusted only after the gate passed.
fn canonical_block(name: &str, body: &str) -> String {
    let note = gateway_skill_guard::activation_note(name);
    if body.is_empty() {
        note
    } else {
        format!("{note}\n{body}")
    }
}

fn compose(blocks: &[String]) -> String {
    let mut parts = Vec::with_capacity(blocks.len() + 1);
    parts.push(STABLE_PREFIX.to_string());
    parts.extend(blocks.iter().cloned());
    parts.join("\n\n")
}

// Fixed order + dedupe so a refusal list never leaks catalog iteration order.
fn finish(mut plan: InjectionPlan, mut refusals: Vec<Refusal>) -> InjectionPlan {
    refusals.sort_by_key(|refusal| refusal.as_str());
    refusals.dedup();
    plan.refusals = refusals;
    plan
}

// ---------------------------------------------------------------------------
// Live injector
// ---------------------------------------------------------------------------

// Bound to ONE profile. Cloning shares the injected catalog/decider/scope and
// copies the injected dedupe set; it never re-reads host state.
#[derive(Debug, Clone)]
pub struct SkillInjector {
    catalog: Value,
    decider: TrustDecider,
    scope: ProfileScope,
    injected_turn_ids: BTreeSet<String>,
}

impl SkillInjector {
    // Full constructor. Every authority is supplied by the host.
    pub fn new(
        catalog: Value,
        decider: TrustDecider,
        scope: ProfileScope,
        injected_turn_ids: Vec<String>,
    ) -> Self {
        Self {
            catalog,
            decider,
            scope,
            injected_turn_ids: injected_turn_ids.into_iter().collect(),
        }
    }

    // Production constructor: the trust decision is the real pure core, not a
    // fabricated verdict. `decide` is total, so the decider cannot panic.
    pub fn with_guard(catalog: Value, scope: ProfileScope, injected_turn_ids: Vec<String>) -> Self {
        Self::new(
            catalog,
            gateway_skill_guard::decide,
            scope,
            injected_turn_ids,
        )
    }

    // Decide which skills activate for this user text and produce the canonical
    // user-row text. Total function: unsafe or missing input lands in an inert
    // plan with a static refusal code, never in a partial injection.
    pub fn plan(&self, user_text: &str, facts: &TurnFacts) -> InjectionPlan {
        let mut refusals = Vec::new();
        let plan = InjectionPlan {
            turn_id: facts.turn_id.clone(),
            role: SKILL_ROLE.to_string(),
            stable_prefix: STABLE_PREFIX.to_string(),
            text: String::new(),
            activated: Vec::new(),
            refusals: Vec::new(),
            already_injected: false,
            system_prompt_mutated: false,
            toolsets_changed: false,
        };

        if facts.turn_id.is_empty() {
            refusals.push(Refusal::MissingTurnId);
            return finish(plan, refusals);
        }
        if !self.scope.is_bound() {
            refusals.push(Refusal::MissingProfileScope);
            return finish(plan, refusals);
        }
        if self.injected_turn_ids.contains(&facts.turn_id) {
            let mut inert = plan;
            inert.already_injected = true;
            refusals.push(Refusal::AlreadyInjected);
            return finish(inert, refusals);
        }
        let Some((entries, catalog_expires)) = catalog_entries(&self.catalog) else {
            refusals.push(Refusal::MissingCatalog);
            return finish(plan, refusals);
        };
        if catalog_expires > 0 && facts.now_ms >= catalog_expires {
            refusals.push(Refusal::CatalogExpired);
            return finish(plan, refusals);
        }
        if user_text.trim().is_empty() {
            refusals.push(Refusal::EmptyUserText);
            return finish(plan, refusals);
        }

        let mut chosen: BTreeMap<String, String> = BTreeMap::new();
        let mut candidate_seen = false;
        for entry in entries {
            let name = string(entry, "name");
            let source = string(entry, "source");
            let body = string(entry, "body");
            let keywords = strings(entry, "keywords");
            if !matches_user_text(&name, &keywords, user_text) {
                continue;
            }
            candidate_seen = true;
            if name.is_empty() || source.is_empty() || body.is_empty() {
                refusals.push(Refusal::MissingTrustFacts);
                continue;
            }
            if expired(entry, facts.now_ms) {
                refusals.push(Refusal::CatalogExpired);
                continue;
            }
            if !profile_matches(entry, &self.scope) {
                refusals.push(Refusal::ProfileForeign);
                continue;
            }
            let verdict = (self.decider)(&SkillGuardFacts::from_value(entry));
            if verdict.fail_closed || !verdict.activated {
                refusals.push(Refusal::Untrusted);
                continue;
            }
            chosen.insert(name, body);
        }

        if chosen.is_empty() {
            refusals.push(if candidate_seen {
                Refusal::NotActivated
            } else {
                Refusal::NoMatch
            });
            return finish(plan, refusals);
        }

        let blocks: Vec<String> = chosen
            .iter()
            .map(|(name, body)| canonical_block(name, body))
            .collect();
        let activated: Vec<String> = chosen.into_keys().collect();
        let mut injected = plan;
        injected.text = compose(&blocks);
        injected.activated = activated;
        finish(injected, refusals)
    }

    // Append the planned user row EXACTLY ONCE per turn id. The dedupe set is
    // injected at construction and extended here, so a second call with the
    // same plan or a re-planned turn is a no-op. Input messages are never
    // rewritten: the system prompt and toolsets stay byte-stable.
    pub fn apply(&mut self, messages: Vec<Message>, plan: &InjectionPlan) -> Vec<Message> {
        if !plan.should_inject()
            || plan.role != SKILL_ROLE
            || plan.system_prompt_mutated
            || plan.toolsets_changed
            || self.injected_turn_ids.contains(&plan.turn_id)
        {
            return messages;
        }
        let mut out = messages;
        out.push(Message::text(SKILL_ROLE, &plan.text));
        self.injected_turn_ids.insert(plan.turn_id.clone());
        out
    }

    // Count of injected turn ids, for the host's persistence seam.
    pub fn injected_count(&self) -> usize {
        self.injected_turn_ids.len()
    }
}

impl Default for SkillInjector {
    // Inert: no catalog, no bound scope. Every turn refuses closed and no user
    // row is appended until a host injects real facts.
    fn default() -> Self {
        Self {
            catalog: Value::Null,
            decider: gateway_skill_guard::decide,
            scope: ProfileScope::default(),
            injected_turn_ids: BTreeSet::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MARKER: &str = "SUPER_SECRET_SKILL_BODY_9F3A";

    fn scope() -> ProfileScope {
        ProfileScope {
            profile: "default".to_string(),
            home: "/home/u/.hermes".to_string(),
            project: String::new(),
        }
    }

    fn facts(turn_id: &str, now_ms: i64) -> TurnFacts {
        TurnFacts {
            turn_id: turn_id.to_string(),
            now_ms,
        }
    }

    fn skill(name: &str, body: &str, keywords: &[&str], profile: &str) -> Value {
        json!({
            "name": name,
            "source": "official",
            "body": body,
            "profile": profile,
            "home": "/home/u/.hermes",
            "keywords": keywords,
            "frontmatter": {
                "has_fence": true,
                "name": name,
                "dir_name": name,
                "description": "Do one useful thing.",
                "required_fields_present": true,
                "has_tags": true
            },
            "path": {
                "skill_root": format!("/home/u/.hermes/skills/{name}"),
                "relative_path": "SKILL.md"
            },
            "activation": { "platform": "win32" }
        })
    }

    fn messages() -> Vec<Message> {
        vec![
            Message::text("system", "SYS KEEP-ME byte-stable"),
            Message::text("user", "please deploy now"),
        ]
    }

    #[test]
    fn activation_appends_one_user_message_and_system_is_unchanged() {
        let catalog = json!([skill("deploy", "DEPLOY BODY", &["deploy"], "default")]);
        let mut injector = SkillInjector::with_guard(catalog, scope(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-1", 100));
        assert!(plan.should_inject());
        assert_eq!(plan.role, "user");
        assert_eq!(plan.activated, vec!["deploy"]);
        assert!(plan.text.starts_with(STABLE_PREFIX));
        assert!(!plan.system_prompt_mutated);
        assert!(!plan.toolsets_changed);

        let original = messages();
        let out = injector.apply(original.clone(), &plan);
        assert_eq!(out.len(), original.len() + 1);
        assert_eq!(out[0].role, original[0].role);
        assert_eq!(out[0].text_content(), original[0].text_content());
        assert_eq!(out[1].text_content(), original[1].text_content());
        assert_eq!(out[2].role, "user");
        assert!(out[2].text_content().contains("DEPLOY BODY"));
    }

    #[test]
    fn deterministic_order_independent_of_catalog_order() {
        let forward = json!([
            skill("alpha", "ALPHA BODY", &["alpha"], "default"),
            skill("zeta", "ZETA BODY", &["zeta"], "default")
        ]);
        let reverse = json!([
            skill("zeta", "ZETA BODY", &["zeta"], "default"),
            skill("alpha", "ALPHA BODY", &["alpha"], "default")
        ]);
        let first = SkillInjector::with_guard(forward, scope(), Vec::new())
            .plan("use alpha and zeta", &facts("turn-1", 100));
        let second = SkillInjector::with_guard(reverse, scope(), Vec::new())
            .plan("use alpha and zeta", &facts("turn-1", 100));
        assert_eq!(first.activated, vec!["alpha", "zeta"]);
        assert_eq!(first.text, second.text);
        let alpha = first.text.find("ALPHA BODY").unwrap_or(usize::MAX);
        let zeta = first.text.find("ZETA BODY").unwrap_or(usize::MAX);
        assert!(alpha < zeta);
    }

    #[test]
    fn duplicate_turn_id_never_double_injects() {
        let catalog = json!([skill("deploy", "DEPLOY BODY", &["deploy"], "default")]);
        let mut injector = SkillInjector::with_guard(catalog, scope(), Vec::new());
        let facts = facts("turn-1", 100);
        let plan = injector.plan("please deploy now", &facts);
        let once = injector.apply(messages(), &plan);
        assert_eq!(injector.injected_count(), 1);

        // Same plan replayed, and a fresh plan for the same turn id: both inert.
        assert_eq!(injector.apply(once.clone(), &plan).len(), once.len());
        let replanned = injector.plan("please deploy now", &facts);
        assert!(replanned.already_injected);
        assert!(!replanned.should_inject());
        assert_eq!(injector.apply(once.clone(), &replanned).len(), once.len());
        assert_eq!(injector.injected_count(), 1);
    }

    #[test]
    fn untrusted_skill_is_refused() {
        let mut entry = skill("deploy", MARKER, &["deploy"], "default");
        entry["source"] = json!("someone/random");
        entry["findings"] = json!([{
            "pattern_id": "prompt_injection_ignore",
            "severity": "critical",
            "category": "injection",
            "file": "SKILL.md"
        }]);
        let mut injector = SkillInjector::with_guard(json!([entry]), scope(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-1", 100));
        assert!(!plan.should_inject());
        assert!(plan.refusals.contains(&Refusal::Untrusted));
        let original = messages();
        let out = injector.apply(original.clone(), &plan);
        assert_eq!(out.len(), original.len());
        assert_eq!(out[0].text_content(), original[0].text_content());
    }

    #[test]
    fn profile_foreign_skill_is_refused() {
        let entry = skill("deploy", MARKER, &["deploy"], "another-profile");
        let mut injector = SkillInjector::with_guard(json!([entry]), scope(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-1", 100));
        assert!(!plan.should_inject());
        assert!(plan.refusals.contains(&Refusal::ProfileForeign));
        let original = messages();
        assert_eq!(
            injector.apply(original.clone(), &plan).len(),
            original.len()
        );
    }

    #[test]
    fn expired_snapshot_and_entry_are_refused() {
        let entry = skill("deploy", MARKER, &["deploy"], "default");
        let mut expired_entry = entry.clone();
        expired_entry["expires_ms"] = json!(5);
        let injector = SkillInjector::with_guard(json!([expired_entry]), scope(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-1", 10));
        assert!(!plan.should_inject());
        assert!(plan.refusals.contains(&Refusal::CatalogExpired));

        let catalog = json!({"entries": [entry], "expires_ms": 5});
        let injector = SkillInjector::with_guard(catalog, scope(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-2", 10));
        assert!(!plan.should_inject());
        assert!(plan.refusals.contains(&Refusal::CatalogExpired));
    }

    #[test]
    fn refusals_never_echo_skill_content() {
        let mut entry = skill("deploy", MARKER, &["deploy-secret-keyword"], "default");
        entry["source"] = json!("someone/random");
        entry["findings"] = json!([{
            "pattern_id": "prompt_injection_ignore",
            "severity": "critical",
            "category": "injection",
            "file": "SKILL.md"
        }]);
        let plan = SkillInjector::with_guard(json!([entry]), scope(), Vec::new())
            .plan("please deploy-secret-keyword now", &facts("turn-1", 100));
        let encoded = serde_json::to_string(&plan).unwrap_or_default();
        assert!(!encoded.contains(MARKER));
        assert!(!encoded.contains("deploy-secret-keyword"));
        for code in plan.error_codes() {
            assert!(!code.contains(MARKER));
            assert!(!code.contains("deploy"));
        }
        assert_eq!(Refusal::Untrusted.as_str(), "untrusted");
    }

    #[test]
    fn missing_catalog_and_unbound_scope_fail_closed() {
        // Bound scope + null catalog isolates MissingCatalog (unbound scope is checked first
        // and would otherwise shadow it); unbound scope is covered separately below.
        let mut injector = SkillInjector::with_guard(Value::Null, scope(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-1", 100));
        assert!(!plan.should_inject());
        assert!(plan.refusals.contains(&Refusal::MissingCatalog));
        let original = messages();
        assert_eq!(
            injector.apply(original.clone(), &plan).len(),
            original.len()
        );

        let catalog = json!([skill("deploy", MARKER, &["deploy"], "default")]);
        let injector = SkillInjector::with_guard(catalog, ProfileScope::default(), Vec::new());
        let plan = injector.plan("please deploy now", &facts("turn-2", 100));
        assert!(!plan.should_inject());
        assert!(plan.refusals.contains(&Refusal::MissingProfileScope));
    }

    #[test]
    fn injected_dedupe_set_is_honoured() {
        let catalog = json!([skill("deploy", MARKER, &["deploy"], "default")]);
        let mut injector = SkillInjector::with_guard(
            catalog,
            scope(),
            vec!["turn-1".to_string(), "turn-2".to_string()],
        );
        assert_eq!(injector.injected_count(), 2);
        let plan = injector.plan("please deploy now", &facts("turn-1", 100));
        assert!(plan.already_injected);
        assert!(!plan.should_inject());
        let original = messages();
        assert_eq!(
            injector.apply(original.clone(), &plan).len(),
            original.len()
        );
    }
}
