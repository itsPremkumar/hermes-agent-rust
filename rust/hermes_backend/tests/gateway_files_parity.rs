//! Byte-for-byte replay of the pure session-search / file-safety decision core
//! against the fixture recorded by `migration/gen_gateway_files_fixtures.py`
//! from the real Python sources (via ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never touches the filesystem,
//! a database, a socket, the clock, the environment, a credential or a real
//! upload. Every path/size/MIME value in a fact is an opaque placeholder.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_files::{
    CHAT_IMAGE_MAX_BYTES, CompletionVerdict, CursorVerdict, GatewayFilesFacts, INT_MAX,
    LINK_CHAIN_MAX_HOPS, MANAGED_FILE_MAX_BYTES, MAX_PAGE_ROWS, MimeVerdict, PathVerdict,
    QueryVerdict, SEARCH_MAX_LIMIT, StorageVerdict, decide,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_files.json");
    let text = fs::read_to_string(&path).expect("gateway_files fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-files-v1"));
    assert_eq!(cases(&doc).len(), 55);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no fs/db/socket/clock/env")
    );
    assert!(
        doc["source"]
            .as_array()
            .expect("source array")
            .iter()
            .any(|src| src.as_str().unwrap_or("").contains("query_safety.rs"))
    );
    assert_eq!(
        doc["constants"]["search_max_limit"].as_u64(),
        Some(SEARCH_MAX_LIMIT as u64)
    );
    assert_eq!(
        doc["constants"]["transcript_max_page_rows"].as_u64(),
        Some(MAX_PAGE_ROWS as u64)
    );
    assert_eq!(
        doc["constants"]["transcript_int_max"].as_u64(),
        Some(INT_MAX)
    );
    assert_eq!(
        doc["constants"]["link_chain_max_hops"].as_u64(),
        Some(LINK_CHAIN_MAX_HOPS as u64)
    );
    assert_eq!(
        doc["constants"]["managed_file_max_bytes"].as_u64(),
        Some(MANAGED_FILE_MAX_BYTES)
    );
    assert_eq!(
        doc["constants"]["chat_image_max_bytes"].as_u64(),
        Some(CHAT_IMAGE_MAX_BYTES)
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: GatewayFilesFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn unsafe_query_and_oversized_upload_fail_closed() {
    let doc = fixture();

    let nul = find_case(&doc, "nul_byte_query_refused")["expected"].clone();
    assert_eq!(nul["query"]["verdict"], "unsafe");
    assert_eq!(nul["query"]["sanitized"], "");
    assert_eq!(nul["query"]["route"], "empty");

    let empty = find_case(&doc, "empty_query_fails_closed")["expected"].clone();
    assert_eq!(empty["query"]["verdict"], "empty");

    let oversized = find_case(&doc, "upload_oversized_denied")["expected"].clone();
    assert_eq!(oversized["mime"]["verdict"], "oversized");
    let image = find_case(&doc, "upload_chat_image_oversized")["expected"].clone();
    assert_eq!(image["mime"]["verdict"], "oversized");
    let magic = find_case(&doc, "upload_chat_image_magic_mismatch")["expected"].clone();
    assert_eq!(magic["mime"]["verdict"], "magic_mismatch");
}

#[test]
fn traversal_symlink_and_foreign_profile_fail_closed() {
    let doc = fixture();

    let traversal = find_case(&doc, "path_traversal_denied")["expected"].clone();
    assert_eq!(traversal["path"]["verdict"], "traversal_denied");
    let absolute = find_case(&doc, "path_absolute_escape_denied")["expected"].clone();
    assert_eq!(absolute["path"]["verdict"], "absolute_escape_denied");
    let symlink = find_case(&doc, "path_symlink_escape_denied")["expected"].clone();
    assert_eq!(symlink["path"]["verdict"], "symlink_escape_denied");
    let chain = find_case(&doc, "path_link_chain_too_long")["expected"].clone();
    assert_eq!(chain["path"]["verdict"], "link_chain_too_long");
    let sensitive = find_case(&doc, "path_sensitive_denied")["expected"].clone();
    assert_eq!(sensitive["path"]["verdict"], "sensitive_denied");
    let foreign = find_case(&doc, "path_foreign_profile_denied")["expected"].clone();
    assert_eq!(foreign["path"]["verdict"], "foreign_profile_denied");
    let unscoped = find_case(&doc, "path_unscoped_denied")["expected"].clone();
    assert_eq!(unscoped["path"]["verdict"], "foreign_profile_denied");
}

#[test]
fn invalid_cursors_and_profile_leaks_are_recorded() {
    let doc = fixture();

    let invalid = find_case(&doc, "cursor_foreign_session_invalid")["expected"].clone();
    assert_eq!(invalid["cursor"]["verdict"], "invalid");
    assert_eq!(invalid["cursor"]["key"], json!([]));
    let short = find_case(&doc, "cursor_short_key_invalid")["expected"].clone();
    assert_eq!(short["cursor"]["verdict"], "invalid");
    let leak = find_case(&doc, "storage_launch_profile_leak")["expected"].clone();
    assert_eq!(leak["storage"]["verdict"], "launch_profile_leak");
    assert_eq!(leak["storage"]["key"], "");
    let cross = find_case(&doc, "storage_cross_profile_denied")["expected"].clone();
    assert_eq!(cross["storage"]["verdict"], "cross_profile");
    assert_eq!(cross["storage"]["key"], "");
}

#[test]
fn complete_path_routes_to_the_session_backend_for_non_local_terminals() {
    let doc = fixture();
    let ssh = find_case(&doc, "completion_ssh_uses_session_backend")["expected"].clone();
    assert_eq!(ssh["completion"]["verdict"], "session_backend");
    let docker = find_case(&doc, "completion_docker_uses_session_backend")["expected"].clone();
    assert_eq!(docker["completion"]["verdict"], "session_backend");
    let local = find_case(&doc, "completion_local_uses_gateway_host")["expected"].clone();
    assert_eq!(local["completion"]["verdict"], "gateway_host");
    // The session's terminal cwd is used verbatim, never the gateway host's
    // same-named tree.
    let from_session =
        find_case(&doc, "completion_remote_launch_cwd_from_session")["expected"].clone();
    assert_eq!(from_session["completion"]["verdict"], "session_backend");
    assert_eq!(from_session["completion"]["root"], "/workspace");
}

#[test]
fn direct_pure_rule_checks() {
    use hermes_backend::gateway_files::{
        CursorFacts, GatewayFilesFacts, PathFacts, SearchFacts, cursor_decision, path_decision,
        storage_decision,
    };

    // Sanitization is the reused hermes_core core; dangerous specials are
    // neutralized before any SQL is built by the host.
    let facts = GatewayFilesFacts {
        query: SearchFacts {
            raw: "TODO: fix \"chat-send\" P2.2".to_string(),
            ..SearchFacts::default()
        },
        ..GatewayFilesFacts::default()
    };
    let verdict = decide(&facts);
    assert_eq!(verdict.query.verdict, QueryVerdict::Safe);
    assert!(verdict.query.sanitized.contains("\"chat-send\""));

    // Ordering is deterministic: newest/oldest carry an explicit tie-break.
    let newest = decide(&GatewayFilesFacts {
        query: SearchFacts {
            sort: "newest".to_string(),
            ..SearchFacts::default()
        },
        ..GatewayFilesFacts::default()
    });
    assert_eq!(
        newest.search_plan.order_by,
        "ORDER BY m.timestamp DESC, rank"
    );

    // Page and upload caps are the typed constants, not magic numbers.
    assert_eq!(MAX_PAGE_ROWS, 500);
    assert_eq!(SEARCH_MAX_LIMIT, 100);

    // A cursor with a negative through id is structurally invalid.
    let bad = cursor_decision(&CursorFacts {
        payload: Some(vec![
            json!("t4"),
            json!("s-1"),
            Value::Null,
            json!("oldest"),
            json!([3, 4]),
            json!("seg"),
            json!(-1),
            json!([1, 2, 3]),
            json!(true),
        ]),
        ..CursorFacts::default()
    });
    assert_eq!(bad.verdict, CursorVerdict::Invalid);

    // A resolved path that escapes via a link is refused even when the
    // requested text is innocent.
    let linked = path_decision(&PathFacts {
        requested: "link.txt".to_string(),
        link_chain: vec!["/elsewhere/secret".to_string()],
        ..PathFacts::default()
    });
    assert_eq!(linked.verdict, PathVerdict::SymlinkEscapeDenied);

    let oversized = mime_decision_direct();
    assert_eq!(oversized.verdict, MimeVerdict::Oversized);

    let host = completion_direct();
    assert_eq!(host.verdict, CompletionVerdict::GatewayHost);

    let own = storage_decision(&hermes_backend::gateway_files::StorageFacts::default());
    assert_eq!(own.verdict, StorageVerdict::Own);
    assert_eq!(own.key, "alpha:settings");
}

fn mime_decision_direct() -> hermes_backend::gateway_files::MimeDecision {
    hermes_backend::gateway_files::mime_decision(&hermes_backend::gateway_files::UploadFacts {
        size_bytes: MANAGED_FILE_MAX_BYTES + 1,
        ..hermes_backend::gateway_files::UploadFacts::default()
    })
}

fn completion_direct() -> hermes_backend::gateway_files::CompletionDecision {
    hermes_backend::gateway_files::completion_decision(
        &hermes_backend::gateway_files::CompletionFacts::default(),
    )
}
