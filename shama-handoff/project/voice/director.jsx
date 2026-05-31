/* Prototype controller component. */

function Director({ phase, surface, health, activeProjectId, failCorr,
                    onRecord, onShell, onCorrect, onHistory, onTray, onSetup,
                    onSetHealth, onSetProject, onSetFailCorr, onNotes, onCancel }) {
  const busy = phase && phase !== null;
  const recording = phase === "recording" || phase === "corr-recording";
  return (
    <div className="director">
      <div className="dir-brand">
        <span className="dn"><Icon name="wave" size={14} />Shama</span>
        <span className="dl">prototype controller</span>
      </div>

      <div className="dir-group">
        <span className="gl">Trigger</span>
        <div className="dir-row">
          <button className={`dir-btn ${recording && phase === "recording" ? "active" : ""}`} onClick={onRecord}>
            <Icon name="mic" />{phase === "recording" ? "Stop" : "Record"}<span className="k">⌃⌥Space</span>
          </button>
          <button className={`dir-btn ${phase === "recording" ? "" : ""}`} onClick={onShell} disabled={busy}>
            <Icon name="terminal" />Shell<span className="k">⌃⌥S</span>
          </button>
          <button className="dir-btn" onClick={onCorrect} disabled={busy}>
            <Icon name="edit" />Correct<span className="k">⌃⌥R</span>
          </button>
          <button className="dir-btn" onClick={onHistory} disabled={busy}>
            <Icon name="clock" />History<span className="k">⌃⌥V</span>
          </button>
          <button className={`dir-btn ${surface === "tray" ? "active" : ""}`} onClick={onTray}>
            <Icon name="chevron-down" />Tray
          </button>
          <button className={`dir-btn ${surface === "setup" ? "active" : ""}`} onClick={onSetup}>
            <Icon name="cog" />Setup
          </button>
          {busy && <button className="dir-btn" onClick={onCancel} style={{ color: "var(--red-text)", borderColor: "rgba(255,61,90,0.35)" }}><Icon name="x" />Cancel</button>}
        </div>
      </div>

      <div className="dir-group">
        <span className="gl">App health</span>
        <div className="dir-row">
          <div className="dir-seg">
            <button className={health === "ok" ? "on ready" : ""} onClick={() => onSetHealth("ok")}>Ready</button>
            <button className={health === "degraded" ? "on deg" : ""} onClick={() => onSetHealth("degraded")}>Degraded</button>
            <button className={health === "conflict" ? "on con" : ""} onClick={() => onSetHealth("conflict")}>Conflict</button>
          </div>
        </div>
      </div>

      <div className="dir-group">
        <span className="gl">Active project</span>
        <div className="dir-row">
          <select className="dir-select" value={activeProjectId || ""} onChange={(e) => onSetProject(e.target.value || null)}>
            <option value="">(no project)</option>
            {PROJECTS.filter((p) => !p.removed).map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
          <label className="dir-check" title="Make the next correction's cleanup fail">
            <input type="checkbox" checked={failCorr} onChange={(e) => onSetFailCorr(e.target.checked)} />fail
          </label>
        </div>
      </div>

      <div className="dir-group">
        <span className="gl">Rationale</span>
        <div className="dir-row">
          <button className={`dir-btn ${surface === "notes" ? "active" : ""}`} onClick={onNotes}><Icon name="dot" />Design notes</button>
        </div>
      </div>
    </div>
  );
}

window.Director = Director;
