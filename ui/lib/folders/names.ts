// Which names and paths in a person's folder Chat may touch. The server applies the
// same rules to the paths a model sends (rules.json is shared with its tests); the
// browser applies them again to every name it sees on disk, and has the final say.

import rules from "./rules.json";

export const PATH_MAX_BYTES = 4096;
export const NAME_MAX_BYTES = 255;
const NOTE_PATH_CHARS = 120;

const encoder = new TextEncoder();
const byteLength = (text: string) => encoder.encode(text).length;

/** One spelling for names that look alike: compatibility forms, case, ß, dotless i, final sigma. */
export function fold(name: string): string {
  return name.normalize("NFKC").toLowerCase().replace(/ß/g, "ss").replace(/ı/g, "i").replace(/ς/g, "σ").normalize("NFKC");
}

/** Controls, format characters, separators, private use and U+FFFD: characters that do not show as themselves. */
export function invisible(cp: number): boolean {
  for (const [from, to] of rules.invisible) if (cp >= from && cp <= to) return true;
  return false;
}

/** Whether the text holds a character for which invisible is true, or half of a surrogate pair. */
export function holdsInvisible(text: string): boolean {
  if (!text.isWellFormed()) return true;
  for (const ch of text) if (invisible(ch.codePointAt(0)!)) return true;
  return false;
}

const codePoint = (cp: number) => cp.toString(16).toUpperCase().padStart(4, "0");

/** The text with each invisible character written as ⟨U+XXXX⟩. */
export function shown(text: string): string {
  let out = "";
  for (const ch of text.toWellFormed()) {
    const cp = ch.codePointAt(0)!;
    out += invisible(cp) ? `⟨U+${codePoint(cp)}⟩` : ch;
  }
  return out;
}

/** A name on disk as one line of a listing: invisible characters and backslashes written as \u{XXXX}. */
export function escapedName(name: string): string {
  let out = "";
  for (const ch of name.toWellFormed()) {
    const cp = ch.codePointAt(0)!;
    out += invisible(cp) || ch === "\\" ? `\\u{${codePoint(cp)}}` : ch;
  }
  return out;
}

/** A folded name without editor and backup decorations: #x#, x~, x.bak, .x.swp and the like. */
export function undecorated(folded: string): string {
  let f = folded;
  for (let round = 0; round < 3; round++) {
    let g = f;
    if (g.length >= 2 && g.startsWith("#") && g.endsWith("#")) g = g.slice(1, -1);
    g = g.replace(/~+$/, "");
    for (const d of rules.decorations) {
      if (g.endsWith(d) && g.length > d.length) {
        g = g.slice(0, -d.length);
        // vim keeps the swap file of x as .x.swp.
        if ((d === ".swp" || d === ".swo" || d === ".save") && g.startsWith(".")) g = g.slice(1);
        break;
      }
    }
    if (g === f) break;
    f = g;
  }
  return f;
}

const pattern = new RegExp(rules.pattern);

function secretName(f: string): boolean {
  return rules.names.includes(f) || rules.prefixes.some((p) => f.startsWith(p)) || rules.suffixes.some((s) => f.endsWith(s)) || pattern.test(f);
}

/** One path component that is never read, listed only as existing: .git, .env files, keys, credentials. */
export function neverRead(name: string): boolean {
  const f = fold(name);
  return secretName(f) || secretName(undecorated(f));
}

const lastOf = (path: string) => path.slice(path.lastIndexOf("/") + 1);

/** A normalised path to a file that runs or configures programs: a change to it always asks. */
export function protectedPath(path: string): boolean {
  if (path.split("/").some((part) => part.startsWith("."))) return true;
  const f = fold(lastOf(path));
  return rules.protectedNames.includes(f) || rules.protectedSuffixes.some((s) => f.endsWith(s));
}

/** A normalised path to a shortcut file, which Chat never creates, changes, moves or deletes. */
export function shortcutPath(path: string): boolean {
  const f = fold(lastOf(path));
  return rules.shortcutNames.includes(f) || rules.shortcutSuffixes.some((s) => f.endsWith(s));
}

/** A name on disk that no path can name: it is listed as "(cannot be opened here)" and never opened. */
export function unopenable(name: string): boolean {
  return holdsInvisible(name) || name.includes("\\") || name.includes(":") || name.endsWith(" ") || name.endsWith(".") || /~[0-9]/.test(name) || byteLength(name) > NAME_MAX_BYTES;
}

/** The name of a folder Chat refuses to open whole, or of an entry it never walks into. */
export const homeMarker = (name: string): string | undefined => rules.homeMarkers.find((m) => m === fold(name));

/** The first characters of a text, as many as given. */
const first = (text: string, chars: number) => [...text].slice(0, chars).join("");

export type NormalisedPath = { ok: true; path: string; parts: string[] } | { ok: false; error: string };

/** A path the model sent, checked and made canonical: relative to the folder's top, parts joined by /. */
export function normalisePath(raw: unknown, rootOk: boolean): NormalisedPath {
  if (raw == null) raw = "";
  if (typeof raw !== "string") return { ok: false, error: "Paths are text, such as chapters/ch2.tex." };
  let path = raw;
  if (path.length > 1 && path.endsWith("/")) path = path.slice(0, -1);
  if (path === "" || path === ".") return rootOk ? { ok: true, path: "", parts: [] } : { ok: false, error: "Name a file, such as chapters/ch2.tex." };
  if (holdsInvisible(path)) return { ok: false, error: "Paths cannot hold control or invisible characters." };
  if (path.includes("\\") || path.includes(":")) return { ok: false, error: "Use / between folders; paths cannot hold \\ or :." };
  if (path.startsWith("/")) return { ok: false, error: "Paths are relative to the folder, such as chapters/ch2.tex, never starting with /." };
  if (byteLength(path) > PATH_MAX_BYTES) return { ok: false, error: "That path is too long." };
  const parts = path.split("/");
  for (const part of parts) {
    if (part === "") return { ok: false, error: "Paths cannot hold //." };
    if (part === "." || part === "..") return { ok: false, error: "Paths cannot hold . or .. as a folder." };
    if (byteLength(part) > NAME_MAX_BYTES) return { ok: false, error: "A name in that path is too long." };
    if (part.endsWith(" ") || part.endsWith(".")) return { ok: false, error: "Names cannot end with a space or a dot." };
    if (/~[0-9]/.test(part)) return { ok: false, error: "Names cannot hold ~ followed by a digit." };
    if (neverRead(part)) return { ok: false, error: `${first(shown(path), NOTE_PATH_CHARS)} is never read or changed: .git, .env files and key files stay private.` };
  }
  return { ok: true, path: parts.join("/"), parts };
}

/**
 * Why a picked folder is not opened, or null: a hidden or secret folder, or one that
 * holds .ssh, .gnupg or .aws at its top, as a home folder does.
 */
export async function refuseRoot(handle: FileSystemDirectoryHandle): Promise<string | null> {
  if (fold(handle.name).startsWith(".") || neverRead(handle.name)) return `Chat does not open hidden folders such as ${shown(handle.name)}: pick a project folder.`;
  for await (const name of handle.keys()) {
    const marker = homeMarker(name);
    if (marker) return `${shown(handle.name)} looks like a home folder (it holds ${marker}). Pick a project folder inside it.`;
  }
  return null;
}
