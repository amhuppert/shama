//! `registry.toml` reader + validation (FR-G4.2, FR-G4.8).
//!
//! The registry is the human-editable list of registered projects (spec
//! FR-G4.2). This module parses it and applies the FR-G4.8 validation rules,
//! producing a list of [`ValidProject`] plus a list of human-readable warnings
//! for the Fix-dependencies surface. Parsing never panics; a malformed file
//! yields an empty project list and a single parse-error warning so the app
//! keeps running with "no projects".
//!
//! ```toml
//! [[project]]
//! id = "ai-resources"
//! name = "AI Resources"
//! voice_json = "~/code/ai-resources/voice.json"   # explicit path
//!
//! [[project]]
//! id = "side-thing"
//! name = "Side Thing"
//! project_root = "~/code/side-thing"              # voice.json discovered at root
//! ```
//!
//! Validation (FR-G4.8):
//! - duplicate ids → the **later** entry is ignored with a warning;
//! - exactly one of `voice_json` / `project_root` must be set (else ignored);
//! - `~` and `$ENV` are expanded; paths canonicalized when they exist;
//! - a `project_root` resolves its config to exactly `<root>/voice.json`
//!   (no upward walk — the registry entry is the explicit boundary).
//!
//! Whether the resolved `voice.json` actually *exists* is **not** decided here
//! (that marks a project "unavailable" but still listable, FR-G4.8); existence
//! is checked at resolve time (`resolve.rs`).

use std::collections::HashSet;
use std::path::PathBuf;

use serde::Deserialize;

use crate::domain::ids::ProjectId;
use crate::projects::resolve::expand_path;

/// One `[[project]]` entry exactly as written in `registry.toml`.
///
/// `voice_json` and `project_root` are mutually exclusive (FR-G4.8); both are
/// `Option` here because validation — not deserialization — enforces the
/// "exactly one" rule so a bad entry produces a warning rather than aborting
/// the whole file parse.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RawProject {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub voice_json: Option<String>,
    #[serde(default)]
    pub project_root: Option<String>,
}

/// The raw, deserialized `registry.toml` (pre-validation).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct RawRegistry {
    #[serde(default)]
    pub project: Vec<RawProject>,
}

/// A project that passed FR-G4.8 validation, with its `voice.json` path
/// resolved (expanded + canonicalized-when-present) to an absolute path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidProject {
    pub id: ProjectId,
    pub name: String,
    /// Absolute path to the project's `voice.json` (from `voice_json`, or
    /// `<project_root>/voice.json`). May not exist on disk yet (FR-G4.8).
    pub voice_json_path: PathBuf,
}

/// Outcome of reading + validating a `registry.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistryReadResult {
    /// Valid, de-duplicated projects in file order.
    pub projects: Vec<ValidProject>,
    /// Human-readable validation warnings (duplicate id, missing/both path
    /// keys, parse error) for the Fix-dependencies surface + `tracing`.
    pub warnings: Vec<String>,
}

/// Parse + validate a `registry.toml` body (FR-G4.8). Never panics; a parse
/// error returns no projects and one warning.
pub fn parse_registry(text: &str) -> RegistryReadResult {
    let raw: RawRegistry = match toml::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            return RegistryReadResult {
                projects: Vec::new(),
                warnings: vec![format!("registry.toml parse error: {e}")],
            };
        }
    };
    validate(raw)
}

/// Apply the FR-G4.8 validation rules to an already-parsed registry.
pub(super) fn validate(raw: RawRegistry) -> RegistryReadResult {
    let mut projects = Vec::new();
    let mut warnings = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for entry in raw.project {
        // Duplicate id → ignore the later entry (FR-G4.8).
        if !seen_ids.insert(entry.id.clone()) {
            warnings.push(format!(
                "duplicate project id '{}' — later entry ignored",
                entry.id
            ));
            continue;
        }

        // Exactly one of voice_json / project_root (FR-G4.8).
        let voice_json_path = match (&entry.voice_json, &entry.project_root) {
            (Some(vj), None) => expand_path(vj),
            (None, Some(root)) => expand_path(root).join("voice.json"),
            (Some(_), Some(_)) => {
                warnings.push(format!(
                    "project '{}' sets both voice_json and project_root — entry ignored",
                    entry.id
                ));
                continue;
            }
            (None, None) => {
                warnings.push(format!(
                    "project '{}' sets neither voice_json nor project_root — entry ignored",
                    entry.id
                ));
                continue;
            }
        };

        projects.push(ValidProject {
            id: entry.id,
            name: entry.name,
            voice_json_path,
        });
    }

    RegistryReadResult { projects, warnings }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_entry_shapes() {
        let toml = r#"
            [[project]]
            id = "ai-resources"
            name = "AI Resources"
            voice_json = "/abs/ai-resources/voice.json"

            [[project]]
            id = "side-thing"
            name = "Side Thing"
            project_root = "/abs/side-thing"
        "#;
        let res = parse_registry(toml);
        assert!(res.warnings.is_empty(), "warnings: {:?}", res.warnings);
        assert_eq!(res.projects.len(), 2);
        assert_eq!(res.projects[0].id, "ai-resources");
        assert_eq!(
            res.projects[0].voice_json_path,
            PathBuf::from("/abs/ai-resources/voice.json")
        );
        // project_root resolves to <root>/voice.json, no upward walk.
        assert_eq!(
            res.projects[1].voice_json_path,
            PathBuf::from("/abs/side-thing/voice.json")
        );
    }

    #[test]
    fn duplicate_id_ignores_later_entry_with_warning() {
        let toml = r#"
            [[project]]
            id = "dup"
            name = "First"
            voice_json = "/a/voice.json"

            [[project]]
            id = "dup"
            name = "Second"
            voice_json = "/b/voice.json"
        "#;
        let res = parse_registry(toml);
        assert_eq!(res.projects.len(), 1);
        assert_eq!(res.projects[0].name, "First");
        assert_eq!(res.warnings.len(), 1);
        assert!(res.warnings[0].contains("duplicate project id 'dup'"));
    }

    #[test]
    fn both_path_keys_is_invalid() {
        let toml = r#"
            [[project]]
            id = "bad"
            name = "Bad"
            voice_json = "/a/voice.json"
            project_root = "/a"
        "#;
        let res = parse_registry(toml);
        assert!(res.projects.is_empty());
        assert_eq!(res.warnings.len(), 1);
        assert!(res.warnings[0].contains("both voice_json and project_root"));
    }

    #[test]
    fn neither_path_key_is_invalid() {
        let toml = r#"
            [[project]]
            id = "bad"
            name = "Bad"
        "#;
        let res = parse_registry(toml);
        assert!(res.projects.is_empty());
        assert!(res.warnings[0].contains("neither voice_json nor project_root"));
    }

    #[test]
    fn tilde_is_expanded() {
        let toml = r#"
            [[project]]
            id = "home"
            name = "Home"
            voice_json = "~/code/x/voice.json"
        "#;
        let res = parse_registry(toml);
        assert_eq!(res.projects.len(), 1);
        let p = &res.projects[0].voice_json_path;
        assert!(!p.to_string_lossy().starts_with('~'), "got {p:?}");
        assert!(p.ends_with("code/x/voice.json"));
    }

    #[test]
    fn empty_or_missing_table_is_no_projects_no_warnings() {
        assert_eq!(parse_registry(""), RegistryReadResult::default());
        assert_eq!(
            parse_registry("# just a comment\n"),
            RegistryReadResult::default()
        );
    }

    #[test]
    fn parse_error_yields_warning_not_panic() {
        let res = parse_registry("this is = = not valid ][ toml");
        assert!(res.projects.is_empty());
        assert_eq!(res.warnings.len(), 1);
        assert!(res.warnings[0].contains("parse error"));
    }

    #[test]
    fn valid_and_invalid_entries_coexist() {
        let toml = r#"
            [[project]]
            id = "ok"
            name = "OK"
            voice_json = "/a/voice.json"

            [[project]]
            id = "neither"
            name = "Neither"
        "#;
        let res = parse_registry(toml);
        assert_eq!(res.projects.len(), 1);
        assert_eq!(res.projects[0].id, "ok");
        assert_eq!(res.warnings.len(), 1);
    }
}
