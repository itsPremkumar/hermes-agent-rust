//! Tool-dispatch contract (F4.3) — the deterministic seam of
//! `model_tools.handle_function_call`: legacy name aliases, schema-guided
//! argument coercion and the `tool_error` JSON shape. Hooks, middleware,
//! bridges and agent-loop-only refusals are recorded in the §9.1 pending
//! register; they carry side effects and need fakes before parity is meaningful.

use serde_json::{Map, Value};

/// Legacy tool name -> canonical registry name (from `model_tools`).
pub fn resolve_alias(name: &str) -> &str {
    match name {
        "cronjob" => "cronjob_manage",
        "process" => "process_manage",
        "tip" => "show_tip",
        "todo" => "todo_list",
        "tour" => "gui_tour",
        _ => name,
    }
}

/// Python `json.dumps` output (`", "` / `": "`, `ensure_ascii=False`).
pub fn py_json_dumps_utf8(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\u{08}' => out.push_str("\\b"),
                    '\u{0c}' => out.push_str("\\f"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(py_json_dumps_utf8)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    py_json_dumps_utf8(&Value::String(k.clone())),
                    py_json_dumps_utf8(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Build the canonical tool-error string. Extra keys are appended in order.
pub fn tool_error(message: &str, extra: &[(&str, Value)]) -> String {
    let mut out = Map::new();
    out.insert("error".to_string(), Value::String(message.to_string()));
    for (key, value) in extra {
        out.insert((*key).to_string(), value.clone());
    }
    py_json_dumps_utf8(&Value::Object(out))
}

fn property_type<'a>(schema: &'a Value, key: &str) -> Option<&'a str> {
    schema.get("properties")?.get(key)?.get("type")?.as_str()
}

/// Schema-guided coercion of string-typed arguments. Conservative: a value that
/// cannot be unambiguously repaired is left exactly as received.
pub fn coerce_args(args: &Value, schema: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let mut out = obj.clone();
    for (key, value) in obj.iter() {
        let Some(expected) = property_type(schema, key) else {
            continue;
        };
        let Value::String(raw) = value else { continue };
        let converted = match expected {
            "integer" => raw
                .trim()
                .parse::<i64>()
                .ok()
                .map(|n| Value::Number(n.into())),
            "number" => raw
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(|n| serde_json::Number::from_f64(n).map(Value::Number)),
            "boolean" => match raw.trim().to_ascii_lowercase().as_str() {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                _ => None,
            },
            "array" => serde_json::from_str::<Value>(raw)
                .ok()
                .filter(|v| v.is_array()),
            "object" => serde_json::from_str::<Value>(raw)
                .ok()
                .filter(|v| v.is_object()),
            _ => None,
        };
        if let Some(converted) = converted {
            out.insert(key.clone(), converted);
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aliases_match_python() {
        assert_eq!(resolve_alias("todo"), "todo_list");
        assert_eq!(resolve_alias("real_tool"), "real_tool");
    }

    #[test]
    fn coerces_integer_strings() {
        let schema = json!({"properties": {"offset": {"type": "integer"}}});
        let out = coerce_args(&json!({"offset": "2"}), &schema);
        assert_eq!(out["offset"], 2);
        let out = coerce_args(&json!({"offset": "bad"}), &schema);
        assert_eq!(out["offset"], "bad");
    }

    #[test]
    fn tool_error_shape() {
        assert_eq!(
            tool_error("boom", &[("code", Value::String("E".to_string()))]),
            "{\"error\": \"boom\", \"code\": \"E\"}"
        );
    }
}
