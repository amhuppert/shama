//! Shama — voice transcription GUI (OpenAI transcribe + Claude CLI cleanup).
//!
//! Single binary crate. This `lib.rs` re-exports the modules so integration
//! tests in `tests/` can drive the crate (per `ARCHITECTURE.md`).
//!
//! Layering (bottom-up; `ARCHITECTURE.md` "Build layers"):
//! - **L0 (this layer):** [`error`], [`config`], [`domain`], [`backends`]
//!   traits + DTOs, [`platform`] traits + proxy + Noop fallbacks, [`history`]
//!   schema + models, [`ui::theme`].
//! - L1–L5 add their own `pub mod` lines below as they land (prompts, audio,
//!   projects, history store/queries, actor, server, ui widgets/viewports,
//!   platform/macos). They are intentionally absent here until implemented so
//!   the workspace stays green at every layer boundary.

pub mod actor;
pub mod audio;
pub mod backends;
pub mod bootstrap;
pub mod config;
pub mod domain;
pub mod error;
pub mod history;
pub mod platform;
pub mod projects;
pub mod prompts;
pub mod server;
pub mod ui;

pub use error::{AppError, Result};
