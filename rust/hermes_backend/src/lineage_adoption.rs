//! Pure session-lineage adoption/eligibility decisions ported from Python.
//!
//! Every input is an injected fact: there is no clock, environment, filesystem,
//! DB, network or thread here. The Python source of truth is the root-level
//! `lineage_adoption.py`:
//!   - `_result_dict` — the `import_sessions` dict; the id lists appear only on success.
//!   - `_import_entry` — `{**session.as_dict(), "messages": [wire rows]}`.
//!   - `adopt_session_lineage` — `adopted = ok and (imported + skipped) == len(segments)`,
//!     the export-time divergence guard `donor_count > local_count` for segments
//!     already present locally, and
//!     `donor_retired = adopted and retire_donor and not donor_ahead and all(_retire_donor_segment(...))`.
//!   - `_retire_donor_segment` — refuses when `donor_now > local_now` or on exception.
//!
//! Results are replayed against `migration/fixtures/lineage_adoption.json`.

use serde_json::{Map, Value};

/// `persistence.conversation.sessions.END_REASON_ADOPTED`: the non-recoverable
/// end reason stamped on a retired donor segment.
pub const END_REASON_ADOPTED: &str = "adopted_by_profile";
/// `adopt_session_lineage`'s default keyword value.
pub const DEFAULT_RETIRE_DONOR: bool = true;

/// One exported segment's injected lifecycle counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentFacts {
    /// `segment.session.id`.
    pub id: String,
    /// `store.sessions.get(seg_id) is not None` at export time.
    pub present_locally: bool,
    /// `len(segment.messages)` (the donor's export-time count).
    pub donor_export_count: u64,
    /// `_row_count(store, seg_id)` at export time.
    pub local_export_count: u64,
    /// `_row_count(donor, seg_id)` at retire time.
    pub retire_donor_now: u64,
    /// `_row_count(store, seg_id)` at retire time.
    pub retire_local_now: u64,
    /// Whether stamping the donor end reason raises (a retire failure).
    pub retire_raises: bool,
}

/// Every fact the adoption decision reads. Counts and ids are injected; the
/// number of segments is `segments.len()` (Python's `len(segments)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageFacts {
    pub session_id: String,
    /// `donor.maintenance.export_session_lineage(...) is not None`.
    pub donor_found: bool,
    pub import_ok: bool,
    pub imported: u64,
    pub skipped: u64,
    pub detached: u64,
    pub imported_ids: Vec<String>,
    pub skipped_ids: Vec<String>,
    pub errors: Vec<String>,
    pub retire_donor: bool,
    pub segments: Vec<SegmentFacts>,
}

/// The `import_sessions` view produced by `_result_dict`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportResultView {
    pub ok: bool,
    pub imported: u64,
    pub skipped: u64,
    pub detached: u64,
    /// Present only on success (Python's `if result.ok`).
    pub imported_ids: Option<Vec<String>>,
    /// Present only on success (Python's `if result.ok`).
    pub skipped_ids: Option<Vec<String>>,
    pub errors: Vec<String>,
}

/// The full return dict of `adopt_session_lineage` folded into one shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageVerdict {
    pub ok: bool,
    pub imported: u64,
    pub skipped: u64,
    pub detached: u64,
    pub imported_ids: Option<Vec<String>>,
    pub skipped_ids: Option<Vec<String>>,
    pub errors: Vec<String>,
    pub adopted: bool,
    pub donor_retired: bool,
    /// Set on the `session not found in donor store` early return.
    pub error: Option<String>,
}

/// Pure port of `_result_dict`: the id lists are included only on success.
pub fn result_dict(
    ok: bool,
    imported: u64,
    skipped: u64,
    detached: u64,
    imported_ids: &[String],
    skipped_ids: &[String],
    errors: &[String],
) -> ImportResultView {
    let (ids_in, ids_skip) = if ok {
        (Some(imported_ids.to_vec()), Some(skipped_ids.to_vec()))
    } else {
        (None, None)
    };
    ImportResultView {
        ok,
        imported,
        skipped,
        detached,
        imported_ids: ids_in,
        skipped_ids: ids_skip,
        errors: errors.to_vec(),
    }
}

/// Pure port of `_import_entry`: `{**session.as_dict(), "messages": [wire rows]}`.
/// An existing `messages` key in the session dict is overwritten, as in Python.
pub fn import_entry(session: &Map<String, Value>, messages: &[Value]) -> Value {
    let mut entry = session.clone();
    entry.insert("messages".to_string(), Value::Array(messages.to_vec()));
    Value::Object(entry)
}

/// `adopted = result["ok"] and (imported + skipped) == len(segments)`.
pub fn adoption_complete(ok: bool, imported: u64, skipped: u64, segment_count: u64) -> bool {
    ok && (imported + skipped) == segment_count
}

/// Export-time divergence guard: an already-present segment that kept growing in
/// the donor must never be retired behind a non-recoverable archive.
pub fn donor_is_ahead(segments: &[SegmentFacts]) -> bool {
    segments
        .iter()
        .any(|seg| seg.present_locally && seg.donor_export_count > seg.local_export_count)
}

/// Pure half of `_retire_donor_segment`: a donor that grew since import, or a
/// failed end-reason stamp, leaves that segment unretired. Equal counts are
/// accepted (content divergence is fine; the bytes stay in the donor).
pub fn retire_segment_allowed(seg: &SegmentFacts) -> bool {
    seg.retire_donor_now <= seg.retire_local_now && !seg.retire_raises
}

/// Full decision: port of the return shape of `adopt_session_lineage`.
pub fn adoption_verdict(facts: &LineageFacts) -> LineageVerdict {
    if !facts.donor_found {
        return LineageVerdict {
            ok: false,
            imported: 0,
            skipped: 0,
            detached: 0,
            imported_ids: None,
            skipped_ids: None,
            errors: Vec::new(),
            adopted: false,
            donor_retired: false,
            error: Some(format!(
                "session '{}' not found in donor store",
                facts.session_id
            )),
        };
    }

    let result = result_dict(
        facts.import_ok,
        facts.imported,
        facts.skipped,
        facts.detached,
        &facts.imported_ids,
        &facts.skipped_ids,
        &facts.errors,
    );
    let adopted = adoption_complete(
        result.ok,
        result.imported,
        result.skipped,
        facts.segments.len() as u64,
    );
    let donor_retired = adopted
        && facts.retire_donor
        && !donor_is_ahead(&facts.segments)
        && facts.segments.iter().all(retire_segment_allowed);

    LineageVerdict {
        ok: result.ok,
        imported: result.imported,
        skipped: result.skipped,
        detached: result.detached,
        imported_ids: result.imported_ids,
        skipped_ids: result.skipped_ids,
        errors: result.errors,
        adopted,
        donor_retired,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(id: &str) -> SegmentFacts {
        SegmentFacts {
            id: id.to_string(),
            present_locally: false,
            donor_export_count: 1,
            local_export_count: 0,
            retire_donor_now: 1,
            retire_local_now: 1,
            retire_raises: false,
        }
    }

    fn facts(segments: Vec<SegmentFacts>) -> LineageFacts {
        LineageFacts {
            session_id: "20260102_030405_a1b2c3".to_string(),
            donor_found: true,
            import_ok: true,
            imported: segments.len() as u64,
            skipped: 0,
            detached: 0,
            imported_ids: Vec::new(),
            skipped_ids: Vec::new(),
            errors: Vec::new(),
            retire_donor: true,
            segments,
        }
    }

    #[test]
    fn result_dict_gates_id_lists_on_success() {
        let ok = result_dict(true, 1, 0, 2, &["a".into()], &[], &[]);
        assert_eq!(ok.imported_ids, Some(vec!["a".to_string()]));
        let bad = result_dict(false, 1, 0, 0, &["a".into()], &[], &["err".into()]);
        assert_eq!(bad.imported_ids, None);
        assert_eq!(bad.errors, vec!["err".to_string()]);
    }

    #[test]
    fn import_entry_overwrites_existing_messages_key() {
        let mut session = Map::new();
        session.insert("id".to_string(), Value::from("a1"));
        session.insert("messages".to_string(), Value::from("stale"));
        let entry = import_entry(&session, &[Value::from("fresh")]);
        assert_eq!(entry["messages"], Value::Array(vec![Value::from("fresh")]));
    }

    #[test]
    fn verdict_retires_only_a_complete_undivergent_adoption() {
        let clean = adoption_verdict(&facts(vec![seg("a1")]));
        assert!(clean.adopted && clean.donor_retired);

        let mut grown = vec![seg("a1")];
        grown[0].retire_donor_now = 2;
        let verdict = adoption_verdict(&facts(grown));
        assert!(verdict.adopted && !verdict.donor_retired);

        let mut missing = facts(vec![seg("a1")]);
        missing.donor_found = false;
        let verdict = adoption_verdict(&missing);
        assert!(!verdict.adopted && !verdict.donor_retired);
        assert_eq!(
            verdict.error.as_deref(),
            Some("session '20260102_030405_a1b2c3' not found in donor store")
        );
    }
}
