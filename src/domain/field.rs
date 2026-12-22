//! The text field a caller is dictating into (FR-G10.3 `request`).
//!
//! A local app that owns the text field knows what the field is for, what is
//! already typed in it, and what the speaker is looking at. Those facts decide
//! how the transcript is shaped and which names it probably contains.

use serde::{Deserialize, Serialize};

/// What kind of text the field holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldFormat {
    /// A short name: one line, no closing period.
    Title,
    /// One line of ordinary prose.
    Line,
    /// A search query. Speed matters more than polish, so cleanup is skipped.
    Search,
    /// Free text that may use Markdown.
    Markdown,
}

impl FieldFormat {
    pub fn needs_cleanup(self) -> bool {
        self != FieldFormat::Search
    }

    /// Fit cleaned text to the field. Single-line fields never receive a line
    /// break, even when the model ignores its instructions.
    pub fn fit_cleaned(self, text: &str) -> String {
        match self {
            FieldFormat::Markdown => text.trim().to_string(),
            FieldFormat::Title | FieldFormat::Line | FieldFormat::Search => one_line(text),
        }
    }

    /// Fit an uncleaned transcript to the field. Transcripts arrive punctuated
    /// as sentences, which a name or a search query is not.
    pub fn fit_transcript(self, raw: &str) -> String {
        match self {
            FieldFormat::Markdown => raw.trim().to_string(),
            FieldFormat::Line => one_line(raw),
            FieldFormat::Title | FieldFormat::Search => {
                one_line(raw).trim_end_matches(['.', ',', ' ']).to_string()
            }
        }
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The field itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    /// The name the speaker sees, such as `Session name`.
    pub label: String,
    pub format: FieldFormat,
}

/// One labelled piece of on-screen text, such as a ticket's title.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surrounding {
    pub label: String,
    pub text: String,
}

/// The `request` form field of `POST /transcribe`.
///
/// Unknown keys are rejected: a misspelled key would otherwise lose its context
/// without anyone noticing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldContext {
    pub field: Field,
    /// Text already in the field before the insertion point.
    #[serde(default)]
    pub before: String,
    /// Text already in the field after the insertion point.
    #[serde(default)]
    pub after: String,
    /// On-screen text, sent only to the cleanup model.
    #[serde(default)]
    pub surroundings: Vec<Surrounding>,
    /// Names and terms the speaker is likely to say, sent to both models.
    #[serde(default)]
    pub terms: Vec<String>,
}

impl FieldContext {
    /// Parse and validate the `request` form field.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let context: FieldContext = serde_json::from_str(json).map_err(|e| e.to_string())?;
        if context.field.label.trim().is_empty() {
            return Err("field.label must not be blank".into());
        }
        Ok(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_minimal_request_and_defaults_the_rest() {
        let ctx = FieldContext::from_json(
            r#"{"field":{"label":"Session name","format":"title"},"before":"Fix "}"#,
        )
        .unwrap();
        assert_eq!(ctx.field.format, FieldFormat::Title);
        assert_eq!(ctx.before, "Fix ");
        assert_eq!(ctx.after, "");
        assert!(ctx.surroundings.is_empty() && ctx.terms.is_empty());
    }

    #[test]
    fn rejects_blank_labels_unknown_formats_and_misspelled_keys() {
        for bad in [
            r#"{"field":{"label":"  ","format":"title"}}"#,
            r#"{"field":{"label":"Name","format":"poem"}}"#,
            r#"{"field":{"label":"Name","format":"title"},"surrounding":[]}"#,
            r#"{"before":"no field"}"#,
            "not json",
        ] {
            assert!(FieldContext::from_json(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn single_line_formats_never_contain_a_line_break() {
        for format in [FieldFormat::Title, FieldFormat::Line, FieldFormat::Search] {
            assert_eq!(format.fit_cleaned(" one\n- two\n"), "one - two");
            assert_eq!(format.fit_transcript("one\n two"), "one two");
        }
        assert_eq!(FieldFormat::Markdown.fit_cleaned("a\n\nb\n"), "a\n\nb");
    }

    #[test]
    fn transcripts_lose_sentence_punctuation_only_where_it_does_not_belong() {
        assert_eq!(
            FieldFormat::Title.fit_transcript("Auth token refresh."),
            "Auth token refresh"
        );
        assert_eq!(
            FieldFormat::Search.fit_transcript("voice settings."),
            "voice settings"
        );
        assert_eq!(
            FieldFormat::Line.fit_transcript("Retry twice."),
            "Retry twice."
        );
    }
}
