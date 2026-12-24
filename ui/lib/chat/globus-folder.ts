// A Globus folder a reply listed, as a card the person can browse: opening folders,
// picking files, and laying out a transfer of what they picked. The card starts from
// what the step left; opening another folder asks Chat, which asks Globus as them.

import type { GlobusNeed } from "./transfer-card";
import type { ActivityEntry } from "./types";

export interface FolderEntry {
  name: string;
  /** A link may lead to a file or a folder; Globus does not say which. */
  type: "dir" | "file" | "link";
  size: number;
  modified: string;
}
/** A folder as api/src/connections/globus/files.rs gives it. */
export interface GlobusFolder {
  collection: { id: string; name: string };
  /** Ends in a slash. */
  path: string;
  entries: FolderEntry[];
  offset: number;
  /** Entries after these. */
  more: number;
  /** A folder in this one named like the person's own account. */
  home?: string | null;
}
export interface GlobusCollection {
  id: string;
  name: string;
  kind: string;
  owner?: string;
  organization?: string;
}

/** The folder to show for each collection a reply listed: the last one it looked at. */
export function folderCards(activity: ActivityEntry[] | undefined): GlobusFolder[] {
  const found = new Map<string, GlobusFolder>();
  for (const step of activity || []) {
    const folder = step.card?.kind === "globus-folder" && step.status === "completed" ? step.card.folder : null;
    if (!folder?.collection?.id || !Array.isArray(folder.entries)) continue;
    found.delete(folder.collection.id);
    found.set(folder.collection.id, folder);
  }
  return [...found.values()];
}

/** The folders on the way to `path`, each with its own path: "/", "/data/", "/data/run-7/". */
export function crumbs(path: string): { name: string; path: string }[] {
  const out = [{ name: "/", path: "/" }];
  let at = "/";
  for (const part of path.split("/").filter(Boolean)) {
    at += `${part}/`;
    out.push({ name: part, path: at });
  }
  return out;
}

/** An entry's own path. A folder's ends in a slash, as Globus takes it. */
export const entryPath = (folder: string, entry: Pick<FolderEntry, "name" | "type">) => `${folder}${entry.name}${entry.type === "dir" ? "/" : ""}`;

/** The transfer tool's items for what was picked, each kept under its own name at `to`. */
export const transferItems = (from: string, picked: FolderEntry[], to: string) =>
  picked.map((e) => ({ source_path: entryPath(from, e), destination_path: entryPath(to, e), recursive: e.type === "dir" }));

/** The most items one transfer takes. */
export const MAX_PICKED = 100;

/** What the message box starts with when the person asks about files they picked. */
export function askAbout(folder: GlobusFolder, picked: FolderEntry[], draft: string): string {
  const named = picked.slice(0, 10).map((e) => `\`${entryPath(folder.path, e)}\``);
  const rest = picked.length - named.length;
  return `On ${folder.collection.name} (Globus), ${named.join(", ")}${rest > 0 ? ` and ${rest} more` : ""}: ${draft.trim()}`;
}

/** What Chat answers for a folder: the folder, or what Globus needs from the person first. */
export interface FolderAnswer {
  folder?: GlobusFolder;
  need?: Omit<GlobusNeed, "key">;
}
export const folderUrl = (collection: string, path: string, hidden: boolean, offset = 0) =>
  `/api/globus/collections/${encodeURIComponent(collection)}/folder?${new URLSearchParams({ path, ...(hidden ? { hidden: "true" } : {}), ...(offset ? { offset: String(offset) } : {}) })}`;
