//! Pure skill discovery / indexing / lookup over *injected* file lists.
//!
//! This is the F8-Skill "catalog runtime" subset. It ports the deterministic
//! parts of `tools/skills_tool.py` (catalog scan, `find_all_skills`,
//! `sort_skills`, `skills_list` category filtering) and the namespace helpers
//! of `agent/skill_utils.py` (`parse_qualified_name`, `is_valid_namespace`) to
//! a function of `(relative_path, SKILL.md text)` pairs only.
//!
//! # Purity contract
//!
//! No filesystem reads, no environment reads, no clock, no process-global
//! state. Every fact is a function argument. [`build_index`] reuses the pure
//! frontmatter parser from [`crate::skill_frontmatter`]; when that parser finds
//! no fence, the file still contributes an entry with an empty frontmatter and
//! its whole text as the body — exactly Python's `({}, original)` result.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Tier precedence / shadowing / same-tier ambiguity from
//!   `resolve_skill_catalog` (needs real directories and file hashes).
//! * Disabled-state, visibility (platform/env/app) gates, the per-session disk
//!   cache, curator / bundles / hub (`skills_hub_*`) and plugin registration.
//!   One index entry is emitted per injected file; no cross-file dedup. The
//!   `plugin:` fallback below resolves against the injected index only, not a
//!   live plugin manager.
//! * Exotic scalar frontmatter types for `name` / `description` (ints, lists,
//!   null): Python raises and would skip such a row; here they simply fall
//!   back to the directory name / body line. Fixtures stay within the shared
//!   subset (string or absent).

use crate::skill_frontmatter::{SkillFrontmatter, parse};

/// Maximum declared-name length (Anthropic progressive-disclosure limit,
/// `tools/skills_tool_plugin.py::MAX_NAME_LENGTH`).
const MAX_NAME_LENGTH: usize = 64;
/// Maximum description length (`tools/skills_tool_plugin.py::MAX_DESCRIPTION_LENGTH`).
const MAX_DESCRIPTION_LENGTH: usize = 1024;

/// One row of the skill index, mirroring the dicts produced by
/// `find_all_skills()` (name / description / category) plus the injected path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillIndexEntry {
    /// What `skill_view` accepts: declared `name:` or the parent directory name.
    pub name: String,
    /// Description from frontmatter, else the first non-heading body line.
    pub description: String,
    /// First path component for a `<cat>/<sub>/<skill>/SKILL.md` path, else
    /// `None` (port of `_get_category_from_path`).
    pub category: Option<String>,
    /// The injected relative path (verbatim, used as a stable identity).
    pub path: String,
}

impl SkillIndexEntry {
    /// Stable JSON projection used by the byte-for-byte parity fixtures.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "category": self.category,
            "path": self.path,
        })
    }
}

/// Normalize a relative path into POSIX components (`\` -> `/`, drop empty and
/// `.` segments), matching the `PurePosixPath(path).parts` the Python helpers
/// use. No filesystem access — this is pure string handling.
fn path_parts(path: &str) -> Vec<&str> {
    path.split('\\')
        .flat_map(|segment| segment.split('/'))
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}

/// Port of `tools/skills_tool.py::_get_category_from_path` for an already
/// relative path: `len(parts) >= 3` means `<cat>/<sub>/<skill>/SKILL.md`.
fn category_from_path(parts: &[&str]) -> Option<String> {
    (parts.len() >= 3).then(|| parts[0].to_string())
}

/// Python's `skill_md.parent.name` for a relative path ending in a file name.
fn parent_dir_name(parts: &[&str]) -> String {
    if parts.len() >= 2 {
        parts[parts.len() - 2].to_string()
    } else {
        String::new()
    }
}

/// Python `str[:max]` by Unicode code point (not UTF-8 byte).
fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// Port of `tools/skills_tool_plugin.py::_truncate_description`.
fn truncate_description(value: &str) -> String {
    if value.chars().count() <= MAX_DESCRIPTION_LENGTH {
        value.to_string()
    } else {
        let mut out = truncate_chars(value, MAX_DESCRIPTION_LENGTH - 3);
        out.push_str("...");
        out
    }
}

/// Raw `frontmatter.get("description", "")` with the first-non-heading-body-line
/// fallback from `_skill_catalog` (lines 254-257), then truncated.
fn description_of(frontmatter: Option<&SkillFrontmatter>, body: &str) -> String {
    let raw = frontmatter
        .and_then(|fm| fm.get("description"))
        .filter(|value| value.is_truthy())
        .and_then(|value| match value {
            crate::skill_frontmatter::YamlValue::Str(s) => Some(s.clone()),
            _ => None,
        });
    let description = match raw {
        Some(value) => value,
        None => body
            .trim()
            .split('\n')
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .unwrap_or("")
            .to_string(),
    };
    truncate_description(&description)
}

/// Declared name or parent-directory fallback, truncated like Python's
/// `frontmatter.get("name", skill_md.parent.name)[:MAX_NAME_LENGTH]`.
fn name_of(frontmatter: Option<&SkillFrontmatter>, parts: &[&str]) -> String {
    let raw = frontmatter
        .and_then(SkillFrontmatter::name)
        .map(str::to_string)
        .unwrap_or_else(|| parent_dir_name(parts));
    truncate_chars(&raw, MAX_NAME_LENGTH)
}

/// Build the index from injected `(relative_path, SKILL.md text)` pairs.
///
/// The result is ordered exactly like `tools/skills_tool.py::sort_skills`:
/// `(category or "", name)` ascending, using a stable sort. Python compares
/// strings by Unicode code point; Rust's `String` `Ord` on valid UTF-8 agrees.
pub fn build_index(files: &[(String, String)]) -> Vec<SkillIndexEntry> {
    let mut index: Vec<SkillIndexEntry> = files
        .iter()
        .map(|(path, text)| {
            let parsed = parse(text).ok();
            let body = parsed
                .as_ref()
                .map(|fm| fm.body.clone())
                .unwrap_or_else(|| text.clone());
            let parts = path_parts(path);
            SkillIndexEntry {
                name: name_of(parsed.as_ref(), &parts),
                description: description_of(parsed.as_ref(), &body),
                category: category_from_path(&parts),
                path: path.clone(),
            }
        })
        .collect();
    index.sort_by(|a, b| {
        let a_cat = a.category.as_deref().unwrap_or("");
        let b_cat = b.category.as_deref().unwrap_or("");
        a_cat.cmp(b_cat).then_with(|| a.name.cmp(&b.name))
    });
    index
}

/// `agent/skill_utils.py::is_valid_namespace`: non-empty `[a-zA-Z0-9_-]+`.
pub fn is_valid_namespace(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Resolve a skill the way the pure catalog does:
///
/// 1. **Exact** — first entry whose `name` equals the query (this is what the
///    index row key is, including a literal `plugin:skill` name).
/// 2. **Qualified fallback** — otherwise, if the query contains `:`, mirror
///    `parse_qualified_name` + `_resolve_plugin_skill`: strip a leading
///    `plugin:` heading twice if needed, require a valid namespace, then find
///    the bare name qualified by that namespace. `plugin:<bare>` falls back to
///    any bare-name match (there is no live plugin manager here);
///    `<category>:<bare>` requires the entry's category to equal the namespace
///    (the `namespace/bare` local-scan fall-through).
///
/// Returns `None` on a miss or an invalid namespace. Ties resolve to the first
/// entry in the (sorted) index, matching Python's stable `next(...)` scan.
pub fn find_skill<'a>(index: &'a [SkillIndexEntry], name: &str) -> Option<&'a SkillIndexEntry> {
    if let Some(entry) = index.iter().find(|entry| entry.name == name) {
        return Some(entry);
    }

    let (mut namespace, mut bare) = name.split_once(':')?;
    if namespace == "plugin" {
        if let Some((inner_ns, inner_bare)) = bare.split_once(':') {
            namespace = inner_ns;
            bare = inner_bare;
        }
    }
    if !is_valid_namespace(namespace) || bare.is_empty() {
        return None;
    }

    index.iter().find(|entry| {
        entry.name == bare
            && (namespace == "plugin" || entry.category.as_deref() == Some(namespace))
    })
}

/// Port of the `category` filter in `skills_list`: keep entries in index order
/// whose category equals `category`. Entries with no category never match.
pub fn filter_by_category<'a>(
    index: &'a [SkillIndexEntry],
    category: &str,
) -> Vec<&'a SkillIndexEntry> {
    index
        .iter()
        .filter(|entry| entry.category.as_deref() == Some(category))
        .collect()
}

/// Port of `sorted({s.get("category") for s in all_skills if s.get("category")})`:
/// the sorted set of truthy categories. A `BTreeSet` provides both dedup and
/// code-point ordering.
pub fn list_categories(index: &[SkillIndexEntry]) -> Vec<String> {
    index
        .iter()
        .filter_map(|entry| entry.category.as_deref())
        .filter(|category| !category.is_empty())
        .collect::<std::collections::BTreeSet<&str>>()
        .into_iter()
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, text: &str) -> (String, String) {
        (path.to_string(), text.to_string())
    }

    #[test]
    fn category_sort_and_name_fallback() {
        let files = vec![
            file(
                "zeta/zebra/SKILL.md",
                "---\nname: zebra\ndescription: Z.\n---\n",
            ),
            file(
                "alpha/apple/SKILL.md",
                "---\nname: apple\ndescription: A.\n---\n",
            ),
            file("lonely/SKILL.md", "---\ndescription: Flat.\n---\n"),
        ];
        let index = build_index(&files);
        let names: Vec<&str> = index.iter().map(|e| e.name.as_str()).collect();
        // None-category ("") sorts first, then alpha, then zeta.
        assert_eq!(names, ["lonely", "apple", "zebra"]);
        assert_eq!(list_categories(&index), ["alpha", "zeta"]);
        assert_eq!(filter_by_category(&index, "alpha").len(), 1);
    }

    #[test]
    fn exact_then_qualified_lookup() {
        let files = vec![
            file(
                "x/alpha/SKILL.md",
                "---\nname: dup\ndescription: First.\n---\n",
            ),
            file(
                "y/alpha/SKILL.md",
                "---\nname: dup\ndescription: Second.\n---\n",
            ),
        ];
        let index = build_index(&files);
        // Exact "dup" wins the first (sorted) copy; qualified form disambiguates.
        assert_eq!(
            find_skill(&index, "dup").map(|e| e.path.as_str()),
            Some("x/alpha/SKILL.md")
        );
        assert_eq!(
            find_skill(&index, "y:dup").map(|e| e.path.as_str()),
            Some("y/alpha/SKILL.md")
        );
        assert_eq!(
            find_skill(&index, "plugin:dup").map(|e| e.path.as_str()),
            Some("x/alpha/SKILL.md")
        );
        assert!(find_skill(&index, "bad.ns:dup").is_none());
        assert!(find_skill(&index, "missing").is_none());
    }

    #[test]
    fn description_falls_back_to_first_body_line() {
        let files = vec![file(
            "research/notes/SKILL.md",
            "---\nname: notes\n---\n# Heading\n  First body line.  \n# Next\nsecond.\n",
        )];
        let index = build_index(&files);
        assert_eq!(index[0].description, "First body line.");
    }

    #[test]
    fn no_fence_still_yields_an_entry() {
        let files = vec![file(
            "web/recovery/SKILL.md",
            "# Just Markdown\nNo frontmatter.\nSecond line.\n",
        )];
        let index = build_index(&files);
        assert_eq!(index[0].name, "recovery");
        assert_eq!(index[0].description, "No frontmatter.");
        assert_eq!(index[0].category.as_deref(), Some("web"));
    }

    #[test]
    fn namespace_validation_matches_python() {
        assert!(is_valid_namespace("plugin"));
        assert!(is_valid_namespace("agent-plugin_x-1"));
        assert!(!is_valid_namespace(""));
        assert!(!is_valid_namespace("bad.ns"));
        assert!(!is_valid_namespace("bad ns"));
    }
}
