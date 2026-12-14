// What the Paper tab works out from text and state on its own: the outline, where a
// comment's words are now, the status line, who else has unsaved changes in a file.
// Comments find their words the way source checks do (lib/chat/checks.ts): the words,
// a little of the text each side without white space, and how far in they were.

import { compact, locate } from "@/lib/chat/checks";
import { ago } from "@/lib/format";
import type { Build, Comment, OtherDraft, PaperFile, Problem } from "./api";

/** Characters of text kept each side of a comment's words, without white space. */
const SIDE = 32;
/** The most characters a comment may be on. */
export const MAX_QUOTE = 1000;

/** A line without its TeX comment: from the first % that is not \%. */
export function stripComment(line: string): string {
  for (let i = 0; i < line.length; i++) {
    if (line[i] === "%" && (i === 0 || line[i - 1] !== "\\")) return line.slice(0, i);
  }
  return line;
}

/** Reads one brace group starting at `from` (which is "{"): its text, and where it ends. */
function group(text: string, from: number): [string, number] | null {
  if (text[from] !== "{") return null;
  let depth = 0;
  for (let i = from; i < text.length; i++) {
    if (text[i] === "\\") {
      i++;
      continue;
    }
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return [text.slice(from + 1, i), i + 1];
  }
  return null;
}

/** A section title as a reader sees it: commands that only style the words dropped. */
export function plainTitle(title: string): string {
  return title
    .replace(/\\(?:emph|textbf|textit|texttt|textsc|textsf|mbox|text)\s*\{([^{}]*)\}/g, "$1")
    .replace(/\\label\s*\{[^{}]*\}/g, "")
    .replace(/\\(?:cite|ref|eqref|autoref)\s*\{[^{}]*\}/g, "")
    .replace(/~/g, " ")
    .replace(/\\([&%$#_{}])/g, "$1")
    .replace(/\\[a-zA-Z]+\*?/g, "")
    .replace(/[{}]/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

export interface OutlineEntry {
  level: 1 | 2 | 3;
  title: string;
  path: string;
  line: number;
}

const HEADING = /\\(section|subsection|subsubsection)\*?\s*(\[[^\]]*\])?\s*(?=\{)/g;
/** A Beamer frame's title: \begin{frame}[options]{Title}, or \frametitle{Title}. */
const FRAME = /\\(?:begin\s*\{frame\}\s*(?:<[^>]*>)?\s*(?:\[[^\]]*\])?|frametitle)\s*(?=\{)/g;
const INPUT = /\\(?:input|include)\s*\{([^{}]+)\}/g;

/** The files a text brings in with \input or \include, as paths in the project. */
export function inputsOf(text: string, folder: string): string[] {
  const found: string[] = [];
  for (const raw of text.split("\n")) {
    const line = stripComment(raw);
    for (const m of line.matchAll(INPUT)) {
      let name = m[1]!.trim();
      if (!name) continue;
      if (!/\.[a-z]+$/i.test(name)) name += ".tex";
      found.push(folder ? `${folder}/${name.replace(/^\.\//, "")}` : name.replace(/^\.\//, ""));
    }
  }
  return found;
}

/** Sections and subsections of the main file and what it brings in, in reading order,
 *  with Beamer frames' titles when `frames` is set. `texts` has each file's text by
 *  path; files not there are passed over. */
export function outline(texts: Record<string, string | undefined>, mainPath: string, folder: string, frames = false): OutlineEntry[] {
  const entries: OutlineEntry[] = [];
  const seen = new Set<string>();
  const walk = (path: string) => {
    const text = texts[path];
    if (text === undefined || seen.has(path) || seen.size > 50) return;
    seen.add(path);
    text.split("\n").forEach((raw, index) => {
      const line = stripComment(raw);
      // Headings and inputs on one line come in the order they are written.
      const marks: { at: number; run: () => void }[] = [];
      for (const m of line.matchAll(HEADING)) {
        const brace = (m.index ?? 0) + m[0].length;
        const read = group(line, brace);
        if (!read) continue;
        const level = m[1] === "section" ? 1 : m[1] === "subsection" ? 2 : 3;
        marks.push({ at: m.index ?? 0, run: () => entries.push({ level, title: plainTitle(read[0]) || "Untitled", path, line: index + 1 }) });
      }
      if (frames) {
        for (const m of line.matchAll(FRAME)) {
          const read = group(line, (m.index ?? 0) + m[0].length);
          const title = read && plainTitle(read[0]);
          if (title) marks.push({ at: m.index ?? 0, run: () => entries.push({ level: 2, title, path, line: index + 1 }) });
        }
      }
      for (const m of line.matchAll(INPUT)) {
        const [target] = inputsOf(m[0], folder);
        if (target) marks.push({ at: m.index ?? 0, run: () => walk(target) });
      }
      marks.sort((a, b) => a.at - b.at).forEach((mark) => mark.run());
    });
  };
  walk(mainPath);
  return entries;
}

/** What to keep of a selection to comment on: the words, a little before and after
 *  them without white space, how far in they start counted the same way, and the
 *  line they start on. Others read the words around them, so with `saved`, the saved
 *  text under the person's unsaved draft, those come from the saved text only: for a
 *  selection in a part the draft changed, there are none. */
export function commentAnchor(text: string, from: number, to: number, saved: string = text) {
  const before = compact(text.slice(0, from));
  const quote = text.slice(from, to).trim().slice(0, MAX_QUOTE);
  let prefix = before.slice(-SIDE);
  let suffix = compact(text.slice(to)).slice(0, SIDE);
  if (saved !== text) {
    // Each side is kept only where the saved text has it next to the same words.
    const flat = compact(saved);
    const words = compact(quote);
    if (!flat.includes(prefix + words)) prefix = "";
    if (!flat.includes(words + suffix)) suffix = "";
  }
  return { quote, prefix, suffix, position: before.length, line: text.slice(0, from).split("\n").length };
}

/** A text without its white space, with the place in the text of each character
 *  left, so the words of every comment on it are found from one pass. */
export interface FlatText {
  flat: string;
  where: number[];
}
export function flatten(text: string): FlatText {
  const where: number[] = [];
  const kept: string[] = [];
  for (let i = 0; i < text.length; i++) {
    if (!/\s/.test(text[i]!)) {
      kept.push(text[i]!);
      where.push(i);
    }
  }
  return { flat: kept.join(""), where };
}

/** Where a comment's words are in `text` now, as [from, to), or null when they are
 *  gone. Replies and comments without words have no place of their own. */
export function placeComment(text: string, comment: Pick<Comment, "quote" | "prefix" | "suffix" | "position">, index: FlatText = flatten(text)): [number, number] | null {
  const words = compact(comment.quote);
  if (!words) return null;
  const at = locate(index.flat, { statement: comment.quote, prefix: comment.prefix, suffix: comment.suffix, position: comment.position });
  if (at < 0) return null;
  return [index.where[at]!, index.where[at + words.length - 1]! + 1];
}

/** The line a position in `text` is on, from 1. */
export const lineOf = (text: string, at: number) => text.slice(0, at).split("\n").length;

export interface Thread {
  first: Comment;
  replies: Comment[];
  /** Where its words are in the file now; null when they have changed. */
  range: [number, number] | null;
  /** The line they are on now. */
  line: number | null;
}

/** A file's comment threads: placed ones in the order of the text, then those whose
 *  words have changed. The text is read once for all of them. */
export function threadsOf(comments: Comment[], path: string, text: string): { placed: Thread[]; changed: Thread[] } {
  const firsts = comments.filter((c) => !c.parentId && c.path === path);
  if (!firsts.length) return { placed: [], changed: [] };
  const replies = new Map<string, Comment[]>();
  for (const c of comments) {
    if (!c.parentId) continue;
    const list = replies.get(c.parentId);
    if (list) list.push(c);
    else replies.set(c.parentId, [c]);
  }
  const index = flatten(text);
  // Where each line starts, for the line a comment's words are on.
  const starts = [0];
  for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) starts.push(i + 1);
  const lineAt = (at: number) => {
    let low = 0;
    let high = starts.length - 1;
    while (low < high) {
      const mid = (low + high + 1) >> 1;
      if (starts[mid]! <= at) low = mid;
      else high = mid - 1;
    }
    return low + 1;
  };
  const threads = firsts.map((first) => {
    const range = placeComment(text, first, index);
    return { first, replies: replies.get(first.id) || [], range, line: range ? lineAt(range[0]) : null };
  });
  return {
    placed: threads.filter((t) => t.range).sort((a, b) => a.range![0] - b.range![0]),
    changed: threads.filter((t) => !t.range),
  };
}

/** How long ago, to the second while it is recent: "12 s ago". */
export function since(value: string | null | undefined, now = Date.now()): string {
  if (!value) return "";
  const secs = Math.max(0, Math.round((now - new Date(value).getTime()) / 1000));
  return secs < 60 ? `${secs} s ago` : ago(value, now);
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** The build's line in the status strip: "Built 12 s ago · 8 pages · no errors". */
export function buildLine(build: Build | null | undefined, now = Date.now(), runningOther?: string | null): string {
  if (!build) return "Not built yet";
  if (build.status === "running") return "Building…";
  if (build.status === "waiting" || build.waiting)
    return runningOther ? `Waiting for “${runningOther}” to finish building` : "Waiting to build";
  const errors = build.problems.filter((p) => p.severity === "error").length;
  const warnings = build.problems.length - errors;
  if (build.status === "failed") {
    const parts = ["Build failed"];
    if (errors) parts.push(plural(errors, "error"));
    else if (build.error) parts.push(build.error);
    return parts.join(" · ");
  }
  const parts = [`Built ${since(build.finishedAt, now)}`];
  if (build.pages != null) parts.push(plural(build.pages, "page"));
  parts.push(errors ? plural(errors, "error") : "no errors");
  if (warnings) parts.push(plural(warnings, "warning"));
  return parts.join(" · ");
}

/** "Maria has unsaved changes here", from others' drafts of the file. */
/** Who gets the PDF a build makes, said before Build is pressed: with the person's
 * unsaved changes in it, only they see it; a build of main is everyone's in the project. */
export function buildAudience(drafts: number): string {
  return drafts
    ? "Build includes your unsaved changes, so only you get the PDF."
    : "Build uses the saved paper, so everyone in the project gets the PDF.";
}

export function othersHere(others: OtherDraft[], path: string): string | null {
  const names = [...new Set(others.filter((o) => o.path === path).map((o) => o.person.name))];
  if (!names.length) return null;
  if (names.length === 1) return `${names[0]} has unsaved changes here`;
  if (names.length === 2) return `${names[0]} and ${names[1]} have unsaved changes here`;
  return `${names[0]} and ${names.length - 1} others have unsaved changes here`;
}

/** The build's problems in one file, or with no file of the paper's. */
export const problemsIn = (problems: Problem[], path: string) => problems.filter((p) => p.path === path && p.line);

/** The paper's files as the file list shows them: text first, then figures, each by path. */
export function sortedFiles(files: PaperFile[], mainPath: string): PaperFile[] {
  const rank = (f: PaperFile) => (f.path === mainPath ? 0 : f.kind === "text" ? 1 : f.kind === "figure" ? 2 : 3);
  return [...files].sort((a, b) => rank(a) - rank(b) || a.path.localeCompare(b.path));
}

/** A file's name in its paper's folder. */
export const inFolder = (path: string, folder: string) => (folder && path.startsWith(`${folder}/`) ? path.slice(folder.length + 1) : path);

/** What the assistant is asked to start from, for lines selected in a file. */
export function askPrompt(path: string, fromLine: number, toLine: number, text: string): string {
  const lines = fromLine === toLine ? `line ${fromLine}` : `lines ${fromLine}–${toLine}`;
  const quoted = text.replace(/\s+$/, "").split("\n").map((l) => `> ${l}`).join("\n");
  return `In ${path}, ${lines}:\n\n${quoted}\n\n`;
}

/** A save message like the server's, for the box's placeholder. */
export function saveMessage(paths: string[], existing: Set<string>): string {
  const changed = paths.filter((p) => existing.has(p));
  const verb = changed.length ? "Update" : "Add";
  const ordered = [...paths.filter((p) => !existing.has(p)), ...changed];
  if (!ordered.length) return "Save the paper";
  if (ordered.length === 1) return `${verb} ${ordered[0]}`;
  return `${verb} ${ordered[0]} and ${plural(ordered.length - 1, "more file")}`;
}

/** Whether a text still has the marker lines a merge puts around a clash. */
export const hasMarkers = (text: string) => /^(<<<<<<< |>>>>>>> )/m.test(text);
