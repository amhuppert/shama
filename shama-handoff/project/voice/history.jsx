/* History viewer — rows, expand-to-detail, search, project filter, retention. */

function CopyBtn({ text, onCopy, label = "Copy" }) {
  const [done, setDone] = React.useState(false);
  const click = (e) => {
    e.stopPropagation();
    onCopy && onCopy(text);
    setDone(true); setTimeout(() => setDone(false), 1100);
  };
  return (
    <button className="iconbtn" title={label} onClick={click}>
      <Icon name={done ? "check" : "copy"} style={done ? { color: "var(--green)" } : null} />
    </button>
  );
}

function ModeBadge({ mode, servePath }) {
  if (mode === "shell") return <span className="hist-mode" style={{ color: "var(--violet)" }}><Icon name="terminal" size={12} />shell</span>;
  if (mode === "serve") return <span className="hist-mode"><Icon name="arrow-up" size={12} />serve</span>;
  return null;
}

function ProjBadge({ s }) {
  if (s.mode === "serve" && s.servePath) return <span className="chip"><Icon name="folder" size={11} />{s.servePath}</span>;
  if (!s.project) return <span className="chip" style={{ color: "var(--text-tertiary)" }}>(no project)</span>;
  const removed = projRemoved(s.project);
  return <span className={`chip ${removed ? "removed" : ""}`}>{projName(s.project)}{removed ? " · removed" : ""}</span>;
}

function HistRow({ s, open, onToggle, onCopy }) {
  const st = STATUS_META[s.status];
  const hasText = s.status === "ok" || s.status === "cleanup_fallback";
  const isCmd = s.mode === "shell" || s.mode === "serve";
  const latest = latestText(s);
  return (
    <div className={`hist-row ${open ? "open" : "collapsed"}`} onClick={onToggle}>
      <div className="r-top">
        <span className="r-ts">{s.ts}</span>
        <ProjBadge s={s} />
        <ModeBadge mode={s.mode} servePath={s.servePath} />
        <span className="r-grow" />
        <span className={`r-status ${st.cls}`}>{st.label}</span>
        <div className="r-actions" onClick={(e) => e.stopPropagation()}>
          {hasText && <CopyBtn text={latest} onCopy={onCopy} label="Copy cleaned text" />}
          <button className="iconbtn" title={open ? "Collapse" : "Expand"} onClick={onToggle}>
            <Icon name={open ? "chevron-down" : "chevron-right"} />
          </button>
        </div>
      </div>

      {!open && (
        hasText
          ? <div className={isCmd ? "r-cmd r-preview" : "r-preview"}>{latest}</div>
          : <div className="r-preview" style={{ color: "var(--text-tertiary)", fontStyle: "italic" }}>{s.error}</div>
      )}

      {open && (
        <div className="r-detail" onClick={(e) => e.stopPropagation()}>
          {hasText && (
            <div className="r-block">
              <div className="b-head"><span className="label">Latest revision</span><span className="r-grow" /><CopyBtn text={latest} onCopy={onCopy} /></div>
              <div className={`r-text ${isCmd ? "mono" : ""}`}>{latest}</div>
            </div>
          )}
          {s.corrections && s.corrections.length > 0 && (
            <div className="r-block">
              <span className="label">Revision history · {s.corrections.length}</span>
              <div className="rev-chain">
                <div className="rev">
                  <div className="rev-head"><span>original</span><span>·</span><span>{s.ts.split(", ")[1]}</span></div>
                  <div className="r-text" style={{ padding: "6px 9px", fontSize: "0.8rem" }}>{s.clean}</div>
                </div>
                {s.corrections.map((c, i) => (
                  <div key={c.id} className={`rev ${i === s.corrections.length - 1 ? "latest" : ""}`}>
                    <div className="rev-head">
                      <span>{c.source === "dictated" ? "dictated" : "typed"}</span><span>·</span><span>{c.ts}</span>
                      {i === s.corrections.length - 1 && <span className="chip-cyan chip" style={{ padding: "0 6px" }}>latest</span>}
                    </div>
                    <div className="rev-instr">"{c.instructions}"</div>
                    <div className="r-text" style={{ padding: "6px 9px", fontSize: "0.8rem" }}>{c.text}</div>
                  </div>
                ))}
              </div>
            </div>
          )}
          {s.raw && (
            <div className="r-block">
              <div className="b-head"><span className="label">Raw transcription</span><span className="r-grow" /><CopyBtn text={s.raw} onCopy={onCopy} /></div>
              <div className="r-text mono">{s.raw}</div>
            </div>
          )}
          {s.error && (
            <div className="r-block">
              <span className="label">{s.status === "cleanup_fallback" ? "Diagnostic" : "Failure reason"}</span>
              <div className={`r-text mono ${s.status !== "cleanup_fallback" ? "err" : ""}`}>{s.error}</div>
            </div>
          )}
          <div className="b-head">
            <span className="meta" style={{ fontSize: "0.66rem" }}>session #{s.id} · {s.duration} · {s.mode}</span>
            <span className="r-grow" />
            <button className="btn btn-sm btn-danger"><Icon name="trash" size={13} />Delete</button>
          </div>
        </div>
      )}
    </div>
  );
}

function History({ onClose, onCopy }) {
  const [q, setQ] = React.useState("");
  const [openId, setOpenId] = React.useState(412);
  const [filter, setFilter] = React.useState(null); // project id or null=all
  const [showFilter, setShowFilter] = React.useState(false);

  const ql = q.trim().toLowerCase();
  const rows = SESSIONS.filter((s) => {
    if (filter !== undefined && filter !== null && s.project !== filter) return false;
    if (!ql) return true;
    const hay = [s.raw, s.clean, ...(s.corrections || []).flatMap((c) => [c.instructions, c.text])]
      .filter(Boolean).join(" ").toLowerCase();
    return hay.includes(ql);
  });

  const filterLabel = filter === null ? "All projects" : (projName(filter) || "(no project)");

  return (
    <div className="win surface-noise" style={{ width: 620, height: 560 }}>
      <div className="win-head">
        <Icon name="clock" size={17} style={{ color: "var(--accent)" }} />
        <span className="win-title">History</span>
        <span className="win-sub">{rows.length} session{rows.length === 1 ? "" : "s"}</span>
        <span className="grow" />
        <button className="iconbtn" onClick={onClose} title="Close (esc)"><Icon name="x" /></button>
      </div>

      <div className="hist-toolbar">
        <div className="hist-search">
          <Icon name="search" />
          <input className="field" placeholder="Search transcripts, instructions, revisions…" value={q} onChange={(e) => setQ(e.target.value)} />
        </div>
        <div className="proj-filter">
          <button className="btn btn-sm" onClick={() => setShowFilter((v) => !v)}>
            <Icon name="filter" size={14} />{filterLabel}<Icon name="chevron-down" size={13} />
          </button>
          {showFilter && (
            <div className="filter-pop" onMouseLeave={() => setShowFilter(false)}>
              <button className="tm-item" onClick={() => { setFilter(null); setShowFilter(false); }}>
                <span className={`tm-radio ${filter === null ? "on" : ""}`} /><span className="grow">All projects</span>
              </button>
              <button className="tm-item" onClick={() => { setFilter("__none"); setShowFilter(false); }}>
                <span className={`tm-radio ${filter === "__none" ? "on" : ""}`} /><span className="grow">(no project)</span>
              </button>
              {PROJECTS.map((p) => (
                <button key={p.id} className="tm-item" onClick={() => { setFilter(p.id); setShowFilter(false); }}>
                  <span className={`tm-radio ${filter === p.id ? "on" : ""}`} />
                  <span className="grow">{p.name}{p.removed ? " · removed" : ""}</span>
                </button>
              ))}
            </div>
          )}
        </div>
      </div>

      <div className="hist-list scroll">
        {rows.map((s) => (
          <HistRow key={s.id} s={s} open={openId === s.id} onToggle={() => setOpenId(openId === s.id ? null : s.id)} onCopy={onCopy} />
        ))}
        {rows.length === 0 && (
          <div style={{ textAlign: "center", padding: "60px 20px", color: "var(--text-tertiary)" }}>
            <div className="cc-empty-title" style={{ fontFamily: "var(--font-display)", fontSize: "1rem", color: "var(--text-secondary)" }}>No matches</div>
            <div className="meta" style={{ marginTop: 6 }}>Try a different search or clear the project filter.</div>
          </div>
        )}
      </div>

      <div className="hist-foot">
        <Icon name="lock" size={13} />
        <span>Retention: <code>forever</code></span>
        <span>·</span>
        <span>Stored at <code>~/Library/Application Support/Shama/history.sqlite</code></span>
        <span className="grow" />
        <button className="btn btn-sm btn-danger"><Icon name="trash" size={13} />Clear history</button>
      </div>
    </div>
  );
}

window.History = History;
