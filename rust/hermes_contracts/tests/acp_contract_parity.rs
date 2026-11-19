//! F6 contract gate: the Rust ACP mirror must match the shapes recorded from
//! the pinned Python (`acp_adapter/server.py` + pinned `agent-client-protocol`
//! package) byte-for-byte — every recorded skeleton section replays exactly,
//! and the method/field/variant tables compare positionally.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::acp::{
    ACP_METHODS, ACP_PACKAGE_VERSION, ACP_SCHEMA_REF, AGENT_VERSION_SENTINEL, AVAILABLE_COMMANDS,
    DEFAULT_MODE_ID, HERMES_STOP_REASONS, HERMES_USAGE_FIELDS, LIST_SESSIONS_PAGE_SIZE, MODES,
    PROTOCOL_VERSION, SESSION_ID_SENTINEL, SESSION_RESPONSE_FIELDS, STOP_REASONS,
    TERMINAL_SETUP_AUTH_METHOD_ID, UPDATE_VARIANTS, acp_method, acp_method_kind,
    acp_method_served_by_hermes, acp_protocol_version, authenticate_response_skeleton,
    available_command, available_commands_update_skeleton, initialize_response_skeleton,
    is_known_acp_method, mode, new_session_response_skeleton, prompt_response_skeleton,
    schema_fields, schema_models, session_mode_state_skeleton, session_model_state_skeleton,
    session_update_notification_skeleton, set_session_config_option_response_skeleton,
    set_session_mode_response_skeleton, set_session_model_response_skeleton,
    terminal_setup_auth_method_skeleton, update_variant, usage_skeleton, usage_update_skeleton,
};

use serde::de::DeserializeOwned;

fn fixture() -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/acp_contract.json");
    let text = fs::read_to_string(&path).expect("acp contract fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn compact(value: &serde_json::Value) -> String {
    serde_json::to_string(value).expect("serializable")
}

/// Byte-equal replay: the built skeleton must serialize to exactly the bytes
/// the fixture recorded (preserve_order keeps key order on both sides).
fn assert_bytes_equal(built: &serde_json::Value, recorded: &serde_json::Value, section: &str) {
    assert_eq!(
        compact(built),
        compact(recorded),
        "section {section} drifted from the recorded fixture"
    );
}

/// Byte-equal replay through the typed wire mirror: parse the recorded section
/// into the struct, re-serialize, and require identical bytes — this pins the
/// struct's field names, optionality and order, not just the builder output.
fn assert_typed_roundtrip<T>(recorded: &serde_json::Value, section: &str)
where
    T: DeserializeOwned + serde::Serialize,
{
    let mirror: T =
        serde_json::from_value(recorded.clone()).unwrap_or_else(|err| panic!("{section}: {err}"));
    let rebuilt =
        serde_json::to_value(&mirror).unwrap_or_else(|err| panic!("{section} serialize: {err}"));
    assert_bytes_equal(&rebuilt, recorded, &format!("{section} (typed roundtrip)"));
}

fn str_list(value: &serde_json::Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("string array"))
        .iter()
        .map(|v| v.as_str().unwrap_or(""))
        .collect()
}

#[test]
fn meta_matches_recorded_pinned_python() {
    let fixture = fixture();
    let meta = &fixture["meta"];
    assert_eq!(
        PROTOCOL_VERSION,
        meta["protocol_version"].as_i64().expect("protocol version")
    );
    assert_eq!(acp_protocol_version(), PROTOCOL_VERSION);
    assert_eq!(
        ACP_PACKAGE_VERSION,
        meta["acp_package_version"].as_str().unwrap_or("")
    );
    assert_eq!(
        ACP_SCHEMA_REF,
        meta["acp_schema_ref"].as_str().unwrap_or("")
    );
    assert_eq!(
        TERMINAL_SETUP_AUTH_METHOD_ID,
        meta["terminal_setup_auth_method_id"].as_str().unwrap_or("")
    );
    assert_eq!(
        LIST_SESSIONS_PAGE_SIZE,
        fixture["list_sessions_page_size"].as_i64().unwrap_or(0)
    );

    assert_eq!(
        STOP_REASONS,
        str_list(&fixture["prompt_stop_reasons"]["protocol"]).as_slice(),
        "protocol stopReason literals drifted"
    );
    assert_eq!(
        HERMES_STOP_REASONS,
        str_list(&fixture["prompt_stop_reasons"]["hermes_emits"]).as_slice(),
        "Hermes stopReason literals drifted"
    );
    assert_eq!(
        HERMES_USAGE_FIELDS,
        str_list(&fixture["prompt_usage_fields_hermes_sets"]).as_slice(),
        "Usage kwargs drift"
    );
    assert_eq!(
        SESSION_RESPONSE_FIELDS,
        str_list(&fixture["session_response_fields"]).as_slice(),
        "session response field keys drift"
    );

    // Sentinels appear in the recorded skeletons, so a sentinel rename must
    // move the fixture and the const together.
    assert!(compact(&fixture["initialize_response"]).contains(AGENT_VERSION_SENTINEL));
    assert!(compact(&fixture["new_session_response_skeleton"]).contains(SESSION_ID_SENTINEL));
    assert_eq!(
        DEFAULT_MODE_ID,
        fixture["session_mode_state_skeleton"]["currentModeId"]
    );
}

#[test]
fn method_table_matches_recorded_surface() {
    let fixture = fixture();
    let records = fixture["methods"].as_array().expect("methods array");
    assert_eq!(ACP_METHODS.len(), records.len(), "method count drifted");

    for (method, recorded) in ACP_METHODS.iter().zip(records.iter()) {
        let wire = recorded["method"].as_str().unwrap_or("");
        assert_eq!(method.0, wire, "method name drifted");
        assert_eq!(
            method.1,
            recorded["side"].as_str().unwrap_or(""),
            "side drifted for {wire}"
        );
        assert_eq!(
            method.2,
            recorded["kind"].as_str().unwrap_or(""),
            "kind drifted for {wire}"
        );
        assert_eq!(
            method.3,
            recorded["unstable"].as_bool().unwrap_or(true),
            "unstable drifted for {wire}"
        );
        assert_eq!(
            method.4,
            recorded["served_by_hermes"].as_bool().unwrap_or(true),
            "served_by_hermes drifted for {wire}"
        );
        assert_eq!(
            method.5,
            recorded["handler"].as_str().unwrap_or(""),
            "handler drifted for {wire}"
        );

        assert_eq!(acp_method(wire).map(|m| m.5), Some(method.5));
        assert!(is_known_acp_method(wire));
    }

    // Query helpers over the recorded surface.
    assert_eq!(acp_method_kind("session/update"), Some("notification"));
    assert_eq!(acp_method_kind("initialize"), Some("request"));
    assert_eq!(acp_method_kind("session/nope"), None);
    assert_eq!(acp_method_served_by_hermes("session/close"), Some(false));
    assert_eq!(acp_method_served_by_hermes("session/prompt"), Some(true));
    assert_eq!(
        acp_method_served_by_hermes("session/request_permission"),
        Some(true)
    );
    assert_eq!(acp_method_served_by_hermes("terminal/create"), Some(false));
    assert!(!is_known_acp_method("fs/no_such_file"));

    // The only agent-side method without a Hermes handler is session/close.
    let unserved_agent: Vec<&str> = ACP_METHODS
        .iter()
        .filter(|m| m.1 == "agent" && !m.4)
        .map(|m| m.0)
        .collect();
    assert_eq!(unserved_agent, ["session/close"]);
    let served_client: Vec<&str> = ACP_METHODS
        .iter()
        .filter(|m| m.1 == "client" && m.4)
        .map(|m| m.0)
        .collect();
    assert_eq!(
        served_client,
        ["session/request_permission", "session/update"]
    );
}

#[test]
fn schema_field_mirror_matches_recorded_models() {
    let fixture = fixture();
    let recorded = fixture["schema_fields"]
        .as_object()
        .expect("schema_fields object");
    assert_eq!(
        schema_models().count(),
        recorded.len(),
        "mirrored model count drifted"
    );

    for (model, fields_value) in recorded {
        let fields = fields_value.as_array().expect("field list is an array");
        let mirror = schema_fields(model)
            .unwrap_or_else(|| panic!("model {model} recorded but not mirrored in Rust"));
        assert_eq!(
            mirror.len(),
            fields.len(),
            "field count drifted for {model}"
        );
        for (field, expected) in mirror.iter().zip(fields.iter()) {
            assert_eq!(
                field.0,
                expected["name"].as_str().unwrap_or(""),
                "python name drifted for {model}"
            );
            assert_eq!(
                field.1,
                expected["wire"].as_str().unwrap_or(""),
                "wire name drifted for {model}"
            );
            assert_eq!(
                field.2,
                expected["required"].as_bool().unwrap_or(true),
                "optionality drifted for {model}"
            );
        }
    }
}

#[test]
fn modes_match_recorded_edit_approval_table() {
    let fixture = fixture();
    let records = fixture["modes"].as_array().expect("modes array");
    assert_eq!(MODES.len(), records.len(), "mode count drifted");
    for (mode_def, recorded) in MODES.iter().zip(records.iter()) {
        let id = recorded["id"].as_str().unwrap_or("");
        assert_eq!(mode_def.0, id, "mode id drifted");
        assert_eq!(
            mode_def.1,
            recorded["edit_approval_policy"].as_str().unwrap_or(""),
            "edit approval policy drifted for {id}"
        );
        assert_eq!(
            mode_def.2,
            recorded["name"].as_str().unwrap_or(""),
            "mode name drifted for {id}"
        );
        assert_eq!(
            mode_def.3,
            recorded["description"].as_str().unwrap_or(""),
            "mode description drifted for {id}"
        );
        assert_eq!(mode(id).map(|m| m.1), Some(mode_def.1));
    }
    assert!(mode("no-such-mode").is_none());
}

#[test]
fn update_variants_match_recorded_emission() {
    let fixture = fixture();
    let records = fixture["session_update_variants"]
        .as_array()
        .expect("variants array");
    assert_eq!(
        UPDATE_VARIANTS.len(),
        records.len(),
        "variant count drifted"
    );
    for (variant, recorded) in UPDATE_VARIANTS.iter().zip(records.iter()) {
        let tag = recorded["tag"].as_str().unwrap_or("");
        assert_eq!(variant.0, tag, "variant tag drifted");
        assert_eq!(
            variant.1,
            recorded["class"].as_str().unwrap_or(""),
            "variant class drifted for {tag}"
        );
        assert_eq!(
            variant.2,
            recorded["hermes_emits"].as_bool().unwrap_or(false),
            "hermes_emits drifted for {tag}"
        );
        assert_eq!(
            variant.3,
            str_list(&recorded["emitted_from"]).as_slice(),
            "emitted_from drifted for {tag}"
        );
        assert_eq!(update_variant(tag).map(|v| v.1), Some(variant.1));
    }
    assert!(update_variant("no_such_update").is_none());
}

#[test]
fn skeleton_sections_replay_byte_identical() {
    let fixture = fixture();

    assert_bytes_equal(
        &initialize_response_skeleton(),
        &fixture["initialize_response"],
        "initialize_response",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::InitializeResponse>(
        &fixture["initialize_response"],
        "initialize_response",
    );

    assert_bytes_equal(
        &terminal_setup_auth_method_skeleton(),
        &fixture["terminal_setup_auth_method"],
        "terminal_setup_auth_method",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::TerminalAuthMethod>(
        &fixture["terminal_setup_auth_method"],
        "terminal_setup_auth_method",
    );

    assert_bytes_equal(
        &new_session_response_skeleton(),
        &fixture["new_session_response_skeleton"],
        "new_session_response_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::NewSessionResponse>(
        &fixture["new_session_response_skeleton"],
        "new_session_response_skeleton",
    );

    assert_bytes_equal(
        &session_mode_state_skeleton(),
        &fixture["session_mode_state_skeleton"],
        "session_mode_state_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::SessionModeState>(
        &fixture["session_mode_state_skeleton"],
        "session_mode_state_skeleton",
    );

    assert_bytes_equal(
        &session_model_state_skeleton(),
        &fixture["session_model_state_skeleton"],
        "session_model_state_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::SessionModelState>(
        &fixture["session_model_state_skeleton"],
        "session_model_state_skeleton",
    );

    assert_bytes_equal(
        &prompt_response_skeleton(),
        &fixture["prompt_response_skeleton"],
        "prompt_response_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::PromptResponse>(
        &fixture["prompt_response_skeleton"],
        "prompt_response_skeleton",
    );

    assert_bytes_equal(
        &usage_skeleton(),
        &fixture["usage_skeleton"],
        "usage_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::Usage>(
        &fixture["usage_skeleton"],
        "usage_skeleton",
    );

    assert_bytes_equal(
        &usage_update_skeleton(),
        &fixture["usage_update_skeleton"],
        "usage_update_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::UsageUpdate>(
        &fixture["usage_update_skeleton"],
        "usage_update_skeleton",
    );

    assert_bytes_equal(
        &authenticate_response_skeleton(),
        &fixture["authenticate_response_skeleton"],
        "authenticate_response_skeleton",
    );
    assert_bytes_equal(
        &set_session_mode_response_skeleton(),
        &fixture["set_session_mode_response_skeleton"],
        "set_session_mode_response_skeleton",
    );
    assert_bytes_equal(
        &set_session_model_response_skeleton(),
        &fixture["set_session_model_response_skeleton"],
        "set_session_model_response_skeleton",
    );
    assert_bytes_equal(
        &set_session_config_option_response_skeleton(),
        &fixture["set_session_config_option_response_skeleton"],
        "set_session_config_option_response_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::SetSessionConfigOptionResponse>(
        &fixture["set_session_config_option_response_skeleton"],
        "set_session_config_option_response_skeleton",
    );

    assert_bytes_equal(
        &session_update_notification_skeleton(),
        &fixture["session_update_notification_skeleton"],
        "session_update_notification_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::SessionNotification>(
        &fixture["session_update_notification_skeleton"],
        "session_update_notification_skeleton",
    );

    assert_bytes_equal(
        &available_commands_update_skeleton(),
        &fixture["available_commands_update_skeleton"],
        "available_commands_update_skeleton",
    );
    assert_typed_roundtrip::<hermes_contracts::acp::AvailableCommandsUpdate>(
        &fixture["available_commands_update_skeleton"],
        "available_commands_update_skeleton",
    );
}

#[test]
fn available_commands_match_recorded_advertisement() {
    let fixture = fixture();
    let commands = fixture["available_commands_update_skeleton"]["availableCommands"]
        .as_array()
        .expect("availableCommands array");
    assert_eq!(
        AVAILABLE_COMMANDS.len(),
        commands.len(),
        "command count drifted"
    );
    for (command, recorded) in AVAILABLE_COMMANDS.iter().zip(commands.iter()) {
        let name = recorded["name"].as_str().unwrap_or("");
        assert_eq!(command.0, name, "command name drifted");
        assert_eq!(
            command.1,
            recorded["description"].as_str().unwrap_or(""),
            "command description drifted for {name}"
        );
        let recorded_hint = recorded["input"]["hint"].as_str();
        assert_eq!(
            command.2, recorded_hint,
            "command input hint drifted for {name}"
        );
        assert_eq!(available_command(name).map(|c| c.1), Some(command.1));
    }
    assert!(available_command("no-such-command").is_none());

    // Order of the advertised commands is the pinned dict order.
    let names: Vec<&str> = commands
        .iter()
        .map(|c| c["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        names,
        [
            "help", "model", "tools", "context", "reset", "compress", "steer", "queue", "version"
        ]
    );
}
