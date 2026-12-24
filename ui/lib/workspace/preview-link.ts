// A preview's one-minute ticket, as Chat issues it, and redeeming it.

import type { ApiClient } from "@/lib/api";

/** What POST …/workspace/preview and POST /api/previews/:slug answer. */
export interface PreviewLink {
  /** Where the ticket is redeemed for the preview's cookie. */
  enter: string;
  ticket: string;
  /** The page to open once the cookie is set. */
  url: string;
  origin: string;
  /** Whether the app is up to show; otherwise the workspace or its server is starting. */
  running: boolean;
  /** Nothing runs and nothing is starting: the workspace is awake without an app. */
  idle?: boolean;
}

/** The preview accepts its ticket only from Chat's page: a credentialed fetch always
 * carries Chat's origin, which a link or another page cannot. It sets the preview's
 * cookie, then the frame or the tab opens the preview itself. */
export async function enterPreview(link: Pick<PreviewLink, "enter" | "ticket">) {
  const response = await fetch(link.enter, { method: "POST", mode: "cors", credentials: "include", body: new URLSearchParams({ ticket: link.ticket }) });
  if (!response.ok) throw new Error((await response.json().catch(() => null))?.error?.message || "The preview could not be opened. Try again.");
}

/** A preview by its address, for its owner or anyone its chat is shared with. Chat
 * wakes an asleep workspace, so `running` may be false for a while. */
export function previewByAddress(api: ApiClient, slug: string, page: { path?: string | null; query?: string | null }) {
  const params = new URLSearchParams();
  if (page.path) params.set("path", page.path);
  if (page.query) params.set("query", page.query);
  const search = params.size ? `?${params}` : "";
  return api.request<PreviewLink>(`/api/previews/${encodeURIComponent(slug)}${search}`, { method: "POST" });
}
