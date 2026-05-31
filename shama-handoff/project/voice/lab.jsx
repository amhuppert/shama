/* Design Notes (design rationale surface). */

const NOTE_SECTIONS = [
  { h: "Out of the way by default", b: "There is no persistent window. The whole product is a menu-bar icon plus surfaces that appear on a hotkey and dismiss themselves. While you dictate into another app, the only thing on screen is a small pill anchored below the notch — it never steals focus or covers your work." },
  { h: "Built for egui, not against it", b: "egui is immediate-mode: flat fills from a 6-step elevation scale, 1px borders, three corner radii, feathered shadows (so a cyan glow is a real Shadow, not a hack), custom fonts, and cheap shapes like the level-meter bars. Everything here paints in egui. No backdrop-blur or rich gradients on app surfaces — those appear only on the simulated macOS menu bar, which is the OS, not us." },
  { h: "Colour is semantic", b: "Electric cyan = live / active / primary, dialled down at rest and brightened only while recording. Amber = degraded (cleanup unavailable). Red = conflict / error / destructive. Violet = shell mode. Green = success. Nothing is coloured for decoration." },
  { h: "Mono-first typography", b: "Geist Mono carries all chrome — labels, time, status, commands — for an instrument-panel feel and tabular numerals on the timer. Anybody (display) sets window titles and the wordmark. Manrope (body) is used only for transcript prose, where reading comfort matters." },
  { h: "Progressive density", b: "The pill is tiny. The tray menu is compact. History is the densest surface — virtualized rows that expand in place to reveal raw text and the full revision chain. Each surface is exactly as big as its job and no bigger." },
  { h: "Honest, durable states", b: "Every spec state has a face: recording, transcribing, cleaning, refining; cleanup-fallback (amber), transcribe-failed (red), cancelled (grey); degraded and hotkey-conflict health; first-run setup and fix-dependencies. The correction window keeps failed instructions and offers retry rather than discarding your words." },
];

function DesignNotes({ onClose }) {
  return (
    <div className="win surface-noise" style={{ width: 560 }}>
      <div className="win-head">
        <Icon name="dot" size={15} style={{ color: "var(--accent)" }} />
        <span className="win-title">Design notes</span>
        <span className="win-sub">why it looks the way it does</span>
        <span className="grow" />
        <button className="iconbtn" onClick={onClose}><Icon name="x" /></button>
      </div>
      <div className="scroll" style={{ overflowY: "auto", padding: "18px 20px", display: "flex", flexDirection: "column", gap: 18 }}>
        {NOTE_SECTIONS.map((s, i) => (
          <div key={i} style={{ display: "flex", flexDirection: "column", gap: 5 }}>
            <span className="win-title" style={{ fontSize: "0.84rem", color: "var(--accent)" }}>{s.h}</span>
            <p className="cc-prose" style={{ margin: 0, fontSize: "0.84rem", color: "var(--text-secondary)" }}>{s.b}</p>
          </div>
        ))}
      </div>
    </div>
  );
}

window.DesignNotes = DesignNotes;
