// The Build view's two tools over the preview. Versions: every checkpoint the chat
// made, oldest first, so the person can step the project back and forth. Point and
// say: the element the person clicked in the preview, checked and put into words
// for the message box, with its selector added for the model only.

import type { Message } from "./types";

export interface Version {
  sha: string;
  /** "Checkpoint 3", or "Starter page". */
  label: string;
  /** "2 files changed, 14 insertions(+)", or "". */
  stat: string;
  /** When the reply that made it was written. */
  at: string;
}

/**
 * Every checkpoint in the chat, oldest first, once each, numbered across the chat. Each
 * reply names its own from "Checkpoint 1", so those names are not used. One saved while
 * the project's page was still the starter's is the "Starter page".
 */
export function versionsOf(messages: Message[] | undefined): Version[] {
  const seen = new Set<string>();
  const out: Version[] = [];
  let counted = 0;
  for (const m of messages || []) {
    if (m.role !== "assistant") continue;
    for (const e of m.activity || []) {
      const sha = typeof e.sha === "string" ? e.sha : "";
      if ((e.kind || e.type) !== "checkpoint" || !/^[0-9a-f]{7,64}$/.test(sha) || seen.has(sha)) continue;
      seen.add(sha);
      // Saved while the page was still the empty starter: named so, and not counted.
      const label = e.starter === true ? "Starter page" : `Checkpoint ${++counted}`;
      out.push({ sha, label, stat: String(e.stat || ""), at: m.createdAt || "" });
    }
  }
  return out;
}

/** Each checkpoint's name in the chat, by its id, for the places that show one reply's. */
export const versionLabels = (messages: Message[] | undefined) => new Map(versionsOf(messages).map((v) => [v.sha, v.label]));

/** Which version the project is at: the one restored to, or the newest. -1 with none. */
export const versionAt = (versions: Version[], restored: string) => {
  const at = restored ? versions.findIndex((v) => v.sha === restored) : -1;
  return at >= 0 ? at : versions.length - 1;
};

export interface Picked {
  tag: string;
  selector: string;
  text: string;
  path: string;
  width: number;
  height: number;
}

const clip = (value: unknown, most: number) => {
  const text = typeof value === "string" ? value.replace(/[\u0000-\u001f\u007f`]+/g, " ").replace(/\s+/g, " ").trim() : "";
  return text.length > most ? `${text.slice(0, most - 1)}…` : text;
};

/**
 * The element a preview says was clicked, as far as it can be trusted: the preview is
 * the person's own app, but what it sends is still only text, clipped, with nothing
 * that could break out of the code spans it is quoted in.
 */
export function pickedElement(data: unknown): Picked | null {
  const el = (data as { element?: Record<string, unknown> } | null)?.element;
  if (!el || typeof el !== "object") return null;
  const tag = clip(el.tag, 24).toLowerCase();
  const selector = clip(el.selector, 300);
  if (!/^[a-z][a-z0-9-]*$/.test(tag) || !selector) return null;
  const size = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? Math.max(0, Math.min(100_000, Math.round(value))) : 0);
  return { tag, selector, text: clip(el.text, 140), path: clip(el.path, 200), width: size(el.width), height: size(el.height) };
}

/** Element kinds in words; any other tag is named as itself. */
const KINDS: Record<string, string> = {
  a: "link",
  button: "button",
  img: "image",
  svg: "drawing",
  canvas: "canvas",
  input: "field",
  textarea: "text box",
  select: "menu",
  label: "label",
  h1: "heading",
  h2: "heading",
  h3: "heading",
  h4: "heading",
  h5: "heading",
  h6: "heading",
  p: "paragraph",
  li: "list item",
  ul: "list",
  ol: "list",
  table: "table",
  tr: "table row",
  td: "table cell",
  th: "table heading",
  nav: "navigation",
  header: "header",
  footer: "footer",
  form: "form",
  video: "video",
};

/** The element as a person would name it: the “Download CSV” button. */
const named = (el: Picked) => `the ${el.text ? `“${el.text}” ` : ""}${KINDS[el.tag] || `\`${el.tag}\` element`}`;

/** What goes into the message box: the element in words, then room for what to do with it. */
export function pickedText(el: Picked): string {
  const where = el.path && el.path !== "/" ? ` on \`${el.path}\`` : "";
  return `In the preview${where}, ${named(el)}: `;
}

const CONTEXT = "[Pointed at in the preview: ";

/**
 * The message as the model gets it: with each element still named in it, a last line
 * with its selector, so the model can find it in the code. The transcript leaves those
 * lines out (`withoutContext`).
 */
export function withContext(text: string, picked: Picked[]): string {
  const lines = picked.filter((el) => text.includes(named(el))).map((el) => `${CONTEXT}${named(el)}, \`${el.selector}\`]`);
  return lines.length ? `${text}\n\n${[...new Set(lines)].join("\n")}` : text;
}

/** A message without the selector lines `withContext` added at its end. */
export function withoutContext(text: string): string {
  const at = text.search(/\n\n\[Pointed at in the preview: [^\n]*\](?:\n\[Pointed at in the preview: [^\n]*\])*$/);
  return at >= 0 ? text.slice(0, at) : text;
}

/** The message box after a pick: the element first, then whatever was already typed. */
export const withPicked = (draft: string, el: Picked) => {
  const said = draft.trim();
  return said ? `${pickedText(el)}${said}` : pickedText(el);
};
