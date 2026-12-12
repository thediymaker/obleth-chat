// A new chat's tool choices before it exists, and storing them once it does: which
// connections are switched off and whether Auto mode is on. The chat page reads the
// draft through useChatTools (components/connections/chat-tools.tsx).

import type { QueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api";

export interface ToolsDraft {
  off: Set<string>;
  auto: boolean;
}

let draft: ToolsDraft = { off: new Set(), auto: false };
const listeners = new Set<() => void>();

export const toolsDraft = () => draft;
export function subscribeToolsDraft(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function setToolsDraft(next: Partial<ToolsDraft>) {
  draft = { ...draft, ...next };
  listeners.forEach((l) => l());
}

export const chatToolsPath = (id: string) => `/api/conversations/${encodeURIComponent(id)}/connections`;
export const chatToolsKey = (id: string | null) => ["chat-tools", id ?? ""] as const;

// Choices a created chat has not saved yet, by chat: saved before its next message.
const held = new Map<string, ToolsDraft>();
let heldVersion = 0;
const heldChanged = () => {
  heldVersion++;
  listeners.forEach((l) => l());
};
export const toolsHeldVersion = () => heldVersion;
/** The choices chat `id` was created with that are not saved yet. */
export const heldTools = (id: string | null) => (id ? held.get(id) : undefined);

/** Gives the new chat `id` the choices made before it existed: `chosen` is the draft as it
 *  was when the message was sent, so a new draft opened meanwhile is neither used nor cleared. */
export function holdToolsDraft(id: string, chosen: ToolsDraft = draft) {
  if (chosen.off.size || chosen.auto) {
    held.set(id, chosen);
    heldChanged();
  }
  if (draft === chosen) setToolsDraft({ off: new Set(), auto: false });
}

/** Saves chat `id`'s held choices. The switched-off connections go first and must all be
 *  saved before Auto is turned on, so Auto never runs a connection the person switched off.
 *  Throws, keeping the choices for the next try, when one of them could not be saved. */
export async function saveHeldTools(id: string, queries?: QueryClient) {
  const chosen = held.get(id);
  if (!chosen) return;
  try {
    await Promise.all([...chosen.off].map((connectionId) => api.request(chatToolsPath(id), { method: "PATCH", body: { connectionId, on: false } })));
    // Auto that does not come on is the safe side: tools still ask.
    if (chosen.auto) await api.request(chatToolsPath(id), { method: "PATCH", body: { auto: true } }).catch(() => {});
    if (held.get(id) === chosen) {
      held.delete(id);
      heldChanged();
    }
  } finally {
    await queries?.invalidateQueries({ queryKey: chatToolsKey(id) });
  }
}

/** The person changed one of chat `id`'s choices themselves: that one is no longer held. */
export function dropHeldTool(id: string, what: { connectionId: string } | "auto") {
  const chosen = held.get(id);
  if (!chosen) return;
  const next = what === "auto" ? { ...chosen, auto: false } : { ...chosen, off: new Set([...chosen.off].filter((c) => c !== what.connectionId)) };
  if (next.off.size || next.auto) held.set(id, next);
  else held.delete(id);
  heldChanged();
}

/** Stores what was chosen before a new chat existed. */
export async function applyToolsDraft(id: string, queries?: QueryClient) {
  holdToolsDraft(id);
  await saveHeldTools(id, queries);
}

/** Research turns Auto mode on for its chat, where the server allows it. */
export async function enableAuto(id: string, autoAllowed: boolean, queries?: QueryClient) {
  if (!autoAllowed) return;
  await api.request(chatToolsPath(id), { method: "PATCH", body: { auto: true } }).catch(() => {});
  await queries?.invalidateQueries({ queryKey: chatToolsKey(id) });
}

/** A new chat starts from every active connection again, with Auto off. */
export const resetToolsDraft = () => setToolsDraft({ off: new Set(), auto: false });
/** Forgets every chat's unsaved choices, for the next person on this page. */
export function clearHeldTools() {
  held.clear();
  heldChanged();
}
/** A new chat that should start in Auto mode, such as research from a project. */
export const startAutoDraft = () => setToolsDraft({ auto: true });
