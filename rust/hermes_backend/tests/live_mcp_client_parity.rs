//! Policy-only tests for the live MCP client.
//!
//! Nothing here spawns a process, opens a socket, resolves DNS, reads the
//! environment or touches the filesystem. Only the pure helpers exported by
//! `live_mcp_client` are exercised.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use hermes_backend::live_mcp_client::{
    MAX_CONFIG_OUTPUT_BYTES, McpClientConfig, McpError, command_prefix_allowed,
    has_shell_metacharacters, is_disallowed_ip, url_allowed, validate_config, validate_request,
    validate_response,
};
use serde_json::{Value, json};

fn config() -> McpClientConfig {
    McpClientConfig {
        timeout: Duration::from_secs(5),
        max_output_bytes: 1_000_000,
        allowed_command_prefixes: vec!["python3".to_string(), r"C:\tools".to_string()],
        allowed_urls: vec!["https://mcp.example.com/v1".to_string()],
    }
}

#[test]
fn command_prefix_allowlist_is_boundary_exact() {
    let allowed = config().allowed_command_prefixes;
    assert!(command_prefix_allowed("python3", &allowed));
    assert!(command_prefix_allowed(r"C:\tools\mcp-server.exe", &allowed));
    assert!(!command_prefix_allowed("python3-evil", &allowed));
    assert!(!command_prefix_allowed("/usr/bin/python3", &allowed));
    assert!(!command_prefix_allowed("python", &allowed));
    assert!(!command_prefix_allowed("", &allowed));
    assert!(!command_prefix_allowed("python3 --help", &allowed));
    assert!(!command_prefix_allowed(
        "python3; curl https://evil.example",
        &allowed
    ));
}

#[test]
fn shell_metacharacters_are_refused() {
    for value in [
        "cmd;other",
        "cmd|other",
        "cmd&other",
        "cmd$(whoami)",
        "cmd`whoami`",
        "cmd > /tmp/out",
        "cmd < /tmp/in",
        "cmd && other",
        "cmd || other",
        "cmd *",
        "cmd ?",
        "cmd ${SECRET}",
        "cmd\ninjected",
        "cmd\0injected",
    ] {
        assert!(
            has_shell_metacharacters(value),
            "expected metacharacter refusal for {value:?}"
        );
    }
    assert!(!has_shell_metacharacters("python3"));
    assert!(!has_shell_metacharacters(r"C:\tools\mcp-server.exe"));
    assert!(!has_shell_metacharacters("--stdio"));
}

#[test]
fn private_addresses_are_refused() {
    let private: Vec<IpAddr> = vec![
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)),
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6("fd00::1".parse().expect("valid ipv6")),
        IpAddr::V6("::ffff:10.0.0.1".parse().expect("valid ipv6")),
    ];
    for ip in private {
        assert!(is_disallowed_ip(ip), "expected private refusal for {ip}");
    }
    assert!(!is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(
        93, 184, 216, 34
    ))));
    assert!(!is_disallowed_ip(IpAddr::V6(
        "2606:4700::1111".parse().expect("valid ipv6")
    )));
}

#[test]
fn url_allowlist_is_exact_and_trust_gated() {
    let allowed = vec![
        "https://mcp.example.com/v1".to_string(),
        "http://127.0.0.1:8000".to_string(),
    ];
    assert!(url_allowed("https://mcp.example.com/v1", &allowed));
    assert!(!url_allowed("https://mcp.example.com/v2", &allowed));
    assert!(!url_allowed("https://mcp.example.com/v1?", &allowed));
    assert!(!url_allowed("https://mcp.example.com", &allowed));
    assert!(!url_allowed("http://127.0.0.1:8000", &allowed));
    assert!(!url_allowed("file:///etc/passwd", &allowed));
    assert!(!url_allowed("https://user:pw@mcp.example.com/v1", &allowed));
    assert!(!url_allowed("https://localhost/v1", &allowed));
    assert!(!url_allowed(
        "https://mcp.example.com/v1\ninjected",
        &allowed
    ));
    assert!(!url_allowed("https://mcp.example.com/v1", &[]));
}

#[test]
fn request_envelope_validation_is_strict() {
    let good = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    assert!(validate_request(&good).is_ok());
    let with_params =
        json!({"jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": {"name": "x"}});
    assert!(validate_request(&with_params).is_ok());

    let cases = [
        json!([]),
        json!({"jsonrpc": "1.0", "id": 1, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 1}),
        json!({"jsonrpc": "2.0", "id": null, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 1, "method": ""}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "a\nb"}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "x", "params": "bad"}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "x", "extra": true}),
    ];
    for case in cases {
        assert!(
            matches!(validate_request(&case), Err(McpError::InvalidRequest)),
            "expected request refusal for {case}"
        );
    }
}

#[test]
fn response_envelope_validation_is_strict() {
    let request = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call"});
    let id: &Value = &request["id"];

    let ok = json!({"jsonrpc": "2.0", "id": 7, "result": {"tools": []}});
    assert_eq!(
        validate_response(&ok, id).expect("valid response"),
        &json!({"tools": []})
    );

    let wrong_id = json!({"jsonrpc": "2.0", "id": 8, "result": null});
    assert!(matches!(
        validate_response(&wrong_id, id),
        Err(McpError::IdMismatch)
    ));

    let remote =
        json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32601, "message": "SECRET_TOKEN"}});
    assert!(matches!(
        validate_response(&remote, id),
        Err(McpError::RemoteError(-32601))
    ));
    assert!(!format!("{:?}", validate_response(&remote, id)).contains("SECRET_TOKEN"));

    let bad = [
        json!(null),
        json!({"jsonrpc": "1.0", "id": 7, "result": 1}),
        json!({"jsonrpc": "2.0", "id": 7}),
        json!({"jsonrpc": "2.0", "id": 7, "result": 1, "error": {"code": 1}}),
        json!({"jsonrpc": "2.0", "id": 7, "result": 1, "extra": 2}),
        json!({"jsonrpc": "2.0", "id": 7, "error": {"message": "x"}}),
    ];
    for case in bad {
        assert!(
            matches!(validate_response(&case, id), Err(McpError::InvalidResponse)),
            "expected response refusal for {case}"
        );
    }
}

#[test]
fn config_validation_fails_closed() {
    let base = config();
    assert!(validate_config(&base).is_ok());

    let mut case = base.clone();
    case.timeout = Duration::ZERO;
    assert!(matches!(validate_config(&case), Err(McpError::Config)));

    let mut case = base.clone();
    case.max_output_bytes = 0;
    assert!(matches!(validate_config(&case), Err(McpError::Config)));

    let mut case = base.clone();
    case.max_output_bytes = MAX_CONFIG_OUTPUT_BYTES + 1;
    assert!(matches!(validate_config(&case), Err(McpError::Config)));

    let mut case = base.clone();
    case.allowed_command_prefixes.clear();
    assert!(matches!(validate_config(&case), Err(McpError::Config)));

    let mut case = base.clone();
    case.allowed_command_prefixes = vec!["python3;evil".to_string()];
    assert!(matches!(validate_config(&case), Err(McpError::Config)));

    let mut case = base.clone();
    case.allowed_urls.clear();
    assert!(matches!(validate_config(&case), Err(McpError::Config)));

    let mut case = base;
    case.allowed_urls = vec!["http://169.254.169.254/latest/meta-data".to_string()];
    assert!(matches!(validate_config(&case), Err(McpError::Config)));
}
