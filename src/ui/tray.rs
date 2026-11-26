//! Menu-bar icon + tray dropdown menu (handoff §06 + §09, `tray.jsx` +
//! `windows.css` `.traymenu`).
//!
//! # Two halves, one seam
//! - **Pure menu model + icon rendering** (cross-platform, unit-tested): the
//!   menu *content/order* ([`TrayModel`] → [`MenuSpec`]) and the menu-bar
//!   template-image bytes ([`render_menubar_icon`]). These have no platform
//!   dependency, so they build and test everywhere.
//! - **Live wiring** (`cfg(target_os = "macos")`): builds the native `muda`
//!   menu from the [`MenuSpec`], installs it on a `tray-icon` `NSStatusItem`,
//!   and maps `MenuEvent` ids back to [`Command`]s. The egui layer never calls
//!   these directly — clicks become commands (spec § 5.6).
//!
//! Handoff §06: the menu-bar glyph is a monochrome **template** microphone that
//! inherits the bar's foreground color; Shama tints it only to signal state
//! (idle = foreground, recording/processing = cyan + glow, degraded = amber dot
//! badge, conflict = red dot badge). Handoff §09: the 268px dropdown has a
//! health header, a degraded/conflict banner, an active-project radio list
//! (None + non-removed projects), the Correct/History/Setup actions with keycap
//! hints, and a danger Quit. Disabled items drop to 40% and show "—".
//!
//! [`Command`]: crate::domain::commands::Command

use crate::domain::commands::Command;
use crate::domain::ids::ProjectId;
use crate::domain::state::{AppState, Health};

use super::theme::accent;

/// Stable menu-item ids — used as `muda` `MenuId`s and mapped back to commands
/// on click. Project rows carry the [`ProjectId`]; everything else is fixed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MenuAction {
    /// Set the active project to `None` ("None · global config").
    SetProjectNone,
    /// Set the active project to a specific id.
    SetProject(ProjectId),
    CorrectLast,
    OpenHistory,
    OpenSetup,
    Quit,
}

impl MenuAction {
    /// The stable string id for the native menu item (round-trips via
    /// [`Self::from_id`]). Project ids are namespaced so they never collide with
    /// the fixed actions.
    pub fn id(&self) -> String {
        match self {
            MenuAction::SetProjectNone => "project:__none".into(),
            MenuAction::SetProject(p) => format!("project:{p}"),
            MenuAction::CorrectLast => "action:correct".into(),
            MenuAction::OpenHistory => "action:history".into(),
            MenuAction::OpenSetup => "action:setup".into(),
            MenuAction::Quit => "action:quit".into(),
        }
    }

    /// Parse a menu id back into an action (returns `None` for unknown ids).
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "project:__none" => Some(MenuAction::SetProjectNone),
            "action:correct" => Some(MenuAction::CorrectLast),
            "action:history" => Some(MenuAction::OpenHistory),
            "action:setup" => Some(MenuAction::OpenSetup),
            "action:quit" => Some(MenuAction::Quit),
            other => other
                .strip_prefix("project:")
                .map(|p| MenuAction::SetProject(p.to_string())),
        }
    }

    /// Map a clicked menu action to the [`Command`] the actor consumes
    /// (spec § 5.6 / FR-G8: the tray never calls a backend directly). `Quit`
    /// goes through the §5.3/FR-G9 confirm flow via [`Command::Quit`] (not
    /// `QuitConfirmed`). Pure → unit-tested for every variant.
    pub fn to_command(&self) -> Command {
        match self {
            MenuAction::SetProjectNone => Command::SetActiveProject(None),
            MenuAction::SetProject(p) => Command::SetActiveProject(Some(p.clone())),
            MenuAction::CorrectLast => Command::CorrectLast,
            MenuAction::OpenHistory => Command::OpenHistory,
            MenuAction::OpenSetup => Command::OpenSetup,
            // Quit funnels through the confirm flow (FR-G9.3/4), not a direct
            // QuitConfirmed — the actor decides whether a prompt is needed.
            MenuAction::Quit => Command::Quit,
        }
    }
}

/// A project entry for the active-project radio list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TrayProject {
    pub id: ProjectId,
    pub name: String,
    /// Removed projects are filtered out of the tray list (handoff §09: "one
    /// row per *non-removed* project").
    pub removed: bool,
}

/// The data the tray menu is built from, projected from app state + registry.
/// (`PartialEq` only — [`Health`] does not implement `Eq`.)
#[derive(Clone, PartialEq, Debug)]
pub struct TrayModel {
    pub health: Health,
    pub active_project_id: Option<ProjectId>,
    pub projects: Vec<TrayProject>,
    /// Whether a correctable session exists (else "Correct" is disabled + "—").
    pub can_correct: bool,
    /// Whether a pipeline is active (busy) — disables actions (handoff §09).
    pub busy: bool,
}

impl TrayModel {
    /// Project a [`TrayModel`] from the live [`AppState`] + the registry project
    /// list (L5 wiring, FR-G8). `can_correct` is `last_session_id.is_some()` —
    /// the actor only bumps `last_session_id` for correctable sessions
    /// (`SessionStatus::is_correctable`), so it is the right enable signal.
    /// `busy` is derived from [`Phase::is_busy`]. Pure → unit-tested.
    pub fn from_state(state: &AppState, projects: &[(ProjectId, String, bool)]) -> Self {
        TrayModel {
            health: state.health,
            active_project_id: state.active_project_id.clone(),
            projects: projects
                .iter()
                .map(|(id, name, removed)| TrayProject {
                    id: id.clone(),
                    name: name.clone(),
                    removed: *removed,
                })
                .collect(),
            can_correct: state.last_session_id.is_some(),
            busy: state.phase.is_busy(),
        }
    }
}

/// The health pill text shown in the menu header (handoff §09 header label).
pub fn health_label(health: Health) -> &'static str {
    match health {
        Health::Ok => "Ready",
        Health::Degraded => "Cleanup unavailable",
        Health::Conflict => "Hotkey conflict",
        Health::Setup => "Setup needed",
    }
}

/// One row in the resolved menu spec — a flat, ordered list the native builder
/// (or a test) walks top→bottom. This is the single source of truth for menu
/// *content + order* (handoff §09 "the content and order are fixed").
/// (`PartialEq` only — the `Header`/`Banner` variants carry [`Health`].)
#[derive(Clone, PartialEq, Debug)]
pub enum MenuRow {
    /// Header with the wordmark + health dot/label.
    Header {
        health: Health,
    },
    /// Degraded/conflict banner (only emitted in those health states).
    Banner {
        health: Health,
    },
    /// A non-clickable section label (e.g. "ACTIVE PROJECT").
    Label(String),
    Separator,
    /// A radio row in the active-project list (`checked` = currently active).
    Radio {
        action: MenuAction,
        label: String,
        checked: bool,
        /// Optional trailing hint (e.g. "global config").
        hint: Option<String>,
    },
    /// A normal action row with an optional keycap hint, enabled flag, and the
    /// "—" placeholder when disabled (handoff §09).
    Item {
        action: MenuAction,
        label: String,
        keys: Option<&'static str>,
        enabled: bool,
        /// Renders as a red danger item (Quit).
        danger: bool,
    },
}

/// The full, ordered menu spec built from a [`TrayModel`].
#[derive(Clone, PartialEq, Debug)]
pub struct MenuSpec {
    pub rows: Vec<MenuRow>,
}

/// Build the menu spec (handoff §09 structure, top→bottom):
/// header · [banner] · sep · "Active project" label · None radio · project
/// radios · sep · Correct/History/Setup · sep · Quit.
pub fn build_menu(model: &TrayModel) -> MenuSpec {
    let mut rows = Vec::new();
    rows.push(MenuRow::Header {
        health: model.health,
    });

    // Health banner only for degraded/conflict (handoff §09).
    if matches!(model.health, Health::Degraded | Health::Conflict) {
        rows.push(MenuRow::Banner {
            health: model.health,
        });
    }

    rows.push(MenuRow::Separator);
    rows.push(MenuRow::Label("Active project".into()));
    rows.push(MenuRow::Radio {
        action: MenuAction::SetProjectNone,
        label: "None".into(),
        checked: model.active_project_id.is_none(),
        hint: Some("global config".into()),
    });
    for p in model.projects.iter().filter(|p| !p.removed) {
        rows.push(MenuRow::Radio {
            action: MenuAction::SetProject(p.id.clone()),
            label: p.name.clone(),
            checked: model.active_project_id.as_deref() == Some(p.id.as_str()),
            hint: None,
        });
    }

    rows.push(MenuRow::Separator);
    // Correct is disabled when busy OR no correctable session (handoff §09).
    rows.push(MenuRow::Item {
        action: MenuAction::CorrectLast,
        label: "Correct last result".into(),
        keys: Some("⌃⌥R"),
        enabled: !model.busy && model.can_correct,
        danger: false,
    });
    rows.push(MenuRow::Item {
        action: MenuAction::OpenHistory,
        label: "Open history".into(),
        keys: Some("⌃⌥V"),
        enabled: !model.busy,
        danger: false,
    });
    rows.push(MenuRow::Item {
        action: MenuAction::OpenSetup,
        label: "Setup & permissions…".into(),
        keys: None,
        enabled: true, // Setup is always reachable.
        danger: false,
    });

    rows.push(MenuRow::Separator);
    rows.push(MenuRow::Item {
        action: MenuAction::Quit,
        label: "Quit Shama".into(),
        keys: Some("⌘Q"),
        enabled: true,
        danger: true,
    });

    MenuSpec { rows }
}

// ===========================================================================
// Menu-bar template icon (handoff §06).
// ===========================================================================

/// Menu-bar icon tint state (handoff §06). Independent of the dropdown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconState {
    /// Idle — template foreground (the OS tints it; we emit near-white).
    Idle,
    /// Recording / processing — cyan with a soft glow.
    Active,
    /// Degraded — foreground glyph + small amber dot badge.
    Degraded,
    /// Hotkey conflict — foreground glyph + small red dot badge.
    Conflict,
}

impl IconState {
    /// Map app [`Health`] + a `busy` flag to the menu-bar icon state. Active
    /// (recording/processing) wins over health badges so the user sees live
    /// capture; otherwise degraded/conflict badges show (handoff §06/§13).
    pub fn resolve(health: Health, busy: bool) -> Self {
        if busy {
            return IconState::Active;
        }
        match health {
            Health::Degraded | Health::Setup => IconState::Degraded,
            Health::Conflict => IconState::Conflict,
            Health::Ok => IconState::Idle,
        }
    }

    /// Whether this state paints a corner badge dot, and its color.
    pub fn badge(self) -> Option<egui::Color32> {
        match self {
            IconState::Degraded => Some(accent::AMBER),
            IconState::Conflict => Some(accent::RED),
            IconState::Idle | IconState::Active => None,
        }
    }
}

/// Square RGBA template image for the menu-bar icon, `size`×`size` px.
///
/// Renders the outlined microphone (handoff §06: hollow capsule head, cradle,
/// stem, foot; 1.7px stroke) tinted per [`IconState`], plus a corner badge dot
/// (with a 1.5px void-colored ring) for degraded/conflict.
///
/// Returned as premultiplied-free RGBA8 (`tray_icon::Icon::from_rgba` shape).
/// Pure (no platform calls), so it is unit-tested for dimensions + badge.
pub fn render_menubar_icon(size: u32, state: IconState) -> Vec<u8> {
    let w = size as usize;
    let mut px = vec![0u8; w * w * 4]; // transparent

    // Foreground tint. The OS handles light/dark for a real template image; we
    // emit a near-white glyph for idle and cyan for active.
    let fg = match state {
        IconState::Active => (0x00u8, 0xe5u8, 0xffu8),
        _ => (0xf2u8, 0xf2u8, 0xf2u8),
    };

    let put = |px: &mut [u8], x: i32, y: i32, c: (u8, u8, u8), a: u8| {
        if x < 0 || y < 0 || x as usize >= w || y as usize >= w {
            return;
        }
        let i = (y as usize * w + x as usize) * 4;
        px[i] = c.0;
        px[i + 1] = c.1;
        px[i + 2] = c.2;
        px[i + 3] = a;
    };

    // Stroke a polyline/box in 0..24 space scaled to `size`.
    let scale = size as f32 / 24.0;
    let sw = (1.7 * scale).max(1.0);
    let stroke_line = |px: &mut [u8], p0: (f32, f32), p1: (f32, f32)| {
        let (x0, y0) = (p0.0 * scale, p0.1 * scale);
        let (x1, y1) = (p1.0 * scale, p1.1 * scale);
        let steps = ((x1 - x0).hypot(y1 - y0) / 0.5).ceil() as i32 + 1;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let cx = x0 + (x1 - x0) * t;
            let cy = y0 + (y1 - y0) * t;
            let r = (sw / 2.0).ceil() as i32;
            for dy in -r..=r {
                for dx in -r..=r {
                    if (dx * dx + dy * dy) as f32 <= (sw / 2.0).powi(2) {
                        put(px, cx as i32 + dx, cy as i32 + dy, fg, 255);
                    }
                }
            }
        }
    };

    // Capsule head (rounded rect outline ~ x9..15, y3..14): draw as 4 edges.
    let head = [
        ((9.0, 6.0), (9.0, 11.0)),
        ((15.0, 6.0), (15.0, 11.0)),
        ((9.0, 6.0), (12.0, 3.5)),
        ((12.0, 3.5), (15.0, 6.0)),
        ((9.0, 11.0), (12.0, 13.5)),
        ((12.0, 13.5), (15.0, 11.0)),
    ];
    for (a, b) in head {
        stroke_line(&mut px, a, b);
    }
    // Cradle arc (lower half), stem + foot.
    let cradle = [
        (5.0, 11.0),
        (6.0, 14.0),
        (8.5, 16.5),
        (12.0, 17.5),
        (15.5, 16.5),
        (18.0, 14.0),
        (19.0, 11.0),
    ];
    for w2 in cradle.windows(2) {
        stroke_line(&mut px, w2[0], w2[1]);
    }
    stroke_line(&mut px, (12.0, 17.5), (12.0, 21.0));
    stroke_line(&mut px, (9.0, 21.0), (15.0, 21.0));

    // Badge dot (top-right) with a void-colored ring (handoff §06).
    if let Some(badge) = state.badge() {
        let cx = (size as f32 * 0.78) as i32;
        let cy = (size as f32 * 0.22) as i32;
        let rr = ((size as f32) * 0.16).max(2.0);
        let ring = rr + (1.5 * scale);
        for dy in -(ring as i32)..=(ring as i32) {
            for dx in -(ring as i32)..=(ring as i32) {
                let d2 = (dx * dx + dy * dy) as f32;
                if d2 <= rr * rr {
                    put(
                        &mut px,
                        cx + dx,
                        cy + dy,
                        (badge.r(), badge.g(), badge.b()),
                        255,
                    );
                } else if d2 <= ring * ring {
                    // void-colored ring (#06090f).
                    put(&mut px, cx + dx, cy + dy, (0x06, 0x09, 0x0f), 255);
                }
            }
        }
    }

    px
}

// ===========================================================================
// Desktop live wiring (tray-icon + muda). Non-Send native handles, UI thread.
// ===========================================================================

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use desktop_impl::*;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod desktop_impl {
    use super::*;
    use muda::{Menu, MenuItem, PredefinedMenuItem};

    /// Build a native `muda` [`Menu`] from a [`MenuSpec`]. Radio rows are
    /// rendered as normal items with a leading "● "/"○ " marker (muda's
    /// CheckMenuItem is a checkbox, not a radio; a marker reads correctly in the
    /// native menu and keeps the active-project semantics). Disabled items use
    /// muda's `enabled` flag and a trailing "—" (handoff §09).
    pub fn build_native_menu(spec: &MenuSpec) -> Menu {
        let menu = Menu::new();
        for row in &spec.rows {
            match row {
                MenuRow::Separator => {
                    let _ = menu.append(&PredefinedMenuItem::separator());
                }
                MenuRow::Header { health } => {
                    // muda has no rich header; show the wordmark + status as a
                    // disabled item so the native menu still communicates state.
                    let item = MenuItem::with_id(
                        "header",
                        format!("Shama — {}", health_label(*health)),
                        false,
                        None,
                    );
                    let _ = menu.append(&item);
                }
                MenuRow::Banner { health } => {
                    let text = match health {
                        Health::Degraded => "claude not found — raw transcript only",
                        Health::Conflict => "Record hotkey conflict — open Setup → Rebind",
                        _ => "",
                    };
                    let item = MenuItem::with_id("banner", text, false, None);
                    let _ = menu.append(&item);
                }
                MenuRow::Label(text) => {
                    let item = MenuItem::with_id("label", text.to_uppercase(), false, None);
                    let _ = menu.append(&item);
                }
                MenuRow::Radio {
                    action,
                    label,
                    checked,
                    hint,
                } => {
                    let marker = if *checked { "● " } else { "○ " };
                    let suffix = hint
                        .as_deref()
                        .map(|h| format!("   ({h})"))
                        .unwrap_or_default();
                    let item = MenuItem::with_id(
                        action.id(),
                        format!("{marker}{label}{suffix}"),
                        true,
                        None,
                    );
                    let _ = menu.append(&item);
                }
                MenuRow::Item {
                    action,
                    label,
                    keys,
                    enabled,
                    danger: _,
                } => {
                    let suffix = if *enabled {
                        keys.map(|k| format!("   {k}")).unwrap_or_default()
                    } else {
                        "   —".to_string()
                    };
                    let item =
                        MenuItem::with_id(action.id(), format!("{label}{suffix}"), *enabled, None);
                    let _ = menu.append(&item);
                }
            }
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(health: Health, busy: bool, can_correct: bool) -> TrayModel {
        TrayModel {
            health,
            active_project_id: Some("voice-to-text".into()),
            projects: vec![
                TrayProject {
                    id: "ai-resources".into(),
                    name: "AI Resources".into(),
                    removed: false,
                },
                TrayProject {
                    id: "voice-to-text".into(),
                    name: "voice-to-text".into(),
                    removed: false,
                },
                TrayProject {
                    id: "ground-control".into(),
                    name: "Ground Control".into(),
                    removed: true,
                },
            ],
            can_correct,
            busy,
        }
    }

    #[test]
    fn menu_action_ids_roundtrip() {
        for a in [
            MenuAction::SetProjectNone,
            MenuAction::SetProject("ai-resources".into()),
            MenuAction::CorrectLast,
            MenuAction::OpenHistory,
            MenuAction::OpenSetup,
            MenuAction::Quit,
        ] {
            assert_eq!(
                MenuAction::from_id(&a.id()),
                Some(a.clone()),
                "roundtrip {a:?}"
            );
        }
        assert_eq!(MenuAction::from_id("bogus"), None);
    }

    #[test]
    fn build_menu_order_and_filtering() {
        let spec = build_menu(&model(Health::Ok, false, true));
        // Header first, no banner when Ok.
        assert!(matches!(spec.rows[0], MenuRow::Header { .. }));
        assert!(!spec
            .rows
            .iter()
            .any(|r| matches!(r, MenuRow::Banner { .. })));
        // Removed project ("Ground Control") is filtered from the radio list.
        let radios: Vec<_> = spec
            .rows
            .iter()
            .filter_map(|r| match r {
                MenuRow::Radio { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(radios, vec!["None", "AI Resources", "voice-to-text"]);
        // Active project radio is checked.
        let active_checked = spec.rows.iter().any(|r| {
            matches!(
                r, MenuRow::Radio { label, checked: true, .. } if label == "voice-to-text"
            )
        });
        assert!(active_checked);
        // Quit is the last row and danger.
        assert!(matches!(
            spec.rows.last().unwrap(),
            MenuRow::Item {
                action: MenuAction::Quit,
                danger: true,
                ..
            }
        ));
    }

    #[test]
    fn degraded_and_conflict_emit_banner() {
        for h in [Health::Degraded, Health::Conflict] {
            let spec = build_menu(&model(h, false, true));
            assert!(
                spec.rows
                    .iter()
                    .any(|r| matches!(r, MenuRow::Banner { .. })),
                "banner for {h:?}"
            );
        }
    }

    #[test]
    fn correct_disabled_when_busy_or_no_session() {
        // No correctable session.
        let spec = build_menu(&model(Health::Ok, false, false));
        let correct = spec.rows.iter().find_map(|r| match r {
            MenuRow::Item {
                action: MenuAction::CorrectLast,
                enabled,
                ..
            } => Some(*enabled),
            _ => None,
        });
        assert_eq!(correct, Some(false));
        // Busy disables Correct AND History.
        let spec = build_menu(&model(Health::Ok, true, true));
        for want in [MenuAction::CorrectLast, MenuAction::OpenHistory] {
            let enabled = spec.rows.iter().find_map(|r| match r {
                MenuRow::Item {
                    action, enabled, ..
                } if *action == want => Some(*enabled),
                _ => None,
            });
            assert_eq!(
                enabled,
                Some(false),
                "{want:?} should be disabled when busy"
            );
        }
    }

    #[test]
    fn icon_state_resolution_and_badges() {
        // Busy always shows active (cyan), regardless of health.
        assert_eq!(
            IconState::resolve(Health::Conflict, true),
            IconState::Active
        );
        assert_eq!(IconState::resolve(Health::Ok, false), IconState::Idle);
        assert_eq!(
            IconState::resolve(Health::Degraded, false),
            IconState::Degraded
        );
        assert_eq!(
            IconState::resolve(Health::Conflict, false),
            IconState::Conflict
        );
        // Setup health reuses the amber (degraded) badge.
        assert_eq!(
            IconState::resolve(Health::Setup, false),
            IconState::Degraded
        );
        // Badge colors.
        assert_eq!(IconState::Idle.badge(), None);
        assert_eq!(IconState::Active.badge(), None);
        assert_eq!(IconState::Degraded.badge(), Some(accent::AMBER));
        assert_eq!(IconState::Conflict.badge(), Some(accent::RED));
    }

    #[test]
    fn menubar_icon_has_expected_dimensions_and_badge() {
        let rgba = render_menubar_icon(18, IconState::Idle);
        assert_eq!(rgba.len(), 18 * 18 * 4);
        // Idle has some opaque glyph pixels but no badge-colored pixels.
        let opaque = rgba.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(opaque > 0, "idle icon must draw a glyph");

        // Degraded must contain amber pixels (the badge).
        let amber = render_menubar_icon(18, IconState::Degraded);
        let has_amber = amber.chunks_exact(4).any(|p| {
            p[3] == 255
                && p[0] == accent::AMBER.r()
                && p[1] == accent::AMBER.g()
                && p[2] == accent::AMBER.b()
        });
        assert!(has_amber, "degraded icon must paint an amber badge");

        // Conflict must contain red pixels.
        let red = render_menubar_icon(18, IconState::Conflict);
        let has_red = red.chunks_exact(4).any(|p| {
            p[3] == 255
                && p[0] == accent::RED.r()
                && p[1] == accent::RED.g()
                && p[2] == accent::RED.b()
        });
        assert!(has_red, "conflict icon must paint a red badge");
    }

    #[test]
    fn health_labels_match_handoff() {
        assert_eq!(health_label(Health::Ok), "Ready");
        assert_eq!(health_label(Health::Degraded), "Cleanup unavailable");
        assert_eq!(health_label(Health::Conflict), "Hotkey conflict");
        assert_eq!(health_label(Health::Setup), "Setup needed");
    }

    // ---- menu-id ↔ Command mapping (FR-G8 / L5 wiring) ----

    #[test]
    fn menu_action_maps_to_command() {
        assert!(matches!(
            MenuAction::SetProjectNone.to_command(),
            Command::SetActiveProject(None)
        ));
        assert!(matches!(
            MenuAction::SetProject("p1".into()).to_command(),
            Command::SetActiveProject(Some(id)) if id == "p1"
        ));
        assert!(matches!(
            MenuAction::CorrectLast.to_command(),
            Command::CorrectLast
        ));
        assert!(matches!(
            MenuAction::OpenHistory.to_command(),
            Command::OpenHistory
        ));
        assert!(matches!(
            MenuAction::OpenSetup.to_command(),
            Command::OpenSetup
        ));
        // Quit funnels through the confirm flow, NOT QuitConfirmed.
        assert!(matches!(MenuAction::Quit.to_command(), Command::Quit));
    }

    #[test]
    fn menu_id_string_maps_through_to_command() {
        // The full round-trip the eframe tick performs: raw muda id → action →
        // command. Covers a namespaced project id and a fixed action.
        let cmd = MenuAction::from_id("project:ai-resources")
            .unwrap()
            .to_command();
        assert!(matches!(cmd, Command::SetActiveProject(Some(id)) if id == "ai-resources"));
        let cmd = MenuAction::from_id("action:quit").unwrap().to_command();
        assert!(matches!(cmd, Command::Quit));
    }

    #[test]
    fn tray_model_from_state_projects_busy_and_can_correct() {
        use crate::domain::state::{AppState, Phase};
        let projects = vec![
            (
                "ai-resources".to_string(),
                "AI Resources".to_string(),
                false,
            ),
            ("gone".to_string(), "Gone".to_string(), true),
        ];
        // Idle + a correctable last session → not busy, can_correct.
        let state = AppState {
            phase: Phase::Idle,
            active_project_id: Some("ai-resources".into()),
            last_session_id: Some(42),
            health: Health::Ok,
            ..Default::default()
        };
        let m = TrayModel::from_state(&state, &projects);
        assert!(!m.busy);
        assert!(m.can_correct);
        assert_eq!(m.active_project_id.as_deref(), Some("ai-resources"));
        assert_eq!(m.projects.len(), 2);
        assert!(m.projects[1].removed);

        // Busy phase + no last session → busy, cannot correct.
        let busy = AppState {
            phase: Phase::Transcribing,
            last_session_id: None,
            health: Health::Degraded,
            ..Default::default()
        };
        let m = TrayModel::from_state(&busy, &projects);
        assert!(m.busy);
        assert!(!m.can_correct);
        assert_eq!(m.health, Health::Degraded);
    }
}
