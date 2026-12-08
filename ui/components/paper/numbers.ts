// Numbers tied to research runs, as the Paper tab shows and changes them. The check
// itself is the server's (api/src/paper/numbers.rs); here are the status line, the
// marks in the editor, a fix applied to the person's text, and a run's number put in
// with its marker. A marker ends the line: `% run 3: tokens_per_s` in LaTeX,
// `<!-- run 3: tokens_per_s -->` in Markdown.

import type { LineEdit, NumberFix, NumberItem, Numbers } from "./api";

export type CommentStyle = "latex" | "markdown";

export function styleOf(path: string): CommentStyle | null {
  if (/\.tex$/i.test(path)) return "latex";
  if (/\.(md|markdown)$/i.test(path)) return "markdown";
  return null;
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** The status strip's line: "12 numbers match their runs · 1 differs · 1 has a newer run". */
export function numbersLine(numbers: Numbers | undefined): string | null {
  if (!numbers?.available) return null;
  const c = numbers.counts;
  if (!c.total) return "No numbers are tied to runs yet";
  return [
    c.matches ? plural(c.matches, "number matches its run", "numbers match their runs") : "",
    c.differs ? plural(c.differs, "differs", "differ") : "",
    c.newer ? plural(c.newer, "has a newer run", "have a newer run") : "",
    c.noRun ? plural(c.noRun, "names no such run", "name no such run") : "",
    c.noValue ? plural(c.noValue, "names no such value", "name no such value") : "",
    c.unfinished ? plural(c.unfinished, "is from a run that did not finish", "are from runs that did not finish") : "",
  ]
    .filter(Boolean)
    .join(" · ");
}

/** What a marker came to, in words, for the list. */
export function outcomeText(item: NumberItem): string {
  const value = item.marker.name ? item.name : `${item.name} (the main metric)`;
  switch (item.outcome) {
    case "matches":
      return `Matches run ${item.marker.run}: ${item.name} ${item.printed}`;
    case "differs":
      return item.number
        ? `Run ${item.marker.run} printed ${item.name} ${item.printed}; the nearest number here is ${item.number.written}${item.number.relative != null ? `, ${percentOff(item.number.relative)} off` : ""}`
        : `Run ${item.marker.run} printed ${item.name} ${item.printed}; there is no number on this line`;
    case "no-run":
      return `There is no run ${item.marker.run}`;
    case "no-value":
      return `Run ${item.marker.run} printed no ${value}`;
    case "unfinished":
      return item.status === "running" ? `Run ${item.marker.run} is still running` : `Run ${item.marker.run} did not finish: it ${item.status === "failed" ? "failed" : `was ${item.status}`}`;
  }
}

function percentOff(relative: number): string {
  const p = relative * 100;
  return p >= 10 ? `${Math.round(p)}%` : p >= 1 ? `${p.toFixed(1)}%` : `${p.toFixed(2)}%`;
}

/** Whether an item needs the person: anything but a match without a newer run. */
export const needsLook = (item: NumberItem) => item.outcome !== "matches" || !!item.newer;

/** Lines of `path` with markers, as the editor marks them: one mark a line, quiet for
 *  lines whose numbers all match and hold, otherwise asking to be looked at. */
export function numberMarks(items: NumberItem[], path: string): { line: number; look: boolean; title: string }[] {
  const byLine = new Map<number, NumberItem[]>();
  for (const item of items) if (item.path === path) byLine.set(item.line, [...(byLine.get(item.line) || []), item]);
  return [...byLine].map(([line, list]) => ({
    line,
    look: list.some(needsLook),
    title: list.map((i) => outcomeText(i) + (i.newer ? `. Run ${i.newer.run} is newer: ${i.name} ${i.newer.printed}` : "")).join("\n"),
  }));
}

/** `line` with `edits` made, each counted on the line as it was. */
export function applyEdits(line: string, edits: LineEdit[]): string {
  let out = line;
  for (const e of [...edits].sort((a, b) => b.from - a.from)) out = out.slice(0, e.from) + e.text + out.slice(e.to);
  return out;
}

/** The text with a fix made on the item's line; null when that line has changed since
 *  the check read it. */
export function applyFix(text: string, item: NumberItem, fix: NumberFix): string | null {
  const lines = text.split("\n");
  const at = item.line - 1;
  if (lines[at] !== item.lineText) return null;
  lines[at] = applyEdits(lines[at]!, fix.edits);
  return lines.join("\n");
}

const MARKER = String.raw`\s*run\s*#?\s*\d{1,9}\s*(?::\s*[A-Za-z_][A-Za-z0-9_.]{0,63}\s*)?`;
const MARKER_LIST = new RegExp(`^${MARKER}(?:;${MARKER})*$`, "i");

/** Where a LaTeX line's comment starts: the first % not escaped. */
function latexComment(line: string): number {
  for (let i = 0; i < line.length; i++) {
    if (line[i] === "\\") i++;
    else if (line[i] === "%") return i;
  }
  return -1;
}

/** Where a line's own text ends, and whether what follows is a list of markers (so a
 *  new one is added to it) or a comment of another kind (so none can follow). */
export function lineEnd(line: string, style: CommentStyle): { contentEnd: number; markers: boolean; otherComment: boolean } {
  if (style === "latex") {
    const at = latexComment(line);
    if (at < 0) return { contentEnd: line.length, markers: false, otherComment: false };
    const list = MARKER_LIST.test(line.slice(at).replace(/^%+/, ""));
    return { contentEnd: at, markers: list, otherComment: !list };
  }
  let end = line.trimEnd().length;
  let found = false;
  for (;;) {
    const before = line.slice(0, end);
    const m = /<!--((?:(?!<!--)[\s\S])*?)-->\s*$/.exec(before);
    if (!m || !MARKER_LIST.test(m[1]!)) break;
    found = true;
    end = m.index;
    end = line.slice(0, end).trimEnd().length;
  }
  return { contentEnd: end, markers: found, otherComment: false };
}

/** Puts a run's value at `cursor` and its marker at the end of the cursor's line, in
 *  the file's comment style; a marker list already there gets the new one added. The
 *  value goes before the line's comment when the cursor is in it. Returns the text and
 *  where the cursor goes (after the value), or why it cannot. */
export function insertRunNumber(text: string, cursor: number, style: CommentStyle, run: number, name: string, value: string): { text: string; cursor: number } | { error: string } {
  const lineStart = text.lastIndexOf("\n", cursor - 1) + 1;
  const next = text.indexOf("\n", cursor);
  const lineEndAt = next < 0 ? text.length : next;
  const line = text.slice(lineStart, lineEndAt);
  const end = lineEnd(line, style);
  if (end.otherComment) return { error: "This line ends with a comment of its own, and a run's marker has to end the line. Put the number on another line." };
  const at = Math.min(cursor - lineStart, end.contentEnd);
  const before = line.slice(0, at);
  const after = line.slice(at);
  const pad = before && !/[\s(\[{$~]$/.test(before) ? " " : "";
  // Not up against the comment that follows: "4920%" would read as a percentage.
  const space = /^[%<]/.test(after) ? " " : "";
  const withValue = before + pad + value + space + after;
  const marker = `run ${run}: ${name}`;
  let full: string;
  if (end.markers) {
    if (style === "latex") full = `${withValue.trimEnd()}; ${marker}`;
    else full = withValue.trimEnd().replace(/\s*-->$/, `; ${marker} -->`);
  } else {
    const body = withValue.trimEnd();
    full = style === "latex" ? `${body} % ${marker}` : `${body} <!-- ${marker} -->`;
  }
  return { text: text.slice(0, lineStart) + full + text.slice(lineEndAt), cursor: lineStart + at + pad.length + value.length };
}
