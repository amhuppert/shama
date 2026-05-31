/* App orchestration: state machine, timers, hotkeys, surfaces. */

const { useState, useEffect, useRef } = React;

const RESULT = {
  clipboard: {
    clean: "Anchor the pill below the notch and dismiss it the moment the job is done.",
    raw: "anchor the pill below the notch and dismiss it the moment the the job is done",
  },
  shell: {
    clean: "rg --files-with-matches 'TODO' src | xargs sed -i '' 's/TODO/FIXME/g'",
    raw: "rg files with matches todo src pipe xargs sed s slash todo slash fixme g",
  },
};
const fmt = (s) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;

function App() {
  const [surface, setSurface] = useState(null); // tray|history|correction|setup|notes
  const [phase, setPhase] = useState(null);     // recording|transcribing|cleaning|corr-recording|corr-transcribing|corr-cleaning
  const [mode, setMode] = useState("clipboard");
  const [health, setHealth] = useState("ok");
  const [activeProjectId, setActiveProjectId] = useState("ai-resources");
  const [elapsed, setElapsed] = useState(0);
  const [toast, setToast] = useState(null);
  const [inserted, setInserted] = useState([]);
  const [setupScenario, setSetupScenario] = useState("first-run");

  // correction
  const [corrPhase, setCorrPhase] = useState("awaiting"); // awaiting|cleaning|failed
  const [transcribedInstr, setTranscribedInstr] = useState(null);
  const [failCorr, setFailCorr] = useState(false);
  const [lastSession, setLastSession] = useState(SESSIONS[0]);

  const timers = useRef([]);
  const clearTimers = () => { timers.current.forEach(clearTimeout); timers.current = []; };
  const after = (ms, fn) => { const id = setTimeout(fn, ms); timers.current.push(id); };

  const busy = !!phase;
  const projName_ = activeProjectId ? projName(activeProjectId) : null;

  // elapsed ticker
  useEffect(() => {
    if (phase === "recording" || phase === "corr-recording") {
      const iv = setInterval(() => setElapsed((e) => e + 1), 1000);
      return () => clearInterval(iv);
    }
  }, [phase]);

  const showToast = (text, fallback) => {
    setToast({ text, fallback });
    after(2600, () => setToast(null));
  };

  // ---- normal recording flow ----
  const startRecording = (m) => {
    if (busy) return;
    setMode(m); setElapsed(0); setPhase("recording"); setSurface(null); setToast(null);
  };
  const stopRecording = () => {
    clearTimers();
    setPhase("transcribing");
    after(1500, () => {
      if (health === "degraded") {
        finishRecording(true);
      } else {
        setPhase("cleaning");
        after(1500, () => finishRecording(false));
      }
    });
  };
  const finishRecording = (fallback) => {
    const r = RESULT[mode];
    const text = fallback ? r.raw : r.clean;
    setPhase(null);
    setInserted((arr) => [...arr, text]);
    setLastSession({
      id: 413, ts: "just now", project: activeProjectId, mode,
      status: fallback ? "cleanup_fallback" : "ok", clean: text, raw: r.raw, duration: fmt(elapsed),
      corrections: [], error: fallback ? "claude exited non-zero — raw transcript used" : undefined,
    });
    showToast(fallback ? "Raw transcript · copied (cleanup unavailable)" : "Cleaned · copied to clipboard", fallback);
  };

  const onRecord = () => {
    if (phase === "recording") stopRecording();
    else if (!busy) startRecording("clipboard");
  };
  const onShell = () => {
    if (phase === "recording" && mode === "shell") stopRecording();
    else if (!busy) startRecording("shell");
  };

  // ---- correction flow ----
  const openCorrection = () => {
    if (busy) return;
    setCorrPhase("awaiting"); setTranscribedInstr(null); setSurface("correction");
  };
  const corrDictate = () => {
    if (phase === "corr-recording") {
      // stop dictation -> transcribe
      clearTimers();
      setPhase("corr-transcribing");
      after(1400, () => { setPhase(null); setTranscribedInstr("don't capitalise the git flags"); });
    } else if (!phase) {
      setElapsed(0); setPhase("corr-recording");
    }
  };
  const corrSubmit = (text) => {
    setCorrPhase("cleaning"); setPhase("corr-cleaning");
    after(1600, () => {
      setPhase(null);
      if (failCorr) {
        setCorrPhase("failed");
      } else {
        const revised = text.toLowerCase().includes("git") ? RESULT.shell.clean : "Pin the pill under the notch and dismiss it as soon as the job finishes.";
        setLastSession((s) => ({ ...s, corrections: [...s.corrections, { id: 99, ts: "just now", source: transcribedInstr ? "dictated" : "typed", instructions: text, text: revised }] }));
        setSurface(null); setCorrPhase("awaiting");
        showToast("Revised · copied to clipboard", false);
      }
    });
  };

  // ---- cancel / esc ----
  const cancel = () => {
    clearTimers();
    if (phase && phase.startsWith("corr")) { setPhase(null); setSurface("correction"); setCorrPhase("awaiting"); }
    else { setPhase(null); }
  };
  const onSetup = () => { setSetupScenario(health === "degraded" ? "fix" : health === "conflict" ? "conflict" : "first-run"); setSurface(surface === "setup" ? null : "setup"); };

  // ---- keyboard ----
  useEffect(() => {
    const h = (e) => {
      if (e.key === "Escape") { if (busy) cancel(); else setSurface(null); return; }
      if (e.ctrlKey && e.altKey) {
        if (e.code === "Space") { e.preventDefault(); onRecord(); }
        else if (e.code === "KeyS") { e.preventDefault(); onShell(); }
        else if (e.code === "KeyR") { e.preventDefault(); if (!busy) openCorrection(); }
        else if (e.code === "KeyV") { e.preventDefault(); if (!busy) setSurface("history"); }
      }
    };
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  });

  // ---- pill rendering ----
  const pillVisible = busy;
  const pillPhase = phase && phase.startsWith("corr") ? "refining" : phase;
  const pillLive = phase === "recording" || phase === "corr-recording";

  const modal = ["history", "correction", "setup", "notes"].includes(surface);

  return (
    <div className="desktop">
      <MenuBar health={health} phase={phase} trayOpen={surface === "tray"} onToggleTray={() => setSurface(surface === "tray" ? null : "tray")} />
      <Editor inserted={inserted} />

      {/* indicator pill */}
      {pillVisible && (
        <div className="indicator-anchor">
          <Pill phase={pillPhase} live={pillLive} elapsed={fmt(elapsed)}
                project={projName_} mode={mode} onCancel={cancel} />
        </div>
      )}
      {!pillVisible && toast && (
        <div className="cliptoast" style={toast.fallback ? { borderColor: "rgba(255,179,0,0.35)", color: "var(--amber)" } : null}>
          <Icon name={toast.fallback ? "warn" : "check"} size={14} />{toast.text}
        </div>
      )}

      {/* tray menu (popover) */}
      {surface === "tray" && (
        <>
          <div className="layer" onClick={() => setSurface(null)} />
          <TrayMenu health={health} activeProjectId={activeProjectId} projects={PROJECTS} busy={busy}
            canCorrect={true}
            onSetProject={(id) => { setActiveProjectId(id); }}
            onOpenHistory={() => setSurface("history")}
            onOpenSetup={onSetup}
            onCorrect={() => openCorrection()}
            onQuit={() => setSurface(null)}
            onClose={() => setSurface(null)} />
        </>
      )}

      {/* modal surfaces */}
      {modal && (
        <div className="layer modal-layer">
          <div className="scrim" onClick={() => setSurface(null)} />
          <div className="floating">
            {surface === "history" && <History onClose={() => setSurface(null)} onCopy={() => {}} />}
            {surface === "correction" && (
              <Correction target={lastSession} phase={corrPhase} dictating={phase === "corr-recording"}
                transcribedInstr={transcribedInstr} onDictate={corrDictate}
                onSubmit={corrSubmit} onCancel={() => { cancel(); setSurface(null); }} />
            )}
            {surface === "setup" && <Setup scenario={setupScenario} onClose={() => setSurface(null)} />}
            {surface === "notes" && <DesignNotes onClose={() => setSurface(null)} />}
          </div>
        </div>
      )}

      <Director phase={phase} surface={surface} health={health} activeProjectId={activeProjectId} failCorr={failCorr}
        onRecord={onRecord} onShell={onShell} onCorrect={openCorrection} onHistory={() => setSurface("history")}
        onTray={() => setSurface(surface === "tray" ? null : "tray")} onSetup={onSetup}
        onSetHealth={setHealth} onSetProject={setActiveProjectId} onSetFailCorr={setFailCorr}
        onNotes={() => setSurface(surface === "notes" ? null : "notes")}
        onCancel={cancel} />
    </div>
  );
}

ReactDOM.createRoot(document.getElementById("root")).render(<App />);
