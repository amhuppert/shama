/* Shared inline-SVG icons. 1.5 stroke, square cap, miter join, currentColor.
   Matches the CC iconography contract. Exposed on window for other scripts. */
const Icon = ({ name, size = 18, fill = false, style }) => {
  const p = {
    width: size, height: size, viewBox: "0 0 24 24",
    fill: fill ? "currentColor" : "none",
    stroke: "currentColor", strokeWidth: 1.5,
    strokeLinecap: "square", strokeLinejoin: "miter",
    style: { flex: "none", ...style }, className: "ic",
  };
  switch (name) {
    case "wave": // brand mark — audio level bars (legible at small sizes)
      return (<svg {...p} fill="currentColor" stroke="none">
        <rect x="2.4" y="9" width="2.7" height="6" rx="1.35"/>
        <rect x="7" y="5.5" width="2.7" height="13" rx="1.35"/>
        <rect x="11.65" y="3" width="2.7" height="18" rx="1.35"/>
        <rect x="16.3" y="5.5" width="2.7" height="13" rx="1.35"/>
        <rect x="20.9" y="9" width="2.7" height="6" rx="1.35"/>
      </svg>);
    case "mic":
      return (<svg {...p}><rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/></svg>);
    case "copy":
      return (<svg {...p}><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h8"/></svg>);
    case "check":
      return (<svg {...p} strokeLinecap="round" strokeLinejoin="round"><path d="M5 12.5l4.2 4.2L19 6"/></svg>);
    case "x":
      return (<svg {...p} strokeLinecap="round"><path d="M6 6l12 12M18 6L6 18"/></svg>);
    case "chevron-down":
      return (<svg {...p}><path d="M6 9l6 6 6-6"/></svg>);
    case "chevron-right":
      return (<svg {...p}><path d="M9 6l6 6-6 6"/></svg>);
    case "search":
      return (<svg {...p}><circle cx="11" cy="11" r="6"/><path d="M20 20l-3.5-3.5"/></svg>);
    case "filter":
      return (<svg {...p} strokeLinecap="round"><path d="M3 5h18l-7 8v6l-4 2v-8z"/></svg>);
    case "trash":
      return (<svg {...p}><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/></svg>);
    case "cog":
      return (<svg {...p}><circle cx="12" cy="12" r="3.2"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M5 5l2.1 2.1M16.9 16.9L19 19M19 5l-2.1 2.1M7.1 16.9L5 19"/></svg>);
    case "plus":
      return (<svg {...p} strokeLinecap="round"><path d="M12 5v14M5 12h14"/></svg>);
    case "refresh":
      return (<svg {...p} strokeLinecap="round" strokeLinejoin="round"><path d="M20 8a8 8 0 1 0 1 6"/><path d="M21 4v5h-5"/></svg>);
    case "terminal":
      return (<svg {...p} strokeLinecap="round" strokeLinejoin="round"><path d="M5 8l4 4-4 4M12 16h7"/></svg>);
    case "warn":
      return (<svg {...p} strokeLinejoin="round"><path d="M12 4l9 16H3z"/><path d="M12 10v4" strokeLinecap="round"/><path d="M12 17.2v.2" strokeLinecap="round"/></svg>);
    case "lock":
      return (<svg {...p}><rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></svg>);
    case "folder":
      return (<svg {...p} strokeLinejoin="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h6a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>);
    case "arrow-up":
      return (<svg {...p} strokeLinecap="round" strokeLinejoin="round"><path d="M12 19V6M6 12l6-6 6 6"/></svg>);
    case "edit":
      return (<svg {...p} strokeLinejoin="round"><path d="M5 19h3l9-9-3-3-9 9z"/><path d="M14 7l3 3" strokeLinecap="round"/></svg>);
    case "clock":
      return (<svg {...p}><circle cx="12" cy="12" r="8"/><path d="M12 8v4l3 2" strokeLinecap="round"/></svg>);
    case "return":
      return (<svg {...p} strokeLinecap="round" strokeLinejoin="round"><path d="M20 5v6a3 3 0 0 1-3 3H5"/><path d="M9 10l-4 4 4 4"/></svg>);
    case "stop":
      return (<svg {...p} fill="currentColor" stroke="none"><rect x="7" y="7" width="10" height="10" rx="2"/></svg>);
    case "dot":
      return (<svg {...p} fill="currentColor" stroke="none"><circle cx="12" cy="12" r="4"/></svg>);
    case "kbd":
      return (<svg {...p} strokeLinejoin="round"><rect x="3" y="6" width="18" height="12" rx="2"/><path d="M7 10h.01M11 10h.01M15 10h.01M7 14h10" strokeLinecap="round"/></svg>);
    default:
      return null;
  }
};

window.Icon = Icon;
