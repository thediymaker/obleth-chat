"use client";

// Data more than one page reads, under shared query keys so a change made on
// one page (a renamed chat, a new project) shows everywhere. Page-specific data
// keeps its own keys next to the page; prefix them with the page name.

import { useQuery } from "@tanstack/react-query";
import { api, ApiError } from "@/lib/api";
import { useSession } from "@/lib/session";

export const keys = {
  capabilities: ["capabilities"] as const,
  conversations: ["conversations"] as const,
  models: ["models"] as const,
  preferences: ["preferences"] as const,
  presets: ["presets"] as const,
  projects: ["projects"] as const,
  project: (id: string) => ["project", id] as const,
  usage: ["usage"] as const,
};

export interface Capabilities {
  application: string;
  mode: "connected" | "preview";
  liveExecution?: boolean;
  adminGatewayUrl?: string;
  /** Where the Feedback button shows: "sidebar" is the account menu, "highlighted" a card above it. */
  feedback?: "off" | "sidebar" | "highlighted";
  integrations?: Record<string, { configured: boolean }>;
  features: {
    knowledge?: boolean;
    workspaces?: boolean;
    previews?: boolean;
    code?: boolean;
    browser?: boolean;
    connections?: boolean;
    clusters?: boolean;
    devices?: boolean;
    /** Folders on the person's computer, opened through the browser; follows devices. */
    folders?: boolean;
    autoMode?: boolean;
    history?: boolean;
    [feature: string]: boolean | undefined;
  };
  [key: string]: unknown;
}

/** Only fetched once someone is signed in: most queries need the session. */
export function useSignedIn() {
  return useSession().phase === "ready";
}

export function useCapabilities() {
  return useQuery({
    queryKey: keys.capabilities,
    queryFn: () => api.request<Capabilities>("/api/capabilities"),
    enabled: useSignedIn(),
    staleTime: 60_000,
  });
}
export interface UsageCounts {
  requests?: number;
  promptTokens?: number;
  completionTokens?: number;
  totalTokens?: number;
  /** Requests that failed. */
  errors?: number;
  /** Requests that ended early without failing: stopped, or given up for a newer one. */
  stopped?: number;
  reservedTokens?: number;
  activeGenerations?: number;
  incompleteUsage?: number;
}
/** The person's own usage over the last days, and their limits. */
export interface OwnUsage {
  periodDays?: number;
  today?: UsageCounts;
  totals?: UsageCounts;
  limits?: { dailyRequests?: number | null; dailyTokens?: number | null; concurrentRequests?: number | null };
  daily?: (UsageCounts & { date: string })[];
  byModel?: (UsageCounts & { model: string | null })[];
}
/** What the status bar reads; a finished reply refreshes it. */
export function useUsage() {
  return useQuery({
    queryKey: keys.usage,
    queryFn: () => api.request<OwnUsage>("/api/usage"),
    enabled: useSignedIn(),
    staleTime: 30_000,
  });
}

/** One name's use, a number per day or hour from the start of the period. */
export interface Split {
  /** Null without `other`: records from before the name was kept. */
  name: string | null;
  /** How many names are folded into this one. */
  other?: number | null;
  tokens?: number[];
  requests?: number[];
  errors?: number[];
}
/** The person's own usage over a period, by day (or by hour for one day), as Settings ›
 *  Usage shows it. Lists can be missing while an older server answers. */
export interface OwnUsageOverview {
  days?: number;
  /** The first day (or hour) of the period. */
  start?: string;
  step?: "hour" | "day";
  totals?: UsageCounts;
  byModel?: (UsageCounts & { name: string | null; trend?: number[] })[];
  byPurpose?: (UsageCounts & { name: string })[];
  splits?: { model?: Split[]; purpose?: Split[] };
  /** Tokens read and written, by day (or by hour). */
  perBucket?: { promptTokens?: number[]; completionTokens?: number[] };
  /** ISO weekday (1 to 7), hour (0 to 23) and requests, in the time zone asked for. */
  hours?: [number, number, number][];
  /** The time zone the hours are in: the browser's, or UTC when the server does not know it. */
  zone?: string;
  /** Always today, whatever the period. */
  today?: UsageCounts;
  limits?: OwnUsage["limits"];
}
/** The browser's time zone, or UTC when it does not say. */
export function timeZone() {
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  return !zone || zone === "Etc/Unknown" ? "UTC" : zone;
}
/** Under the usage key, so a finished reply refreshes it like the status bar. */
export function useUsageOverview(days: number) {
  const tz = timeZone();
  return useQuery({
    queryKey: [...keys.usage, "overview", days, tz],
    queryFn: async () => {
      const read = (zone: string) => api.request<OwnUsageOverview>(`/api/usage/overview?${new URLSearchParams({ days: String(days), tz: zone })}`);
      try {
        return { ...(await read(tz)), zone: tz };
      } catch (e) {
        // A browser can name a time zone the server's database does not have.
        if (tz === "UTC" || !(e instanceof ApiError) || e.status !== 400) throw e;
        return { ...(await read("UTC")), zone: "UTC" };
      }
    },
    enabled: useSignedIn(),
    staleTime: 30_000,
    placeholderData: (old) => old,
  });
}

/** One feature flag, false until capabilities load. */
export function useFeature(name: keyof Capabilities["features"]): boolean {
  return !!useCapabilities().data?.features?.[name];
}

export interface ConversationSummary {
  id: string;
  title: string;
  model: string;
  updatedAt: string;
  /** A reply is being written, in this window or another. */
  working?: boolean;
  /** That reply has stopped to ask for a yes or no, and the tool it asks to run. */
  waiting?: boolean;
  waitingTool?: string | null;
  [key: string]: unknown;
}
/** How often the list is read again: closely while a chat works, now and then otherwise. */
export const conversationsRefetch = (chats: ConversationSummary[] | undefined) => (chats?.some((c) => c.working) ? 5_000 : 60_000);
export function useConversations() {
  return useQuery({
    queryKey: keys.conversations,
    queryFn: async () => (await api.request<{ conversations?: ConversationSummary[] }>("/api/conversations")).conversations ?? [],
    enabled: useSignedIn(),
    refetchInterval: (query) => conversationsRefetch(query.state.data),
  });
}

export interface Model {
  id: string;
  name?: string;
  [key: string]: unknown;
}
export function useModels() {
  return useQuery({
    queryKey: keys.models,
    queryFn: async () => (await api.request<{ models?: Model[] }>("/api/models")).models ?? [],
    enabled: useSignedIn(),
    staleTime: 60_000,
  });
}

export function usePreferences() {
  return useQuery({
    queryKey: keys.preferences,
    queryFn: () => api.request<Record<string, unknown>>("/api/preferences"),
    enabled: useSignedIn(),
  });
}

export function usePresets() {
  return useQuery({
    queryKey: keys.presets,
    queryFn: () => api.request<Record<string, unknown>>("/api/presets"),
    enabled: useSignedIn(),
  });
}

export interface ProjectSummary {
  id: string;
  name: string;
  color: string;
  mine: boolean;
  [key: string]: unknown;
}
export function useProjects() {
  return useQuery({
    queryKey: keys.projects,
    queryFn: () => api.request<{ projects?: ProjectSummary[]; groups?: { id: string; name: string }[] }>("/api/projects"),
    enabled: useSignedIn(),
  });
}
