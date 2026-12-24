// The chat page last open in this tab, for Back to Chat in Settings.

import { useSyncExternalStore } from "react";

const KEY = "obleth.chat-page";
const listeners = new Set<() => void>();

function store(path: string | null) {
  try {
    if (path === null) sessionStorage.removeItem(KEY);
    else sessionStorage.setItem(KEY, path);
  } catch {
    // Storage is blocked: Back to Chat opens a new chat.
  }
  listeners.forEach((tell) => tell());
}
export function rememberChatPage(path: string) {
  if (path === "/" || path === "/history" || path.startsWith("/chat/")) store(path);
}
/** Forgets the page: any one for the next person on this tab, or only that of a chat
 *  that is gone. */
export function forgetChatPage(chat?: string) {
  if (!chat || chatPage() === `/chat/${encodeURIComponent(chat)}`) store(null);
}
export function chatPage(): string {
  try {
    return sessionStorage.getItem(KEY) || "/";
  } catch {
    return "/";
  }
}
const subscribe = (tell: () => void) => {
  listeners.add(tell);
  return () => {
    listeners.delete(tell);
  };
};
export const useChatPage = () => useSyncExternalStore(subscribe, chatPage, () => "/");
