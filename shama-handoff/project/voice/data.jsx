/* Mock data + helpers for the prototype. */

const PROJECTS = [
  { id: "ai-resources", name: "AI Resources", path: "~/code/ai-resources/shama.json", removed: false },
  { id: "voice-to-text", name: "voice-to-text", path: "~/code/voice-to-text/shama.json", removed: false },
  { id: "side-thing",    name: "Side Thing",    path: "~/code/side-thing/shama.json", removed: false },
  { id: "ground-control",name: "Ground Control",path: "~/code/cc/shama.json", removed: true },
];

// relative timestamps rendered as "Apr 15, 4:15 PM"-ish short form
const SESSIONS = [
  {
    id: 412, ts: "May 30, 2:48 PM", project: "ai-resources", mode: "clipboard", status: "ok",
    clean: "Let's refactor the registry sync so it polls by mtime every five seconds while idle, and skips the walk-up-from-cwd behavior the CLI had.",
    raw: "lets refactor the registry sync so it uh polls by m time every five seconds while idle and um skips the walk up from cwd behavior the the cli had",
    duration: "0:11",
    corrections: [
      { id: 9, ts: "2:49 PM", source: "typed", instructions: "keep it one sentence, drop the filler", text: "Refactor the registry sync to poll by mtime every five seconds while idle, dropping the CLI's walk-up-from-cwd behavior." },
    ],
  },
  {
    id: 411, ts: "May 30, 2:31 PM", project: "voice-to-text", mode: "shell", status: "ok",
    clean: "git log --oneline --since='2 days ago' --author=alex | head -40",
    raw: "git log one line since two days ago author alex pipe head forty",
    duration: "0:06", corrections: [],
  },
  {
    id: 410, ts: "May 30, 1:58 PM", project: "ai-resources", mode: "clipboard", status: "cleanup_fallback",
    clean: "the indicator pill needs to respect safe area insets on notched displays otherwise it renders under the camera housing",
    raw: "the indicator pill needs to respect safe area insets on notched displays otherwise it renders under the camera housing",
    duration: "0:09", error: "claude exited non-zero (cleanup unavailable) — raw transcript used",
    corrections: [],
  },
  {
    id: 409, ts: "May 30, 11:04 AM", project: null, mode: "clipboard", status: "ok",
    clean: "Remember to pick up oat milk and check whether the dentist confirmed Thursday.",
    raw: "remember to pick up oat milk and check whether the dentist confirmed thursday",
    duration: "0:05", corrections: [],
  },
  {
    id: 408, ts: "May 30, 10:42 AM", project: "side-thing", mode: "clipboard", status: "ok",
    clean: "The onboarding flow should defer the API-key prompt until after we've confirmed microphone access, so users don't bounce off a Keychain dialog first.",
    raw: "the onboarding flow should defer the api key prompt until after weve confirmed microphone access so users dont bounce off a keychain dialog first",
    duration: "0:13",
    corrections: [
      { id: 7, ts: "10:43 AM", source: "dictated", instructions: "say 'mic permission' not 'microphone access'", text: "The onboarding flow should defer the API-key prompt until after we've confirmed mic permission, so users don't bounce off a Keychain dialog first." },
      { id: 8, ts: "10:45 AM", source: "typed", instructions: "make it imperative", text: "Defer the API-key prompt until after mic permission is confirmed, so users don't hit a Keychain dialog first." },
    ],
  },
  {
    id: 407, ts: "May 30, 9:15 AM", project: "ground-control", mode: "serve", status: "ok",
    clean: "Wire the in-process Axum server to the same state actor and reject concurrent recordings with a 409.",
    raw: "wire the in process axum server to the same state actor and reject concurrent recordings with a four oh nine",
    duration: "0:08", servePath: "~/code/cc", corrections: [],
  },
  {
    id: 406, ts: "May 29, 6:30 PM", project: "voice-to-text", mode: "clipboard", status: "transcribe_failed",
    clean: null, raw: null, duration: "0:02",
    error: "OpenAI request timed out after 120s (retry exhausted)", corrections: [],
  },
  {
    id: 405, ts: "May 29, 5:12 PM", project: "ai-resources", mode: "clipboard", status: "cancelled",
    clean: null, raw: null, duration: "0:21",
    error: "Cancelled during transcription", corrections: [],
  },
  {
    id: 404, ts: "May 29, 4:48 PM", project: "side-thing", mode: "clipboard", status: "ok",
    clean: "Add a soft cap of 256 kibibytes for the argv cleanup transport and fall back to the prompt-file path above it.",
    raw: "add a soft cap of two fifty six kibibytes for the argv cleanup transport and fall back to the prompt file path above it",
    duration: "0:10", corrections: [],
  },
  {
    id: 403, ts: "May 29, 3:20 PM", project: "ai-resources", mode: "shell", status: "ok",
    clean: "cargo build --release && strip target/release/voice-to-text-gui && ls -lh target/release/voice-to-text-gui",
    raw: "cargo build release and strip target release voice to text gui and ls dash lh the binary",
    duration: "0:07", corrections: [],
  },
  {
    id: 402, ts: "May 29, 1:05 PM", project: null, mode: "clipboard", status: "ok",
    clean: "The whole point is it's there when you need it and out of the way when you don't.",
    raw: "the whole point is its there when you need it and out of the way when you dont",
    duration: "0:06", corrections: [],
  },
  {
    id: 401, ts: "May 28, 7:41 PM", project: "voice-to-text", mode: "clipboard", status: "ok",
    clean: "Idle RAM has to stay under forty megabytes with the prewarmed indicator viewport and the configured-but-not-armed audio stream loaded.",
    raw: "idle ram has to stay under forty megabytes with the prewarmed indicator viewport and the configured but not armed audio stream loaded",
    duration: "0:12", corrections: [],
  },
];

const projName = (id) => {
  if (!id) return null;
  const p = PROJECTS.find((x) => x.id === id);
  return p ? p.name : id;
};
const projRemoved = (id) => {
  const p = PROJECTS.find((x) => x.id === id);
  return p ? p.removed : false;
};

const STATUS_META = {
  ok:                { label: "ok",        cls: "st-ok" },
  cleanup_fallback:  { label: "fallback",  cls: "st-fallback" },
  transcribe_failed: { label: "failed",    cls: "st-failed" },
  cancelled:         { label: "cancelled", cls: "st-cancelled" },
};

const latestText = (s) => (s.corrections && s.corrections.length ? s.corrections[s.corrections.length - 1].text : s.clean);

Object.assign(window, { PROJECTS, SESSIONS, projName, projRemoved, STATUS_META, latestText });
