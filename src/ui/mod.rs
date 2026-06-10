//! egui UI layer. The **visual truth** lives in [`theme`]; [`widgets`] holds the
//! shared primitives, and the viewports ([`indicator`], [`toast`], [`history`],
//! [`correction`], [`setup`]) + [`tray`] + the [`repaint`] pump build the
//! surfaces on top. All surfaces emit [`crate::domain::commands::Command`]s to
//! the actor and read [`crate::domain::state::AppState`] — never a backend
//! directly (spec § 5.6).

pub mod theme;
pub mod widgets;

pub mod icons;

pub mod confirm;
pub mod correction;
pub mod history;
pub mod indicator;
pub mod repaint;
pub mod setup;
pub mod toast;
pub mod tray;
pub mod viewmodel;
