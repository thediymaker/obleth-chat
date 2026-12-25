"use client";

// A change to a file in a folder on the person's computer, as it waits for their
// Allow: the verb and the path, and every line it removes and adds, in full. Text from
// the folder or the model never reaches the page as it is: tabs, spaces at the end of a
// line, carriage returns and invisible characters (bidi controls among them) are drawn
// as marks, so what shows is what would be written, in that order.

import { Pill } from "@/components/manage/kit";
import rules from "@/lib/folders/rules.json";
import { changeOf, type ChangeItem } from "@/lib/chat/turn";
import type { ActivityEntry } from "@/lib/chat/types";
import { bytes } from "@/lib/format";
import { cn } from "@/lib/utils";

/** What someone reading a shared chat sees in place of a card only its owner can answer. */
export const OWNER_ANSWERS = "Waiting for the answer of the chat's owner.";
/** The one sentence a folder card shows when its change came in a shape it cannot show. */
export const CANNOT_SHOW = "This change cannot be shown, so it cannot be allowed.";

const within = (ranges: number[][], cp: number) => ranges.some(([from, to]) => cp >= from && cp <= to);
const codePoint = (cp: number) => cp.toString(16).toUpperCase().padStart(4, "0");

type Piece = { text: string; mark?: "muted" | "amber" };

/** The text as plain pieces and marks: what visibleText draws, and its words for labels. */
function pieces(text: string): Piece[] {
  const out: Piece[] = [];
  const plain = (t: string) => {
    const last = out.at(-1);
    if (last && !last.mark) last.text += t;
    else out.push({ text: t });
  };
  for (const line of text.toWellFormed().split("\n").map((l, i, all) => (i < all.length - 1 ? `${l}\n` : l))) {
    const body = line.endsWith("\n") ? line.slice(0, -1) : line;
    // Spaces at the end of a line are drawn, so a change that only adds them still shows.
    const end = body.length - (body.match(/ +$/)?.[0].length ?? 0);
    for (const ch of body.slice(0, end)) {
      const cp = ch.codePointAt(0)!;
      if (ch === "\t") {
        out.push({ text: "⇥", mark: "muted" });
        plain("\t");
      } else if (ch === "\r") out.push({ text: "⟨CR⟩", mark: "muted" });
      else if (within(rules.invisible, cp) || within(rules.oddSpaces, cp)) out.push({ text: `⟨U+${codePoint(cp)}⟩`, mark: "amber" });
      else plain(ch);
    }
    if (end < body.length) out.push({ text: "·".repeat(body.length - end), mark: "muted" });
    if (line.endsWith("\n")) plain("\n");
  }
  return out;
}

/** The text with its marks as words, for an aria-label or a title. */
export function visibleString(text: string): string {
  return pieces(text)
    .map((p) => p.text)
    .join("");
}

/** Text from a folder or the model, drawn with muted marks for tabs (⇥), spaces at the end
 *  of a line (·) and carriage returns (⟨CR⟩), and amber ⟨U+XXXX⟩ for invisible and odd
 *  space characters. The characters themselves never reach the page. */
export function visibleText(text: string): React.ReactNode {
  return pieces(text).map((p, i) =>
    p.mark ? (
      <span key={i} data-mark={p.mark} className={p.mark === "amber" ? "text-amber" : "text-faint"}>
        {p.text}
      </span>
    ) : (
      p.text
    ),
  );
}

/** The change a folder step waits on, and whether any part of it cannot be shown. */
export function folderChangeOf(s: ActivityEntry): { items: ChangeItem[]; malformed: boolean } {
  const items = changeOf(s)?.items ?? [];
  return { items, malformed: !items.length || items.some((i) => i.malformed) };
}

/** "Allow for this chat" on a folder covers every later change of that kind there, so its title says so. */
const FOR_CHAT: Record<string, (connection: string) => string> = {
  edit: (c) => `Edit files in ${c} without asking for the rest of this chat`,
  write: (c) => `Create or replace files in ${c} without asking for the rest of this chat`,
  move: (c) => `Move files in ${c} without asking for the rest of this chat`,
  delete: (c) => `Delete files in ${c} without asking for the rest of this chat`,
};
/** The title of "Allow for this chat" on a folder change; empty for any other step. */
export function folderForChat(s: ActivityEntry): string {
  const title = s.service === "folder" ? FOR_CHAT[String(s.action || "")] : undefined;
  return title ? title(String(s.connection || "")) : "";
}

const LINE_TONE: Record<string, string> = { "-": "bg-destructive/10", "+": "bg-success/10", " ": "text-muted-foreground" };
const LINE_SAID: Record<string, string> = { "-": "removed: ", "+": "added: " };

/** Every line of a change: removed on red, added on green, the lines around it muted. */
export function FolderDiff({ path, lines }: { path: string; lines: [" " | "-" | "+", string][] }) {
  return (
    <div role="table" aria-label={`Changes to ${visibleString(path)}`} className="max-h-96 overflow-auto rounded-md border bg-code font-mono text-[12px] leading-relaxed">
      {lines.map(([sign, text], i) => (
        <div role="row" key={i} className={cn("flex", LINE_TONE[sign])}>
          <span role="cell" aria-hidden="true" className="w-5 shrink-0 text-center text-muted-foreground select-none">
            {sign}
          </span>
          <span role="cell" dir="ltr" className="min-w-0 flex-1 pr-2 break-all whitespace-pre-wrap [unicode-bidi:isolate]">
            {LINE_SAID[sign] && <span className="sr-only">{LINE_SAID[sign]}</span>}
            {visibleText(text)}
          </span>
        </div>
      ))}
    </div>
  );
}

function Item({ c }: { c: ChangeItem }) {
  const writes = c.verb === "Create" || c.verb === "Replace";
  return (
    <div className="grid min-w-0 gap-1.5 rounded-md border bg-card px-2.5 py-2">
      <div className="flex min-w-0 flex-wrap items-center gap-2 text-md">
        <Pill tone={c.verb === "Delete" ? "danger" : ""}>{c.verb}</Pill>
        <span dir="ltr" className="min-w-0 font-mono text-[12px] break-all [unicode-bidi:isolate]">
          {visibleText(c.what)}
        </span>
        {c.verb === "Edit" && c.diff && (
          <span className="text-sm">
            <span className="text-success">+{c.diff.added}</span> <span className="text-destructive-foreground">−{c.diff.removed}</span>
          </span>
        )}
        {writes && c.diff && (
          <span className="text-sm">
            <span className="text-success">+{c.diff.added}</span> <span className="text-muted-foreground">{bytes(c.bytes)}</span>
          </span>
        )}
      </div>
      {c.facts.map(([k, v], i) => (
        <p key={i} className="text-sm">
          <span className="text-muted-foreground">{k}</span> ·{" "}
          <span dir="ltr" className={cn("break-all [unicode-bidi:isolate]", c.verb === "Move" && "font-mono text-[12px]")}>
            {visibleText(v)}
          </span>
        </p>
      ))}
      {c.diff && <FolderDiff path={c.what} lines={c.diff.lines} />}
    </div>
  );
}

/** What a folder change does, in full, for the Allow card and the waiting step. */
/** Why a step of another tool asks in a chat that is in Auto mode (the server marks it `afterFolder`). */
export const AFTER_FOLDER = "Auto mode does not cover this: the chat has read from a folder on your computer.";

export function FolderChange({ s, compact = false }: { s: ActivityEntry; compact?: boolean }) {
  const { items, malformed } = folderChangeOf(s);
  if (malformed) return <p className={cn("text-sm text-destructive-foreground", compact && "mt-1.5")}>{CANNOT_SHOW}</p>;
  return (
    <div className={cn("grid gap-2", compact && "mt-1.5")}>
      {items.map((c, i) => (
        <Item key={i} c={c} />
      ))}
    </div>
  );
}
