//! The Setup / Fix-dependencies + Rebind window (handoff §12, `setup.jsx` +
//! `windows.css` `.setup-*`/`.dep-*`/`.rebind-*`/`.kc`). A 540px window with two
//! views toggled from the footer: **Dependencies** (default) and **Hotkeys**.
//!
//! Dependencies view: an optional first-run hero, platform-appropriate dependency
//! rows (macOS includes Input Monitoring and Launch at login; Linux describes X11
//! shortcuts and omits unsupported launch-at-login controls), a plaintext-storage
//! disclosure, and a footer (view toggle · "N items need attention"/"All set" ·
//! primary). Rebind view: four hotkey rows with capturing pulse + conflict red.
//!
//! The viewport emits [`SetupAction`]s the caller routes to platform backends
//! (grant mic, enter key, locate claude, optionally install a LaunchAgent, rebind
//! a hotkey);
//! it never calls a platform API directly (spec § 5.6 / § 8).

use egui::{Color32, CornerRadius, Sense, Stroke, StrokeKind, Ui, Vec2};

use crate::domain::ids::HotkeyId;
use crate::platform::{Accelerator, Modifiers};

use super::icons::{self, Glyph};
use super::theme::{accent, bg, border, radius, text};
use super::widgets::{self, BtnSize, BtnVariant, KeycapSize, font};

/// Window width (handoff §17: "Setup / Rebind 540px wide").
pub const WIDTH: f32 = 540.0;

/// The two Setup sub-views.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetupView {
    Dependencies,
    Hotkeys,
}

/// A dependency's health (handoff §12 "Row states").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DepState {
    /// Green tile + check; satisfied.
    Ok,
    /// Red tile + tinted bg + primary action; blocks recording.
    Blocker,
    /// Amber tile + tinted bg; works but reduced (e.g. claude missing).
    Degraded,
}

/// Which dependency a row represents (stable id for the [`SetupAction`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DepId {
    Microphone,
    InputMonitoring,
    OpenAiKey,
    ClaudeCli,
    Notifications,
    LaunchAtLogin,
}

impl DepId {
    /// The glyph for the row's status tile (handoff §12 / `setup.jsx` DEP_DEFS).
    pub fn icon(self) -> Glyph {
        match self {
            DepId::Microphone => Glyph::Mic,
            DepId::InputMonitoring => Glyph::Kbd,
            DepId::OpenAiKey => Glyph::Lock,
            DepId::ClaudeCli => Glyph::Terminal,
            DepId::Notifications => Glyph::Warn,
            DepId::LaunchAtLogin => Glyph::Refresh,
        }
    }
}

/// A single dependency row's data (projected by L5 from the platform self-test).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DepRow {
    pub id: DepId,
    pub state: DepState,
    /// Display name ("Microphone access").
    pub name: String,
    /// One-line description / current value.
    pub description: String,
    /// The status word ("Granted" / "Not found" / "Required" …).
    pub status_word: String,
    /// The action button label, if any ("Open System Settings" / "Replace…").
    pub action_label: Option<String>,
}

impl DepRow {
    /// The status-word color for the row state.
    pub fn status_color(&self) -> Color32 {
        match self.state {
            DepState::Ok => accent::GREEN,
            DepState::Blocker => accent::RED_TEXT,
            DepState::Degraded => accent::AMBER,
        }
    }
}

/// A hotkey binding row for the Rebind view.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HotkeyRow {
    pub id: HotkeyId,
    /// Display name ("Record (clipboard)").
    pub name: String,
    /// The platform display chord (for example `"⌃⌥Space"` on macOS or
    /// `"Ctrl+Alt+Space"` on Linux/X11).
    pub combo: String,
    /// Whether this binding failed to register (conflict → red).
    pub conflict: bool,
    /// Original backend error shown when registration failed. This distinguishes
    /// a chord collision from a systemic issue such as Wayland or a missing
    /// X11 display, where recording another chord cannot fix the problem.
    pub failure: Option<String>,
}

/// What the user did in the Setup window this frame.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SetupAction {
    /// Run a dependency's action button (mic grant / enter key / locate claude…).
    RunDepAction(DepId),
    /// Submit an inline API-key entry → write to the OS credential store and
    /// re-check dependencies (§4.0.2).
    SubmitApiKey(String),
    /// Switch the visible view.
    SwitchView(SetupView),
    /// Begin capturing a new chord for a hotkey.
    StartRebind(HotkeyId),
    /// A new chord was captured for a hotkey (FR-G2.1) → the caller
    /// unregister+register it on the [`HotkeyBackend`] and persist the envelope.
    ///
    /// [`HotkeyBackend`]: crate::platform::HotkeyBackend
    ChordCaptured { id: HotkeyId, accel: Accelerator },
    /// Cancel an in-progress capture.
    CancelRebind,
    /// Close the window / finish setup.
    Close,
}

/// Map a captured egui key chord (a non-modifier [`egui::Key`] press + the
/// currently-held [`egui::Modifiers`]) to a platform [`Accelerator`] (FR-G2.1).
/// Returns `None` for a key that has no stable `KeyboardEvent.code`
/// representation the hotkey backend can register (e.g. `Copy`/`Paste`/`Pipe`),
/// so the capture is simply ignored and the row keeps listening. Pure →
/// unit-tested.
///
/// macOS mapping: `⌘` (egui `mac_cmd`) → [`Modifiers::meta`]; `ctrl`/`alt`/`shift`
/// map directly. Linux/X11 uses the direct `ctrl`/`alt`/`shift` flags. (egui sets
/// `command == ctrl` off-Mac, so `meta` is read from the true ⌘ flag, not
/// `command`.)
pub fn egui_chord_to_accelerator(key: egui::Key, mods: egui::Modifiers) -> Option<Accelerator> {
    let code = egui_key_to_code(key)?;
    let accel_mods = Modifiers {
        ctrl: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
        meta: mods.mac_cmd,
    };
    Some(Accelerator::new(accel_mods, code))
}

/// Map an [`egui::Key`] to a `KeyboardEvent.code` token (`Key::S` → `"KeyS"`,
/// `Key::Num5` → `"Digit5"`, `Key::Space` → `"Space"`, `Key::F5` → `"F5"`).
/// Returns `None` for keys without a clean code token (clipboard/editing pseudo
/// keys, bracket/punctuation that varies by layout, `BrowserBack`).
fn egui_key_to_code(key: egui::Key) -> Option<String> {
    use egui::Key;
    // Letters A–Z → KeyA..KeyZ.
    if let Some(c) = key.symbol_or_name().chars().next() {
        if matches!(
            key,
            Key::A
                | Key::B
                | Key::C
                | Key::D
                | Key::E
                | Key::F
                | Key::G
                | Key::H
                | Key::I
                | Key::J
                | Key::K
                | Key::L
                | Key::M
                | Key::N
                | Key::O
                | Key::P
                | Key::Q
                | Key::R
                | Key::S
                | Key::T
                | Key::U
                | Key::V
                | Key::W
                | Key::X
                | Key::Y
                | Key::Z
        ) && c.is_ascii_alphabetic()
        {
            return Some(format!("Key{}", c.to_ascii_uppercase()));
        }
    }
    let token = match key {
        Key::Num0 => "Digit0",
        Key::Num1 => "Digit1",
        Key::Num2 => "Digit2",
        Key::Num3 => "Digit3",
        Key::Num4 => "Digit4",
        Key::Num5 => "Digit5",
        Key::Num6 => "Digit6",
        Key::Num7 => "Digit7",
        Key::Num8 => "Digit8",
        Key::Num9 => "Digit9",
        Key::Space => "Space",
        Key::Enter => "Enter",
        Key::Tab => "Tab",
        Key::Escape => "Escape",
        Key::Backspace => "Backspace",
        Key::Delete => "Delete",
        Key::Insert => "Insert",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::Minus => "Minus",
        Key::Equals => "Equal",
        Key::Comma => "Comma",
        Key::Period => "Period",
        Key::Semicolon => "Semicolon",
        Key::Slash => "Slash",
        Key::Backslash => "Backslash",
        Key::Backtick => "Backquote",
        Key::Quote => "Quote",
        Key::OpenBracket => "BracketLeft",
        Key::CloseBracket => "BracketRight",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        // No stable code token (clipboard/editing pseudo keys, layout-variant
        // punctuation, browser keys) → ignore the capture.
        _ => return None,
    };
    Some(token.to_string())
}

/// Count the blocking dependencies (drives the footer "N items need attention").
pub fn count_blockers(deps: &[DepRow]) -> usize {
    deps.iter().filter(|d| d.state == DepState::Blocker).count()
}

/// Count shortcuts that are not currently registered.
pub fn count_hotkey_conflicts(hotkeys: &[HotkeyRow]) -> usize {
    hotkeys.iter().filter(|hotkey| hotkey.conflict).count()
}

/// Mutable UI state for the Setup window.
#[derive(Clone, Debug)]
pub struct SetupUiState {
    pub view: SetupView,
    /// The hotkey currently capturing a new chord, if any.
    pub capturing: Option<HotkeyId>,
    /// Inline OpenAI API-key entry buffer; `Some` while the secret field is open
    /// (Enter key… / Replace…), `None` otherwise (§4.0.2).
    pub api_key_input: Option<String>,
}

impl Default for SetupUiState {
    fn default() -> Self {
        SetupUiState {
            view: SetupView::Dependencies,
            capturing: None,
            api_key_input: None,
        }
    }
}

/// Draw the Setup window. `first_run` shows the welcome hero; `done_label` is
/// the primary footer button ("Start using Shama" / "Done"). `time`/`reduced`
/// drive the capturing keycap pulse.
#[allow(clippy::too_many_arguments)]
pub fn show_setup(
    ui: &mut Ui,
    state: &mut SetupUiState,
    deps: &[DepRow],
    hotkeys: &[HotkeyRow],
    first_run: bool,
    done_label: &str,
    time: f64,
    reduced_motion: bool,
) -> Option<SetupAction> {
    let mut action = None;
    ui.set_width(WIDTH);

    // --- Header ---
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        if state.view == SetupView::Hotkeys {
            // Back chevron.
            if back_button(ui) {
                state.view = SetupView::Dependencies;
                action = Some(SetupAction::SwitchView(SetupView::Dependencies));
            }
        } else {
            let (ir, _) = ui.allocate_exact_size(Vec2::splat(17.0), Sense::hover());
            icons::paint(ui.painter(), Glyph::Cog, ir, accent::CYAN);
        }
        let title = if state.view == SetupView::Hotkeys {
            "Hotkeys"
        } else {
            "Setup"
        };
        ui.label(
            egui::RichText::new(title)
                .font(widgets::display(font::WIN_TITLE))
                .color(text::PRIMARY),
        );
        let sub = match state.view {
            SetupView::Hotkeys => "4 bindings".to_string(),
            SetupView::Dependencies => {
                if first_run {
                    "first launch".into()
                } else {
                    "fix dependencies".into()
                }
            }
        };
        ui.label(
            egui::RichText::new(sub)
                .font(widgets::mono(font::HINT))
                .color(text::TERTIARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::ghost_icon_button(ui, Glyph::X).clicked() {
                action = Some(SetupAction::Close);
            }
        });
    });
    ui.separator();

    // --- Body ---
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(ui.available_height() - 56.0)
        .show(ui, |ui| match state.view {
            SetupView::Dependencies => {
                if first_run {
                    setup_hero(ui);
                }
                ui.add_space(widgets::spacing::MD);
                for d in deps {
                    if let Some(a) = dep_row(ui, d) {
                        match a {
                            // Open the inline secret field instead of bubbling the
                            // RunDepAction up (the caller has no OS sheet to show).
                            SetupAction::RunDepAction(DepId::OpenAiKey) => {
                                if state.api_key_input.is_none() {
                                    state.api_key_input = Some(String::new());
                                }
                            }
                            other => action = Some(other),
                        }
                    }
                    // Inline OpenAI API-key entry field, shown under its row while
                    // open (§4.0.2). Submit → write to the platform credential
                    // store and re-check dependencies.
                    if d.id == DepId::OpenAiKey && state.api_key_input.is_some() {
                        if let Some(a) = api_key_field(ui, state.api_key_input.as_mut().unwrap()) {
                            match a {
                                ApiKeyFieldEvent::Submit(key) => {
                                    state.api_key_input = None;
                                    action = Some(SetupAction::SubmitApiKey(key));
                                }
                                ApiKeyFieldEvent::Cancel => state.api_key_input = None,
                            }
                        }
                    }
                    ui.add_space(6.0);
                }
                ui.add_space(widgets::spacing::SM);
                disclosure(ui);
            }
            SetupView::Hotkeys => {
                ui.add_space(widgets::spacing::MD);
                // While a row captures, read the next non-modifier key press + the
                // held modifiers from egui input and convert to an Accelerator
                // (FR-G2.1). Only touch input while capturing (lazy), once per frame
                // so a single press maps to one chord.
                let captured = match state.capturing {
                    Some(id) => read_captured_chord(ui).map(|accel| (id, accel)),
                    None => None,
                };
                for h in hotkeys {
                    let capturing = state.capturing == Some(h.id);
                    if let Some(a) = rebind_row(ui, h, capturing, time, reduced_motion) {
                        match a {
                            SetupAction::StartRebind(id) => state.capturing = Some(id),
                            SetupAction::CancelRebind => state.capturing = None,
                            other => action = Some(other),
                        }
                    }
                    ui.add_space(7.0);
                }
                if let Some((id, accel)) = captured {
                    // Capture complete: stop listening + emit the chord to L5.
                    state.capturing = None;
                    action = Some(SetupAction::ChordCaptured { id, accel });
                }
            }
        });

    // --- Footer ---
    ui.separator();
    ui.allocate_ui_with_layout(
        Vec2::new(WIDTH, 32.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let toggle_label = if state.view == SetupView::Hotkeys {
                "Dependencies"
            } else {
                "Hotkeys"
            };
            if widgets::button(ui, toggle_label, BtnVariant::Default, BtnSize::Small, true)
                .clicked()
            {
                let next = if state.view == SetupView::Hotkeys {
                    SetupView::Dependencies
                } else {
                    SetupView::Hotkeys
                };
                state.view = next;
                action = Some(SetupAction::SwitchView(next));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(ui, done_label, BtnVariant::Primary, BtnSize::Default, true)
                    .clicked()
                {
                    action = Some(SetupAction::Close);
                }
                // Status summary (left of the primary).
                if state.view == SetupView::Dependencies {
                    let blockers = count_blockers(deps);
                    let hotkey_conflicts = count_hotkey_conflicts(hotkeys);
                    if blockers > 0 {
                        ui.label(
                            egui::RichText::new(format!(
                                "{blockers} item{} need attention",
                                if blockers == 1 { "" } else { "s" }
                            ))
                            .font(widgets::mono(font::HINT))
                            .color(accent::RED_TEXT),
                        );
                    } else if hotkey_conflicts > 0 {
                        ui.label(
                            egui::RichText::new(format!(
                                "{hotkey_conflicts} hotkey binding{} need attention",
                                if hotkey_conflicts == 1 { "" } else { "s" }
                            ))
                            .font(widgets::mono(font::HINT))
                            .color(accent::RED_TEXT),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new("All set")
                                .font(widgets::mono(font::HINT))
                                .color(accent::GREEN),
                        );
                    }
                }
            });
        },
    );

    action
}

/// The first-run welcome hero (waveform mark · "Welcome to Shama" · pitch with
/// inline platform-appropriate default-shortcut keycaps).
fn setup_hero(ui: &mut Ui) {
    egui::Frame::new()
        .inner_margin(egui::Margin { left: 22, right: 22, top: 22, bottom: 18 })
        .show(ui, |ui| {
            let (mr, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
            icons::paint(ui.painter(), Glyph::Wave, mr, accent::CYAN);
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Welcome to ").font(widgets::display(font::HERO)).color(text::PRIMARY));
                ui.label(egui::RichText::new("Shama").font(widgets::display(font::HERO)).color(accent::CYAN));
            });
            ui.add_space(9.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(egui::RichText::new("Press").font(widgets::mono(font::HINT)).color(text::SECONDARY));
                let (control, alt) = default_hotkey_modifier_labels();
                widgets::keycap(ui, control, KeycapSize::Menu, false);
                widgets::keycap(ui, alt, KeycapSize::Menu, false);
                widgets::keycap(ui, "Space", KeycapSize::Menu, false);
                ui.label(
                    egui::RichText::new(
                        "anywhere to dictate. Shama transcribes, cleans up, and copies the result to your clipboard — then gets out of the way. A few things first.",
                    )
                    .font(widgets::mono(font::HINT))
                    .color(text::SECONDARY),
                );
            });
        });
    ui.separator();
}

#[cfg(target_os = "macos")]
fn default_hotkey_modifier_labels() -> (&'static str, &'static str) {
    ("⌃", "⌥")
}

#[cfg(not(target_os = "macos"))]
fn default_hotkey_modifier_labels() -> (&'static str, &'static str) {
    ("Ctrl", "Alt")
}

/// A single dependency row (status tile · name+desc · status word · action).
fn dep_row(ui: &mut Ui, d: &DepRow) -> Option<SetupAction> {
    let mut action = None;
    let (bg_fill, border_c) = match d.state {
        DepState::Ok => (bg::BASE, border::SUBTLE),
        DepState::Blocker => (
            Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 10), // ~0.04
            Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 77),
        ),
        DepState::Degraded => (
            Color32::from_rgba_unmultiplied(0xff, 0xb3, 0x00, 10),
            Color32::from_rgba_unmultiplied(0xff, 0xb3, 0x00, 77),
        ),
    };
    egui::Frame::new()
        .fill(bg_fill)
        .stroke(Stroke::new(1.0_f32, border_c))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(egui::Margin::symmetric(13, 12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                // Status tile (34px) — green check when ok, else the dep icon.
                dep_tile(ui, d);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        egui::RichText::new(&d.name)
                            .font(widgets::mono(font::FIELD))
                            .strong()
                            .color(text::PRIMARY),
                    );
                    ui.label(
                        egui::RichText::new(&d.description)
                            .font(widgets::mono(font::HINT))
                            .color(text::TERTIARY),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(label) = &d.action_label {
                        let variant = if d.state == DepState::Blocker {
                            BtnVariant::Primary
                        } else {
                            BtnVariant::Default
                        };
                        if widgets::button(ui, label, variant, BtnSize::Small, true).clicked() {
                            action = Some(SetupAction::RunDepAction(d.id));
                        }
                    }
                    ui.label(
                        egui::RichText::new(&d.status_word)
                            .font(widgets::mono(font::CHIP))
                            .color(d.status_color()),
                    );
                });
            });
        });
    action
}

/// The 34px status tile (`.dep-ico`) tinted per state.
fn dep_tile(ui: &mut Ui, d: &DepRow) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
    let (tile_border, glyph_col) = match d.state {
        DepState::Ok => (
            Color32::from_rgba_unmultiplied(0x00, 0xe6, 0x76, 77),
            accent::GREEN,
        ),
        DepState::Blocker => (
            Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 77),
            accent::RED_TEXT,
        ),
        DepState::Degraded => (
            Color32::from_rgba_unmultiplied(0xff, 0xb3, 0x00, 77),
            accent::AMBER,
        ),
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius::MD), bg::RAISED);
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius::MD),
        Stroke::new(1.0_f32, tile_border),
        StrokeKind::Inside,
    );
    let glyph = if d.state == DepState::Ok {
        Glyph::Check
    } else {
        d.id.icon()
    };
    let g = egui::Rect::from_center_size(rect.center(), Vec2::splat(18.0));
    icons::paint(painter, glyph, g, glyph_col);
}

/// The plaintext-storage privacy disclosure (`.setup-disclosure`).
fn disclosure(ui: &mut Ui) {
    egui::Frame::new()
        .fill(bg::BASE)
        .stroke(Stroke::new(1.0_f32, border::SUBTLE))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(egui::Margin::symmetric(13, 11))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (lr, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                icons::paint(ui.painter(), Glyph::Lock, lr, text::TERTIARY);
                ui.label(
                    egui::RichText::new(disclosure_text())
                        .font(widgets::mono(font::HINT))
                        .color(text::TERTIARY),
                );
            });
        });
}

#[cfg(target_os = "macos")]
fn disclosure_text() -> &'static str {
    "Your transcripts are saved to disk in plain text at ~/Library/Application Support/Shama/history.sqlite so you can browse history later. Use Clear history or a shorter retention policy if that's not what you want. Only your API key is held in the Keychain."
}

#[cfg(target_os = "linux")]
fn disclosure_text() -> &'static str {
    "Your transcripts are saved to disk in plain text at $XDG_DATA_HOME/shama/history.sqlite (normally ~/.local/share/shama/history.sqlite) so you can browse history later. Use Clear history or a shorter retention policy if that's not what you want. Only your API key is held in the Secret Service credential store."
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn disclosure_text() -> &'static str {
    "Your transcripts are saved to disk in plain text so you can browse history later. Use Clear history or a shorter retention policy if that's not what you want. Only your API key is held in the OS credential store."
}

/// A single Rebind row (name · status line · keycaps · Re-record button).
fn rebind_row(
    ui: &mut Ui,
    h: &HotkeyRow,
    capturing: bool,
    time: f64,
    reduced_motion: bool,
) -> Option<SetupAction> {
    let mut action = None;
    let border_c = if h.conflict {
        Color32::from_rgba_unmultiplied(0xff, 0x3d, 0x5a, 77)
    } else {
        border::SUBTLE
    };
    egui::Frame::new()
        .fill(bg::BASE)
        .stroke(Stroke::new(1.0_f32, border_c))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(egui::Margin::symmetric(13, 11))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 11.0;
                ui.vertical(|ui| {
                    // Reserve enough horizontal room for the keycaps and the
                    // Re-record button. Long backend errors wrap within this
                    // column instead of pushing the actionable controls off the
                    // right edge of the 540-point Setup window.
                    ui.set_width(275.0);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        egui::RichText::new(&h.name)
                            .font(widgets::mono(font::FIELD))
                            .color(text::PRIMARY),
                    );
                    let (status, col) = if capturing {
                        ("Press a new chord…", accent::CYAN)
                    } else if let Some(failure) = h.failure.as_deref() {
                        (failure, accent::RED_TEXT)
                    } else if h.conflict {
                        ("Failed: unavailable or in use", accent::RED_TEXT)
                    } else {
                        ("OK · registered", accent::GREEN)
                    };
                    ui.label(
                        egui::RichText::new(status)
                            .font(widgets::mono(font::CHIP))
                            .color(col),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn_label = if capturing { "Cancel" } else { "Re-record" };
                    if widgets::button(ui, btn_label, BtnVariant::Default, BtnSize::Small, true)
                        .clicked()
                    {
                        action = Some(if capturing {
                            SetupAction::CancelRebind
                        } else {
                            SetupAction::StartRebind(h.id)
                        });
                    }
                    // Keycaps (pulse + cyan border while capturing).
                    if capturing {
                        capturing_keycap(ui, time, reduced_motion);
                    } else {
                        hotkey_keycap_strip(ui, &h.combo, KeycapSize::Large, h.conflict);
                    }
                });
            });
        });
    action
}

/// Render a platform-formatted hotkey as separate keycaps. macOS display strings
/// are compact glyph runs; Linux/X11 display strings use `+`-separated key names.
fn hotkey_keycap_strip(ui: &mut Ui, combo: &str, size: KeycapSize, captured: bool) {
    #[cfg(target_os = "macos")]
    widgets::keycap_strip(ui, combo, size, captured);

    #[cfg(not(target_os = "macos"))]
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for cap in combo.split('+').filter(|cap| !cap.is_empty()) {
            widgets::keycap(ui, cap, size, captured);
        }
    });
}

/// Read the next captured chord from egui input while a Rebind row is capturing
/// (FR-G2.1): the first non-modifier [`egui::Key`] key-*down* this frame plus the
/// modifiers held at that press, mapped to a platform [`Accelerator`] via
/// [`egui_chord_to_accelerator`]. Returns `None` if no key was pressed this frame
/// or the key has no registerable code token (the row keeps listening). Escape is
/// ignored here (the caller's Cancel button handles aborting a capture).
fn read_captured_chord(ui: &Ui) -> Option<Accelerator> {
    ui.input(|i| {
        for event in &i.events {
            if let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                if *key == egui::Key::Escape {
                    return None;
                }
                if let Some(accel) = egui_chord_to_accelerator(*key, *modifiers) {
                    return Some(accel);
                }
            }
        }
        None
    })
}

/// What happened in the inline API-key entry field this frame.
enum ApiKeyFieldEvent {
    /// Submit the non-empty key to the OS credential store and re-check
    /// dependencies (§4.0.2).
    Submit(String),
    /// Dismiss the field without saving.
    Cancel,
}

/// The inline OpenAI API-key secret entry field (§4.0.2). A masked single-line
/// field + Save/Cancel; Enter or Save submits a non-empty key. The key is never
/// shown in plaintext and is written to the OS credential store by the caller.
fn api_key_field(ui: &mut Ui, buf: &mut String) -> Option<ApiKeyFieldEvent> {
    let mut event = None;
    egui::Frame::new()
        .fill(bg::BASE)
        .stroke(Stroke::new(1.0_f32, border::SUBTLE))
        .corner_radius(CornerRadius::same(radius::MD))
        .inner_margin(egui::Margin::symmetric(13, 11))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                let edit = egui::TextEdit::singleline(buf)
                    .password(true)
                    .font(widgets::mono(font::FIELD))
                    .text_color(text::PRIMARY)
                    .hint_text(egui::RichText::new("sk-…").color(text::TERTIARY))
                    .desired_width(f32::INFINITY)
                    .background_color(bg::RAISED);
                let resp = ui.add(edit);
                if resp.has_focus() {
                    ui.painter().rect_stroke(
                        resp.rect,
                        CornerRadius::same(radius::MD),
                        Stroke::new(1.0_f32, accent::CYAN),
                        StrokeKind::Inside,
                    );
                }
                let submit_via_enter =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_save = !buf.trim().is_empty();
                    if widgets::button(ui, "Save", BtnVariant::Primary, BtnSize::Small, can_save)
                        .clicked()
                        || (submit_via_enter && can_save)
                    {
                        event = Some(ApiKeyFieldEvent::Submit(buf.trim().to_string()));
                    }
                    if widgets::button(ui, "Cancel", BtnVariant::Default, BtnSize::Small, true)
                        .clicked()
                    {
                        event = Some(ApiKeyFieldEvent::Cancel);
                    }
                });
            });
        });
    event
}

/// The pulsing cyan "…" keycap shown while capturing a new chord.
fn capturing_keycap(ui: &mut Ui, time: f64, reduced_motion: bool) {
    let (_scale, opacity) = if reduced_motion {
        (1.0, 1.0)
    } else {
        widgets::pulse(time / 1.2 * 1.6)
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(30.0, 30.0), Sense::hover());
    let painter = ui.painter();
    let cyan = widgets::fade(accent::CYAN, opacity);
    painter.rect_filled(rect, CornerRadius::same(6), bg::RAISED);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, cyan),
        StrokeKind::Inside,
    );
    // glow ring.
    painter.rect_stroke(
        rect.expand(2.0),
        CornerRadius::same(6),
        Stroke::new(2.0_f32, widgets::fade(accent::CYAN, opacity * 0.3)),
        StrokeKind::Outside,
    );
    let g = ui
        .painter()
        .layout_no_wrap("…".to_string(), widgets::mono(font::KEYCAP), cyan);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, cyan);
}

/// The header back chevron (rotated chevron-right). Returns true on click.
fn back_button(ui: &mut Ui) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius::MD), bg::RAISED);
    }
    let col = if resp.hovered() {
        text::PRIMARY
    } else {
        text::SECONDARY
    };
    // Use chevron-down rotated is hard; just draw a left-pointing chevron via
    // mirrored chevron-right points.
    let painter = ui.painter();
    let c = rect.center();
    let s = 5.0;
    painter.line_segment(
        [c + egui::vec2(s, -s), c + egui::vec2(-s, 0.0)],
        Stroke::new(1.5_f32, col),
    );
    painter.line_segment(
        [c + egui::vec2(-s, 0.0), c + egui::vec2(s, s)],
        Stroke::new(1.5_f32, col),
    );
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_copy_names_shortcut_and_storage_conventions() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(default_hotkey_modifier_labels(), ("⌃", "⌥"));
            assert!(disclosure_text().contains("Library/Application Support/Shama"));
            assert!(disclosure_text().contains("Keychain"));
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(default_hotkey_modifier_labels(), ("Ctrl", "Alt"));
            assert!(disclosure_text().contains("$XDG_DATA_HOME/shama/history.sqlite"));
            assert!(disclosure_text().contains("Secret Service"));
            assert!(!disclosure_text().contains("Library/Application Support"));
        }
    }

    fn dep(id: DepId, state: DepState) -> DepRow {
        DepRow {
            id,
            state,
            name: "x".into(),
            description: "y".into(),
            status_word: "z".into(),
            action_label: None,
        }
    }

    #[test]
    fn count_blockers_counts_only_blockers() {
        let deps = vec![
            dep(DepId::Microphone, DepState::Blocker),
            dep(DepId::OpenAiKey, DepState::Blocker),
            dep(DepId::ClaudeCli, DepState::Degraded),
            dep(DepId::Notifications, DepState::Ok),
        ];
        assert_eq!(count_blockers(&deps), 2);
        // All-ok ⇒ 0.
        let ok = vec![dep(DepId::Microphone, DepState::Ok)];
        assert_eq!(count_blockers(&ok), 0);
    }

    #[test]
    fn count_hotkey_conflicts_counts_only_failed_rows() {
        let row = |id, conflict| HotkeyRow {
            id,
            name: "shortcut".into(),
            combo: "Ctrl+Alt+X".into(),
            conflict,
            failure: conflict.then(|| "registration failed".into()),
        };
        let hotkeys = vec![
            row(HotkeyId::RecordClipboard, false),
            row(HotkeyId::RecordShell, true),
            row(HotkeyId::CorrectLast, true),
        ];
        assert_eq!(count_hotkey_conflicts(&hotkeys), 2);
    }

    #[test]
    fn status_colors_match_state() {
        assert_eq!(
            dep(DepId::Microphone, DepState::Ok).status_color(),
            accent::GREEN
        );
        assert_eq!(
            dep(DepId::Microphone, DepState::Blocker).status_color(),
            accent::RED_TEXT
        );
        assert_eq!(
            dep(DepId::Microphone, DepState::Degraded).status_color(),
            accent::AMBER
        );
    }

    #[test]
    fn dep_icons_are_assigned() {
        assert_eq!(DepId::Microphone.icon(), Glyph::Mic);
        assert_eq!(DepId::InputMonitoring.icon(), Glyph::Kbd);
        assert_eq!(DepId::OpenAiKey.icon(), Glyph::Lock);
        assert_eq!(DepId::ClaudeCli.icon(), Glyph::Terminal);
        assert_eq!(DepId::Notifications.icon(), Glyph::Warn);
        assert_eq!(DepId::LaunchAtLogin.icon(), Glyph::Refresh);
    }

    #[test]
    fn default_view_is_dependencies() {
        let s = SetupUiState::default();
        assert_eq!(s.view, SetupView::Dependencies);
        assert!(s.capturing.is_none());
        assert!(s.api_key_input.is_none());
    }

    #[test]
    fn egui_chord_maps_ctrl_alt_letter_to_accelerator() {
        // Ctrl+Alt+S → our CTRL_ALT modifiers + "KeyS" (matches the default chord
        // serialization), the inverse of the Rebind capture path (FR-G2.1).
        let mods = egui::Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        let accel = egui_chord_to_accelerator(egui::Key::S, mods).unwrap();
        assert_eq!(accel, Accelerator::new(Modifiers::CTRL_ALT, "KeyS"));
        // It round-trips through the chord string used for persistence.
        assert_eq!(accel.to_chord_string(), "Ctrl+Alt+S");
    }

    #[test]
    fn egui_chord_maps_space_digits_and_cmd_modifier() {
        // Space is a named code; ⌘ (mac_cmd) maps to meta, not command/ctrl.
        let mods = egui::Modifiers {
            mac_cmd: true,
            command: true,
            ..Default::default()
        };
        let accel = egui_chord_to_accelerator(egui::Key::Space, mods).unwrap();
        assert_eq!(accel.code, "Space");
        assert!(accel.mods.meta && !accel.mods.ctrl);
        // Digits map to Digit<N>.
        let accel = egui_chord_to_accelerator(egui::Key::Num5, egui::Modifiers::default()).unwrap();
        assert_eq!(accel.code, "Digit5");
        // A function key maps verbatim.
        let accel = egui_chord_to_accelerator(egui::Key::F8, egui::Modifiers::default()).unwrap();
        assert_eq!(accel.code, "F8");
    }

    #[test]
    fn egui_chord_rejects_keys_without_code_token() {
        // Clipboard/editing pseudo keys have no registerable code token.
        assert!(egui_chord_to_accelerator(egui::Key::Copy, egui::Modifiers::default()).is_none());
        assert!(egui_chord_to_accelerator(egui::Key::Paste, egui::Modifiers::default()).is_none());
    }
}
