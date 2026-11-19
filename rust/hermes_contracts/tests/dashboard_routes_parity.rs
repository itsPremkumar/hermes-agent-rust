//! F6 contract gate: the native dashboard route catalog must match the pinned
//! Python `hermes_cli/web_routers` surface (`migration/fixtures/
//! dashboard_routes.json`) exactly — route count, set, and per-row shapes.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::dashboard_routes::{
    DASHBOARD_ROUTES, RouteDef, is_known_route, route_count, routes_for, websocket_routes,
};

fn fixture() -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/dashboard_routes.json");
    let text = fs::read_to_string(&path).expect("dashboard routes fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

/// Exact row-by-row equality: table order is the fixture order (both sorted by
/// module, then path, then methods), so zipping checks both set identity and
/// sort stability.
#[test]
fn dashboard_routes_match_fixture_exactly() {
    let fixture = fixture();
    let routes = fixture["routes"].as_array().expect("routes array");
    assert_eq!(
        routes.len(),
        DASHBOARD_ROUTES.len(),
        "dashboard route count drifted"
    );
    for (route, expected) in DASHBOARD_ROUTES.iter().zip(routes.iter()) {
        assert_eq!(
            route.0,
            expected["module"].as_str().unwrap_or(""),
            "module drifted"
        );
        assert_eq!(
            route.1,
            expected["router"].as_str().unwrap_or(""),
            "router drifted for {} {}",
            route.0,
            route.3
        );
        let methods: Vec<&str> = expected["methods"]
            .as_array()
            .expect("methods array")
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            route.2,
            methods.as_slice(),
            "methods drifted for {} {}",
            route.0,
            route.3
        );
        assert_eq!(
            route.3,
            expected["path"].as_str().unwrap_or(""),
            "path drifted"
        );
        assert_eq!(
            route.4,
            expected["handler"].as_str().unwrap_or(""),
            "handler drifted for {} {}",
            route.0,
            route.3
        );
        assert_eq!(
            route.5,
            expected["response_model"].as_str(),
            "response_model drifted for {} {}",
            route.0,
            route.3
        );
        assert_eq!(
            route.6,
            expected["websocket"].as_bool().unwrap_or(false),
            "websocket flag drifted for {} {}",
            route.0,
            route.3
        );
    }
}

/// Bidirectional containment, independent of ordering.
#[test]
fn fixture_and_table_are_the_same_set() {
    let fixture = fixture();
    let routes = fixture["routes"].as_array().expect("routes array");
    for expected in routes {
        let module = expected["module"].as_str().unwrap_or("");
        let path = expected["path"].as_str().unwrap_or("");
        let handler = expected["handler"].as_str().unwrap_or("");
        assert!(
            DASHBOARD_ROUTES
                .iter()
                .any(|r| r.0 == module && r.3 == path && r.4 == handler),
            "fixture route missing from table: {module} {path}"
        );
    }
    for route in DASHBOARD_ROUTES {
        assert!(
            routes
                .iter()
                .any(|e| e["module"].as_str().unwrap_or("") == route.0
                    && e["path"].as_str().unwrap_or("") == route.3
                    && e["handler"].as_str().unwrap_or("") == route.4),
            "table route missing from fixture: {} {}",
            route.0,
            route.3
        );
    }
}

/// Hand-pinned shapes for representative routes across modules: multi-router
/// modules, websocket-only modules, HEAD routes, a 7-method catch-all, a
/// path-parameterised catch-all, and the declared `response_model`s.
#[test]
fn spot_check_representative_routes() {
    let expected: &[RouteDef<'static>] = &[
        (
            "actions",
            "router",
            &["POST"],
            "/api/gateway/drain",
            "gateway_drain",
            None,
            false,
        ),
        (
            "actions",
            "status_router",
            &["GET"],
            "/api/actions/{name}/status",
            "get_action_status",
            None,
            false,
        ),
        (
            "audio",
            "router",
            &[],
            "/api/audio/speak-stream",
            "speak_stream_ws",
            None,
            true,
        ),
        (
            "chat_ws",
            "router",
            &[],
            "/api/console",
            "console_ws",
            None,
            true,
        ),
        (
            "display",
            "router",
            &[],
            "/api/display/ws",
            "display_ws",
            None,
            true,
        ),
        (
            "files",
            "router",
            &["GET"],
            "/api/files/stream",
            "stream_managed_file",
            None,
            false,
        ),
        (
            "files",
            "router",
            &["HEAD"],
            "/api/files/stream",
            "stream_managed_file",
            None,
            false,
        ),
        (
            "files",
            "router",
            &["HEAD"],
            "/api/fs/download",
            "fs_download",
            None,
            false,
        ),
        (
            "gateway_connections",
            "router",
            &["GET"],
            "/api/gateway-connections",
            "list_connections",
            Some("dict"),
            false,
        ),
        (
            "ui_preferences",
            "router",
            &["PATCH"],
            "/api/ui-preferences",
            "patch_ui_preferences",
            Some("dict"),
            false,
        ),
        (
            "sessions",
            "search_router",
            &["GET"],
            "/api/sessions/search",
            "search_sessions",
            None,
            false,
        ),
        (
            "sessions",
            "manage_router",
            &["POST"],
            "/api/sessions/bulk-delete",
            "bulk_delete_sessions_endpoint",
            None,
            false,
        ),
        (
            "profiles",
            "sessions_router",
            &["GET"],
            "/api/profiles/projects/tree",
            "get_profiles_projects_tree",
            None,
            false,
        ),
        (
            "skills",
            "hub_router",
            &["POST"],
            "/api/skills/hub/install",
            "install_skill_hub",
            None,
            false,
        ),
        (
            "status",
            "logs_router",
            &["GET"],
            "/api/logs",
            "get_logs",
            None,
            false,
        ),
        (
            "config_env",
            "config_router",
            &["GET"],
            "/api/config",
            "get_config",
            None,
            false,
        ),
        (
            "webapp",
            "router",
            &[],
            "/api/host-terminal",
            "host_terminal_ws",
            None,
            true,
        ),
        (
            "webapp_relay_proxy",
            "router",
            &[],
            "/api/relay/{connection_id}/{path:path}",
            "relay_ws",
            None,
            true,
        ),
        (
            "webapp_relay_proxy",
            "router",
            &["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"],
            "/api/relay/{connection_id}/{path:path}",
            "relay_http",
            None,
            false,
        ),
        (
            "cron",
            "router",
            &["DELETE"],
            "/api/cron/jobs/{job_id}",
            "delete_cron_job",
            None,
            false,
        ),
        (
            "uploads",
            "router",
            &["POST"],
            "/api/chat/file-upload",
            "upload_chat_file",
            None,
            false,
        ),
        (
            "peer",
            "router",
            &["DELETE", "GET", "PATCH", "POST"],
            "/api/peer/{path:path}",
            "peer_forward",
            None,
            false,
        ),
    ];
    // Exact-row existence: some paths legitimately carry two rows (e.g. the
    // GET+HEAD pair on /api/files/stream), so the whole row must match.
    for want in expected {
        assert!(
            DASHBOARD_ROUTES.iter().any(|r| r == want),
            "missing route {} {:?} {}",
            want.0,
            want.2,
            want.3
        );
    }
}

#[test]
fn query_helpers_match_fixture_counts() {
    let fixture = fixture();
    let counts = &fixture["counts"];
    assert_eq!(
        route_count(),
        counts["routes"].as_u64().expect("routes count") as usize
    );
    assert_eq!(DASHBOARD_ROUTES.len(), route_count());
    assert_eq!(
        websocket_routes().count(),
        counts["websocket_routes"].as_u64().expect("ws count") as usize
    );
    let expected_files = fixture["routes"]
        .as_array()
        .expect("routes array")
        .iter()
        .filter(|r| r["module"].as_str() == Some("files"))
        .count();
    assert!(expected_files > 0, "files routes present in fixture");
    assert_eq!(routes_for("files").count(), expected_files);
    assert!(routes_for("files").all(|r| r.0 == "files"));
    assert_eq!(routes_for("no_such_module").count(), 0);
    assert!(websocket_routes().all(|r| r.6));
}

#[test]
fn is_known_route_matches_methods_and_websockets() {
    assert!(is_known_route("GET", "/api/logs"));
    assert!(is_known_route("get", "/api/logs")); // case-insensitive
    assert!(!is_known_route("POST", "/api/logs"));
    assert!(is_known_route("POST", "/api/sessions/bulk-delete"));
    assert!(is_known_route("PATCH", "/api/ui-preferences"));
    // Websocket routes match "WEBSOCKET" (any case), never HTTP verbs.
    assert!(is_known_route("WEBSOCKET", "/api/console"));
    assert!(is_known_route("websocket", "/api/console"));
    assert!(!is_known_route("GET", "/api/console"));
    // Unknown paths and verb/path mismatches are unknown.
    assert!(!is_known_route("GET", "/api/no-such-route"));
    assert!(!is_known_route("", "/api/logs"));
}
