// Chat's app endpoints (api/src/apps/mod.rs), for the App tab, the chat page's
// suggested-app card and an app's own chat page (/a/<id>/<slug>).

import { api } from "@/lib/api";
import type { GlobusNeed, Transfer } from "@/lib/chat/transfer-card";
import type { Definition, Field, Place, PlaceRef } from "./model";
import type { TraceEntry } from "./layout";

export interface App {
  id: string;
  projectId: string;
  name: string;
  slug: string;
  description: string;
  definition: Definition;
  live: boolean;
  version: number;
  publishedAt: string | null;
  changed: boolean;
  updatedAt: string;
  endpoint: string;
  /** Its draft or its published version works on Globus. */
  globus: boolean;
}
export interface AppRun {
  id: string;
  trigger: "api" | "test" | "chat" | "form";
  version: number;
  status: "completed" | "failed" | "running";
  error: string | null;
  startedAt: string;
  ms: number | null;
  inputs?: unknown;
  output?: unknown;
  trace?: TraceEntry[];
  /** What a run that goes on is doing. */
  now?: RunNow | null;
  /** The Globus transfers the run started, on the person's own runs. */
  transfers?: { connectionId: string; transfer: Transfer }[];
}
/** The step a run is on, and what keeps it waiting. */
export interface RunNow {
  id: string;
  type: string;
  title: string;
  waiting?: string;
  /** Why Globus stopped the step's transfer until the person acts there. */
  paused?: string;
  /** What Globus needs from the person before the run goes on. */
  need?: Omit<GlobusNeed, "key"> | null;
}
export interface AppKey {
  id: string;
  name: string;
  createdBy: string | null;
  createdAt: string;
  lastUsedAt: string | null;
  /** The folders on Globus its calls may work in. */
  folders: Place[];
}
export interface TryResult {
  runId: string;
  status: "completed" | "failed" | "running";
  output: unknown;
  error: string | null;
  trace: TraceEntry[];
  ms: number | null;
  now?: RunNow | null;
}

export const appKeys = {
  project: (projectId: string) => ["apps", "project", projectId] as const,
  runs: (appId: string) => ["apps", "runs", appId] as const,
  keys: (appId: string) => ["apps", "keys", appId] as const,
};
const appPath = (id: string) => `/api/apps/${encodeURIComponent(id)}`;
const projectPath = (id: string) => `/api/projects/${encodeURIComponent(id)}`;

export const getProjectApp = async (projectId: string) => (await api.request<{ app: App | null }>(`${projectPath(projectId)}/app`)).app;
/** Makes the project's app, empty or with the steps a chat suggested. */
export const createApp = async (projectId: string, body?: { description?: string; definition?: Definition }) =>
  (await api.request<{ app: App }>(`${projectPath(projectId)}/app`, { method: "POST", ...(body ? { body } : {}) })).app;
export const saveApp = async (app: App, definition: Definition, details: { name?: string; description?: string } = {}) =>
  (
    await api.request<{ app: App }>(appPath(app.id), {
      method: "PUT",
      body: { name: details.name ?? app.name, slug: app.slug, description: details.description ?? app.description, definition },
    })
  ).app;
export const deleteApp = (app: App) => api.request(appPath(app.id), { method: "DELETE" });
export const publishApp = async (app: App) => (await api.request<{ app: App }>(`${appPath(app.id)}/publish`, { method: "POST" })).app;
export const unpublishApp = async (app: App) => (await api.request<{ app: App }>(`${appPath(app.id)}/unpublish`, { method: "POST" })).app;
/** Starts a try of the draft, which goes on by itself: its run's id, to follow with getRun. */
export const tryApp = async (app: App, inputs: Record<string, unknown>) => (await api.request<{ runId: string }>(`${appPath(app.id)}/test`, { method: "POST", body: { inputs, background: true } })).runId;
export const listRuns = async (appId: string) => (await api.request<{ runs?: AppRun[] }>(`${appPath(appId)}/runs`)).runs ?? [];
export const getRun = async (appId: string, runId: string) => (await api.request<{ run: AppRun }>(`${appPath(appId)}/runs/${encodeURIComponent(runId)}`)).run;
export const listKeys = async (appId: string) => (await api.request<{ keys?: AppKey[] }>(`${appPath(appId)}/keys`)).keys ?? [];
export const createKey = (appId: string, name: string, folders: Place[]) => api.request<{ key: { id: string; name: string }; secret: string }>(`${appPath(appId)}/keys`, { method: "POST", body: { name, folders } });
export const revokeKey = (appId: string, keyId: string) => api.request(`${appPath(appId)}/keys/${encodeURIComponent(keyId)}`, { method: "DELETE" });

/** What a step does on Globus that the person does not pick (api/src/apps/places.rs). */
export interface ToldPlace {
  step: string;
  does: "list" | "read" | "copy_from" | "copy_to" | "write";
  /** The input it is, when the person picks it. */
  input?: string;
  /** The step before it that gave the place, by its name. */
  from?: string;
  /** The place the app names, or a reference it works out during the run. */
  place?: PlaceRef;
  /** The folder below it, or the file's name. */
  name?: string;
  /** Which files already there it replaces. */
  replaces?: "different" | "older" | "any" | "none";
}

/** A published app as its chat page shows it. */
export interface AppPage {
  id: string;
  name: string;
  slug: string;
  description: string;
  version: number;
  publishedAt: string | null;
  /** The text input a message fills; none means the app can't chat. */
  message: string | null;
  /** It has a JSON input `history` that gets the earlier turns. */
  history: boolean;
  /** Other required inputs, which a chat can't fill. */
  missing: string[];
  /** It takes more than a chat message, or works on Globus, so its page is a form. */
  form: boolean;
  globus: boolean;
  inputs: Field[];
  places: ToldPlace[];
  /** Who owns the app, and so reads its runs. */
  owner: string | null;
  /** Set for the project's owner, for a way back to the App tab. */
  projectId: string | null;
}
export interface ChatTurn {
  role: "user" | "assistant";
  content: string;
}
export interface ChatReply {
  runId: string;
  status: "completed" | "failed";
  output: unknown;
  error: string | null;
}
export const myRunsKey = (id: string) => ["apps", "mine", id] as const;
export const myRunKey = (id: string, run: string) => ["apps", "mine", id, run] as const;
/** Starts a run of the published app from its page. It goes on without the page. */
export const startRun = async (app: Pick<AppPage, "id" | "version">, inputs: Record<string, unknown>) =>
  (await api.request<{ runId: string }>(`${appPath(app.id)}/mine`, { method: "POST", body: { inputs, version: app.version } })).runId;
export const listMyRuns = async (id: string) => (await api.request<{ runs?: AppRun[] }>(`${appPath(id)}/mine`)).runs ?? [];
export const getMyRun = async (id: string, run: string) => (await api.request<{ run: AppRun }>(`${appPath(id)}/mine/${encodeURIComponent(run)}`)).run;
/** Stops one of the person's runs, a try included, and cancels its transfers. */
export const stopRun = (id: string, run: string) => api.request(`${appPath(id)}/mine/${encodeURIComponent(run)}/stop`, { method: "POST", timeout: 60_000 });
/** Stops any run of an app the person owns, whoever started it. */
export const stopAnyRun = (id: string, run: string) => api.request(`${appPath(id)}/runs/${encodeURIComponent(run)}/stop`, { method: "POST", timeout: 60_000 });
export const appPageKey = (id: string) => ["apps", "page", id] as const;
export const getAppPage = async (id: string) => (await api.request<{ app: AppPage }>(`${appPath(id)}/page`)).app;
// The server lets a run go on for five minutes and finishes it even if the page stops
// waiting, so the page waits that long too rather than invite a second run.
const CHAT_TIMEOUT = 5 * 60_000 + 30_000;
// The request body limit is 128 KiB and the server keeps at most 96 KiB of earlier turns.
const MAX_BODY_BYTES = 120 * 1024;
const MAX_HISTORY_BYTES = 96 * 1024;
const bytes = (text: string) => new TextEncoder().encode(text).length;
/** The most recent turns that fit, oldest dropped first, a question with its answer. */
export function fitHistory(message: string, history: ChatTurn[]): ChatTurn[] {
  let kept = history;
  const size = () => kept.reduce((n, t) => n + bytes(t.content), 0);
  while (kept.length && (size() > MAX_HISTORY_BYTES || bytes(JSON.stringify({ message, history: kept })) > MAX_BODY_BYTES)) kept = kept.slice(kept[0].role === "user" && kept[1]?.role === "assistant" ? 2 : 1);
  return kept;
}
export const chatWithApp = (id: string, message: string, history: ChatTurn[]) =>
  api.request<ChatReply>(`${appPath(id)}/chat`, { method: "POST", body: { message, history: fitHistory(message, history) }, timeout: CHAT_TIMEOUT });
/** The chat page's address, from the app's code and its name. */
export const chatPagePath = (app: { id: string; slug: string }) => `/a/${app.id}/${app.slug}`;

/** What the model's suggest_app tool proposes (the chat page's card). */
export interface AppSuggestion {
  name: string;
  description?: string;
  /** It answers from documents, so it wants a collection. */
  documents?: boolean;
  definition: Definition;
  [key: string]: unknown;
}

/**
 * Makes a chat's suggested app in a project: the app with its steps, and a collection
 * for its documents when it needs one and the project searches none yet. Returns the
 * collection's name, if one was made.
 */
export async function createAppFromSuggestion(projectId: string, entry: AppSuggestion, knowledgeEnabled: boolean): Promise<string> {
  await createApp(projectId, { description: entry.description || "", definition: entry.definition });
  if (!entry.documents || !knowledgeEnabled) return "";
  const detail = await api.request<{ collections: unknown[] }>(projectPath(projectId));
  if (detail.collections.length) return "";
  const { collection } = await api.request<{ collection: { id: string; name: string } }>("/api/knowledge/collections", {
    method: "POST",
    body: { name: `${entry.name} documents`.slice(0, 120), description: `Documents the ${entry.name} app answers from.`.slice(0, 1000), scope: "personal" },
  });
  await api.request(`${projectPath(projectId)}/collections`, { method: "PUT", body: { collectionIds: [collection.id] } });
  return collection.name;
}
