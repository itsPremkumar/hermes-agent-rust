//! Pure Rust port of the BM25 retrieval core in `tools/tool_search_catalog.py`.
//!
//! Only the pure, CPU-bound functions are ported here. Registry/plugin lookups,
//! catalog building from tool defs, and bridge-schema construction stay in Python
//! (they are I/O- and config-bound and cross the FFI boundary poorly).
//!
//! Ported 1:1 (including constants and tie-breaking) so a dual-run harness can
//! assert exact parity before any Python caller is flipped to Rust.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rust_stemmers::{Algorithm, Stemmer};

/// Python: `_TOKEN_RE = re.compile(r"[A-Za-z0-9]+")`
static TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9]+").expect("static token regex is valid"));

// Python memoizes `_stem` and keeps one Snowball stemmer per thread because
// stemmers carry mutable parsing state. Mirror that with a thread-local.
std::thread_local! {
    static STEMMER: RefCell<Stemmer> =
        RefCell::new(Stemmer::create(Algorithm::English));
}

/// Port of `_stem`: stem one token with the English Snowball (Porter2) algorithm.
fn stem(token: &str) -> String {
    STEMMER.with(|s| s.borrow_mut().stem(token).to_string())
}

/// Port of `_tokenize`: lowercase alphanumeric tokens, Snowball-stemmed (English).
/// Shared by the index and query paths so "issues" matches `create_issue`.
pub fn tokenize(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    TOKEN_RE
        .find_iter(text)
        .map(|m| stem(&m.as_str().to_ascii_lowercase()))
        .collect()
}

/// Shared BM25 statistics computed once per catalog, reused by every query.
#[derive(Debug, Clone)]
pub struct CorpusStats {
    /// Length (in tokens) of each document.
    pub doc_lengths: Vec<usize>,
    /// Mean document length.
    pub avg_dl: f64,
    /// Number of documents containing each token (document frequency).
    pub doc_freq: HashMap<String, usize>,
    /// Number of documents in the catalog.
    pub n_docs: usize,
}

/// Python: `idf = log(1 + (n_docs - df + 0.5) / (df + 0.5))`
fn idf(df: usize, n_docs: usize) -> f64 {
    (1.0 + (n_docs as f64 - df as f64 + 0.5) / (df as f64 + 0.5)).ln()
}

/// Port of `_corpus_stats`. Takes borrowed slices so callers never have to clone
/// the catalog just to compute statistics.
pub fn corpus_stats<'a, I>(tokens: I) -> CorpusStats
where
    I: IntoIterator<Item = &'a [String]>,
{
    let mut doc_lengths: Vec<usize> = Vec::new();
    let mut doc_freq: HashMap<String, usize> = HashMap::new();

    for doc in tokens {
        doc_lengths.push(doc.len());
        // Python uses `set(entry._tokens)`; order is irrelevant for counting.
        for tok in doc.iter().collect::<HashSet<_>>() {
            *doc_freq.entry(tok.to_string()).or_insert(0) += 1;
        }
    }

    let n_docs = doc_lengths.len();
    let avg_dl = doc_lengths.iter().sum::<usize>() as f64 / n_docs.max(1) as f64;

    CorpusStats {
        doc_lengths,
        avg_dl,
        doc_freq,
        n_docs,
    }
}

/// Standard BM25 for one query against one document (k1=1.5, b=0.75 defaults).
pub fn bm25_score(
    query_tokens: &[String],
    doc_tokens: &[String],
    stats: &CorpusStats,
    k1: f64,
    b: f64,
) -> f64 {
    let dl = doc_tokens.len();
    let mut doc_tf: HashMap<&str, usize> = HashMap::new();
    for token in doc_tokens {
        *doc_tf.entry(token.as_str()).or_insert(0) += 1;
    }

    let mut score = 0.0;
    for q in query_tokens {
        let df = stats.doc_freq.get(q).copied().unwrap_or(0);
        let tf = doc_tf.get(q.as_str()).copied().unwrap_or(0);
        if df == 0 || tf == 0 {
            continue;
        }
        let norm = 1.0 - b + b * dl as f64 / stats.avg_dl.max(1.0);
        score += idf(df, stats.n_docs) * tf as f64 * (k1 + 1.0) / (tf as f64 + k1 * norm);
    }
    score
}

/// Convenience wrapper with Python's default BM25 parameters.
pub fn bm25_score_default(
    query_tokens: &[String],
    doc_tokens: &[String],
    stats: &CorpusStats,
) -> f64 {
    bm25_score(query_tokens, doc_tokens, stats, 1.5, 0.75)
}

/// Port of `_gate_token`: the query token with the highest IDF — the word that
/// names the intent. Python `max()` keeps the FIRST token on ties; the manual
/// fold below preserves that tie-breaking exactly.
pub fn gate_token<'a>(query_tokens: &'a [String], stats: &CorpusStats) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    let mut best_idf = f64::NEG_INFINITY;
    for token in query_tokens {
        let v = idf(
            stats.doc_freq.get(token).copied().unwrap_or(0),
            stats.n_docs,
        );
        if v > best_idf {
            best_idf = v;
            best = Some(token.as_str());
        }
    }
    best
}

pub const MIN_QUERY_TERM_COVERAGE: f64 = 0.5;
pub const MIN_ANSWERABLE_TERMS_FOR_COVERAGE: usize = 4;

/// Port of `_required_term_coverage`.
pub fn required_term_coverage(answerable_term_count: usize) -> usize {
    if answerable_term_count < MIN_ANSWERABLE_TERMS_FOR_COVERAGE {
        1
    } else {
        (answerable_term_count as f64 * MIN_QUERY_TERM_COVERAGE).ceil() as usize
    }
}

/// Minimal catalog entry: only the fields the BM25 search path needs.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub name: String,
    /// Pre-tokenized search text (`_tokens` in Python).
    pub tokens: Vec<String>,
}

/// Coarse-grained search: returns the indices of the top-`limit` admitted entries.
///
/// This is the FFI-friendly entry point: one call does tokenization, statistics,
/// gating, coverage, scoring and sorting, minimizing language-boundary crossings.
pub fn search(catalog: &[CatalogEntry], query: &str, limit: usize) -> Vec<usize> {
    search_with_scores(catalog, query, limit)
        .into_iter()
        .map(|(idx, _)| idx)
        .collect()
}

/// Internal search implementation. `stats` may be supplied by a persistent
/// [`Searcher`] so repeated queries never recompute corpus statistics.
fn search_inner(
    catalog: &[CatalogEntry],
    query: &str,
    limit: usize,
    stats: Option<&CorpusStats>,
) -> Vec<(usize, f64)> {
    if catalog.is_empty() || limit == 0 {
        return Vec::new();
    }

    let query_tokens = tokenize(query);
    if query_tokens.is_empty() {
        return Vec::new();
    }

    let computed;
    let stats = if let Some(s) = stats {
        s
    } else {
        computed = corpus_stats(catalog.iter().map(|e| e.tokens.as_slice()));
        &computed
    };

    let gate = match gate_token(&query_tokens, stats) {
        Some(g) => g.to_string(),
        None => return Vec::new(),
    };

    let answerable: HashSet<&str> = query_tokens
        .iter()
        .filter(|t| stats.doc_freq.get(t.as_str()).copied().unwrap_or(0) > 0)
        .map(|t| t.as_str())
        .collect();
    let required = required_term_coverage(answerable.len());
    let exact_name = query.trim().to_lowercase();

    let mut scored: Vec<(f64, usize)> = Vec::new();
    for (idx, entry) in catalog.iter().enumerate() {
        let name_exact = entry.name.to_lowercase() == exact_name;
        let entry_tokens: HashSet<&str> = entry.tokens.iter().map(|t| t.as_str()).collect();

        // Python `_admitted`: exact name is exempt; otherwise carry the gate
        // token AND enough of the query's answerable terms.
        let admitted = name_exact
            || (entry_tokens.contains(gate.as_str())
                && answerable
                    .iter()
                    .filter(|t| entry_tokens.contains(**t))
                    .count()
                    >= required);

        if admitted {
            let score = if name_exact {
                f64::INFINITY
            } else {
                bm25_score_default(&query_tokens, &entry.tokens, stats)
            };
            scored.push((score, idx));
        }
    }

    // Python's `sort` is stable; Rust `sort_by` is stable too, so ties keep
    // catalog order. `partial_cmp` on finite f64 values never returns None here.
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    scored
        .into_iter()
        .take(limit)
        .map(|(score, idx)| (idx, score))
        .collect()
}

/// Same as [`search`], but also returns each score (useful for the parity harness).
pub fn search_with_scores(
    catalog: &[CatalogEntry],
    query: &str,
    limit: usize,
) -> Vec<(usize, f64)> {
    search_inner(catalog, query, limit, None)
}

/// A persistent, pre-indexed searcher.
///
/// This is the recommended FFI shape: Python crosses the language boundary
/// ONCE to build the index, then issues cheap query-only calls. It avoids the
/// marshalling cost of shipping the entire catalog across on every query.
pub struct Searcher {
    pub catalog: Vec<CatalogEntry>,
    pub stats: CorpusStats,
}

impl Searcher {
    /// Build and retain the catalog plus its BM25 corpus statistics.
    pub fn new(catalog: Vec<CatalogEntry>) -> Self {
        let stats = corpus_stats(catalog.iter().map(|e| e.tokens.as_slice()));
        Self { catalog, stats }
    }

    /// Indices of the top-`limit` admitted entries, in rank order.
    pub fn search(&self, query: &str, limit: usize) -> Vec<usize> {
        self.search_with_scores(query, limit)
            .into_iter()
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Same as [`Searcher::search`], with scores included.
    pub fn search_with_scores(&self, query: &str, limit: usize) -> Vec<(usize, f64)> {
        search_inner(&self.catalog, query, limit, Some(&self.stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, tokens: &[&str]) -> CatalogEntry {
        CatalogEntry {
            name: name.to_string(),
            tokens: tokens.iter().map(|t| (*t).to_string()).collect(),
        }
    }

    #[test]
    fn empty_inputs() {
        let catalog = vec![entry("a", &["alpha"])];
        assert!(search(&catalog, "", 5).is_empty());
        assert!(search(&catalog, "alpha", 0).is_empty());
        assert!(search(&[], "alpha", 5).is_empty());
    }

    #[test]
    fn exact_name_ranks_first() {
        let catalog = vec![
            entry("send_email", &["send", "email"]),
            entry("send_sms", &["send", "sms"]),
        ];
        let got = search(&catalog, "send_email", 5);
        assert_eq!(got.first().copied(), Some(0));
    }

    #[test]
    fn gate_token_excludes_documents_without_rarest_term() {
        let catalog = vec![
            entry("gmail_send", &["gmail", "send", "email"]),
            entry("incident_list", &["incident", "email"]),
        ];
        // "gmail" is the rare token; the incident tool shares only "email".
        let got = search(&catalog, "send gmail email", 5);
        assert_eq!(got, vec![0]);
    }

    #[test]
    fn coverage_helper_matches_python() {
        assert_eq!(required_term_coverage(0), 1);
        assert_eq!(required_term_coverage(3), 1);
        assert_eq!(required_term_coverage(4), 2);
        assert_eq!(required_term_coverage(5), 3);
    }
}
