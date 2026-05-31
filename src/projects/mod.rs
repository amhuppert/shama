//! Project context: `voice.json` parsing, `registry.toml` reading, and the
//! § 4.0.4 config-resolution algorithm.
//!
//! Module layout pinned by `ARCHITECTURE.md` ("projects/"). The mtime cache
//! (`cache.rs`) is an L2 concern and lands later; L1 ships the pure parsing +
//! resolution logic with colocated unit tests.

pub mod registry;
pub mod resolve;
pub mod voice_json;

pub use registry::{parse_registry, RawProject, RawRegistry, RegistryReadResult, ValidProject};
pub use resolve::{
    expand_path, resolve_snapshot, FileReader, LayerInput, OsFileReader, ResolveInputs,
};
pub use voice_json::VoiceJson;
