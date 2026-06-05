//! Shared `egui_kittest` harness used by every Tier-1 UI test file
//! (`ui_correction`, `ui_indicator`, `ui_history`, …). Factored out of
//! `ui_correction.rs` once a second surface needed the exact same setup (see the
//! ui-harness skill, Workflow B step 1: "don't copy-paste a third time").
//!
//! Included from each test crate with `mod ui_harness;` — cargo treats a
//! subdirectory of `tests/` as a plain module, not its own test binary.
//!
//! Each test file uses a different subset of these exports (only `ui_correction`
//! drives interactions), so unused-in-this-crate items are expected.
#![allow(dead_code)]

use egui_kittest::Harness;

/// `pixels_per_point` for snapshot tests: 2× for retina-crisp, agent-legible PNGs.
pub const SNAPSHOT_PPP: f32 = 2.0;
/// `pixels_per_point` for interaction tests: must be 1.0. egui scales the
/// AccessKit bounds it emits by `pixels_per_point`, but `kittest` feeds
/// `node.rect().center()` back as *logical* pointer coordinates — so at any
/// ppp ≠ 1.0 simulated clicks land at the wrong place and never register.
pub const INTERACTION_PPP: f32 = 1.0;

/// Build a [`Harness`] that hosts a surface exactly the way the real app does:
/// a full-bleed [`egui::CentralPanel`] inside a fixed-size viewport, with the
/// Shama design system installed. Mirrors `main.rs`'s viewports so the
/// screenshot is faithful to production layout (the `right_to_left` header/footer
/// anchor to the real window width instead of overflowing an unbounded panel).
///
/// The brand theme (fonts/visuals/spacing) must be on the [`egui::Context`]
/// before any surface lays out text in a named brand family, so we install it on
/// the first frame and skip drawing that frame (named families don't exist until
/// `set_fonts` lands); [`Harness::run`] then loops until the themed UI settles.
pub fn themed_harness<'a>(
    size: egui::Vec2,
    pixels_per_point: f32,
    mut draw: impl FnMut(&mut egui::Ui) + 'a,
) -> Harness<'a> {
    let mut installed = false;
    #[allow(deprecated)] // ctx-based `build` is the only entry that exposes a CentralPanel
    let mut harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(pixels_per_point)
        .build(move |ctx| {
            if !installed {
                shama::ui::theme::install_theme(ctx);
                installed = true;
                ctx.request_repaint();
                return;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(shama::ui::theme::bg::SURFACE))
                .show(ctx, |ui| draw(ui));
        });
    harness.run();
    harness
}
