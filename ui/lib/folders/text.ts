// Text of a file in a person's folder: what kind of file it is, whether it holds a
// private key, keys hidden from the model, numbered windows for read, and the line
// diff an approval card shows (the server builds the same diff from its own copy).

import { bytes } from "@/lib/format";

export const KEY_MARK = "[a key was removed here]";
export const SNIFF_BYTES = 8192;
export const LINE_MAX_CHARS = 2000;
export const OUTPUT_MAX_BYTES = 32 * 1024;

export type Encoding = "utf-8" | "utf-16le" | "utf-16be" | "windows-1252";
export type Sniffed = { kind: "text"; text: string; encoding: Encoding; bom: boolean; eol: "\n" | "\r\n" } | { kind: "binary"; sentence: string };

const startsWith = (data: Uint8Array, magic: number[], at = 0) => magic.every((b, i) => data[at + i] === b);

const MAGIC: { magic: number[]; at?: number; also?: { magic: number[]; at: number }; kind: string; picture: boolean }[] = [
  { magic: [0x89, 0x50, 0x4e, 0x47], kind: "PNG picture", picture: true },
  { magic: [0xff, 0xd8, 0xff], kind: "JPEG picture", picture: true },
  { magic: [0x47, 0x49, 0x46, 0x38], kind: "GIF picture", picture: true },
  { magic: [0x52, 0x49, 0x46, 0x46], also: { magic: [0x57, 0x45, 0x42, 0x50], at: 8 }, kind: "WebP picture", picture: true },
  { magic: [0x25, 0x50, 0x44, 0x46], kind: "PDF", picture: false },
  { magic: [0x50, 0x4b, 0x03, 0x04], kind: "ZIP file (also Word, Excel and PowerPoint files)", picture: false },
];

// Windows-1252 differs from Latin-1 only in 0x80 to 0x9F; decoded by table, since some
// runtimes decode the label "windows-1252" as Latin-1.
const CP1252 = "\u20ac\u0081\u201a\u0192\u201e\u2026\u2020\u2021\u02c6\u2030\u0160\u2039\u0152\u008d\u017d\u008f\u0090\u2018\u2019\u201c\u201d\u2022\u2013\u2014\u02dc\u2122\u0161\u203a\u0153\u009d\u017e\u0178";

function windows1252(data: Uint8Array): string {
  let out = "";
  for (let i = 0; i < data.length; i += 8192) {
    const chunk = data.subarray(i, i + 8192);
    out += String.fromCharCode(...Array.from(chunk, (b) => (b >= 0x80 && b <= 0x9f ? CP1252.charCodeAt(b - 0x80) : b)));
  }
  return out;
}

const eolOf = (text: string): "\n" | "\r\n" => (text.includes("\r\n") ? "\r\n" : "\n");

/** Decodes a file's bytes as text, or says in one sentence why it is not read. */
export function sniff(data: Uint8Array, path: string, size: number = data.length): Sniffed {
  const notText = { kind: "binary" as const, sentence: `${path} is not a text file (${bytes(size)}); only text files are read in this version.` };
  if (startsWith(data, [0xef, 0xbb, 0xbf])) {
    try {
      const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(data.subarray(3));
      return { kind: "text", text, encoding: "utf-8", bom: true, eol: eolOf(text) };
    } catch {
      return notText;
    }
  }
  if (startsWith(data, [0xff, 0xfe]) || startsWith(data, [0xfe, 0xff])) {
    const encoding = data[0] === 0xff ? "utf-16le" : "utf-16be";
    const text = new TextDecoder(encoding, { ignoreBOM: true }).decode(data.subarray(2));
    return { kind: "text", text, encoding, bom: true, eol: eolOf(text) };
  }
  for (const m of MAGIC) {
    if (startsWith(data, m.magic) && (!m.also || startsWith(data, m.also.magic, m.also.at))) {
      return { kind: "binary", sentence: m.picture ? `${path} is a ${m.kind} (${bytes(size)}); pictures are not read in this version.` : `${path} is a ${m.kind} (${bytes(size)}); only text files are read in this version.` };
    }
  }
  if (data.subarray(0, SNIFF_BYTES).includes(0)) return notText;
  try {
    const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(data);
    return { kind: "text", text, encoding: "utf-8", bom: false, eol: eolOf(text) };
  } catch {
    const text = windows1252(data);
    return { kind: "text", text, encoding: "windows-1252", bom: false, eol: eolOf(text) };
  }
}

const KEY_MARKERS = ["PRIVATE KEY-----", "PRIVATE KEY BLOCK-----", "OPENSSH PRIVATE KEY", "PuTTY-User-Key-File-", "AGE-SECRET-KEY-1", "UFJJVkFURSBL", "BSSVZBVEUgS0VZ", "QUklWQVRFIEtF"];

function keyIn(text: string): boolean {
  if (KEY_MARKERS.some((m) => text.includes(m))) return true;
  // A JSON Web Key carries its private part in "d".
  return text.includes('"kty"') && /"d"\s*:\s*"/.test(text);
}

/**
 * Whether the text holds a private key: a PEM, OpenSSH, PuTTY or age key, "PRIVATE KEY"
 * in base64 at any alignment (also wrapped over lines), or a private JSON Web Key.
 */
export function holdsPrivateKey(text: string): boolean {
  return keyIn(text) || keyIn(text.replace(/[\r\n]/g, ""));
}

// Keys known by their own shape. One starts where no letter, digit or _ stands before it,
// or right after an escape written in the text: \n in JSON and notebooks, %3D in addresses.
const KEYS = /(?:(?<![A-Za-z0-9_])|(?<=\\[nrt]|%[0-9A-Fa-f]{2}))(?:(?:AKIA|ASIA)[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,}|sk-[A-Za-z0-9_-]{20,}|xox[abpr]-[A-Za-z0-9-]{10,}|obb_[A-Za-z0-9_-]{20,})/g;

// An AWS secret key has no shape of its own, so whatever is given to aws_secret_access_key
// counts: the text up to the closing quote, or without quotes up to a space, quote, comma or ;.
const AWS_SECRET = /(aws_secret_access_key(?:\\?["'])?\]?[ \t]*(?:=>|==|:=|:[ \t]*(?:str|string)[ \t]*=|=|:)[ \t]*)(?:(\\")((?:(?!\\")[^\r\n])+)|(\\')((?:(?!\\')[^\r\n])+)|(")((?:[^"\\\r\n]|\\.)+)|(')((?:[^'\\\r\n]|\\.)+)|([^\s"',;]+))/gi;

/** Where each key is in the text, in order, as [from, to) pairs that do not overlap. */
function keySpans(text: string): [number, number][] {
  const found: [number, number][] = [];
  for (const m of text.matchAll(KEYS)) found.push([m.index, m.index + m[0].length]);
  for (const m of text.matchAll(AWS_SECRET)) {
    const from = m.index + m[1].length + (m[2] ?? m[4] ?? m[6] ?? m[8] ?? "").length;
    found.push([from, from + (m[3] ?? m[5] ?? m[7] ?? m[9] ?? m[10]).length]);
  }
  found.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const spans: [number, number][] = [];
  for (const [from, to] of found) {
    const last = spans.at(-1);
    if (last && from < last[1]) last[1] = Math.max(last[1], to);
    else spans.push([from, to]);
  }
  return spans;
}

/** The text with API keys of common shapes replaced by KEY_MARK, and where each key was in the original. */
export function hideKeys(text: string): { text: string; spans: [number, number][] } {
  const spans = keySpans(text);
  let hidden = "";
  let at = 0;
  for (const [from, to] of spans) {
    hidden += text.slice(at, from) + KEY_MARK;
    at = to;
  }
  return { text: hidden + text.slice(at), spans };
}

/** The keys hideKeys hides in a text, in order. */
export const hiddenKeys = (text: string): string[] => keySpans(text).map(([from, to]) => text.slice(from, to));

/** The text with every "\r\n" as "\n", and where a place in it is in the original. */
export function lfView(raw: string): { text: string; rawAt: (at: number) => number } {
  // Where in the new text each line break that lost its "\r" is.
  const breaks: number[] = [];
  const text = raw.replace(/\r\n/g, (_, offset: number) => {
    breaks.push(offset - breaks.length);
    return "\n";
  });
  return { text, rawAt: (at) => at + breaks.reduce((n, b) => (b < at ? n + 1 : n), 0) };
}

/** The line ending in use at a place in a text: that of the line there, or of the one before it. */
export function eolAt(raw: string, at: number): "\n" | "\r\n" {
  const next = raw.indexOf("\n", at);
  const near = next === -1 ? raw.lastIndexOf("\n", at) : next;
  return near > 0 && raw[near - 1] === "\r" ? "\r\n" : "\n";
}

/** Lines of a text: a final "\n" adds no empty line, and a "\r" ending a line is dropped. */
export function splitLines(text: string): string[] {
  if (text === "") return [];
  const lines = text.split("\n");
  if (text.endsWith("\n")) lines.pop();
  return lines.map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
}

export type DiffLine = [" " | "-" | "+", string];
export interface LineDiff {
  added: number;
  removed: number;
  lines: DiffLine[];
}

/**
 * The lines of two texts to compare: split at "\n" with nothing dropped, so a "\r" stays
 * with its line. The empty piece after a final "\n" is left out only where both texts end
 * with one, or the other text is empty: two texts that differ always differ in a line.
 */
function diffLines(old: string, next: string): [string[], string[]] {
  const pieces = (text: string) => (text === "" ? [] : text.split("\n"));
  const a = pieces(old);
  const b = pieces(next);
  const dropOld = old.endsWith("\n") && (next === "" || next.endsWith("\n"));
  const dropNext = next.endsWith("\n") && (old === "" || old.endsWith("\n"));
  if (dropOld) a.pop();
  if (dropNext) b.pop();
  return [a, b];
}

/** Every line of both texts once: the common start, the removed lines, the added lines, the common end. */
export function lineDiff(old: string, next: string): LineDiff {
  const [a, b] = diffLines(old, next);
  let p = 0;
  while (p < a.length && p < b.length && a[p] === b[p]) p++;
  let s = 0;
  while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
  const lines: DiffLine[] = [
    ...a.slice(0, p).map((l): DiffLine => [" ", l]),
    ...a.slice(p, a.length - s).map((l): DiffLine => ["-", l]),
    ...b.slice(p, b.length - s).map((l): DiffLine => ["+", l]),
    ...a.slice(a.length - s).map((l): DiffLine => [" ", l]),
  ];
  return { added: b.length - p - s, removed: a.length - p - s, lines };
}

const encoder = new TextEncoder();

export type Numbered = { ok: true; output: string; note: string } | { ok: false; output: string };

/**
 * A window of a text with each line numbered as "12: text", as much as fits in one
 * result, ending with where to read on: the same words as the workspace's read. With
 * partial the text is only the start of its file, so its last line is not called the end.
 */
export function numbered(text: string, offset: number, limit: number, partial = false): Numbered {
  const lines = splitLines(text);
  const total = lines.length;
  if (total === 0) return { ok: true, output: "(The file is empty.)", note: "empty" };
  const first = Math.max(1, offset);
  const all = `${total} ${total === 1 ? "line" : "lines"}`;
  if (first > total) return { ok: false, output: partial ? `Only the first ${all} of the file can be read; use a smaller offset.` : `The file has only ${all}; use a smaller offset.` };
  const budget = OUTPUT_MAX_BYTES - 300;
  let out = "";
  let used = 0;
  let size = 0;
  let last = first - 1;
  for (let i = first - 1; i < total && i < first - 1 + limit; i++) {
    const chars = [...lines[i]];
    const line = chars.length > LINE_MAX_CHARS ? `${chars.slice(0, LINE_MAX_CHARS).join("")}… (line shortened)` : lines[i];
    const entry = `${i + 1}: ${line}\n`;
    const entryBytes = encoder.encode(entry).length;
    if (used + entryBytes > budget && last >= first) break;
    out += entry;
    used += entryBytes;
    size += encoder.encode(line).length + 1;
    last = i + 1;
  }
  if (last < total) out += `(Showing lines ${first}-${last} of ${total}${partial ? "+" : ""}. Use offset=${last + 1} to read on.)`;
  else out += partial ? `(Showing lines ${first}-${last} of ${total}+.)` : `(End of file, ${all}.)`;
  return { ok: true, output: out, note: `lines ${first} to ${last}, ${bytes(size)}` };
}
