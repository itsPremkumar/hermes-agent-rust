//! Live config.yaml write slice. The pure decisions in `gateway_config_writes` decide whether a
//! set is allowed; this module performs the real, comment-preserving atomic write via
//! `hermes_config::yaml_edit`. It deliberately refuses unsets and secret-shaped keys: those need
//! their own live seams and must not be faked.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::gateway_config_writes::{
    ConfigWriteFacts, ConfigWriteVerdict, decide as decide_write, env_route_decision,
    is_env_config_key, is_secret_config_key,
};
use crate::live_env_writer::{EnvError, EnvWriter, key_is_allowed, value_is_allowed};

// Typed, value-free refusal for the secret-aware write seam. No variant carries a value, so a
// response or a log line can render any of them without echoing a credential.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigWriteError {
    #[error("config write refused: secret key is not allowed")]
    SecretKeyRefused,
    #[error("config write refused: secret value is not allowed")]
    SecretValueRefused,
    #[error("config write refused: secret-shaped key cannot be written to config.yaml")]
    SecretMustUseEnv,
    #[error("config write refused: invalid profile")]
    ProfileRefused,
    // Request-shape and pure-core refusals carry a fixed reason, never a value.
    #[error("{0}")]
    Refused(String),
    // I/O failures are reported by class only; no path- or value-derived text is kept.
    #[error("config write failed: {0}")]
    Io(String),
}

// The injected `.env` write request for one config.update entry. The host binds the served
// profile; this service never reads the process environment or resolves `~/.hermes` itself.
#[derive(Debug, Clone)]
pub struct EnvWriteRequest {
    pub body: Value,
    pub profile: String,
}

impl EnvWriteRequest {
    // Bind one raw config.update entry and the profile that served it.
    pub fn new(body: Value, profile: String) -> Self {
        Self { body, profile }
    }
}

struct ParsedWrite {
    key: String,
    value: Value,
}

// Validate the shared request shape once so the YAML path and the secret path cannot drift.
fn parse_write_body(body: &Value) -> Result<ParsedWrite, ConfigWriteError> {
    let key = body
        .get("key")
        .or_else(|| body.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if key.is_empty() {
        return Err(ConfigWriteError::Refused(
            "config write requires a non-empty key".to_string(),
        ));
    }
    if body.get("remove").and_then(Value::as_bool) == Some(true)
        || body.get("unset").and_then(Value::as_bool) == Some(true)
    {
        return Err(ConfigWriteError::Refused(
            "config unset is not supported by this slice; refusing".to_string(),
        ));
    }
    let Some(value) = body.get("value") else {
        return Err(ConfigWriteError::Refused(
            "config write requires a value".to_string(),
        ));
    };
    if value.is_null() {
        return Err(ConfigWriteError::Refused(
            "config write requires a non-null value".to_string(),
        ));
    }
    Ok(ParsedWrite {
        key,
        value: value.clone(),
    })
}

// Same last-segment password shape the YAML path refused, shared so the secret seam can never
// fall through to config.yaml with a credential-shaped key.
fn leaf_password_name(key: &str) -> bool {
    let upper = key.rsplit('.').next().unwrap_or(key).to_ascii_uppercase();
    upper.contains("PASSWORD")
        || upper.contains("SECRET")
        || upper.ends_with("_KEY")
        || upper.ends_with("TOKEN")
}

// Map a writer failure to a typed refusal class; the underlying error text (and the value it
// was given) is deliberately dropped.
fn env_error_reason(error: &EnvError) -> ConfigWriteError {
    match error {
        EnvError::InvalidKey(_) => ConfigWriteError::SecretKeyRefused,
        EnvError::InvalidValue(_) => ConfigWriteError::SecretValueRefused,
        EnvError::InvalidProfile(_) => ConfigWriteError::ProfileRefused,
        EnvError::Env(_) => ConfigWriteError::Io("secret .env write failed".to_string()),
    }
}

/// Live writer bound to one Hermes home.
#[derive(Debug, Clone)]
pub struct ConfigWriteService {
    home: PathBuf,
}

impl ConfigWriteService {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }

    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.yaml")
    }

    /// Minimal YAML reader for the scalar/nested-map subset this slice writes. It is a real read
    /// of the on-disk file, not a cached copy; complex YAML is reported as unavailable rather than
    /// guessed, so the REST projection never fabricates config values.
    pub fn read_config(&self) -> Result<Value, String> {
        let text = std::fs::read_to_string(self.config_path())
            .map_err(|error| format!("config read failed: {error}"))?;
        let mut root = Map::new();
        let mut section: Option<String> = None;
        for raw in text.lines() {
            let line = raw
                .trim_start_matches('\u{feff}')
                .split('#')
                .next()
                .unwrap_or("")
                .trim_end();
            if line.trim().is_empty() {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            let body = line.trim();
            let Some((key, value)) = body.split_once(':') else {
                return Err("config read refused: unsupported YAML shape".to_string());
            };
            let key = key.trim().to_string();
            let value = value.trim();
            if indent == 0 && value.is_empty() {
                section = Some(key.clone());
                let _ = root.insert(key, Value::Object(Map::new()));
                continue;
            }
            let scalar = if value.eq_ignore_ascii_case("true") {
                Value::Bool(true)
            } else if value.eq_ignore_ascii_case("false") {
                Value::Bool(false)
            } else if let Ok(number) = value.parse::<i64>() {
                Value::Number(number.into())
            } else {
                Value::String(value.trim_matches('"').trim_matches('\'').to_string())
            };
            if indent > 0 {
                let name = section.clone().ok_or_else(|| {
                    "config read refused: nested key without a section".to_string()
                })?;
                let entry = root
                    .entry(name)
                    .or_insert_with(|| Value::Object(Map::new()));
                let map = entry
                    .as_object_mut()
                    .ok_or_else(|| "config read refused: section is not a mapping".to_string())?;
                let _ = map.insert(key, scalar);
            } else {
                section = None;
                let _ = root.insert(key, scalar);
            }
        }
        Ok(Value::Object(root))
    }

    fn read_guard_state(path: &Path) -> String {
        match std::fs::read_to_string(path) {
            Ok(text) if text.trim().is_empty() => "empty".to_string(),
            Ok(text) if text.trim_start().starts_with("- ") => "non_mapping".to_string(),
            Ok(_) => "mapping".to_string(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing".to_string(),
            Err(_) => "unreadable_read".to_string(),
        }
    }

    /// Apply one dotted-path set. Returns a safe result object; never echoes a value for a
    /// secret-shaped key because those writes are refused before reaching the file.
    pub fn apply(&self, body: &Value, profile: &str) -> Result<Value, String> {
        let ParsedWrite { key, value } =
            parse_write_body(body).map_err(|error| error.to_string())?;

        let path = self.config_path();
        let password_name = leaf_password_name(&key);
        // This YAML-only path always refuses secrets; callers that need the live .env seam must
        // use `apply_with_env` rather than letting a value land in config.yaml.
        if password_name {
            return Err(
                "config write refused: secret-shaped key must be written to .env, not config.yaml"
                    .to_string(),
            );
        }
        let facts = ConfigWriteFacts {
            dp_doc: Value::Null,
            dp_path: key.clone(),
            dp_set: true,
            dp_via: "keyed".to_string(),
            dp_value: value.clone(),
            er_key: key.rsplit('.').next().unwrap_or(&key).to_string(),
            er_password_name: password_name,
            gr_state: Self::read_guard_state(&path),
            ps_path: path.to_string_lossy().into_owned(),
            ps_backend_kind: "default".to_string(),
            ps_backend_available: true,
            ..ConfigWriteFacts::default()
        };

        let Some(ConfigWriteVerdict::DottedPath(path_verdict)) =
            decide_write(&facts, "dotted_path")
        else {
            return Err("config write path decision unavailable; refusing".to_string());
        };
        if !path_verdict.valid || !path_verdict.changed {
            return Err(format!(
                "config write refused: {}",
                if path_verdict.refusal.is_empty() {
                    "path did not produce a change".to_string()
                } else {
                    path_verdict.refusal
                }
            ));
        }
        let Some(ConfigWriteVerdict::EnvRoute(route)) = decide_write(&facts, "env_route") else {
            return Err("config write route decision unavailable; refusing".to_string());
        };
        if !route.refusal.is_empty() || route.destination == "env" {
            return Err(
                "config write refused: secret-shaped key must be written to .env, not config.yaml"
                    .to_string(),
            );
        }
        let Some(ConfigWriteVerdict::ProfileScope(scope)) = decide_write(&facts, "profile_scope")
        else {
            return Err("config write scope decision unavailable; refusing".to_string());
        };
        if !scope.refusal.is_empty() {
            return Err(format!("config write refused: {}", scope.refusal));
        }

        // Build the nested partial state for the comment-preserving YAML merge.
        let mut root = Map::new();
        let mut cursor = &mut root;
        let segments = path_verdict.segments;
        for (index, segment) in segments.iter().enumerate() {
            if index + 1 == segments.len() {
                cursor.insert(segment.clone(), value.clone());
            } else {
                let entry = cursor
                    .entry(segment.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !entry.is_object() {
                    return Err(format!("config write refused: {segment} is not a mapping"));
                }
                cursor = entry.as_object_mut().expect("checked object");
            }
        }

        hermes_config::yaml_edit::atomic_roundtrip_yaml_save(&path, &Value::Object(root), None)
            .map_err(|error| format!("config write failed: {error}"))?;

        Ok(json!({
            "ok": true,
            "key": key,
            "profile": profile,
            "file": "config.yaml",
            "path": path.to_string_lossy(),
        }))
    }

    // Apply one config.update entry with the live `.env` seam wired in. An allowed secret/env
    // name is written atomically by `EnvWriter`; a disallowed key or value returns a typed,
    // value-free refusal and never touches config.yaml. Non-secret keys keep the original
    // comment-preserving YAML path and the original `apply` result shape.
    pub fn apply_with_env(&self, request: &EnvWriteRequest) -> Result<Value, ConfigWriteError> {
        let ParsedWrite { key, value } = parse_write_body(&request.body)?;

        // Route with the pure core over classifications only: no value is fed into it and no
        // verdict can carry one back out.
        let facts = ConfigWriteFacts {
            er_key: key.clone(),
            er_registered: is_env_config_key(&key),
            er_password_name: leaf_password_name(&key),
            ..ConfigWriteFacts::default()
        };
        let route = env_route_decision(&facts);

        if route.destination == "dotenv" {
            // Secrets are scalar strings; a non-string JSON value is refused rather than
            // stringified into a credential.
            let Some(value_text) = value.as_str() else {
                return Err(ConfigWriteError::SecretValueRefused);
            };
            if !key_is_allowed(&key) {
                return Err(ConfigWriteError::SecretKeyRefused);
            }
            if !value_is_allowed(value_text) {
                return Err(ConfigWriteError::SecretValueRefused);
            }
            // Empty profile means the injected launch home's `.env`; any other name is
            // validated by `EnvWriter` before a path is built.
            let profile_label = request.profile.clone();
            let profile = if profile_label.is_empty() {
                None
            } else {
                Some(profile_label.clone())
            };
            let writer = EnvWriter::new(self.home.clone(), profile);
            writer
                .set_secret(&key, value_text)
                .map_err(|error| env_error_reason(&error))?;
            return Ok(json!({
                "ok": true,
                "key": key,
                "profile": profile_label,
                "file": ".env",
                "value": "<redacted>",
            }));
        }

        // Belt and braces: even if a routing rule classified a credential-shaped key as YAML,
        // it must never reach the comment-preserving writer.
        if is_secret_config_key(&key) || leaf_password_name(&key) || !route.refusal.is_empty() {
            return Err(ConfigWriteError::SecretMustUseEnv);
        }
        self.apply(&request.body, &request.profile)
            .map_err(ConfigWriteError::Refused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("hermes-config-write-{tag}"));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("temp home");
        home
    }

    #[test]
    fn writes_a_real_comment_preserving_config_file() {
        let home = temp_home("set");
        let path = home.join("config.yaml");
        std::fs::write(&path, "# my comment\nmodel: old\n").expect("seed config");
        let service = ConfigWriteService::new(home);
        let result = service
            .apply(&json!({"key": "model", "value": "rust-writer"}), "default")
            .expect("set succeeds");
        assert_eq!(result["ok"], true);
        let text = std::fs::read_to_string(&path).expect("written config");
        assert!(
            text.contains("# my comment"),
            "comment must survive: {text}"
        );
        assert!(text.contains("rust-writer"), "value must land: {text}");
    }

    #[test]
    fn reads_back_a_nested_value() {
        let home = temp_home("read");
        std::fs::write(
            home.join("config.yaml"),
            "# comment\nmodel: gpt-4o-mini\nagent:\n  max_turns: 7\n",
        )
        .expect("seed");
        let service = ConfigWriteService::new(home);
        let read = service.read_config().expect("read");
        assert_eq!(read["agent"]["max_turns"], 7);
        assert_eq!(read["model"], "gpt-4o-mini");
    }

    #[test]
    fn refuses_secret_shaped_keys_and_unsets() {
        let home = temp_home("refuse");
        let service = ConfigWriteService::new(home);
        assert!(
            service
                .apply(&json!({"key": "api_key", "value": "secret"}), "default")
                .is_err()
        );
        assert!(
            service
                .apply(
                    &json!({"key": "model", "value": "x", "remove": true}),
                    "default"
                )
                .is_err()
        );
    }

    fn secret_request(key: &str, value: &str, profile: &str) -> EnvWriteRequest {
        EnvWriteRequest::new(json!({"key": key, "value": value}), profile.to_string())
    }

    #[test]
    fn allowed_secret_writes_env_and_never_config_yaml() {
        let home = temp_home("env-allowed");
        let secret = "sk-prod-real-1234";
        let service = ConfigWriteService::new(home.clone());
        let result = service
            .apply_with_env(&secret_request("OPENAI_API_KEY", secret, "default"))
            .expect("allowed secret write");
        assert_eq!(result["ok"], true);
        assert_eq!(result["file"], ".env");

        let env_text = std::fs::read_to_string(home.join(".env")).expect("env file");
        assert!(
            env_text.contains(secret),
            "secret must land in .env: {env_text}"
        );
        assert!(
            !home.join("config.yaml").exists(),
            "a secret write must not create config.yaml"
        );
        let rendered = serde_json::to_string(&result).expect("serialize result");
        assert!(
            !rendered.contains(secret),
            "response must not echo the secret: {rendered}"
        );
    }

    #[test]
    fn disallowed_secret_key_is_refused_without_any_write() {
        let home = temp_home("env-bad-key");
        let secret = "sk-secret-value-9f3c";
        let service = ConfigWriteService::new(home.clone());
        let refusal = service
            .apply_with_env(&secret_request("api_key", secret, "default"))
            .expect_err("lower-snake secret key must be refused");
        assert_eq!(refusal, ConfigWriteError::SecretKeyRefused);
        assert!(!home.join(".env").exists(), "no .env may be created");
        assert!(
            !home.join("config.yaml").exists(),
            "no config.yaml may be created"
        );
    }

    #[test]
    fn disallowed_secret_value_leaves_the_env_file_byte_identical() {
        let home = temp_home("env-bad-value");
        let service = ConfigWriteService::new(home.clone());
        service
            .apply_with_env(&secret_request(
                "OPENAI_API_KEY",
                "sk-old-real-value",
                "default",
            ))
            .expect("seed write");
        let env_path = home.join(".env");
        let before = std::fs::read_to_string(&env_path).expect("seeded env");

        let refusal = service
            .apply_with_env(&secret_request(
                "OPENAI_API_KEY",
                "sk-pro...WXYZ",
                "default",
            ))
            .expect_err("display mask must be refused");
        assert_eq!(refusal, ConfigWriteError::SecretValueRefused);

        let after = std::fs::read_to_string(&env_path).expect("env after refusal");
        assert_eq!(before, after, "a refused write must not rewrite .env");
        let config = std::fs::read_to_string(home.join("config.yaml")).unwrap_or_default();
        assert!(!config.contains("sk-old-real-value"));
    }

    #[test]
    fn refusals_and_success_never_echo_the_submitted_value() {
        let home = temp_home("env-no-echo");
        let secret = "sk-OPAQUE-DO-NOT-ECHO-7731";
        let service = ConfigWriteService::new(home);

        let key_err = service
            .apply_with_env(&secret_request("api_key", secret, "default"))
            .expect_err("key refused");
        assert!(!key_err.to_string().contains(secret));
        assert!(!format!("{key_err:?}").contains(secret));

        // A control character in the value is refused; the value still must not be echoed.
        let bad_value = format!("{secret}\nleak");
        let value_err = service
            .apply_with_env(&secret_request("OPENAI_API_KEY", &bad_value, "default"))
            .expect_err("value refused");
        assert_eq!(value_err, ConfigWriteError::SecretValueRefused);
        assert!(!value_err.to_string().contains(secret));
        assert!(!format!("{value_err:?}").contains(secret));

        let ok = service
            .apply_with_env(&secret_request("OPENAI_API_KEY", secret, "default"))
            .expect("allowed write");
        assert!(
            !serde_json::to_string(&ok)
                .expect("serialize")
                .contains(secret)
        );
    }

    #[test]
    fn named_profile_writes_its_own_env_and_refuses_bad_profile() {
        let home = temp_home("env-profile");
        let service = ConfigWriteService::new(home.clone());
        service
            .apply_with_env(&secret_request("OPENAI_API_KEY", "sk-work-value", "work"))
            .expect("named profile write");
        let scoped = home.join("profiles").join("work").join(".env");
        let text = std::fs::read_to_string(&scoped).expect("scoped env file");
        assert!(
            text.contains("sk-work-value"),
            "secret must land in profile env"
        );
        assert!(!home.join(".env").exists(), "no launch-home .env write");

        let refusal = service
            .apply_with_env(&secret_request(
                "OPENAI_API_KEY",
                "sk-any-value",
                "../escape",
            ))
            .expect_err("invalid profile must be refused");
        assert_eq!(refusal, ConfigWriteError::ProfileRefused);
    }

    #[test]
    fn non_secret_keys_keep_the_comment_preserving_yaml_path() {
        let home = temp_home("env-yaml-path");
        let path = home.join("config.yaml");
        std::fs::write(&path, "# keep me\nmodel: old\n").expect("seed config");
        let service = ConfigWriteService::new(home);
        let request =
            EnvWriteRequest::new(json!({"key": "model", "value": "rust"}), "".to_string());
        let result = service.apply_with_env(&request).expect("yaml write");
        assert_eq!(result["file"], "config.yaml");
        let text = std::fs::read_to_string(&path).expect("written config");
        assert!(text.contains("# keep me"), "comment must survive: {text}");
        assert!(text.contains("rust"), "value must land: {text}");
    }
}
