//! Project registry parsing, catalog publication, and immutable recording snapshots.

pub mod registry;
pub mod resolve;
pub mod voice_json;

pub use registry::{parse_registry, RawProject, RawRegistry, RegistryReadResult, ValidProject};
pub use resolve::{
    expand_path, resolve_snapshot, FileReader, LayerInput, OsFileReader, ResolveInputs,
};
pub use voice_json::VoiceJson;

pub mod catalog;
pub use catalog::ProjectCatalog;
