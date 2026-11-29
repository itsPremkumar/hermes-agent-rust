//! Live config.yaml write slice. The pure decisions in `gateway_config_writes` decide whether a
//! set is allowed; this module performs the real, comment-preserving atomic write via
//! `hermes_config::yaml_edit`. It deliberately refuses unsets and secret-shaped keys: those need
//! their own live seams and must not be faked.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::gateway_config_writes::{ConfigWriteFacts, ConfigWriteVerdict, decide as decide_write};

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
        let key = body
            .get("key")
            .or_else(|| body.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if key.is_empty() {
            return Err("config write requires a non-empty key".to_string());
        }
        if body.get("remove").and_then(Value::as_bool) == Some(true)
            || body.get("unset").and_then(Value::as_bool) == Some(true)
        {
            return Err("config unset is not supported by this slice; refusing".to_string());
        }
        let Some(value) = body.get("value") else {
            return Err("config write requires a value".to_string());
        };
        if value.is_null() {
            return Err("config write requires a non-null value".to_string());
        }

        let path = self.config_path();
        let leaf = key.rsplit('.').next().unwrap_or(&key).to_string();
        let upper = leaf.to_ascii_uppercase();
        let password_name = upper.contains("PASSWORD")
            || upper.contains("SECRET")
            || upper.ends_with("_KEY")
            || upper.ends_with("TOKEN");
        // This slice has no live .env writer. Refuse secret-shaped keys outright rather than
        // letting a value land in config.yaml.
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
            er_key: leaf.clone(),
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
}
