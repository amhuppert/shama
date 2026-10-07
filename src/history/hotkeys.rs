//! The versioned `app_meta.hotkeys_json` binding envelope (FR-G2.1, spec § 4.0.3
//! / § 7). Pure serialize/parse — no SQLite — so the version-reset and
//! per-binding parse-failure rules are unit-tested without a database. The L2
//! [`HistoryStore`](crate::history::HistoryStore) reads/writes the JSON string
//! via `app_meta`; this module owns the *shape*.
//!
//! Envelope (spec § 4.0.3):
//! ```json
//! { "version": 1, "bindings": { "record_clipboard": "Ctrl+Alt+Space", … } }
//! ```
//! All four V1 [`HotkeyId`]s are always present in `bindings`; a cleared/unbound
//! hotkey is `null` (FR-G2.1 "Cleared hotkeys leave the feature reachable via
//! tray menu only"). Read rules (FR-G2.1):
//! - missing / unknown `version` ⇒ discard, restore defaults, notify
//!   ([`ParsedHotkeys::reset`] is `true`);
//! - unknown extra `bindings` keys ⇒ ignored (forward-compat);
//! - a single binding that fails to parse ⇒ that id is left unbound (recorded in
//!   [`ParsedHotkeys::parse_failures`]) while the rest are kept intact.

use std::collections::BTreeMap;

use crate::domain::ids::HotkeyId;
use crate::platform::Accelerator;

/// The current `hotkeys_json` envelope version (FR-G2.1). A stored value with a
/// missing or different version is discarded and defaults are restored.
pub const HOTKEYS_ENVELOPE_VERSION: i64 = 1;

/// The result of reading the stored `hotkeys_json` (FR-G2.1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ParsedHotkeys {
    /// The resolved accelerator for each [`HotkeyId`] (`None` ⇒ cleared/unbound
    /// or failed to parse). Always carries an entry for every V1 id.
    pub bindings: Vec<(HotkeyId, Option<Accelerator>)>,
    /// `true` when the stored envelope was discarded (missing/unknown version or
    /// unparseable JSON) and defaults were substituted, so the caller posts the
    /// FR-G2.1 "configuration was reset" notification.
    pub reset: bool,
    /// Ids whose stored chord string failed to parse (surfaced as a Rebind entry,
    /// FR-G2.1). Empty on a clean read.
    pub parse_failures: Vec<HotkeyId>,
}

impl ParsedHotkeys {
    /// All-defaults result with `reset = false` (used for a clean default state).
    pub fn defaults() -> Self {
        ParsedHotkeys {
            bindings: HotkeyId::ALL
                .iter()
                .map(|id| (*id, Some(Accelerator::default_for(*id))))
                .collect(),
            reset: false,
            parse_failures: Vec::new(),
        }
    }

    /// All-defaults result with `reset = true` (version mismatch / bad JSON →
    /// restore defaults + notify).
    fn defaults_reset() -> Self {
        ParsedHotkeys {
            reset: true,
            ..Self::defaults()
        }
    }

    /// Look up the resolved accelerator for an id (`None` ⇒ unbound/failed).
    pub fn get(&self, id: HotkeyId) -> Option<&Accelerator> {
        self.bindings
            .iter()
            .find(|(i, _)| *i == id)
            .and_then(|(_, a)| a.as_ref())
    }
}

/// Serialize a full binding map to the `hotkeys_json` envelope string (FR-G2.1).
/// Every V1 [`HotkeyId`] is written; `None` is serialized as JSON `null`
/// (cleared/unbound). Bindings are keyed by [`HotkeyId::as_key`].
pub fn serialize_envelope(bindings: &[(HotkeyId, Option<Accelerator>)]) -> String {
    // BTreeMap for a stable, deterministic key order in the persisted JSON.
    let mut map: BTreeMap<&str, serde_json::Value> = BTreeMap::new();
    // Ensure all four ids are present even if the caller omitted one.
    for id in HotkeyId::ALL {
        let value = bindings
            .iter()
            .find(|(i, _)| *i == id)
            .and_then(|(_, a)| a.as_ref())
            .map(|a| serde_json::Value::String(a.to_chord_string()))
            .unwrap_or(serde_json::Value::Null);
        map.insert(id.as_key(), value);
    }
    let envelope = serde_json::json!({
        "version": HOTKEYS_ENVELOPE_VERSION,
        "bindings": map,
    });
    // Serialization of a Value never fails; fall back to defaults defensively.
    serde_json::to_string(&envelope).unwrap_or_else(|_| {
        serialize_envelope(
            &HotkeyId::ALL
                .iter()
                .map(|id| (*id, Some(Accelerator::default_for(*id))))
                .collect::<Vec<_>>(),
        )
    })
}

/// Convenience: serialize the four defaults (used when restoring after a reset).
pub fn serialize_defaults() -> String {
    serialize_envelope(
        &HotkeyId::ALL
            .iter()
            .map(|id| (*id, Some(Accelerator::default_for(*id))))
            .collect::<Vec<_>>(),
    )
}

/// Parse the stored `hotkeys_json` string per FR-G2.1. `None`/`""` (no stored
/// value yet) → defaults with `reset = false`. A missing/unknown `version` or
/// unparseable JSON → defaults with `reset = true` (caller notifies). Each
/// binding is resolved independently: a `null` clears the id; an unparseable
/// chord string leaves it unbound and records a [`ParsedHotkeys::parse_failures`]
/// entry; unknown extra keys are ignored.
pub fn parse_envelope(stored: Option<&str>) -> ParsedHotkeys {
    let Some(raw) = stored.map(str::trim).filter(|s| !s.is_empty()) else {
        // No stored value yet (first launch): defaults, not a reset.
        return ParsedHotkeys::defaults();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        tracing::warn!("hotkeys_json is not valid JSON; restoring defaults");
        return ParsedHotkeys::defaults_reset();
    };
    // Version gate: missing or != current ⇒ discard + restore defaults (FR-G2.1).
    match value.get("version").and_then(serde_json::Value::as_i64) {
        Some(v) if v == HOTKEYS_ENVELOPE_VERSION => {}
        _ => {
            tracing::warn!("hotkeys_json version missing/unknown; restoring defaults");
            return ParsedHotkeys::defaults_reset();
        }
    }
    let map = value.get("bindings");
    let mut bindings = Vec::with_capacity(HotkeyId::ALL.len());
    let mut parse_failures = Vec::new();
    for id in HotkeyId::ALL {
        let entry = map.and_then(|m| m.get(id.as_key()));
        let resolved = match entry {
            // Explicit null ⇒ cleared/unbound (FR-G2.1).
            Some(serde_json::Value::Null) | None => None,
            Some(serde_json::Value::String(s)) => match Accelerator::parse_chord(s) {
                Some(a) => Some(a),
                None => {
                    // Single bad binding: leave unbound + record it (FR-G2.1).
                    tracing::warn!(hotkey = id.as_key(), chord = %s, "hotkeys_json binding failed to parse");
                    parse_failures.push(id);
                    None
                }
            },
            // A non-string, non-null value is malformed for this binding.
            Some(_) => {
                tracing::warn!(hotkey = id.as_key(), "hotkeys_json binding is not a string");
                parse_failures.push(id);
                None
            }
        };
        bindings.push((id, resolved));
    }
    ParsedHotkeys {
        bindings,
        reset: false,
        parse_failures,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Modifiers;

    fn binding(id: HotkeyId, accel: Option<Accelerator>) -> (HotkeyId, Option<Accelerator>) {
        (id, accel)
    }

    #[test]
    fn round_trips_a_full_binding_map() {
        let bindings: Vec<_> = HotkeyId::ALL
            .iter()
            .map(|id| binding(*id, Some(Accelerator::default_for(*id))))
            .collect();
        let json = serialize_envelope(&bindings);
        // The serialized envelope carries version 1 and all four chord strings.
        assert!(json.contains("\"version\":1"));
        assert!(json.contains("Ctrl+Alt+Space"));
        let parsed = parse_envelope(Some(&json));
        assert!(!parsed.reset);
        assert!(parsed.parse_failures.is_empty());
        for id in HotkeyId::ALL {
            assert_eq!(parsed.get(id), Some(&Accelerator::default_for(id)));
        }
    }

    #[test]
    fn no_stored_value_yields_defaults_without_reset() {
        let parsed = parse_envelope(None);
        assert!(!parsed.reset);
        assert_eq!(
            parsed.get(HotkeyId::RecordClipboard),
            Some(&Accelerator::default_for(HotkeyId::RecordClipboard))
        );
        // Empty string is treated the same as absent.
        assert!(!parse_envelope(Some("   ")).reset);
    }

    #[test]
    fn unknown_version_resets_to_defaults_and_flags_reset() {
        let json = r#"{"version":99,"bindings":{"record_clipboard":"Ctrl+Alt+X"}}"#;
        let parsed = parse_envelope(Some(json));
        assert!(parsed.reset, "unknown version must reset");
        // Defaults substituted (NOT the stored Ctrl+Alt+X).
        assert_eq!(
            parsed.get(HotkeyId::RecordClipboard),
            Some(&Accelerator::default_for(HotkeyId::RecordClipboard))
        );
        // Missing version field also resets.
        let no_version = r#"{"bindings":{"record_clipboard":"Ctrl+Alt+Space"}}"#;
        assert!(parse_envelope(Some(no_version)).reset);
        // Garbage JSON resets too.
        assert!(parse_envelope(Some("not json")).reset);
    }

    #[test]
    fn single_binding_parse_failure_leaves_others_intact() {
        // record_clipboard has a bogus chord; the rest are valid + a cleared one.
        let json = r#"{
            "version": 1,
            "bindings": {
                "record_clipboard": "Bogus++",
                "record_shell": "Ctrl+Alt+S",
                "correct_last": null,
                "open_history": "Ctrl+Alt+V"
            }
        }"#;
        let parsed = parse_envelope(Some(json));
        assert!(
            !parsed.reset,
            "a single bad binding does NOT trigger a full reset"
        );
        // The bad one is unbound and recorded as a parse failure.
        assert_eq!(parsed.get(HotkeyId::RecordClipboard), None);
        assert!(parsed.parse_failures.contains(&HotkeyId::RecordClipboard));
        // The valid ones are intact.
        assert_eq!(
            parsed.get(HotkeyId::RecordShell),
            Some(&Accelerator::new(Modifiers::CTRL_ALT, "KeyS"))
        );
        assert_eq!(
            parsed.get(HotkeyId::OpenHistory),
            Some(&Accelerator::new(Modifiers::CTRL_ALT, "KeyV"))
        );
        // The explicit null is cleared (unbound) but NOT a parse failure.
        assert_eq!(parsed.get(HotkeyId::CorrectLast), None);
        assert!(!parsed.parse_failures.contains(&HotkeyId::CorrectLast));
    }

    #[test]
    fn unknown_extra_binding_keys_are_ignored() {
        let json = r#"{"version":1,"bindings":{"record_clipboard":"Ctrl+Alt+Space","project_switch":"Ctrl+Alt+P"}}"#;
        let parsed = parse_envelope(Some(json));
        assert!(!parsed.reset);
        assert!(parsed.parse_failures.is_empty());
        // The known binding resolved; the unknown key was silently ignored.
        assert_eq!(
            parsed.get(HotkeyId::RecordClipboard),
            Some(&Accelerator::default_for(HotkeyId::RecordClipboard))
        );
        // Unspecified-but-known ids (absent from the map) are unbound, not failures.
        assert_eq!(parsed.get(HotkeyId::RecordShell), None);
        assert!(parsed.parse_failures.is_empty());
    }

    #[test]
    fn serialize_writes_null_for_cleared_bindings() {
        let bindings = vec![
            binding(
                HotkeyId::RecordClipboard,
                Some(Accelerator::default_for(HotkeyId::RecordClipboard)),
            ),
            binding(HotkeyId::RecordShell, None), // cleared
        ];
        let json = serialize_envelope(&bindings);
        // The cleared id is written as null; the omitted ids are also null.
        assert!(json.contains("\"record_shell\":null"));
        assert!(json.contains("\"correct_last\":null"));
        // Re-parsing yields the cleared binding back (and no reset/failures).
        let parsed = parse_envelope(Some(&json));
        assert!(!parsed.reset);
        assert_eq!(parsed.get(HotkeyId::RecordShell), None);
    }
}
