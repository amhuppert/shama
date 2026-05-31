/* Tray dropdown menu — anchored under the menu-bar icon. */

function TrayMenu({ health, activeProjectId, projects, canCorrect, busy,
                    onSetProject, onOpenHistory, onOpenSetup, onCorrect, onQuit, onClose }) {
  const stop = (e) => e.stopPropagation();
  const KeyHint = ({ combo }) => (
    <span className="tm-keys">
      {combo.map((k, i) => <kbd key={i} className={`tm-key ${k.length > 1 ? "wide" : ""}`}>{k}</kbd>)}
    </span>
  );
  const visibleProjects = projects.filter((p) => !p.removed);
  const stateMeta = {
    ok:       { dot: "dot-green", text: "Ready" },
    degraded: { dot: "dot-amber", text: "Cleanup unavailable" },
    conflict: { dot: "dot-red",   text: "Hotkey conflict" },
    setup:    { dot: "dot-amber", text: "Setup needed" },
  }[health] || { dot: "dot-green", text: "Ready" };

  return (
    <div className="traymenu surface-noise" onClick={stop}>
      <div className="tm-head">
        <span className="tm-mark"><Icon name="wave" size={18} /></span>
        <span className="tm-name">Shama</span>
        <span className="tm-state"><span className={`dot ${stateMeta.dot}`} />{stateMeta.text}</span>
      </div>

      {health === "degraded" && (
        <div className="tm-banner amber">
          <Icon name="warn" size={15} />
          <span><b>claude</b> binary not found — recordings produce raw transcript only. Open Setup to locate it.</span>
        </div>
      )}
      {health === "conflict" && (
        <div className="tm-banner red">
          <Icon name="warn" size={15} />
          <span>Record hotkey <b>⌃⌥Space</b> is already claimed. Open Setup → Rebind to fix.</span>
        </div>
      )}

      <div className="tm-sep" />
      <div className="tm-label"><span className="label">Active project</span></div>
      <button className="tm-item" onClick={() => onSetProject(null)}>
        <span className={`tm-radio ${!activeProjectId ? "on" : ""}`} />
        <span className="grow" style={{ color: !activeProjectId ? "var(--text-primary)" : "var(--text-secondary)" }}>None</span>
        <span className="tm-kbd">global config</span>
      </button>
      {visibleProjects.map((p) => (
        <button key={p.id} className="tm-item" onClick={() => onSetProject(p.id)}>
          <span className={`tm-radio ${activeProjectId === p.id ? "on" : ""}`} />
          <span className="grow">{p.name}</span>
        </button>
      ))}

      <div className="tm-sep" />
      <button className="tm-item" disabled={busy} onClick={onCorrect} title={canCorrect ? "" : "No correctable session yet"}>
        <Icon name="edit" /><span className="grow">Correct last result</span>
        {canCorrect ? <KeyHint combo={["⌃", "⌥", "R"]} /> : <span className="tm-kbd">—</span>}
      </button>
      <button className="tm-item" disabled={busy} onClick={onOpenHistory}>
        <Icon name="clock" /><span className="grow">Open history</span>
        <KeyHint combo={["⌃", "⌥", "V"]} />
      </button>
      <button className="tm-item" onClick={onOpenSetup}>
        <Icon name="cog" /><span className="grow">Setup &amp; permissions…</span>
      </button>

      <div className="tm-sep" />
      <button className="tm-item danger" onClick={onQuit}>
        <Icon name="x" /><span className="grow">Quit Shama</span>
        <KeyHint combo={["⌘", "Q"]} />
      </button>
    </div>
  );
}

window.TrayMenu = TrayMenu;
