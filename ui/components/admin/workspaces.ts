// Workspaces and browsers for administrators: the pods open now with what they use, and over
// a period their pod hours, the busiest moment against the slots, and starts that failed or
// were turned away. Shows who and when, never what ran or which pages a browser had open.

import { when, num, count, PERIOD_DAYS } from "@/lib/format";

export const WORKSPACE_PERIODS = [
  [1, "Today"],
  [7, "7 days"],
  [PERIOD_DAYS, `${PERIOD_DAYS} days`],
  [90, "90 days"],
] as const;

export const cores = (m: number | null | undefined) => (m == null ? "—" : Number(m) >= 1000 ? `${(Number(m) / 1000).toFixed(1)} cores` : `${Math.round(Number(m))}m`);
export const hours = (value: number | null | undefined) => {
  const h = Number(value || 0);
  return h >= 100 ? `${Math.round(h).toLocaleString()} h` : h >= 1 ? `${h.toFixed(1)} h` : `${Math.round(h * 60)} min`;
};
/** How long until `at`, in plain words. */
export function until(at: string | null | undefined, now = Date.now()) {
  if (!at) return "—";
  const minutes = Math.round((new Date(at).getTime() - now) / 60000);
  const words = (m: number) => (m >= 120 ? `${Math.round(m / 60)} hours` : m >= 60 ? "1 hour" : `${Math.max(1, m)} min`);
  return minutes > 0 ? `in ${words(minutes)}` : "any moment";
}
/** How long since `at`, in plain words. */
export function since(at: string | null | undefined, now = Date.now()) {
  if (!at) return "—";
  const minutes = Math.round((now - new Date(at).getTime()) / 60000);
  return minutes < 1 ? "just now" : minutes < 60 ? `${minutes} min ago` : minutes < 48 * 60 ? `${Math.round(minutes / 60)} h ago` : when(at);
}

export interface PodCounts {
  running?: number;
  starting?: number;
  error?: number;
}
export interface OpenPod {
  kind: "workspace" | "browser";
  ownerId: string;
  username: string;
  displayName?: string;
  status: string;
  errorMessage?: string;
  startedAt?: string;
  lastUsedAt?: string;
  stopsAt?: string;
  chats?: number;
  previews?: number;
  cpuMillis?: number | null;
  memoryBytes?: number | null;
  diskBytes?: number | null;
}
export interface HistoryPoint {
  at: string;
  workspaceHours?: number;
  browserHours?: number;
  peak?: number;
  starts?: number;
  failed?: number;
  refused?: number;
}
/** One pod's run: from its start to its stop, or still open without one. */
export interface PodRun {
  kind: "workspace" | "browser";
  startedAt: string;
  readyAt?: string | null;
  stoppedAt?: string | null;
  outcome?: string | null;
}
export interface WorkspacesOverview {
  enabled: boolean;
  off?: string;
  days?: number;
  start?: string;
  slots?: number;
  everyone?: boolean;
  browsers?: boolean;
  metrics?: boolean;
  idleMinutes?: { workspace?: number; browser?: number };
  limits?: { cpu?: string; memory?: string; disk?: string; browserCpu?: string; browserMemory?: string };
  now?: { inUse?: number; workspaces?: PodCounts; browsers?: PodCounts; previews?: number; cpuMillis?: number; memoryBytes?: number };
  open?: OpenPod[];
  history?: {
    series?: HistoryPoint[];
    totals?: HistoryPoint & { peakAt?: string; people?: number; medianStartSeconds?: number | null };
    /** Sent for 1 and 7 days only, the newest when there are too many. */
    sessions?: PodRun[];
    sessionsCut?: boolean;
    /** Seconds until ready, one number per start. */
    ready?: { workspace?: number[]; browser?: number[] };
  };
  recordedSince?: string;
}

/** The label of one bar: its hour for today, else its day. */
export const pointLabel = (at: string, days: number) => {
  const d = new Date(at);
  return days === 1 ? `${String(d.getUTCHours()).padStart(2, "0")}:00` : d.toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" });
};
/** Everything about one bar of the period chart, in a sentence. */
export const pointTip = (p: HistoryPoint, days: number) =>
  `${pointLabel(p.at, days)}: ${hours(p.workspaceHours)} of workspaces, ${hours(p.browserHours)} of browsers, at most ${count(p.peak, "pod", "pods")} at once, ${count(p.starts, "start", "starts")}${p.failed ? `, ${num(p.failed)} failed` : ""}${p.refused ? `, ${num(p.refused)} turned away` : ""}`;

const UNITS: Record<string, number> = { n: 1e-9, u: 1e-6, m: 1e-3, "": 1, k: 1e3, K: 1e3, M: 1e6, G: 1e9, T: 1e12, Ki: 1024, Mi: 1024 ** 2, Gi: 1024 ** 3, Ti: 1024 ** 4 };
/** A Kubernetes quantity such as "500m", "2" or "8Gi" as a number, or null when unread. */
export function quantity(value: string | null | undefined) {
  const [, number, unit = ""] = /^\s*(\d+(?:\.\d+)?|\.\d+)\s*([KMGT]i|[numkKMGT])?\s*$/.exec(value || "") || [];
  return number === undefined ? null : Number(number) * UNITS[unit]!;
}

export const DAY = 864e5;
/** The midnights (UTC) of the days from `start` to `now`. */
export function utcDays(start: string | null | undefined, now: number) {
  const first = start ? Math.floor(new Date(start).getTime() / DAY) * DAY : Math.floor(now / DAY) * DAY;
  const days: number[] = [];
  for (let at = first; at <= now && days.length < 92; at += DAY) days.push(at);
  return days;
}

/** The part of one run that falls in one day, as shares of that day. */
export interface Piece {
  run: PodRun;
  from: number;
  to: number;
}
/** Each run's part of the day that starts at `day`; a run over midnight is in both days,
 *  and one without a stop reaches to `now`. */
export function dayPieces(runs: PodRun[], day: number, now: number): Piece[] {
  return runs.flatMap((run) => {
    const a = new Date(run.startedAt).getTime();
    const b = Math.max(a, run.stoppedAt ? new Date(run.stoppedAt).getTime() : now);
    // A run of no length still shows, on the day it started.
    const inside = a < day + DAY && (b > day || a >= day);
    return inside ? [{ run, from: Math.max(0, (a - day) / DAY), to: Math.min(1, (b - day) / DAY) }] : [];
  });
}

/** Puts pieces that would overlap into separate lanes: each goes in the first lane free
 *  at its start. `least` is the narrowest a bar is drawn, so short runs do not cover one
 *  another. */
export function packLanes<T extends { from: number; to: number }>(pieces: T[], least = 0) {
  const ends: number[] = [];
  const placed = [...pieces]
    .sort((a, b) => a.from - b.from || a.to - b.to)
    .map((piece) => {
      // A bar at the very end of the day is drawn against the edge, so it starts earlier.
      const from = Math.min(piece.from, 1 - least);
      let lane = ends.findIndex((end) => end <= from);
      if (lane < 0) lane = ends.length;
      ends[lane] = Math.max(piece.to, from + least);
      return { ...piece, lane };
    });
  return { placed, lanes: ends.length };
}

/** A round step, 1, 2 or 5 times a power of ten, that puts about four ticks up to `max`. */
export function roundStep(max: number) {
  const rough = Math.max(max, 1) / 4;
  const power = 10 ** Math.floor(Math.log10(rough));
  return Math.max(1, ([1, 2, 5, 10].find((n) => n * power >= rough) || 10) * power);
}
