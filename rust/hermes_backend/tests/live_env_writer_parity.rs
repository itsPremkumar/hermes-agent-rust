// Pure policy tests for the live `.env` writer.
//
// Every assertion below calls only pure helpers (`key_is_allowed`, `value_is_allowed`,
// `secrets_path`, `redact_for_log`). Nothing opens a file, reads an environment variable,
// mints randomness, reads a clock or writes to `~/.hermes`; the injected home is a
// literal string used only to assert path shape. Real-file E2E (set/read back/unset,
// profile isolation, no-write-on-refusal) is a host-owned seam documented in
// `rust/hermes_backend/src/live_env_writer.rs`.

use std::path::PathBuf;

use hermes_backend::live_env_writer::{EnvWriter, key_is_allowed, value_is_allowed};

fn writer() -> EnvWriter {
    EnvWriter::new(PathBuf::from("unused-injected-home"), None)
}

#[test]
fn upper_snake_keys_are_allowed() {
    for key in [
        "OPENAI_API_KEY",
        "HERMES_TIMEZONE",
        "TERMINAL_SSH_HOST",
        "MY_NEW_KEY",
    ] {
        assert!(key_is_allowed(key), "{key} should route to .env");
    }
}

#[test]
fn invalid_keys_are_refused_before_io() {
    for key in [
        "",
        "lowercase_name",
        "display.skin",
        "BAD-KEY",
        "9LEADING",
        " KEY ",
        "KEY\n",
        "../ESCAPE",
    ] {
        assert!(!key_is_allowed(key), "{key:?} must be refused");
    }
}

#[test]
fn display_masks_are_refused_as_values() {
    for mask in [
        "sk-pro...WXYZ",
        "sk-pro…WXYZ",
        "****WXYZ",
        "***",
        "[redacted]",
    ] {
        assert!(!value_is_allowed(mask), "{mask} is a display mask");
    }
}

#[test]
fn real_values_are_allowed() {
    for value in ["sk-prod-real-key-1234", "${OPENAI_API_KEY}", "hello world"] {
        assert!(value_is_allowed(value), "{value} is a usable value");
    }
}

#[test]
fn newline_and_control_values_are_refused() {
    for value in ["line\nbreak", "line\rbreak", "a\tb", "nul\0byte"] {
        assert!(!value_is_allowed(value), "{value:?} carries a control char");
    }
    assert!(!value_is_allowed(""), "empty value must be refused");
}

#[test]
fn redaction_never_returns_a_value() {
    let secret = "sk-ant-OPAQUE12345";
    let rendered = writer().redact_for_log("OPENAI_API_KEY");
    assert_eq!(rendered, "OPENAI_API_KEY=<redacted>");
    assert!(!rendered.contains(secret));
    // A caller must pass a key name, never a value. Even if it does, the invalid-key
    // branch collapses to a constant with no echo of the input.
    let bad = writer().redact_for_log(secret);
    assert_eq!(bad, "<redacted:invalid-key>");
    assert!(!bad.contains(secret));
}

#[test]
fn profile_path_is_scoped_without_io() {
    let home = PathBuf::from("injected-home");
    let default_writer = EnvWriter::new(home.clone(), None);
    assert_eq!(default_writer.secrets_path().unwrap(), home.join(".env"));
    let explicit_default = EnvWriter::new(home.clone(), Some("default".to_string()));
    assert_eq!(explicit_default.secrets_path().unwrap(), home.join(".env"));

    let named = EnvWriter::new(home.clone(), Some("work".to_string()));
    assert_eq!(
        named.secrets_path().unwrap(),
        home.join("profiles").join("work").join(".env")
    );

    for bad in ["../escape", "work/other", "Work", "work\n", ""] {
        let traversal = EnvWriter::new(home.clone(), Some(bad.to_string()));
        assert!(traversal.secrets_path().is_err(), "{bad:?} must be refused");
    }
}
