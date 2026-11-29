// Pure LOCALIZATION / MESSAGE-COPY decision core for the gateway backend.
// Rust port of the deterministic decisions in `agent/i18n.py`, `agent/i18n_layers.py`,
// `agent/i18n_languages.py`, `apps/shared/src/i18n.ts`, `tui_gateway/contracts/i18n.py`
// and the gateway/user-facing copy helpers (`storage_user_copy.py`,
// `gateway/platforms/api_server.py`). Fixtures:
// `migration/fixtures/gateway_i18n.json`.
//
// Purity contract: no env, config, filesystem, clock, socket, YAML/TS parsing or
// project imports. Every input arrives through `I18nFacts`. All messages, values
// and diagnostics are opaque placeholders; nothing here reads a secret or emits
// a raw value onto the user-facing channel.
//
// Decisions, in fail-closed order:
//   * locale resolution: explicit > HERMES_LANGUAGE > display.language > en;
//     each candidate goes normalize -> exact -> alias -> region base -> default.
//   * message projection: dotted key -> catalog template -> placeholder
//     substitution (Python str.format for `core`, TS positional for `tui` /
//     `desktop`); misses refuse with the bare key, never a synthesized string.
//   * pluralization: exactly one selects the `one` key, everything else `other`.
//   * format flags: bundled table -> pack metadata -> bare id / LTR; surfaces
//     are emitted in `SURFACES` order.
//   * copy separation: user-facing copy never carries raw diagnostic detail;
//     diagnostics refuse user content and secret-like values outright.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

// Pinned from `agent/i18n.py::DEFAULT_LANGUAGE` and `i18n_layers.SURFACES`.
pub const DEFAULT_LANGUAGE: &str = "en";
pub const CORE_SURFACE: &str = "core";
pub const SURFACES: [&str; 3] = [CORE_SURFACE, "tui", "desktop"];
// Pinned from `storage_user_copy.py::_STORAGE_FAILURES` unknown cause and the
// `No user content in INFO+ logs` rule in `gateway/AGENTS.md`.
pub const UNKNOWN_COPY_CODE: &str = "storage_unavailable";
pub const DIAGNOSTIC_MASK: &str = "***";
pub const DIAGNOSTIC_WITHHELD: &str = "<withheld>";

// Surface a `t()` caller is rendering for. `core` is the Python facade (named
// and positional `str.format`); the other two are the TS renderers (positional
// only, missing index renders empty) from `tui_gateway/contracts/i18n.py`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocaleSurface {
    #[default]
    Core,
    Tui,
    Desktop,
}

// Which source supplied the winning language id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSource {
    Explicit,
    Env,
    Config,
    #[default]
    Default,
}

// How a candidate id resolved against the supported set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageResolution {
    Exact,
    Alias,
    RegionStripped,
    #[default]
    FellBackDefault,
}

// Verdict of `resolve_language_id` (the `display.language` validator).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationVerdict {
    Accepted,
    UnknownLocale,
    InvalidId,
    #[default]
    Empty,
}

// What happened during placeholder substitution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatStatus {
    NoPlaceholders,
    Formatted,
    #[default]
    UnformattedMissing,
    KeyMiss,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluralCategory {
    One,
    #[default]
    Other,
}

// Highest layer that supplies a language, from `describe_language`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSourceKind {
    #[default]
    Bundled,
    Overlay,
    Plugin,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyChannel {
    #[default]
    UserFacing,
    Diagnostic,
}

// Classification of the raw detail a host wants to attach. Only `Classified`
// facts may reach a diagnostic; never echo user content or secret-like values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailKind {
    #[default]
    None,
    Classified,
    UserContent,
    SecretLike,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyDisposition {
    RenderUserCopy,
    BareKey,
    AllowDiagnostic,
    RefusedUserContent,
    #[default]
    RefusedSecretLike,
}

// All language inputs. `supported` and `aliases` are injected opaque tables:
// the live set (bundled U overlay U packs) and the natural-alias map read from
// the pinned Python source by the fixture generator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LanguageFacts {
    pub explicit: String,
    pub env: String,
    pub config: String,
    pub supported: Vec<String>,
    pub aliases: Vec<(String, String)>,
}

// One `t(key, **kwargs)` call. `template` is `None` on a catalog miss.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageFacts {
    pub surface: LocaleSurface,
    pub key: String,
    pub template: Option<String>,
    pub named: Vec<(String, String)>,
    pub positional: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluralFacts {
    pub count: i64,
    pub one_key: String,
    pub other_key: String,
}

// Endonym/script metadata for the resolved language. Bundled facts win over
// pack facts for endonym and rtl, matching `describe_language`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FormatFacts {
    pub lang: String,
    pub bundled_endonym: Option<String>,
    pub bundled_rtl: Option<bool>,
    pub pack_endonym: Option<String>,
    pub pack_rtl: Option<bool>,
    pub overlay_present: bool,
    pub pack_present: bool,
    pub surfaces: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopyFacts {
    pub channel: CopyChannel,
    pub cause_bucket: String,
    pub copy_codes: Vec<(String, String)>,
    pub detail_kind: DetailKind,
    pub raw_detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct I18nFacts {
    pub language: LanguageFacts,
    pub validation_input: String,
    pub message: MessageFacts,
    pub plural: PluralFacts,
    pub format: FormatFacts,
    pub copy: CopyFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LanguageDecision {
    pub lang: String,
    pub source: LanguageSource,
    pub resolution: LanguageResolution,
    pub normalized: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationDecision {
    pub verdict: ValidationVerdict,
    pub canonical: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageDecision {
    pub key: String,
    pub status: FormatStatus,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluralDecision {
    pub category: PluralCategory,
    pub selected_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormatDecision {
    pub lang: String,
    pub endonym: String,
    pub rtl: bool,
    pub dir: String,
    pub source: LanguageSourceKind,
    pub surfaces: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CopyDecision {
    pub channel: CopyChannel,
    pub disposition: CopyDisposition,
    pub emitted: String,
    pub emits_detail: bool,
    pub code: String,
}

// Field order is part of the replay wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct I18nVerdict {
    pub language: LanguageDecision,
    pub validation: ValidationDecision,
    pub message: MessageDecision,
    pub plural: PluralDecision,
    pub format: FormatDecision,
    pub copy: CopyDecision,
}

// `i18n_layers.normalize_language_id`: lowercase, `_` -> `-`, trimmed.
pub fn normalize_language_id(value: &str) -> String {
    value.trim().to_lowercase().replace('_', "-")
}

// `i18n_layers.is_language_id`: `^[a-z]{2,3}(-[a-z0-9]{2,8})*$`, full match,
// implemented without a regex dependency.
pub fn is_language_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut first = true;
    while i < bytes.len() {
        if first {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_lowercase() {
                i += 1;
            }
            if !(2..=3).contains(&(i - start)) {
                return false;
            }
            first = false;
        } else {
            if bytes[i] != b'-' {
                return false;
            }
            i += 1;
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_lowercase() || bytes[i].is_ascii_digit()) {
                i += 1;
            }
            if !(2..=8).contains(&(i - start)) {
                return false;
            }
        }
    }
    true
}

// `agent.i18n.resolve_language_id`: canonical id or `None` when no layer
// supplies it. Order is exact -> alias -> region base; no layer is consulted
// after a miss (fail closed to the caller's default).
pub fn resolve_language_id(
    value: &str,
    supported: &[String],
    aliases: &[(String, String)],
) -> (Option<String>, LanguageResolution) {
    let key = normalize_language_id(value);
    if key.is_empty() {
        return (None, LanguageResolution::FellBackDefault);
    }
    if supported.iter().any(|lang| lang == &key) {
        return (Some(key), LanguageResolution::Exact);
    }
    if let Some((_, canonical)) = aliases.iter().find(|(alias, _)| alias == &key) {
        if supported.iter().any(|lang| lang == canonical) {
            return (Some(canonical.clone()), LanguageResolution::Alias);
        }
    }
    let base = key.split('-').next().unwrap_or("").to_string();
    if supported.iter().any(|lang| lang == &base) {
        return (Some(base), LanguageResolution::RegionStripped);
    }
    (None, LanguageResolution::FellBackDefault)
}

// Validation decision for `display.language`: shape errors and unsupported ids
// are distinct, both refuse with no canonical id.
pub fn validation_decision(value: &str, facts: &LanguageFacts) -> ValidationDecision {
    let normalized = normalize_language_id(value);
    if normalized.is_empty() {
        return ValidationDecision {
            verdict: ValidationVerdict::Empty,
            canonical: None,
        };
    }
    let (canonical, _) = resolve_language_id(value, &facts.supported, &facts.aliases);
    let verdict = if canonical.is_some() {
        ValidationVerdict::Accepted
    } else if !is_language_id(&normalized) {
        ValidationVerdict::InvalidId
    } else {
        ValidationVerdict::UnknownLocale
    };
    ValidationDecision { verdict, canonical }
}

// `_resolve_language` + `_normalize_lang`: the first non-empty candidate wins;
// an unresolvable candidate goes to `en` rather than trying a lower-priority
// source (mirrors `t()`'s explicit `lang=` short-circuit).
pub fn language_decision(facts: &LanguageFacts) -> LanguageDecision {
    let (candidate, source) = if !facts.explicit.is_empty() {
        (facts.explicit.as_str(), LanguageSource::Explicit)
    } else if !facts.env.is_empty() {
        (facts.env.as_str(), LanguageSource::Env)
    } else if !facts.config.is_empty() {
        (facts.config.as_str(), LanguageSource::Config)
    } else {
        ("", LanguageSource::Default)
    };
    let normalized = normalize_language_id(candidate);
    let (resolved, resolution) = resolve_language_id(candidate, &facts.supported, &facts.aliases);
    match resolved {
        Some(lang) => LanguageDecision {
            lang,
            source,
            resolution,
            normalized,
        },
        None => LanguageDecision {
            lang: DEFAULT_LANGUAGE.to_string(),
            source: LanguageSource::Default,
            resolution: LanguageResolution::FellBackDefault,
            normalized,
        },
    }
}

// Python `str.format` subset used by catalogs: `{name}` and `{0}` fields,
// `{{` / `}}` escapes. A missing field makes `t()` return the unformatted value,
// so this returns `Err` instead of partially substituting.
fn substitute_core(
    template: &str,
    named: &[(String, String)],
    positional: &[String],
) -> Result<(String, bool), ()> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut had_field = false;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' {
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                out.push('{');
                i += 2;
                continue;
            }
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '}' {
                j += 1;
            }
            if j == chars.len() {
                out.push('{');
                i += 1;
                continue;
            }
            let field: String = chars[i + 1..j].iter().collect();
            had_field = true;
            let value = if let Some((_, value)) = named.iter().find(|(key, _)| key == &field) {
                Some(value.clone())
            } else if !field.is_empty() && field.chars().all(|c| c.is_ascii_digit()) {
                field
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| positional.get(index).cloned())
            } else {
                None
            };
            match value {
                Some(value) => out.push_str(&value),
                None => return Err(()),
            }
            i = j + 1;
            continue;
        }
        if chars[i] == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
            out.push('}');
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    Ok((out, had_field))
}

// TS `formatPositional`: only `{\d+}` fields are substituted; a missing or
// out-of-range index renders empty, and every other placeholder is left alone
// (`apps/shared/src/i18n.ts::formatPositional`).
fn substitute_positional(template: &str, positional: &[String]) -> (String, bool) {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut had_field = false;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < chars.len() && chars[j] == '}' {
                had_field = true;
                let index: String = chars[i + 1..j].iter().collect();
                let value = index
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| positional.get(n).map(String::as_str))
                    .unwrap_or("");
                out.push_str(value);
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    (out, had_field)
}

// Dotted key -> text projection. An unknown key is a refused, bare-key return.
pub fn message_decision(facts: &MessageFacts) -> MessageDecision {
    let key = facts.key.clone();
    let Some(template) = facts.template.as_deref() else {
        return MessageDecision {
            key: key.clone(),
            status: FormatStatus::KeyMiss,
            text: key,
        };
    };
    if facts.surface == LocaleSurface::Core {
        match substitute_core(template, &facts.named, &facts.positional) {
            Ok((text, false)) => MessageDecision {
                key,
                status: FormatStatus::NoPlaceholders,
                text,
            },
            Ok((text, true)) => MessageDecision {
                key,
                status: FormatStatus::Formatted,
                text,
            },
            Err(()) => MessageDecision {
                key,
                status: FormatStatus::UnformattedMissing,
                text: template.to_string(),
            },
        }
    } else {
        let (text, had_field) = substitute_positional(template, &facts.positional);
        MessageDecision {
            key,
            status: if had_field {
                FormatStatus::Formatted
            } else {
                FormatStatus::NoPlaceholders
            },
            text,
        }
    }
}

// `count == 1` -> the `one` key; zero, negative and plural counts -> `other`.
pub fn plural_decision(facts: &PluralFacts) -> PluralDecision {
    if facts.count == 1 {
        PluralDecision {
            category: PluralCategory::One,
            selected_key: facts.one_key.clone(),
        }
    } else {
        PluralDecision {
            category: PluralCategory::Other,
            selected_key: facts.other_key.clone(),
        }
    }
}

// Endonym / rtl / document direction / source / ordered surfaces from
// `i18n_languages.describe_language` and `i18n.ts::applyDocumentLocale`.
pub fn format_decision(facts: &FormatFacts) -> FormatDecision {
    let lang = if facts.lang.is_empty() {
        DEFAULT_LANGUAGE.to_string()
    } else {
        facts.lang.clone()
    };
    let bundled = facts
        .bundled_endonym
        .as_deref()
        .filter(|value| !value.is_empty());
    let pack = facts
        .pack_endonym
        .as_deref()
        .filter(|value| !value.is_empty());
    let endonym = bundled.or(pack).unwrap_or(&lang).to_string();
    let rtl = facts.bundled_rtl.or(facts.pack_rtl).unwrap_or(false);
    let source = if facts.pack_present {
        LanguageSourceKind::Plugin
    } else if facts.overlay_present && bundled.is_none() {
        LanguageSourceKind::Overlay
    } else {
        LanguageSourceKind::Bundled
    };
    let surfaces = SURFACES
        .iter()
        .filter(|surface| {
            facts
                .surfaces
                .iter()
                .any(|value| value.as_str() == &surface[..])
        })
        .map(|surface| surface.to_string())
        .collect();
    FormatDecision {
        lang,
        endonym,
        rtl,
        dir: if rtl { "rtl" } else { "ltr" }.to_string(),
        source,
        surfaces,
    }
}

// Diagnostic / user-facing copy separation. User copy renders only the already
// projected `t()` text (never raw detail); diagnostics may emit only classified
// facts, and refuse user content and secret-like values with a fixed marker.
pub fn copy_decision(facts: &CopyFacts, message: &MessageDecision) -> CopyDecision {
    let code = if facts.channel == CopyChannel::UserFacing {
        facts
            .copy_codes
            .iter()
            .find(|(cause, _)| cause == &facts.cause_bucket)
            .map(|(_, code)| code.clone())
            .unwrap_or_else(|| UNKNOWN_COPY_CODE.to_string())
    } else {
        String::new()
    };
    match facts.channel {
        CopyChannel::UserFacing => {
            let disposition = if message.status == FormatStatus::KeyMiss {
                CopyDisposition::BareKey
            } else {
                CopyDisposition::RenderUserCopy
            };
            CopyDecision {
                channel: facts.channel,
                disposition,
                emitted: message.text.clone(),
                emits_detail: false,
                code,
            }
        }
        CopyChannel::Diagnostic => match facts.detail_kind {
            DetailKind::SecretLike => CopyDecision {
                channel: facts.channel,
                disposition: CopyDisposition::RefusedSecretLike,
                emitted: DIAGNOSTIC_MASK.to_string(),
                emits_detail: false,
                code,
            },
            DetailKind::UserContent => CopyDecision {
                channel: facts.channel,
                disposition: CopyDisposition::RefusedUserContent,
                emitted: DIAGNOSTIC_WITHHELD.to_string(),
                emits_detail: false,
                code,
            },
            _ => CopyDecision {
                channel: facts.channel,
                disposition: CopyDisposition::AllowDiagnostic,
                emitted: facts.raw_detail.clone(),
                emits_detail: !facts.raw_detail.is_empty(),
                code,
            },
        },
    }
}

// Compose the six decisions into one byte-replayable verdict.
pub fn decide(facts: &I18nFacts) -> I18nVerdict {
    let language = language_decision(&facts.language);
    let validation = validation_decision(&facts.validation_input, &facts.language);
    let message = message_decision(&facts.message);
    let plural = plural_decision(&facts.plural);
    let format = format_decision(&facts.format);
    let copy = copy_decision(&facts.copy, &message);
    I18nVerdict {
        language,
        validation,
        message,
        plural,
        format,
        copy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supported() -> Vec<String> {
        vec!["en", "de", "fr", "ja", "pt", "ar", "zh", "zh-hant", "pl"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn empty_facts_fail_closed() {
        let verdict = decide(&I18nFacts::default());
        assert_eq!(verdict.language.lang, DEFAULT_LANGUAGE);
        assert_eq!(verdict.language.source, LanguageSource::Default);
        assert_eq!(verdict.validation.verdict, ValidationVerdict::Empty);
        assert_eq!(verdict.message.status, FormatStatus::KeyMiss);
        assert_eq!(verdict.message.text, "");
        assert_eq!(verdict.plural.category, PluralCategory::Other);
        assert_eq!(verdict.format.dir, "ltr");
        assert_eq!(verdict.format.endonym, DEFAULT_LANGUAGE);
        assert_eq!(verdict.copy.disposition, CopyDisposition::BareKey);
        assert!(!verdict.copy.emits_detail);
    }

    #[test]
    fn alias_region_and_pack_only_resolution() {
        let aliases = vec![
            ("zh-tw".to_string(), "zh-hant".to_string()),
            ("jp".to_string(), "ja".to_string()),
            ("pt-br".to_string(), "pt".to_string()),
        ];
        assert_eq!(
            resolve_language_id("ZH_TW", &supported(), &aliases),
            (Some("zh-hant".to_string()), LanguageResolution::Alias)
        );
        assert_eq!(
            resolve_language_id("ja-JP", &supported(), &aliases),
            (Some("ja".to_string()), LanguageResolution::RegionStripped)
        );
        assert_eq!(
            resolve_language_id("pl", &supported(), &aliases),
            (Some("pl".to_string()), LanguageResolution::Exact)
        );
        assert_eq!(
            resolve_language_id("xx-XX", &supported(), &aliases),
            (None, LanguageResolution::FellBackDefault)
        );
        assert!(is_language_id("sr-latn-rs"));
        assert!(!is_language_id("english"));
        assert!(!is_language_id("en_US"));
    }

    #[test]
    fn invalid_explicit_value_never_falls_through_to_env() {
        let facts = LanguageFacts {
            explicit: "not a language!".to_string(),
            env: "de".to_string(),
            config: "fr".to_string(),
            supported: supported(),
            ..LanguageFacts::default()
        };
        let decision = language_decision(&facts);
        assert_eq!(decision.lang, DEFAULT_LANGUAGE);
        assert_eq!(decision.source, LanguageSource::Default);
        assert_eq!(decision.resolution, LanguageResolution::FellBackDefault);
        assert_eq!(
            validation_decision("not a language!", &facts).verdict,
            ValidationVerdict::InvalidId
        );
    }

    #[test]
    fn placeholder_failure_is_fail_closed_per_surface() {
        let core = MessageFacts {
            key: "gateway.model.error_prefix".to_string(),
            template: Some("Error: {error}".to_string()),
            named: vec![],
            ..MessageFacts::default()
        };
        let decision = message_decision(&core);
        assert_eq!(decision.status, FormatStatus::UnformattedMissing);
        assert_eq!(decision.text, "Error: {error}");

        let core_ok = MessageFacts {
            named: vec![("error".to_string(), "OPAQUE".to_string())],
            ..core
        };
        assert_eq!(message_decision(&core_ok).text, "Error: OPAQUE");

        let tui = MessageFacts {
            surface: LocaleSurface::Tui,
            template: Some("{0} of {1} tools on".to_string()),
            positional: vec!["3".to_string()],
            ..MessageFacts::default()
        };
        assert_eq!(message_decision(&tui).text, "3 of  tools on");
    }

    #[test]
    fn plural_and_format_flags_follow_real_rules() {
        assert_eq!(
            plural_decision(&PluralFacts {
                count: 1,
                one_key: "branch.branched_one".to_string(),
                other_key: "branch.branched_many".to_string(),
            }),
            PluralDecision {
                category: PluralCategory::One,
                selected_key: "branch.branched_one".to_string(),
            }
        );
        let flags = format_decision(&FormatFacts {
            lang: "ar".to_string(),
            bundled_endonym: Some("العربية".to_string()),
            bundled_rtl: Some(true),
            pack_rtl: Some(false),
            pack_present: true,
            surfaces: vec!["desktop".to_string(), "core".to_string()],
            ..FormatFacts::default()
        });
        assert!(flags.rtl);
        assert_eq!(flags.dir, "rtl");
        assert_eq!(flags.endonym, "العربية");
        assert_eq!(flags.source, LanguageSourceKind::Plugin);
        assert_eq!(flags.surfaces, vec!["core", "desktop"]);
    }

    #[test]
    fn diagnostics_never_emit_user_content_or_secrets() {
        let message = message_decision(&MessageFacts {
            key: "gateway.config_read_failed".to_string(),
            template: Some("Could not read config.yaml: {error}".to_string()),
            named: vec![("error".to_string(), "OPAQUE_DETAIL".to_string())],
            ..MessageFacts::default()
        });
        let user = copy_decision(
            &CopyFacts {
                channel: CopyChannel::UserFacing,
                cause_bucket: "locked".to_string(),
                copy_codes: vec![("locked".to_string(), "storage_locked".to_string())],
                ..CopyFacts::default()
            },
            &message,
        );
        assert_eq!(user.disposition, CopyDisposition::RenderUserCopy);
        assert_eq!(user.code, "storage_locked");
        // User copy renders only the projected t() text, including named template
        // values; raw classified detail is never emitted via this channel.
        assert_eq!(user.emitted, message.text);
        assert!(!user.emits_detail);
        assert!(!user.emitted.contains("sk-OPAQUE"));

        let secret = copy_decision(
            &CopyFacts {
                channel: CopyChannel::Diagnostic,
                detail_kind: DetailKind::SecretLike,
                raw_detail: "sk-OPAQUE".to_string(),
                ..CopyFacts::default()
            },
            &message,
        );
        assert_eq!(secret.disposition, CopyDisposition::RefusedSecretLike);
        assert_eq!(secret.emitted, DIAGNOSTIC_MASK);
        assert!(!secret.emitted.contains("sk-OPAQUE"));
    }
}
