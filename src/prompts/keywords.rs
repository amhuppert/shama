//! The literal terms sent to OpenAI as `keywords[]`.
//!
//! OpenAI rejects the whole request when one keyword contains an angle bracket
//! or a line break, so terms are checked here rather than discovered at the API.

use std::collections::HashSet;

use crate::domain::snapshot::ResolvedFileSnapshot;

/// Keywords ready to send, plus a note when some were left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keywords {
    pub terms: Vec<String>,
    pub diagnostic: Option<String>,
}

pub fn is_valid_keyword(term: &str) -> bool {
    !term.is_empty() && !term.contains(['<', '>', '\r', '\n'])
}

/// Combine caller-supplied terms with the `vocabularyFile` lines, in that order,
/// so the terms most specific to this recording survive the size cap.
///
/// Terms are trimmed and deduplicated by first occurrence. `cap_bytes` bounds
/// the total size (FR-G5.12).
pub fn build_keywords(
    supplied: &[String],
    vocabulary_files: &[ResolvedFileSnapshot],
    cap_bytes: usize,
) -> Keywords {
    let vocabulary = vocabulary_files
        .iter()
        .filter_map(|file| file.contents.as_deref())
        .flat_map(str::lines);

    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    let mut bytes = 0;
    let mut unusable = 0;
    let mut over_cap = 0;
    for term in supplied.iter().map(String::as_str).chain(vocabulary) {
        let term = term.trim();
        if term.is_empty() || !seen.insert(term) {
            continue;
        }
        if !is_valid_keyword(term) {
            unusable += 1;
        } else if bytes + term.len() > cap_bytes {
            over_cap += 1;
        } else {
            bytes += term.len();
            terms.push(term.to_string());
        }
    }

    let mut notes = Vec::new();
    if unusable > 0 {
        notes.push(format!(
            "{unusable} keywords left out: OpenAI does not accept < > or line breaks"
        ));
    }
    if over_cap > 0 {
        notes.push(format!(
            "{over_cap} keywords left out: over the {cap_bytes} byte cap (FR-G5.12)"
        ));
    }
    Keywords {
        terms,
        diagnostic: (!notes.is_empty()).then(|| notes.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::snapshot::FileSource;

    fn file(contents: Option<&str>) -> ResolvedFileSnapshot {
        ResolvedFileSnapshot {
            path: "/v.md".into(),
            source: FileSource::Global,
            contents: contents.map(str::to_string),
            content_truncated: false,
        }
    }

    #[test]
    fn no_vocabulary_means_no_keywords() {
        assert_eq!(build_keywords(&[], &[], 8192), Keywords::default());
        assert_eq!(
            build_keywords(&[], &[file(None), file(Some("\n  \n"))], 8192),
            Keywords::default()
        );
    }

    #[test]
    fn supplied_terms_come_first_and_duplicates_collapse() {
        let files = [
            file(Some("egui\n  Shama  \r\nrubato\negui\n")),
            file(Some("rubato\ntokio")),
        ];
        let k = build_keywords(&["Shama".into(), " auth token ".into()], &files, 8192);
        assert_eq!(k.terms, ["Shama", "auth token", "egui", "rubato", "tokio"]);
        assert_eq!(k.diagnostic, None);
    }

    #[test]
    fn terms_openai_would_reject_are_left_out_and_reported() {
        let k = build_keywords(
            &["Map<string>".into(), "a\nb".into(), "ok".into()],
            &[],
            8192,
        );
        assert_eq!(k.terms, ["ok"]);
        assert!(k.diagnostic.unwrap().contains("2 keywords left out"));
    }

    #[test]
    fn the_cap_drops_whole_terms_and_reports_how_many() {
        let k = build_keywords(&["abcd".into(), "efgh".into(), "ij".into()], &[], 6);
        assert_eq!(k.terms, ["abcd", "ij"]);
        assert!(k.diagnostic.unwrap().contains("1 keywords left out"));
    }
}
