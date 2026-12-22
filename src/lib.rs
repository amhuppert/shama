//! Shama — voice transcription GUI (OpenAI transcribe + Claude CLI cleanup).
//!
//! Single binary crate. This `lib.rs` re-exports the modules so integration
//! tests in `tests/` can drive the crate (per `ARCHITECTURE.md`).
//!
//! The actor owns pipeline state; backends handle transport; history owns durable
//! queries; the eframe shell renders projections and forwards user intents.

pub mod actor;
pub mod audio;
pub mod backends;
pub mod bootstrap;
pub mod config;
pub mod dictation;
pub mod domain;
pub mod error;
pub mod history;
pub mod platform;
pub mod projects;
pub mod prompts;
pub mod server;
pub mod ui;

pub use error::{AppError, Result};
