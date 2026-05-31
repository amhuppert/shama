/* Correction window — typed + dictated refinement, with retry-on-fail. */

function Correction({ target, phase, dictating, transcribedInstr, onDictate, onSubmit, onCancel }) {
  const [text, setText] = React.useState("");
  const lastInjected = React.useRef(null);

  React.useEffect(() => {
    if (transcribedInstr && transcribedInstr !== lastInjected.current) {
      lastInjected.current = transcribedInstr;
      setText((t) => (t ? t.trim() + " " : "") + transcribedInstr);
    }
  }, [transcribedInstr]);

  const latest = latestText(target);
  const cleaning = phase === "cleaning";
  const failed = phase === "failed";
  const canSubmit = text.trim().length > 0 && !cleaning && !dictating;

  return (
    <div className="win surface-noise" style={{ width: 460 }}>
      <div className="win-head">
        <Icon name="edit" size={16} style={{ color: "var(--accent)" }} />
        <span className="win-title">Correct last result</span>
        <span className="grow" />
        <button className="iconbtn" onClick={onCancel} title="Cancel (esc)"><Icon name="x" /></button>
      </div>

      <div className="corr-body">
        <div className="corr-target">
          <Icon name="clock" size={13} style={{ color: "var(--text-tertiary)" }} />
          <span>{target.ts}</span>
          <span style={{ color: "var(--border-strong)" }}>·</span>
          {target.project
            ? <span className="chip" style={{ padding: "1px 7px" }}>{projName(target.project)}</span>
            : <span style={{ color: "var(--text-tertiary)" }}>(no project)</span>}
          {target.mode === "shell" && <span className="chip-violet chip" style={{ padding: "1px 7px" }}>shell</span>}
        </div>

        <div className="r-block">
          <span className="label">Current text {target.corrections.length ? `· rev ${target.corrections.length}` : ""}</span>
          <div className="corr-prev">{latest}</div>
        </div>

        <div className="r-block">
          <span className="label">Refinement instructions</span>
          <textarea
            className="field corr-instr"
            placeholder={dictating ? "Listening…" : "e.g. don't strip the 'um's · this is a name, not a verb · make it one sentence"}
            value={text}
            disabled={dictating || cleaning}
            onChange={(e) => setText(e.target.value)}
          />
          <div className="corr-actions" style={{ marginTop: 2 }}>
            <button className={`btn btn-sm ${dictating ? "btn-primary" : ""}`} onClick={onDictate} disabled={cleaning}>
              <Icon name={dictating ? "stop" : "mic"} size={14} />
              {dictating ? "Stop dictating" : "Dictate instructions"}
            </button>
            {transcribedInstr && !dictating && (
              <span className="corr-transcribed"><Icon name="check" size={13} />transcribed — edit before applying</span>
            )}
            <span className="grow" />
            <span className="corr-hint">⌃⌥R</span>
          </div>
        </div>

        {failed && (
          <div className="corr-fail">
            <Icon name="warn" size={15} />
            <span>Cleanup failed — clipboard and history are unchanged. Edit the instructions and try again.</span>
          </div>
        )}

        <div className="corr-actions">
          <span className="corr-hint">Re-runs cleanup on the original transcript. Multi-step: corrections stack on the latest revision.</span>
          <span className="grow" />
          <button className="btn" onClick={onCancel}>Cancel</button>
          <button className="btn btn-primary" disabled={!canSubmit} onClick={() => onSubmit(text)}>
            {cleaning ? <><span className="pill-spin" style={{ width: 13, height: 13, borderColor: "rgba(6,9,15,0.3)", borderTopColor: "var(--text-inverse)" }} />Applying…</>
                      : <><Icon name="return" size={14} />{failed ? "Retry" : "Apply correction"}</>}
          </button>
        </div>
      </div>
    </div>
  );
}

window.Correction = Correction;
