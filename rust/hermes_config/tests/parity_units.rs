//! Unit tests for the F1.3/F1.4 config mechanisms: scanner data (cross-checked
//! against yaml-rust2 as an independent parser), the comment-preserving
//! merge, and the .env tokenizer/ladder. The binding parity gate against the
//! Python implementation lives in `migration/test_config_parity.py`.

use std::collections::BTreeMap;

use hermes_config::env_file::{
    env_line_defines_key, parse_dotenv_assignments, parse_env_text, quote_env_value, save_env_value,
};
use hermes_config::secrets::{expand_env_refs, resolve_assignments, resolve_env_ladder};
use hermes_config::yaml_doc::YValue;
use hermes_config::yaml_edit::{merge_roundtrip_text, render_document};
use hermes_config::yaml_scan::scan;
use serde_json::json;

// ---------------------------------------------------------------------------
// Scanner data, cross-checked against yaml-rust2
// ---------------------------------------------------------------------------

fn to_yvalue(y: yaml_rust2::Yaml) -> Option<YValue> {
    use yaml_rust2::Yaml;
    Some(match y {
        Yaml::Real(s) => YValue::Float(s.parse().ok()?),
        Yaml::Integer(i) => YValue::Int(i),
        Yaml::String(s) => YValue::Str(s),
        Yaml::Boolean(b) => YValue::Bool(b),
        Yaml::Array(items) => YValue::Seq(
            items
                .into_iter()
                .map(to_yvalue)
                .collect::<Option<Vec<_>>>()?,
        ),
        Yaml::Hash(map) => {
            let mut entries = Vec::new();
            for (k, v) in map {
                let Yaml::String(key) = k else { return None };
                entries.push((key, to_yvalue(v)?));
            }
            YValue::Map(entries)
        }
        Yaml::Null => YValue::Null,
        _ => return None,
    })
}

fn assert_same_data_as_yaml_rust2(text: &str) {
    let mine = scan(text)
        .unwrap_or_else(|e| panic!("scan failed for {text:?}: {e}"))
        .data;
    let docs = yaml_rust2::YamlLoader::load_from_str(text).expect("yaml-rust2 load");
    assert_eq!(docs.len(), 1, "single document expected");
    let theirs = to_yvalue(docs[0].clone())
        .unwrap_or_else(|| panic!("yaml-rust2 produced a non-string-keyed doc for {text:?}"));
    assert_eq!(
        format!("{mine}"),
        format!("{theirs}"),
        "data mismatch for {text:?}"
    );
}

#[test]
fn scanner_matches_yaml_rust2_on_block_docs() {
    for text in [
        "_config_version: 53\nmodel:\n  default: \"anthropic/claude\"\n  provider: auto\n",
        "a: 1\nb: two\nc: [1, 2, 3]\nd: {x: 1, y: two}\n",
        "toolsets:\n  - core\n  - terminal\n",
        "same_indent_seq:\n- one\n- two\n",
        "providers:\n  - name: x\n    base_url: https://h\n  - name: zed\n    base_url: https://g\n",
        "quoted: 'single ''q''' \ndq: \"with \\\"escape\\\"\"\n",
        "flag_on: true\nflag_off: 'off'\nneg: -5\nhex: 0x10\nfloat: 1.5\n",
        "empty:\nnullish: ~\n",
        "block: |\n  line one\n  line two\n",
        "block_strip: |-\n  a\n  b\n",
        "folded: >\n  one\n  two\n",
        "---\na: 1\n",
        "unicode: \"héllo ✓\"\n",
    ] {
        assert_same_data_as_yaml_rust2(text);
    }
}

#[test]
fn scanner_preserves_spans_around_comments() {
    let text = "a: 1  # keep me\nb:\n  # attached above\n  c: 2\n";
    let root = scan(text).unwrap();
    let hermes_config::yaml_scan::NodeKind::Map { entries } = &root.kind else {
        panic!("root map expected");
    };
    assert_eq!(entries[0].key, "a");
    let (cs, ce) = entries[0].inline_comment.expect("inline comment");
    // The comment range includes the gap between value and `#`.
    assert_eq!(&text[cs..ce], "# keep me");
    assert_eq!(entries[1].key, "b");
    let inner = &entries[1].value;
    let hermes_config::yaml_scan::NodeKind::Map {
        entries: inner_entries,
    } = &inner.kind
    else {
        panic!("nested map expected");
    };
    let attached = &text[inner_entries[0].comment_start..inner_entries[0].line_start];
    assert!(
        attached.contains("# attached above"),
        "attached block: {attached:?}"
    );
}

#[test]
fn scanner_rejects_exotic_features() {
    for text in [
        "a: &anchor 1\n",
        "a: *anchor\n",
        "a: !!str 1\n",
        "a: 1\n---\nb: 2\n",
        "\ta: 1\n",
    ] {
        assert!(scan(text).is_err(), "expected rejection for {text:?}");
    }
}

#[test]
fn scanner_rejects_duplicate_keys() {
    assert!(scan("a: 1\na: 2\n").is_err());
}

#[test]
fn yaml11_bool_words_resolve_like_ruamel_pinned_1_1() {
    // hermes pins ruamel to YAML 1.1 (tests/test_hermes_yaml.py:12-18):
    // yes/no/on/off AND single-letter y/n are booleans; yaml-rust2 does not
    // treat y/n as bools, so these are asserted directly against the
    // Python-pinned semantics rather than through the yaml-rust2 cross-check.
    for (word, expected) in [
        ("y", true),
        ("Y", true),
        ("yes", true),
        ("on", true),
        ("Off", false),
        ("n", false),
    ] {
        match hermes_config::yaml_doc::resolve_plain_scalar(word) {
            hermes_config::yaml_doc::YValue::Bool(b) => assert_eq!(b, expected, "{word}"),
            other => panic!("{word} resolved to {other:?}"),
        }
    }
    // Quoted stays a string; YAML 1.1 int underscores resolve like PyYAML.
    assert_eq!(
        hermes_config::yaml_doc::resolve_plain_scalar("ignored"),
        hermes_config::yaml_doc::YValue::Str("ignored".into())
    );
    assert_eq!(
        hermes_config::yaml_doc::resolve_plain_scalar("1_000"),
        hermes_config::yaml_doc::YValue::Int(1000)
    );
}

#[test]
fn render_matches_ruamel_emitter_conventions() {
    // Empirically established against hermes' roundtrip_yaml (see the F1.3
    // parity suite for the live differential gate).
    let render = |v: &serde_json::Value| {
        render_document(&hermes_config::yaml_doc::YValue::from_json(v).unwrap()).unwrap()
    };
    assert_eq!(
        render(&json!({"a": [null, "x"], "b": {"k": null}})),
        "a:\n  - \n  - x\nb:\n  k:\n"
    );
    assert_eq!(
        render(
            &json!({"t": "off", "u": "~", "v": 1e30, "w": 1e-5, "x": 0.1, "ynot": -0.0, "z": true})
        ),
        // Values pass through `_rt_value`: ambiguous words render
        // double-quoted; keys use the emitter's best style (single quotes).
        "t: \"off\"\nu: \"~\"\nv: 1e+30\nw: 1e-05\nx: 0.1\nynot: -0.0\nz: true\n"
    );
    assert_eq!(render(&json!({"off": 1})), "'off': 1\n");
}

// ---------------------------------------------------------------------------
// Comment-preserving merge
// ---------------------------------------------------------------------------

const BASE: &str = "_config_version: 53\n# user banner\ndatabase:\n  journal_mode: \"wal\"  # wal note\n  other: 1\nmodel:\n  default: \"gpt-4o\"\n  base_url: \"https://api.example.com/v1\"\ntoolsets:\n  - core\n  - terminal\n";

#[test]
fn merge_untouched_bytes_are_identical() {
    let new_state = json!({"_config_version": 53, "database": {"journal_mode": "wal", "other": 1}, "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"}, "toolsets": ["core", "terminal"]});
    let out = merge_roundtrip_text(BASE, &new_state).unwrap();
    assert_eq!(out, BASE, "unchanged document must be byte-identical");
}

#[test]
fn merge_changed_scalar_keeps_inline_comment() {
    let new_state = json!({"_config_version": 53, "database": {"journal_mode": "delete", "other": 1}, "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"}, "toolsets": ["core", "terminal"]});
    let out = merge_roundtrip_text(BASE, &new_state).unwrap();
    // The old value was double-quoted → the replacement inherits the style;
    // the comment keeps its column when it fits, else one space.
    assert!(
        out.contains("journal_mode: \"delete\" # wal note"),
        "got: {out}"
    );
    assert!(out.contains("# user banner"));
}

#[test]
fn merge_appends_and_deletes_keys() {
    let new_state = json!({"_config_version": 53, "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"}, "toolsets": ["core"], "newkey": "off"});
    let out = merge_roundtrip_text(BASE, &new_state).unwrap();
    // `database` was omitted from new_state entirely → delete-by-omission.
    assert!(
        !out.contains("database:"),
        "omitted subtrees are deleted: {out}"
    );
    assert!(!out.contains("journal_mode"));
    assert!(
        out.contains("newkey: \"off\""),
        "ambiguous words quoted like ruamel: {out}"
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        *lines.last().expect("non-empty"),
        "newkey: \"off\"",
        "new keys appended last"
    );
    assert!(out.contains("# user banner"), "unrelated comments survive");
}

#[test]
fn merge_bool_vs_int_is_a_change() {
    let doc = "a: 1\n";
    let out = merge_roundtrip_text(doc, &json!({"a": true})).unwrap();
    assert_eq!(out, "a: true\n");
    let out = merge_roundtrip_text(doc, &json!({"a": 1})).unwrap();
    assert_eq!(out, "a: 1\n", "unchanged stays byte-identical");
}

#[test]
fn merge_list_element_merge_preserves_siblings() {
    let doc = "items:\n  - name: a\n    note: keep  # note\n  - name: b\n";
    let new_state =
        json!({"items": [{"name": "a2", "note": "keep"}, {"name": "b"}, {"name": "c"}]});
    let out = merge_roundtrip_text(doc, &new_state).unwrap();
    assert!(out.contains("- name: a2"), "{out}");
    assert!(
        out.contains("note: keep  # note"),
        "sibling comments survive: {out}"
    );
    assert!(out.contains("- name: c"));
}

#[test]
fn merge_block_scalar_replacement() {
    let doc = "a: |\n  one\n  two\nb: 2\n";
    // Block style is inherited for string replacements (ruamel behavior).
    let out = merge_roundtrip_text(doc, &json!({"a": "three", "b": 2})).unwrap();
    assert_eq!(out, "a: |-\n  three\nb: 2\n", "{out:?}");
    // "one\ntwo" (no trailing newline) differs from the clip-chomped block
    // ("one\ntwo\n") → replaced in the inherited block style with strip
    // chomping.
    let out = merge_roundtrip_text(doc, &json!({"a": "one\ntwo", "b": 2})).unwrap();
    assert_eq!(out, "a: |-\n  one\n  two\nb: 2\n", "{out:?}");
    let out = merge_roundtrip_text(doc, &json!({"a": "one\ntwo\n", "b": 2})).unwrap();
    assert_eq!(
        out, doc,
        "equal block scalar (with trailing newline) keeps bytes: {out:?}"
    );
}

#[test]
fn create_renders_and_attaches_boilerplate() {
    let out = render_document(
        &hermes_config::yaml_doc::YValue::from_json(
            &json!({"model": {"default": "x"}, "toolsets": ["core"]}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(out, "model:\n  default: x\ntoolsets:\n  - core\n");
}

#[test]
fn merge_refuses_non_mapping_root() {
    assert!(merge_roundtrip_text("- a\n- b\n", &json!({"x": 1})).is_err());
    assert!(merge_roundtrip_text("", &json!([1])).is_err());
}

// ---------------------------------------------------------------------------
// .env tokenizer / dotenv loader parser / ladder
// ---------------------------------------------------------------------------

#[test]
fn canonical_reader_matches_secret_scope_semantics() {
    let text = "# comment\nexport A=1\nB = spaced\nC='single # kept'\nD=\"dq # kept\"\nE=v # drop\nF=v#nospace\nG=\n\nH = \"esc\\\"aped\"\n";
    let got: BTreeMap<String, String> = parse_env_text(text).into_iter().collect();
    assert_eq!(got.get("A").expect("A"), "1");
    assert_eq!(got.get("B").expect("B"), "spaced");
    assert_eq!(got.get("C").expect("C"), "single # kept");
    assert_eq!(got.get("D").expect("D"), "dq # kept");
    assert_eq!(got.get("E").expect("E"), "v");
    assert_eq!(got.get("F").expect("F"), "v#nospace");
    assert_eq!(got.get("G").expect("G"), "");
    assert_eq!(got.get("H").expect("H"), "esc\"aped");
}

#[test]
fn dotenv_parser_matches_python_dotenv_semantics() {
    let text =
        "export K1=v1\nK2 = v2 # comment\nK3='a'\nb\nK5=\"multi\nline\"\nK6=a\\nb\nK7= # c\n";
    let got = parse_dotenv_assignments(text);
    let find = |k: &str| {
        got.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("{k} missing: {got:?}"))
    };
    assert_eq!(find("K1").expect("K1"), "v1");
    assert_eq!(find("K2").expect("K2"), "v2");
    assert_eq!(find("K3").expect("K3"), "a");
    assert!(
        find("K5").expect("K5").contains('\n'),
        "quoted value spans lines: {:?}",
        find("K5")
    );
    assert_eq!(
        find("K6").expect("K6"),
        "a\\nb",
        "backslash-n stays literal unquoted"
    );
    assert_eq!(find("K7").expect("K7"), "", "`KEY= # c` is an empty value");
    // Bare key lines yield (key, None) bindings like python-dotenv.
    let bare = got.iter().find(|(k, _)| k == "b").map(|(_, v)| v.clone());
    assert_eq!(
        bare,
        Some(None),
        "bare key binding has a None value: {got:?}"
    );
}

#[test]
fn interpolation_and_ladder() {
    let mut lookup: BTreeMap<String, Option<String>> = BTreeMap::new();
    lookup.insert("A".to_string(), Some("1".to_string()));
    lookup.insert("EMPTY".to_string(), Some(String::new()));
    assert_eq!(expand_env_refs("x${A}y", &lookup), "x1y");
    assert_eq!(expand_env_refs("${MISSING:-d}", &lookup), "d");
    assert_eq!(expand_env_refs("${MISSING}", &lookup), "");
    assert_eq!(
        expand_env_refs("${EMPTY:-d}", &lookup),
        "",
        "present-empty wins over default"
    );

    let mut base = BTreeMap::new();
    base.insert("SHELL_ONLY".to_string(), "s".to_string());
    base.insert("STALE".to_string(), "shell".to_string());
    let home = Some("STALE=home\nINTERPED=${SHELL_ONLY}\nBARE\n".to_string());
    let managed = Some("STALE=managed\nFROM_HOME=managed\n".to_string());
    let out = resolve_env_ladder(&base, home, None, None, false, managed);
    // override=True: home beats shell; managed beats home for its keys
    assert_eq!(out.get("STALE").expect("STALE"), "managed");
    assert_eq!(
        out.get("INTERPED").expect("INTERPED"),
        "s",
        "interp against baseline env"
    );
    assert_eq!(out.get("FROM_HOME").expect("FROM_HOME"), "managed");
    assert!(!out.contains_key("BARE"), "bare keys are not published");
    let _ = resolve_assignments; // referenced for API completeness
}

#[test]
fn writer_replaces_export_and_spaced_lines() {
    let dir = std::env::temp_dir().join(format!("hermes-env-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(".env");
    std::fs::write(&path, "export KEY=old\nOTHER=keep\nKEY = spaced\n").unwrap();
    save_env_value(&path, "KEY", "new # value").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    // Only the FIRST line defining KEY is replaced (Python parity); a later
    // duplicate `KEY = spaced` line survives exactly as in Python.
    assert_eq!(
        lines,
        vec!["KEY=\"new # value\"", "OTHER=keep", "KEY = spaced"],
        "{text:?}"
    );
    assert!(env_line_defines_key("export KEY=1", "KEY", false));
    assert!(env_line_defines_key("KEY = 1", "KEY", false));
    assert!(!env_line_defines_key("KEYX=1", "KEY", false));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn quote_env_value_rules() {
    assert_eq!(quote_env_value("plain"), "plain");
    assert_eq!(quote_env_value(""), "");
    assert_eq!(quote_env_value("with space"), "\"with space\"");
    assert_eq!(quote_env_value("with#hash"), "\"with#hash\"");
    assert_eq!(quote_env_value("q\"uote"), "\"q\\\"uote\"");
}
