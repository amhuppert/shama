//! Tier-1 UI automation for the **History** viewer (handoff §10) via
//! `egui_kittest`. History is where the per-project chips and the project-filter
//! popover live, so these snapshots are the visual check that switching the
//! filter scopes the list to the right project (and that "removed"/"(no
//! project)" chips render correctly).
//!
//! Re-baseline after an intentional change:
//!   `UPDATE_SNAPSHOTS=1 cargo test --test ui_history`

use shama::history::models::{SessionMode, SessionStatus};
use shama::ui::history::{
    show_history, FilterProject, HistoryRowVm, HistoryUiState, ProjectFilter, HEIGHT, WIDTH,
};

mod ui_harness;
use ui_harness::{themed_harness, SNAPSHOT_PPP};

/// A clipboard session row in a registered project.
fn row(
    id: i64,
    project_id: Option<&str>,
    project_name: Option<&str>,
    removed: bool,
    text: &str,
) -> HistoryRowVm {
    HistoryRowVm {
        session_id: id,
        timestamp: "May 30, 2:48 PM".into(),
        project_id: project_id.map(str::to_string),
        project_name: project_name.map(str::to_string),
        project_removed: removed,
        mode: SessionMode::Clipboard,
        status: SessionStatus::Ok,
        serve_path: None,
        latest_text: Some(text.into()),
        clean_text: Some(text.into()),
        raw_text: Some(format!("uh {text}")),
        error_message: None,
        duration_label: "0:11".into(),
        revisions: Vec::new(),
    }
}

/// A representative, mixed-project history: an active project, a *removed*
/// project (id retained, no longer registered), and a no-project session.
fn mixed_rows() -> Vec<HistoryRowVm> {
    vec![
        row(
            3,
            Some("ai-resources"),
            Some("AI Resources"),
            false,
            "Refactor the registry sync to poll by mtime.",
        ),
        row(
            2,
            Some("voice-to-text"),
            Some("voice-to-text"),
            true, // removed from the registry → "· removed" chip
            "Add a retention policy to the history store.",
        ),
        row(1, None, None, false, "Quick note with no active project."),
    ]
}

/// The filter popover's project list (registered projects only + a removed one).
fn filter_projects() -> Vec<FilterProject> {
    vec![
        FilterProject {
            id: "ai-resources".into(),
            name: "AI Resources".into(),
            removed: false,
        },
        FilterProject {
            id: "voice-to-text".into(),
            name: "voice-to-text".into(),
            removed: true,
        },
    ]
}

#[test]
fn history_projects_mixed_snapshot() {
    let rows = mixed_rows();
    let mut state = HistoryUiState::default();
    let projects = filter_projects();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), SNAPSHOT_PPP, move |ui| {
        show_history(
            ui,
            &rows,
            &mut state,
            &projects,
            "forever",
            "~/Library/Application Support/Shama/history.sqlite",
        );
    });
    harness.snapshot("history_projects_mixed");
}

#[test]
fn history_expanded_row_snapshot() {
    // One row expanded (with a loaded revision chain) among collapsed rows:
    // the two-height virtualization must place the rows *after* the expanded
    // one below its real height — no overlap, no clipped tail.
    let mut rows = vec![
        row(
            6,
            Some("ai-resources"),
            Some("AI Resources"),
            false,
            "First collapsed row.",
        ),
        row(
            5,
            Some("ai-resources"),
            Some("AI Resources"),
            false,
            "The expanded session.",
        ),
        row(4, None, None, false, "Row directly below the expanded one."),
        row(3, None, None, false, "Another collapsed row."),
        row(2, None, None, false, "Yet another collapsed row."),
        row(1, None, None, false, "Last row — must stay reachable."),
    ];
    rows[1].revisions = vec![
        shama::ui::history::RevisionVm {
            source: "original",
            timestamp: "2:48 PM".into(),
            instructions: String::new(),
            text: "The expanded session.".into(),
        },
        shama::ui::history::RevisionVm {
            source: "typed",
            timestamp: "2:49 PM".into(),
            instructions: "make it shorter".into(),
            text: "Expanded session.".into(),
        },
    ];
    let mut state = HistoryUiState {
        expanded: Some(5),
        ..Default::default()
    };
    let projects = filter_projects();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), SNAPSHOT_PPP, move |ui| {
        show_history(
            ui,
            &rows,
            &mut state,
            &projects,
            "forever",
            "~/Library/Application Support/Shama/history.sqlite",
        );
    });
    harness.snapshot("history_expanded_row");
}

#[test]
fn history_filter_popover_open_snapshot() {
    let rows = mixed_rows();
    let mut state = HistoryUiState {
        show_filter_popover: true,
        ..Default::default()
    };
    let projects = filter_projects();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), SNAPSHOT_PPP, move |ui| {
        show_history(
            ui,
            &rows,
            &mut state,
            &projects,
            "forever",
            "~/Library/Application Support/Shama/history.sqlite",
        );
    });
    harness.snapshot("history_filter_popover_open");
}

#[test]
fn history_filtered_to_project_snapshot() {
    // Filter scoped to "AI Resources" → only its session shows; header count and
    // the filter-button label reflect the active project.
    // The store query supplies the filtered page to the renderer.
    let rows = vec![mixed_rows().remove(0)];
    let mut state = HistoryUiState {
        filter: ProjectFilter::Project("ai-resources".into()),
        ..Default::default()
    };
    let projects = filter_projects();
    let mut harness = themed_harness(egui::vec2(WIDTH, HEIGHT), SNAPSHOT_PPP, move |ui| {
        show_history(
            ui,
            &rows,
            &mut state,
            &projects,
            "forever",
            "~/Library/Application Support/Shama/history.sqlite",
        );
    });
    harness.snapshot("history_filtered_to_project");
}
