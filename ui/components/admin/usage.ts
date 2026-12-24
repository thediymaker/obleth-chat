// Usage and limits for administrators: requests and tokens over a period, by model, by
// purpose and by person, what failed, who is near a daily allowance, and, from Insights
// labels, what the tokens went to.

import type { Split, UsageSeries } from "@/components/manage/usage-colors";
import { moments } from "@/components/manage/usage-scale";
import { PERIOD_DAYS, count } from "@/lib/format";
export { during, periodName } from "@/components/manage/usage-scale";

export const USAGE_PERIODS = [
  [1, "Today"],
  [7, "7 days"],
  [PERIOD_DAYS, `${PERIOD_DAYS} days`],
  [90, "90 days"],
] as const;
/** What a request was for: its name on the page, one and many of it, and a line for
 *  the ones that need explaining. */
const PURPOSES: Record<string, { name: string; one: string; many: string; about?: string }> = {
  chat: { name: "Chat replies", one: "chat reply", many: "chat replies" },
  follow_up: { name: "Suggested follow-ups", one: "follow-up suggestion", many: "follow-up suggestions", about: "Follow-ups are the suggested next questions under a reply." },
  agent: { name: "Agents", one: "agent task", many: "agent tasks", about: "Agents are tasks a model hands to a worker model." },
  compare: { name: "Compared answers", one: "compared answer", many: "compared answers" },
  log: { name: "Project log", one: "project log entry", many: "project log entries" },
  notebook: { name: "Notebook", one: "notebook request", many: "notebook requests" },
  check: { name: "Source checks", one: "source check", many: "source checks" },
  verdict: { name: "Decision checks", one: "decision check", many: "decision checks", about: "Decision checks are short questions Chat asks a model, such as whether a report matches its runs." },
};
/** "paper_review" → "Paper review", for a purpose this page does not know yet. */
const readable = (id: string) => {
  const words = id.replace(/[_-]+/g, " ").trim();
  return words ? words[0]!.toUpperCase() + words.slice(1) : "Other requests";
};
export const purposeName = (id: string | null | undefined) => PURPOSES[id || ""]?.name ?? readable(id || "");
/** "3 follow-up suggestions", "1 chat reply". */
export const purposeCount = (n: number, id: string | null | undefined) => {
  const known = PURPOSES[id || ""];
  if (known) return count(n, known.one, known.many);
  const name = id ? `${readable(id).toLowerCase()} ` : "";
  return count(n, `${name}request`, `${name}requests`);
};
/** The lines that explain the purposes shown. */
export const purposeNotes = (ids: (string | null)[]) => ids.map((id) => PURPOSES[id || ""]?.about).filter(Boolean) as string[];

export const SORTS = [
  ["totalTokens", "Tokens"],
  ["requests", "Requests"],
  ["errors", "Failed"],
  ["lastActive", "Last used"],
] as const;
export const SPLITS = [
  ["model", "Model"],
  ["purpose", "Purpose"],
  ["person", "Person"],
] as const;
export type SplitBy = (typeof SPLITS)[number][0];
export type Sort = (typeof SORTS)[number][0];

export interface Counts {
  requests?: number;
  promptTokens?: number;
  completionTokens?: number;
  totalTokens?: number;
  /** Requests that failed. */
  errors?: number;
  /** Requests that ended early without failing: stopped, or given up for a newer one. */
  stopped?: number;
  activeGenerations?: number;
  incompleteUsage?: number;
  reservedTokens?: number;
  people?: number;
}
export interface Limits {
  dailyRequests?: number | null;
  dailyTokens?: number | null;
  concurrentRequests?: number | null;
}
export interface UsagePerson extends Counts {
  id: string;
  username: string;
  displayName?: string;
  enabled?: boolean;
  lastActive?: string;
  override?: boolean;
  today?: Counts & { fraction?: number };
  limits?: Limits;
  atLimit?: boolean;
  /** Tokens per day (or hour) of the period. */
  trend?: number[];
}
export interface KindsRow {
  name: string;
  sessions?: number;
  tokens?: number;
}
/** One purpose of one model that had failures. */
export interface Problem {
  model: string | null;
  purpose: string;
  errors: number;
  /** Every request of that model in the period, whatever for. */
  requests: number;
  lastAt?: string | null;
}
export interface UsageOverview {
  days?: number;
  start: string;
  groups?: { id: string; name: string }[];
  models?: string[];
  totals?: Counts;
  previous?: Counts;
  series?: (Counts & { at: string })[];
  splits?: Partial<Record<SplitBy, Split[]>>;
  perBucket?: { promptTokens?: number[]; completionTokens?: number[] };
  problems?: Problem[];
  byModel?: (Counts & { name: string | null; trend?: number[] })[];
  byPurpose?: (Counts & { name: string })[];
  people?: UsagePerson[];
  limited?: UsagePerson[];
  hasMore?: boolean;
  limits?: Limits;
  overrides?: number;
  atLimit?: number;
  nearLimit?: number;
  mix?: {
    enabled?: boolean;
    tooFew?: boolean;
    sessions?: number;
    people?: number;
    tokens?: number;
    minPeople?: number;
    kinds?: KindsRow[];
    byModel?: { model: string | null; sessions: number; tokens: number; kinds?: KindsRow[] }[];
    heavy?: { top: { people: number; tokens: number; kinds?: KindsRow[] }; rest: { people: number; tokens: number; kinds?: KindsRow[] } };
  };
}

export interface Bucket {
  key: string;
  label: string;
  tokens: number;
  requests: number;
  people: number;
  errors: number;
}
/** Every day (or hour, for today) in the period, with zeros where nothing was used. */
export function buckets(series: UsageOverview["series"], days: number, start: string): Bucket[] {
  const by = new Map((series || []).map((b) => [b.at, b]));
  return moments(days, start).map(({ key, label }) => {
    const b = by.get(key) || ({} as Counts);
    return { key, label, tokens: Number(b.totalTokens) || (Number(b.promptTokens) || 0) + (Number(b.completionTokens) || 0), requests: Number(b.requests) || 0, people: Number(b.people) || 0, errors: Number(b.errors) || 0 };
  });
}
/** The whole period as one series, for a server that does not split it yet. */
export function wholeSeries(points: Bucket[]): UsageSeries[] {
  const split: Split = { name: "all", tokens: points.map((p) => p.tokens), requests: points.map((p) => p.requests), errors: points.map((p) => p.errors) };
  return [{ key: "all", id: null, label: "All use", color: "var(--chart-1)", other: false, split }];
}

/** The people, sorted by the chosen column (most first, or most recent). */
export function sortPeople(list: UsagePerson[], sort: Sort) {
  return [...list].sort((a, b) => (sort === "lastActive" ? String(b.lastActive).localeCompare(String(a.lastActive)) : (Number(b[sort]) || 0) - (Number(a[sort]) || 0)));
}

/** The default limits in one line: "unlimited requests and 1,000,000 tokens a day, 12
 *  replies at once". */
export function limitsLine(l: Limits | undefined) {
  const each = (n: number | null | undefined, what: string) => (n == null ? `unlimited ${what}` : count(n, what.slice(0, -1), what));
  const daily = l?.dailyRequests == null && l?.dailyTokens == null ? "unlimited requests and tokens" : `${each(l.dailyRequests, "requests")} and ${each(l.dailyTokens, "tokens")}`;
  return `${daily} a day, ${l?.concurrentRequests == null ? "no limit on replies at once" : `${count(l.concurrentRequests, "reply", "replies")} at once`}`;
}

/** Today against the tightest daily limit: which one, how much is used, and of how much. */
export function allowance(today: UsagePerson["today"], limits: Limits | undefined) {
  const parts = (
    [
      [today?.requests, limits?.dailyRequests, "requests"],
      [Number(today?.totalTokens || 0) + Number(today?.reservedTokens || 0), limits?.dailyTokens, "tokens"],
    ] as [number | undefined, number | null | undefined, "requests" | "tokens"][]
  ).filter(([, limit]) => limit != null) as [number | undefined, number, "requests" | "tokens"][];
  if (!parts.length) return null;
  const ratio = ([used, limit]: [number | undefined, number, string]) => (limit ? Number(used || 0) / limit : 0);
  const [used, limit, what] = parts.reduce((a, b) => (ratio(b) > ratio(a) ? b : a));
  const f = Number(today?.fraction) || 0;
  return { used: Number(used) || 0, limit, what, level: f >= 1 ? "full" : f >= 0.8 ? "near" : "" };
}
