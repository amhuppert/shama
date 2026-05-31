/* Recording indicator pill — Card layout (the committed direction).
   egui-honest: solid fills, 1px border, radii, a feathered cyan glow shadow,
   and a bar-based level meter (real egui would sample mic amplitude). */

const PHASE_LABEL = {
  recording: "Recording", transcribing: "Transcribing",
  cleaning: "Cleaning", refining: "Refining",
};

function LevelMeter({ mode, n = 28 }) {
  // mode: 'live' (mic amplitude) | 'proc' (processing wave)
  const bars = [];
  for (let i = 0; i < n; i++) {
    const dur = mode === "live" ? 0.6 + ((i * 7) % 9) * 0.07 : 1.1;
    const delay = mode === "live" ? (i * 53 % 90) / 100 : i * 0.06;
    bars.push(<span key={i} className="bar" style={{ animationDuration: `${dur}s`, animationDelay: `${delay}s` }} />);
  }
  return <span className={`meter ${mode}`}>{bars}</span>;
}

function PhaseGlyph({ phase, live }) {
  if (phase === "recording" || (phase === "refining" && live)) {
    return <span className="pill-dotbox"><span className="dot dot-live" /></span>;
  }
  return <span className="pill-spin" />;
}

function ShellBadge() {
  return <span className="pill-shell"><Icon name="terminal" size={12} />shell</span>;
}

function Pill({ phase = "recording", elapsed = "0:00", project, mode = "clipboard", live, onCancel }) {
  const isLive = live !== undefined ? live : (phase === "recording");
  const meterMode = isLive ? "live" : "proc";
  const label = PHASE_LABEL[phase] || "Recording";
  const projLabel = project || "(no project)";
  const liveClass = isLive ? "live" : "";

  return (
    <div className={`pill-c surface-noise ${liveClass}`}>
      <div className="c-top">
        <PhaseGlyph phase={phase} live={isLive} />
        <span className="pill-phase">{label}</span>
        <span className="grow" />
        <span className={`pill-time ${isLive ? "" : "proc"}`}>{elapsed}</span>
        {onCancel && (
          <button className="pill-cancel" title="Cancel (esc)" onClick={onCancel}><Icon name="x" /></button>
        )}
      </div>
      <div className="c-meter">
        <LevelMeter mode={meterMode} n={28} />
      </div>
      <div className="c-foot">
        <Icon name="folder" size={12} style={{ color: "var(--text-tertiary)" }} />
        <span className="pill-proj" style={{ flex: 1 }}>{projLabel}</span>
        {mode === "shell" ? <ShellBadge /> : null}
      </div>
    </div>
  );
}

Object.assign(window, { Pill, LevelMeter });
