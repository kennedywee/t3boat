import type { AgentRef, MachineLogin, MachineState, MachineView, Size } from "./types";

const TAGS: Record<MachineState, string> = {
  working: "working",
  idle: "idle",
  sleeping: "dozing off",
  asleep: "zzz",
  waking: "waking",
  creating: "building",
  missing: "gone",
  unknown: "…",
};

export const stateTag = (s: MachineState) => TAGS[s];

/** Stable key: creating rows have no id yet. */
export const machineKey = (m: MachineView) => m.id || `new:${m.name}`;

export function seedOf(key: string): number {
  let h = 0;
  for (let i = 0; i < key.length; i++) h = (h * 31 + key.charCodeAt(i)) | 0;
  return (h >>> 0) / 4294967296;
}

/** A backend command for one machine, with the arguments it needs beyond the id. */
export type Action = {
  label: string;
  busy: string;
  /** solid button when primary; outline otherwise */
  solid?: boolean;
} & (
  | { cmd: "open_machine"; thread?: string }
  | { cmd: "pair_machine" | "wake_machine" | "sleep_machine" }
  | { cmd: "resize_machine"; size: string }
  /** null = until stopped (auto sleep off), 0 ends it */
  | { cmd: "keep_awake"; minutes: number | null }
  /** discard: delete even while work runs on it */
  | { cmd: "delete_machine"; discard: boolean }
);

/** UI-only ⋯ menu entry: opens the project picker in the details view. */
export const PICK_PROJECT = { kind: "pickProject", label: "Add a project…" } as const;

export type MenuItem = Action | typeof PICK_PROJECT;

/** A browser sign-in on the machine: not a tracked action, it shows as the machine's `login`. */
export type LoginAction = { cmd: "sign_in_agent"; agent: AgentRef } | { cmd: "turn_on_connect" };

export const signInTo = (agent: AgentRef): LoginAction => ({ cmd: "sign_in_agent", agent });
export const TURN_ON_CONNECT: LoginAction = { cmd: "turn_on_connect" };

const LOGIN_STEPS: Record<MachineLogin["step"], string> = {
  waking: "Waking…",
  starting: "Opening sign-in…",
  browser: "Approve in browser…",
  finishing: "Finishing…",
};

export const loginStep = (l: MachineLogin) => LOGIN_STEPS[l.step];

/** Past the browser, the sign-in is put to use and can no longer be cancelled. */
export const canCancelLogin = (l: MachineLogin) => l.step !== "finishing";

export const ACTIONS = {
  pair: { cmd: "open_machine", label: "Add to T3 Code", busy: "Sending…", solid: true },
  repair: { cmd: "pair_machine", label: "Add to T3 Code again", busy: "Sending…" },
  wake: { cmd: "wake_machine", label: "Wake now", busy: "Waking…" },
  retry: { cmd: "wake_machine", label: "Try again", busy: "Waking…" },
  sleep: { cmd: "sleep_machine", label: "Sleep now", busy: "Sleeping…" },
  remove: { cmd: "delete_machine", label: "Remove", busy: "Removing…", discard: true },
  del: { cmd: "delete_machine", label: "Delete", busy: "Deleting…", discard: false },
  deleteAnyway: { cmd: "delete_machine", label: "Delete anyway", busy: "Deleting…", discard: true },
} satisfies Record<string, Action>;

/** The one obvious thing to do with a machine right now, if any. */
export function primaryAction(m: MachineView): Action | null {
  switch (m.state) {
    case "working":
    case "idle":
    case "asleep": // wakes by itself when used in T3 Code; opening it lives in the details view
      return m.paired ? null : ACTIONS.pair;
    case "missing":
      return ACTIONS.remove;
    default:
      return null; // transitional: the boat + detail line say what's happening
  }
}

/** Opens the machine's latest thread in T3 Code, named so the button says where it goes. */
export const openIn = (thread: string | null): Action => ({
  cmd: "open_machine",
  label: thread ? "Open last thread in T3 Code" : "Open T3 Code",
  busy: "Opening…",
  thread: thread ?? undefined,
});

/** As many forwards as a machine takes: each is a process on this computer. */
export const MAX_FORWARDS = 20;

/** Ports from what a person types: "4000", "4000 4001", "3000-3010". Throws what is wrong with it. */
export function parsePorts(text: string): number[] {
  const ports = new Set<number>();
  for (const part of text.split(/[\s,]+/).filter(Boolean)) {
    const range = /^(\d+)(?:-(\d+))?$/.exec(part);
    if (!range) throw `${part} is not a port or a range like 3000-3010`;
    const from = Number(range[1]);
    const to = Number(range[2] ?? range[1]);
    if (from < 1 || to > 65535 || from > to) throw `${part} is not a port between 1 and 65535`;
    if (to - from >= MAX_FORWARDS) throw `At most ${MAX_FORWARDS} ports at a time`;
    for (let p = from; p <= to; p++) ports.add(p);
  }
  if (ports.size > MAX_FORWARDS) throw `At most ${MAX_FORWARDS} ports at a time`;
  return [...ports];
}

/** "Stay awake for…" choices, in minutes. */
export const STAY_AWAKE = [15, 30, 60, 120] as const;

/** A one-time "stay up at least this long"; 0 stops it early. */
export const keepAwake = (minutes: number): Action => ({
  cmd: "keep_awake",
  label: minutes ? `Stay awake for ${duration(minutes * 60)}` : "Stop staying awake",
  busy: minutes ? "Waking…" : "Stopping…",
  minutes,
});

/** The auto sleep switch: off keeps the machine up until it's turned back on. */
export const autoSleep = (on: boolean): Action => ({
  cmd: "keep_awake",
  label: on ? "Turn on auto sleep" : "Turn off auto sleep",
  busy: on ? "Turning on auto sleep…" : "Turning off auto sleep…",
  minutes: on ? 0 : null,
});

export const resizeTo = (size: string): Action => ({
  cmd: "resize_machine",
  label: `Resize to ${size}`,
  busy: "Resizing…",
  size,
});

/** Secondary actions for the ⋯ menu (delete is always appended by the menu). */
export function menuActions(m: MachineView, sizes: Size[]): MenuItem[] {
  if (!m.id || m.state === "missing") return [];
  const out: MenuItem[] = [];
  if (m.state === "asleep") out.push(ACTIONS.wake);
  if (m.state === "working" || m.state === "idle") out.push(ACTIONS.sleep);
  out.push(PICK_PROJECT);
  if (m.paired) out.push(ACTIONS.repair);
  sizes.filter((s) => s.id !== m.size).forEach((s) => out.push(resizeTo(s.id)));
  return out;
}

/** Wake or sleep, whichever applies now; null mid-transition. */
export function powerAction(m: MachineView): Action | null {
  if (m.state === "asleep") return ACTIONS.wake;
  if (m.state === "working" || m.state === "idle") return ACTIONS.sleep;
  return null;
}

/** When a resize takes effect, per contract. */
export function resizeHint(m: MachineView): string {
  if (m.state === "asleep") return "Applies on next wake";
  if (m.state === "working" || m.waiting) return "Applies after it next sleeps, never mid-turn";
  if (m.state === "idle") return "Restarts onto the new size now";
  return "Billed only while awake";
}

/** "2h 14m", "2h", "38m", "0m" */
export function duration(secs: number): string {
  const m = Math.floor(secs / 60);
  if (m < 60) return `${m}m`;
  return m % 60 ? `${Math.floor(m / 60)}h ${m % 60}m` : `${m / 60}h`;
}

/** "42s", "4m", "1h 5m"; minutes round up. Matches the backend's `human_secs`. */
export function timeLeft(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const m = Math.ceil(secs / 60);
  return m < 60 ? `${m}m` : `${Math.floor(m / 60)}h ${m % 60}m`;
}

/** "/Users/you/Dev/app" → "~/Dev/app" */
export const homePath = (path: string) => path.replace(/^\/(?:Users|home)\/[^/]+(?=\/|$)/, "~");

/** The machine has this repository, or is getting it. */
export const hasRepo = (m: MachineView, repoKey: string) => m.projects.some((p) => p.repoKey === repoKey);

/** Up and added to T3 Code, but nothing to work on yet: the last step of setting it up. */
export const needsProject = (m: MachineView) =>
  m.paired && !m.projects.length && !["creating", "missing"].includes(m.state);

export const shortDate = (unixSecs: number) =>
  new Date(unixSecs * 1000).toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" });

export const money = (n: number) => `$${n.toFixed(2)}`;
export const hourly = (n: number) => `$${n < 0.1 ? n.toFixed(3) : n.toFixed(2)}/h`;

export const sizeOf = (sizes: Size[], id: string) => sizes.find((s) => s.id === id);

/** Valorant agents, written as machine names allow (KAY/O is "kayo"). */
const NAMES = [
  "astra", "breach", "brimstone", "chamber", "clove", "cypher", "deadlock", "fade", "gekko", "harbor",
  "iso", "jett", "kayo", "killjoy", "neon", "omen", "phoenix", "raze", "reyna", "sage", "skye", "sova",
  "tejo", "viper", "vyse", "waylay", "yoru",
];

const pick = <T,>(list: T[]): T => list[Math.floor(Math.random() * list.length)];

/** A random agent no machine is named after yet; once all are taken, one with a number. */
export function suggestName(taken: string[]): string {
  const used = new Set(taken);
  const free = NAMES.filter((n) => !used.has(n));
  if (free.length > 0) return pick(free);
  const base = pick(NAMES);
  for (let i = 2; ; i++) if (!used.has(`${base}-${i}`)) return `${base}-${i}`;
}

export const NAME_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;

export function cleanName(raw: string): string {
  return raw
    .toLowerCase()
    .replace(/[\s_]+/g, "-")
    .replace(/[^a-z0-9-]/g, "")
    .slice(0, 32);
}
