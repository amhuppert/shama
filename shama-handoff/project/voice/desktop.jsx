/* macOS desktop scene: menu bar (with tray icon), notch, wallpaper, focused editor. */

function MenuBar({ health, phase, trayOpen, onToggleTray }) {
  const recording = phase === "recording" || phase === "corr-recording";
  let iconCls = "";
  if (recording) iconCls = "rec";
  else if (health === "conflict") iconCls = "conflict";
  else if (health === "degraded") iconCls = "degraded";

  return (
    <>
      <div className="menubar">
        <div className="mb-left">
          <span className="mb-logo" style={{ display: "inline-flex", alignItems: "center" }}>
            <svg width="13" height="15" viewBox="0 0 14 17" fill="currentColor"><path d="M11.2 9c0-1.7 1.4-2.5 1.4-2.6-.8-1.1-2-1.3-2.4-1.3-1-.1-2 .6-2.5.6s-1.3-.6-2.2-.6c-1.1 0-2.2.7-2.8 1.7-1.2 2.1-.3 5.2.9 6.9.6.8 1.2 1.8 2.1 1.7.8 0 1.1-.5 2.1-.5s1.3.5 2.2.5 1.4-.8 2-1.6c.6-.9.9-1.8.9-1.9 0 0-1.7-.7-1.7-2.5zM9.5 3.6c.5-.6.8-1.4.7-2.3-.7 0-1.5.5-2 1-.4.5-.8 1.3-.7 2.1.8.1 1.6-.4 2-.8z"/></svg>
          </span>
          <span className="mb-app">Editor</span>
          <span className="mb-item">File</span>
          <span className="mb-item">Edit</span>
          <span className="mb-item">View</span>
          <span className="mb-item">Window</span>
          <span className="mb-item">Help</span>
        </div>
        <div className="mb-right">
          <button className={`tray-icon ${iconCls} ${trayOpen ? "open" : ""}`} onClick={onToggleTray} title="Shama">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
              <rect x="8.6" y="2.4" width="6.8" height="11.4" rx="3.4" />
              <path d="M5 11a7 7 0 0 0 14 0" />
              <path d="M12 18v2.8" />
              <path d="M8.6 20.8h6.8" />
            </svg>
            {!recording && health === "degraded" && <span className="tray-badge amber" />}
            {!recording && health === "conflict" && <span className="tray-badge red" />}
          </button>
          <svg width="17" height="13" viewBox="0 0 18 14" fill="none" stroke="currentColor" strokeWidth="1.4" style={{ opacity: 0.82 }}><path d="M1 4.5C3.2 2.4 6 1.2 9 1.2s5.8 1.2 8 3.3M3.4 7.2C4.9 5.8 6.9 5 9 5s4.1.8 5.6 2.2M5.9 9.9C6.7 9.1 7.8 8.7 9 8.7s2.3.4 3.1 1.2" strokeLinecap="round"/><circle cx="9" cy="12.3" r="0.9" fill="currentColor" stroke="none"/></svg>
          <svg width="24" height="13" viewBox="0 0 26 14" fill="none" stroke="currentColor" strokeWidth="1.2" style={{ opacity: 0.82 }}><rect x="1" y="2" width="21" height="10" rx="2.5"/><rect x="3" y="4" width="15" height="6" rx="1" fill="currentColor" stroke="none"/><path d="M24 5v4" strokeLinecap="round"/></svg>
          <span className="mb-clock">Fri 30 May&nbsp;&nbsp;2:48 PM</span>
        </div>
      </div>
      <div className="notch" />
    </>
  );
}

function Editor({ inserted }) {
  return (
    <div className="editor">
      <div className="ed-bar">
        <div className="traffic"><i className="r" /><i className="y" /><i className="g" /></div>
        <span className="ed-title">design-notes.md — Editor</span>
      </div>
      <div className="ed-body">
        <p>Shama replaces the old voice-to-text CLI. It runs in the background, listens for a
        global hotkey, and shows the smallest possible UI — a floating pill — only while it's
        working.{" "}
        {inserted.map((t, i) => <span key={i} className="ins">{t} </span>)}
        <span className="caret" /></p>
        <p style={{ color: "var(--text-tertiary)" }}>Dictated text is cleaned up and copied to the clipboard, ready to paste right here.</p>
      </div>
    </div>
  );
}

window.MenuBar = MenuBar;
window.Editor = Editor;
