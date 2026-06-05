# egui UI harness — template + lessons catalog

Extended detail for the `ui-harness` skill. The canonical, compiling version of everything here lives in `tests/ui_correction.rs` — prefer copying from that file. This reference exists so the patterns survive even if that file moves, and to record *why* each choice is the way it is.

## The `themed_harness` helper

Hosts a surface exactly like the real app: a `CentralPanel` at the real window width, with the Shama design system installed. Installs the theme on frame 0 and **skips drawing that frame** (named brand font families don't exist until `set_fonts` lands — drawing before that renders fallback fonts or panics), then `run()` settles the themed UI.

```rust
use egui_kittest::kittest::Queryable; // brings get_by_label / get_by_role into scope
use egui_kittest::Harness;
use shama::ui::theme;

const SNAPSHOT_PPP: f32 = 2.0;     // retina-crisp, agent-legible PNGs
const INTERACTION_PPP: f32 = 1.0;  // MUST be 1.0 — see "ppp" lesson below

fn themed_harness<'a>(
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
                theme::install_theme(ctx);
                installed = true;
                ctx.request_repaint();
                return;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme::bg::SURFACE))
                .show(ctx, |ui| draw(ui));
        });
    harness.run();
    harness
}
```

## Snapshot test shape

```rust
#[test]
fn correction_default_snapshot() {
    let target = /* build view-model */;
    let mut state = /* surface state */;
    let mut harness = themed_harness(egui::vec2(460.0, 520.0), SNAPSHOT_PPP, |ui| {
        show_correction(ui, &target, &mut state, idle_flags(), false, false, /*time*/ 0.0, /*reduced_motion*/ true);
    });
    harness.snapshot("correction_default"); // panics on mismatch; writes .new/.diff
}
```

## Interaction test shape

```rust
#[test]
fn correction_apply_emits_submit() {
    let target = /* ... */;
    let mut state = /* ... with text set ... */;
    let action: std::cell::RefCell<Option<CorrectionAction>> = std::cell::RefCell::new(None);
    let mut harness = themed_harness(egui::vec2(460.0, 520.0), INTERACTION_PPP, |ui| {
        if let Some(a) = show_correction(ui, &target, &mut state, idle_flags(), false, false, 0.0, true) {
            *action.borrow_mut() = Some(a);
        }
    });
    harness.get_by_label("Apply correction").click();
    harness.run();
    assert_eq!(*action.borrow(), Some(CorrectionAction::Submit { instructions: "…".into() }));
}
```

State/target borrowing: capture the emitted action through a `RefCell` borrowed by the closure; read `*action.borrow()` after `run()` (the closure isn't executing between runs). `state` may be moved/`&mut`-borrowed into the closure — don't also read it outside while the harness is alive.

## Making a custom widget clickable (AccessKit label)

Shama's `widgets.rs` primitives paint manually (`allocate_exact_size` + painter) instead of using `ui.button()`, so they emit **no** accessibility node and `get_by_label` can't find them. The shared `button()` was fixed by adding, right before it returns its `Response`:

```rust
resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
```

This is non-visual (snapshots unchanged), improves real screen-reader a11y, and is the right place to fix it (one change covers every button across every surface). `chip`, `keycap`, and `ghost_icon_button` still lack labels — add the same one-liner (with the appropriate `WidgetType`/label) to whichever you need to target in a test. Prefer fixing the primitive over querying by position.

## Lessons catalog (the why)

- **ppp ≠ 1.0 breaks clicks.** egui multiplies the AccessKit bounds it emits by `pixels_per_point`; kittest's `node.rect().center()` is then in physical pixels but is fed back as *logical* pointer coords. At ppp 2.0 a click lands at 2× and registers nothing (`action == None` with the node found). Keep snapshots crisp at 2.0, run interaction at 1.0. Verified empirically — switching only the ppp flips the test red/green.

- **Found-but-None means off-screen, not "no click."** If `get_by_label` succeeds but the action is `None`, the widget likely rendered outside the window clip rect (egui rejects pointer events there). Screenshot the surface and look — it's almost always a layout overflow.

- **Unwrapped text in a `horizontal` row is the #1 layout-bug source here.** A long `ui.label` in a non-wrapping `ui.horizontal` takes its full natural width, which widens the parent column past the window; any `right_to_left` siblings (footer buttons, header ×) then anchor to that widened edge and fall off-screen. It cascades: one overflowing element (e.g. an error strip) can eject the buttons of a *different* row below it. Fixes: set `ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap)` (and `horizontal_top` for icon+text flex-start), or truncate. The correction footer + fail-strip both had this.

- **Host faithfully.** A bare `build_ui` gives the surface an unbounded-width `Ui`, so `right_to_left`/`set_width` content overflows the canvas and snapshots look broken even when the app is fine. Use the ctx-based `build` + `CentralPanel` at the real window width (look it up in `main.rs`). The deprecation warning on `build` is expected and `#[allow(deprecated)]`-ed — it's the only builder entry that exposes a `Context` for a panel.

- **Determinism.** Pass `reduced_motion = true` and a fixed `time` (0.0) so spinners/pulses don't vary between runs. Avoid wall-clock-derived content in snapshotted view-models.

- **Review before accepting.** On failure, `Read` `tests/snapshots/<name>.new.png` (the actual render) and `<name>.diff.png` (highlighted differences). Only then `UPDATE_SNAPSHOTS=1`. Baselines encode "current truth" — a careless accept enshrines a bug.

- **Cross-machine caveat.** Baselines are rendered here via wgpu→Metal; GPU/font anti-aliasing differs across machines/backends, so baselines can show small diffs on a different host. egui_kittest applies a tolerance, but treat large CI diffs on a new machine as environmental, not necessarily a regression.

- **Snapshots cover breadth; interaction tests cover behavior.** To validate "every feature renders," enumerate states and snapshot — don't try to click a surface into each state. Use interaction tests narrowly: confirm a control emits the expected `*Action`.
