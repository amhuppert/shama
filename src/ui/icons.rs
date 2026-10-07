//! Inline-SVG icon set rendered as egui shapes (handoff §17: "Icons: 1.5px-stroke
//! inline set, currentColor, square cap / miter join, 24px viewBox … Provide as
//! SVG → egui shapes"). Mirrors `voice/icons.jsx` one-for-one.
//!
//! Each glyph is described in the 24×24 design viewBox as a list of polylines
//! (stroke) and/or filled rectangles, then scaled into a target [`Rect`] at
//! paint time. Strokes use width 1.5 (scaled), square caps. This keeps the
//! whole set dependency-free (no SVG crate) and pixel-faithful to the prototype.

use egui::{Color32, CornerRadius, Pos2, Rect, Stroke, Vec2};

/// The named icons used across Shama surfaces (subset of `icons.jsx` actually
/// referenced by the UI). Names match the JSX `name=` tokens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Glyph {
    /// Brand 5-bar waveform mark (filled).
    Wave,
    Mic,
    Copy,
    Check,
    X,
    ChevronDown,
    ChevronRight,
    Search,
    Filter,
    Trash,
    Cog,
    Refresh,
    Terminal,
    Warn,
    Lock,
    Folder,
    ArrowUp,
    Edit,
    Clock,
    Return,
    Stop,
    Kbd,
    /// macOS modifier-key symbols drawn as vectors (egui's built-in fonts lack
    /// the Unicode glyphs ⌃⌥⌘⇧ → tofu boxes), so keycaps render reliably.
    ModCtrl,
    ModOption,
    ModCommand,
    ModShift,
}

/// A glyph drawing: filled rects + stroked polylines in the 0..24 viewBox.
struct Drawing {
    /// Filled rectangles as `(x, y, w, h, radius)` in viewBox units.
    rects: &'static [(f32, f32, f32, f32, f32)],
    /// Stroked polylines (each a slice of points in viewBox units).
    lines: &'static [&'static [(f32, f32)]],
    /// Stroked circles as `(cx, cy, r)`.
    circles: &'static [(f32, f32, f32)],
    /// Whether the rects are "filled glyph" (no stroke) — affects nothing here
    /// since rects are always filled, kept for clarity/parity with the JSX.
    _filled: bool,
}

const EMPTY_R: &[(f32, f32, f32, f32, f32)] = &[];
const EMPTY_C: &[(f32, f32, f32)] = &[];

/// Paint `glyph` filling `rect`, tinted `color`. Scales the 24-unit viewBox to
/// the rect's min dimension and centers it.
pub fn paint(painter: &egui::Painter, glyph: Glyph, rect: Rect, color: Color32) {
    let d = drawing(glyph);
    let size = rect.width().min(rect.height());
    let scale = size / 24.0;
    let origin = rect.center() - Vec2::splat(size / 2.0);
    let map = |x: f32, y: f32| Pos2::new(origin.x + x * scale, origin.y + y * scale);
    let sw = (1.5 * scale).max(0.75);
    let stroke = Stroke::new(sw, color);

    for &(x, y, w, h, r) in d.rects {
        let rr = Rect::from_min_size(map(x, y), Vec2::new(w * scale, h * scale));
        painter.rect_filled(rr, CornerRadius::same((r * scale).round() as u8), color);
    }
    for &(cx, cy, r) in d.circles {
        painter.circle_stroke(map(cx, cy), r * scale, stroke);
    }
    for poly in d.lines {
        for w in poly.windows(2) {
            painter.line_segment([map(w[0].0, w[0].1), map(w[1].0, w[1].1)], stroke);
        }
    }
}

/// The viewBox description for a glyph (mirrors `icons.jsx` paths, simplified to
/// polylines/rects/circles that egui can paint directly).
fn drawing(glyph: Glyph) -> Drawing {
    match glyph {
        // 5 filled bars: x at 2.4/7/11.65/16.3/20.9, widths 2.7, heights 6/13/18/13/6.
        Glyph::Wave => Drawing {
            rects: &[
                (2.4, 9.0, 2.7, 6.0, 1.35),
                (7.0, 5.5, 2.7, 13.0, 1.35),
                (11.65, 3.0, 2.7, 18.0, 1.35),
                (16.3, 5.5, 2.7, 13.0, 1.35),
                (20.9, 9.0, 2.7, 6.0, 1.35),
            ],
            lines: &[],
            circles: EMPTY_C,
            _filled: true,
        },
        // Capsule head (rect, approximated by polyline) + cradle arc + stem + foot.
        Glyph::Mic => Drawing {
            rects: &[(9.0, 3.0, 6.0, 11.0, 3.0)],
            lines: &[
                // cradle: M5 11 a7 7 0 0 0 14 0 → approximate the lower half-arc.
                &[
                    (5.0, 11.0),
                    (5.4, 13.6),
                    (6.8, 15.9),
                    (9.0, 17.4),
                    (12.0, 18.0),
                    (15.0, 17.4),
                    (17.2, 15.9),
                    (18.6, 13.6),
                    (19.0, 11.0),
                ],
                &[(12.0, 18.0), (12.0, 21.0)], // stem + foot
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Copy => Drawing {
            rects: &[(9.0, 9.0, 11.0, 11.0, 2.0)],
            lines: &[&[(5.0, 15.0), (5.0, 5.0), (7.0, 3.0), (15.0, 3.0)]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Check => Drawing {
            rects: EMPTY_R,
            lines: &[&[(5.0, 12.5), (9.2, 16.7), (19.0, 6.0)]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::X => Drawing {
            rects: EMPTY_R,
            lines: &[&[(6.0, 6.0), (18.0, 18.0)], &[(18.0, 6.0), (6.0, 18.0)]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::ChevronDown => Drawing {
            rects: EMPTY_R,
            lines: &[&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::ChevronRight => Drawing {
            rects: EMPTY_R,
            lines: &[&[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Search => Drawing {
            rects: EMPTY_R,
            lines: &[&[(20.0, 20.0), (16.5, 16.5)]],
            circles: &[(11.0, 11.0, 6.0)],
            _filled: false,
        },
        Glyph::Filter => Drawing {
            rects: EMPTY_R,
            lines: &[&[
                (3.0, 5.0),
                (21.0, 5.0),
                (14.0, 13.0),
                (14.0, 19.0),
                (10.0, 21.0),
                (10.0, 13.0),
                (3.0, 5.0),
            ]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Trash => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(4.0, 7.0), (20.0, 7.0)],
                &[(9.0, 7.0), (9.0, 4.0), (15.0, 4.0), (15.0, 7.0)],
                &[(6.0, 7.0), (7.0, 20.0), (17.0, 20.0), (18.0, 7.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Cog => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(12.0, 2.0), (12.0, 5.0)],
                &[(12.0, 19.0), (12.0, 22.0)],
                &[(2.0, 12.0), (5.0, 12.0)],
                &[(19.0, 12.0), (22.0, 12.0)],
                &[(5.0, 5.0), (7.1, 7.1)],
                &[(16.9, 16.9), (19.0, 19.0)],
                &[(19.0, 5.0), (16.9, 7.1)],
                &[(7.1, 16.9), (5.0, 19.0)],
            ],
            circles: &[(12.0, 12.0, 3.2)],
            _filled: false,
        },
        Glyph::Refresh => Drawing {
            rects: EMPTY_R,
            lines: &[
                // M20 8 a8 8 0 1 0 1 6 → most of a circle; approximate.
                &[
                    (20.0, 8.0),
                    (20.6, 5.4),
                    (18.7, 3.2),
                    (16.0, 2.4),
                    (12.0, 2.6),
                    (8.0, 4.2),
                    (5.0, 7.5),
                    (4.2, 11.6),
                    (5.0, 15.8),
                    (8.0, 18.8),
                    (12.0, 20.0),
                    (16.0, 19.4),
                    (19.0, 17.0),
                    (21.0, 14.0),
                ],
                &[(21.0, 4.0), (21.0, 9.0), (16.0, 9.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Terminal => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(5.0, 8.0), (9.0, 12.0), (5.0, 16.0)],
                &[(12.0, 16.0), (19.0, 16.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Warn => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(12.0, 4.0), (21.0, 20.0), (3.0, 20.0), (12.0, 4.0)],
                &[(12.0, 10.0), (12.0, 14.0)],
                &[(12.0, 17.2), (12.0, 17.4)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Lock => Drawing {
            rects: &[(5.0, 11.0, 14.0, 9.0, 2.0)],
            lines: &[&[
                (8.0, 11.0),
                (8.0, 8.0),
                (12.0, 4.0),
                (16.0, 8.0),
                (16.0, 11.0),
            ]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Folder => Drawing {
            rects: EMPTY_R,
            lines: &[&[
                (3.0, 7.0),
                (3.0, 17.0),
                (5.0, 19.0),
                (19.0, 19.0),
                (21.0, 17.0),
                (21.0, 9.0),
                (19.0, 7.0),
                (11.0, 7.0),
                (9.0, 5.0),
                (5.0, 5.0),
                (3.0, 7.0),
            ]],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::ArrowUp => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(12.0, 19.0), (12.0, 6.0)],
                &[(6.0, 12.0), (12.0, 6.0), (18.0, 12.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Edit => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[
                    (5.0, 19.0),
                    (8.0, 19.0),
                    (17.0, 10.0),
                    (14.0, 7.0),
                    (5.0, 16.0),
                    (5.0, 19.0),
                ],
                &[(14.0, 7.0), (17.0, 10.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Clock => Drawing {
            rects: EMPTY_R,
            lines: &[&[(12.0, 8.0), (12.0, 12.0), (15.0, 14.0)]],
            circles: &[(12.0, 12.0, 8.0)],
            _filled: false,
        },
        Glyph::Return => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(20.0, 5.0), (20.0, 11.0), (17.0, 14.0), (5.0, 14.0)],
                &[(9.0, 10.0), (5.0, 14.0), (9.0, 18.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        Glyph::Stop => Drawing {
            rects: &[(7.0, 7.0, 10.0, 10.0, 2.0)],
            lines: &[],
            circles: EMPTY_C,
            _filled: true,
        },
        Glyph::Kbd => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[
                    (3.0, 6.0),
                    (21.0, 6.0),
                    (21.0, 18.0),
                    (3.0, 18.0),
                    (3.0, 6.0),
                ],
                &[(7.0, 14.0), (17.0, 14.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        // ⌃ — upward caret/chevron.
        Glyph::ModCtrl => Drawing {
            rects: EMPTY_R,
            lines: &[&[(6.0, 14.0), (12.0, 8.0), (18.0, 14.0)]],
            circles: EMPTY_C,
            _filled: false,
        },
        // ⌥ — option: top-right bar + a low-left foot rising to the top.
        Glyph::ModOption => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(12.0, 7.0), (21.0, 7.0)],
                &[(3.0, 17.0), (8.0, 17.0), (14.0, 7.0)],
            ],
            circles: EMPTY_C,
            _filled: false,
        },
        // ⌘ — looped square: four corner loops joined by edge segments.
        Glyph::ModCommand => Drawing {
            rects: EMPTY_R,
            lines: &[
                &[(9.3, 7.0), (14.7, 7.0)],
                &[(17.0, 9.3), (17.0, 14.7)],
                &[(9.3, 17.0), (14.7, 17.0)],
                &[(7.0, 9.3), (7.0, 14.7)],
            ],
            circles: &[
                (7.0, 7.0, 2.3),
                (17.0, 7.0, 2.3),
                (17.0, 17.0, 2.3),
                (7.0, 17.0, 2.3),
            ],
            _filled: false,
        },
        // ⇧ — outlined upward arrow.
        Glyph::ModShift => Drawing {
            rects: EMPTY_R,
            lines: &[&[
                (12.0, 4.0),
                (5.0, 12.0),
                (9.0, 12.0),
                (9.0, 19.0),
                (15.0, 19.0),
                (15.0, 12.0),
                (19.0, 12.0),
                (12.0, 4.0),
            ]],
            circles: EMPTY_C,
            _filled: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_has_a_drawing() {
        // Each glyph must have *some* paintable content (rects, lines, or
        // circles) so no icon renders blank.
        for g in [
            Glyph::Wave,
            Glyph::Mic,
            Glyph::Copy,
            Glyph::Check,
            Glyph::X,
            Glyph::ChevronDown,
            Glyph::ChevronRight,
            Glyph::Search,
            Glyph::Filter,
            Glyph::Trash,
            Glyph::Cog,
            Glyph::Refresh,
            Glyph::Terminal,
            Glyph::Warn,
            Glyph::Lock,
            Glyph::Folder,
            Glyph::ArrowUp,
            Glyph::Edit,
            Glyph::Clock,
            Glyph::Return,
            Glyph::Stop,
            Glyph::Kbd,
            Glyph::ModCtrl,
            Glyph::ModOption,
            Glyph::ModCommand,
            Glyph::ModShift,
        ] {
            let d = drawing(g);
            let has = !d.rects.is_empty() || !d.lines.is_empty() || !d.circles.is_empty();
            assert!(has, "glyph {g:?} has no drawing");
        }
    }

    #[test]
    fn wave_has_five_bars() {
        // The brand mark is exactly the 5-bar waveform (handoff §17 assets).
        assert_eq!(drawing(Glyph::Wave).rects.len(), 5);
    }
}
