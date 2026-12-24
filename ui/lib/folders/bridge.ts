// Folders on the person's computer, reached through this browser tab. A folder
// connection's tool calls are filed by the server as rows of device_calls, bound to
// the browser session that sent the message; a tab of that session that has the
// folder open claims a call, carries out exactly the call the claim returns, and
// posts the result, which the server waits for. Pages and cards read the bridge's
// state through the chat store (store.folders).

import type { StreamEvent } from "@/lib/api";
import type { ActivityEntry } from "@/lib/chat/types";
import { indexedDbStore, type HandleStore, type StoredFolder } from "./handles";
import { refuseRoot } from "./names";
import { createRunner, type Runner } from "./runner";
import { support as browserSupport, UNSUPPORTED, type Support } from "./support";
import { CHANGE_TOOLS, PermissionLost } from "./tools";
import type { FolderConnection, FolderMode, Outcome } from "./types";

export type { FolderConnection, FolderMode, FolderRequest, Outcome } from "./types";
export type { Support } from "./support";

/** A call that waits for its folder to be opened in this tab. */
export interface Waiting {
  chatId: string;
  generationId: string;
  callId: string;
  connectionId: string;
  /** The connection's name. */
  connection: string;
  tool: string;
  /** When it started waiting, by the bridge's clock. */
  since: number;
}

/** A folder-request card's answer: being added, added, or Not now. */
export type Offer = "busy" | "done" | "dismissed";

export const WAIT_SHOW_MS = 1500;
export const KNOWN_REFRESH_MS = 5_000;
export const PENDING_REFRESH_MS = 2_000;
/** How often a chat's calls are looked at again while another tab holds one of them. */
export const ELSEWHERE_REFRESH_MS = 5_000;
/** The longest wait between looks while the server cannot be reached. */
const MAX_REFRESH_MS = 30_000;
export { CALL_TIME_MS } from "./runner";
/** A result posted for a call stays under this many bytes of JSON; the server takes 128 KB. */
export const RESULT_MAX_BYTES = 100_000;
const RETRY_MS = [1000, 3000, 9000];
const RELEASE_RETRY_MS = [1000, 3000];
/** A record saved this recently is kept even by a list of connections that predates it. */
const FRESH_RECORD_MS = 60_000;
const CHANNEL = "obleth-chat-folders";

export interface FoldersContext {
  api: { request: (path: string, options?: any) => Promise<any> };
  /** Folders are offered on this server (capabilities.features.folders). */
  enabled: () => boolean;
  changed: () => void;
  store?: HandleStore;
  runner?: Runner;
  /** The browser's folder picker; window.showDirectoryPicker by default, looked up at call time. */
  pickFolder?: (mode: "read" | "readwrite") => Promise<FileSystemDirectoryHandle>;
  support?: () => Support;
  /** The channel to the other tabs of this browser; a BroadcastChannel by default. */
  channel?: () => BroadcastChannel | null;
  now?: () => number;
}

export interface FoldersBridge {
  support(): Support;
  enabled(): boolean;
  /** The signed-in person: records of other people on this browser are deleted. */
  setUser(userId: string | null): Promise<void>;
  /** Folder connections as /api/connections lists them (the full list): loads their stored handles into memory, deletes records of removed ones. */
  known(connections: FolderConnection[]): Promise<void>;
  isOpen(connectionId: string): boolean;
  /** Asks the person for a folder to add; call it straight from a click. */
  pick(): Promise<FileSystemDirectoryHandle>;
  /** A folder just added: opened here, kept for later visits, and its waiting calls run. */
  adopt(connection: FolderConnection, handle: FileSystemDirectoryHandle): Promise<void>;
  /** Opens the folder in this tab; call it straight from a click. */
  open(connection: FolderConnection): Promise<void>;
  /** Asks the browser for write access to an open folder; call it straight from a click. */
  allowChanges(connection: FolderConnection): Promise<void>;
  /** Closes the folder in every tab of this browser. */
  close(connectionId: string): void;
  /** A removed folder: closed and forgotten in every tab. */
  forget(connectionId: string): Promise<void>;
  /** Sign-out: every folder closed and forgotten in every tab. */
  forgetAll(): Promise<void>;
  observe(event: StreamEvent, chatId: string): void;
  sync(chatId: string, activity: ActivityEntry[]): void;
  waiting(generationId: string, callId: string): Waiting | undefined;
  offer(key: string): Offer | undefined;
  setOffer(key: string, value: Offer | null): void;
  subscribe(listener: () => void): () => void;
  /** Forgets everything held in memory; the stored records stay. */
  reset(): void;
  /** Listens to the other tabs and to the page being shown: done once on creation, and again after dispose. */
  start(): void;
  /** Forgets everything held in memory and stops listening. */
  dispose(): void;
}

/** A call as GET …/device-calls lists it. */
interface PendingCall {
  generationId: string;
  callId: string;
  connectionId: string;
  kind?: string;
  tool?: string;
  claimedAt?: string | null;
  claimedLive?: boolean;
  here?: boolean;
}

type Claim = { kind: "ok"; tool: string; arguments: Record<string, any>; connectionId: string } | { kind: "taken" } | { kind: "failed" };

type Message = { type: "close"; userId: string | null; connectionId: string } | { type: "forget"; userId: string | null; connectionId: string } | { type: "forgetAll" };

const calls = (chatId: string) => `/api/conversations/${encodeURIComponent(chatId)}/device-calls`;
const callPath = (chatId: string, callId: string) => `${calls(chatId)}/${encodeURIComponent(callId)}`;
const keyOf = (chatId: string, generationId: string, callId: string) => `${chatId}:${generationId}/${callId}`;
const isChange = (tool: string | undefined) => (CHANGE_TOOLS as readonly string[]).includes(tool ?? "");
const permissionFor = (mode: FolderMode) => (mode === "change" ? "readwrite" : "read");
const errorName = (error: unknown) => {
  const name = (error as { name?: unknown })?.name;
  return typeof name === "string" && /^[A-Za-z]{1,60}$/.test(name) ? name : "Error";
};
const statusOf = (error: unknown) => (error as { status?: unknown })?.status;

/** 16 random bytes as base64url: this tab's own id for claims, made once and never stored. */
function newTab(): string {
  const raw = crypto.getRandomValues(new Uint8Array(16));
  return btoa(String.fromCharCode(...raw)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function defaultPick(mode: "read" | "readwrite"): Promise<FileSystemDirectoryHandle> {
  const picker = typeof window !== "undefined" ? window.showDirectoryPicker : undefined;
  if (typeof picker !== "function") return Promise.reject(new Error(UNSUPPORTED.missing));
  return picker.call(window, { id: "obleth-chat-folders", mode });
}

function defaultChannel(): BroadcastChannel | null {
  return typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel(CHANNEL);
}

const encoder = new TextEncoder();
const jsonBytes = (value: unknown) => encoder.encode(JSON.stringify(value)).length;
const CUT_NOTE = "\n(The rest was cut to fit.)";

/** The result's body, its output cut at a line end so the whole body fits RESULT_MAX_BYTES. */
export function fitted<T extends { output: string }>(body: T): T {
  if (jsonBytes(body) <= RESULT_MAX_BYTES) return body;
  const shortened = (n: number) => {
    let end = body.output.lastIndexOf("\n", n);
    if (end <= 0) {
      end = n;
      // Never split a surrogate pair.
      const code = body.output.charCodeAt(end - 1);
      if (code >= 0xd800 && code <= 0xdbff) end--;
    }
    return { ...body, output: body.output.slice(0, end) + CUT_NOTE };
  };
  let low = 0;
  let high = body.output.length;
  while (low < high) {
    const mid = Math.ceil((low + high) / 2);
    if (jsonBytes(shortened(mid)) <= RESULT_MAX_BYTES) low = mid;
    else high = mid - 1;
  }
  return shortened(low);
}

export function createFoldersBridge(ctx: FoldersContext): FoldersBridge {
  const store = ctx.store ?? indexedDbStore();
  const runner = ctx.runner ?? createRunner();
  const supportNow = () => (ctx.support ?? browserSupport)();
  const now = ctx.now ?? (() => performance.now());
  const pickFolder = ctx.pickFolder ?? defaultPick;
  const tab = newTab();
  let user: string | null = null;
  const opened = new Map<string, { handle: FileSystemDirectoryHandle; mode: FolderMode }>();
  const known = new Map<string, FolderConnection>();
  const stored = new Map<string, StoredFolder>();
  const refused = new Set<string>();
  const running = new Set<string>();
  /** Calls this tab holds the claim of. */
  const mine = new Set<string>();
  /** Calls this tab carried out: never run twice, even if the server still lists one. */
  const finished = new Set<string>();
  const waiting = new Map<string, Waiting>();
  const elsewhere = new Map<string, { claimedAt: string | null }>();
  const offers = new Map<string, Offer>();
  const listeners = new Set<() => void>();
  const refreshes = new Map<string, { busy: boolean; again: boolean; last: number }>();
  /** Folder steps seen running and not yet seen to end, by chat: while there are any, a look at the server that failed is made again. */
  const live = new Map<string, Set<string>>();
  /** The next look at a chat's calls that the bridge makes on its own. */
  const timers = new Map<string, { at: number; timer: ReturnType<typeof setTimeout> }>();
  /** Looks that failed in a row, by chat. */
  const failures = new Map<string, number>();
  /** Calls looked at again while this tab was busy with them. */
  const asked = new Set<string>();
  /** Moves on when everything is forgotten: what began before then shows no card after. */
  let epoch = 0;
  let knownAt = -Infinity;

  const changed = () => {
    for (const l of listeners) l();
    ctx.changed();
  };

  let channel: BroadcastChannel | null = null;
  let listening = false;
  // Chrome takes access back after a tab spends a while in the background.
  const onVisible = () => {
    if (document.visibilityState === "visible") void recheck();
  };
  function start() {
    if (listening) return;
    listening = true;
    channel = ctx.channel ? ctx.channel() : defaultChannel();
    channel?.addEventListener("message", (event: MessageEvent) => receive(event.data));
    if (typeof document !== "undefined") document.addEventListener("visibilitychange", onVisible);
  }
  function stop() {
    listening = false;
    channel?.close();
    channel = null;
    if (typeof document !== "undefined") document.removeEventListener("visibilitychange", onVisible);
  }
  const broadcast = (message: Message) => {
    try {
      channel?.postMessage(message);
    } catch {
      // A closed channel: this tab still applies the message itself.
    }
    receive(message);
  };

  function clearMemory() {
    epoch++;
    for (const { timer } of timers.values()) clearTimeout(timer);
    timers.clear();
    failures.clear();
    live.clear();
    asked.clear();
    opened.clear();
    running.clear();
    mine.clear();
    finished.clear();
    waiting.clear();
    elsewhere.clear();
    offers.clear();
    known.clear();
    stored.clear();
    refused.clear();
    refreshes.clear();
    knownAt = -Infinity;
  }

  function receive(message: unknown) {
    if (!message || typeof message !== "object") return;
    const m = message as Message;
    if (m.type === "forgetAll") clearMemory();
    else if ((m.type === "close" || m.type === "forget") && m.userId === user && typeof m.connectionId === "string") {
      opened.delete(m.connectionId);
      if (m.type === "forget") {
        stored.delete(m.connectionId);
        known.delete(m.connectionId);
      }
    } else return;
    changed();
  }

  async function recheck() {
    let lost = false;
    for (const [id, o] of [...opened]) {
      const state = await o.handle.queryPermission({ mode: permissionFor(o.mode) }).catch(() => "denied" as const);
      if (state !== "granted" && opened.get(id) === o) {
        opened.delete(id);
        lost = true;
      }
    }
    if (lost) changed();
  }

  async function save(connection: FolderConnection, handle: FileSystemDirectoryHandle) {
    const record: StoredFolder = { key: `${user ?? ""}:${connection.id}`, userId: user ?? "", connectionId: connection.id, handle, name: handle.name, savedAt: Date.now() };
    stored.set(connection.id, record);
    if (user) await store.put(record).catch(() => {});
  }

  async function forgetRecord(connectionId: string) {
    const record = stored.get(connectionId);
    stored.delete(connectionId);
    if (record) await store.remove(record.key).catch(() => {});
  }

  function openHere(connection: FolderConnection, handle: FileSystemDirectoryHandle) {
    refused.delete(connection.id);
    opened.set(connection.id, { handle, mode: connection.mode });
    changed();
    for (const w of [...waiting.values()]) {
      if (w.connectionId === connection.id) void consider(w.chatId, { generationId: w.generationId, callId: w.callId, connectionId: w.connectionId, kind: "folder", tool: w.tool, here: true });
    }
  }

  async function loadKnown(list: FolderConnection[]) {
    known.clear();
    for (const c of list) known.set(c.id, c);
    for (const id of [...stored.keys()]) if (!known.has(id)) stored.delete(id);
    if (!user) return;
    const records = await store.list().catch(() => [] as StoredFolder[]);
    for (const record of records) {
      if (record.userId !== user) continue;
      if (known.has(record.connectionId)) {
        if (!stored.has(record.connectionId)) stored.set(record.connectionId, record);
      } else if (Date.now() - record.savedAt > FRESH_RECORD_MS) await store.remove(record.key).catch(() => {});
    }
  }

  async function reloadKnown() {
    knownAt = now();
    const r = await ctx.api.request("/api/connections").catch(() => null);
    if (!r) return;
    const list = ((r?.connections ?? []) as any[])
      .filter((c) => c?.kind === "folder" && typeof c.id === "string")
      .map((c): FolderConnection => ({ id: c.id, name: String(c.name ?? ""), mode: c.mode === "change" ? "change" : "read", folder: String(c.folder ?? "") }));
    await loadKnown(list);
  }

  async function claim(chatId: string, call: PendingCall): Promise<Claim> {
    try {
      const r = await ctx.api.request(`${callPath(chatId, call.callId)}/claim`, { method: "POST", body: { generationId: call.generationId, tab } });
      if (!r || typeof r.tool !== "string") return { kind: "failed" };
      const args = r.arguments && typeof r.arguments === "object" && !Array.isArray(r.arguments) ? r.arguments : {};
      return { kind: "ok", tool: r.tool, arguments: args, connectionId: typeof r.connectionId === "string" ? r.connectionId : call.connectionId };
    } catch (error) {
      return statusOf(error) === 409 ? { kind: "taken" } : { kind: "failed" };
    }
  }

  /**
   * Gives a claimed call back before anything was changed, so it can wait for Open again
   * for the rest of its time. When the server cannot be reached this tab keeps the claim.
   */
  async function release(chatId: string, call: PendingCall, k: string, begun: number) {
    for (let attempt = 0; ; attempt++) {
      try {
        await ctx.api.request(`${callPath(chatId, call.callId)}/claim`, { method: "POST", body: { generationId: call.generationId, tab, release: true } });
        if (begun === epoch) mine.delete(k);
        return;
      } catch (error) {
        if (begun !== epoch) return;
        const status = statusOf(error);
        if (typeof status === "number" && status > 0 && status < 500) {
          // The call has ended, or is another tab's by now: the server's list says which.
          mine.delete(k);
          schedule(chatId, 0);
          return;
        }
        if (attempt >= RELEASE_RETRY_MS.length) return;
        await new Promise((resolve) => setTimeout(resolve, RELEASE_RETRY_MS[attempt]));
      }
    }
  }

  /** The folder of a claimed call is no longer usable here: the call waits for Open, for any tab to take. */
  async function giveBack(chatId: string, call: PendingCall, k: string, connection: string, begun: number) {
    if (begun === epoch) {
      wait(chatId, call, connection);
      // Opened anew already: it runs on that folder once it is given back.
      if (usable(call.connectionId, call.tool)) asked.add(k);
      changed();
    }
    await release(chatId, call, k, begun);
  }

  async function post(chatId: string, call: PendingCall, outcome: Outcome) {
    let body: { generationId: string; ok: boolean; output: string; detail?: string; tab: string } = fitted({ generationId: call.generationId, ok: outcome.ok, output: outcome.output, detail: outcome.note, tab });
    let shrunk = false;
    for (let attempt = 0; ; attempt++) {
      try {
        await ctx.api.request(callPath(chatId, call.callId), { method: "POST", body });
        return;
      } catch (error) {
        const status = statusOf(error);
        if (status === 413 && !shrunk) {
          shrunk = true;
          body = { generationId: call.generationId, ok: false, output: "The result was too large to send.", tab };
          attempt--;
          continue;
        }
        const retry = errorName(error) !== "AbortError" && (typeof status !== "number" || status === 0 || status >= 500);
        if (!retry || attempt >= RETRY_MS.length) return;
        await new Promise((resolve) => setTimeout(resolve, RETRY_MS[attempt]));
      }
    }
  }

  function wait(chatId: string, call: PendingCall, connection: string) {
    const k = keyOf(chatId, call.generationId, call.callId);
    if (waiting.has(k)) return;
    waiting.set(k, { chatId, generationId: call.generationId, callId: call.callId, connectionId: call.connectionId, connection, tool: call.tool ?? "", since: now() });
    // The card shows only after a moment, so a call that a click away opens never flashes one.
    setTimeout(changed, WAIT_SHOW_MS);
  }

  async function consider(chatId: string, call: PendingCall) {
    if (!ctx.enabled()) return;
    const k = keyOf(chatId, call.generationId, call.callId);
    if (finished.has(k)) return;
    if (running.has(k)) {
      asked.add(k);
      return;
    }
    const begun = epoch;
    running.add(k);
    try {
      await carry(chatId, call, k);
    } finally {
      if (begun === epoch) {
        running.delete(k);
        // Opened again while the call was being given back: it runs now.
        if (asked.delete(k) && waiting.has(k)) void consider(chatId, call);
      }
    }
  }

  /** The folder a call can use in this tab now, by what was opened: a change needs one opened for changes. */
  function usable(connectionId: string, tool: string | undefined) {
    const folder = opened.get(connectionId);
    return folder && !(isChange(tool) && folder.mode !== "change") ? folder : undefined;
  }

  /** Another tab holds the call, or it no longer waits: no card here, and a look again in a while. */
  function leaveElsewhere(chatId: string, call: PendingCall, k: string) {
    elsewhere.set(k, { claimedAt: call.claimedAt ?? null });
    waiting.delete(k);
    schedule(chatId, ELSEWHERE_REFRESH_MS);
    changed();
  }

  async function carry(chatId: string, call: PendingCall, k: string) {
    const begun = epoch;
    const supported = supportNow();
    if (supported !== "ok") {
      // Only tabs of the session that sent the message see the call, so this browser answers at once.
      const claimed = await claim(chatId, call);
      if (begun !== epoch) return;
      if (claimed.kind === "failed") schedule(chatId, PENDING_REFRESH_MS);
      if (claimed.kind !== "ok") return;
      finished.add(k);
      await post(chatId, call, { ok: false, output: `${UNSUPPORTED[supported]} So this did not run.` });
      return;
    }
    if (call.claimedLive && !mine.has(k)) return leaveElsewhere(chatId, call, k);
    elsewhere.delete(k);
    const connection = known.get(call.connectionId);
    const name = connection?.name ?? "The folder";
    let folder = usable(call.connectionId, call.tool);
    if (folder) {
      const state = await folder.handle.queryPermission({ mode: permissionFor(folder.mode) }).catch(() => "denied" as const);
      if (state !== "granted") {
        if (opened.get(call.connectionId) === folder) opened.delete(call.connectionId);
        folder = undefined;
        changed();
      }
    }
    if (begun !== epoch) return;
    if (!folder) return wait(chatId, call, name);
    const claimed = await claim(chatId, call);
    if (begun !== epoch) {
      if (claimed.kind === "ok") await release(chatId, call, k, begun);
      return;
    }
    if (claimed.kind === "taken") {
      mine.delete(k);
      return leaveElsewhere(chatId, call, k);
    }
    if (claimed.kind === "failed") return schedule(chatId, PENDING_REFRESH_MS);
    mine.add(k);
    const hadCard = waiting.delete(k);
    elsewhere.delete(k);
    if (hadCard) changed();
    // The claim returns the call as the server filed it: that is what runs.
    const filed: PendingCall = { ...call, connectionId: claimed.connectionId, tool: claimed.tool };
    const label = known.get(claimed.connectionId)?.name ?? name;
    const target = usable(claimed.connectionId, claimed.tool);
    if (!target) return giveBack(chatId, filed, k, label, begun);
    /** Closed, opened anew or opened only for reading since the call began. */
    const gone = () => usable(claimed.connectionId, claimed.tool)?.handle !== target.handle;
    let committed = false;
    // A change runs only while the folder is set to change on the server too: a list of
    // connections older than a switch to change is fetched again before it is refused.
    if (isChange(claimed.tool) && known.get(claimed.connectionId)?.mode !== "change") await reloadKnown();
    const mode: FolderMode = target.mode === "change" && known.get(claimed.connectionId)?.mode === "change" ? "change" : "read";
    let outcome: Outcome;
    try {
      outcome = await runner.run(
        { handle: target.handle, request: { tool: claimed.tool, arguments: claimed.arguments }, mode, folder: label },
        {
          commit: async () => {
            // A folder that is no longer usable here stops the change; so does one closed
            // while the claim was being renewed.
            if (gone()) return false;
            const state = await target.handle.queryPermission({ mode: permissionFor(target.mode) }).catch(() => "denied" as const);
            if (state !== "granted") {
              if (opened.get(claimed.connectionId)?.handle === target.handle) opened.delete(claimed.connectionId);
              return false;
            }
            const renewed = (await claim(chatId, call)).kind === "ok";
            committed = renewed && !gone();
            return committed;
          },
        },
      );
    } catch (error) {
      if (error instanceof PermissionLost || errorName(error) === "PermissionLost") {
        if (opened.get(claimed.connectionId)?.handle === target.handle) opened.delete(claimed.connectionId);
        return giveBack(chatId, filed, k, label, begun);
      }
      outcome = { ok: false, output: `The browser could not do this (${errorName(error)}).` };
    }
    // Nothing was changed and the folder is no longer open here: what was read does not
    // leave this tab, and the call waits for Open.
    if (!committed && gone()) return giveBack(chatId, filed, k, label, begun);
    finished.add(k);
    mine.delete(k);
    await post(chatId, call, outcome);
  }

  async function refreshOnce(chatId: string) {
    if (!ctx.enabled()) return;
    const begun = epoch;
    let listed: unknown[];
    try {
      listed = (await ctx.api.request(calls(chatId)))?.calls ?? [];
    } catch {
      if (begun !== epoch || !live.get(chatId)?.size) return;
      const failed = (failures.get(chatId) ?? 0) + 1;
      failures.set(chatId, failed);
      schedule(chatId, Math.min(MAX_REFRESH_MS, PENDING_REFRESH_MS * 2 ** (failed - 1)));
      return;
    }
    if (begun !== epoch) return;
    failures.delete(chatId);
    const pending = (Array.isArray(listed) ? listed : []).filter((c): c is PendingCall => {
      const p = c as PendingCall;
      return !!p && p.kind === "folder" && p.here === true && typeof p.generationId === "string" && typeof p.callId === "string" && typeof p.connectionId === "string";
    });
    // A call the server no longer lists has ended: its card goes.
    const still = new Set(pending.map((c) => keyOf(chatId, c.generationId, c.callId)));
    live.set(chatId, still);
    let dropped = false;
    for (const [k, w] of [...waiting]) if (w.chatId === chatId && !still.has(k) && waiting.delete(k)) dropped = true;
    for (const k of [...elsewhere.keys()]) if (k.startsWith(`${chatId}:`) && !still.has(k) && elsewhere.delete(k)) dropped = true;
    if (dropped) changed();
    const strange = () => pending.some((c) => !known.has(c.connectionId));
    if (strange() && now() - knownAt >= KNOWN_REFRESH_MS) await reloadKnown();
    if (begun !== epoch) return;
    // A folder this tab has not heard of yet: the list of connections is asked for again in a while.
    if (strange()) schedule(chatId, KNOWN_REFRESH_MS);
    for (const c of pending) if (known.has(c.connectionId)) void consider(chatId, c);
  }

  /** Looks at the chat's calls again after a while, unless a look is due sooner. */
  function schedule(chatId: string, ms: number) {
    const due = timers.get(chatId);
    const at = Date.now() + ms;
    if (due && due.at <= at) return;
    clearTimeout(due?.timer);
    const timer = setTimeout(() => {
      timers.delete(chatId);
      void refresh(chatId);
    }, ms);
    timers.set(chatId, { at, timer });
  }

  async function refresh(chatId: string) {
    let r = refreshes.get(chatId);
    if (!r) refreshes.set(chatId, (r = { busy: false, again: false, last: -Infinity }));
    if (r.busy) {
      r.again = true;
      return;
    }
    r.busy = true;
    try {
      do {
        r.again = false;
        r.last = now();
        await refreshOnce(chatId);
      } while (r.again);
    } finally {
      r.busy = false;
    }
  }

  /** A folder step seen running. */
  function noteStep(chatId: string, step: { generationId?: unknown; id?: unknown }) {
    if (typeof step.generationId !== "string" || typeof step.id !== "string") return;
    let steps = live.get(chatId);
    if (!steps) live.set(chatId, (steps = new Set()));
    steps.add(keyOf(chatId, step.generationId, step.id));
  }

  /** A folder step seen to end; whether something shown changes with it. */
  function dropStep(chatId: string, step: { generationId?: unknown; id?: unknown }) {
    if (typeof step.generationId !== "string" || typeof step.id !== "string") return false;
    const k = keyOf(chatId, step.generationId, step.id);
    const steps = live.get(chatId);
    if (steps?.delete(k) && !steps.size) {
      // Nothing in this chat waits for a folder any more.
      clearTimeout(timers.get(chatId)?.timer);
      timers.delete(chatId);
    }
    const a = waiting.delete(k);
    const b = elsewhere.delete(k);
    return a || b;
  }

  start();
  return {
    support: supportNow,
    enabled: ctx.enabled,
    async setUser(userId) {
      if (userId !== user) {
        opened.clear();
        stored.clear();
        refused.clear();
      }
      user = userId;
      const records = await store.list().catch(() => [] as StoredFolder[]);
      for (const record of records) if (record.userId !== userId) await store.remove(record.key).catch(() => {});
      changed();
    },
    async known(list) {
      await loadKnown(list);
      changed();
    },
    isOpen: (id) => opened.has(id),
    async pick() {
      const handle = await pickFolder("read");
      const why = await refuseRoot(handle);
      if (why) throw new Error(why);
      return handle;
    },
    async adopt(connection, handle) {
      known.set(connection.id, connection);
      const saving = save(connection, handle);
      openHere(connection, handle);
      await saving;
    },
    async open(connection) {
      known.set(connection.id, connection);
      const want = permissionFor(connection.mode);
      const record = stored.get(connection.id);
      if (record && !refused.has(connection.id)) {
        // The first await after the click is the browser's own prompt.
        const state = await record.handle.requestPermission({ mode: want });
        if (state !== "granted") {
          refused.add(connection.id);
          changed();
          throw new Error(`Your browser did not allow ${connection.name} to open.`);
        }
        refused.delete(connection.id);
        try {
          for await (const _ of record.handle.keys()) break;
        } catch (error) {
          if (errorName(error) === "NotFoundError") {
            await forgetRecord(connection.id);
            changed();
            throw new Error(`${connection.name} was moved or deleted on your computer. Click Open again to pick it.`);
          }
          throw new Error(`Your browser did not allow ${connection.name} to open.`);
        }
        const why = await refuseRoot(record.handle);
        if (why) throw new Error(why);
        openHere(connection, record.handle);
        return;
      }
      const handle = await pickFolder(want);
      const why = await refuseRoot(handle);
      if (why) throw new Error(why);
      if (handle.name !== connection.folder) throw new Error(`You picked ${handle.name}; ${connection.name} was added from a folder named ${connection.folder}.`);
      // Another folder can have the same name: with the one added still known here, only that one opens.
      if (record && !(await record.handle.isSameEntry(handle).catch(() => false))) throw new Error(`You picked another folder named ${handle.name}; ${connection.name} was added from a different one.`);
      await save(connection, handle);
      openHere(connection, handle);
    },
    async allowChanges(connection) {
      const o = opened.get(connection.id);
      if (!o) return;
      const state = await o.handle.requestPermission({ mode: "readwrite" });
      if (state !== "granted") throw new Error(`Your browser did not allow changes in ${connection.name}.`);
      opened.set(connection.id, { handle: o.handle, mode: "change" });
      changed();
    },
    close(connectionId) {
      broadcast({ type: "close", userId: user, connectionId });
    },
    async forget(connectionId) {
      const record = stored.get(connectionId);
      broadcast({ type: "forget", userId: user, connectionId });
      const key = record?.key ?? `${user ?? ""}:${connectionId}`;
      await store.remove(key).catch(() => {});
    },
    async forgetAll() {
      broadcast({ type: "forgetAll" });
      await store.clear().catch(() => {});
    },
    observe(event, chatId) {
      if (!ctx.enabled() || event.event !== "tool" || !event.data || typeof event.data !== "object") return;
      const step = event.data as ActivityEntry;
      if (step.service !== "folder") return;
      if (step.status === "running") {
        noteStep(chatId, step);
        void refresh(chatId);
      }
      else if (dropStep(chatId, step)) changed();
    },
    sync(chatId, activity) {
      if (!ctx.enabled()) return;
      let runningStep = false;
      let dropped = false;
      for (const step of activity) {
        if (!step || step.service !== "folder") continue;
        if (step.status === "running") {
          runningStep = true;
          noteStep(chatId, step);
        }
        else if (dropStep(chatId, step)) dropped = true;
      }
      if (dropped) changed();
      const r = refreshes.get(chatId);
      if (runningStep && (!r || now() - r.last >= PENDING_REFRESH_MS)) void refresh(chatId);
    },
    waiting(generationId, callId) {
      for (const [k, w] of waiting) {
        if (w.generationId === generationId && w.callId === callId) return now() - w.since >= WAIT_SHOW_MS && !elsewhere.has(k) ? w : undefined;
      }
      return undefined;
    },
    offer: (key) => offers.get(key),
    setOffer(key, value) {
      if (value) offers.set(key, value);
      else offers.delete(key);
      changed();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    reset() {
      clearMemory();
      changed();
    },
    start,
    dispose() {
      stop();
      clearMemory();
      changed();
    },
  };
}
