// Making what the model suggested. The app of a suggest_app card: in the chat's own
// project when it can take one, else a new one, with the app and its collection made
// by components/apps/api.ts. The paper or slides of a suggest_paper card: on the Paper
// tab of the chat's project, or of a new one the chat moves into.

import { appKeys, createAppFromSuggestion, type AppSuggestion } from "@/components/apps/api";
import { type DeckFormat, LIMITS, type Paper, paperKeys, startPaper, type TemplateId } from "@/components/paper/api";
import { moveChatToNewProject } from "@/components/projects/api";
import { api } from "@/lib/api";
import type { ChatStore } from "@/lib/chat/store";
import type { ActivityEntry } from "@/lib/chat/types";
import { keys } from "@/lib/queries";

// The app builder's step types and their names.
export const APP_STEP_TYPES: Record<string, string> = {
  agent: "Agent",
  search: "Search knowledge",
  code: "Code",
  decide: "Decide",
  if: "If",
  for_each: "For each",
  http: "HTTP request",
  response: "Response",
};

/** Only administrators can make apps for now. */
export const appsAllowed = (store: ChatStore) => store.isAdmin;

/** `chatProject` is the chat's own project id, or "". */
export async function startApp(store: ChatStore, id: string, entry: ActivityEntry, chatProject: string) {
  const queries = store.queries!;
  const project =
    (entry.inProject && chatProject) ||
    (await moveChatToNewProject(queries, id, { name: String(entry.name || "App").slice(0, 120), description: String(entry.description || "").slice(0, 1000), color: "green" })).id;
  const collection = await createAppFromSuggestion(project, entry as AppSuggestion, store.feature("knowledge"));
  queries.invalidateQueries({ queryKey: appKeys.project(project) });
  queries.invalidateQueries({ queryKey: keys.projects });
  return { project, collection };
}

/** What a paper suggestion starts from, as its card says it. */
export const PAPER_STARTS: Record<string, string> = {
  article: "A plain article",
  acm: "The ACM conference template",
  ieee: "The IEEE conference template",
  beamer: "Beamer slides (LaTeX)",
  marp: "Marp slides (Markdown)",
};

/** Starts the suggested paper or slides. With `main`, a file the chat wrote in its
 *  workspace, the workspace is synced with the project first, so the file is in the
 *  project's code. `chatProject` is the chat's own project id, or "". */
export async function startSuggestedPaper(store: ChatStore, id: string, entry: ActivityEntry, chatProject: string): Promise<{ project: string; paper: Paper }> {
  const queries = store.queries!;
  const title = String(entry.title || "Paper");
  const kind: "paper" | "slides" = entry.what === "slides" ? "slides" : "paper";
  const body = {
    title,
    kind,
    template: entry.template as TemplateId | DeckFormat,
    ...(entry.text ? { text: String(entry.text) } : {}),
    ...(entry.references ? { references: String(entry.references) } : {}),
  };
  // Too large to start is found before the chat moves into a new project for it.
  if (!entry.main) {
    const bytes = (text?: string) => new TextEncoder().encode(text ?? "").length;
    if (bytes(body.text) > LIMITS.text || bytes(body.references) > LIMITS.text || bytes(JSON.stringify(body)) > LIMITS.startBody)
      throw new Error(`This ${kind === "slides" ? "deck" : "paper"} is too large to start here: its text and its references may be up to 500,000 bytes each.`);
  }
  const project = chatProject || (await moveChatToNewProject(queries, id, { name: title.slice(0, 120), description: kind === "slides" ? "Slides started from a chat." : "A paper started from a chat.", color: "blue" })).id;
  let made: { paper: Paper };
  if (entry.main) {
    const synced = await api.request<{ state?: string }>(`/api/conversations/${encodeURIComponent(id)}/code/sync`, { method: "POST", body: { message: `Add the ${kind} “${title}”`.slice(0, 200) } });
    if (synced.state !== "synced") throw new Error("The sync stopped at changes made in both places. Settle them on this chat’s Git tab, then start it from the project’s Paper tab.");
    made = await startPaper(project, { title, kind, main: String(entry.main) });
  } else {
    made = await startPaper(project, body);
  }
  queries.invalidateQueries({ queryKey: paperKeys.list(project) });
  queries.invalidateQueries({ queryKey: keys.projects });
  return { project, paper: made.paper };
}
