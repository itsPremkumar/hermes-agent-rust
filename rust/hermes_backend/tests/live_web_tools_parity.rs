//! Pure validation replay for `live_web_tools`. No fixture, no loopback server,
//! no socket and no subprocess: every test exercises a pure seam that the live
//! `fetch` / `search` paths call before and after I/O.
//!
//! E2E seam (host-owned, deliberately not simulated here): a host integration
//! test spins up its own HTTP endpoint and injects a `CommandSink` adapter that
//! bridges the synchronous sink to `WebExecutor::fetch` / `search` on a tokio
//! runtime, then asserts the `tools.rs` finalizer shapes for `web_extract`
//! (an array of `{url,title,content,error}`) and `web_search`
//! (`{success,data:{web:[{title,url,description}]}}`). Until that adapter exists,
//! `Registry::builtin` keeps failing closed for both tools.

use std::net::IpAddr;
use std::time::Duration;

use hermes_backend::live_web_tools::{
    ContentMode, MAX_REDIRECTS, MAX_SNIPPET_CHARS, WebError, WebExecutor, check_url_policy,
    content_type_allowed, decode_limited, parse_search_response, prepare_query, redact_url,
    result_url_allowed, take_within_cap,
};
use reqwest::Url;

fn public_ip() -> IpAddr {
    "93.184.216.34".parse().expect("public IP literal")
}

fn dns_for(host: &str) -> Vec<IpAddr> {
    match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => vec![public_ip()],
    }
}

#[test]
fn schemes_are_limited_to_http_and_https() {
    let public = [public_ip()];
    assert!(check_url_policy("https://example.com/a", false, &public).is_ok());
    assert!(check_url_policy("http://example.com", false, &public).is_ok());
    for bad in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ftp://example.com/x",
        "data:text/plain,hi",
    ] {
        let verdict = check_url_policy(bad, false, &[]);
        assert!(
            matches!(
                verdict,
                Err(WebError::Policy(_)) | Err(WebError::InvalidUrl(_))
            ),
            "{bad} must fail closed: {verdict:?}"
        );
    }
}

#[test]
fn credentials_in_url_are_rejected_before_any_socket() {
    let verdict = check_url_policy("https://user:secret@example.com/", false, &[public_ip()]);
    assert!(
        matches!(&verdict, Err(WebError::Policy(reason)) if reason == "secret_in_url"),
        "{verdict:?}"
    );
    let bare_user = check_url_policy("https://user@example.com/", false, &[public_ip()]);
    assert!(
        matches!(&bare_user, Err(WebError::Policy(_))),
        "{bare_user:?}"
    );
}

#[test]
fn private_hosts_fail_closed_unless_explicitly_allowed() {
    let private_literals = [
        "127.0.0.1",
        "10.0.0.5",
        "192.168.1.4",
        "172.16.9.9",
        "100.64.0.1",
    ];
    for host in private_literals {
        let raw = format!("http://{host}/");
        let denied = check_url_policy(&raw, false, &[]);
        assert!(
            matches!(&denied, Err(WebError::Policy(reason)) if reason == "private_network"),
            "{raw}: {denied:?}"
        );
        let facts = check_url_policy(&raw, true, &[]).expect("explicit opt-in allows private");
        assert!(facts.is_ip_literal, "{raw}");
        assert_eq!(facts.private_ips, vec![host.to_string()]);
    }
    for host in ["localhost", "foo.local", "bar.internal", "box.lan"] {
        let raw = format!("http://{host}/");
        let answers = dns_for(host);
        let denied = check_url_policy(&raw, false, &answers);
        assert!(
            matches!(&denied, Err(WebError::Policy(reason)) if reason == "private_network"),
            "{raw}: {denied:?}"
        );
        assert!(check_url_policy(&raw, true, &answers).is_ok(), "{raw}");
    }
}

#[test]
fn metadata_floor_cannot_be_overridden_by_allow_private() {
    for host in [
        "169.254.169.254",
        "169.254.170.2",
        "100.100.100.200",
        "metadata.goog",
        "metadata.google.internal",
    ] {
        let raw = format!("http://{host}/latest/meta-data");
        let answers = dns_for(host);
        for allow_private in [false, true] {
            let verdict = check_url_policy(&raw, allow_private, &answers);
            assert!(
                matches!(&verdict, Err(WebError::Policy(reason)) if reason == "metadata_endpoint"),
                "{raw} allow_private={allow_private}: {verdict:?}"
            );
        }
    }
}

#[test]
fn ipv6_loopback_and_link_local_are_private() {
    for host in ["::1", "fe80::1", "fd00::1"] {
        let raw = format!("http://[{host}]/");
        assert!(check_url_policy(&raw, false, &[]).is_err(), "{raw}");
        assert!(check_url_policy(&raw, true, &[]).is_ok(), "{raw}");
    }
}

#[test]
fn unverified_dns_and_ambiguous_authority_are_refused() {
    let unverified = check_url_policy("https://example.com/", false, &[]);
    assert!(
        matches!(&unverified, Err(WebError::Policy(reason)) if reason == "dns_unverified"),
        "{unverified:?}"
    );
    let trailing_dot = check_url_policy("http://example.com./", false, &[public_ip()]);
    assert!(
        matches!(&trailing_dot, Err(WebError::Policy(reason)) if reason == "ambiguous_authority"),
        "{trailing_dot:?}"
    );
}

#[test]
fn policy_facts_carry_no_secret_and_are_bounded() {
    let facts = check_url_policy("https://example.com/a?b=1", false, &[public_ip()])
        .expect("public page is allowed");
    assert_eq!(facts.scheme, "https");
    assert_eq!(facts.host, "example.com");
    assert!(!facts.is_ip_literal);
    assert!(facts.dns_ok);
    assert!(facts.private_ips.is_empty());
    assert!(facts.blocked_ips.is_empty());
    assert_eq!(facts.url, "https://example.com/a?b=1");
}

#[test]
fn redaction_removes_basic_auth_but_keeps_path_and_query() {
    let url = Url::parse("https://user:secret@example.com/p?q=1#f").expect("parse");
    let safe = redact_url(&url);
    assert_eq!(safe, "https://example.com/p?q=1#f");
    assert!(!safe.contains("secret"));
    assert!(!safe.contains('@'));
    let port = Url::parse("http://user:pw@example.com:8080/x").expect("parse");
    assert_eq!(redact_url(&port), "http://example.com:8080/x");
}

#[test]
fn byte_cap_is_enforced_across_chunks() {
    assert_eq!(take_within_cap(0, 100, 8), (8, true));
    assert_eq!(take_within_cap(3, 4, 10), (4, false));
    assert_eq!(take_within_cap(8, 1, 8), (0, true));
    assert_eq!(take_within_cap(0, 0, 8), (0, false));
    assert_eq!(take_within_cap(0, 5, 0), (0, true));
}

#[test]
fn truncated_decode_stays_within_budget() {
    let (text, cut) = decode_limited(b"hello world", 5);
    assert_eq!(text, "hello");
    assert!(cut);
    let (text, cut) = decode_limited(b"hello", 10);
    assert_eq!(text, "hello");
    assert!(!cut);
    let (text, cut) = decode_limited("éé".as_bytes(), 1);
    assert!(cut);
    assert_eq!(text.chars().count(), 1);
    let (text, cut) = decode_limited(b"abc", 0);
    assert_eq!(text, "");
    assert!(cut);
}

#[test]
fn content_type_gate_is_mode_specific() {
    assert!(content_type_allowed(
        Some("text/html; charset=utf-8"),
        ContentMode::Text
    ));
    assert!(content_type_allowed(
        Some("application/xhtml+xml"),
        ContentMode::Text
    ));
    assert!(content_type_allowed(
        Some("application/ld+json"),
        ContentMode::Json
    ));
    assert!(!content_type_allowed(None, ContentMode::Text));
    assert!(!content_type_allowed(
        Some("application/pdf"),
        ContentMode::Text
    ));
    assert!(!content_type_allowed(Some("image/png"), ContentMode::Text));
    assert!(!content_type_allowed(Some("text/html"), ContentMode::Json));
    assert!(!content_type_allowed(Some(""), ContentMode::Json));
}

#[test]
fn query_normalization_reuses_the_shared_cap() {
    assert!(prepare_query("   ").is_none());
    assert!(prepare_query("???!!!").is_none());
    assert_eq!(
        prepare_query("docker networking"),
        Some("docker networking".to_string())
    );
    let long = "a".repeat(3_000);
    let clean = prepare_query(&long).expect("long query is normalized");
    assert!(clean.len() <= 2_048, "{}", clean.len());
}

#[test]
fn search_payload_parsing_is_minimal_and_bounded() {
    let body = r#"{"results":[
        {"title":"First","url":"https://example.com/a","snippet":"one","extra":"ignored"},
        {"title":"Bad scheme","url":"javascript:alert(1)","snippet":"drop"},
        {"title":"Private","url":"http://127.0.0.1/","snippet":"drop"},
        {"title":"Second","url":"https://example.com/b","description":"fallback"}
    ]}"#;
    let results = parse_search_response(body, 10).expect("valid payload");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].title, "First");
    assert_eq!(results[0].snippet, "one");
    assert_eq!(results[1].snippet, "fallback");

    let bare = r#"[{"title":"Only","url":"http://example.com/x","snippet":"s"}]"#;
    assert_eq!(
        parse_search_response(bare, 10).expect("bare array").len(),
        1
    );
    assert!(
        parse_search_response(r#"{"other":[]}"#, 10)
            .expect("no results")
            .is_empty()
    );
    assert!(parse_search_response(body, 0).expect("zero cap").is_empty());
    assert!(parse_search_response("not json", 10).is_err());

    let long_snippet = format!(
        r#"{{"results":[{{"title":"T","url":"https://example.com/x","snippet":"{}"}}]}}"#,
        "z".repeat(MAX_SNIPPET_CHARS + 500)
    );
    let clipped = parse_search_response(&long_snippet, 10).expect("clipped");
    assert_eq!(clipped[0].snippet.chars().count(), MAX_SNIPPET_CHARS);
}

#[test]
fn search_result_urls_are_cheaply_filtered() {
    assert!(result_url_allowed("https://example.com/x"));
    assert!(result_url_allowed("http://example.com:8080/x?q=1"));
    assert!(!result_url_allowed("javascript:alert(1)"));
    assert!(!result_url_allowed("file:///etc/passwd"));
    assert!(!result_url_allowed("https://user:pass@example.com/"));
    assert!(!result_url_allowed(
        "http://169.254.169.254/latest/meta-data"
    ));
    assert!(!result_url_allowed("http://10.0.0.1/"));
    assert!(!result_url_allowed("not a url"));
}

#[test]
fn constructor_is_infallible_and_redirect_budget_is_pinned() {
    let _strict = WebExecutor::new(Duration::from_secs(10), 1_000_000, false);
    let _degenerate = WebExecutor::new(Duration::ZERO, 0, false);
    assert_eq!(MAX_REDIRECTS, 5);
}
