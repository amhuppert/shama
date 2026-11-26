//! Shared UI primitives — the **visual truth** translated into egui draw calls.
//!
//! Every widget here maps 1:1 to a class in the Claude Design handoff
//! (`voice/voice-gui.css`, `voice/windows.css`, `voice/pill.css`) and the
//! "Shama Implementation Handoff" §15 *Shared primitives* table. Colors, radii,
//! spacing, and fonts come exclusively from [`crate::ui::theme`] — no widget
//! introduces a new hex, radius, or font (handoff §02).
//!
//! The module is split in two:
//! - **Pure helpers** (formatting, truncation, mm:ss timer, search matching,
//!   keycap splitting) — these have no egui dependency and are unit-tested
//!   colocated below (the UI is otherwise hard to unit-test, so per the L4
//!   brief these helpers carry the test weight).
//! - **egui widgets** (buttons, chips, status dots, keycaps, the 28-bar level
//!   meter, the processing spinner, section labels, text fields) — thin drawing
//!   functions over [`egui::Ui`]/[`egui::Painter`].

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use super::theme::{self, accent, bg, border, glow, radius, text};

// ===========================================================================
// Type scale — handoff §04 "Type ramp (computed px at 15px root)".
// rem × 15 = px. Centralized so every surface uses the same sizes.
// ===========================================================================

/// Font sizes in px (rem×15), named for the handoff §04 ramp.
pub mod font {
    /// Hero title — Anybody 800 · 2.5rem (setup welcome). Handoff uses 1.5rem
    /// for the in-window hero (`.setup-hero h1`), so that is `HERO`.
    pub const HERO: f32 = 22.5; // 1.5rem
    /// Window title — Anybody 700 · 0.98rem.
    pub const WIN_TITLE: f32 = 14.7;
    /// Phase label / button text — Geist Mono 600 · 0.78rem.
    pub const BODY_MONO: f32 = 11.7;
    /// Slightly larger field text — 0.8rem.
    pub const FIELD: f32 = 12.0;
    /// Transcript prose body — Manrope 400 · 0.86rem.
    pub const PROSE: f32 = 12.9;
    /// Section label — Geist Mono 600 · 0.66rem · UPPER.
    pub const LABEL: f32 = 9.9;
    /// Timestamp / hint floor — 0.7rem.
    pub const HINT: f32 = 10.5;
    /// Keycap glyph — mono 600 · 0.84rem (rebind/hero), 0.78rem (menu hints).
    pub const KEYCAP: f32 = 12.6;
    pub const KEYCAP_MENU: f32 = 11.7;
    /// Sub-label / chip — 0.68rem.
    pub const CHIP: f32 = 10.2;
}

/// A mono [`FontId`] at `px` using the brand mono family alias.
pub fn mono(px: f32) -> FontId {
    FontId::new(px, FontFamily::Name(theme::FAMILY_MONO.into()))
}
/// A body/prose [`FontId`] at `px` (Manrope alias).
pub fn body(px: f32) -> FontId {
    FontId::new(px, FontFamily::Name(theme::FAMILY_BODY.into()))
}
/// A display [`FontId`] at `px` (Anybody alias).
pub fn display(px: f32) -> FontId {
    FontId::new(px, FontFamily::Name(theme::FAMILY_DISPLAY.into()))
}

// ===========================================================================
// Pure helpers (no egui) — unit-tested below.
// ===========================================================================

/// Format an elapsed duration as the pill timer `m:ss` (handoff §07 "elapsed",
/// tabular). The pill never reflows because the seconds are always 2 digits and
/// the mono family is tabular. Minutes are not zero-padded (`0:00`, `12:34`).
pub fn format_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

/// Truncate `s` to at most `max` characters (Unicode scalar values), appending
/// a single-character ellipsis `…` when truncation happened. Used for the pill
/// project name and other one-line ellipsized slots (handoff §07 "project ·
/// ellipsis"). `max` counts the visible glyphs *including* the ellipsis.
pub fn truncate_ellipsis(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    // Reserve one slot for the ellipsis.
    let keep = max.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

/// Lower-case, trimmed haystack/needle membership test used by the History
/// search box (handoff §10: "searches transcripts + instructions + revisions").
/// Returns `true` when `needle` is empty (no filter) or is a case-insensitive
/// substring of `haystack`. This is *substring containment*, not a regex — the
/// search field never interprets metacharacters, so no escaping is required;
/// the dedicated [`escape_search_display`] only sanitizes for *display*.
pub fn search_matches(haystack: &str, needle: &str) -> bool {
    let n = needle.trim().to_lowercase();
    if n.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&n)
}

/// Sanitize a raw search query for safe one-line display in UI chrome (e.g. an
/// empty-state "no matches for …" echo): collapse internal whitespace/newlines
/// to single spaces and trim. Prevents a pasted multi-line query from breaking
/// the layout. The *matching* itself always uses the raw query via
/// [`search_matches`]; this only affects rendering.
pub fn escape_search_display(query: &str) -> String {
    let collapsed: String = query.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
}

/// Split a hotkey accelerator into its individual cap glyphs for the keycap
/// strip (handoff §15: "Always render each modifier and the key as a *separate*
/// cap … never a run like `⌃⌥R`"). Accepts both glyph runs (`"⌃⌥R"`,
/// `"⌘Q"`) and the spec's symbol+word forms; modifier glyphs are split off one
/// at a time and the remainder (a word like `Space` or a single key) becomes
/// the final cap.
pub fn split_keycaps(combo: &str) -> Vec<String> {
    const MODS: [char; 5] = ['⌃', '⌥', '⇧', '⌘', '⎈'];
    let mut caps = Vec::new();
    let mut rest = combo.trim();
    if rest.contains('+') {
        return rest
            .split('+')
            .filter(|cap| !cap.is_empty())
            .map(str::to_owned)
            .collect();
    }
    loop {
        let mut chars = rest.chars();
        match chars.next() {
            Some(c) if MODS.contains(&c) => {
                caps.push(c.to_string());
                rest = chars.as_str();
            }
            Some(_) => {
                // The remainder is a single key or a word (e.g. "Space", "R").
                if !rest.is_empty() {
                    caps.push(rest.to_string());
                }
                break;
            }
            None => break,
        }
    }
    caps
}

/// Whether a key glyph should render as a "wide" cap (word keys like `Space`,
/// `Esc`, `Tab`). Single characters are square caps (handoff §15 / `.tm-key`).
pub fn is_wide_keycap(cap: &str) -> bool {
    cap.chars().count() > 1
}

// ===========================================================================
// Button variants — handoff §15 "Buttons" + voice-gui.css `.btn*`.
// ===========================================================================

/// Visual variant for [`button`]. Maps to the `.btn`, `.btn-primary`,
/// `.btn-ghost`, `.btn-danger` classes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BtnVariant {
    /// `.btn` — bg-raised, default border, primary text.
    Default,
    /// `.btn-primary` — cyan fill, inverse text, cyan glow ring.
    Primary,
    /// `.btn-ghost` — transparent, secondary text.
    Ghost,
    /// `.btn-danger` — red-text, hover red tint.
    Danger,
}

/// Button size — `.btn` (default) vs `.btn-sm`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BtnSize {
    Default,
    Small,
}

/// Draw a labelled button matching the design `.btn*` classes and return its
/// [`Response`]. `enabled == false` drops to 40% opacity (`.btn:disabled`) and
/// does not report clicks.
pub fn button(
    ui: &mut Ui,
    label: &str,
    variant: BtnVariant,
    size: BtnSize,
    enabled: bool,
) -> Response {
    let (px, pad) = match size {
        BtnSize::Default => (font::BODY_MONO, Vec2::new(13.0, 7.0)),
        BtnSize::Small => (10.8, Vec2::new(9.0, 4.0)), // 0.72rem
    };
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        mono(px),
        Color32::WHITE, // recolored below
    );
    let desired = galley.size() + pad * 2.0;
    let (rect, mut resp) = ui.allocate_exact_size(
        desired,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if !enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::NotAllowed);
    }
    let hovered = enabled && resp.hovered();
    let active = enabled && resp.is_pointer_button_down_on();

    let (fill, stroke, fg) = button_colors(variant, hovered, active);
    let alpha = if enabled { 1.0 } else { 0.4 };

    let painter = ui.painter();
    let cr = CornerRadius::same(radius::MD);
    painter.rect_filled(rect, cr, fade(fill, alpha));
    if stroke.width > 0.0 {
        painter.rect_stroke(
            rect,
            cr,
            Stroke::new(stroke.width, fade(stroke.color, alpha)),
            StrokeKind::Inside,
        );
    }
    // Primary glow ring (cyan), only when enabled (`.btn-primary` box-shadow).
    if variant == BtnVariant::Primary && enabled {
        painter.rect_stroke(
            rect.expand(0.5),
            cr,
            Stroke::new(1.0_f32, glow::CYAN_STRONG),
            StrokeKind::Outside,
        );
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, fade(fg, alpha));
    // Expose the label to the AccessKit tree so the button is reachable by
    // screen readers and by UI-automation harnesses (`egui_kittest` queries by
    // this label). Custom-painted widgets emit no accessibility node otherwise.
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    resp
}

/// Resolve (fill, border-stroke, fg) for a button variant + interaction state.
fn button_colors(variant: BtnVariant, hovered: bool, active: bool) -> (Color32, Stroke, Color32) {
    match variant {
        BtnVariant::Default => {
            let fill = if active {
                bg::HOVER
            } else if hovered {
                bg::ELEVATED
            } else {
                bg::RAISED
            };
            let border_c = if hovered {
                border::STRONG
            } else {
                border::DEFAULT
            };
            (fill, Stroke::new(1.0_f32, border_c), text::PRIMARY)
        }
        BtnVariant::Primary => {
            // Cyan fill; slight brighten on hover (filter brightness in CSS).
            let fill = if hovered {
                brighten(accent::CYAN, 0.08)
            } else {
                accent::CYAN
            };
            (fill, Stroke::NONE, text::INVERSE)
        }
        BtnVariant::Ghost => {
            let fill = if hovered {
                bg::RAISED
            } else {
                Color32::TRANSPARENT
            };
            let border_c = if hovered {
                border::SUBTLE
            } else {
                Color32::TRANSPARENT
            };
            let fg = if hovered {
                text::PRIMARY
            } else {
                text::SECONDARY
            };
            (fill, Stroke::new(1.0_f32, border_c), fg)
        }
        BtnVariant::Danger => {
            let fill = if hovered {
                // rgba(255,61,90,0.10)
                Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 26)
            } else {
                bg::RAISED
            };
            let border_c = if hovered {
                accent::RED_DIM
            } else {
                border::DEFAULT
            };
            (fill, Stroke::new(1.0_f32, border_c), accent::RED_TEXT)
        }
    }
}

// ===========================================================================
// Chips / badges — handoff §15 "Chips" + `.chip*`.
// ===========================================================================

/// Semantic chip tint (`.chip`, `.chip-cyan`, …). `Neutral` is the default
/// secondary chip; `RemovedNeutral` adds the dashed border for removed projects.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChipTint {
    Neutral,
    RemovedNeutral,
    Cyan,
    Amber,
    Green,
    Red,
    Violet,
    /// `(no project)` rendered in tertiary text inside a neutral chip frame.
    Tertiary,
}

impl ChipTint {
    fn colors(self) -> (Color32, Color32, Color32) {
        // (fill, border, text)
        let tint = |c: Color32, fill_a: u8| {
            (
                Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), fill_a),
                Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 77), // ~0.30 border
                c,
            )
        };
        match self {
            ChipTint::Neutral | ChipTint::RemovedNeutral => {
                (bg::RAISED, border::DEFAULT, text::SECONDARY)
            }
            ChipTint::Tertiary => (bg::RAISED, border::DEFAULT, text::TERTIARY),
            // ~6% bg, ~30% border, full-strength text (handoff §15).
            ChipTint::Cyan => tint(accent::CYAN, 15),
            ChipTint::Amber => tint(accent::AMBER, 15),
            ChipTint::Green => tint(accent::GREEN, 15),
            ChipTint::Red => tint(accent::RED_TEXT, 15),
            ChipTint::Violet => tint(accent::VIOLET, 15),
        }
    }
}

/// Draw a pill chip with the given label + tint. Returns its [`Response`] so a
/// caller can detect hover (chips are non-interactive by default).
pub fn chip(ui: &mut Ui, label: &str, tint: ChipTint) -> Response {
    let (fill, border_c, fg) = tint.colors();
    let px = font::CHIP;
    let galley = ui.painter().layout_no_wrap(label.to_string(), mono(px), fg);
    let pad = Vec2::new(8.0, 2.0);
    let desired = galley.size() + pad * 2.0;
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter();
    let cr = CornerRadius::same(radius::PILL);
    painter.rect_filled(rect, cr, fill);
    painter.rect_stroke(rect, cr, Stroke::new(1.0_f32, border_c), StrokeKind::Inside);
    painter.galley(rect.center() - galley.size() / 2.0, galley, fg);
    resp
}

// ===========================================================================
// Status dots — handoff §15 "Status dots" + `.dot*`.
// ===========================================================================

/// Status-dot color/animation kind (`.dot-live`, `.dot-green`, …).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotKind {
    /// Cyan + glow + pulse (`.dot-live`).
    Live,
    Green,
    Amber,
    Red,
    /// Tertiary, no glow (`.dot-idle`).
    Idle,
}

impl DotKind {
    fn color(self) -> Color32 {
        match self {
            DotKind::Live => accent::CYAN,
            DotKind::Green => accent::GREEN,
            DotKind::Amber => accent::AMBER,
            DotKind::Red => accent::RED,
            DotKind::Idle => text::TERTIARY,
        }
    }
    fn glow(self) -> Option<Color32> {
        match self {
            DotKind::Live => Some(glow::CYAN_TEXT),
            DotKind::Green => Some(glow::GREEN),
            DotKind::Amber => Some(glow::AMBER),
            DotKind::Red => Some(glow::RED),
            DotKind::Idle => None,
        }
    }
}

/// Paint an 8px status dot at the center of an allocated 10px square. `time` is
/// `ctx.input(|i| i.time)`; `Live` pulses (opacity 1→0.45, scale 1→0.82 over
/// 1.6s, handoff §05) unless `reduced_motion`.
pub fn status_dot(ui: &mut Ui, kind: DotKind, time: f64, reduced_motion: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    paint_status_dot(ui.painter(), rect.center(), kind, time, reduced_motion);
    resp
}

/// Paint a status dot at an explicit center (used inside the pill header where
/// layout is hand-placed).
pub fn paint_status_dot(
    painter: &egui::Painter,
    center: Pos2,
    kind: DotKind,
    time: f64,
    reduced_motion: bool,
) {
    let base_r = 4.0; // 8px diameter
    let (r, alpha) = if kind == DotKind::Live && !reduced_motion {
        let (s, a) = pulse(time);
        (base_r * s, a)
    } else {
        (base_r, 1.0)
    };
    let col = kind.color();
    if let Some(g) = kind.glow() {
        // Soft glow: a larger, faint disc behind the dot.
        painter.circle_filled(center, r + 3.0, fade(g, alpha));
    }
    painter.circle_filled(center, r, fade(col, alpha));
}

/// Pulse curve for `.dot-live` (handoff §05): returns `(scale, opacity)` where
/// scale oscillates 1→0.82 and opacity 1→0.45 over a 1.6s period.
pub fn pulse(time: f64) -> (f32, f32) {
    // sin-based 0..1 oscillation with a 1.6s period.
    let t = ((time / 1.6) * std::f64::consts::TAU).sin() * 0.5 + 0.5; // 0..1
    let t = t as f32;
    let scale = 0.82 + (1.0 - 0.82) * t;
    let opacity = 0.45 + (1.0 - 0.45) * t;
    (scale, opacity)
}

// ===========================================================================
// Keycaps — handoff §15 "Keycaps" + `.tm-key` / `.kc`.
// ===========================================================================

/// Keycap size: menu hints (~22px) vs rebind/hero caps (30px).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeycapSize {
    Menu,
    Large,
}

/// Draw a single keycap glyph (bg-raised, 1px border with a 2px bottom edge,
/// radius 5–6px, mono 600). `captured` tints it cyan (`.kc.cap`).
pub fn keycap(ui: &mut Ui, glyph: &str, size: KeycapSize, captured: bool) -> Response {
    let (h, min_w, px, pad_x) = match size {
        KeycapSize::Menu => (22.0, 21.0, font::KEYCAP_MENU, 5.0),
        KeycapSize::Large => (30.0, 30.0, font::KEYCAP, 9.0),
    };
    let fg = if captured {
        accent::CYAN
    } else {
        text::PRIMARY
    };
    // macOS modifier symbols (⌃⌥⌘⇧) aren't in egui's built-in fonts (they'd
    // render as tofu □), so paint them as vector icons; other labels (letters,
    // "Space", digits) are plain text.
    let icon = modifier_glyph(glyph);
    let galley = if icon.is_none() {
        Some(ui.painter().layout_no_wrap(glyph.to_string(), mono(px), fg))
    } else {
        None
    };
    let w = match &galley {
        Some(g) => (g.size().x + pad_x * 2.0).max(min_w),
        None => min_w,
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let painter = ui.painter();
    let cr = CornerRadius::same(6);
    painter.rect_filled(rect, cr, bg::RAISED);
    let border_c = if captured {
        Color32::from_rgba_unmultiplied(0x00, 0xe5, 0xff, 77) // 0.3 cyan
    } else {
        border::DEFAULT
    };
    painter.rect_stroke(rect, cr, Stroke::new(1.0_f32, border_c), StrokeKind::Inside);
    // 2px bottom edge (border-bottom-width: 2px).
    let bottom = Rect::from_min_max(
        Pos2::new(rect.left(), rect.bottom() - 2.0),
        rect.right_bottom(),
    );
    painter.rect_filled(bottom, CornerRadius::same(2), border_c);
    match (icon, galley) {
        (Some(g), _) => {
            let isz = px + 2.0;
            super::icons::paint(
                painter,
                g,
                Rect::from_center_size(rect.center(), Vec2::splat(isz)),
                fg,
            );
        }
        (None, Some(g)) => painter.galley(rect.center() - g.size() / 2.0, g, fg),
        (None, None) => {}
    }
    resp
}

/// Maps a macOS modifier symbol to its vector [`super::icons::Glyph`] so keycaps
/// render it as an icon rather than a font glyph (egui's built-in fonts lack
/// ⌃⌥⌘⇧). Non-modifier labels return `None` and render as text.
fn modifier_glyph(label: &str) -> Option<super::icons::Glyph> {
    use super::icons::Glyph;
    Some(match label {
        "⌃" => Glyph::ModCtrl,
        "⌥" => Glyph::ModOption,
        "⌘" => Glyph::ModCommand,
        "⇧" => Glyph::ModShift,
        _ => return None,
    })
}

/// A small ghost icon-button (handoff `.iconbtn`: 28px square, transparent →
/// hover `bg-raised`, `text-secondary` → `text-primary`), painting `glyph` as a
/// vector icon. Used for window close (×) controls so they never tofu.
pub fn ghost_icon_button(ui: &mut Ui, glyph: super::icons::Glyph) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let hovered = resp.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), bg::RAISED);
    }
    let color = if hovered {
        text::PRIMARY
    } else {
        text::SECONDARY
    };
    super::icons::paint(
        ui.painter(),
        glyph,
        Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
        color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Draw a horizontal strip of keycaps for an accelerator string (e.g. `"⌃⌥R"`),
/// splitting via [`split_keycaps`] with a 4–6px gap.
pub fn keycap_strip(ui: &mut Ui, combo: &str, size: KeycapSize, captured: bool) {
    // Force left-to-right: `ui.horizontal` inherits a right-to-left parent's
    // direction (e.g. the rebind row / correction hint), which would reverse the
    // caps to "Space ⌥ ⌃". Keycaps must always read modifiers-first, key-last.
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for cap in split_keycaps(combo) {
            keycap(ui, &cap, size, captured);
        }
    });
}

// ===========================================================================
// Level meter — handoff §07 + pill.css `.meter`. 28 bars.
// ===========================================================================

/// Number of bars in the pill level meter (handoff §07: "28 bars").
pub const METER_BARS: usize = 28;

/// Level-meter animation mode (`.meter.live` vs `.meter.proc`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MeterMode {
    /// Live mic amplitude — cyan bars with a 5px glow, staggered bounce.
    Live,
    /// Processing wave — tertiary bars, low sine wave.
    Processing,
}

/// Per-bar height fraction (0..1) at `time` for bar index `i`, matching the
/// CSS keyframes `vx-bar` (live, 0.6–1.2s stagger) and `vx-wave` (proc, 1.1s
/// low wave). Pure so it is testable; the painter scales it to the meter height.
pub fn meter_bar_fraction(mode: MeterMode, i: usize, time: f64, reduced_motion: bool) -> f32 {
    match mode {
        MeterMode::Live => {
            if reduced_motion {
                return 0.45;
            }
            // Per-bar duration 0.6 + ((i*7)%9)*0.07 s, delay (i*53%90)/100 s.
            let dur = 0.6 + ((i * 7) % 9) as f64 * 0.07;
            let delay = ((i * 53) % 90) as f64 / 100.0;
            let phase = ((time - delay) / dur) * std::f64::consts::TAU;
            // height 4px→15px (≈0.27→1.0), opacity 0.7→1.0.
            let s = (phase.sin() * 0.5 + 0.5) as f32;
            0.27 + (1.0 - 0.27) * s
        }
        MeterMode::Processing => {
            if reduced_motion {
                return 0.3;
            }
            let dur = 1.1;
            let delay = i as f64 * 0.06;
            let phase = ((time - delay) / dur) * std::f64::consts::TAU;
            let s = (phase.sin() * 0.5 + 0.5) as f32;
            // height 4px→10px (≈0.27→0.67).
            0.27 + (0.67 - 0.27) * s
        }
    }
}

/// Bar width + inter-bar gap for an `n`-bar meter spanning `width` px. The Card
/// layout fills the meter (`flex: 1`) with a fixed 2px gap, so the bars take the
/// remaining width: `gap = 2.0; bar_w = (width - gap*(n-1)) / n` (clamped ≥ 0.5).
/// Pure (no painter) so the geometry is unit-tested.
fn meter_bar_geometry(width: f32, n: usize) -> (f32, f32) {
    let gap = 2.0_f32;
    let bar_w = ((width - gap * (n as f32 - 1.0)) / n as f32).max(0.5);
    (bar_w, gap)
}

/// Paint a full-width 28-bar level meter into `rect`. The committed Card layout
/// (`pill.css .pill-c .meter .bar { flex: 1 }`) stretches the bars to **fill**
/// the meter with a fixed 2px gap (see [`meter_bar_geometry`]). Each bar keeps
/// the 2px corner radius and the live cyan glow; height via [`meter_bar_fraction`].
pub fn level_meter(
    painter: &egui::Painter,
    rect: Rect,
    mode: MeterMode,
    time: f64,
    reduced_motion: bool,
) {
    let n = METER_BARS;
    let (bar_w, gap) = meter_bar_geometry(rect.width(), n);
    let (col, glow_c) = match mode {
        MeterMode::Live => (accent::CYAN, Some(glow::LIVE)),
        MeterMode::Processing => (text::TERTIARY, None),
    };
    for i in 0..n {
        let frac = meter_bar_fraction(mode, i, time, reduced_motion);
        let h = (rect.height() * frac).clamp(2.0, rect.height());
        let x = rect.left() + i as f32 * (bar_w + gap);
        let cx = x + bar_w / 2.0;
        let bar = Rect::from_center_size(Pos2::new(cx, rect.center().y), Vec2::new(bar_w, h));
        if let Some(g) = glow_c {
            painter.rect_filled(bar.expand(1.0), CornerRadius::same(2), fade(g, 0.5));
        }
        painter.rect_filled(bar, CornerRadius::same(2), col);
    }
}

// ===========================================================================
// Spinner — handoff §05/§07: 14px ring, 2px, cyan top, 0.8s rotation.
// ===========================================================================

/// Paint a processing spinner (rotating 2px arc, cyan leading edge) centered in
/// a `diameter`-px box. `time` drives the 0.8s rotation; honors `reduced_motion`
/// by holding still (handoff §05).
pub fn spinner(
    painter: &egui::Painter,
    center: Pos2,
    diameter: f32,
    time: f64,
    reduced_motion: bool,
) {
    let r = diameter / 2.0 - 1.0;
    // Track ring.
    painter.circle_stroke(center, r, Stroke::new(2.0_f32, border::STRONG));
    // Rotating cyan arc (~90°), approximated by short segments.
    let t = if reduced_motion {
        0.0
    } else {
        (time / 0.8) % 1.0
    };
    let start = (t as f32) * std::f32::consts::TAU;
    let arc = std::f32::consts::FRAC_PI_2; // 90°
    let steps = 10;
    for s in 0..steps {
        let a0 = start + arc * (s as f32 / steps as f32);
        let a1 = start + arc * ((s + 1) as f32 / steps as f32);
        let p0 = center + Vec2::angled(a0) * r;
        let p1 = center + Vec2::angled(a1) * r;
        painter.line_segment([p0, p1], Stroke::new(2.0_f32, accent::CYAN));
    }
}

// ===========================================================================
// Text helpers — section labels, prose, mono wells.
// ===========================================================================

/// A section/meta label (`.label` / `.cc-section-label`): mono 600, uppercase,
/// tertiary, letter-spaced. egui has no letter-spacing, so we approximate with
/// the uppercase + tertiary color + mono.
pub fn section_label(ui: &mut Ui, label_text: &str) -> Response {
    ui.label(
        RichText::new(label_text.to_uppercase())
            .font(mono(font::LABEL))
            .color(text::TERTIARY),
    )
}

/// A small tertiary hint line (`.corr-hint`, `.meta`).
pub fn hint(ui: &mut Ui, s: &str) -> Response {
    ui.label(
        RichText::new(s)
            .font(mono(font::HINT))
            .color(text::TERTIARY),
    )
}

/// Draw a recessed "text well" frame (`--bg-base`, 1px `--border-subtle`,
/// radius-md, handoff §10/§11) and run `add` inside it; returns the inner rect.
pub fn well<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(bg::BASE)
        .stroke(Stroke::new(1.0_f32, border::SUBTLE))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(egui::Margin::symmetric(11, 9))
        .show(ui, add)
        .inner
}

/// A single-line text field matching `.field` (bg-base, default border,
/// radius-md, cyan focus ring). Returns the [`Response`].
pub fn text_field(ui: &mut Ui, value: &mut String, placeholder: &str) -> Response {
    let edit = egui::TextEdit::singleline(value)
        .font(mono(font::FIELD))
        .text_color(text::PRIMARY)
        .hint_text(RichText::new(placeholder).color(text::TERTIARY))
        .desired_width(f32::INFINITY)
        .margin(egui::Margin::symmetric(11, 8))
        .background_color(bg::BASE);
    let resp = ui.add(edit);
    if resp.has_focus() {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(radius::MD),
            Stroke::new(1.0_f32, accent::CYAN),
            StrokeKind::Inside,
        );
    }
    resp
}

// ===========================================================================
// Color math helpers.
// ===========================================================================

/// Multiply a color's alpha by `factor` (used for disabled 40% states).
pub fn fade(c: Color32, factor: f32) -> Color32 {
    let a = (c.a() as f32 * factor).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Brighten an opaque color toward white by `amount` (0..1) — CSS
/// `filter: brightness()` analog for the primary-button hover.
pub fn brighten(c: Color32, amount: f32) -> Color32 {
    let lift = |v: u8| {
        (v as f32 + (255.0 - v as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(lift(c.r()), lift(c.g()), lift(c.b()))
}

/// Convenience: a window-padding [`egui::Frame`] preset (`--bg-surface`, 1px
/// `--border-default`, radius-lg, window shadow) for the floating viewports
/// (handoff §17 "Windows … solid --bg-surface, window shadow").
pub fn window_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(bg::SURFACE)
        .stroke(Stroke::new(1.0_f32, border::DEFAULT))
        .corner_radius(CornerRadius::same(radius::LG))
        .shadow(theme::shadow_window())
}

/// Spacing re-export for viewport layout code (so surfaces import one module).
pub use super::theme::space as spacing;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_formats_mm_ss_tabular() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(5_000), "0:05");
        assert_eq!(format_elapsed(11_000), "0:11");
        assert_eq!(format_elapsed(65_000), "1:05");
        assert_eq!(format_elapsed(12 * 60_000 + 34_000), "12:34");
        // Sub-second rounds down (timer ticks whole seconds).
        assert_eq!(format_elapsed(5_999), "0:05");
    }

    #[test]
    fn truncate_adds_ellipsis_only_when_needed() {
        assert_eq!(truncate_ellipsis("short", 10), "short");
        assert_eq!(truncate_ellipsis("exactlyten", 10), "exactlyten");
        assert_eq!(truncate_ellipsis("abcdefghijk", 10), "abcdefghi…");
        // Unicode-aware: counts scalar values, not bytes.
        assert_eq!(truncate_ellipsis("héllo wörld", 5), "héll…");
        assert_eq!(truncate_ellipsis("anything", 0), "");
        assert_eq!(truncate_ellipsis("x", 1), "x");
    }

    #[test]
    fn search_is_case_insensitive_substring() {
        assert!(search_matches("Refactor the Registry", "registry"));
        assert!(search_matches("Refactor the Registry", "REFACTOR"));
        assert!(search_matches("anything", "")); // empty = no filter
        assert!(search_matches("anything", "   ")); // whitespace-only = no filter
        assert!(!search_matches("hello world", "xyz"));
    }

    #[test]
    fn search_display_collapses_whitespace() {
        assert_eq!(escape_search_display("a  b\n c\t"), "a b c");
        assert_eq!(escape_search_display("  trim  "), "trim");
        assert_eq!(escape_search_display(""), "");
    }

    #[test]
    fn keycaps_split_into_separate_caps() {
        assert_eq!(split_keycaps("⌃⌥R"), vec!["⌃", "⌥", "R"]);
        assert_eq!(split_keycaps("⌃⌥Space"), vec!["⌃", "⌥", "Space"]);
        assert_eq!(split_keycaps("⌘Q"), vec!["⌘", "Q"]);
        assert_eq!(split_keycaps("Esc"), vec!["Esc"]);
        assert_eq!(split_keycaps("⌃⌥V"), vec!["⌃", "⌥", "V"]);
        assert_eq!(
            split_keycaps("Ctrl+Alt+Space"),
            vec!["Ctrl", "Alt", "Space"]
        );
        assert!(split_keycaps("").is_empty());
    }

    #[test]
    fn wide_keycap_detects_word_keys() {
        assert!(is_wide_keycap("Space"));
        assert!(is_wide_keycap("Esc"));
        assert!(!is_wide_keycap("R"));
        assert!(!is_wide_keycap("⌘"));
    }

    #[test]
    fn meter_fraction_in_unit_range() {
        for i in 0..METER_BARS {
            for &t in &[0.0_f64, 0.3, 0.7, 1.5, 3.2] {
                let f = meter_bar_fraction(MeterMode::Live, i, t, false);
                assert!((0.0..=1.0).contains(&f), "live bar {i}@{t} = {f}");
                let p = meter_bar_fraction(MeterMode::Processing, i, t, false);
                assert!((0.0..=1.0).contains(&p), "proc bar {i}@{t} = {p}");
            }
        }
        // Reduced motion returns fixed fractions.
        assert_eq!(meter_bar_fraction(MeterMode::Live, 3, 9.9, true), 0.45);
        assert_eq!(meter_bar_fraction(MeterMode::Processing, 3, 9.9, true), 0.3);
    }

    #[test]
    fn meter_bars_fill_width_with_2px_gap() {
        // The committed Card layout stretches bars to fill the meter with a
        // fixed 2px gap: width = n*bar_w + (n-1)*gap.
        let n = METER_BARS;
        let width = 200.0_f32;
        let (bar_w, gap) = meter_bar_geometry(width, n);
        assert_eq!(gap, 2.0);
        // Bars + gaps reconstruct the full width (no wide leftover gap).
        let total = bar_w * n as f32 + gap * (n as f32 - 1.0);
        assert!(
            (total - width).abs() < 0.01,
            "bars must fill width: {total} vs {width}"
        );
        // Wider meter → wider bars (flex), unlike the old hardcoded 2.5px.
        let (bar_w_wide, _) = meter_bar_geometry(400.0, n);
        assert!(bar_w_wide > bar_w);
        // Degenerate tiny width still yields a positive bar width.
        let (bar_w_min, _) = meter_bar_geometry(1.0, n);
        assert!(bar_w_min >= 0.5);
    }

    #[test]
    fn pulse_oscillates_within_bounds() {
        for &t in &[0.0_f64, 0.4, 0.8, 1.2, 1.6, 3.0] {
            let (scale, opacity) = pulse(t);
            assert!((0.82..=1.0).contains(&scale), "scale {scale} @ {t}");
            assert!((0.45..=1.0).contains(&opacity), "opacity {opacity} @ {t}");
        }
    }

    #[test]
    fn fade_scales_alpha() {
        let c = Color32::from_rgba_unmultiplied(10, 20, 30, 200);
        assert_eq!(fade(c, 0.5).a(), 100);
        assert_eq!(fade(c, 1.0).a(), 200);
        assert_eq!(fade(c, 0.0).a(), 0);
    }

    #[test]
    fn brighten_moves_toward_white() {
        let c = Color32::from_rgb(0, 100, 200);
        let b = brighten(c, 0.5);
        assert!(b.r() > c.r() && b.g() > c.g() && b.b() > c.b());
        assert_eq!(brighten(Color32::WHITE, 0.5), Color32::WHITE);
    }
}
