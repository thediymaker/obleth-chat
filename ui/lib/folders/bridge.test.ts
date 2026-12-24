import { vi } from "vitest";
import { ApiError } from "@/lib/api";
import { createFoldersBridge, type FolderConnection, type FoldersContext } from "./bridge";
import { fakeFolder, read, type FakeFolder } from "./fake-fs";
import { memoryStore } from "./handles";
import type { Runner } from "./runner";
import { UNSUPPORTED } from "./support";

const THESIS: FolderConnection = { id: "c1", name: "thesis", mode: "read", folder: "thesis" };
const CHANGING: FolderConnection = { ...THESIS, mode: "change" };
const READ = ["list", "read", "search"];

interface Row {
  generationId: string;
  callId: string;
  connectionId: string;
  tool: string;
  arguments: Record<string, any>;
  claimedBy: string | null;
  claimedAt: number | null;
  done: boolean;
  /** Whether the message came from this browser's session. */
  here: boolean;
}

/** The server's side of folder calls: pending, claim and resolve, with their rules. */
function fakeServer(rows: Partial<Row>[] = [], connections: any[] = [{ id: "c1", kind: "folder", name: "thesis", mode: "read", folder: "thesis" }]) {
  const s = {
    clock: 0,
    rows: rows.map((r): Row => ({ generationId: "g1", callId: "call_1", connectionId: "c1", tool: "read", arguments: {}, claimedBy: null, claimedAt: null, done: false, here: true, ...r })),
    connections,
    requests: [] as { method: string; path: string; body?: any }[],
    claims: [] as any[],
    results: [] as any[],
    /** Statuses the result route answers with first, in order. */
    resultErrors: [] as number[],
    /** The server keeps listing calls already answered. */
    keepListed: false,
    /** The server refuses the claim of a change in a folder that is not set to change. */
    checksMode: true,
    /** Statuses the listing and the claim route answer with first, in order; 0 is no answer at all. */
    listErrors: [] as number[],
    claimErrors: [] as number[],
    releases: [] as any[],
    api: {
      request: async (path: string, options: any = {}) => {
        const method = options.method ?? "GET";
        s.requests.push({ method, path, body: options.body });
        if (path === "/api/connections") return { connections: s.connections };
        const m = path.match(/^\/api\/conversations\/[^/]+\/device-calls(?:\/([^/]+)(\/claim)?)?$/);
        if (!m) throw new ApiError("Not found", 404);
        if (!m[1]) {
          const status = s.listErrors.shift();
          if (status !== undefined) throw new ApiError("failed", status);
          return {
            calls: s.rows
              .filter((r) => !r.done || s.keepListed)
              .map((r) => ({ generationId: r.generationId, callId: r.callId, connectionId: r.connectionId, kind: "folder", tool: r.tool, createdAt: "", claimedAt: r.claimedAt == null ? null : String(r.claimedAt), claimedLive: r.claimedAt != null && s.clock - r.claimedAt < 60_000, here: r.here })),
          };
        }
        const row = s.rows.find((r) => r.callId === decodeURIComponent(m[1]) && r.generationId === options.body?.generationId);
        if (m[2] && options.body.release) {
          s.releases.push(options.body);
          if (!row || row.done || row.claimedBy !== options.body.tab) throw new ApiError("Another tab is carrying this out, or the step no longer waits", 409);
          row.claimedBy = null;
          row.claimedAt = null;
          return undefined;
        }
        if (m[2]) {
          s.claims.push(options.body);
          const status = s.claimErrors.shift();
          if (status !== undefined) throw new ApiError("failed", status);
          const tab = options.body.tab;
          const allowed = READ.includes(row?.tool ?? "") || !s.checksMode || s.connections.find((c) => c.id === row?.connectionId)?.mode === "change";
          if (row && row.here && !row.done && allowed && (row.claimedBy == null || row.claimedBy === tab || (s.clock - row.claimedAt! >= 60_000 && READ.includes(row.tool)))) {
            row.claimedBy = tab;
            row.claimedAt = s.clock;
            return { tool: row.tool, arguments: row.arguments, connectionId: row.connectionId };
          }
          throw new ApiError("Another tab is carrying this out, or the step no longer waits", 409);
        }
        s.results.push(options.body);
        const status = s.resultErrors.shift();
        if (status !== undefined) throw new ApiError("failed", status);
        if (row && !row.done && row.claimedBy === options.body.tab) {
          row.done = true;
          return {};
        }
        throw new ApiError("This step is no longer waiting for the folder", 409);
      },
    },
  };
  return s;
}

function bridge(s: ReturnType<typeof fakeServer>, extra: Partial<FoldersContext> = {}) {
  return createFoldersBridge({ api: s.api, enabled: () => true, changed: () => {}, store: memoryStore(), support: () => "ok", channel: () => null, ...extra });
}

const running = (callId = "call_1", generationId = "g1", extra: Record<string, any> = {}) => ({ event: "tool", data: { id: callId, generationId, service: "folder", status: "running", connectionId: "c1", connection: "thesis", ...extra } });
const thesis = (options = {}) => fakeFolder("thesis", { "a.tex": "from the claim\n", "b.tex": "from the step\n" }, options);

test("a_pending_folder_call_is_claimed_run_from_the_claim_and_posted", async () => {
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const b = bridge(s);
  await b.adopt(THESIS, thesis().handle);
  // Whatever the step in the stream carries, the tab runs what the claim returns.
  b.observe(running("call_1", "g1", { arguments: { path: "b.tex" }, request: { tool: "read", arguments: { path: "b.tex" } } }), "chat1");
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  const tab = s.claims[0].tab;
  expect(tab).toMatch(/^[A-Za-z0-9_-]{16,64}$/);
  expect(s.claims).toEqual([{ generationId: "g1", tab }]);
  expect(s.results[0]).toEqual({ generationId: "g1", ok: true, output: "1: from the claim\n(End of file, 1 line.)", detail: "lines 1 to 1, 15 B", tab });
  expect(s.requests.map((r) => `${r.method} ${r.path}`)).toEqual(["GET /api/conversations/chat1/device-calls", "POST /api/conversations/chat1/device-calls/call_1/claim", "POST /api/conversations/chat1/device-calls/call_1"]);
  // Steps of other services, and finished folder steps, ask nothing of the server.
  b.observe({ event: "tool", data: { ...running().data, service: "device" } }, "chat1");
  b.observe({ event: "tool", data: { ...running().data, status: "completed" } }, "chat1");
  await new Promise((r) => setTimeout(r, 20));
  expect(s.requests).toHaveLength(3);
});

test("the_same_call_seen_again_runs_once", async () => {
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  s.keepListed = true;
  const b = bridge(s);
  await b.adopt(THESIS, thesis().handle);
  b.observe(running(), "chat1");
  b.observe(running(), "chat1");
  b.sync("chat1", [running().data]);
  b.sync("chat1", [running().data]);
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  // Listed again after it was answered: still not run again.
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 30));
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 30));
  expect(s.results).toHaveLength(1);
  expect(s.claims).toHaveLength(1);
});

test("a_refused_claim_waits_elsewhere_and_retries_a_read_after_its_lease", async () => {
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const b = bridge(s);
  await b.adopt(THESIS, thesis().handle);
  // Another tab claimed it between the listing and this tab's claim.
  const realRequest = s.api.request;
  let first = true;
  s.api.request = async (path: string, options: any = {}) => {
    if (first && path.endsWith("/claim")) {
      first = false;
      s.rows[0].claimedBy = "another-tab-0000000";
      s.rows[0].claimedAt = s.clock;
    }
    return realRequest(path, options);
  };
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.claims).toHaveLength(1));
  await new Promise((r) => setTimeout(r, 20));
  expect(s.results).toEqual([]);
  // While the other tab's claim is live, this tab does not even try.
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  expect(s.claims).toHaveLength(1);
  b.dispose();
  // A change claimed elsewhere is never taken over.
  const t = fakeServer([{ tool: "edit", arguments: { path: "a.tex", old_text: "from", new_text: "to" }, claimedBy: "another-tab-0000000", claimedAt: 0 }], [{ id: "c1", kind: "folder", name: "thesis", mode: "change", folder: "thesis" }]);
  const c = bridge(t);
  await c.adopt(CHANGING, thesis().handle);
  t.clock = 61_000;
  c.observe(running(), "chat1");
  await vi.waitFor(() => expect(t.claims).toHaveLength(1));
  await new Promise((r) => setTimeout(r, 20));
  expect(t.results).toEqual([]);
});

/** Runs a test on a faked clock; `settle` lets promises run without moving it. */
async function fakeTimers(run: (settle: () => Promise<void>) => Promise<void>) {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  try {
    await run(async () => {
      for (let i = 0; i < 50; i++) await new Promise((r) => setImmediate(r));
    });
  } finally {
    vi.useRealTimers();
  }
}
const listings = (s: ReturnType<typeof fakeServer>) => s.requests.filter((r) => r.path.endsWith("/device-calls")).length;

test("a_read_another_tab_dropped_is_taken_over_without_another_event", () =>
  fakeTimers(async (settle) => {
    const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" }, claimedBy: "another-tab-0000000", claimedAt: 0 }]);
    const b = bridge(s);
    await b.adopt(THESIS, thesis().handle);
    b.observe(running(), "chat1");
    await settle();
    expect(s.claims).toEqual([]);
    // Nothing more arrives for this step: the bridge looks again on its own.
    await vi.advanceTimersByTimeAsync(20_000);
    await settle();
    expect(listings(s)).toBeGreaterThan(1);
    expect(s.claims).toEqual([]);
    s.clock = 61_000;
    await vi.advanceTimersByTimeAsync(5_000);
    await settle();
    expect(s.results).toHaveLength(1);
    expect(s.results[0]).toMatchObject({ ok: true, output: expect.stringContaining("from the claim") });
    // Answered: it stops looking.
    b.observe({ event: "tool", data: { ...running().data, status: "completed" } }, "chat1");
    const before = listings(s);
    await vi.advanceTimersByTimeAsync(120_000);
    await settle();
    expect(listings(s)).toBe(before);
  }));

test("a_failed_listing_or_claim_is_tried_again_without_another_event", () =>
  fakeTimers(async (settle) => {
    const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    s.listErrors = [0, 502];
    s.claimErrors = [0, 503];
    const b = bridge(s);
    await b.adopt(THESIS, thesis().handle);
    b.observe(running(), "chat1");
    for (let i = 0; i < 10; i++) {
      await settle();
      await vi.advanceTimersByTimeAsync(2_000);
    }
    await settle();
    expect(s.claims).toHaveLength(3);
    expect(s.results).toHaveLength(1);
    expect(s.results[0].ok).toBe(true);
    // A browser that cannot open folders tells the server so, after a failed claim as well.
    const t = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    t.claimErrors = [500];
    const c = bridge(t, { support: () => "missing" });
    await c.known([THESIS]);
    c.observe(running(), "chat1");
    await settle();
    expect(t.results).toEqual([]);
    await vi.advanceTimersByTimeAsync(2_000);
    await settle();
    expect(t.results).toHaveLength(1);
    // Once the step has ended, a server that does not answer is not asked again.
    const u = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    u.listErrors = Array.from({ length: 50 }, () => 0);
    const d = bridge(u);
    await d.adopt(THESIS, thesis().handle);
    d.observe(running(), "chat1");
    await settle();
    d.observe({ event: "tool", data: { ...running().data, status: "error" } }, "chat1");
    await vi.advanceTimersByTimeAsync(120_000);
    await settle();
    expect(listings(u)).toBe(1);
  }));

test("a_folder_this_tab_has_not_heard_of_is_looked_up_again", () =>
  fakeTimers(async (settle) => {
    const added = { id: "c1", kind: "folder", name: "thesis", mode: "read", folder: "thesis" };
    const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }], []);
    let clock = 0;
    const b = bridge(s, { support: () => "missing", now: () => clock });
    b.observe(running(), "chat1");
    await settle();
    expect(s.claims).toEqual([]);
    s.connections = [added];
    clock = 5_000;
    await vi.advanceTimersByTimeAsync(5_000);
    await settle();
    expect(s.results).toHaveLength(1);
  }));

test("calls_of_another_browser_session_are_left_alone", async () => {
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" }, here: false }]);
  const b = bridge(s);
  await b.adopt(THESIS, thesis().handle);
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  expect(listings(s)).toBe(1);
  expect(s.claims).toEqual([]);
  expect(b.waiting("g1", "call_1")).toBeUndefined();
});

test("a_call_for_a_folder_not_open_here_waits_and_shows_after_1500ms_then_runs_once_opened", async () => {
  let clock = 0;
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const f = thesis();
  const picks: string[] = [];
  const b = bridge(s, {
    now: () => clock,
    pickFolder: async (mode) => {
      picks.push(mode);
      return f.handle;
    },
  });
  await b.known([THESIS]);
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  expect(s.claims).toEqual([]);
  expect(b.waiting("g1", "call_1")).toBeUndefined();
  clock = 1499;
  expect(b.waiting("g1", "call_1")).toBeUndefined();
  clock = 1500;
  expect(b.waiting("g1", "call_1")).toMatchObject({ chatId: "chat1", generationId: "g1", callId: "call_1", connectionId: "c1", connection: "thesis", tool: "read", since: 0 });
  await b.open(THESIS);
  expect(picks).toEqual(["read"]);
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  expect(s.claims).toHaveLength(1);
  expect(b.waiting("g1", "call_1")).toBeUndefined();
  expect(b.isOpen("c1")).toBe(true);
});

test("waiting_is_hidden_while_another_tab_holds_the_claim", async () => {
  let clock = 5000;
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const b = bridge(s, { now: () => clock });
  await b.known([THESIS]);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.requests.some((r) => r.path.endsWith("/device-calls"))).toBe(true));
  clock += 2000;
  await vi.waitFor(() => expect(b.waiting("g1", "call_1")).toBeTruthy());
  // Another tab of this browser, with the folder open, claims it.
  s.rows[0].claimedBy = "another-tab-0000000";
  s.rows[0].claimedAt = s.clock;
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(b.waiting("g1", "call_1")).toBeUndefined());
  // That tab closed without answering: once its lease is over the card comes back.
  s.clock += 61_000;
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  clock += 2000;
  expect(b.waiting("g1", "call_1")).toBeTruthy();
});

test("waiting_entries_are_keyed_by_reply_and_dropped_when_the_step_ends", async () => {
  let clock = 0;
  const s = fakeServer([
    { generationId: "g1", callId: "call_1" },
    { generationId: "g2", callId: "call_1" },
  ]);
  let changes = 0;
  const b = bridge(s, { now: () => clock, changed: () => changes++ });
  await b.known([THESIS]);
  b.sync("chat1", [running("call_1", "g1").data, running("call_1", "g2").data]);
  await new Promise((r) => setTimeout(r, 20));
  clock = 2000;
  expect(b.waiting("g1", "call_1")).toMatchObject({ generationId: "g1" });
  expect(b.waiting("g2", "call_1")).toMatchObject({ generationId: "g2" });
  const before = changes;
  b.sync("chat1", [{ ...running("call_1", "g1").data, status: "completed" }, running("call_1", "g2").data]);
  expect(b.waiting("g1", "call_1")).toBeUndefined();
  expect(b.waiting("g2", "call_1")).toBeTruthy();
  expect(changes).toBeGreaterThan(before);
  b.observe({ event: "tool", data: { ...running("call_1", "g2").data, status: "error" } }, "chat1");
  expect(b.waiting("g2", "call_1")).toBeUndefined();
  // A call the server stops listing (the reply ended) drops its card too.
  s.rows = [{ ...s.rows[0], generationId: "g3", callId: "call_9" }];
  b.observe(running("call_9", "g3"), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  clock = 4000;
  expect(b.waiting("g3", "call_9")).toBeTruthy();
  s.rows = [];
  b.observe(running("call_x", "g4"), "chat1");
  await vi.waitFor(() => expect(b.waiting("g3", "call_9")).toBeUndefined());
});

test("an_unsupported_browser_claims_and_refuses_at_once", async () => {
  for (const kind of ["missing", "insecure", "mobile"] as const) {
    const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    const b = bridge(s, { support: () => kind });
    expect(b.support()).toBe(kind);
    // The connections are not even loaded yet: the bridge looks them up.
    b.observe(running(), "chat1");
    await vi.waitFor(() => expect(s.results).toHaveLength(1));
    expect(s.results[0]).toEqual({ generationId: "g1", ok: false, output: `${UNSUPPORTED[kind]} So this did not run.`, tab: s.claims[0].tab });
    expect(s.requests[1].path).toBe("/api/connections");
  }
  expect(UNSUPPORTED).toEqual({
    missing: "This browser cannot open folders. Open Chat in Chrome or Edge to add and use folders.",
    insecure: "Folders need Chat on an https address.",
    mobile: "This browser cannot open folders. Open Chat in Chrome or Edge on a computer to add and use folders.",
  });
});

/** A bridge for one person whose folder thesis was opened on an earlier visit. */
async function remembered(f: FakeFolder, extra: Partial<FoldersContext> = {}) {
  const store = memoryStore([{ key: "u1:c1", userId: "u1", connectionId: "c1", handle: f.handle, name: "thesis", savedAt: 0 }]);
  const picks: string[] = [];
  const s = fakeServer();
  const b = bridge(s, {
    store,
    pickFolder: async (mode) => {
      picks.push(mode);
      return fakeFolder("thesis", {}).handle;
    },
    ...extra,
  });
  await b.setUser("u1");
  await b.known([THESIS]);
  return { b, store, picks, s };
}

test("open_loads_no_store_before_asking_permission", async () => {
  const order: string[] = [];
  const f = thesis({ onOp: (op: string) => order.push(op) });
  const { b, store } = await remembered(f);
  const list = vi.spyOn(store, "list");
  order.length = 0;
  // The browser's prompt is asked for before open() awaits anything at all.
  const opening = b.open(THESIS);
  expect(order).toEqual(["requestPermission"]);
  expect(f.requests).toEqual(["read"]);
  await opening;
  expect(list).not.toHaveBeenCalled();
  expect(b.isOpen("c1")).toBe(true);
});

test("a_change_folder_is_picked_with_readwrite_in_one_prompt", async () => {
  const f = thesis();
  const picks: string[] = [];
  const b = bridge(fakeServer(), {
    pickFolder: async (mode) => {
      picks.push(mode);
      return f.handle;
    },
  });
  await b.setUser("u1");
  await b.known([CHANGING]);
  await b.open(CHANGING);
  expect(picks).toEqual(["readwrite"]);
  expect(f.requests).toEqual([]);
  // pick, for a folder about to be added, asks for read only.
  await b.pick();
  expect(picks).toEqual(["readwrite", "read"]);
});

test("a_refused_permission_offers_the_picker_on_the_next_open", async () => {
  const f = thesis({ onRequest: () => "denied" as PermissionState });
  const picks: string[] = [];
  let picked: FileSystemDirectoryHandle = fakeFolder("thesis", { "a.tex": "another folder" }).handle;
  const { b, store } = await remembered(f, { pickFolder: async (mode) => (picks.push(mode), picked) });
  await expect(b.open(THESIS)).rejects.toThrow("Your browser did not allow thesis to open.");
  expect(picks).toEqual([]);
  expect(b.isOpen("c1")).toBe(false);
  // The next click goes straight to the picker, which is its one prompt. Only the folder
  // that was added opens, not another of the same name.
  await expect(b.open(THESIS)).rejects.toThrow("You picked another folder named thesis; thesis was added from a different one.");
  expect(b.isOpen("c1")).toBe(false);
  expect(store.records.get("u1:c1")?.handle).toBe(f.handle);
  picked = f.handle;
  await b.open(THESIS);
  expect(picks).toEqual(["read", "read"]);
  expect(f.requests).toEqual(["read"]);
  expect(b.isOpen("c1")).toBe(true);
  // A dismissed prompt counts as a refusal as well.
  const g = thesis({ onRequest: () => "prompt" as PermissionState });
  const other = await remembered(g);
  await expect(other.b.open(THESIS)).rejects.toThrow("did not allow thesis to open");
});

test("open_refuses_a_folder_with_another_name", async () => {
  const b = bridge(fakeServer(), { pickFolder: async () => fakeFolder("plots", {}).handle });
  await expect(b.open(THESIS)).rejects.toThrow("You picked plots; thesis was added from a folder named thesis.");
  expect(b.isOpen("c1")).toBe(false);
  // A picked home or hidden folder is refused before anything else.
  const home = bridge(fakeServer(), { pickFolder: async () => fakeFolder("thesis", { ".ssh": {} }).handle });
  await expect(home.open(THESIS)).rejects.toThrow("thesis looks like a home folder (it holds .ssh). Pick a project folder inside it.");
  const hidden = bridge(fakeServer(), { pickFolder: async () => fakeFolder(".config", {}).handle });
  await expect(hidden.pick()).rejects.toThrow("Chat does not open hidden folders such as .config: pick a project folder.");
});

test("a_stored_folder_that_became_a_home_folder_is_not_opened", async () => {
  const f = thesis();
  const { b } = await remembered(f);
  await f.getDirectoryHandle(".ssh", { create: true });
  await expect(b.open(THESIS)).rejects.toThrow("thesis looks like a home folder (it holds .ssh). Pick a project folder inside it.");
  expect(b.isOpen("c1")).toBe(false);
});

test("a_stale_handle_is_forgotten_and_the_next_open_picks", async () => {
  const f = thesis();
  const { b, store, picks } = await remembered(f);
  f.vanish();
  await expect(b.open(THESIS)).rejects.toThrow("thesis was moved or deleted on your computer. Click Open again to pick it.");
  expect(store.records.size).toBe(0);
  await b.open(THESIS);
  expect(picks).toEqual(["read"]);
  expect(store.records.get("u1:c1")?.handle).not.toBe(f.handle);
});

test("lost_access_on_visibility_marks_it_not_open", async () => {
  const f = thesis();
  let changes = 0;
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const b = bridge(s, { changed: () => changes++ });
  await b.adopt(THESIS, f.handle);
  expect(b.isOpen("c1")).toBe(true);
  f.permission.read = "prompt";
  const before = changes;
  Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
  document.dispatchEvent(new Event("visibilitychange"));
  await vi.waitFor(() => expect(b.isOpen("c1")).toBe(false));
  expect(changes).toBeGreaterThan(before);
  // A call arriving now waits for a click instead of failing.
  b.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  expect(s.claims).toEqual([]);
  expect(s.results).toEqual([]);
});

/** BroadcastChannels of one browser: a message reaches every other member, later. */
function channels() {
  const members: { listeners: ((e: { data: unknown }) => void)[] }[] = [];
  return () => {
    const me = {
      listeners: [] as ((e: { data: unknown }) => void)[],
      addEventListener(_type: string, listener: (e: { data: unknown }) => void) {
        me.listeners.push(listener);
      },
      postMessage(message: unknown) {
        const copy = structuredClone(message);
        for (const other of members) if (other !== me) queueMicrotask(() => other.listeners.forEach((l) => l({ data: copy })));
      },
      close() {
        members.splice(members.indexOf(me), 1);
      },
    };
    members.push(me);
    return me as unknown as BroadcastChannel;
  };
}

test("close_remove_and_sign_out_reach_other_tabs", async () => {
  const channel = channels();
  const store = memoryStore();
  const picks: string[] = [];
  const make = () => bridge(fakeServer(), { store, channel, pickFolder: async (mode) => (picks.push(mode), thesis().handle) });
  const a = make();
  const b = make();
  for (const x of [a, b]) {
    await x.setUser("u1");
    await x.known([THESIS]);
  }
  await a.adopt(THESIS, thesis().handle);
  await b.known([THESIS]);
  await b.open(THESIS);
  expect(picks).toEqual([]);
  expect(a.isOpen("c1") && b.isOpen("c1")).toBe(true);
  a.close("c1");
  expect(a.isOpen("c1")).toBe(false);
  await vi.waitFor(() => expect(b.isOpen("c1")).toBe(false));
  // Open is per tab; Close reaches them all.
  await b.open(THESIS);
  expect(b.isOpen("c1") && !a.isOpen("c1")).toBe(true);
  await a.forget("c1");
  await vi.waitFor(() => expect(b.isOpen("c1")).toBe(false));
  expect(store.records.size).toBe(0);
  await b.open(THESIS);
  expect(picks).toEqual(["read"]);
  // Sign-out in one tab forgets every folder in all of them.
  await a.open(THESIS);
  await a.forgetAll();
  await vi.waitFor(() => expect(b.isOpen("c1")).toBe(false));
  expect(a.isOpen("c1")).toBe(false);
  expect(store.records.size).toBe(0);
  // Another person's messages are not obeyed.
  await b.setUser("u2");
  await b.known([THESIS]);
  await b.open(THESIS);
  a.close("c1");
  await new Promise((r) => setTimeout(r, 10));
  expect(b.isOpen("c1")).toBe(true);
});

test("other_peoples_records_are_deleted_on_set_user", async () => {
  const handle = thesis().handle;
  const record = (userId: string, connectionId: string) => ({ key: `${userId}:${connectionId}`, userId, connectionId, handle, name: "thesis", savedAt: 0 });
  const store = memoryStore([record("u1", "c1"), record("u1", "c2"), record("u2", "c9")]);
  const b = bridge(fakeServer(), { store });
  await b.setUser("u1");
  expect([...store.records.keys()].sort()).toEqual(["u1:c1", "u1:c2"]);
  // known() drops the records of folders the person no longer has.
  await b.known([THESIS]);
  expect([...store.records.keys()]).toEqual(["u1:c1"]);
  await b.setUser(null);
  expect(store.records.size).toBe(0);
});

test("a_large_result_is_cut_to_fit_and_a_413_says_so", async () => {
  const lines = Array.from({ length: 4000 }, (_, i) => `${i}: ${"é".repeat(40)} "quoted"`).join("\n");
  const runner: Runner = { run: async () => ({ ok: true, output: lines, note: "lines 1 to 4000, 200.0 KB" }) };
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const b = bridge(s, { runner });
  await b.adopt(THESIS, thesis().handle);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  const body = s.results[0];
  const size = new TextEncoder().encode(JSON.stringify(body)).length;
  expect(size).toBeLessThanOrEqual(100_000);
  expect(size).toBeGreaterThan(95_000);
  expect(body.output.endsWith('"quoted"\n(The rest was cut to fit.)')).toBe(true);
  expect(lines.startsWith(body.output.slice(0, -"\n(The rest was cut to fit.)".length))).toBe(true);
  // The server refuses the body as too large: one short result says so.
  const t = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  t.resultErrors = [413];
  const c = bridge(t, { runner });
  await c.adopt(THESIS, thesis().handle);
  c.observe(running(), "chat1");
  await vi.waitFor(() => expect(t.results).toHaveLength(2));
  expect(t.results[1]).toEqual({ generationId: "g1", ok: false, output: "The result was too large to send.", tab: t.claims[0].tab });
  expect(t.rows[0].done).toBe(true);
});

test("a_failed_post_is_retried_three_times", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  // Lets promises settle without moving the faked clock.
  const until = async (done: () => boolean) => {
    for (let i = 0; i < 200 && !done(); i++) await new Promise((r) => setImmediate(r));
    expect(done()).toBe(true);
  };
  try {
    const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    s.resultErrors = [0, 502, 503, 0];
    const b = bridge(s);
    await b.adopt(THESIS, thesis().handle);
    b.observe(running(), "chat1");
    await until(() => s.results.length === 1);
    await vi.advanceTimersByTimeAsync(999);
    expect(s.results).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(s.results).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(3000);
    expect(s.results).toHaveLength(3);
    await vi.advanceTimersByTimeAsync(9000);
    expect(s.results).toHaveLength(4);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(s.results).toHaveLength(4);
    expect(s.rows[0].done).toBe(false);
    // A 5xx and then success: two posts. A 409 is final at once.
    const t = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    t.resultErrors = [500];
    const c = bridge(t);
    await c.adopt(THESIS, thesis().handle);
    c.observe(running(), "chat1");
    await until(() => t.results.length === 1);
    await vi.advanceTimersByTimeAsync(1000);
    expect(t.results).toHaveLength(2);
    expect(t.rows[0].done).toBe(true);
    const u = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
    u.resultErrors = [409];
    const d = bridge(u);
    await d.adopt(THESIS, thesis().handle);
    d.observe(running(), "chat1");
    await until(() => u.results.length === 1);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(u.results).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

test("reset_keeps_stored_handles", async () => {
  const f = thesis();
  const { b, store, picks } = await remembered(f);
  await b.open(THESIS);
  b.setOffer("k", "done");
  b.reset();
  expect(b.isOpen("c1")).toBe(false);
  expect(b.offer("k")).toBeUndefined();
  expect(store.records.has("u1:c1")).toBe(true);
  await b.known([THESIS]);
  await b.open(THESIS);
  expect(picks).toEqual([]);
  expect(b.isOpen("c1")).toBe(true);
});

test("a_disposed_bridge_stops_listening_and_start_listens_again", async () => {
  const channel = channels();
  const store = memoryStore();
  let changes = 0;
  const a = bridge(fakeServer(), { store, channel });
  const b = bridge(fakeServer(), { store, channel, changed: () => changes++ });
  const f = thesis();
  await a.adopt(THESIS, thesis().handle);
  await b.adopt(THESIS, f.handle);
  b.dispose();
  expect(b.isOpen("c1")).toBe(false);
  // Neither another tab's message nor the page being shown reaches it any more.
  await b.adopt(THESIS, f.handle);
  const before = changes;
  const asked = vi.spyOn(f, "queryPermission");
  a.close("c1");
  document.dispatchEvent(new Event("visibilitychange"));
  await new Promise((r) => setTimeout(r, 10));
  expect(changes).toBe(before);
  expect(asked).not.toHaveBeenCalled();
  expect(b.isOpen("c1")).toBe(true);
  b.start();
  b.start();
  a.close("c1");
  await vi.waitFor(() => expect(b.isOpen("c1")).toBe(false));
  expect(changes).toBe(before + 1);
});

const EDIT = { tool: "edit", arguments: { path: "a.tex", old_text: "claim", new_text: "change" } };
const CHANGE_CONNECTION = [{ id: "c1", kind: "folder", name: "thesis", mode: "change", folder: "thesis" }];

test("a_claimed_change_is_given_back_when_access_is_lost_and_runs_after_open", async () => {
  // Write access goes away as the file is about to be written.
  const f: FakeFolder = thesis({
    onRequest: () => "granted" as PermissionState,
    onOp: (op: string) => {
      if (op === "createWritable" && lose) {
        lose = false;
        f.permission.readwrite = "prompt";
      }
    },
  });
  let lose = true;
  let clock = 0;
  const s = fakeServer([EDIT], CHANGE_CONNECTION);
  const b = bridge(s, { now: () => clock });
  await b.setUser("u1");
  await b.adopt(CHANGING, f.handle);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.releases).toHaveLength(1));
  expect(s.releases[0]).toEqual({ generationId: "g1", tab: s.claims[0].tab, release: true });
  await vi.waitFor(() => expect(s.rows[0].claimedBy).toBeNull());
  expect(s.results).toEqual([]);
  expect(read(f, "a.tex")).toBe("from the claim\n");
  expect(b.isOpen("c1")).toBe(false);
  clock = 2_000;
  expect(b.waiting("g1", "call_1")).toMatchObject({ connection: "thesis", tool: "edit" });
  // The Open card works for the rest of the call's time.
  await b.open(CHANGING);
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  expect(s.results[0]).toMatchObject({ ok: true, output: "Edited a.tex: +1 −1 lines." });
  expect(read(f, "a.tex")).toBe("from the change\n");
  expect(b.waiting("g1", "call_1")).toBeUndefined();
});

test("a_folder_closed_or_opened_for_reading_before_the_last_step_gives_the_call_back", async () => {
  type Bridge = ReturnType<typeof bridge>;
  const meanwhile: ((b: Bridge, f: FakeFolder) => unknown)[] = [(b) => b.close("c1"), (b, f) => b.adopt(THESIS, f.handle), (_b, f) => (f.permission.readwrite = "prompt")];
  for (const happens of meanwhile) {
    const f = thesis();
    const s = fakeServer([EDIT], CHANGE_CONNECTION);
    let commits: boolean[] = [];
    const b: Bridge = bridge(s, {
      runner: {
        run: async (_job, { commit }) => {
          await happens(b, f);
          commits.push(await commit());
          return { ok: false, output: "Stopped before anything was changed." };
        },
      },
    });
    await b.adopt(CHANGING, f.handle);
    b.observe(running(), "chat1");
    await vi.waitFor(() => expect(s.releases).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 20));
    expect(commits).toEqual([false]);
    expect(s.claims).toHaveLength(1);
    expect(s.results).toEqual([]);
    expect(s.rows[0].claimedBy).toBeNull();
  }
});

test("a_folder_opened_for_reading_while_the_claim_is_on_its_way_runs_no_change", async () => {
  const f = thesis();
  const s = fakeServer([EDIT], CHANGE_CONNECTION);
  const runs: unknown[] = [];
  const b = bridge(s, { runner: { run: async (job) => (runs.push(job), { ok: true, output: "" }) } });
  await b.adopt(CHANGING, f.handle);
  const request = s.api.request;
  s.api.request = async (path: string, options: any = {}) => {
    const answer = await request(path, options);
    if (path.endsWith("/claim") && !options.body.release) await b.adopt(THESIS, f.handle);
    return answer;
  };
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.releases).toHaveLength(1));
  await new Promise((r) => setTimeout(r, 20));
  expect(runs).toEqual([]);
  expect(s.results).toEqual([]);
});

test("what_was_read_from_a_folder_closed_meanwhile_is_not_sent", async () => {
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  const f = thesis({ onOp: (op: string) => op === "getFile" && b.close("c1") });
  const b = bridge(s);
  await b.adopt(THESIS, f.handle);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.releases).toHaveLength(1));
  await new Promise((r) => setTimeout(r, 20));
  expect(s.results).toEqual([]);
});

test("a_change_past_its_commit_point_is_never_given_back", async () => {
  const s = fakeServer([EDIT], CHANGE_CONNECTION);
  const b: ReturnType<typeof bridge> = bridge(s, {
    runner: {
      run: async (_job, { commit }) => {
        const go = await commit();
        b.close("c1");
        return { ok: go, output: "Edited a.tex: +1 −1 lines." };
      },
    },
  });
  await b.adopt(CHANGING, thesis().handle);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  expect(s.results[0].ok).toBe(true);
  expect(s.releases).toEqual([]);
});

test("a_call_opened_again_while_it_is_given_back_runs", async () => {
  const f = thesis();
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  let first = true;
  const b: ReturnType<typeof bridge> = bridge(s, {
    runner: {
      run: async () => {
        if (first) {
          first = false;
          b.close("c1");
        }
        return { ok: true, output: "1: from the claim" };
      },
    },
  });
  await b.adopt(THESIS, f.handle);
  const request = s.api.request;
  s.api.request = async (path: string, options: any = {}) => {
    // The person opens the folder before the server has taken the call back.
    if (options.body?.release) await b.adopt(THESIS, f.handle);
    return request(path, options);
  };
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  expect(s.claims).toHaveLength(2);
  expect(s.releases).toHaveLength(1);
});

test("signing_out_while_a_call_runs_leaves_no_card_and_sends_nothing", async () => {
  const s = fakeServer([{ tool: "read", arguments: { path: "a.tex" } }]);
  let clock = 0;
  const b: ReturnType<typeof bridge> = bridge(s, {
    now: () => clock,
    runner: {
      run: async () => {
        await b.forgetAll();
        return { ok: true, output: "1: from the claim" };
      },
    },
  });
  await b.adopt(THESIS, thesis().handle);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.releases).toHaveLength(1));
  await new Promise((r) => setTimeout(r, 20));
  clock = 5_000;
  expect(s.results).toEqual([]);
  expect(b.waiting("g1", "call_1")).toBeUndefined();
});

test("a_change_runs_only_after_its_claim_is_renewed", async () => {
  const f = thesis();
  const s = fakeServer([{ tool: "edit", arguments: { path: "a.tex", old_text: "claim", new_text: "change" } }], [{ id: "c1", kind: "folder", name: "thesis", mode: "change", folder: "thesis" }]);
  const b = bridge(s);
  await b.adopt(CHANGING, f.handle);
  b.observe(running(), "chat1");
  await vi.waitFor(() => expect(s.results).toHaveLength(1));
  // One claim to start, one more just before the file is written.
  expect(s.claims).toHaveLength(2);
  expect(s.results[0]).toMatchObject({ ok: true, output: "Edited a.tex: +1 −1 lines.", detail: "+1 −1" });
  expect(read(f, "a.tex")).toBe("from the change\n");
  // Closed before its commit point, a change does not go ahead.
  const g = thesis();
  const t = fakeServer([EDIT], CHANGE_CONNECTION);
  const c = bridge(t);
  await c.adopt(CHANGING, g.handle);
  // The server refuses the renewal: the reply was stopped, or the folder set to Read.
  const request = t.api.request;
  t.api.request = async (path: string, options: any = {}) => {
    if (path.endsWith("/claim") && t.claims.length === 1) t.connections = [{ ...CHANGE_CONNECTION[0], mode: "read" }];
    return request(path, options);
  };
  c.observe(running(), "chat1");
  await vi.waitFor(() => expect(t.results).toHaveLength(1));
  expect(t.results[0]).toMatchObject({ ok: false, output: "Stopped before anything was changed." });
  expect(t.claims).toHaveLength(2);
  expect(read(g, "a.tex")).toBe("from the claim\n");
  // A change call for a folder opened for reading waits for Open, which asks for write access.
  const h = thesis();
  const u = fakeServer([{ tool: "write", arguments: { path: "n.md", content: "x" } }]);
  const d = bridge(u);
  await d.adopt(THESIS, h.handle);
  d.observe(running(), "chat1");
  await new Promise((r) => setTimeout(r, 20));
  expect(u.claims).toEqual([]);
  // A folder switched to Read since it was opened for changes: the server refuses the claim,
  const x = fakeServer([EDIT]);
  const y = bridge(x);
  await y.adopt(CHANGING, thesis().handle);
  y.observe(running(), "chat1");
  await vi.waitFor(() => expect(x.claims).toHaveLength(1));
  await new Promise((r) => setTimeout(r, 20));
  expect(x.results).toEqual([]);
  y.dispose();
  // and this tab refuses the change itself all the same.
  const k = thesis();
  const v = fakeServer([EDIT]);
  v.checksMode = false;
  const e = bridge(v);
  await e.adopt(CHANGING, k.handle);
  await e.known([THESIS]);
  e.observe(running(), "chat1");
  await vi.waitFor(() => expect(v.results).toHaveLength(1));
  expect(v.results[0]).toMatchObject({ ok: false, output: "thesis is set to Read, so its files cannot be changed. The person can change that under Compute › Folders." });
  expect(read(k, "a.tex")).toBe("from the claim\n");
});
