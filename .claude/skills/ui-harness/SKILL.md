---
name: ui-harness
description: >-
  Visually test and verify Shama's egui UI in-process with the egui_kittest
  harness — snapshot-test a surface, take screenshots to confirm a change looks
  right, simulate clicks and assert the emitted action, and add or update PNG
  baselines. Use when asked to verify/validate a UI change, screenshot a surface
  (correction/history/setup/indicator/toast), snapshot-test or regression-test a
  surface, drive a surface with a click, debug why a surface renders wrong, or
  re-baseline snapshots. This is the egui equivalent of Playwright for this app.
allowed-tools: Read, Edit, Write, Glob, Grep, Bash(cargo test:*), Bash(UPDATE_SNAPSHOTS=1 cargo test:*), Bash(cargo clippy:*), Bash(rm:*), Bash(ls:*)
---

# Shama egui UI harness

In-process UI testing via `egui_kittest` (the egui analog of Playwright). Renders the **real** UI surfaces to an offscreen wgpu texture, diffs PNGs against committed baselines, and drives surfaces with simulated clicks — all inside `cargo test`. Deterministic, headless, no window, **no dev server, no Chrome/Playwright MCP, no display**. Do not call `ensure_dev_server` for this.

- **Living template / source of truth:** `tests/ui_correction.rs` (the `themed_harness` helper, `SNAPSHOT_PPP`/`INTERACTION_PPP`, snapshot + interaction examples). Copy its patterns; don't reinvent them.
- **Baselines:** `tests/snapshots/*.png` (committed). `*.new.png` / `*.diff.png` are transient and gitignored.
- **Dep (already present):** `egui_kittest = { version = "0.34.3", features = ["wgpu", "snapshot"] }` in `[dev-dependencies]`.
- Theme is installed via `shama::ui::theme::install_theme(ctx)` — surfaces will render wrong (or panic on named font families) without it. `themed_harness` handles this.

## Commands

```bash
cargo test --test ui_correction                       # run a surface's tests
cargo test --test ui_correction correction_default_snapshot   # one test
UPDATE_SNAPSHOTS=1 cargo test --test ui_correction    # accept/refresh baselines
```

A failing snapshot writes `tests/snapshots/<name>.new.png` + `<name>.diff.png`. **Always `Read` those PNGs to eyeball the change** — never blind-accept a baseline. Clean up stray `*.new.png`/`*.diff.png` when done.

## Workflow A — verify a change to an existing surface

1. Run the surface's snapshot tests.
2. If they fail, `Read` the `.diff.png` and `.new.png`.
3. Intended change → `UPDATE_SNAPSHOTS=1 cargo test --test <file>` to re-baseline (then `Read` the new baseline once to confirm). Unintended → fix the code; the test guards you.

## Workflow B — add screenshot coverage for a surface

Create `tests/ui_<surface>.rs` modeled on `tests/ui_correction.rs`:
1. Copy the `themed_harness` helper + the `SNAPSHOT_PPP`/`INTERACTION_PPP` constants verbatim. (If you're adding the *second* test file, instead factor these into `tests/ui_harness/mod.rs` and `mod ui_harness;` from each — don't copy-paste a third time.)
2. Build the surface's view-model/state for each **meaningful state** (empty / populated / loading / error / disabled) and `harness.snapshot("<surface>_<state>")` each. Snapshots are how you "walk every feature" — enumerate states, don't try to click through them.
3. Host at the **real window width** the app uses (find it in `main.rs`, e.g. correction = `WIDTH` 460), and pass `reduced_motion = true` + a fixed `time` (0.0) so animations don't make snapshots flaky.
4. Generate → `Read` every `.new.png` → accept with `UPDATE_SNAPSHOTS=1`.

## Workflow C — verify an interaction emits the right action

```rust
let mut harness = themed_harness(egui::vec2(WIDTH, H), INTERACTION_PPP, |ui| { /* draw, capture action */ });
harness.get_by_label("Apply correction").click();
harness.run();
assert_eq!(*action.borrow(), Some(Expected::Variant));
```

`get_by_label` matches a widget's AccessKit label. **Shama's custom-painted `widgets.rs` primitives emit no label unless they call `widget_info`** — `button()` does; `chip`/`keycap`/`ghost_icon_button` do not yet. If a query returns "No nodes found", add the label to the primitive (see references).

## Gotchas (read before debugging a failure)

- **Interaction tests MUST use `INTERACTION_PPP = 1.0`.** egui scales AccessKit bounds by `pixels_per_point`, but kittest clicks at the *logical* center — at ppp 2.0 every click misses and the action is `None`. Snapshots use 2.0 (crisp); interaction uses 1.0.
- **Clicks land at the widget's center; off-screen widgets can't be clicked.** A `None` action with the node *found* usually means the control rendered outside the window — a layout bug, not a test bug.
- **Long unwrapped text in a `ui.horizontal` widens its column and breaks sibling right-alignment** (pushes right-pinned buttons off-screen). This is a recurring real bug class in this codebase — when content is clipped/off-screen, suspect this first. Fix: wrap (`ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap)`) or truncate.
- **Host like the real app** (a `CentralPanel` at the real width), not a bare unbounded `Ui`, or `right_to_left` content falsely overflows.

Full template, the `widget_info` snippet, and the extended lessons catalog: `references/gotchas.md`.
