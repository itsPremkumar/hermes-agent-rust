//! PyO3 bridge: exposes the pure `hermes_core` functions to the Python backend.
//!
//! Direction A of the migration plan: Rust is a Python extension module built by
//! maturin; Python still owns the `hermes` entry point. The importable module is
//! named `hermes_rs`.

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::collections::HashMap;

use hermes_core::tool_search::{self, CatalogEntry, Searcher};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

/// Port of `tools.tool_search_catalog._tokenize`.
#[pyfunction]
fn tokenize(text: &str) -> Vec<String> {
    tool_search::tokenize(text)
}

/// Port of `tools.tool_search.estimate_tokens_from_schemas`.
/// Accepts a JSON array of tool-def objects to keep the FFI boundary simple and
/// strongly typed (no arbitrary PyObject conversion).
#[pyfunction]
fn estimate_tokens_from_json(tool_defs_json: &str) -> PyResult<usize> {
    Ok(hermes_core::estimate_tokens_from_json(tool_defs_json))
}

/// Port of `tools.tool_search.listing_token_budget`.
#[pyfunction]
fn listing_token_budget(
    listing_max_tokens: usize,
    threshold_pct: f64,
    context_length: Option<usize>,
) -> usize {
    hermes_core::listing_token_budget(listing_max_tokens, threshold_pct, context_length)
}

/// Port of `tools.tool_search.should_activate`.
#[pyfunction]
fn should_activate(enabled: &str, deferrable_tokens: usize, connections_granted: bool) -> bool {
    hermes_core::should_activate(enabled, deferrable_tokens, connections_granted)
}

/// Coarse-grained BM25 search. `catalog` is a list of `(name, pre_tokenized_tokens)`.
/// Returns the indices of the top-`limit` admitted entries, in rank order.
#[pyfunction]
fn search(catalog: Vec<(String, Vec<String>)>, query: &str, limit: usize) -> Vec<usize> {
    let entries: Vec<CatalogEntry> = catalog
        .into_iter()
        .map(|(name, tokens)| CatalogEntry { name, tokens })
        .collect();
    tool_search::search(&entries, query, limit)
}

/// Exposes BM25 scoring for the dual-run parity harness.
#[pyfunction]
#[allow(clippy::too_many_arguments)]
fn bm25_score(
    query_tokens: Vec<String>,
    doc_tokens: Vec<String>,
    doc_lengths: Vec<usize>,
    avg_dl: f64,
    doc_freq: HashMap<String, usize>,
    n_docs: usize,
    k1: f64,
    b: f64,
) -> PyResult<f64> {
    let stats = tool_search::CorpusStats {
        doc_lengths,
        avg_dl,
        doc_freq,
        n_docs,
    };
    if stats.doc_lengths.len() != stats.n_docs {
        return Err(PyValueError::new_err("doc_lengths.len() must equal n_docs"));
    }
    Ok(tool_search::bm25_score(
        &query_tokens,
        &doc_tokens,
        &stats,
        k1,
        b,
    ))
}

// ---- Compression helpers (Wave 3.3) --------------------------------------

#[pyfunction]
fn is_summary_refusal(content: &str) -> bool {
    hermes_core::is_summary_refusal(content)
}

#[pyfunction]
fn short_error_text(text: &str, fallback: &str, limit: usize) -> String {
    hermes_core::short_error_text(text, fallback, limit)
}

#[pyfunction]
fn skill_pruned_marker(skill_name: &str) -> String {
    hermes_core::skill_pruned_marker(skill_name)
}

#[pyfunction]
fn extract_pruned_skill_names(text: &str) -> Vec<String> {
    hermes_core::extract_pruned_skill_names(text)
}

#[pyfunction]
fn dedupe_append(items: Vec<String>, value: &str, limit: usize) -> Vec<String> {
    hermes_core::dedupe_append(items, value, limit)
}

#[pyfunction]
fn bullets(items: Vec<String>, limit: usize) -> String {
    hermes_core::bullets(&items, limit)
}

#[pyfunction]
fn serialized_length_for_budget_json(value_json: &str) -> PyResult<usize> {
    let v: serde_json::Value =
        serde_json::from_str(value_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(hermes_core::serialized_length_for_budget(&v))
}

#[pyfunction]
fn reasoning_details_text_chars_json(value_json: &str) -> PyResult<usize> {
    let v: serde_json::Value =
        serde_json::from_str(value_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(hermes_core::reasoning_details_text_chars(&v))
}

#[pyfunction]
fn failure_suffix(reason: &str, label: &str) -> String {
    hermes_core::failure_suffix(reason, label)
}

#[pyfunction]
fn payload_failure_suffix_json(payload_json: &str) -> PyResult<String> {
    let v: serde_json::Value =
        serde_json::from_str(payload_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(hermes_core::payload_failure_suffix(&v))
}

#[pyfunction]
fn result_failure_suffix(content: &str) -> String {
    hermes_core::result_failure_suffix(content)
}

#[pyfunction]
fn synthetic_user_row(content: &str) -> bool {
    hermes_core::synthetic_user_row(content)
}

#[pyfunction]
fn last_index_with_role_json(messages_json: &str, role: &str) -> PyResult<i64> {
    let v: Vec<serde_json::Value> =
        serde_json::from_str(messages_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(hermes_core::last_index_with_role(&v, role))
}

#[pyfunction]
fn last_assistant_index_json(messages_json: &str) -> PyResult<i64> {
    let v: Vec<serde_json::Value> =
        serde_json::from_str(messages_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(hermes_core::last_assistant_index(&v))
}

// ---- Query-safety helpers (Wave 3.2) -------------------------------------

#[pyfunction]
fn is_cjk(cp: u32) -> bool {
    hermes_core::is_cjk(cp)
}

#[pyfunction]
fn contains_cjk(text: &str) -> bool {
    hermes_core::contains_cjk(text)
}

#[pyfunction]
fn count_cjk(text: &str) -> usize {
    hermes_core::count_cjk(text)
}

#[pyfunction]
fn non_operator_tokens(raw_query: &str) -> Vec<String> {
    hermes_core::non_operator_tokens(raw_query)
}

#[pyfunction]
fn quote_fts_tokens(raw_query: &str) -> String {
    hermes_core::quote_fts_tokens(raw_query)
}

#[pyfunction]
fn escape_like(text: &str) -> String {
    hermes_core::escape_like(text)
}

#[pyfunction]
fn like_params(term: &str) -> Vec<String> {
    hermes_core::like_params(term)
}

#[pyfunction]
fn strip_cjk_wildcards(raw_query: &str) -> String {
    hermes_core::strip_cjk_wildcards(raw_query)
}

#[pyfunction]
fn sanitize_fts5_query(query: &str) -> String {
    hermes_core::sanitize_fts5_query(query)
}

#[pyfunction]
fn or_relaxed_query(query: &str) -> Option<String> {
    hermes_core::or_relaxed_query(query)
}

#[pyfunction]
fn trigram_eligible_tokens(query: &str) -> bool {
    hermes_core::trigram_eligible_tokens(query)
}

#[pyfunction]
fn has_short_cjk_token(raw_query: &str) -> bool {
    hermes_core::has_short_cjk_token(raw_query)
}

#[pyfunction]
fn compile_like_boolean_query(query: &str) -> (String, Vec<String>, Option<String>) {
    let q = hermes_core::compile_like_boolean_query(query);
    (q.where_sql, q.params, q.snippet_term)
}

#[pyfunction]
fn search_message_fields(fields: Vec<String>) -> PyResult<Vec<String>> {
    hermes_core::search_message_fields(&fields).map_err(PyValueError::new_err)
}

/// Persistent, pre-indexed searcher. Build once, query many times: this is the
/// low-overhead FFI shape that avoids marshalling the whole catalog per call.
#[pyclass]
struct PySearcher {
    inner: Searcher,
}

#[pymethods]
impl PySearcher {
    #[new]
    fn new(catalog: Vec<(String, Vec<String>)>) -> Self {
        let entries: Vec<CatalogEntry> = catalog
            .into_iter()
            .map(|(name, tokens)| CatalogEntry { name, tokens })
            .collect();
        Self {
            inner: Searcher::new(entries),
        }
    }

    fn search(&self, query: &str, limit: usize) -> Vec<usize> {
        self.inner.search(query, limit)
    }

    fn search_names(&self, query: &str, limit: usize) -> Vec<String> {
        self.inner
            .search(query, limit)
            .into_iter()
            .map(|idx| self.inner.catalog[idx].name.clone())
            .collect()
    }

    fn __len__(&self) -> usize {
        self.inner.catalog.len()
    }
}

// ---- Config / secrets (F1.3/F1.4) ------------------------------------------

/// Port of `hermes_config.yaml_edit.merge_roundtrip_text` — the Rust
/// equivalent of `atomic_roundtrip_yaml_save`'s merge step. Raises
/// ValueError where Python's writer refuses (unsupported YAML, parse
/// errors, non-mapping roots, failed verification).
#[pyfunction]
fn config_yaml_merge(existing_text: &str, new_state_json: &str) -> PyResult<String> {
    let new_state: serde_json::Value =
        serde_json::from_str(new_state_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    hermes_config::yaml_edit::merge_roundtrip_text(existing_text, &new_state)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// Fresh render of a whole document (the create-file path).
#[pyfunction]
fn config_yaml_render(new_state_json: &str) -> PyResult<String> {
    let new_state: serde_json::Value =
        serde_json::from_str(new_state_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let value = hermes_config::yaml_doc::YValue::from_json(&new_state)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    hermes_config::yaml_edit::render_document(&value)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// Port of `_omitted_config_paths`: existing mapping paths absent from the
/// new state (the `atomic_config_write` omission guard).
#[pyfunction]
fn config_find_omitted(existing_json: &str, new_state_json: &str) -> PyResult<Vec<String>> {
    let existing: serde_json::Value =
        serde_json::from_str(existing_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let new_state: serde_json::Value =
        serde_json::from_str(new_state_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(hermes_config::yaml_edit::find_omitted_paths(
        &existing, &new_state,
    ))
}

/// Port of the canonical `.env` tokenizer (`agent/secret_scope.load_env_file`).
/// Returns a JSON object mapping key → value in first-appearance order.
#[pyfunction]
fn env_parse_text(text: &str) -> String {
    let entries = hermes_config::env_file::parse_env_text(text);
    let mut map = serde_json::Map::new();
    for (k, v) in entries {
        map.insert(k, serde_json::Value::String(v));
    }
    serde_json::Value::Object(map).to_string()
}

/// Port of the python-dotenv loader parser. JSON array of `[key, value|null]`
/// pairs in file order (bare keys have a null value).
#[pyfunction]
fn env_parse_dotenv(text: &str) -> Vec<(String, Option<String>)> {
    hermes_config::env_file::parse_dotenv_assignments(text)
}

/// Port of `_bootstrap_env` — the layered secrets ladder over an explicit
/// baseline. Inputs/outputs are JSON objects.
#[pyfunction]
fn env_resolve_ladder(
    baseline_json: &str,
    home_env: Option<&str>,
    op_env: Option<&str>,
    project_env: Option<&str>,
    user_env_exists: bool,
    managed_env: Option<&str>,
) -> PyResult<String> {
    let baseline: std::collections::BTreeMap<String, String> =
        serde_json::from_str(baseline_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let out = hermes_config::secrets::resolve_env_ladder(
        &baseline,
        home_env.map(str::to_string),
        op_env.map(str::to_string),
        project_env.map(str::to_string),
        user_env_exists,
        managed_env.map(str::to_string),
    );
    let mut map = serde_json::Map::new();
    for (k, v) in out {
        map.insert(k, serde_json::Value::String(v));
    }
    Ok(serde_json::Value::Object(map).to_string())
}

/// Port of `_quote_env_value`.
#[pyfunction]
fn env_quote_value(value: &str) -> String {
    hermes_config::env_file::quote_env_value(value)
}

/// Port of `save_env_value` (file writer; no process-env publish).
#[pyfunction]
fn env_save_value(path: &str, key: &str, value: &str) -> PyResult<()> {
    hermes_config::env_file::save_env_value(std::path::Path::new(path), key, value)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// Port of `remove_env_value`.
#[pyfunction]
fn env_remove_value(path: &str, key: &str) -> PyResult<()> {
    hermes_config::env_file::remove_env_value(std::path::Path::new(path), key)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// The full file-level save primitive: create/merge/verify/atomic-replace,
/// mirroring `atomic_roundtrip_yaml_save` (boilerplate only on create).
#[pyfunction]
fn config_yaml_save(
    path: &str,
    new_state_json: &str,
    extra_on_create: Option<&str>,
) -> PyResult<()> {
    let new_state: serde_json::Value =
        serde_json::from_str(new_state_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    hermes_config::yaml_edit::atomic_roundtrip_yaml_save(
        std::path::Path::new(path),
        &new_state,
        extra_on_create,
    )
    .map_err(|e| PyValueError::new_err(e.to_string()))
}

// ---- Persistence parity bridge (F2) ----------------------------------------
// All write paths run on temp/copy databases owned by the caller.

#[pyfunction]
fn persistence_open_and_dump(path: &str) -> PyResult<String> {
    hermes_persistence::bridge::open_and_dump(std::path::Path::new(path))
        .map(|v| v.to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_raw_sql(path: &str, script: &str) -> PyResult<()> {
    hermes_persistence::bridge::raw_sql(std::path::Path::new(path), script)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_read_sql(path: &str, sql: &str) -> PyResult<String> {
    hermes_persistence::bridge::read_sql(std::path::Path::new(path), sql)
        .map(|v| v.to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_create_session(path: &str, session_json: &str) -> PyResult<()> {
    hermes_persistence::bridge::create_session(std::path::Path::new(path), session_json)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_append_message(path: &str, message_json: &str) -> PyResult<i64> {
    hermes_persistence::bridge::append_message(std::path::Path::new(path), message_json)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_end_session(
    path: &str,
    session_id: &str,
    end_reason: &str,
    ended_at: Option<f64>,
) -> PyResult<()> {
    hermes_persistence::bridge::end_session(
        std::path::Path::new(path),
        session_id,
        end_reason,
        ended_at,
    )
    .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_backup(path: &str, dest: &str) -> PyResult<()> {
    hermes_persistence::bridge::backup(std::path::Path::new(path), std::path::Path::new(dest))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_preflight_backup(path: &str) -> PyResult<String> {
    hermes_persistence::bridge::preflight_backup(std::path::Path::new(path))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_restore(path: &str, snapshot: &str) -> PyResult<()> {
    hermes_persistence::bridge::restore(std::path::Path::new(path), std::path::Path::new(snapshot))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_export_all(path: &str, source: Option<&str>) -> PyResult<String> {
    hermes_persistence::portability::export_all(std::path::Path::new(path), source)
        .map(|v| v.to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_import_sessions(path: &str, payload_json: &str) -> PyResult<String> {
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    hermes_persistence::portability::import_sessions(std::path::Path::new(path), &payload)
        .map(|v| v.to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_prune_sessions(
    path: &str,
    older_than_days: f64,
    source: Option<&str>,
) -> PyResult<String> {
    let holder = hermes_persistence::Holder::open(std::path::Path::new(path))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    holder
        .write_default(|conn| {
            hermes_persistence::retention::prune_sessions(conn, older_than_days, source)
        })
        .map(|ids| serde_json::json!(ids).to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_prune_ghost_sessions(path: &str) -> PyResult<String> {
    let holder = hermes_persistence::Holder::open(std::path::Path::new(path))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    holder
        .write_default(hermes_persistence::retention::prune_empty_ghost_sessions)
        .map(|ids| serde_json::json!(ids).to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_sweep_orphans(
    path: &str,
    max_idle_seconds: f64,
    sources_json: &str,
) -> PyResult<String> {
    let sources: Vec<String> =
        serde_json::from_str(sources_json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
    let holder = hermes_persistence::Holder::open(std::path::Path::new(path))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    holder
        .write_default(|conn| {
            hermes_persistence::retention::sweep_orphaned_sessions(conn, max_idle_seconds, &refs)
        })
        .map(|ids| serde_json::json!(ids).to_string())
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_auto_archive(path: &str, session_id: &str) -> PyResult<bool> {
    let holder = hermes_persistence::Holder::open(std::path::Path::new(path))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    holder
        .write_default(|conn| hermes_persistence::retention::auto_archive_lineage(conn, session_id))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn persistence_retired_marker(path: &str, session_id: &str) -> PyResult<String> {
    let conn = hermes_persistence::Holder::open_read_only(std::path::Path::new(path))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    hermes_persistence::retention::retired_marker(&conn, session_id)
        .map(|v| v.map(|m| m.to_string()).unwrap_or_else(|| "null".into()))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// The Python-visible module, `hermes_rs`.
#[pymodule]
fn hermes_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PySearcher>()?;
    m.add_function(wrap_pyfunction!(config_yaml_merge, m)?)?;
    m.add_function(wrap_pyfunction!(config_yaml_render, m)?)?;
    m.add_function(wrap_pyfunction!(config_find_omitted, m)?)?;
    m.add_function(wrap_pyfunction!(env_parse_text, m)?)?;
    m.add_function(wrap_pyfunction!(env_parse_dotenv, m)?)?;
    m.add_function(wrap_pyfunction!(env_resolve_ladder, m)?)?;
    m.add_function(wrap_pyfunction!(env_quote_value, m)?)?;
    m.add_function(wrap_pyfunction!(env_save_value, m)?)?;
    m.add_function(wrap_pyfunction!(env_remove_value, m)?)?;
    m.add_function(wrap_pyfunction!(config_yaml_save, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_open_and_dump, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_raw_sql, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_read_sql, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_create_session, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_append_message, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_end_session, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_backup, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_preflight_backup, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_restore, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_export_all, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_import_sessions, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_prune_sessions, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_prune_ghost_sessions, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_sweep_orphans, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_auto_archive, m)?)?;
    m.add_function(wrap_pyfunction!(persistence_retired_marker, m)?)?;
    m.add_function(wrap_pyfunction!(is_summary_refusal, m)?)?;
    m.add_function(wrap_pyfunction!(short_error_text, m)?)?;
    m.add_function(wrap_pyfunction!(skill_pruned_marker, m)?)?;
    m.add_function(wrap_pyfunction!(extract_pruned_skill_names, m)?)?;
    m.add_function(wrap_pyfunction!(dedupe_append, m)?)?;
    m.add_function(wrap_pyfunction!(bullets, m)?)?;
    m.add_function(wrap_pyfunction!(serialized_length_for_budget_json, m)?)?;
    m.add_function(wrap_pyfunction!(reasoning_details_text_chars_json, m)?)?;
    m.add_function(wrap_pyfunction!(failure_suffix, m)?)?;
    m.add_function(wrap_pyfunction!(payload_failure_suffix_json, m)?)?;
    m.add_function(wrap_pyfunction!(result_failure_suffix, m)?)?;
    m.add_function(wrap_pyfunction!(synthetic_user_row, m)?)?;
    m.add_function(wrap_pyfunction!(last_index_with_role_json, m)?)?;
    m.add_function(wrap_pyfunction!(last_assistant_index_json, m)?)?;
    m.add_function(wrap_pyfunction!(is_cjk, m)?)?;
    m.add_function(wrap_pyfunction!(contains_cjk, m)?)?;
    m.add_function(wrap_pyfunction!(count_cjk, m)?)?;
    m.add_function(wrap_pyfunction!(non_operator_tokens, m)?)?;
    m.add_function(wrap_pyfunction!(quote_fts_tokens, m)?)?;
    m.add_function(wrap_pyfunction!(escape_like, m)?)?;
    m.add_function(wrap_pyfunction!(like_params, m)?)?;
    m.add_function(wrap_pyfunction!(strip_cjk_wildcards, m)?)?;
    m.add_function(wrap_pyfunction!(sanitize_fts5_query, m)?)?;
    m.add_function(wrap_pyfunction!(or_relaxed_query, m)?)?;
    m.add_function(wrap_pyfunction!(trigram_eligible_tokens, m)?)?;
    m.add_function(wrap_pyfunction!(has_short_cjk_token, m)?)?;
    m.add_function(wrap_pyfunction!(compile_like_boolean_query, m)?)?;
    m.add_function(wrap_pyfunction!(search_message_fields, m)?)?;
    m.add_function(wrap_pyfunction!(tokenize, m)?)?;
    m.add_function(wrap_pyfunction!(estimate_tokens_from_json, m)?)?;
    m.add_function(wrap_pyfunction!(listing_token_budget, m)?)?;
    m.add_function(wrap_pyfunction!(should_activate, m)?)?;
    m.add_function(wrap_pyfunction!(search, m)?)?;
    m.add_function(wrap_pyfunction!(bm25_score, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
