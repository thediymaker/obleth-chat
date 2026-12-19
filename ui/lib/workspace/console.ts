// The preview's console: what the app in the chat's preview frame logs, as the
// preview's own console script posts it to this page (api/src/sandbox/console.js).
// The Console tab shows it, and it goes on to Chat so the model can read it with
// check_preview. Only the chat's own preview frame is listened to.

export const CONSOLE_LEVELS = ["error", "warning", "info", "log", "debug"] as const;
export type ConsoleLevel = (typeof CONSOLE_LEVELS)[number];

export interface ConsoleEntry {
  level: ConsoleLevel;
  text: string;
  /** When the page logged it, in milliseconds since the epoch. */
  at: number;
}

export type ConsoleLine = { kind: "entry"; id: number; level: ConsoleLevel; text: string; at: number; count: number } | { kind: "page"; id: number; at: number };

/** Lines the tab keeps; the oldest go first. */
export const CONSOLE_LINES = 1000;
/** Characters per entry, as the preview's script clips them too. */
const CLIP = 2000;
/** Entries one message may carry: a page load sends at most 300, then says it dropped more. */
const PER_MESSAGE = 310;
/** How long new entries wait before they go to Chat, so a busy page sends about once a second. */
export const SEND_AFTER_MS = 1000;
/** Bytes of entries one request to Chat carries at most. */
const SEND_BYTES = 96 * 1024;

/**
 * The page id and entries of a console message, when `event` is one and came from
 * the chat's own preview frame: its origin is the preview's and its sender is the
 * frame's window. Anything else, or anything malformed, is null.
 */
export function consoleMessage(event: MessageEvent, origin: string, frame: Window | null | undefined): { page: string; entries: ConsoleEntry[] } | null {
  if (!origin || !frame || event.origin !== origin || event.source !== frame) return null;
  const data = event.data as { source?: unknown; type?: unknown; page?: unknown; entries?: unknown } | null;
  if (!data || typeof data !== "object" || data.source !== "obleth-preview" || data.type !== "console") return null;
  if (typeof data.page !== "string" || !/^[A-Za-z0-9_-]{1,64}$/.test(data.page)) return null;
  if (!Array.isArray(data.entries) || data.entries.length > PER_MESSAGE) return null;
  const entries: ConsoleEntry[] = [];
  for (const raw of data.entries as unknown[]) {
    const e = raw as { level?: unknown; text?: unknown; at?: unknown } | null;
    if (!e || typeof e !== "object" || typeof e.text !== "string" || !CONSOLE_LEVELS.includes(e.level as ConsoleLevel)) continue;
    const text = e.text.length > CLIP ? `${e.text.slice(0, CLIP - 1)}…` : e.text;
    const at = typeof e.at === "number" && Number.isFinite(e.at) && e.at > 0 ? e.at : Date.now();
    entries.push({ level: e.level as ConsoleLevel, text, at });
  }
  return entries.length ? { page: data.page, entries } : null;
}

interface Sync {
  /** Sends a page's new entries to Chat. */
  send: (page: string, entries: ConsoleEntry[]) => Promise<unknown>;
  /** Empties what Chat keeps. */
  clear: () => Promise<unknown>;
  /** For tests: setTimeout. */
  later?: (run: () => void, ms: number) => unknown;
  cancel?: (timer: unknown) => void;
}

/** One chat's preview console, with its own subscribers so a busy page redraws only the tab. */
export class PreviewConsole {
  lines: ConsoleLine[] = [];
  /** Errors among the kept lines, repeats counted. */
  errors = 0;
  private page = "";
  private next = 0;
  private version = 0;
  private listeners = new Set<() => void>();
  private unsent: { page: string; entries: ConsoleEntry[] }[] = [];
  private timer: unknown = null;

  constructor(private sync: Sync) {}

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  getVersion = () => this.version;

  private changed() {
    this.version++;
    this.listeners.forEach((l) => l());
  }

  /** Adds a page's entries: a new page load starts with a marker, and a line the same as the one before only counts up. */
  add(page: string, entries: ConsoleEntry[]) {
    if (!entries.length) return;
    if (page !== this.page) {
      if (this.lines.length || this.page) this.lines.push({ kind: "page", id: this.next++, at: entries[0]!.at });
      this.page = page;
    }
    for (const entry of entries) {
      const last = this.lines[this.lines.length - 1];
      if (last?.kind === "entry" && last.level === entry.level && last.text === entry.text) {
        last.count++;
        last.at = entry.at;
      } else this.lines.push({ kind: "entry", id: this.next++, level: entry.level, text: entry.text, at: entry.at, count: 1 });
      if (entry.level === "error") this.errors++;
    }
    if (this.lines.length > CONSOLE_LINES) {
      for (const gone of this.lines.splice(0, this.lines.length - CONSOLE_LINES)) if (gone.kind === "entry" && gone.level === "error") this.errors -= gone.count;
    }
    const waiting = this.unsent[this.unsent.length - 1];
    if (waiting?.page === page) waiting.entries.push(...entries);
    else this.unsent.push({ page, entries: [...entries] });
    // Sent a second after the first unsent entry, not after the last: a page that
    // never stops logging is still sent.
    if (this.timer == null) this.timer = (this.sync.later ?? setTimeout)(() => this.flush(), SEND_AFTER_MS);
    this.changed();
  }

  /**
   * Sends what is waiting, a page at a time, in requests of at most 300 entries and
   * about 96 KB, under the 128 KiB Chat accepts in one request.
   */
  flush() {
    this.timer = null;
    const unsent = this.unsent;
    this.unsent = [];
    // Chat may refuse a flood for a while; the tab keeps everything regardless.
    const send = (page: string, batch: ConsoleEntry[]) => void this.sync.send(page, batch).catch(() => {});
    for (const { page, entries } of unsent) {
      let batch: ConsoleEntry[] = [];
      let size = 0;
      for (const entry of entries) {
        // As JSON, so escaped characters count at their sent size.
        const cost = JSON.stringify(entry.text).length + 48;
        if (batch.length && (batch.length >= 300 || size + cost > SEND_BYTES)) {
          send(page, batch);
          batch = [];
          size = 0;
        }
        batch.push(entry);
        size += cost;
      }
      if (batch.length) send(page, batch);
    }
  }

  /** The Clear button: empties the tab and what Chat keeps. */
  clear() {
    if (this.timer != null) (this.sync.cancel ?? ((t) => clearTimeout(t as ReturnType<typeof setTimeout>)))(this.timer);
    this.timer = null;
    this.unsent = [];
    this.lines = [];
    this.errors = 0;
    void this.sync.clear().catch(() => {});
    this.changed();
  }
}
