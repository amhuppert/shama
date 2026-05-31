/* Setup / Fix-dependencies + Rebind panel. */

function KeyCap({ keys, captured }) {
  return (
    <span className="keycap">
      {keys.map((k, i) => <span key={i} className={`kc ${captured ? "cap" : ""}`}>{k}</span>)}
    </span>
  );
}

const DEP_DEFS = (scenario) => {
  const first = scenario === "first-run";
  return [
    { id: "mic", icon: "mic", name: "Microphone access", state: first ? "blocker" : "ok",
      desc: first ? "Required to record. Grant access in System Settings → Privacy → Microphone." : "Granted",
      stat: first ? "Not granted" : "Granted", action: first ? "Open System Settings" : null },
    { id: "input", icon: "kbd", name: "Input Monitoring", state: "ok",
      desc: "Needed for global hotkeys to fire while other apps are focused.", stat: "Granted", action: null },
    { id: "key", icon: "lock", name: "OpenAI API key", state: first ? "blocker" : "ok",
      desc: first ? "Stored in the macOS Keychain — never written to disk in plaintext." : "Stored in Keychain · shama / openai",
      stat: first ? "Required" : "Configured", action: first ? "Enter key…" : "Replace…" },
    { id: "claude", icon: "terminal", name: "claude CLI (cleanup)", state: scenario === "fix" ? "degraded" : "ok",
      desc: scenario === "fix" ? "Not found on PATH. Recordings still work but produce raw transcripts only." : "/opt/homebrew/bin/claude",
      stat: scenario === "fix" ? "Not found" : "Resolved", action: scenario === "fix" ? "Locate binary…" : "Re-run self-test" },
    { id: "notif", icon: "warn", name: "Notifications", state: "ok",
      desc: "Used for warnings and errors. Optional — doesn't block recording.", stat: "Granted", action: null },
    { id: "agent", icon: "refresh", name: "Launch at login", state: "ok",
      desc: "LaunchAgent installed · com.alexhuppert.shama", stat: "Installed", action: null },
  ];
};

function DepRow({ d }) {
  const cls = d.state === "blocker" ? "blocker" : d.state === "degraded" ? "degraded" : "ok";
  const statCls = d.state === "blocker" ? "st-failed" : d.state === "degraded" ? "st-fallback" : "st-ok";
  return (
    <div className={`dep-row ${cls}`}>
      <span className="dep-ico"><Icon name={d.state === "ok" ? "check" : d.icon} size={18} /></span>
      <div className="dep-main">
        <span className="dep-name">{d.name}</span>
        <span className="dep-desc">{d.desc}</span>
      </div>
      <span className={`dep-stat ${statCls}`}>{d.stat}</span>
      {d.action && <button className={`btn btn-sm ${d.state === "blocker" ? "btn-primary" : ""}`}>{d.action}</button>}
    </div>
  );
}

const HOTKEYS = [
  { id: "record_clipboard", name: "Record (clipboard)", keys: ["⌃", "⌥", "Space"] },
  { id: "record_shell", name: "Record (shell command)", keys: ["⌃", "⌥", "S"] },
  { id: "correct_last", name: "Correct last result", keys: ["⌃", "⌥", "R"] },
  { id: "open_history", name: "Open history", keys: ["⌃", "⌥", "V"] },
];

function Rebind({ conflict }) {
  const [capturing, setCapturing] = React.useState(null);
  return (
    <div className="rebind-list">
      {HOTKEYS.map((h) => {
        const failed = conflict && h.id === "record_clipboard";
        const cap = capturing === h.id;
        return (
          <div key={h.id} className={`rebind-row ${failed ? "fail" : ""} ${cap ? "capturing" : ""}`}>
            <div className="rebind-main">
              <span className="rebind-name">{h.name}</span>
              <span className={`rebind-status ${failed ? "st-failed" : "st-ok"}`}>
                {cap ? "Press a new chord…" : failed ? "Failed: chord already in use" : "OK · registered"}
              </span>
            </div>
            <KeyCap keys={cap ? ["…"] : h.keys} captured={failed || cap} />
            <button className="btn btn-sm" onClick={() => setCapturing(cap ? null : h.id)}>
              {cap ? "Cancel" : "Re-record"}
            </button>
          </div>
        );
      })}
    </div>
  );
}

function Setup({ scenario = "first-run", onClose }) {
  const [view, setView] = React.useState("deps");
  const deps = DEP_DEFS(scenario);
  const blockers = deps.filter((d) => d.state === "blocker").length;
  const conflict = scenario === "conflict";

  return (
    <div className="win surface-noise" style={{ width: 540 }}>
      <div className="win-head">
        {view === "rebind"
          ? <button className="iconbtn" onClick={() => setView("deps")} title="Back"><Icon name="chevron-right" style={{ transform: "rotate(180deg)" }} /></button>
          : <Icon name="cog" size={17} style={{ color: "var(--accent)" }} />}
        <span className="win-title">{view === "rebind" ? "Hotkeys" : "Setup"}</span>
        <span className="win-sub">{view === "rebind" ? "4 bindings" : scenario === "first-run" ? "first launch" : "fix dependencies"}</span>
        <span className="grow" />
        <button className="iconbtn" onClick={onClose} title="Close (esc)"><Icon name="x" /></button>
      </div>

      <div className="setup-body scroll" style={{ overflowY: "auto" }}>
        {view === "deps" ? (
          <>
            {scenario === "first-run" && (
              <div className="setup-hero">
                <span className="mark"><Icon name="wave" size={26} /></span>
                <h1>Welcome to <span className="a">Shama</span></h1>
                <p>Press <span className="keys-inline"><kbd>⌃</kbd><kbd>⌥</kbd><kbd className="wide">Space</kbd></span> anywhere to dictate. Shama transcribes, cleans up, and copies the result to your clipboard — then gets out of the way. A few things first.</p>
              </div>
            )}
            <div className="setup-steps">
              {deps.map((d) => <DepRow key={d.id} d={d} />)}
            </div>
            <div className="setup-disclosure">
              <Icon name="lock" size={15} />
              <p>Your transcripts are saved to disk in <b>plain text</b> at <code>~/Library/Application Support/Shama/history.sqlite</code> so you can browse history later. Use <b>Clear history</b> or a shorter retention policy if that's not what you want. Only your API key is held in the Keychain.</p>
            </div>
          </>
        ) : (
          <Rebind conflict={conflict} />
        )}
      </div>

      <div className="setup-foot">
        <button className="btn btn-sm" onClick={() => setView(view === "rebind" ? "deps" : "rebind")}>
          <Icon name="kbd" size={14} />{view === "rebind" ? "Dependencies" : "Hotkeys"}
        </button>
        <span className="grow" />
        {view === "deps" && blockers > 0
          ? <span className="meta st-failed">{blockers} item{blockers > 1 ? "s" : ""} need attention</span>
          : <span className="meta st-ok"><span className="dot dot-green" style={{ marginRight: 6, display: "inline-block" }} />All set</span>}
        <button className="btn btn-primary" onClick={onClose}>{scenario === "first-run" ? "Start using Shama" : "Done"}</button>
      </div>
    </div>
  );
}

window.Setup = Setup;
