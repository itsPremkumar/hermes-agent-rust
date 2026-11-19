//! Query helpers over the generated contract catalogs.
//!
//! The catalog modules themselves are generated (DO NOT HAND-EDIT); this module
//! owns the lookup surface native services will call. All lookups are O(n)
//! over small static tables — no allocation, no panics.

use crate::backend_catalogs::{PROVIDERS, TOOLSETS};
use crate::cli_catalog::{COMMANDS, SUBCOMMANDS};
use crate::config_keys::CONFIG_KEYS;
use crate::rpc_methods::METHODS;
use crate::tool_schemas::TOOL_SCHEMAS;

pub fn is_known_rpc_method(name: &str) -> bool {
    METHODS.contains(&name)
}

pub fn tool_schema(name: &str) -> Option<&'static str> {
    TOOL_SCHEMAS
        .iter()
        .find(|(tool_name, _)| *tool_name == name)
        .map(|(_, schema)| *schema)
}

pub fn tool_names() -> impl Iterator<Item = &'static str> {
    TOOL_SCHEMAS.iter().map(|(name, _)| *name)
}

pub fn is_known_subcommand(name: &str) -> bool {
    SUBCOMMANDS.contains(&name)
}

pub fn slash_command(name: &str) -> Option<crate::cli_catalog::CommandDef<'static>> {
    COMMANDS.iter().find(|cmd| cmd.0 == name).copied()
}

pub fn config_key_type(path: &str) -> Option<&'static str> {
    CONFIG_KEYS
        .iter()
        .find(|(key, _)| *key == path)
        .map(|(_, kind)| *kind)
}

pub fn provider(name: &str) -> Option<crate::backend_catalogs::ProviderDef<'static>> {
    PROVIDERS.iter().find(|p| p.0 == name).copied()
}

pub fn tools_for_toolset(name: &str) -> Option<&'static [&'static str]> {
    TOOLSETS
        .iter()
        .find(|(toolset, _)| *toolset == name)
        .map(|(_, tools)| *tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_lookup() {
        assert!(is_known_rpc_method("session.status"));
        assert!(!is_known_rpc_method("no.such.method"));
    }

    #[test]
    fn tool_schema_lookup() {
        let schema = tool_schema("read_file").expect("read_file schema exists");
        assert!(schema.contains("\"name\":\"read_file\""));
        assert_eq!(tool_names().count(), TOOL_SCHEMAS.len());
        assert!(tool_schema("no_such_tool").is_none());
    }

    #[test]
    fn cli_lookups() {
        assert!(is_known_subcommand("model"));
        assert!(!is_known_subcommand("no-such-command"));
        let cmd = slash_command("config").expect("config command exists");
        assert_eq!(cmd.1, "Configuration");
    }

    #[test]
    fn config_and_provider_lookups() {
        assert!(config_key_type("model.provider").is_some() || config_key_type("model").is_some());
        assert!(config_key_type("no.such.key").is_none());
        let p = provider("anthropic").expect("anthropic profile exists");
        assert_eq!(p.1, "anthropic_messages");
        assert!(tools_for_toolset("file").is_some_and(|t| t.contains(&"read_file")));
    }
}
