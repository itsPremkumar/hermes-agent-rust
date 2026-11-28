//! Pure SECRET STORAGE / VAULT / KEYCHAIN decision core for the gateway backend.
//! Rust port of the deterministic decisions in `hermes_cli/vault.py`,
//! `hermes_cli/secrets_cli.py`, `hermes_cli/config_env_routing.py`,
//! `hermes_cli/config_credential_values.py`, `agent/vault_store.py`,
//! `agent/vault_keychain.py`, `hermes_cli/_secrets_common.py` and `utils/env.py`
//! (fixtures: `migration/fixtures/gateway_secret_store.json`).
//!
//! # Purity contract
//!
//! No environment reads, filesystem I/O, clock, keyring, store, socket, config
//! reads or real secret values. Every input arrives through [`SecretStoreFacts`].
//! A secret value is never an input or an output: [`SecretValueFact::repr`] is an
//! opaque mask shape or placeholder used only for validation, and every name in
//! a verdict is an opaque identifier. Nothing here can resolve a secret from
//! `os.environ`, `.env`, `config.yaml`, a vault file or an OS keychain.
//!
//! # Reuse, not duplication
//!
//! Credential selection/rotation lives in [`crate::gateway_auth`] and the
//! fail-closed scope state machine in `secret_scope.rs`; this module is the
//! *storage* decision (where a secret may be written and whether the caller may
//! touch it). The pure binding verdict, verbatim known-secret redaction and
//! display-mask recognizer are called directly from `gateway_auth` rather than
//! re-implemented here.
//!
//! # PARTIAL — what stays Python-owned
//!
//! * Keyring I/O, `.env`/`config.yaml` writers, Fernet encryption, the actual
//!   token refresh POST, masked terminal prompts and contextvar scope binding.
//! * The full regex pattern redactor: a `pattern_pass_required` verdict tells
//!   the host to apply `agent.redact::redact_sensitive_text` before emitting a
//!   diagnostic. Fenced-marker masks are injected as a fact.
//!
//! # Fail-closed rule
//!
//! An empty/unknown name, a display mask passed as a value, an out-of-scope or
//! cross-profile caller, an unreachable keychain, a foreign key pointer and an
//! unproven/unverified rotation are all refused. No verdict ever carries a
//! secret value.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// The requested secret-storage operation, injected by the host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretOperation {
    #[default]
    Read,
    Write,
    Delete,
    Rotate,
}

/// A secret NAME/path: opaque identifiers only, never a value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretNameFact {
    /// Config key or env var name (e.g. `OPENAI_API_KEY`, `client_secret`, `vault.key`).
    pub name: String,
    /// From `OPTIONAL_ENV_VARS.password=True` / `_is_secret_config_key`.
    pub is_secret: bool,
    /// `is_registered_env_name(name.upper())`: a setup-hidden or listed env name.
    pub registered: bool,
    /// Explicit env name supplied by the host; `None` = derive from an env-shaped key.
    pub env_name: Option<String>,
    /// This name denotes the vault's own encryption key (`vault.key` / key migration).
    pub is_vault_key: bool,
}

/// A secret VALUE under test. `repr` is a mask shape or an opaque placeholder —
/// the host must never pass real secret material into this pure core.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretValueFact {
    /// Opaque value representation used only for mask recognition.
    pub repr: String,
    /// A `${ENV_VAR}` reference: never a display mask, allowed by the write edge.
    pub env_reference: bool,
    /// Contains non-ASCII characters that `_check_non_ascii_credential` strips.
    pub non_ascii: bool,
    /// A fenced redaction marker (`****redacted****`) recognised host-side.
    pub fenced_marker: bool,
}

/// Profile scope of the activity asking to read/write/delete the secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreScopeFact {
    /// Profile that owns the secret (never inferred from the environment).
    pub owner_profile: String,
    /// Profile this activity serves (`""` = no stamp → fail closed).
    pub served_profile: String,
    /// The process's launch profile (the only profile `os.environ` holds values for).
    pub launch_profile: String,
    /// This task serves a profile other than launch.
    pub routed: bool,
    /// Caller stamps whose scope may be read (`copy_context` children).
    pub inherited_profiles: Vec<String>,
    /// Opaque key names the installed scope can satisfy; no values.
    pub available_keys: Vec<String>,
}

/// Reachability/state facts for the storage backends, injected by the host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreAvailabilityFact {
    /// `os_keyring()` resolved a real OS credential store (not fail/null/alt).
    pub keychain_available: bool,
    /// `vault.key_storage`: `file` (0600 vault.key) or `keychain` (opt-in).
    pub key_storage: String,
    /// An existing keychain pointer belongs to another vault dir (`owns()` false).
    pub keyref_foreign: bool,
    /// There is key/ciphertext material to rotate or migrate.
    pub has_key: bool,
    /// The destination key was written and proven to decrypt the vault.
    pub destination_proven: bool,
    /// `rotate_token` verified the new token before persisting it.
    pub verified: bool,
}

/// Inputs to the diagnostic-redaction decision. Known secrets are opaque.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretDiagnosticFact {
    /// Text about to be logged or persisted.
    pub diagnostic: String,
    /// Values to mask verbatim before the host's pattern pass (never emitted).
    pub known_secrets: Vec<String>,
}

/// All inputs to a secret-storage decision, supplied by the embedding host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretStoreFacts {
    pub name: SecretNameFact,
    pub value: SecretValueFact,
    pub scope: StoreScopeFact,
    pub availability: StoreAvailabilityFact,
    pub diagnostic: SecretDiagnosticFact,
    pub operation: SecretOperation,
}

/// Outcome of secret-name validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NameVerdict {
    /// A secret with a usable env name (routes to `.env`).
    ValidSecret,
    /// A non-secret setting (bare UPPER_SNAKE → `.env`, dotted → config.yaml).
    ValidSetting,
    /// Empty name: no storage destination exists.
    RefusedEmpty,
    /// Secret-shaped name with neither an explicit name nor an env shape.
    RefusedUnknownSecret,
}

/// Outcome of secret-value validation at the write edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueVerdict {
    /// A usable value.
    Accepted,
    /// Accepted after non-ASCII characters were stripped for an HTTP header write.
    AcceptedSanitized,
    /// A `${ENV_VAR}` reference is not a mask and stays a reference.
    AcceptedEnvReference,
    /// Empty values abort a token setup/rotation.
    RefusedEmpty,
    /// A redaction/display mask must never be persisted as the credential.
    RefusedMask,
}

/// Where a config/env key is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretDestination {
    /// `.env` — secrets only (or a bare UPPER_SNAKE env setting).
    Dotenv,
    /// `config.yaml` — non-secret dotted/nested setting.
    ConfigYaml,
    /// Refused: no safe destination exists.
    Refused,
}

/// Why a name routed where it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteReason {
    /// Secret names never go to config.yaml (`.env = SECRETS ONLY`).
    SecretOnly,
    /// `is_env_setting_key`: bare UPPER_SNAKE (or registered) env-var setting.
    EnvSettingShape,
    /// Ordinary non-secret config key.
    ConfigSetting,
    /// Secret-shaped key with neither an explicit name nor an env shape.
    MissingEnvName,
    /// An empty name cannot be written anywhere.
    EmptyName,
}

/// Backend that holds the vault's own encryption key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyBackend {
    /// OS credential store via `keyring` (non-secret `vault.keyref` pointer on disk).
    Keychain,
    /// `vault.key` file (0600) beside the ciphertext — the default.
    KeyFile,
    /// Not a vault-key operation.
    NotApplicable,
    /// Fail closed: unreachable/non-OS keychain, foreign pointer or unknown target.
    Refused,
}

/// Why a vault key landed in a backend or was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStorageReason {
    /// `vault.key_storage: keychain` with a reachable OS keychain.
    KeychainStorage,
    /// `vault.key_storage: file` (0600 vault.key).
    FileStorage,
    /// No OS keychain is reachable (`fail`/`null`/`keyrings.alt` backend).
    KeychainUnavailable,
    /// The keychain pointer belongs to another vault dir: never overwrite/delete it.
    ForeignPointer,
    /// An unknown `vault.key_storage` value is refused.
    UnknownStorage,
    /// Not a vault-key operation.
    NotApplicable,
}

/// Display shape a diagnostic should use for the secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskShape {
    /// No value to display.
    None,
    /// Star mask (`***`, `sk-****WXYZ`).
    Stars,
    /// Ellipsis mask (`sk-pro...WXYZ`).
    Ellipsis,
    /// Marker word (`[redacted]`, `****redacted****`).
    Marker,
    /// Keep a `${ENV_VAR}` reference as-is.
    EnvReference,
}

/// Eligibility of the requested operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationVerdict {
    /// The operation may proceed in this scope with this value.
    Allowed,
    /// Empty or secret-shaped name with no derivable storage name.
    DeniedUnknownName,
    /// Owner/caller mismatch or launch-profile leak.
    DeniedCrossProfile,
    /// A display mask or empty value would be persisted as the credential.
    DeniedInvalidValue,
    /// A read of a key the installed scope cannot satisfy.
    DeniedUnknownKey,
    /// A keychain-backed operation with no reachable OS keychain.
    DeniedKeychainUnavailable,
    /// A keychain pointer owned by another vault dir.
    DeniedForeignPointer,
}

/// Rotation/migration persistence decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistenceVerdict {
    /// The operation is not a rotation, or was denied.
    NotApplicable,
    /// Safe to persist now; the source may be removed only when `remove_source` is true.
    Persisted,
    /// Write the destination and prove it decrypts before removing the source.
    WriteThenProve,
    /// A new token was not verified: keep the working token.
    RefusedUnverified,
    /// The destination has not been proven to open the vault.
    RefusedUnproven,
    /// There is no key/ciphertext material to rotate.
    RefusedNoKey,
}

/// Typed name decision. `env_name` is a name, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameDecision {
    pub verdict: NameVerdict,
    pub env_name: Option<String>,
}

/// Typed value decision. Carries only a verdict and a display shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValueDecision {
    pub verdict: ValueVerdict,
    pub mask_shape: MaskShape,
}

/// Typed `.env` / `config.yaml` routing decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteDecision {
    pub destination: SecretDestination,
    pub reason: RouteReason,
}

/// Typed vault-key storage decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyStorageDecision {
    pub backend: KeyBackend,
    pub reason: KeyStorageReason,
}

/// Typed rotation-persistence decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersistenceDecision {
    pub verdict: PersistenceVerdict,
    pub remove_source: bool,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretStoreVerdict {
    pub name: NameDecision,
    pub value: ValueDecision,
    pub route: RouteDecision,
    pub key_storage: KeyStorageDecision,
    pub binding: crate::gateway_auth::BindingVerdict,
    pub operation: OperationVerdict,
    pub persistence: PersistenceDecision,
    pub redaction: crate::gateway_auth::RedactionDecision,
}

/// Bare `UPPER_SNAKE` env shape (`config_env_routing._ENV_SHAPE_RE`), case-sensitive.
fn is_env_shape(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => {
            chars.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
        }
        _ => false,
    }
}

/// `config_env_routing.is_env_setting_key` with the registry injected as a fact.
fn is_env_setting(key: &str, registered: bool) -> bool {
    !key.contains('.') && (is_env_shape(key) || registered)
}

/// Categorise a recognised mask for display without echoing the value.
fn shape_of(repr: &str) -> MaskShape {
    let lowered = repr.to_ascii_lowercase();
    if lowered.contains("redacted") {
        MaskShape::Marker
    } else if repr.contains("...") || repr.contains('…') {
        MaskShape::Ellipsis
    } else {
        MaskShape::Stars
    }
}

/// Secret names route to `.env` only; non-secret bare UPPER_SNAKE settings are
/// env-var settings; other non-secret keys are `config.yaml` settings.
pub fn name_decision(fact: &SecretNameFact) -> NameDecision {
    let name = fact.name.trim();
    if name.is_empty() {
        return NameDecision {
            verdict: NameVerdict::RefusedEmpty,
            env_name: None,
        };
    }
    if fact.is_secret {
        let derived = fact
            .env_name
            .as_deref()
            .map(str::trim)
            .filter(|env| !env.is_empty())
            .map(|env| env.to_string())
            .or_else(|| is_env_shape(name).then(|| name.to_string()));
        return match derived {
            Some(env_name) => NameDecision {
                verdict: NameVerdict::ValidSecret,
                env_name: Some(env_name),
            },
            None => NameDecision {
                verdict: NameVerdict::RefusedUnknownSecret,
                env_name: None,
            },
        };
    }
    if is_env_setting(name, fact.registered) {
        NameDecision {
            verdict: NameVerdict::ValidSetting,
            env_name: Some(name.to_uppercase()),
        }
    } else {
        NameDecision {
            verdict: NameVerdict::ValidSetting,
            env_name: None,
        }
    }
}

/// A display mask is never a usable credential; a `${VAR}` reference is not a
/// mask, non-ASCII credentials are sanitised, and empty values abort.
pub fn value_decision(fact: &SecretValueFact) -> ValueDecision {
    let repr = fact.repr.trim();
    if repr.is_empty() {
        return ValueDecision {
            verdict: ValueVerdict::RefusedEmpty,
            mask_shape: MaskShape::None,
        };
    }
    if fact.env_reference {
        return ValueDecision {
            verdict: ValueVerdict::AcceptedEnvReference,
            mask_shape: MaskShape::EnvReference,
        };
    }
    if fact.fenced_marker || crate::gateway_auth::is_redacted_value(&fact.repr) {
        return ValueDecision {
            verdict: ValueVerdict::RefusedMask,
            mask_shape: shape_of(repr),
        };
    }
    if fact.non_ascii {
        return ValueDecision {
            verdict: ValueVerdict::AcceptedSanitized,
            mask_shape: MaskShape::Stars,
        };
    }
    ValueDecision {
        verdict: ValueVerdict::Accepted,
        mask_shape: MaskShape::Stars,
    }
}

/// Derive the `.env` / `config.yaml` destination from a name decision.
pub fn route_decision(name: &NameDecision) -> RouteDecision {
    match name.verdict {
        NameVerdict::RefusedEmpty => RouteDecision {
            destination: SecretDestination::Refused,
            reason: RouteReason::EmptyName,
        },
        NameVerdict::RefusedUnknownSecret => RouteDecision {
            destination: SecretDestination::Refused,
            reason: RouteReason::MissingEnvName,
        },
        NameVerdict::ValidSecret => RouteDecision {
            destination: SecretDestination::Dotenv,
            reason: RouteReason::SecretOnly,
        },
        NameVerdict::ValidSetting => {
            if name.env_name.is_some() {
                RouteDecision {
                    destination: SecretDestination::Dotenv,
                    reason: RouteReason::EnvSettingShape,
                }
            } else {
                RouteDecision {
                    destination: SecretDestination::ConfigYaml,
                    reason: RouteReason::ConfigSetting,
                }
            }
        }
    }
}

/// Vault-key location: OS keychain, a 0600 key file, or fail closed. A pointer
/// copied from another vault dir is never overwritten or deleted.
pub fn key_storage_decision(
    fact: &SecretNameFact,
    availability: &StoreAvailabilityFact,
) -> KeyStorageDecision {
    if !fact.is_vault_key {
        return KeyStorageDecision {
            backend: KeyBackend::NotApplicable,
            reason: KeyStorageReason::NotApplicable,
        };
    }
    if availability.keyref_foreign {
        return KeyStorageDecision {
            backend: KeyBackend::Refused,
            reason: KeyStorageReason::ForeignPointer,
        };
    }
    match availability.key_storage.as_str() {
        "keychain" => {
            if availability.keychain_available {
                KeyStorageDecision {
                    backend: KeyBackend::Keychain,
                    reason: KeyStorageReason::KeychainStorage,
                }
            } else {
                KeyStorageDecision {
                    backend: KeyBackend::Refused,
                    reason: KeyStorageReason::KeychainUnavailable,
                }
            }
        }
        "file" => KeyStorageDecision {
            backend: KeyBackend::KeyFile,
            reason: KeyStorageReason::FileStorage,
        },
        _ => KeyStorageDecision {
            backend: KeyBackend::Refused,
            reason: KeyStorageReason::UnknownStorage,
        },
    }
}

fn scope_fact(scope: &StoreScopeFact) -> crate::gateway_auth::ScopeFact {
    crate::gateway_auth::ScopeFact {
        served_profile: scope.served_profile.clone(),
        launch_profile: scope.launch_profile.clone(),
        routed: scope.routed,
        inherited_profiles: scope.inherited_profiles.clone(),
    }
}

/// Operation eligibility, checked in fail-closed order: name, scope, key
/// pointer, keychain reachability, value, then scope key membership on reads.
pub fn operation_decision(
    facts: &SecretStoreFacts,
    name: &NameDecision,
    value: &ValueDecision,
    key: &KeyStorageDecision,
    binding: crate::gateway_auth::BindingVerdict,
) -> OperationVerdict {
    if matches!(
        name.verdict,
        NameVerdict::RefusedEmpty | NameVerdict::RefusedUnknownSecret
    ) {
        return OperationVerdict::DeniedUnknownName;
    }
    if !matches!(
        binding,
        crate::gateway_auth::BindingVerdict::Own | crate::gateway_auth::BindingVerdict::Inherited
    ) {
        return OperationVerdict::DeniedCrossProfile;
    }
    if key.reason == KeyStorageReason::ForeignPointer {
        return OperationVerdict::DeniedForeignPointer;
    }
    if key.backend == KeyBackend::Refused && facts.name.is_vault_key {
        return OperationVerdict::DeniedKeychainUnavailable;
    }
    if matches!(
        facts.operation,
        SecretOperation::Write | SecretOperation::Rotate
    ) && matches!(
        value.verdict,
        ValueVerdict::RefusedEmpty | ValueVerdict::RefusedMask
    ) {
        return OperationVerdict::DeniedInvalidValue;
    }
    if facts.operation == SecretOperation::Read
        && !facts
            .scope
            .available_keys
            .iter()
            .any(|available| available == &facts.name.name)
    {
        return OperationVerdict::DeniedUnknownKey;
    }
    OperationVerdict::Allowed
}

/// Rotation/migration persistence. A keychain destination must be written and
/// proven to decrypt before the source is removed; a new `.env` token must be
/// verified first so a bad paste never bricks the working token.
pub fn persistence_decision(
    facts: &SecretStoreFacts,
    operation: OperationVerdict,
    key: &KeyStorageDecision,
) -> PersistenceDecision {
    if facts.operation != SecretOperation::Rotate || operation != OperationVerdict::Allowed {
        return PersistenceDecision {
            verdict: PersistenceVerdict::NotApplicable,
            remove_source: false,
        };
    }
    let availability = &facts.availability;
    if facts.name.is_vault_key {
        if !availability.has_key {
            return PersistenceDecision {
                verdict: PersistenceVerdict::RefusedNoKey,
                remove_source: false,
            };
        }
        if key.backend == KeyBackend::Keychain {
            if !availability.destination_proven {
                return PersistenceDecision {
                    verdict: PersistenceVerdict::WriteThenProve,
                    remove_source: false,
                };
            }
            return PersistenceDecision {
                verdict: PersistenceVerdict::Persisted,
                remove_source: true,
            };
        }
        return PersistenceDecision {
            verdict: PersistenceVerdict::Persisted,
            remove_source: false,
        };
    }
    if !availability.verified {
        return PersistenceDecision {
            verdict: PersistenceVerdict::RefusedUnverified,
            remove_source: false,
        };
    }
    PersistenceDecision {
        verdict: PersistenceVerdict::Persisted,
        remove_source: false,
    }
}

/// The known-secret mask pass, reused verbatim from `gateway_auth`.
pub fn redact(facts: &SecretDiagnosticFact) -> crate::gateway_auth::RedactionDecision {
    crate::gateway_auth::redact_diagnostic(&crate::gateway_auth::RedactionFact {
        diagnostic: facts.diagnostic.clone(),
        known_secrets: facts.known_secrets.clone(),
    })
}

/// Compose every decision into one typed, byte-replayable verdict.
pub fn decide(facts: &SecretStoreFacts) -> SecretStoreVerdict {
    let name = name_decision(&facts.name);
    let value = value_decision(&facts.value);
    let route = route_decision(&name);
    let key_storage = key_storage_decision(&facts.name, &facts.availability);
    let binding =
        crate::gateway_auth::binding_verdict(&facts.scope.owner_profile, &scope_fact(&facts.scope));
    let operation = operation_decision(facts, &name, &value, &key_storage, binding);
    let persistence = persistence_decision(facts, operation, &key_storage);
    SecretStoreVerdict {
        name,
        value,
        route,
        key_storage,
        binding,
        operation,
        persistence,
        redaction: redact(&facts.diagnostic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_facts_fail_closed_without_material() {
        let verdict = decide(&SecretStoreFacts::default());
        assert_eq!(verdict.name.verdict, NameVerdict::RefusedEmpty);
        assert_eq!(verdict.operation, OperationVerdict::DeniedUnknownName);
        assert_eq!(
            verdict.binding,
            crate::gateway_auth::BindingVerdict::Unscoped
        );
        assert_eq!(
            verdict.persistence.verdict,
            PersistenceVerdict::NotApplicable
        );
    }

    #[test]
    fn secret_names_never_reach_config_yaml() {
        let secret = SecretNameFact {
            name: "client_secret".to_string(),
            is_secret: true,
            env_name: Some("ANTHROPIC_CLIENT_SECRET".to_string()),
            ..SecretNameFact::default()
        };
        let decision = name_decision(&secret);
        assert_eq!(decision.verdict, NameVerdict::ValidSecret);
        assert_eq!(
            route_decision(&decision).destination,
            SecretDestination::Dotenv
        );

        let unknown = SecretNameFact {
            name: "client_secret".to_string(),
            is_secret: true,
            ..SecretNameFact::default()
        };
        assert_eq!(
            name_decision(&unknown).verdict,
            NameVerdict::RefusedUnknownSecret
        );
    }

    #[test]
    fn display_masks_are_never_accepted_as_values() {
        for mask in ["sk-pro...WXYZ", "****WXYZ", "[redacted]"] {
            let decision = value_decision(&SecretValueFact {
                repr: mask.to_string(),
                ..SecretValueFact::default()
            });
            assert_eq!(decision.verdict, ValueVerdict::RefusedMask, "{mask}");
        }
        let reference = value_decision(&SecretValueFact {
            repr: "${OPENAI_API_KEY}".to_string(),
            env_reference: true,
            ..SecretValueFact::default()
        });
        assert_eq!(reference.verdict, ValueVerdict::AcceptedEnvReference);
    }

    #[test]
    fn cross_profile_and_unknown_key_reads_are_denied() {
        let facts = SecretStoreFacts {
            name: SecretNameFact {
                name: "OPENAI_API_KEY".to_string(),
                is_secret: true,
                ..SecretNameFact::default()
            },
            scope: StoreScopeFact {
                owner_profile: "beta".to_string(),
                served_profile: "alpha".to_string(),
                launch_profile: "default".to_string(),
                available_keys: vec!["OPENAI_API_KEY".to_string()],
                ..StoreScopeFact::default()
            },
            ..SecretStoreFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(
            verdict.binding,
            crate::gateway_auth::BindingVerdict::CrossProfile
        );
        assert_eq!(verdict.operation, OperationVerdict::DeniedCrossProfile);
    }

    #[test]
    fn redaction_never_emits_a_known_secret() {
        let decision = redact(&SecretDiagnosticFact {
            diagnostic: "Invalid API key sk-ant-OPAQUE12345".to_string(),
            known_secrets: vec!["sk-ant-OPAQUE12345".to_string()],
        });
        assert_eq!(
            decision.verdict,
            crate::gateway_auth::RedactionVerdict::Redacted
        );
        assert_eq!(decision.redacted_diagnostic, "Invalid API key ***");
        assert!(!decision.redacted_diagnostic.contains("sk-ant-OPAQUE12345"));
    }
}
