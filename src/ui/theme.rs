//! Design tokens → egui. The **visual truth** (CLAUDE.md): every color, radius,
//! spacing step, and shadow here is a direct translation of the Claude Design
//! handoff tokens in `shama-handoff/project/assets/cc/colors_and_type.css` and
//! `voice/voice-gui.css`.
//!
//! The handoff is explicit that egui can only paint flat fills, 1px borders,
//! radii 4/6/10/pill, feathered shadows (incl. a cyan glow), custom fonts, and
//! cheap shapes — so this module sticks to exactly those primitives.
//!
//! Entry points: [`make_visuals`] builds [`egui::Visuals`]; [`install_theme`]
//! installs visuals + fonts + spacing onto an [`egui::Context`].

use egui::epaint::Shadow;
use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke};

// ===========================================================================
// Palette — colors_and_type.css :root, translated to Color32.
// `from_rgb` and `from_rgba_unmultiplied_const` are const, so these are
// compile-time constants.
// ===========================================================================

/// Background elevation scale (6 levels, low → high).
pub mod bg {
    use super::Color32;
    /// `--bg-void` #06090f — page background only.
    pub const VOID: Color32 = Color32::from_rgb(0x06, 0x09, 0x0f);
    /// `--bg-base` #0b1019 — recessed: inputs, code blocks, idle cards.
    pub const BASE: Color32 = Color32::from_rgb(0x0b, 0x10, 0x19);
    /// `--bg-surface` #111825 — default surfaces: cards, panels, modals.
    pub const SURFACE: Color32 = Color32::from_rgb(0x11, 0x18, 0x25);
    /// `--bg-raised` #172033 — tooltips, chips, active card surface.
    pub const RAISED: Color32 = Color32::from_rgb(0x17, 0x20, 0x33);
    /// `--bg-elevated` #1a2740 — hover on items in surfaces.
    pub const ELEVATED: Color32 = Color32::from_rgb(0x1a, 0x27, 0x40);
    /// `--bg-hover` #1c2841 — hover on surface-level elements.
    pub const HOVER: Color32 = Color32::from_rgb(0x1c, 0x28, 0x41);
}

/// Border intensities (4).
pub mod border {
    use super::Color32;
    /// `--border-dim` #141d2e.
    pub const DIM: Color32 = Color32::from_rgb(0x14, 0x1d, 0x2e);
    /// `--border-subtle` #1a2338.
    pub const SUBTLE: Color32 = Color32::from_rgb(0x1a, 0x23, 0x38);
    /// `--border-default` #243048.
    pub const DEFAULT: Color32 = Color32::from_rgb(0x24, 0x30, 0x48);
    /// `--border-strong` #2e3d5c — hover/focus only, never at rest.
    pub const STRONG: Color32 = Color32::from_rgb(0x2e, 0x3d, 0x5c);
}

/// Accent colors and glow tints.
pub mod accent {
    use super::Color32;
    /// `--cyan` #00e5ff — primary brand / `--accent`.
    pub const CYAN: Color32 = Color32::from_rgb(0x00, 0xe5, 0xff);
    /// `--cyan-dim` #00b8cc.
    pub const CYAN_DIM: Color32 = Color32::from_rgb(0x00, 0xb8, 0xcc);
    /// `--amber` #ffb300 — warning / user-authored.
    pub const AMBER: Color32 = Color32::from_rgb(0xff, 0xb3, 0x00);
    pub const AMBER_DIM: Color32 = Color32::from_rgb(0xcc, 0x8f, 0x00);
    /// `--green` #00e676 — ready / success.
    pub const GREEN: Color32 = Color32::from_rgb(0x00, 0xe6, 0x76);
    pub const GREEN_DIM: Color32 = Color32::from_rgb(0x00, 0xb8, 0x5c);
    /// `--violet` #c77dff — pairs with cyan; shell-mode badge.
    pub const VIOLET: Color32 = Color32::from_rgb(0xc7, 0x7d, 0xff);
    pub const VIOLET_DIM: Color32 = Color32::from_rgb(0xb1, 0x5f, 0xff);
    /// `--blue` #448aff — rare; reserved.
    pub const BLUE: Color32 = Color32::from_rgb(0x44, 0x8a, 0xff);
    pub const BLUE_DIM: Color32 = Color32::from_rgb(0x29, 0x79, 0xff);
    /// `--red` #ff3d5a — danger / errors.
    pub const RED: Color32 = Color32::from_rgb(0xff, 0x3d, 0x5a);
    pub const RED_DIM: Color32 = Color32::from_rgb(0xcc, 0x31, 0x48);
    /// `--red-text` #e8506c — WCAG-AA red for body text on dark bg.
    pub const RED_TEXT: Color32 = Color32::from_rgb(0xe8, 0x50, 0x6c);
}

/// Glow tints (semi-transparent; unmultiplied to match CSS rgba()).
pub mod glow {
    use super::Color32;
    /// `--cyan-glow` rgba(0,229,255,0.15) → alpha 38.
    pub const CYAN: Color32 = Color32::from_rgba_unmultiplied_const(0x00, 0xe5, 0xff, 38);
    /// `--cyan-glow-strong` rgba(0,229,255,0.30) → alpha 77.
    pub const CYAN_STRONG: Color32 = Color32::from_rgba_unmultiplied_const(0x00, 0xe5, 0xff, 77);
    /// `--cyan-glow-text` rgba(0,229,255,0.60) → alpha 153.
    pub const CYAN_TEXT: Color32 = Color32::from_rgba_unmultiplied_const(0x00, 0xe5, 0xff, 153);
    /// voice-gui `--glow-live` rgba(0,229,255,0.22) → alpha 56.
    pub const LIVE: Color32 = Color32::from_rgba_unmultiplied_const(0x00, 0xe5, 0xff, 56);
    /// voice-gui `--glow-idle` rgba(0,229,255,0.06) → alpha 15.
    pub const IDLE: Color32 = Color32::from_rgba_unmultiplied_const(0x00, 0xe5, 0xff, 15);
    /// `--amber-glow` rgba(255,179,0,0.15) → alpha 38.
    pub const AMBER: Color32 = Color32::from_rgba_unmultiplied_const(0xff, 0xb3, 0x00, 38);
    /// `--green-glow` rgba(0,230,118,0.15) → alpha 38.
    pub const GREEN: Color32 = Color32::from_rgba_unmultiplied_const(0x00, 0xe6, 0x76, 38);
    /// `--red-glow` rgba(255,61,90,0.12) → alpha 31.
    pub const RED: Color32 = Color32::from_rgba_unmultiplied_const(0xff, 0x3d, 0x5a, 31);
}

/// Text levels (4).
pub mod text {
    use super::Color32;
    /// `--text-primary` #dce2f0.
    pub const PRIMARY: Color32 = Color32::from_rgb(0xdc, 0xe2, 0xf0);
    /// `--text-secondary` #7b899f.
    pub const SECONDARY: Color32 = Color32::from_rgb(0x7b, 0x89, 0x9f);
    /// `--text-tertiary` #738699.
    pub const TERTIARY: Color32 = Color32::from_rgb(0x73, 0x86, 0x99);
    /// `--text-inverse` #06090f.
    pub const INVERSE: Color32 = Color32::from_rgb(0x06, 0x09, 0x0f);
}

// ===========================================================================
// Spacing scale (px) — colors_and_type.css `--space-*`.
// ===========================================================================

pub mod space {
    pub const XS2: f32 = 2.0; // --space-2xs
    pub const XS: f32 = 4.0; // --space-xs
    pub const SM: f32 = 8.0; // --space-sm
    pub const MD: f32 = 12.0; // --space-md
    pub const LG: f32 = 16.0; // --space-lg
    pub const XL: f32 = 24.0; // --space-xl
    pub const XL2: f32 = 32.0; // --space-2xl
    pub const XL3: f32 = 48.0; // --space-3xl
}

// ===========================================================================
// Radii — only 3 (+ pill), colors_and_type.css `--radius-*`.
// ===========================================================================

pub mod radius {
    /// `--radius-sm` 4px.
    pub const SM: u8 = 4;
    /// `--radius-md` 6px.
    pub const MD: u8 = 6;
    /// `--radius-lg` 10px.
    pub const LG: u8 = 10;
    /// Pill / fully-rounded controls (`border-radius: 9999px`).
    pub const PILL: u8 = 255;
}

/// `--topbar-height` 48px.
pub const TOPBAR_HEIGHT: f32 = 48.0;

// ===========================================================================
// Shadows — voice-gui.css, mapped to epaint::Shadow (offset/blur/spread/color).
// CSS negative spread cannot be represented (spread is u8), so we use spread 0
// and a blur tuned to read the same on dark surfaces.
// ===========================================================================

/// Translate a CSS-ish drop shadow to an epaint [`Shadow`].
const fn shadow(offset_y: i8, blur: u8, color: Color32) -> Shadow {
    Shadow {
        offset: [0, offset_y],
        blur,
        spread: 0,
        color,
    }
}

/// `--shadow-window`: `0 18px 50px -12px rgba(0,0,0,0.65)`.
pub fn shadow_window() -> Shadow {
    shadow(18, 38, Color32::from_rgba_unmultiplied(0, 0, 0, 166))
}

/// `--shadow-pill`: `0 10px 30px -8px rgba(0,0,0,0.6)`.
pub fn shadow_pill() -> Shadow {
    shadow(10, 22, Color32::from_rgba_unmultiplied(0, 0, 0, 153))
}

/// `--shadow-pop`: `0 14px 36px -10px rgba(0,0,0,0.6)`.
pub fn shadow_pop() -> Shadow {
    shadow(14, 26, Color32::from_rgba_unmultiplied(0, 0, 0, 153))
}

/// Live-recording cyan glow on the pill (`0 0 24px -4px var(--glow-live)`).
/// Used by the indicator widget; not part of the window shadow.
pub fn glow_pill_live() -> Shadow {
    Shadow {
        offset: [0, 0],
        blur: 20,
        spread: 0,
        color: glow::LIVE,
    }
}

// ===========================================================================
// Font family aliases.
// ===========================================================================

/// Named family alias for display headings (`--font-display`, Anybody).
pub const FAMILY_DISPLAY: &str = "shama-display";
/// Named family alias for body text (`--font-body`, Manrope).
pub const FAMILY_BODY: &str = "shama-body";
/// Named family alias for monospace UI (`--font-mono`, Geist Mono).
pub const FAMILY_MONO: &str = "shama-mono";

/// Candidate on-disk locations for the bundled brand fonts. If a file is
/// present it is loaded; otherwise the alias falls back to a built-in egui font
/// so the named families always resolve (per L0 instructions).
fn font_file(name: &str) -> Option<Vec<u8>> {
    // Look relative to the executable's resources and the repo handoff dir.
    let candidates = [
        std::path::PathBuf::from("assets/fonts").join(name),
        std::path::PathBuf::from("shama-handoff/project/assets/cc/fonts").join(name),
    ];
    for c in candidates {
        if let Ok(bytes) = std::fs::read(&c) {
            return Some(bytes);
        }
    }
    None
}

/// Build [`FontDefinitions`] with the three named brand aliases.
///
/// Real font files are loaded when present under `assets/fonts/`. When absent,
/// each alias maps onto an egui built-in family (Geist Mono → Monospace,
/// Anybody/Manrope → Proportional) so layout code can always reference the
/// named families without a hard dependency on shipping the fonts.
pub fn make_fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();

    // Attempt to load real brand fonts; record (alias, owned font_data key)
    // for any that loaded so we can prepend them to that alias's stack.
    let mut loaded: Vec<(&'static str, String)> = Vec::new();
    let brand = [
        (FAMILY_DISPLAY, "Anybody-Regular.ttf"),
        (FAMILY_BODY, "Manrope-Regular.ttf"),
        (FAMILY_MONO, "GeistMono-Regular.ttf"),
    ];
    for (alias, file) in brand {
        if let Some(bytes) = font_file(file) {
            let key = format!("{alias}-file");
            fonts.font_data.insert(
                key.clone(),
                std::sync::Arc::new(FontData::from_owned(bytes)),
            );
            loaded.push((alias, key));
        }
    }

    // Resolve each alias: prefer its loaded file, else fall back to built-ins.
    for alias in [FAMILY_DISPLAY, FAMILY_BODY, FAMILY_MONO] {
        let family = FontFamily::Name(alias.into());
        let mut stack: Vec<String> = Vec::new();
        if let Some((_, key)) = loaded.iter().find(|(a, _)| *a == alias) {
            stack.push(key.clone());
        }
        // Fallback chain: monospace alias falls back to Monospace built-ins,
        // the others to Proportional built-ins, then to the opposite as a final
        // guard so glyphs always render.
        let (primary_builtin, secondary_builtin) = if alias == FAMILY_MONO {
            (FontFamily::Monospace, FontFamily::Proportional)
        } else {
            (FontFamily::Proportional, FontFamily::Monospace)
        };
        if let Some(b) = fonts.families.get(&primary_builtin) {
            stack.extend(b.iter().cloned());
        }
        if let Some(b) = fonts.families.get(&secondary_builtin) {
            stack.extend(b.iter().cloned());
        }
        fonts.families.insert(family, stack);
    }

    fonts
}

// ===========================================================================
// Visuals.
// ===========================================================================

fn stroke(width: f32, color: Color32) -> Stroke {
    Stroke { width, color }
}

/// Build the dark [`egui::Visuals`] from the elevation/border/accent palette.
///
/// Mapping: window/panel fills use `--bg-surface`; the recessed extreme
/// (inputs/code) uses `--bg-base`; widget backgrounds step through the
/// elevation scale; borders use the 4-intensity scale (strong only on
/// hover/active); selection/hyperlink use cyan; window shadow uses
/// `--shadow-window`.
pub fn make_visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();

    v.dark_mode = true;
    v.override_text_color = Some(text::PRIMARY);
    v.panel_fill = bg::SURFACE;
    v.window_fill = bg::SURFACE;
    v.window_stroke = stroke(1.0, border::SUBTLE);
    v.window_corner_radius = CornerRadius::same(radius::LG);
    v.window_shadow = shadow_window();
    v.popup_shadow = shadow_pop();
    v.extreme_bg_color = bg::BASE; // text edits, code blocks (`--bg-base`)
    v.faint_bg_color = bg::RAISED; // zebra striping / faint fills (`--bg-raised`)
    v.hyperlink_color = accent::CYAN;

    // Selection (`::selection` cyan tint + cyan stroke).
    v.selection.bg_fill = glow::LIVE;
    v.selection.stroke = stroke(1.0, accent::CYAN);

    // Widget elevation steps.
    // Non-interactive: flat surface text, dim border.
    v.widgets.noninteractive.bg_fill = bg::SURFACE;
    v.widgets.noninteractive.weak_bg_fill = bg::SURFACE;
    v.widgets.noninteractive.bg_stroke = stroke(1.0, border::SUBTLE);
    v.widgets.noninteractive.fg_stroke = stroke(1.0, text::SECONDARY);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(radius::MD);

    // Inactive (rest): recessed input bg, default border, primary text.
    v.widgets.inactive.bg_fill = bg::BASE;
    v.widgets.inactive.weak_bg_fill = bg::BASE;
    v.widgets.inactive.bg_stroke = stroke(1.0, border::DEFAULT);
    v.widgets.inactive.fg_stroke = stroke(1.0, text::PRIMARY);
    v.widgets.inactive.corner_radius = CornerRadius::same(radius::MD);
    v.widgets.inactive.expansion = 0.0;

    // Hovered: elevated bg, strong border (hover/focus only), primary text.
    v.widgets.hovered.bg_fill = bg::ELEVATED;
    v.widgets.hovered.weak_bg_fill = bg::HOVER;
    v.widgets.hovered.bg_stroke = stroke(1.0, border::STRONG);
    v.widgets.hovered.fg_stroke = stroke(1.0, text::PRIMARY);
    v.widgets.hovered.corner_radius = CornerRadius::same(radius::MD);
    v.widgets.hovered.expansion = 1.0;

    // Active (pressed/focused): cyan-tinted, cyan border, primary text.
    v.widgets.active.bg_fill = bg::RAISED;
    v.widgets.active.weak_bg_fill = bg::RAISED;
    v.widgets.active.bg_stroke = stroke(1.0, accent::CYAN);
    v.widgets.active.fg_stroke = stroke(1.0, text::PRIMARY);
    v.widgets.active.corner_radius = CornerRadius::same(radius::MD);
    v.widgets.active.expansion = 1.0;

    // Open (combo boxes / menus): raised bg, default border.
    v.widgets.open.bg_fill = bg::RAISED;
    v.widgets.open.weak_bg_fill = bg::RAISED;
    v.widgets.open.bg_stroke = stroke(1.0, border::DEFAULT);
    v.widgets.open.fg_stroke = stroke(1.0, text::PRIMARY);
    v.widgets.open.corner_radius = CornerRadius::same(radius::MD);

    v
}

/// Install the full theme onto a context: fonts (named brand aliases), visuals,
/// and the spacing scale. Call once per [`egui::Context`] (main + each
/// viewport) so all surfaces share the design system.
pub fn install_theme(ctx: &egui::Context) {
    ctx.set_fonts(make_fonts());
    ctx.set_visuals(make_visuals());
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(space::SM, space::SM);
        style.spacing.button_padding = egui::vec2(space::MD, space::SM);
        style.spacing.menu_margin = egui::Margin::same(space::SM as i8);
        style.spacing.window_margin = egui::Margin::same(space::LG as i8);
        // Match the design's tight default radii.
        style.visuals.window_corner_radius = CornerRadius::same(radius::LG);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_matches_css_hexes() {
        assert_eq!(bg::VOID, Color32::from_rgb(6, 9, 15));
        assert_eq!(bg::SURFACE, Color32::from_rgb(17, 24, 37));
        assert_eq!(accent::CYAN, Color32::from_rgb(0, 229, 255));
        assert_eq!(accent::VIOLET, Color32::from_rgb(199, 125, 255));
        assert_eq!(text::PRIMARY, Color32::from_rgb(220, 226, 240));
        assert_eq!(border::STRONG, Color32::from_rgb(46, 61, 92));
    }

    #[test]
    fn glow_alphas_match_css_opacities() {
        // 0.15*255 ≈ 38, 0.30 ≈ 77, 0.60 ≈ 153, 0.22 ≈ 56, 0.06 ≈ 15.
        assert_eq!(glow::CYAN, Color32::from_rgba_unmultiplied(0, 229, 255, 38));
        assert_eq!(glow::CYAN_STRONG.a(), 77);
        assert_eq!(glow::CYAN_TEXT.a(), 153);
        assert_eq!(glow::LIVE.a(), 56);
        assert_eq!(glow::IDLE.a(), 15);
    }

    #[test]
    fn radii_are_4_6_10() {
        assert_eq!(radius::SM, 4);
        assert_eq!(radius::MD, 6);
        assert_eq!(radius::LG, 10);
    }

    #[test]
    fn spacing_scale_matches_tokens() {
        assert_eq!(space::XS2, 2.0);
        assert_eq!(space::MD, 12.0);
        assert_eq!(space::XL, 24.0);
        assert_eq!(space::XL3, 48.0);
        assert_eq!(TOPBAR_HEIGHT, 48.0);
    }

    #[test]
    fn shadows_are_downward_and_feathered() {
        let w = shadow_window();
        assert_eq!(w.offset, [0, 18]);
        assert!(w.blur > 0);
        let p = shadow_pill();
        assert_eq!(p.offset[1], 10);
        let g = glow_pill_live();
        // Cyan glow is centered (no offset) and tinted cyan.
        assert_eq!(g.offset, [0, 0]);
        assert_eq!(g.color, glow::LIVE);
    }

    #[test]
    fn visuals_use_surface_and_cyan() {
        let v = make_visuals();
        assert!(v.dark_mode);
        assert_eq!(v.panel_fill, bg::SURFACE);
        assert_eq!(v.window_fill, bg::SURFACE);
        assert_eq!(v.extreme_bg_color, bg::BASE);
        assert_eq!(v.hyperlink_color, accent::CYAN);
        assert_eq!(v.override_text_color, Some(text::PRIMARY));
        assert_eq!(v.window_corner_radius, CornerRadius::same(radius::LG));
        // Active widgets get the cyan focus stroke.
        assert_eq!(v.widgets.active.bg_stroke.color, accent::CYAN);
        // Strong border reserved for hover, not rest.
        assert_eq!(v.widgets.inactive.bg_stroke.color, border::DEFAULT);
        assert_eq!(v.widgets.hovered.bg_stroke.color, border::STRONG);
    }

    #[test]
    fn fonts_expose_named_brand_families() {
        let f = make_fonts();
        for alias in [FAMILY_DISPLAY, FAMILY_BODY, FAMILY_MONO] {
            let fam = FontFamily::Name(alias.into());
            let stack = f.families.get(&fam).expect("alias family must exist");
            // Each alias resolves to at least one concrete font (built-in
            // fallback when the brand file is not bundled).
            assert!(!stack.is_empty(), "empty font stack for {alias}");
        }
    }
}
