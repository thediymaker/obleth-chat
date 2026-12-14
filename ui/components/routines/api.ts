"use client";

// Routines: prompts Chat runs for the person on a schedule while they are away. Each
// run is a chat Chat starts on its own. A routine of kind "board" is a board's pickup:
// its runs work the project's cards (api/src/routines/pickup.rs). Endpoints in
// api/src/routines/mod.rs.

import { useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { api } from "@/lib/api";
import { useFeature, type Model } from "@/lib/queries";

export type ScheduleKind = "daily" | "weekdays" | "weekly" | "hours";
export interface Schedule {
  kind: ScheduleKind;
  /** HH:MM in the routine's time zone; for "hours", the first of the day's times. */
  time: string;
  /** 1 for Monday to 7 for Sunday; weekly only. */
  weekday?: number | null;
  everyHours?: number | null;
}
export type RoutineStatus = "on" | "paused" | "ended";
export type PausedReason = "person" | "idle" | "failures" | "project";
export type RunStatus = "running" | "reported" | "quiet" | "needs" | "failed" | "stopped" | "skipped";
export type RoutineKind = "prompt" | "board";
export interface Routine {
  id: string;
  /** "board" for a board's pickup, whose prompt is the standing instructions for its cards. */
  kind: RoutineKind;
  /** How many cards of Up next a board's scheduled slot takes. */
  cardsPerSlot: number;
  name: string;
  prompt: string;
  model: string;
  projectId: string | null;
  project?: { id: string; name: string; color: string | null } | null;
  collectionIds: string[];
  connectionsOff: string[];
  workspace: boolean;
  browser: boolean;
  schedule: Schedule;
  timeZone: string;
  quiet: boolean;
  minutes: number;
  notes: string;
  notesAt: string | null;
  status: RoutineStatus;
  pausedReason: PausedReason | null;
  endsAt: string;
  /** The last day it runs, YYYY-MM-DD in its zone. */
  endsOn: string;
  nextRunAt: string | null;
  /** The slot the next run belongs to, without the routine's few minutes' spread. */
  nextSlotAt: string | null;
  lastRunAt: string | null;
  failures: number;
  createdAt: string;
  lastRun?: { status: RunStatus; summary: string; startedAt: string; conversationId: string | null } | null;
  running?: boolean;
}
export interface RoutineLimits {
  minHours: number;
  maxDays: number;
  defaultDays: number;
  maxMinutes: number;
  defaultMinutes: number;
  perPerson: number;
  idleDays: number;
  renewDays: number;
}
export interface RoutineRun {
  id: string;
  status: RunStatus;
  summary: string;
  /** The step the run waited at for the person's say. */
  waiting: { label: string; connectionId: string | null; tool: string | null; grantable: boolean } | null;
  byHand: boolean;
  startedAt: string;
  endedAt: string | null;
  seen: boolean;
  conversationId: string | null;
  /** The card a board pickup's run worked. */
  card?: { id: string; title: string } | null;
}
export interface RoutineGrant {
  connectionId: string;
  connection: string;
  tool: string;
  title: string | null;
  createdAt: string;
}
export interface RoutineDetail {
  routine: Routine;
  grants: RoutineGrant[];
  runs: RoutineRun[];
  more: boolean;
  limits?: RoutineLimits;
}

export const routineKeys = {
  all: ["routines"] as const,
  one: (id: string) => ["routines", id] as const,
  badge: ["routines", "badge"] as const,
};
export const routinePath = (id: string) => `/api/routines/${encodeURIComponent(id)}`;
export const routineHref = (id: string) => `/routines/${encodeURIComponent(id)}`;

export function useRoutines() {
  return useQuery({
    queryKey: routineKeys.all,
    queryFn: () => api.request<{ routines: Routine[]; limits: RoutineLimits }>("/api/routines"),
    // A run going shows its end soon after.
    refetchInterval: (query) => (query.state.data?.routines.some((r) => r.running) ? 5_000 : 60_000),
  });
}

export function useRoutine(id: string) {
  return useQuery({
    queryKey: routineKeys.one(id),
    queryFn: () => api.request<RoutineDetail>(routinePath(id)),
    refetchInterval: (query) => (query.state.data?.routine.running ? 5_000 : 60_000),
  });
}

/** Runs the person has not opened that reported or need them; the sidebar's count. */
export function useRoutineBadge() {
  const on = useFeature("routines");
  return useQuery({
    queryKey: routineKeys.badge,
    queryFn: async () => (await api.request<{ count: number }>("/api/routines/badge")).count,
    enabled: on,
    refetchInterval: 60_000,
  });
}

/** After a change: the list, the routine's page and the count read again. */
export function refreshRoutines(client: QueryClient, id?: string) {
  const all = client.invalidateQueries({ queryKey: routineKeys.all });
  return id ? Promise.all([all, client.invalidateQueries({ queryKey: routineKeys.one(id) })]) : all;
}

/** The person opened a chat: a run of theirs in it is no longer new. */
export async function markOpened(conversationId: string, client: QueryClient) {
  const r = await api.request<{ count: number }>("/api/routines/opened", { method: "POST", body: { conversationId } });
  client.setQueryData(routineKeys.badge, r.count);
}

/** Opening a chat while some routine runs are new tells the server, so a run in this
 *  chat no longer counts. */
export function useRoutineOpened(chatId: string) {
  const client = useQueryClient();
  const { data: fresh = 0 } = useRoutineBadge();
  useEffect(() => {
    if (chatId && fresh > 0) markOpened(chatId, client).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once per chat opened, and again when a new run arrives
  }, [chatId, fresh > 0]);
}

/** The zone the browser runs in, which a routine's times are kept in. */
export const browserZone = () => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
};

// ---- Words ----

export const WEEKDAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"] as const;
export const HOURS = [1, 2, 3, 4, 6, 8, 12] as const;

/** Whether a model of /api/models calls tools: only one the catalog says cannot is
 *  taken not to, as the server does when it gives a run its tools. */
export function callsTools(models: Model[] | undefined, id: string): boolean {
  const model = models?.find((m) => m.id === id);
  return (model?.metadata as { supportsFunctionCalling?: boolean | null } | undefined)?.supportsFunctionCalling !== false;
}
export const NO_TOOLS_QUIET = "This model cannot call tools, so its runs cannot say there is nothing to report: every run shows in your chats.";
export const NO_TOOLS_NOTES = "This routine's model cannot call tools, so its runs read these notes but cannot change them.";

/** "08:00" as "8:00". */
export const clock = (time: string) => time.replace(/^0(\d)/, "$1");

/** A schedule in words: "Weekdays at about 8:00". Every run starts a few minutes after
 *  its time, so the time is "about". */
export function scheduleWords(s: Schedule): string {
  const at = clock(s.time);
  switch (s.kind) {
    case "daily":
      return `Every day at about ${at}`;
    case "weekdays":
      return `Weekdays at about ${at}`;
    case "weekly":
      return `${WEEKDAYS[(s.weekday ?? 1) - 1]}s at about ${at}`;
    case "hours":
      return s.everyHours === 1 ? `Every hour at about :${s.time.slice(3)}` : `Every ${s.everyHours} hours from about ${at}`;
  }
}

/** When a run is next, in the person's own time: "Tomorrow at about 8:00". */
export function nextWords(slot: string | null, now = new Date()): string {
  if (!slot) return "—";
  const at = new Date(slot);
  const time = clock(at.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }));
  const day = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const days = Math.round((day(at) - day(now)) / 86_400_000);
  const date = days === 0 ? "Today" : days === 1 ? "Tomorrow" : at.toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "short" });
  return `${date} at about ${time}`;
}

/** A day as "5 January", with the year when it is not this one. */
export function dayWords(day: string, now = new Date()): string {
  const d = new Date(`${day}T12:00:00`);
  return d.toLocaleDateString("en-GB", { day: "numeric", month: "long", ...(d.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }) });
}

/** Whole days from today to a YYYY-MM-DD day. */
export function daysUntil(day: string, now = new Date()): number {
  const [y, m, d] = day.split("-").map(Number);
  const end = new Date(y!, m! - 1, d!).getTime();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  return Math.round((end - today) / 86_400_000);
}

/** YYYY-MM-DD for today plus `days`, in the browser's zone. */
export function dayFromToday(days: number, now = new Date()): string {
  const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() + days);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

export const RUN_WORDS: Record<RunStatus, string> = {
  running: "Running now",
  reported: "Reported",
  quiet: "Nothing to report",
  needs: "Needs you",
  failed: "Failed",
  stopped: "Stopped at a limit",
  skipped: "Skipped",
};
export const RUN_TONE: Record<RunStatus, "" | "accent" | "amber" | "danger"> = {
  running: "accent",
  reported: "",
  quiet: "",
  needs: "amber",
  failed: "danger",
  stopped: "amber",
  skipped: "",
};

/** The routine's state as the page shows it, and why when it is paused or ended. */
export function stateWords(r: Routine, limits?: Pick<RoutineLimits, "idleDays">): { label: string; why: string; tone: "" | "accent" | "amber" | "danger" } {
  if (r.status === "ended") return { label: "Ended", why: `Its end date, ${dayWords(r.endsOn)}, has passed. Renew it to run it again.`, tone: "" };
  if (r.status === "paused") {
    const why: Record<PausedReason, string> = {
      person: "You paused it.",
      idle: `Paused because you have not used Chat for ${limits?.idleDays ?? 14} days. Resume it when you want it back.`,
      failures: "Paused after three failed runs in a row.",
      project: "Paused because you can no longer open its project.",
    };
    return { label: "Paused", why: why[r.pausedReason ?? "person"], tone: "amber" };
  }
  return { label: "On", why: "", tone: "accent" };
}

/** Whether the page offers Renew: from a few days before the end, and once it has ended. */
export const renewable = (r: Routine, limits?: Pick<RoutineLimits, "renewDays">, now = new Date()) =>
  r.status === "ended" || daysUntil(r.endsOn, now) <= (limits?.renewDays ?? 3);

/** The body a routine is saved with. */
export interface RoutineBody {
  name: string;
  prompt: string;
  model: string;
  projectId: string | null;
  collectionIds: string[];
  connectionsOff: string[];
  workspace: boolean;
  browser: boolean;
  schedule: Schedule;
  timeZone: string;
  quiet: boolean;
  minutes: number;
  endsOn: string;
}

// ---- A board's pickup ----

/** The person's pickup for one board, and whether routines run here at all. */
export interface Pickup {
  available: boolean;
  routine: Routine | null;
  grants?: RoutineGrant[];
  runs?: RoutineRun[];
  limits?: RoutineLimits;
}

/** The body a board's pickup is saved with. Its name comes from the project. */
export interface PickupBody {
  prompt: string;
  model: string;
  collectionIds: string[];
  connectionsOff: string[];
  workspace: boolean;
  browser: boolean;
  schedule: Schedule;
  timeZone: string;
  minutes: number;
  endsOn: string;
  cardsPerSlot: number;
}

export const pickupKey = (projectId: string) => ["routines", "pickup", projectId] as const;
export const pickupPath = (projectId: string) => `/api/projects/${encodeURIComponent(projectId)}/pickup`;

/** The person's pickup for the board; nothing is asked while routines are off. */
export function usePickup(projectId: string) {
  const on = useFeature("routines");
  return useQuery({
    queryKey: pickupKey(projectId),
    queryFn: () => api.request<Pickup>(pickupPath(projectId)),
    enabled: on && !!projectId,
    refetchInterval: (query) => (query.state.data?.routine?.running ? 10_000 : 60_000),
  });
}

/** Most cards a pickup slot takes (api/src/routines/pickup.rs). */
export const MAX_CARDS_PER_SLOT = 5;

/** The pickup's state as the board's header says it. */
export function pickupWords(r: Routine | null, limits?: Pick<RoutineLimits, "idleDays">): { label: string; detail: string; tone: "" | "accent" | "amber" | "danger" } {
  if (!r) return { label: "Off", detail: "", tone: "" };
  if (r.status === "ended") return { label: "Ended", detail: dayWords(r.endsOn), tone: "" };
  if (r.status === "paused") {
    const why: Record<PausedReason, string> = {
      person: "You paused it; cards you hand over still run",
      idle: `You have not used Chat for ${limits?.idleDays ?? 14} days`,
      failures: "Three runs in a row failed",
      project: "You can no longer open this project",
    };
    return { label: "Paused", detail: why[r.pausedReason ?? "person"], tone: "amber" };
  }
  return { label: "On", detail: r.running ? "Working a card now" : `Next: ${nextWords(r.nextSlotAt)}`, tone: "accent" };
}
