// The folder tools, carried out on a folder the person opened in this browser: list,
// read and search, and in a folder set to change, edit, write, move and delete. The
// server checks every call before it is filed; these checks run again here, since
// the browser is the last thing between a call and the person's files. File text
// leaves only in the outcome of its own call.

import { bytes } from "@/lib/format";
import { compileGlob, GLOB_MAX_BYTES } from "./glob";
import { escapedName, fold, holdsInvisible, neverRead, normalisePath, protectedPath, shortcutPath, shown, unopenable } from "./names";
import rules from "./rules.json";
import { eolAt, hiddenKeys, hideKeys, holdsPrivateKey, KEY_MARK, lfView, lineDiff, numbered, OUTPUT_MAX_BYTES, sniff, splitLines } from "./text";
import type { FolderMode, FolderRequest, Outcome } from "./types";

export { LINE_MAX_CHARS, OUTPUT_MAX_BYTES, SNIFF_BYTES } from "./text";
export const LIST_MAX_ENTRIES = 500;
export const LIST_MAX_SCAN = 20_000;
export const READ_MAX_FILE_BYTES = 16 * 1024 * 1024;
/** The first window of a larger file. */
export const READ_SLICE_BYTES = 1024 * 1024;
export const READ_DEFAULT_LINES = 400;
export const READ_MAX_LINES = 2000;
export const SEARCH_MAX_MATCHES = 200;
export const SEARCH_MAX_FILES = 20_000;
export const SEARCH_MAX_FILE_BYTES = 2 * 1024 * 1024;
export const SEARCH_MAX_TOTAL_BYTES = 64 * 1024 * 1024;
/** Measured with performance.now(), which keeps counting in a background tab. */
export const SEARCH_TIME_MS = 10_000;
export const SEARCH_LINE_CHARS = 200;
export const EDIT_MAX_FILE_BYTES = 4 * 1024 * 1024;
export const EDIT_MAX_BYTES = 64 * 1024;
export const WRITE_MAX_BYTES = 256 * 1024;
const TEXT_MAX_CHARS = 1000;
const NAME_IN_SENTENCE_CHARS = 120;

export const READ_TOOLS = ["list", "read", "search"] as const;
export const CHANGE_TOOLS = ["edit", "write", "move", "delete"] as const;
const isChange = (tool: string) => (CHANGE_TOOLS as readonly string[]).includes(tool);

/** The browser took its access to the folder back: the call waits for the person to open it again. */
export class PermissionLost extends Error {
  constructor() {
    super("The browser no longer allows this folder.");
    this.name = "PermissionLost";
  }
}

/** A call refused with a sentence for the model. */
class Refusal extends Error {}
const refuse = (sentence: string): never => {
  throw new Refusal(sentence);
};

export interface ExecuteOptions {
  mode: FolderMode;
  /** The connection's name, used in sentences such as "There is no x in thesis." */
  folder: string;
  /** Renews the call's claim just before the first step that changes the disk; false means stop. */
  commit: () => Promise<boolean>;
  /** The clock search measures its time with; performance.now by default. */
  now?: () => number;
}

interface Run {
  root: FileSystemDirectoryHandle;
  folder: string;
  commit: () => Promise<boolean>;
  committed: boolean;
  now: () => number;
}

const encoder = new TextEncoder();
const byteLength = (text: string) => encoder.encode(text).length;
const plural = (n: number, one: string, many: string) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
const nameOf = (error: unknown) => {
  const name = (error as { name?: unknown })?.name;
  return typeof name === "string" && /^[A-Za-z]{1,60}$/.test(name) ? name : "Error";
};

function cut(text: string, chars: number): string {
  const all = [...text];
  return all.length > chars ? `${all.slice(0, chars).join("")}…` : text;
}

const SAME_TEXT = "old_text and new_text are the same, so nothing would change.";

/** Why the server's own checks would refuse this call, or null; the same sentences. */
export function checkCall(tool: unknown, args: Record<string, any>): string | null {
  const path = (key: string, rootOk: boolean) => {
    const p = normalisePath(args[key], rootOk);
    return p.ok ? null : p.error;
  };
  // A NUL draws nothing on the card and cannot be stored, so no text argument holds one.
  if (["old_text", "new_text", "content", "text", "glob"].some((key) => typeof args[key] === "string" && args[key].includes("\0"))) return "Text cannot hold the NUL character.";
  const posInt = (v: unknown, min: number, max: number) => v === undefined || v === null || (typeof v === "number" && Number.isInteger(v) && v >= min && v <= max);
  switch (tool) {
    case "list":
      return path("path", true) ?? (posInt(args.depth, 1, 3) ? null : "depth is 1, 2 or 3.");
    case "read":
      return path("path", false) ?? (posInt(args.offset, 1, Number.MAX_SAFE_INTEGER) && posInt(args.limit, 1, READ_MAX_LINES) ? null : "offset starts at 1, and limit is 1 to 2000 lines.");
    case "search": {
      const text = args.text ?? "";
      const glob = args.glob ?? "";
      if (typeof text !== "string" || typeof glob !== "string") return "Name text to find, a glob, or both.";
      if (!text && !glob) return "Name text to find, a glob, or both.";
      if ([...text].length > TEXT_MAX_CHARS || holdsInvisible(text.replace(/\t/g, " "))) return "The text to find is too long, or holds a line break or an invisible character.";
      if (glob) {
        try {
          compileGlob(glob, false);
        } catch (error) {
          return (error as Error).message;
        }
      }
      return path("path", true);
    }
    case "edit": {
      const refused = path("path", false);
      if (refused) return refused;
      if (typeof args.old_text !== "string" || !args.old_text) return "old_text is empty: copy the text to replace from the file.";
      // Without new_text, old_text is removed.
      const next = args.new_text ?? "";
      if (typeof next !== "string" || byteLength(args.old_text) > EDIT_MAX_BYTES || byteLength(next) > EDIT_MAX_BYTES) return "old_text and new_text can be at most 64 KB each: make the change in smaller edits.";
      // An edit whose card would show no changed line is not made.
      const shownAs = lineDiff(args.old_text, next);
      if (!shownAs.added && !shownAs.removed) return SAME_TEXT;
      if (next.includes(KEY_MARK)) return "new_text holds [a key was removed here]: leave keys as they are and edit around them.";
      break;
    }
    case "write": {
      const refused = path("path", false);
      if (refused) return refused;
      if (typeof args.content !== "string" || byteLength(args.content) > WRITE_MAX_BYTES) return "content can be at most 256 KB: write a smaller file, or several.";
      if (args.content.includes(KEY_MARK)) return "content holds [a key was removed here]: leave keys as they are and edit around them.";
      break;
    }
    case "move": {
      const refused = path("from", false) ?? path("to", false);
      if (refused) return refused;
      if (fold(normalised(args.from)) === fold(normalised(args.to))) return "from and to are the same path.";
      break;
    }
    case "delete": {
      const refused = path("path", false);
      if (refused) return refused;
      break;
    }
    default:
      return `There is no folder tool named ${cut(shown(String(tool)), NAME_IN_SENTENCE_CHARS)}.`;
  }
  const paths = tool === "move" ? [normalised(args.from), normalised(args.to)] : [normalised(args.path)];
  for (const p of paths) if (shortcutPath(p)) return `Chat does not create, change, move or delete shortcut files such as ${p.slice(p.lastIndexOf("/") + 1)}.`;
  if (tool === "move" && protectedPath(paths[1]) && !protectedPath(paths[0])) return `${paths[1]} is a file that runs or configures programs, so a file is never moved there. Create it with write, so its text shows.`;
  return null;
}

function normalised(raw: unknown): string {
  const p = normalisePath(raw, true);
  return p.ok ? p.path : "";
}

async function rootGone(root: FileSystemDirectoryHandle): Promise<boolean> {
  try {
    for await (const _ of root.keys()) break;
    return false;
  } catch (error) {
    return nameOf(error) === "NotFoundError";
  }
}

const changedMeanwhile = (path: string) => `${path} changed on the person's computer during this call, so nothing was changed. Read it again.`;

/** A fixed sentence for a browser error; the browser's own message is never passed on. */
async function sentence(error: unknown, path: string, run: Run, writing = false): Promise<string> {
  if (error instanceof Refusal) return error.message;
  if (error instanceof PermissionLost) throw error;
  const name = nameOf(error);
  switch (name) {
    case "NotAllowedError":
    case "SecurityError":
      if (!run.committed && !(writing && name === "SecurityError")) throw new PermissionLost();
      return `The browser refused to change ${path}.`;
    case "NotFoundError":
      return (await rootGone(run.root)) ? `${run.folder} was moved or deleted on the person's computer.` : `There is no ${path} in ${run.folder}.`;
    case "NotReadableError":
      return `${path} could not be read: it changed while being read, or it is only in the cloud.`;
    case "NoModificationAllowedError":
      return `${path} is being changed by another program, so nothing was changed.`;
    case "InvalidStateError":
      return changedMeanwhile(path);
    case "QuotaExceededError":
      return `There is no room left on the disk for ${path}.`;
    default:
      return `The browser could not do this (${name}).`;
  }
}

/** The home marker a folder holds at its top (.ssh, .gnupg, .aws), if any. */
async function markerIn(dir: FileSystemDirectoryHandle): Promise<string | undefined> {
  for (const marker of rules.homeMarkers) {
    try {
      await dir.getDirectoryHandle(marker);
      return marker;
    } catch (error) {
      const name = nameOf(error);
      if (name !== "NotFoundError" && name !== "TypeMismatchError") throw error;
    }
  }
  return undefined;
}

async function holdsPyvenv(dir: FileSystemDirectoryHandle): Promise<boolean> {
  try {
    await dir.getFileHandle("pyvenv.cfg");
    return true;
  } catch (error) {
    const name = nameOf(error);
    if (name !== "NotFoundError" && name !== "TypeMismatchError") throw error;
    return false;
  }
}

async function guardHome(run: Run, dir: FileSystemDirectoryHandle, path: string) {
  const marker = await markerIn(dir);
  if (marker) refuse(`${path || run.folder} is inside a folder that looks like a home folder (it holds ${marker}), so it is not opened.`);
}

/** An entry name read back from the browser that is never opened, whatever the path said. */
function guardName(name: string, path: string) {
  if (neverRead(name) || unopenable(name)) refuse(`${[...shown(path)].slice(0, NAME_IN_SENTENCE_CHARS).join("")} is never read or changed: .git, .env files and key files stay private.`);
}

/** Walks to a folder, checking each folder entered for home markers. */
async function resolveDir(run: Run, parts: string[], path: string): Promise<FileSystemDirectoryHandle> {
  let dir = run.root;
  await guardHome(run, dir, path);
  for (let i = 0; i < parts.length; i++) {
    try {
      dir = await dir.getDirectoryHandle(parts[i]);
    } catch (error) {
      if (nameOf(error) === "TypeMismatchError") refuse(`${parts.slice(0, i + 1).join("/")} is a file.`);
      throw error;
    }
    guardName(dir.name, path);
    await guardHome(run, dir, path);
  }
  return dir;
}

async function resolveFile(run: Run, parts: string[], path: string): Promise<{ parent: FileSystemDirectoryHandle; file: FileSystemFileHandle; name: string }> {
  const parent = await resolveDir(run, parts.slice(0, -1), path);
  const name = parts[parts.length - 1];
  let file: FileSystemFileHandle;
  try {
    file = await parent.getFileHandle(name);
  } catch (error) {
    if (nameOf(error) === "TypeMismatchError") refuse(`${path} is a folder.`);
    throw error;
  }
  guardName(file.name, path);
  return { parent, file, name };
}

/** Text of a file's bytes good enough to look for key markers in, whatever its encoding. */
function looseText(data: Uint8Array, path: string): string {
  const s = sniff(data, path);
  return s.kind === "text" ? s.text : new TextDecoder("utf-8").decode(data);
}

async function readBytes(file: Blob): Promise<Uint8Array> {
  return new Uint8Array(await file.arrayBuffer());
}

const isCrswap = (name: string) => name.toLowerCase().endsWith(".crswap");
const hiddenOrSkipped = (name: string) => fold(name).startsWith(".") || rules.searchSkips.includes(fold(name));

async function sortedEntries(dir: FileSystemDirectoryHandle, budget?: { left: number; stopped: boolean }) {
  const entries: { name: string; handle: FileSystemHandle }[] = [];
  for await (const [name, handle] of dir.entries()) {
    if (budget) {
      if (budget.left <= 0) {
        budget.stopped = true;
        break;
      }
      budget.left--;
    }
    if (!isCrswap(name)) entries.push({ name, handle });
  }
  return entries.sort((a, b) => {
    if (a.handle.kind !== b.handle.kind) return a.handle.kind === "directory" ? -1 : 1;
    const fa = fold(a.name);
    const fb = fold(b.name);
    return fa < fb ? -1 : fa > fb ? 1 : a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
  });
}

function day(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

async function list(run: Run, args: Record<string, any>): Promise<Outcome> {
  const p = normalisePath(args.path, true);
  if (!p.ok) return refuse(p.error);
  const depth = typeof args.depth === "number" ? args.depth : 1;
  const top = await resolveDir(run, p.parts, p.path);
  const budget = { left: LIST_MAX_SCAN, stopped: false };
  const lines: string[] = [];
  let used = 0;
  let extra = 0;
  let full = false;
  const add = (line: string) => {
    const size = byteLength(line) + 1;
    if (!full && (lines.length >= LIST_MAX_ENTRIES || used + size > OUTPUT_MAX_BYTES - 200)) full = true;
    if (full) extra++;
    else {
      lines.push(line);
      used += size;
    }
  };
  const walk = async (dir: FileSystemDirectoryHandle, prefix: string, level: number) => {
    for (const { name, handle } of await sortedEntries(dir, budget)) {
      const rel = prefix + name;
      const folder = handle.kind === "directory";
      // Any program may have named the entry: what does not show as itself is written out here too.
      if (neverRead(name)) add(`${unopenable(name) ? escapedName(rel) : rel}${folder ? "/" : ""}  (never read)`);
      else if (unopenable(name)) add(`${escapedName(rel)}${folder ? "/" : ""}  (cannot be opened here)`);
      else if (folder) {
        const sub = handle as FileSystemDirectoryHandle;
        if (level >= depth) add(`${rel}/`);
        else if (hiddenOrSkipped(name) || (await holdsPyvenv(sub))) add(`${rel}/  (not walked: list it by path)`);
        else if (await markerIn(sub)) add(`${rel}/  (looks like a home folder; not opened)`);
        else {
          add(`${rel}/`);
          await walk(sub, `${rel}/`, level + 1);
        }
      } else if (full) add(rel);
      else {
        let line = rel;
        try {
          const file = await (handle as FileSystemFileHandle).getFile();
          line = `${rel}  ${bytes(file.size)}  ${day(file.lastModified)}`;
        } catch (error) {
          const n = nameOf(error);
          if (n === "NotAllowedError" || n === "SecurityError") throw error;
        }
        add(line);
      }
      if (budget.stopped) return;
    }
  };
  await walk(top, p.path ? `${p.path}/` : "", 1);
  const total = lines.length + extra;
  if (!total) return { ok: true, output: "(The folder is empty.)", note: "0 entries" };
  let output = lines.join("\n");
  if (extra) output += budget.stopped ? "\n… more not listed: list a subfolder." : `\n… ${extra.toLocaleString("en-US")} more not listed: list a subfolder.`;
  else if (budget.stopped) output += "\n… more not listed: list a subfolder.";
  const note = extra || budget.stopped ? `${lines.length} of ${total.toLocaleString("en-US")}${budget.stopped ? "+" : ""} entries` : plural(total, "entry", "entries");
  return { ok: true, output, note };
}

async function read(run: Run, args: Record<string, any>): Promise<Outcome> {
  const p = normalisePath(args.path, false);
  if (!p.ok) return refuse(p.error);
  const offset = typeof args.offset === "number" ? args.offset : 1;
  const limit = Math.min(READ_MAX_LINES, Math.max(1, typeof args.limit === "number" ? args.limit : READ_DEFAULT_LINES));
  const { file: handle } = await resolveFile(run, p.parts, p.path);
  const file = await handle.getFile();
  const partial = file.size > READ_MAX_FILE_BYTES;
  let data = await readBytes(partial ? file.slice(0, READ_SLICE_BYTES) : file);
  const utf16 = (data[0] === 0xff && data[1] === 0xfe) || (data[0] === 0xfe && data[1] === 0xff);
  if (partial && !utf16) {
    const end = data.lastIndexOf(0x0a);
    if (end > 0) data = data.subarray(0, end + 1);
  }
  const s = sniff(data, p.path, file.size);
  if (s.kind === "binary") return refuse(s.sentence);
  let text = s.text;
  if (partial && utf16) text = text.slice(0, text.lastIndexOf("\n") + 1);
  if (holdsPrivateKey(text)) return refuse(`${p.path} holds a private key, so it is never read.`);
  const window = numbered(hideKeys(text).text, offset, limit, partial);
  if (!window.ok) return refuse(window.output);
  let output = window.output;
  if (partial) output = `(The file is ${bytes(file.size)}; only its first megabyte is read.)\n${output}`;
  if (s.encoding === "windows-1252") output = `(Read as Windows-1252: the file is not UTF-8.)\n${output}`;
  return { ok: true, output, note: window.note };
}

async function search(run: Run, args: Record<string, any>): Promise<Outcome> {
  const text: string = typeof args.text === "string" ? args.text : "";
  const globText: string = typeof args.glob === "string" ? args.glob : "";
  const ignoreCase = args.ignore_case === true;
  if (!text && !globText) return refuse("Name text to find, a glob, or both.");
  let glob: ReturnType<typeof compileGlob> | null = null;
  if (globText) {
    try {
      glob = compileGlob(globText, ignoreCase);
    } catch (error) {
      return refuse((error as Error).message);
    }
  }
  const p = normalisePath(args.path, true);
  if (!p.ok) return refuse(p.error);
  const start = await resolveDir(run, p.parts, p.path);
  const prefix = p.path ? `${p.path}/` : "";
  const needle = ignoreCase ? fold(text) : text;
  const started = run.now();
  const found: string[] = [];
  let used = 0;
  let files = 0;
  let total = 0;
  let skippedFolders = 0;
  let big = 0;
  let notText = 0;
  let keys = 0;
  let stop = "" as "" | "matches" | "time" | "files" | "bytes";
  const late = () => run.now() - started > SEARCH_TIME_MS;
  const push = (line: string) => {
    const size = byteLength(line) + 1;
    if (found.length >= SEARCH_MAX_MATCHES || used + size > OUTPUT_MAX_BYTES - 600) {
      stop = "matches";
      return;
    }
    found.push(line);
    used += size;
    if (found.length >= SEARCH_MAX_MATCHES) stop = "matches";
  };
  const walk = async (dir: FileSystemDirectoryHandle, rel: string) => {
    for (const { name, handle } of await sortedEntries(dir)) {
      if (stop) return;
      if (neverRead(name) || unopenable(name)) continue;
      if (handle.kind === "directory") {
        const sub = handle as FileSystemDirectoryHandle;
        if (hiddenOrSkipped(name) || (await holdsPyvenv(sub))) skippedFolders++;
        else if (!(await markerIn(sub))) await walk(sub, `${rel}${name}/`);
        continue;
      }
      if (late()) {
        stop = "time";
        return;
      }
      if (files >= SEARCH_MAX_FILES) {
        stop = "files";
        return;
      }
      files++;
      const relPath = rel + name;
      if (glob && !glob.matches(glob.slash ? relPath : name)) continue;
      const path = prefix + relPath;
      const file = await (handle as FileSystemFileHandle).getFile();
      if (!text) {
        push(`${path}  ${bytes(file.size)}`);
        continue;
      }
      if (file.size > SEARCH_MAX_FILE_BYTES) {
        big++;
        continue;
      }
      if (total + file.size > SEARCH_MAX_TOTAL_BYTES) {
        stop = "bytes";
        return;
      }
      total += file.size;
      let data: Uint8Array;
      try {
        data = await readBytes(file);
      } catch (error) {
        const n = nameOf(error);
        if (n === "NotAllowedError" || n === "SecurityError") throw error;
        notText++;
        continue;
      }
      const s = sniff(data, path, file.size);
      if (s.kind === "binary") {
        notText++;
        continue;
      }
      if (holdsPrivateKey(s.text)) {
        keys++;
        continue;
      }
      const lines = splitLines(hideKeys(s.text).text);
      for (let i = 0; i < lines.length; i++) {
        if (i && i % 5000 === 0 && late()) {
          stop = "time";
          return;
        }
        const line = lines[i];
        if (ignoreCase ? fold(line).includes(needle) : line.includes(needle)) {
          push(`${path}:${i + 1}: ${cut(line.trimStart(), SEARCH_LINE_CHARS)}`);
          if (stop) return;
        }
      }
    }
  };
  await walk(start, "");
  const footer: string[] = [];
  if (stop === "matches") footer.push(`(${plural(found.length, "match", "matches")} shown; there may be more. Narrow it with path or glob.)`);
  if (stop === "time") footer.push(`(Stopped after 10 seconds, ${plural(files, "file", "files")} searched. Narrow it with path or glob.)`);
  if (stop === "files") footer.push("(Stopped after 20,000 files. Narrow it with path or glob.)");
  if (stop === "bytes") footer.push("(Stopped after reading 64 MB. Narrow it with path or glob.)");
  const skipped = [
    skippedFolders ? "hidden folders, node_modules and Python environments" : "",
    big ? `${plural(big, "file", "files")} over 2 MB` : "",
    notText ? `${plural(notText, "file that is", "files that are")} not text` : "",
    keys ? `${plural(keys, "file", "files")} holding a private key` : "",
  ].filter(Boolean);
  if (skipped.length) footer.push(`(Skipped: ${skipped.join(", ")}.)`);
  const tail = footer.length ? `\n${footer.join("\n")}` : "";
  if (!text) {
    if (!found.length) return { ok: true, output: `No files match ${globText}.${tail}`, note: "0 files" };
    return { ok: true, output: found.join("\n") + tail, note: plural(found.length, "file", "files") };
  }
  if (!found.length) return { ok: true, output: `No matches for "${text}"${glob ? ` in ${globText}` : ""}.${tail}`, note: "no matches" };
  return { ok: true, output: found.join("\n") + tail, note: plural(found.length, "match", "matches") };
}

/** Waits for the call's claim to be renewed; refuses when the reply ended or another tab took it. */
async function commitPoint(run: Run): Promise<boolean> {
  const go = await run.commit().catch(() => false);
  if (go) run.committed = true;
  return go;
}
const STOPPED = "Stopped before anything was changed.";

/** Whether a file is as it was when it was read: another program may write it while a call runs. */
async function unchanged(file: FileSystemFileHandle, before: File): Promise<boolean> {
  const now = await file.getFile();
  return now.lastModified === before.lastModified && now.size === before.size;
}

/**
 * Writes data through a fresh exclusive writable, committing between write and close.
 * before is the file as it was read; `changed` is said when it is another by then.
 */
async function replaceWhole(run: Run, file: FileSystemFileHandle, before: File, data: Uint8Array, path: string, changed: string): Promise<string | null> {
  let w: FileSystemWritableFileStream | null = null;
  try {
    w = await file.createWritable({ keepExistingData: false, mode: "exclusive" });
    await w.write(data as Uint8Array<ArrayBuffer>);
  } catch (error) {
    await w?.abort().catch(() => {});
    // Nothing is changed yet; a lost permission still makes the call wait.
    throw new Refusal(await sentence(error, path, run, true));
  }
  if (!(await commitPoint(run))) {
    await w.abort().catch(() => {});
    return STOPPED;
  }
  try {
    // Asking the server took a moment: the file is replaced only if it is still the one read.
    if (!(await unchanged(file, before))) {
      await w.abort().catch(() => {});
      return changed;
    }
    await w.close();
  } catch (error) {
    await w.abort().catch(() => {});
    return `${path} was not changed: ${await sentence(error, path, run, true)}`;
  }
  return null;
}

function withBom(text: string, bom: boolean): Uint8Array {
  return encoder.encode(bom ? `﻿${text}` : text);
}

async function edit(run: Run, args: Record<string, any>): Promise<Outcome> {
  const p = normalisePath(args.path, false);
  if (!p.ok) return refuse(p.error);
  let handle: FileSystemFileHandle;
  try {
    handle = (await resolveFile(run, p.parts, p.path)).file;
  } catch (error) {
    if (nameOf(error) === "NotFoundError" && !(await rootGone(run.root))) return refuse(`${p.path} does not exist. Create it with write.`);
    throw error;
  }
  const before = await handle.getFile();
  if (before.size > EDIT_MAX_FILE_BYTES) return refuse(`${p.path} is over 4 MB, so it is not edited here.`);
  const s = sniff(await readBytes(before), p.path, before.size);
  if (s.kind === "binary") return refuse(s.sentence);
  if (s.encoding !== "utf-8") return refuse(`${p.path} is not UTF-8 text, so it can be read but not changed.`);
  if (holdsPrivateKey(s.text)) return refuse(`${p.path} holds a private key, so it is never changed.`);
  // The model sees and sends "\n" line endings, so old_text is looked for in that form.
  const { text: t, rawAt } = lfView(s.text);
  const old = lfView(args.old_text).text;
  const neu = lfView(args.new_text ?? "").text;
  if (old === neu) return refuse(SAME_TEXT);
  const { text: h, spans } = hideKeys(t);
  // Where each key mark sits in the hidden text, and how much longer the key was.
  const marks: { at: number; grow: number }[] = [];
  let shift = 0;
  for (const [from, to] of spans) {
    marks.push({ at: from - shift, grow: to - from - KEY_MARK.length });
    shift += to - from - KEY_MARK.length;
  }
  const found: number[] = [];
  for (let at = h.indexOf(old); at !== -1; at = h.indexOf(old, at + old.length)) found.push(at);
  if (!found.length) return refuse(`old_text does not occur in ${p.path}. Read the file again and copy the text exactly.`);
  if (found.length > 1) return refuse(`old_text occurs ${found.length} times in ${p.path}. Include more of the lines around it so it occurs once.`);
  const at = found[0];
  if (marks.some((m) => at < m.at + KEY_MARK.length && m.at < at + old.length)) return refuse("That text holds a key that was hidden from you; edit around it.");
  const ta = at + marks.filter((m) => m.at < at).reduce((n, m) => n + m.grow, 0);
  // Only what differs between old_text and new_text is written, in the file as it is on
  // disk: every other line keeps its own line ending, also in a file that mixes them.
  let start = 0;
  while (start < old.length && start < neu.length && old[start] === neu[start]) start++;
  let end = 0;
  while (end < old.length - start && end < neu.length - start && old[old.length - 1 - end] === neu[neu.length - 1 - end]) end++;
  const from = rawAt(ta + start);
  const to = rawAt(ta + old.length - end);
  const result = s.text.slice(0, from) + neu.slice(start, neu.length - end).replace(/\n/g, eolAt(s.text, from)) + s.text.slice(to);
  // A key is known by the text around it: every key hidden before the edit must still be
  // hidden after it, in the same order. A key the edit itself writes is hidden from then on.
  const keys = hiddenKeys(s.text);
  let kept = 0;
  for (const key of hiddenKeys(result)) if (kept < keys.length && key === keys[kept]) kept++;
  if (kept < keys.length) return refuse("That edit would change text right beside a key that is hidden from you. Edit around it.");
  const changed = `${p.path} changed on your computer while it was being edited, so nothing was changed. Read it again.`;
  if (!(await unchanged(handle, before))) return refuse(changed);
  const failed = await replaceWhole(run, handle, before, withBom(result, s.bom), p.path, changed);
  if (failed) return { ok: false, output: failed };
  const d = lineDiff(old, neu);
  return { ok: true, output: `Edited ${p.path}: +${d.added} −${d.removed} lines.`, note: `+${d.added} −${d.removed}` };
}

/** Walks a path's parent folders without creating any: the last one found, and the names missing below it. */
async function parentsOf(run: Run, parts: string[], path: string): Promise<{ dir: FileSystemDirectoryHandle; missing: string[]; base: string[] }> {
  let dir = run.root;
  await guardHome(run, dir, path);
  const folders = parts.slice(0, -1);
  for (let i = 0; i < folders.length; i++) {
    try {
      dir = await dir.getDirectoryHandle(folders[i]);
    } catch (error) {
      const n = nameOf(error);
      if (n === "TypeMismatchError") refuse(`${folders.slice(0, i + 1).join("/")} is a file.`);
      if (n === "NotFoundError" && !(await rootGone(run.root))) return { dir, missing: folders.slice(i), base: folders.slice(0, i) };
      throw error;
    }
    guardName(dir.name, path);
    await guardHome(run, dir, path);
  }
  return { dir, missing: [], base: folders };
}

/** Creates the missing folders below dir, noting each one made as a path for the result. */
async function makeFolders(dir: FileSystemDirectoryHandle, base: string[], missing: string[], made: string[]): Promise<FileSystemDirectoryHandle> {
  const path = [...base];
  for (const name of missing) {
    dir = await dir.getDirectoryHandle(name, { create: true });
    path.push(name);
    made.push(`${path.join("/")}/`);
  }
  return dir;
}

async function existing(dir: FileSystemDirectoryHandle, name: string): Promise<FileSystemFileHandle | "folder" | null> {
  try {
    return await dir.getFileHandle(name);
  } catch (error) {
    const n = nameOf(error);
    if (n === "TypeMismatchError") return "folder";
    if (n === "NotFoundError") return null;
    throw error;
  }
}

async function write(run: Run, args: Record<string, any>): Promise<Outcome> {
  const p = normalisePath(args.path, false);
  if (!p.ok) return refuse(p.error);
  const content: string = args.content;
  if (byteLength(content) > WRITE_MAX_BYTES) return refuse("content can be at most 256 KB: write a smaller file, or several.");
  const name = p.parts[p.parts.length - 1];
  const exists = `${p.path} exists. Read it, then edit it, or write with overwrite true to replace it.`;
  const { dir, missing, base } = await parentsOf(run, p.parts, p.path);
  const found = missing.length ? null : await existing(dir, name);
  if (found === "folder") return refuse(`${p.path} is a folder.`);
  const lines = splitLines(content).length;
  if (found) {
    guardName(found.name, p.path);
    if (args.overwrite !== true) return refuse(exists);
    const file = await found.getFile();
    if (file.size > READ_MAX_FILE_BYTES) return refuse(`${p.path} is over 16 MB, so it is not replaced here.`);
    const old = await readBytes(file);
    const s = sniff(old, p.path, file.size);
    const text = s.kind === "text" ? s.text : looseText(old, p.path);
    if (holdsPrivateKey(text)) return refuse(`${p.path} holds a private key, so it is never changed.`);
    if (hideKeys(text).spans.length) return refuse(`${p.path} holds a key that was hidden from you, so it is not replaced whole; use edit around it.`);
    const utf8 = s.kind === "text" && s.encoding === "utf-8";
    const body = utf8 && s.eol === "\r\n" && !content.includes("\r") ? content.replace(/\n/g, "\r\n") : content;
    const data = withBom(body, utf8 && s.bom);
    const failed = await replaceWhole(run, found, file, data, p.path, changedMeanwhile(p.path));
    if (failed) return { ok: false, output: failed };
    return { ok: true, output: `Replaced ${p.path} (${plural(lines, "line", "lines")}, ${bytes(data.length)}).`, note: `${plural(lines, "line", "lines")}, ${bytes(data.length)}` };
  }
  if (!(await commitPoint(run))) return { ok: false, output: STOPPED };
  const made: string[] = [];
  let created = false;
  const data = encoder.encode(content);
  try {
    const parent = await makeFolders(dir, base, missing, made);
    // Another program may have made the file since the first look: its text stays.
    const there = await existing(parent, name);
    if (there) refuse(there === "folder" ? `${p.path} is a folder.` : exists);
    const file = await parent.getFileHandle(name, { create: true });
    if ((await file.getFile()).size) refuse(exists);
    created = true;
    const w = await file.createWritable({ keepExistingData: false, mode: "exclusive" });
    try {
      await w.write(data);
      await w.close();
    } catch (error) {
      await w.abort().catch(() => {});
      throw error;
    }
  } catch (error) {
    const why = await sentence(error, p.path, run, true);
    if (error instanceof Refusal && !made.length) return { ok: false, output: why };
    const folders = made.length ? `the folder ${made.join(", ")}` : "";
    if (created) return { ok: false, output: `Created ${folders ? `${folders} and ` : ""}${p.path}, but could not write its text, so it is empty: ${why}` };
    return { ok: false, output: folders ? `Created ${folders}, but could not write ${p.path}: ${why}` : `${p.path} was not created: ${why}` };
  }
  const also = made.length ? ` Also created the folder ${made.join(", ")}.` : "";
  return { ok: true, output: `Created ${p.path} (${plural(lines, "line", "lines")}, ${bytes(data.length)}).${also}`, note: `${plural(lines, "line", "lines")}, ${bytes(data.length)}` };
}

async function move(run: Run, args: Record<string, any>): Promise<Outcome> {
  const from = normalisePath(args.from, false);
  if (!from.ok) return refuse(from.error);
  const to = normalisePath(args.to, false);
  if (!to.ok) return refuse(to.error);
  let source: { parent: FileSystemDirectoryHandle; file: FileSystemFileHandle; name: string };
  try {
    source = await resolveFile(run, from.parts, from.path);
  } catch (error) {
    if (error instanceof Refusal && error.message === `${from.path} is a folder.`) refuse(`Only files are moved: ${from.path} is a folder.`);
    throw error;
  }
  const file = await source.file.getFile();
  let data: Uint8Array | null = null;
  if (file.size <= READ_MAX_FILE_BYTES) {
    data = await readBytes(file);
    if (holdsPrivateKey(looseText(data, from.path))) return refuse(`${from.path} holds a private key, so it is never changed.`);
  }
  const last = to.parts[to.parts.length - 1];
  const taken = `${to.path} already exists, so nothing was moved.`;
  const target = await parentsOf(run, to.parts, to.path);
  if (!target.missing.length && (await existing(target.dir, last))) return refuse(taken);
  if (!(await commitPoint(run))) return { ok: false, output: STOPPED };
  const made: string[] = [];
  const failed = async (error: unknown, what: string) => {
    const why = await sentence(error, from.path, run, true);
    if (error instanceof Refusal && !made.length) return { ok: false, output: why };
    return { ok: false, output: made.length ? `Created the folder ${made.join(", ")}, but could not move ${from.path}: ${why}` : `${what}: ${why}` };
  };
  let dest: FileSystemDirectoryHandle;
  try {
    // Another program may have written either place while the server was asked.
    if (!(await unchanged(source.file, file))) refuse(changedMeanwhile(from.path));
    dest = await makeFolders(target.dir, target.base, target.missing, made);
    if (await existing(dest, last)) refuse(taken);
  } catch (error) {
    return failed(error, `${from.path} was not moved`);
  }
  if (typeof source.file.move === "function") {
    try {
      await source.file.move(dest, last);
    } catch (error) {
      return failed(error, `${from.path} was not moved`);
    }
    return { ok: true, output: `Moved ${from.path} to ${to.path}.` };
  }
  // Without move(): copy, then remove the original only once the copy is whole.
  let copy: FileSystemFileHandle | null = null;
  try {
    const bytesToCopy = data ?? (await readBytes(file));
    copy = await dest.getFileHandle(last, { create: true });
    const w = await copy.createWritable({ keepExistingData: false, mode: "exclusive" });
    try {
      await w.write(bytesToCopy as Uint8Array<ArrayBuffer>);
      await w.close();
    } catch (error) {
      await w.abort().catch(() => {});
      throw error;
    }
  } catch (error) {
    if (copy) await dest.removeEntry(last).catch(() => {});
    return failed(error, `${from.path} was not moved`);
  }
  try {
    await source.parent.removeEntry(source.name);
  } catch (error) {
    return { ok: false, output: `Copied ${from.path} to ${to.path}, but could not remove ${from.path}: ${await sentence(error, from.path, run, true)}` };
  }
  return { ok: true, output: `Moved ${from.path} to ${to.path}.` };
}

async function remove(run: Run, args: Record<string, any>): Promise<Outcome> {
  const p = normalisePath(args.path, false);
  if (!p.ok) return refuse(p.error);
  const parent = await resolveDir(run, p.parts.slice(0, -1), p.path);
  const name = p.parts[p.parts.length - 1];
  const found = await existing(parent, name);
  if (found === null) return refuse(`There is no ${p.path} in ${run.folder}.`);
  if (found === "folder") {
    const dir = await parent.getDirectoryHandle(name);
    guardName(dir.name, p.path);
  } else {
    guardName(found.name, p.path);
    const file = await found.getFile();
    const data = await readBytes(file.size > READ_MAX_FILE_BYTES ? file.slice(0, READ_MAX_FILE_BYTES) : file);
    if (holdsPrivateKey(looseText(data, p.path))) return refuse(`${p.path} holds a private key, so it is never changed.`);
  }
  if (!(await commitPoint(run))) return { ok: false, output: STOPPED };
  try {
    await parent.removeEntry(name);
  } catch (error) {
    if (found === "folder" && nameOf(error) === "InvalidModificationError") return refuse(`${p.path} is a folder with files in it; only files and empty folders are deleted.`);
    return { ok: false, output: await sentence(error, p.path, run, true) };
  }
  return { ok: true, output: `Deleted ${p.path}.` };
}

const TOOLS: Record<string, (run: Run, args: Record<string, any>) => Promise<Outcome>> = { list, read, search, edit, write, move, delete: remove };

/**
 * Carries one call out on the folder. Refusals and browser errors come back as an
 * outcome with ok false; a folder whose access the browser took back throws
 * PermissionLost, so the call can wait for the person to open it again.
 */
export async function execute(root: FileSystemDirectoryHandle, request: FolderRequest, options: ExecuteOptions): Promise<Outcome> {
  const tool = typeof request?.tool === "string" ? request.tool : "";
  const raw = request?.arguments;
  const args: Record<string, any> = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const refused = checkCall(tool, args);
  if (refused) return { ok: false, output: refused };
  if (isChange(tool) && options.mode !== "change") return { ok: false, output: `${options.folder} is set to Read, so its files cannot be changed. The person can change that under Compute › Folders.` };
  const run: Run = { root, folder: options.folder, commit: options.commit, committed: false, now: options.now ?? (() => performance.now()) };
  try {
    return await TOOLS[tool](run, args);
  } catch (error) {
    if (error instanceof Refusal) return { ok: false, output: error.message };
    const path = normalised(tool === "move" ? args.from : args.path) || options.folder;
    return { ok: false, output: await sentence(error, path, run) };
  }
}

export { GLOB_MAX_BYTES };
