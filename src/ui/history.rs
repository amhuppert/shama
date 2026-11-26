//! The History viewer (handoff §10, `history.jsx` + `windows.css` `.hist-*`).
//! A 620×560 window listing past sessions newest-first; rows expand in place.
//!
//! Layout: a header (clock · "History" · count · close); a toolbar with a
//! search field and project-filter popover; a virtualized list (collapsed rows
//! expand to a detail well); and a footer (retention · storage path · "Clear
//! history").
//!
//! # Decoupling
//! The viewport draws plain view-model structs ([`HistoryRowVm`],
//! [`SessionDetailVm`]) that the L5 layer maps from the store's `HistoryRow` /
//! `SessionDetail`. It never touches SQLite or `tokio` directly; user gestures
//! become [`HistoryAction`]s the caller routes to the store/clipboard (copy →
//! clipboard, delete/clear → store, close → viewport teardown). Search is
//! debounced/served by `search_history` in the store, but the in-memory
//! [`filter_rows`] mirrors the same case-insensitive substring semantics so the
//! list stays responsive and the filter logic is unit-testable here.

use egui::{ScrollArea, Ui};

use crate::history::models::{SessionMode, SessionStatus};

use super::icons::{self, Glyph};
use super::theme::{accent, text};
use super::widgets::{self, font, BtnSize, BtnVariant, ChipTint};

/// Window dimensions (handoff §17: "History 620 × 560px").
pub const WIDTH: f32 = 620.0;
pub const HEIGHT: f32 = 560.0;

/// Storage path shown in the footer (handoff §10 / platform conventions).
#[cfg(target_os = "macos")]
pub const STORAGE_PATH: &str = "~/Library/Application Support/Shama/history.sqlite";
#[cfg(target_os = "linux")]
pub const STORAGE_PATH: &str = "$XDG_DATA_HOME/shama/history.sqlite";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const STORAGE_PATH: &str = "history.sqlite";

/// A revision in the expanded detail chain (original + each correction).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RevisionVm {
    /// "original" / "typed" / "dictated".
    pub source: &'static str,
    /// Display timestamp (short, e.g. "2:49 PM").
    pub timestamp: String,
    /// The italic instruction (empty for the original).
    pub instructions: String,
    /// The resulting text.
    pub text: String,
}

/// A row in the History list, projected from a store `HistoryRow` (+ detail when
/// expanded).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HistoryRowVm {
    pub session_id: i64,
    /// Display timestamp (e.g. "May 30, 2:48 PM").
    pub timestamp: String,
    pub project_id: Option<String>,
    /// Resolved project display name (None ⇒ `(no project)`).
    pub project_name: Option<String>,
    pub project_removed: bool,
    pub mode: SessionMode,
    pub status: SessionStatus,
    /// For serve rows, the recorded `projectPath` (shown as a folder chip).
    pub serve_path: Option<String>,
    /// The latest revision text (clean or revised); `None` for failed/cancelled.
    pub latest_text: Option<String>,
    /// The original clean text (for the revision chain).
    pub clean_text: Option<String>,
    pub raw_text: Option<String>,
    /// Diagnostic (fallback) or failure reason.
    pub error_message: Option<String>,
    pub duration_label: String,
    /// Revision chain (empty unless expanded + corrections exist).
    pub revisions: Vec<RevisionVm>,
}

impl HistoryRowVm {
    /// Whether the row carries copyable text (ok / cleanup_fallback).
    pub fn has_text(&self) -> bool {
        matches!(
            self.status,
            SessionStatus::Ok | SessionStatus::CleanupFallback
        )
    }

    /// Whether this is a command-style row (shell/serve) → mono preview.
    pub fn is_command(&self) -> bool {
        matches!(self.mode, SessionMode::Shell | SessionMode::Serve)
    }

    /// The full searchable haystack (transcripts + instructions + revisions),
    /// matching the store's FTS-ish search columns (handoff §10).
    pub fn haystack(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(s) = &self.raw_text {
            parts.push(s);
        }
        if let Some(s) = &self.clean_text {
            parts.push(s);
        }
        for r in &self.revisions {
            if !r.instructions.is_empty() {
                parts.push(&r.instructions);
            }
            parts.push(&r.text);
        }
        parts.join(" ")
    }
}

/// Status word + color for a session status (handoff §10 "Status colors" +
/// `STATUS_META`). Pure → unit-tested.
pub fn status_word(status: SessionStatus) -> (&'static str, egui::Color32) {
    match status {
        SessionStatus::Ok => ("ok", accent::GREEN),
        SessionStatus::CleanupFallback => ("fallback", accent::AMBER),
        SessionStatus::TranscribeFailed => ("failed", accent::RED_TEXT),
        SessionStatus::Cancelled => ("cancelled", text::TERTIARY),
    }
}

/// The current project filter selection.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum ProjectFilter {
    /// No filter — all projects.
    #[default]
    All,
    /// Sessions with no project (`(no project)`).
    NoProject,
    /// A specific project id.
    Project(String),
}

impl ProjectFilter {
    /// Whether a row passes this filter.
    pub fn matches(&self, row: &HistoryRowVm) -> bool {
        match self {
            ProjectFilter::All => true,
            ProjectFilter::NoProject => row.project_id.is_none(),
            ProjectFilter::Project(id) => row.project_id.as_deref() == Some(id.as_str()),
        }
    }

    /// The filter button label (handoff §10).
    pub fn label(&self, project_name: impl Fn(&str) -> Option<String>) -> String {
        match self {
            ProjectFilter::All => "All projects".into(),
            ProjectFilter::NoProject => "(no project)".into(),
            ProjectFilter::Project(id) => project_name(id).unwrap_or_else(|| id.clone()),
        }
    }
}

/// Filter rows by project-filter + case-insensitive search query (handoff §10).
/// Mirrors the store search so the visible list is correct even between async
/// store refreshes. Pure → unit-tested.
pub fn filter_rows<'a>(
    rows: &'a [HistoryRowVm],
    filter: &ProjectFilter,
    query: &str,
) -> Vec<&'a HistoryRowVm> {
    rows.iter()
        .filter(|r| filter.matches(r))
        .filter(|r| widgets::search_matches(&r.haystack(), query))
        .collect()
}

/// A project entry for the filter popover.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FilterProject {
    pub id: String,
    pub name: String,
    pub removed: bool,
}

/// What the user did in the History window this frame.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum HistoryAction {
    /// Copy a piece of text to the clipboard (latest revision / raw / revision).
    Copy(String),
    /// Delete a single session (→ store `delete_session`).
    Delete(i64),
    /// Clear all history (→ store `clear_history`).
    Clear,
    /// Toggle a row's expansion (the caller fetches `session_detail` on expand).
    ToggleExpand(i64),
    /// Close the window (× / Esc).
    Close,
}

/// Mutable UI state owned by the History viewport.
#[derive(Clone, Default, Debug)]
pub struct HistoryUiState {
    pub query: String,
    pub filter: ProjectFilter,
    pub expanded: Option<i64>,
    pub show_filter_popover: bool,
    /// Last-measured height of the expanded row (0 when none / unmeasured).
    /// Feeds the two-height virtualization so the scroll extent and row
    /// offsets stay correct while a row is expanded; re-measured every frame
    /// because the revision chain loads asynchronously.
    pub expanded_height: f32,
}

/// Per-row height for `ScrollArea::show_rows` virtualization while every row
/// is collapsed. With a row expanded, `show_rows`' uniform-height assumption
/// breaks (wrong scroll extent + row offsets), so that case goes through the
/// two-height layout below instead.
pub const COLLAPSED_ROW_HEIGHT: f32 = 64.0;

// ---------------------------------------------------------------------------
// Two-height virtualization (one expanded row among uniform collapsed rows).
// Pure content-space math, unit-tested below.
// ---------------------------------------------------------------------------

/// Content-space y offset of row `i` when row `expanded_idx` renders at
/// `expanded_h`, every other row at `collapsed_h`, and `spacing` between rows.
fn hetero_row_offset(
    i: usize,
    expanded_idx: usize,
    collapsed_h: f32,
    expanded_h: f32,
    spacing: f32,
) -> f32 {
    let base = i as f32 * (collapsed_h + spacing);
    if i > expanded_idx {
        base + (expanded_h - collapsed_h)
    } else {
        base
    }
}

/// Total content height for `n` rows with one expanded (no trailing spacing).
fn hetero_total_height(n: usize, collapsed_h: f32, expanded_h: f32, spacing: f32) -> f32 {
    if n == 0 {
        0.0
    } else {
        (n - 1) as f32 * (collapsed_h + spacing) + expanded_h
    }
}

/// The half-open range of rows intersecting the viewport `[top, bottom]`.
fn hetero_visible_rows(
    n: usize,
    expanded_idx: usize,
    collapsed_h: f32,
    expanded_h: f32,
    spacing: f32,
    top: f32,
    bottom: f32,
) -> (usize, usize) {
    let mut first = n;
    let mut last = 0;
    for i in 0..n {
        let o = hetero_row_offset(i, expanded_idx, collapsed_h, expanded_h, spacing);
        let h = if i == expanded_idx {
            expanded_h
        } else {
            collapsed_h
        };
        if o + h >= top && o <= bottom {
            if first == n {
                first = i;
            }
            last = i + 1;
        }
    }
    if first == n {
        (0, 0)
    } else {
        (first, last)
    }
}

/// Draw the History window body. Returns an action if the user did something.
/// `retention_label` is the configured retention (e.g. "forever").
pub fn show_history(
    ui: &mut Ui,
    rows: &[HistoryRowVm],
    state: &mut HistoryUiState,
    filter_projects: &[FilterProject],
    retention_label: &str,
) -> Option<HistoryAction> {
    let mut action = None;
    ui.set_width(WIDTH);

    // Resolve project display names for the filter button label.
    let name_of = |id: &str| {
        filter_projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
    };

    // --- Header ---
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let (ir, _) = ui.allocate_exact_size(egui::Vec2::splat(17.0), egui::Sense::hover());
        icons::paint(ui.painter(), Glyph::Clock, ir, accent::CYAN);
        ui.label(
            egui::RichText::new("History")
                .font(widgets::display(font::WIN_TITLE))
                .color(text::PRIMARY),
        );
        let visible = filter_rows(rows, &state.filter, &state.query);
        let count = visible.len();
        ui.label(
            egui::RichText::new(format!(
                "{count} session{}",
                if count == 1 { "" } else { "s" }
            ))
            .font(widgets::mono(font::HINT))
            .color(text::TERTIARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::ghost_icon_button(ui, Glyph::X).clicked() {
                action = Some(HistoryAction::Close);
            }
        });
    });
    ui.separator();

    // --- Toolbar: search + project filter ---
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        // Search field (grows).
        ui.scope(|ui| {
            ui.set_width(ui.available_width() - 160.0);
            widgets::text_field(
                ui,
                &mut state.query,
                "Search transcripts, instructions, revisions…",
            );
        });
        // Project filter button + popover.
        let filter_label = state.filter.label(name_of);
        let resp = widgets::button(ui, &filter_label, BtnVariant::Default, BtnSize::Small, true);
        if resp.clicked() {
            state.show_filter_popover = !state.show_filter_popover;
        }
        if state.show_filter_popover {
            let mut close = false;
            egui::Area::new(ui.id().with("filter_pop"))
                .order(egui::Order::Foreground)
                .fixed_pos(resp.rect.left_bottom() + egui::vec2(0.0, 4.0))
                .show(ui.ctx(), |ui| {
                    widgets::window_frame().inner_margin(5.0).show(ui, |ui| {
                        ui.set_width(200.0);
                        if filter_radio(ui, "All projects", state.filter == ProjectFilter::All) {
                            state.filter = ProjectFilter::All;
                            close = true;
                        }
                        if filter_radio(
                            ui,
                            "(no project)",
                            state.filter == ProjectFilter::NoProject,
                        ) {
                            state.filter = ProjectFilter::NoProject;
                            close = true;
                        }
                        for p in filter_projects {
                            let label = if p.removed {
                                format!("{} · removed", p.name)
                            } else {
                                p.name.clone()
                            };
                            let selected = state.filter == ProjectFilter::Project(p.id.clone());
                            if filter_radio(ui, &label, selected) {
                                state.filter = ProjectFilter::Project(p.id.clone());
                                close = true;
                            }
                        }
                    });
                });
            if close {
                state.show_filter_popover = false;
            }
        }
    });
    ui.separator();

    // --- Virtualized list ---
    let visible: Vec<HistoryRowVm> = filter_rows(rows, &state.filter, &state.query)
        .into_iter()
        .cloned()
        .collect();

    if visible.is_empty() {
        ui.vertical_centered(|ui| {
            ui.add_space(60.0);
            ui.label(
                egui::RichText::new("No matches")
                    .font(widgets::display(16.0))
                    .color(text::SECONDARY),
            );
            widgets::hint(ui, "Try a different search or clear the project filter.");
        });
        return action;
    }

    let list_height = ui.available_height() - 44.0; // reserve footer
    let scroll = ScrollArea::vertical()
        .max_height(list_height)
        .auto_shrink([false, false]);
    // Route a rendered row's action: expansion toggles mutate `state` (the
    // caller detects the change and loads the detail); the rest bubble up.
    fn route(
        a: HistoryAction,
        expanded: bool,
        state: &mut HistoryUiState,
        action: &mut Option<HistoryAction>,
    ) {
        match &a {
            HistoryAction::ToggleExpand(id) => {
                state.expanded = if expanded { None } else { Some(*id) };
                state.expanded_height = 0.0; // re-measure the next expansion
            }
            _ => *action = Some(a),
        }
    }
    let expanded_idx = state
        .expanded
        .and_then(|id| visible.iter().position(|r| r.session_id == id));
    match expanded_idx {
        None => {
            // Uniform rows: egui's stock virtualization.
            scroll.show_rows(ui, COLLAPSED_ROW_HEIGHT, visible.len(), |ui, range| {
                for i in range {
                    if let Some(a) = history_row(ui, &visible[i], false) {
                        route(a, false, state, &mut action);
                    }
                }
            });
        }
        Some(eidx) => {
            // One expanded row: `show_rows`' uniform height would corrupt the
            // scroll extent and the offsets of every row after it, so lay out
            // with the expanded row's measured height (estimated on the first
            // frame, corrected once measured).
            let spacing_y = ui.spacing().item_spacing.y;
            let expanded_h = state.expanded_height.max(COLLAPSED_ROW_HEIGHT);
            scroll.show_viewport(ui, |ui, viewport| {
                let n = visible.len();
                let total = hetero_total_height(n, COLLAPSED_ROW_HEIGHT, expanded_h, spacing_y);
                ui.set_height(total);
                let (first, last) = hetero_visible_rows(
                    n,
                    eidx,
                    COLLAPSED_ROW_HEIGHT,
                    expanded_h,
                    spacing_y,
                    viewport.min.y,
                    viewport.max.y,
                );
                let top = ui.max_rect().top();
                let y_min = top
                    + hetero_row_offset(first, eidx, COLLAPSED_ROW_HEIGHT, expanded_h, spacing_y);
                let y_max = top
                    + if last < n {
                        hetero_row_offset(last, eidx, COLLAPSED_ROW_HEIGHT, expanded_h, spacing_y)
                    } else {
                        total
                    };
                let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), y_min..=y_max);
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                    ui.skip_ahead_auto_ids(first);
                    for (i, item) in visible.iter().enumerate().take(last).skip(first) {
                        let is_expanded = i == eidx;
                        let y_before = ui.cursor().top();
                        if let Some(a) = history_row(ui, item, is_expanded) {
                            route(a, is_expanded, state, &mut action);
                        }
                        if is_expanded {
                            // Measure for the next frame's layout (spacing was
                            // already advanced past, so subtract it back out).
                            let measured = ui.cursor().top() - y_before - spacing_y;
                            state.expanded_height = measured.max(COLLAPSED_ROW_HEIGHT);
                        }
                    }
                });
            });
        }
    }

    // --- Footer ---
    // `.hist-foot` is `[lock · retention · path] [flex spacer] Clear history`.
    // Pin the danger button to the right FIRST, then lay the hint group out in
    // the remaining width with truncation — otherwise the long storage path
    // (an unwrapped `ui.horizontal` child) widens the row and renders *under* the
    // right-pinned button (the footer-overflow class; see correction.rs).
    ui.separator();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::button(
                ui,
                "Clear history",
                BtnVariant::Danger,
                BtnSize::Small,
                true,
            )
            .clicked()
            {
                action = Some(HistoryAction::Clear);
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                // Truncate the path with an ellipsis instead of letting it run
                // under the button (single-line footer → truncate, not wrap).
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                let (lr, _) = ui.allocate_exact_size(egui::Vec2::splat(13.0), egui::Sense::hover());
                icons::paint(ui.painter(), Glyph::Lock, lr, text::TERTIARY);
                widgets::hint(ui, &format!("Retention: {retention_label}"));
                widgets::hint(ui, "·");
                widgets::hint(ui, &format!("Stored at {STORAGE_PATH}"));
            });
        });
    });

    action
}

/// A radio row in the filter popover; returns true when clicked.
fn filter_radio(ui: &mut Ui, label: &str, selected: bool) -> bool {
    let resp = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 9.0;
        let (rr, _) = ui.allocate_exact_size(egui::Vec2::splat(15.0), egui::Sense::hover());
        let painter = ui.painter();
        let col = if selected {
            accent::CYAN
        } else {
            super::theme::border::STRONG
        };
        painter.circle_stroke(rr.center(), 7.0, egui::Stroke::new(1.5_f32, col));
        if selected {
            painter.circle_filled(rr.center(), 3.5, accent::CYAN);
        }
        ui.label(
            egui::RichText::new(label)
                .font(widgets::mono(font::BODY_MONO))
                .color(if selected {
                    text::PRIMARY
                } else {
                    text::SECONDARY
                }),
        );
        ui.allocate_response(egui::vec2(ui.available_width(), 0.0), egui::Sense::hover());
    });
    let r = resp.response.interact(egui::Sense::click());
    r.clicked()
}

/// Draw one history row (collapsed or expanded). Returns an action.
fn history_row(ui: &mut Ui, row: &HistoryRowVm, expanded: bool) -> Option<HistoryAction> {
    let mut action = None;
    // Reserve a paint slot BEHIND the row content so the :hover background
    // (windows.css `.hist-row:hover { background: --bg-base; border:
    // --border-subtle }`) renders under the text rather than over it.
    let bg_idx = ui.painter().add(egui::Shape::Noop);

    // Whole-row click-to-toggle, WITHOUT stealing clicks from the inner copy /
    // delete / caret buttons. egui resolves a click to the *last-registered*
    // (topmost) hovered widget, so we register the row's background interaction
    // FIRST — using last frame's rect from temp memory — and the content's
    // buttons (registered next, inside `frame.show`) take precedence. The row
    // then only catches clicks that miss every button (windows.css
    // `.hist-row { cursor: pointer }` + history.jsx whole-row onClick, with the
    // inner buttons stop-propagating). First frame: no stored rect → caret still
    // toggles; the rect is captured below for subsequent frames.
    let row_id = ui.make_persistent_id(("hist-row", row.session_id));
    let prev_rect: Option<egui::Rect> = ui.data(|d| d.get_temp(row_id));
    let row_resp = prev_rect.map(|r| ui.interact(r, row_id, egui::Sense::click()));

    let frame = egui::Frame::new()
        // Expanded rows carry the explicit base fill + default border; collapsed
        // rows are transparent until hovered (filled via the reserved slot below).
        .fill(if expanded {
            super::theme::bg::BASE
        } else {
            egui::Color32::TRANSPARENT
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if expanded {
                super::theme::border::DEFAULT
            } else {
                egui::Color32::TRANSPARENT
            },
        ))
        .corner_radius(egui::CornerRadius::same(super::theme::radius::MD))
        .inner_margin(egui::Margin::symmetric(12, 11));

    let inner = frame.show(ui, |ui| {
        // Top line.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.label(
                egui::RichText::new(&row.timestamp)
                    .font(widgets::mono(font::HINT))
                    .color(text::TERTIARY),
            );
            // Project chip.
            proj_badge(ui, row);
            // Mode badge.
            mode_badge(ui, row);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Expand / collapse caret.
                let caret = if expanded {
                    Glyph::ChevronDown
                } else {
                    Glyph::ChevronRight
                };
                if icon_button(ui, caret) {
                    action = Some(HistoryAction::ToggleExpand(row.session_id));
                }
                // Copy button (only for rows with text).
                if row.has_text() {
                    if let Some(latest) = &row.latest_text {
                        if icon_button(ui, Glyph::Copy) {
                            action = Some(HistoryAction::Copy(latest.clone()));
                        }
                    }
                }
                // Status word.
                let (word, col) = status_word(row.status);
                ui.label(
                    egui::RichText::new(word.to_uppercase())
                        .font(widgets::mono(font::CHIP))
                        .color(col),
                );
            });
        });

        // Preview / detail.
        if !expanded {
            collapsed_preview(ui, row);
        } else if let Some(a) = expanded_detail(ui, row) {
            action = Some(a);
        }
    });

    // Capture this frame's rect for next frame's background interaction (above).
    let row_rect = inner.response.rect;
    ui.data_mut(|d| d.insert_temp(row_id, row_rect));

    // Resolve the background interaction registered before the content. A click
    // that landed on a button went to the button (topmost) and set `action`
    // there; the row only fires for clicks that missed every button.
    if let Some(row_resp) = row_resp {
        let row_resp = row_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if row_resp.hovered() && !expanded {
            // Paint the subtle hover background + border behind the content.
            ui.painter().set(
                bg_idx,
                egui::Shape::Rect(egui::epaint::RectShape::new(
                    row_rect,
                    egui::CornerRadius::same(super::theme::radius::MD),
                    super::theme::bg::BASE,
                    egui::Stroke::new(1.0_f32, super::theme::border::SUBTLE),
                    egui::StrokeKind::Inside,
                )),
            );
        }
        if row_resp.clicked() && action.is_none() {
            action = Some(HistoryAction::ToggleExpand(row.session_id));
        }
    }
    action
}

/// The 1–2 line preview under a collapsed row.
fn collapsed_preview(ui: &mut Ui, row: &HistoryRowVm) {
    ui.add_space(4.0);
    if row.has_text() {
        if let Some(latest) = &row.latest_text {
            let (fnt, col) = if row.is_command() {
                (widgets::mono(font::BODY_MONO), text::PRIMARY)
            } else {
                (widgets::body(font::PROSE), text::SECONDARY)
            };
            ui.label(
                egui::RichText::new(widgets::truncate_ellipsis(latest, 110))
                    .font(fnt)
                    .color(col),
            );
        }
    } else if let Some(err) = &row.error_message {
        ui.label(
            egui::RichText::new(err)
                .font(widgets::body(font::PROSE))
                .italics()
                .color(text::TERTIARY),
        );
    }
}

/// The expanded detail block (latest revision · revision chain · raw · diagnostic
/// · meta + delete). Returns a Copy/Delete action.
fn expanded_detail(ui: &mut Ui, row: &HistoryRowVm) -> Option<HistoryAction> {
    let mut action = None;
    ui.add_space(8.0);

    // Latest revision well.
    if row.has_text() {
        if let Some(latest) = &row.latest_text {
            ui.horizontal(|ui| {
                widgets::section_label(ui, "Latest revision");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icon_button(ui, Glyph::Copy) {
                        action = Some(HistoryAction::Copy(latest.clone()));
                    }
                });
            });
            ui.add_space(4.0);
            widgets::well(ui, |ui| {
                let (fnt, col) = if row.is_command() {
                    (widgets::mono(font::BODY_MONO), text::SECONDARY)
                } else {
                    (widgets::body(font::PROSE), text::PRIMARY)
                };
                ui.label(egui::RichText::new(latest).font(fnt).color(col));
            });
            ui.add_space(10.0);
        }
    }

    // Revision chain.
    if !row.revisions.is_empty() {
        widgets::section_label(ui, &format!("Revision history · {}", row.revisions.len()));
        ui.add_space(4.0);
        let last = row.revisions.len().saturating_sub(1);
        for (i, rev) in row.revisions.iter().enumerate() {
            revision_block(ui, rev, i == last);
        }
        ui.add_space(10.0);
    }

    // Raw transcription.
    if let Some(raw) = &row.raw_text {
        ui.horizontal(|ui| {
            widgets::section_label(ui, "Raw transcription");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, Glyph::Copy) {
                    action = Some(HistoryAction::Copy(raw.clone()));
                }
            });
        });
        ui.add_space(4.0);
        widgets::well(ui, |ui| {
            ui.label(
                egui::RichText::new(raw)
                    .font(widgets::mono(font::BODY_MONO))
                    .color(text::SECONDARY),
            );
        });
        ui.add_space(10.0);
    }

    // Diagnostic / failure reason well.
    if let Some(err) = &row.error_message {
        let label = if row.status == SessionStatus::CleanupFallback {
            "Diagnostic"
        } else {
            "Failure reason"
        };
        widgets::section_label(ui, label);
        ui.add_space(4.0);
        let is_err = row.status != SessionStatus::CleanupFallback;
        egui::Frame::new()
            .fill(super::theme::bg::BASE)
            .stroke(egui::Stroke::new(
                1.0_f32,
                if is_err {
                    egui::Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 64)
                } else {
                    super::theme::border::SUBTLE
                },
            ))
            .corner_radius(egui::CornerRadius::same(super::theme::radius::MD))
            .inner_margin(egui::Margin::symmetric(11, 9))
            .show(ui, |ui| {
                let col = if is_err {
                    accent::RED_TEXT
                } else {
                    text::SECONDARY
                };
                ui.label(
                    egui::RichText::new(err)
                        .font(widgets::mono(font::BODY_MONO))
                        .color(col),
                );
            });
        ui.add_space(10.0);
    }

    // Meta line + delete.
    ui.horizontal(|ui| {
        widgets::hint(
            ui,
            &format!(
                "session #{} · {} · {}",
                row.session_id,
                row.duration_label,
                row.mode.as_str()
            ),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::button(ui, "Delete", BtnVariant::Danger, BtnSize::Small, true).clicked() {
                action = Some(HistoryAction::Delete(row.session_id));
            }
        });
    });

    action
}

/// One revision block in the chain (cyan left-border + "latest" chip on the
/// most recent). The original (instructions empty) is rendered plainly.
fn revision_block(ui: &mut Ui, rev: &RevisionVm, is_latest: bool) {
    ui.horizontal(|ui| {
        // Left border (cyan when latest, default otherwise).
        let (br, _) = ui.allocate_exact_size(egui::Vec2::new(2.0, 0.0), egui::Sense::hover());
        let _ = br;
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                ui.label(
                    egui::RichText::new(rev.source)
                        .font(widgets::mono(font::CHIP))
                        .color(text::TERTIARY),
                );
                widgets::hint(ui, "·");
                ui.label(
                    egui::RichText::new(&rev.timestamp)
                        .font(widgets::mono(font::CHIP))
                        .color(text::TERTIARY),
                );
                if is_latest {
                    widgets::chip(ui, "latest", ChipTint::Cyan);
                }
            });
            if !rev.instructions.is_empty() {
                ui.label(
                    egui::RichText::new(format!("\"{}\"", rev.instructions))
                        .font(widgets::mono(font::HINT))
                        .italics()
                        .color(text::SECONDARY),
                );
            }
            widgets::well(ui, |ui| {
                ui.label(
                    egui::RichText::new(&rev.text)
                        .font(widgets::body(font::PROSE))
                        .color(text::PRIMARY),
                );
            });
        });
    });
    // Paint the left border after layout so we know the block rect.
    let rect = ui.min_rect();
    let col = if is_latest {
        accent::CYAN
    } else {
        super::theme::border::DEFAULT
    };
    ui.painter().vline(
        rect.left(),
        rect.top()..=rect.bottom(),
        egui::Stroke::new(2.0_f32, col),
    );
    ui.add_space(8.0);
}

/// Project chip for a row (handles serve folder path / removed / no-project).
fn proj_badge(ui: &mut Ui, row: &HistoryRowVm) {
    if row.mode == SessionMode::Serve {
        if let Some(path) = &row.serve_path {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (fr, _) = ui.allocate_exact_size(egui::Vec2::splat(11.0), egui::Sense::hover());
                icons::paint(ui.painter(), Glyph::Folder, fr, text::SECONDARY);
                widgets::chip(ui, path, ChipTint::Neutral);
            });
            return;
        }
    }
    match (&row.project_name, row.project_removed) {
        (Some(name), true) => {
            widgets::chip(ui, &format!("{name} · removed"), ChipTint::RemovedNeutral);
        }
        (Some(name), false) => {
            widgets::chip(ui, name, ChipTint::Neutral);
        }
        (None, _) => {
            widgets::chip(ui, "(no project)", ChipTint::Tertiary);
        }
    }
}

/// Mode badge (shell/serve) — clipboard shows nothing.
fn mode_badge(ui: &mut Ui, row: &HistoryRowVm) {
    match row.mode {
        SessionMode::Shell => {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (ir, _) = ui.allocate_exact_size(egui::Vec2::splat(12.0), egui::Sense::hover());
                icons::paint(ui.painter(), Glyph::Terminal, ir, accent::VIOLET);
                ui.label(
                    egui::RichText::new("shell")
                        .font(widgets::mono(font::CHIP))
                        .color(accent::VIOLET),
                );
            });
        }
        SessionMode::Serve => {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (ir, _) = ui.allocate_exact_size(egui::Vec2::splat(12.0), egui::Sense::hover());
                icons::paint(ui.painter(), Glyph::ArrowUp, ir, text::TERTIARY);
                ui.label(
                    egui::RichText::new("serve")
                        .font(widgets::mono(font::CHIP))
                        .color(text::TERTIARY),
                );
            });
        }
        SessionMode::Clipboard => {}
    }
}

/// A 28px ghost icon-button; returns true when clicked.
fn icon_button(ui: &mut Ui, glyph: Glyph) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(28.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(super::theme::radius::MD),
            super::theme::bg::RAISED,
        );
    }
    let col = if resp.hovered() {
        text::PRIMARY
    } else {
        text::SECONDARY
    };
    let g = egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(17.0));
    icons::paint(ui.painter(), glyph, g, col);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_path_matches_platform_convention() {
        #[cfg(target_os = "macos")]
        assert_eq!(
            STORAGE_PATH,
            "~/Library/Application Support/Shama/history.sqlite"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(STORAGE_PATH, "$XDG_DATA_HOME/shama/history.sqlite");
    }

    fn row(
        id: i64,
        status: SessionStatus,
        project: Option<&str>,
        mode: SessionMode,
    ) -> HistoryRowVm {
        HistoryRowVm {
            session_id: id,
            timestamp: "May 30, 2:48 PM".into(),
            project_id: project.map(str::to_string),
            project_name: project.map(|p| p.to_uppercase()),
            project_removed: false,
            mode,
            status,
            serve_path: None,
            latest_text: Some("Refactor the registry sync".into()),
            clean_text: Some("refactor the registry sync".into()),
            raw_text: Some("uh refactor the registry sync".into()),
            error_message: None,
            duration_label: "0:11".into(),
            revisions: vec![],
        }
    }

    #[test]
    fn hetero_layout_places_rows_after_the_expanded_one() {
        // 5 rows, row 1 expanded at 300px; collapsed 64 + spacing 6 → stride 70.
        let (c, e, s) = (64.0, 300.0, 6.0);
        assert_eq!(hetero_row_offset(0, 1, c, e, s), 0.0);
        assert_eq!(hetero_row_offset(1, 1, c, e, s), 70.0);
        // Row 2 starts after the expanded row: 70 + 300 + 6.
        assert_eq!(hetero_row_offset(2, 1, c, e, s), 376.0);
        assert_eq!(hetero_row_offset(3, 1, c, e, s), 446.0);
        // Scroll extent covers the expanded height, not 5 uniform rows.
        assert_eq!(hetero_total_height(5, c, e, s), 4.0 * 70.0 + 300.0);
        assert_eq!(hetero_total_height(0, c, e, s), 0.0);
    }

    #[test]
    fn hetero_visible_range_tracks_real_offsets_not_uniform_math() {
        let (c, e, s) = (64.0, 300.0, 6.0);
        // Viewport over the expanded row's tail: with uniform 64px math row
        // index ≈ 380/70 ≥ 5 (nothing rendered); the real layout still has
        // rows 1..5 on screen.
        let (first, last) = hetero_visible_rows(5, 1, c, e, s, 300.0, 600.0);
        assert_eq!((first, last), (1, 5));
        // Top of the list: row 0 plus the expanded row fill the viewport
        // (row 2 starts at 376, below the 200px bottom).
        let (first, last) = hetero_visible_rows(5, 1, c, e, s, 0.0, 200.0);
        assert_eq!((first, last), (0, 2));
        // Empty list.
        assert_eq!(hetero_visible_rows(0, 0, c, e, s, 0.0, 600.0), (0, 0));
    }

    #[test]
    fn status_words_match_handoff() {
        assert_eq!(status_word(SessionStatus::Ok).0, "ok");
        assert_eq!(status_word(SessionStatus::CleanupFallback).0, "fallback");
        assert_eq!(status_word(SessionStatus::TranscribeFailed).0, "failed");
        assert_eq!(status_word(SessionStatus::Cancelled).0, "cancelled");
        // Colors are distinct.
        assert_eq!(status_word(SessionStatus::Ok).1, accent::GREEN);
        assert_eq!(status_word(SessionStatus::CleanupFallback).1, accent::AMBER);
        assert_eq!(
            status_word(SessionStatus::TranscribeFailed).1,
            accent::RED_TEXT
        );
        assert_eq!(status_word(SessionStatus::Cancelled).1, text::TERTIARY);
    }

    #[test]
    fn has_text_only_for_ok_and_fallback() {
        assert!(row(1, SessionStatus::Ok, None, SessionMode::Clipboard).has_text());
        assert!(row(
            1,
            SessionStatus::CleanupFallback,
            None,
            SessionMode::Clipboard
        )
        .has_text());
        assert!(!row(
            1,
            SessionStatus::TranscribeFailed,
            None,
            SessionMode::Clipboard
        )
        .has_text());
        assert!(!row(1, SessionStatus::Cancelled, None, SessionMode::Clipboard).has_text());
    }

    #[test]
    fn command_rows_are_shell_or_serve() {
        assert!(row(1, SessionStatus::Ok, None, SessionMode::Shell).is_command());
        assert!(row(1, SessionStatus::Ok, None, SessionMode::Serve).is_command());
        assert!(!row(1, SessionStatus::Ok, None, SessionMode::Clipboard).is_command());
    }

    #[test]
    fn project_filter_matches() {
        let rows = vec![
            row(
                1,
                SessionStatus::Ok,
                Some("ai-resources"),
                SessionMode::Clipboard,
            ),
            row(2, SessionStatus::Ok, None, SessionMode::Clipboard),
            row(
                3,
                SessionStatus::Ok,
                Some("voice-to-text"),
                SessionMode::Clipboard,
            ),
        ];
        assert_eq!(filter_rows(&rows, &ProjectFilter::All, "").len(), 3);
        assert_eq!(filter_rows(&rows, &ProjectFilter::NoProject, "").len(), 1);
        let ai = filter_rows(&rows, &ProjectFilter::Project("ai-resources".into()), "");
        assert_eq!(ai.len(), 1);
        assert_eq!(ai[0].session_id, 1);
    }

    #[test]
    fn search_spans_transcript_and_revisions() {
        let mut r = row(1, SessionStatus::Ok, Some("p"), SessionMode::Clipboard);
        r.revisions = vec![RevisionVm {
            source: "typed",
            timestamp: "2:49 PM".into(),
            instructions: "keep it one sentence".into(),
            text: "Refactor the registry sync to poll by mtime.".into(),
        }];
        // Matches in raw transcript.
        assert_eq!(
            filter_rows(std::slice::from_ref(&r), &ProjectFilter::All, "uh").len(),
            1
        );
        // Matches in revision instruction.
        assert_eq!(
            filter_rows(
                std::slice::from_ref(&r),
                &ProjectFilter::All,
                "one sentence"
            )
            .len(),
            1
        );
        // Matches in revision text.
        assert_eq!(
            filter_rows(std::slice::from_ref(&r), &ProjectFilter::All, "mtime").len(),
            1
        );
        // No match.
        assert_eq!(
            filter_rows(std::slice::from_ref(&r), &ProjectFilter::All, "kubernetes").len(),
            0
        );
    }

    #[test]
    fn filter_label_resolves_project_name() {
        let names = |id: &str| {
            if id == "ai-resources" {
                Some("AI Resources".to_string())
            } else {
                None
            }
        };
        assert_eq!(ProjectFilter::All.label(names), "All projects");
        assert_eq!(ProjectFilter::NoProject.label(names), "(no project)");
        assert_eq!(
            ProjectFilter::Project("ai-resources".into()).label(names),
            "AI Resources"
        );
        // Unknown id falls back to the raw id.
        assert_eq!(ProjectFilter::Project("xyz".into()).label(names), "xyz");
    }

    #[test]
    fn haystack_skips_missing_fields() {
        let mut r = row(
            1,
            SessionStatus::TranscribeFailed,
            None,
            SessionMode::Clipboard,
        );
        r.raw_text = None;
        r.clean_text = None;
        r.latest_text = None;
        r.revisions = vec![];
        // No panic, empty haystack ⇒ only matched by empty query.
        assert_eq!(r.haystack(), "");
        assert!(widgets::search_matches(&r.haystack(), ""));
        assert!(!widgets::search_matches(&r.haystack(), "anything"));
    }
}
