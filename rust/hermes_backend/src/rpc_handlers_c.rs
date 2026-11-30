// REAL JSON-RPC handlers for the tools / plugins / skills / cron family.
//
// This module is a thin host-facing RPC surface. It owns NO state of its own:
// every tool name/spec, every plugin and skill catalog, and every mutating or
// delegating capability is injected through RpcFactsC. In particular this file
// never reads the environment, a profile home, a config file, a socket or a
// clock, and it never fabricates a catalog or executes a tool on its own.
//
// Fail-closed rules, in dispatch order:
//   1. a method outside METHOD_NAMES_C is a typed -32601 (never a fake result);
//   2. every owned method requires a non-empty injected bound profile;
//   3. a missing injected backing (specs/names, plugin/skill catalog, cron
//      closure) refuses as NO_BACKING;
//   4. a name absent from an injected backing refuses as NOT_FOUND;
//   5. a mutating operation whose host closure is absent refuses as DISABLED;
//      a tool-call closure that returns Refused becomes TOOL_REFUSED.
//
// Refusal messages are fixed strings. No request parameter, path, home or
// secret is ever echoed into a result or an error.
//
// What remains inert until a host wires it: the tool executor, the plugin
// installer and the skill activator are injected closures — this module only
// calls them, it does not implement them. cron.list / cron.status are NOT
// re-implemented here: they delegate through an injected closure to the
// existing gateway_cron_api dispatcher, which already owns profile gating.

use serde_json::{Value, json};

use crate::gateway_transport::{
    GatewayRpcError, GatewayRpcRequest, GatewayRpcResponse, JSONRPC_INVALID_PARAMS,
    JSONRPC_METHOD_NOT_FOUND, error_envelope, success_envelope,
};

// --- Method names ---------------------------------------------------------------------------

pub const METHOD_TOOLS_LIST: &str = "tools.list";
pub const METHOD_TOOLS_DESCRIBE: &str = "tools.describe";
pub const METHOD_TOOLS_CALL: &str = "tools.call";
pub const METHOD_PLUGINS_LIST: &str = "plugins.list";
pub const METHOD_PLUGINS_DESCRIBE: &str = "plugins.describe";
pub const METHOD_PLUGINS_INSTALL: &str = "plugins.install";
pub const METHOD_SKILLS_LIST: &str = "skills.list";
pub const METHOD_SKILLS_ACTIVATE: &str = "skills.activate";

// Cron names are reused from the module that actually implements them.
use crate::gateway_cron_api::{METHOD_CRON_LIST, METHOD_CRON_STATUS};

// Every method this dispatch branch owns, in table order.
pub const METHOD_NAMES_C: &[&str] = &[
    METHOD_TOOLS_LIST,
    METHOD_TOOLS_DESCRIBE,
    METHOD_TOOLS_CALL,
    METHOD_PLUGINS_LIST,
    METHOD_PLUGINS_DESCRIBE,
    METHOD_PLUGINS_INSTALL,
    METHOD_SKILLS_LIST,
    METHOD_SKILLS_ACTIVATE,
    METHOD_CRON_LIST,
    METHOD_CRON_STATUS,
];

// --- Application-defined refusal codes ------------------------------------------------------

pub const RPC_C_NO_BACKING: i32 = -32101;
pub const RPC_C_UNBOUND_PROFILE: i32 = -32102;
pub const RPC_C_NOT_FOUND: i32 = -32103;
pub const RPC_C_TOOL_REFUSED: i32 = -32104;
pub const RPC_C_DISABLED: i32 = -32105;

// --- Injected capability shapes -------------------------------------------------------------

// The verdict an injected tool executor returns. `Refused` is a policy decision
// made by the host; this module never re-decides it.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallVerdictC {
    Allowed(Value),
    Refused,
}

// Host-injected tool executor: canonical tool name plus its arguments object.
pub type ToolCallC = Box<dyn Fn(&str, &Value) -> ToolCallVerdictC + Send + Sync>;
// Host-injected plugin installer. `None` means install is not enabled.
pub type PluginInstallC = Box<dyn Fn(&str) -> Option<Value> + Send + Sync>;
// Host-injected skill activator. `None` means activation is not enabled.
pub type SkillActivateC = Box<dyn Fn(&str) -> Option<Value> + Send + Sync>;
// Host-injected cron dispatcher. The whole `cron.*` request is handed to it.
pub type CronDispatchC = Box<dyn Fn(&GatewayRpcRequest) -> GatewayRpcResponse + Send + Sync>;

// Every fact a C-family handler reads. The caller injects all of it; there is
// no constructor that reads from the process or the filesystem.
#[derive(Default)]
pub struct RpcFactsC {
    // The profile this dispatch branch is bound to. Empty/absent closes every method.
    pub bound_profile: Option<String>,

    // Tools. Either specs (OpenAI-shaped) or bare names back tools.list; both
    // back name lookup. The executor is separately gated.
    pub tool_specs: Option<Vec<Value>>,
    pub tool_names: Option<Vec<String>>,
    pub tool_call: Option<ToolCallC>,

    // Plugins. `plugin_catalog` is an array of row objects, or an object with a
    // `plugins` / `items` / `catalog` array field.
    pub plugin_catalog: Option<Value>,
    pub plugin_install: Option<PluginInstallC>,

    // Skills. Same catalog shapes as plugins.
    pub skill_catalog: Option<Value>,
    pub skill_activate: Option<SkillActivateC>,

    // cron.list / cron.status are delegated, never duplicated.
    pub cron_dispatch: Option<CronDispatchC>,
}

// --- Typed refusals -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefusalC {
    MethodNotFound,
    InvalidParams,
    NoBacking,
    UnboundProfile,
    NotFound,
    ToolRefused,
    Disabled,
    Delegated { code: i32, message: String },
}

impl RefusalC {
    fn code(&self) -> i32 {
        match self {
            Self::MethodNotFound => JSONRPC_METHOD_NOT_FOUND,
            Self::InvalidParams => JSONRPC_INVALID_PARAMS,
            Self::NoBacking => RPC_C_NO_BACKING,
            Self::UnboundProfile => RPC_C_UNBOUND_PROFILE,
            Self::NotFound => RPC_C_NOT_FOUND,
            Self::ToolRefused => RPC_C_TOOL_REFUSED,
            Self::Disabled => RPC_C_DISABLED,
            Self::Delegated { code, .. } => *code,
        }
    }

    fn message(&self) -> String {
        let message = match self {
            Self::MethodNotFound => "Method not found",
            Self::InvalidParams => "Invalid params",
            Self::NoBacking => "Required backing is not available",
            Self::UnboundProfile => "Profile is not bound",
            Self::NotFound => "Requested entry was not found",
            Self::ToolRefused => "Tool call refused by policy",
            Self::Disabled => "Operation is not enabled",
            Self::Delegated { message, .. } => message.as_str(),
        };
        message.to_string()
    }
}

fn refuse(id: &Value, refusal: RefusalC) -> GatewayRpcResponse {
    error_envelope(id, refusal.code(), &refusal.message())
}

fn bound(facts: &RpcFactsC) -> Result<(), RefusalC> {
    match facts.bound_profile.as_deref() {
        Some(profile) if !profile.trim().is_empty() => Ok(()),
        _ => Err(RefusalC::UnboundProfile),
    }
}

fn name_param(request: &GatewayRpcRequest) -> Result<String, RefusalC> {
    request
        .params
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_string)
        .ok_or(RefusalC::InvalidParams)
}

// --- Safe projections -----------------------------------------------------------------------

// Only known, non-path fields are copied out of an injected catalog row. Source
// paths, home directories and secret-looking keys are deliberately dropped, so
// a result can never carry a path or a credential from a catalog Value.
fn safe_tool_row(spec: &Value) -> Value {
    let function = spec.get("function").unwrap_or(spec);
    json!({
        "name": function.get("name").and_then(Value::as_str).unwrap_or_default(),
        "description": function.get("description").and_then(Value::as_str).unwrap_or_default(),
        "parameters": function.get("parameters").cloned().unwrap_or(Value::Null),
    })
}

fn safe_plugin_row(row: &Value) -> Value {
    json!({
        "name": row.get("name").and_then(Value::as_str).unwrap_or_default(),
        "kind": row.get("kind").and_then(Value::as_str).unwrap_or_default(),
        "version": row.get("version").and_then(Value::as_str).unwrap_or_default(),
        "description": row.get("description").and_then(Value::as_str).unwrap_or_default(),
        "enabled": row.get("enabled").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn safe_skill_row(row: &Value) -> Value {
    json!({
        "name": row.get("name").or_else(|| row.get("id")).and_then(Value::as_str).unwrap_or_default(),
        "description": row.get("description").and_then(Value::as_str).unwrap_or_default(),
        "enabled": row.get("enabled").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn catalog_rows(value: &Value) -> Option<&[Value]> {
    if let Some(rows) = value.as_array() {
        return Some(rows);
    }
    for key in ["plugins", "skills", "items", "catalog", "tools", "rows"] {
        if let Some(rows) = value.get(key).and_then(Value::as_array) {
            return Some(rows);
        }
    }
    None
}

fn row_named<'a>(rows: &'a [Value], name: &str) -> Option<&'a Value> {
    rows.iter().find(|row| {
        row.get("name").and_then(Value::as_str) == Some(name)
            || row.get("id").and_then(Value::as_str) == Some(name)
    })
}

fn tool_spec_named<'a>(facts: &'a RpcFactsC, name: &str) -> Option<&'a Value> {
    facts.tool_specs.as_ref().and_then(|specs| {
        specs.iter().find(|spec| {
            let function = spec.get("function").unwrap_or(spec);
            function.get("name").and_then(Value::as_str) == Some(name)
        })
    })
}

fn tools_backing(facts: &RpcFactsC) -> Result<(), RefusalC> {
    if facts.tool_specs.is_none() && facts.tool_names.is_none() {
        Err(RefusalC::NoBacking)
    } else {
        Ok(())
    }
}

fn tool_known(facts: &RpcFactsC, name: &str) -> bool {
    tool_spec_named(facts, name).is_some()
        || facts
            .tool_names
            .as_ref()
            .is_some_and(|names| names.iter().any(|known| known == name))
}

// --- Per-method handlers --------------------------------------------------------------------

fn tools_list_c(facts: &RpcFactsC, _request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    tools_backing(facts)?;
    let rows: Vec<Value> = if let Some(specs) = &facts.tool_specs {
        specs.iter().map(safe_tool_row).collect()
    } else {
        facts
            .tool_names
            .as_ref()
            .map(|names| {
                names
                    .iter()
                    .map(|name| json!({ "name": name }))
                    .collect::<Vec<Value>>()
            })
            .unwrap_or_default()
    };
    Ok(json!({ "tools": rows }))
}

fn tools_describe_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    tools_backing(facts)?;
    let name = name_param(request)?;
    if !tool_known(facts, &name) {
        return Err(RefusalC::NotFound);
    }
    let spec = tool_spec_named(facts, &name)
        .cloned()
        .unwrap_or_else(|| json!({ "function": { "name": name } }));
    Ok(safe_tool_row(&spec))
}

fn tools_call_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    tools_backing(facts)?;
    let name = name_param(request)?;
    if !tool_known(facts, &name) {
        return Err(RefusalC::NotFound);
    }
    let executor = facts.tool_call.as_ref().ok_or(RefusalC::Disabled)?;
    let arguments = request
        .params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match executor(&name, &arguments) {
        ToolCallVerdictC::Allowed(result) => Ok(result),
        ToolCallVerdictC::Refused => Err(RefusalC::ToolRefused),
    }
}

fn plugins_list_c(facts: &RpcFactsC, _request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    let catalog = facts.plugin_catalog.as_ref().ok_or(RefusalC::NoBacking)?;
    let rows = catalog_rows(catalog).ok_or(RefusalC::NoBacking)?;
    Ok(json!({
        "plugins": rows.iter().map(safe_plugin_row).collect::<Vec<_>>(),
    }))
}

fn plugins_describe_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    let catalog = facts.plugin_catalog.as_ref().ok_or(RefusalC::NoBacking)?;
    let rows = catalog_rows(catalog).ok_or(RefusalC::NoBacking)?;
    let name = name_param(request)?;
    let row = row_named(rows, &name).ok_or(RefusalC::NotFound)?;
    Ok(safe_plugin_row(row))
}

fn plugins_install_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    let catalog = facts.plugin_catalog.as_ref().ok_or(RefusalC::NoBacking)?;
    let rows = catalog_rows(catalog).ok_or(RefusalC::NoBacking)?;
    let name = name_param(request)?;
    if row_named(rows, &name).is_none() {
        return Err(RefusalC::NotFound);
    }
    let installer = facts.plugin_install.as_ref().ok_or(RefusalC::Disabled)?;
    installer(&name).ok_or(RefusalC::Disabled)
}

fn skills_list_c(facts: &RpcFactsC, _request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    let catalog = facts.skill_catalog.as_ref().ok_or(RefusalC::NoBacking)?;
    let rows = catalog_rows(catalog).ok_or(RefusalC::NoBacking)?;
    Ok(json!({
        "skills": rows.iter().map(safe_skill_row).collect::<Vec<_>>(),
    }))
}

fn skills_activate_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    let catalog = facts.skill_catalog.as_ref().ok_or(RefusalC::NoBacking)?;
    let rows = catalog_rows(catalog).ok_or(RefusalC::NoBacking)?;
    let name = name_param(request)?;
    if row_named(rows, &name).is_none() {
        return Err(RefusalC::NotFound);
    }
    let activator = facts.skill_activate.as_ref().ok_or(RefusalC::Disabled)?;
    activator(&name).ok_or(RefusalC::Disabled)
}

fn cron_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> Result<Value, RefusalC> {
    let dispatcher = facts.cron_dispatch.as_ref().ok_or(RefusalC::NoBacking)?;
    let GatewayRpcResponse { result, error, .. } = dispatcher(request);
    match error {
        Some(GatewayRpcError { code, message, .. }) => Err(RefusalC::Delegated { code, message }),
        None => Ok(result.unwrap_or(Value::Null)),
    }
}

type HandlerC = fn(&RpcFactsC, &GatewayRpcRequest) -> Result<Value, RefusalC>;

const METHODS_C: &[(&str, HandlerC)] = &[
    (METHOD_TOOLS_LIST, tools_list_c),
    (METHOD_TOOLS_DESCRIBE, tools_describe_c),
    (METHOD_TOOLS_CALL, tools_call_c),
    (METHOD_PLUGINS_LIST, plugins_list_c),
    (METHOD_PLUGINS_DESCRIBE, plugins_describe_c),
    (METHOD_PLUGINS_INSTALL, plugins_install_c),
    (METHOD_SKILLS_LIST, skills_list_c),
    (METHOD_SKILLS_ACTIVATE, skills_activate_c),
    (METHOD_CRON_LIST, cron_c),
    (METHOD_CRON_STATUS, cron_c),
];

// Dispatch one validated request into a ready-to-frame JSON-RPC envelope.
// Every refusal is typed and closed; an unowned method is -32601.
pub fn dispatch_c(facts: &RpcFactsC, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    let handler = METHODS_C
        .iter()
        .find(|(name, _)| *name == request.method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return refuse(&request.id, RefusalC::MethodNotFound);
    };
    match bound(facts).and_then(|_| handler(facts, request)) {
        Ok(result) => success_envelope(&request.id, result),
        Err(refusal) => refuse(&request.id, refusal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::from(7),
            method: method.to_string(),
            params,
        }
    }

    fn full_facts() -> RpcFactsC {
        RpcFactsC {
            bound_profile: Some("alice".to_string()),
            tool_specs: Some(vec![json!({
                "type": "function",
                "function": {
                    "name": "echo",
                    "description": "Echo a value",
                    "parameters": { "type": "object" },
                },
            })]),
            tool_names: Some(vec!["echo".to_string()]),
            tool_call: Some(Box::new(|_name, _args| {
                ToolCallVerdictC::Allowed(json!({ "ok": 1 }))
            })),
            // Paths in injected catalogs must never reach a result.
            plugin_catalog: Some(json!([{
                "name": "demo-plugin",
                "kind": "backend",
                "version": "1.0.0",
                "description": "A plugin",
                "source": "/secret/home/plugins/demo",
            }])),
            plugin_install: Some(Box::new(|_name| Some(json!({ "installed": true })))),
            skill_catalog: Some(json!([{
                "name": "demo-skill",
                "description": "A skill",
                "path": "/secret/home/skills/demo",
            }])),
            skill_activate: Some(Box::new(|_name| Some(json!({ "activated": true })))),
            cron_dispatch: Some(Box::new(|req: &GatewayRpcRequest| {
                success_envelope(&req.id, json!({ "ok": true }))
            })),
        }
    }

    fn code(response: &GatewayRpcResponse) -> i32 {
        response.error.as_ref().expect("expected an error").code
    }

    fn result(response: &GatewayRpcResponse) -> &Value {
        response.result.as_ref().expect("expected a result")
    }

    #[test]
    fn tools_list_returns_the_injected_specs() {
        let response = dispatch_c(&full_facts(), &request(METHOD_TOOLS_LIST, json!({})));
        assert_eq!(result(&response)["tools"][0]["name"], "echo");
        assert_eq!(result(&response)["tools"][0]["description"], "Echo a value");
    }

    #[test]
    fn tools_list_accepts_bare_names() {
        let mut facts = full_facts();
        facts.tool_specs = None;
        let response = dispatch_c(&facts, &request(METHOD_TOOLS_LIST, json!({})));
        assert_eq!(result(&response)["tools"][0]["name"], "echo");
    }

    #[test]
    fn tools_describe_returns_the_matching_spec() {
        let response = dispatch_c(
            &full_facts(),
            &request(METHOD_TOOLS_DESCRIBE, json!({ "name": "echo" })),
        );
        assert_eq!(result(&response)["name"], "echo");
        assert_eq!(result(&response)["parameters"]["type"], "object");
    }

    #[test]
    fn tools_call_runs_the_injected_executor() {
        let response = dispatch_c(
            &full_facts(),
            &request(
                METHOD_TOOLS_CALL,
                json!({ "name": "echo", "arguments": { "text": "hi" } }),
            ),
        );
        assert_eq!(result(&response)["ok"], 1);
    }

    #[test]
    fn tools_call_refused_by_policy_is_typed() {
        let mut facts = full_facts();
        facts.tool_call = Some(Box::new(|_name, _args| ToolCallVerdictC::Refused));
        let response = dispatch_c(
            &facts,
            &request(METHOD_TOOLS_CALL, json!({ "name": "echo" })),
        );
        assert_eq!(code(&response), RPC_C_TOOL_REFUSED);
    }

    #[test]
    fn plugins_list_and_describe_project_safe_fields_only() {
        let facts = full_facts();
        let list = dispatch_c(&facts, &request(METHOD_PLUGINS_LIST, json!({})));
        let rendered = serde_json::to_string(result(&list)).expect("serializable");
        assert!(!rendered.contains("/secret/home"));
        assert_eq!(result(&list)["plugins"][0]["name"], "demo-plugin");

        let described = dispatch_c(
            &facts,
            &request(METHOD_PLUGINS_DESCRIBE, json!({ "name": "demo-plugin" })),
        );
        assert_eq!(result(&described)["kind"], "backend");
        assert!(
            !serde_json::to_string(result(&described))
                .expect("serializable")
                .contains("source")
        );
    }

    #[test]
    fn plugins_install_happy_path() {
        let response = dispatch_c(
            &full_facts(),
            &request(METHOD_PLUGINS_INSTALL, json!({ "name": "demo-plugin" })),
        );
        assert_eq!(result(&response)["installed"], true);
    }

    #[test]
    fn skills_list_and_activate_happy_path_and_drop_paths() {
        let facts = full_facts();
        let list = dispatch_c(&facts, &request(METHOD_SKILLS_LIST, json!({})));
        assert_eq!(result(&list)["skills"][0]["name"], "demo-skill");
        assert!(
            !serde_json::to_string(result(&list))
                .expect("serializable")
                .contains("/secret/home")
        );

        let activated = dispatch_c(
            &facts,
            &request(METHOD_SKILLS_ACTIVATE, json!({ "name": "demo-skill" })),
        );
        assert_eq!(result(&activated)["activated"], true);
    }

    #[test]
    fn cron_methods_delegate_to_the_injected_dispatcher() {
        let facts = full_facts();
        for method in [METHOD_CRON_LIST, METHOD_CRON_STATUS] {
            let response = dispatch_c(&facts, &request(method, json!({ "profile": "alice" })));
            assert_eq!(result(&response)["ok"], true);
        }
    }

    #[test]
    fn cron_delegate_errors_are_propagated_unchanged() {
        let mut facts = full_facts();
        facts.cron_dispatch = Some(Box::new(|req: &GatewayRpcRequest| {
            error_envelope(&req.id, -32002, "Profile is not bound")
        }));
        let response = dispatch_c(
            &facts,
            &request(METHOD_CRON_STATUS, json!({ "profile": "alice" })),
        );
        assert_eq!(code(&response), -32002);
        assert_eq!(
            response.error.as_ref().expect("error").message,
            "Profile is not bound"
        );
    }

    #[test]
    fn every_method_refuses_when_backing_is_missing() {
        let empty = RpcFactsC {
            bound_profile: Some("alice".to_string()),
            ..RpcFactsC::default()
        };
        let params = json!({ "name": "anything", "arguments": {} });
        for method in METHOD_NAMES_C {
            let response = dispatch_c(&empty, &request(method, params.clone()));
            assert_eq!(
                code(&response),
                RPC_C_NO_BACKING,
                "{method} did not fail closed on missing backing"
            );
        }
    }

    #[test]
    fn every_method_refuses_an_unbound_profile() {
        let mut facts = full_facts();
        facts.bound_profile = None;
        let params = json!({ "name": "echo", "arguments": {} });
        for method in METHOD_NAMES_C {
            let response = dispatch_c(&facts, &request(method, params.clone()));
            assert_eq!(
                code(&response),
                RPC_C_UNBOUND_PROFILE,
                "{method} did not fail closed on an unbound profile"
            );
        }
    }

    #[test]
    fn unknown_names_are_not_found() {
        let facts = full_facts();
        let cases = [
            (METHOD_TOOLS_DESCRIBE, "missing-tool"),
            (METHOD_TOOLS_CALL, "missing-tool"),
            (METHOD_PLUGINS_DESCRIBE, "missing-plugin"),
            (METHOD_PLUGINS_INSTALL, "missing-plugin"),
            (METHOD_SKILLS_ACTIVATE, "missing-skill"),
        ];
        for (method, name) in cases {
            let response = dispatch_c(&facts, &request(method, json!({ "name": name })));
            assert_eq!(code(&response), RPC_C_NOT_FOUND, "{method} found {name}");
        }
    }

    #[test]
    fn mutating_operations_refuse_when_the_host_closure_is_absent() {
        let mut facts = full_facts();
        facts.plugin_install = None;
        facts.skill_activate = None;
        facts.tool_call = None;
        let tool = dispatch_c(
            &facts,
            &request(METHOD_TOOLS_CALL, json!({ "name": "echo" })),
        );
        let install = dispatch_c(
            &facts,
            &request(METHOD_PLUGINS_INSTALL, json!({ "name": "demo-plugin" })),
        );
        let activate = dispatch_c(
            &facts,
            &request(METHOD_SKILLS_ACTIVATE, json!({ "name": "demo-skill" })),
        );
        assert_eq!(code(&tool), RPC_C_DISABLED);
        assert_eq!(code(&install), RPC_C_DISABLED);
        assert_eq!(code(&activate), RPC_C_DISABLED);
    }

    #[test]
    fn missing_name_is_invalid_params() {
        let facts = full_facts();
        for method in [
            METHOD_TOOLS_DESCRIBE,
            METHOD_TOOLS_CALL,
            METHOD_PLUGINS_DESCRIBE,
            METHOD_PLUGINS_INSTALL,
            METHOD_SKILLS_ACTIVATE,
        ] {
            let response = dispatch_c(&facts, &request(method, json!({})));
            assert_eq!(code(&response), JSONRPC_INVALID_PARAMS, "{method}");
        }
    }

    #[test]
    fn method_table_is_complete_and_unique() {
        assert_eq!(METHOD_NAMES_C.len(), 10);
        assert_eq!(METHODS_C.len(), METHOD_NAMES_C.len());
        let mut seen = Vec::new();
        for (name, _) in METHODS_C {
            assert!(
                METHOD_NAMES_C.contains(name),
                "{name} missing from the public table"
            );
            assert!(!seen.contains(name), "duplicate method {name}");
            seen.push(*name);
        }
        let facts = full_facts();
        for method in METHOD_NAMES_C {
            let params = match *method {
                METHOD_PLUGINS_DESCRIBE | METHOD_PLUGINS_INSTALL => {
                    json!({ "name": "demo-plugin" })
                }
                METHOD_SKILLS_ACTIVATE => json!({ "name": "demo-skill" }),
                _ => json!({ "name": "echo", "arguments": {} }),
            };
            let response = dispatch_c(&facts, &request(method, params));
            assert!(response.error.is_none(), "{method} was not handled");
        }
    }

    #[test]
    fn unowned_method_is_method_not_found() {
        let response = dispatch_c(&full_facts(), &request("not.a.method", json!({})));
        assert_eq!(code(&response), JSONRPC_METHOD_NOT_FOUND);
        assert_eq!(
            response.error.as_ref().expect("error").message,
            "Method not found"
        );
    }
}
