// The chat store's send and operation bookkeeping against a fake server: the
// stream sequences api/src/lib.rs writes (meta, reasoning, delta, tool, done,
// error), stopping, reconnecting after a dropped stream, regenerate and edit, and
// leaving a temporary chat.

import { chatPage } from "@/lib/chat-page";
import { afterEach, describe, expect, it, vi } from "vitest";
import { NOT_MODIFIED, type StreamEvent, type Validator } from "@/lib/api";
import { ChatStore, routeOf } from "./store";
import { withPicked } from "./build-view";
import type { Conversation, Message } from "./types";

type Call = { path: string; method: string; body?: any; validator?: Validator };
type Handler = (call: Call) => unknown;

class HttpError extends Error {
  constructor(
    message: string,
    public status: number,
  ) {
    super(message);
  }
}

/** A stream the test feeds event by event, or ends with an error. */
function channel() {
  const queue: (StreamEvent | Error | null)[] = [];
  let wake: (() => void) | null = null;
  const push = (item: StreamEvent | Error | null) => {
    queue.push(item);
    wake?.();
  };
  async function* events(): AsyncGenerator<StreamEvent> {
    for (;;) {
      if (!queue.length) await new Promise<void>((r) => (wake = r));
      wake = null;
      const item = queue.shift()!;
      if (item === null) return;
      if (item instanceof Error) throw item;
      yield item;
    }
  }
  return { send: (event: string, data: any = {}) => push({ event, data } as StreamEvent), end: () => push(null), fail: (e: Error) => push(e), events };
}

function setup(handlers: Record<string, Handler>, stream = channel()) {
  const calls: Call[] = [];
  const sent: string[] = [];
  const api = {
    request: vi.fn(async (path: string, opts: any = {}) => {
      const call = { path, method: opts.method || "GET", body: opts.body, validator: opts.validator };
      calls.push(call);
      const handler = handlers[`${call.method} ${path}`];
      if (!handler) throw new HttpError(`no handler for ${call.method} ${path}`, 500);
      return handler(call);
    }),
    send: vi.fn(async (path: string) => {
      sent.push(path);
    }),
  };
  const go = vi.fn();
  const toast = vi.fn();
  const chats = { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() };
  const store = new ChatStore({ api: api as never, readEvents: (() => stream.events()) as never, toast, go, chats });
  store.setCatalog({ models: [{ id: "m1", name: "Model One" } as never] });
  store.setRoute(routeOf("/"));
  stores.push(store);
  return { store, api, calls, sent, go, toast, chats, stream };
}
const stores: ChatStore[] = [];
afterEach(() => {
  stores.splice(0).forEach((s) => s.dispose());
  vi.useRealTimers();
});

const conversation = (over: Partial<Conversation> = {}): Conversation => ({ id: "c1", title: "Hello", model: "m1", messages: [], ...over }) as Conversation;
const flush = () => new Promise((r) => setTimeout(r, 0));
async function until(check: () => boolean, tries = 50) {
  for (let i = 0; i < tries && !check(); i++) await flush();
  expect(check()).toBe(true);
}
const done = (content: string): Message[] => [
  { id: "u1", role: "user", content: "Hello", status: "completed" },
  { id: "a1", role: "assistant", content, status: "completed" },
];

describe("when the session ends", () => {
  it("forgets which traces were open, their filters, the chosen workers and the code shown for drawings", async () => {
    const { showsCode, toggleDrawing } = await import("./rendered");
    const { store } = setup({});
    store.views.traceFilters.set("a1", "files");
    store.views.openTraces.add("a1");
    store.views.workers.set("step-1", 2);
    toggleDrawing("mermaid", "graph TD; a-->b");
    expect(showsCode("mermaid", "graph TD; a-->b")).toBe(true);
    store.dispose();
    expect(store.views.traceFilters.size + store.views.openTraces.size + store.views.workers.size).toBe(0);
    expect(showsCode("mermaid", "graph TD; a-->b")).toBe(false);
  });

  it("drops what was set up for a new chat and typed into Steer", async () => {
    const { startAutoDraft } = await import("./tools-draft");
    const { chatDraft } = await import("@/lib/chat/chat-draft");
    const { steerDraft } = await import("./steer-draft");
    const { store } = setup({});
    startAutoDraft();
    chatDraft.setProject("p1");
    chatDraft.setCollections(["c1"]);
    steerDraft.text = "use the other cluster";
    store.dispose();
    // The next person on this page starts a chat with Auto off and nothing picked.
    expect(chatDraft.get()).toEqual({ project: null, collections: [], card: null, intent: null });
    expect(steerDraft.text).toBe("");
    const applied: unknown[] = [];
    const { applyToolsDraft } = await import("./tools-draft");
    const { api } = await import("@/lib/api");
    const request = vi.spyOn(api, "request").mockImplementation(async (...args: unknown[]) => {
      applied.push(args);
      return {} as never;
    });
    await applyToolsDraft("c9");
    request.mockRestore();
    expect(JSON.stringify(applied)).not.toContain('"auto":true');
  });
});

describe("sending from the home screen", () => {
  it("sends nothing when the connections switched off for the new chat cannot be saved, and saves them before the retry", async () => {
    const { api: shared } = await import("@/lib/api");
    const { clearHeldTools, setToolsDraft, toolsDraft } = await import("./tools-draft");
    const patches: unknown[] = [];
    let down = true;
    const request = vi.spyOn(shared, "request").mockImplementation(async (_path: string, init: any = {}) => {
      if (init.method === "PATCH") {
        patches.push(init.body);
        if (down && init.body.connectionId) throw new HttpError("Service Unavailable", 503);
      }
      return {} as never;
    });
    try {
      const { store, calls, toast, stream } = setup({
        "POST /api/conversations": () => ({ conversation: conversation() }),
        "POST /api/conversations/c1/messages": () => ({ body: null }),
        "GET /api/conversations/c1": () => ({ conversation: conversation() }),
      });
      setToolsDraft({ auto: true, off: new Set(["conn-1"]) });
      store.draft = "Hello";
      await store.send("Hello");
      await until(() => store.draft === "Hello");
      expect(calls.some((c) => c.path.endsWith("/messages"))).toBe(false);
      expect(patches).toEqual([{ connectionId: "conn-1", on: false }]);
      expect(store.error || toast.mock.calls.join(" ")).toMatch(/could not be saved, so nothing was sent/);
      // A new draft starts clean; the choices stay with the chat they were made for.
      expect(toolsDraft()).toEqual({ off: new Set(), auto: false });

      down = false;
      patches.length = 0;
      const retry = store.send("Hello");
      await until(() => calls.some((c) => c.path.endsWith("/messages")));
      expect(patches).toEqual([{ connectionId: "conn-1", on: false }, { auto: true }]);
      stream.send("done", { status: "completed" });
      await retry;
    } finally {
      request.mockRestore();
      clearHeldTools();
    }
  });

  it("sets a chat still being created up as it was drafted, and leaves the next draft alone", async () => {
    const { api: shared } = await import("@/lib/api");
    const { chatDraft } = await import("./chat-draft");
    const puts: { path: string; body: unknown }[] = [];
    const request = vi.spyOn(shared, "request").mockImplementation(async (path: string, init: any = {}) => {
      if (init.method === "PUT") puts.push({ path, body: init.body });
      return {} as never;
    });
    let create: (() => void) | undefined;
    try {
      const { store, calls, stream } = setup({
        "POST /api/conversations": () => new Promise((done) => (create = () => done({ conversation: conversation() }))),
        "PUT /api/conversations/c1/browser": () => ({ on: true }),
        "POST /api/conversations/c1/messages": () => ({ body: null }),
        "GET /api/conversations/c1": () => ({ conversation: conversation() }),
      });
      chatDraft.setProject("p-a");
      chatDraft.setCollections(["k-a"]);
      store.code.setStart({ sha: "a1" });
      await store.toggleBrowser();
      const sending = store.send("Hello");
      await until(() => !!create);
      // While the server creates it, the person drafts another chat, in another project.
      store.newChat();
      chatDraft.setProject("p-b");
      chatDraft.setCollections(["k-b"]);
      store.code.setStart({ sha: "b2" });
      await store.toggleBrowser();
      create!();
      await until(() => calls.some((c) => c.path.endsWith("/messages")));
      expect(puts).toEqual(
        expect.arrayContaining([
          { path: "/api/conversations/c1/project", body: { projectId: "p-a" } },
          { path: "/api/conversations/c1/knowledge", body: { collectionIds: ["k-a"] } },
          { path: "/api/conversations/c1/code/start", body: { sha: "a1" } },
        ]),
      );
      expect(calls).toContainEqual(expect.objectContaining({ path: "/api/conversations/c1/browser", method: "PUT", body: { on: true } }));
      expect(chatDraft.get()).toMatchObject({ project: "p-b", collections: ["k-b"] });
      expect(store.code.start()).toEqual({ sha: "b2" });
      expect(store.browserDraft).toBe(true);
      stream.send("done", { status: "completed" });
      await sending;
    } finally {
      request.mockRestore();
      chatDraft.reset();
    }
  });

  it("sends nothing while the chat in the address is still opening, and makes no other chat", async () => {
    const { store, calls } = setup({ "GET /api/conversations/c9": () => new Promise(() => {}) });
    // A notebook's chat, still loading: neither the composer nor a question goes anywhere.
    store.setRoute(routeOf("/projects/p1/notebook/c9"));
    store.draft = "Hello";
    await store.send("Hello");
    expect(await store.say("c9", "Which models were tried?")).toBe(false);
    // The notebook before it has a chat at all.
    store.setRoute(routeOf("/projects/p1/notebook"));
    await store.send("Hello");
    expect(store.ready).toBe(false);
    expect(calls.filter((c) => c.method === "POST")).toEqual([]);
    expect(store.draft).toBe("Hello");
  });

  it("gives a refused button message back without touching the composer's picks and draft", async () => {
    const refused = () => Promise.reject(Object.assign(new Error("Your account allows 1 response at once."), { status: 429 }));
    const { store } = setup({
      "GET /api/conversations/c1": () => ({ conversation: conversation({ messages: done("Hi there") }) }),
      "POST /api/conversations/c1/messages": refused,
    });
    store.setRoute(routeOf("/chat/c1"));
    await until(() => store.active?.id === "c1");
    const picks = [{ id: "k1" }] as never;
    store.picked = picks;
    await store.say("c1", "A suggested question");
    await until(() => store.draft !== "");
    expect(store.draft).toBe("A suggested question");
    expect(store.picked).toBe(picks);
    // With a draft begun, a card's follow-up goes back on its card.
    store.draft = "My own words";
    await store.followUp("card", "c1", "The workspace is on. Go ahead.");
    await until(() => store.heldFollowUps.has("card"));
    expect(store.heldFollowUps.get("card")).toEqual({ conversation: "c1", text: "The workspace is on. Go ahead." });
    expect(store.draft).toBe("My own words");
    expect(store.picked).toBe(picks);
  });

  it("creates the chat, streams the reply and settles on the saved one", async () => {
    const { store, calls, go, chats, stream } = setup({
      "POST /api/conversations": () => ({ conversation: conversation() }),
      "POST /api/conversations/c1/messages": () => ({ body: null }),
      "GET /api/conversations/c1": () => ({ conversation: conversation({ messages: done("Hi there") }) }),
    });
    store.draft = "Hello";
    const sending = store.send("Hello");
    await until(() => calls.some((c) => c.path.endsWith("/messages")));
    expect(go).toHaveBeenCalledWith("/chat/c1", true);
    expect(store.route).toEqual({ page: "chat", id: "c1" });
    expect(store.draft).toBe("");
    expect(store.streaming).toBe(true);
    const post = calls.find((c) => c.path.endsWith("/messages"))!;
    expect(post.body).toMatchObject({ content: "Hello", model: "m1", attachmentIds: [] });

    stream.send("meta", { messageId: "a1", userMessageId: "u1", generationId: "g1", settings: { model: "m1" }, resolvedModel: "m1" });
    stream.send("reasoning", { content: "Thinking. " });
    stream.send("delta", { content: "Hi " });
    stream.send("tool", { id: "t1", kind: "tool", name: "search", status: "running" });
    stream.send("tool", { id: "t1", kind: "tool", name: "search", status: "completed" });
    stream.send("delta", { content: "there" });
    await until(() => store.active?.messages?.[1]?.content === "Hi there");
    const reply = store.active!.messages[1]!;
    expect(reply).toMatchObject({ id: "a1", status: "streaming", reasoningContent: "Thinking. " });
    expect(reply.activity).toHaveLength(1);
    expect(reply.activity![0]!.status).toBe("completed");
    expect(store.active!.messages[0]!.id).toBe("u1");

    stream.send("done", { status: "completed" });
    await sending;
    expect(store.streaming).toBe(false);
    expect(store.operations.size).toBe(0);
    expect(store.active!.messages[1]).toMatchObject({ content: "Hi there", status: "completed" });
    expect(chats.upsert).toHaveBeenCalled();
  });

  it("puts the draft back when the server refuses the message", async () => {
    const { store } = setup({
      "POST /api/conversations": () => {
        throw new HttpError("Daily request limit reached.", 429);
      },
    });
    await store.send("Hello");
    expect(store.draft).toBe("Hello");
    expect(store.error).toBe("Daily request limit reached.");
    expect(store.streaming).toBe(false);
  });

  it("shows a stream error on the reply", async () => {
    const { store, stream } = setup({
      "POST /api/conversations": () => ({ conversation: conversation() }),
      "POST /api/conversations/c1/messages": () => ({ body: null }),
      "GET /api/conversations/c1": () => ({
        conversation: conversation({ messages: [done("")[0]!, { id: "a1", role: "assistant", content: "", status: "error", errorMessage: "The model went away." }] }),
      }),
    });
    const sending = store.send("Hello");
    await flush();
    stream.send("meta", { messageId: "a1", generationId: "g1" });
    stream.send("error", { message: "The model went away." });
    await sending;
    expect(store.active!.messages[1]).toMatchObject({ status: "error", errorMessage: "The model went away." });
    expect(store.streaming).toBe(false);
  });
});

describe("an open chat", () => {
  async function opened(handlers: Record<string, Handler>, messages = done("First answer")) {
    let saved = conversation({ messages });
    const t = setup({ "GET /api/conversations/c1": () => ({ conversation: structuredClone(saved) }), ...handlers });
    t.store.setRoute(routeOf("/chat/c1"));
    await until(() => !t.store.loadingChat && !!t.store.active);
    return { ...t, save: (c: Conversation) => (saved = c) };
  }

  it("stops a reply with its generation id", async () => {
    const t = await opened({
      "POST /api/conversations/c1/messages": () => ({ body: null }),
      "POST /api/conversations/c1/stop": () => ({
        conversation: conversation({ messages: [...done("First answer"), { id: "u2", role: "user", content: "More", status: "completed" }, { id: "a2", role: "assistant", content: "Par", status: "cancelled" }] }),
      }),
    });
    const sending = t.store.send("More");
    await flush();
    t.stream.send("meta", { messageId: "a2", userMessageId: "u2", generationId: "g2" });
    t.stream.send("delta", { content: "Par" });
    await until(() => t.store.active?.messages?.[3]?.content === "Par");
    await t.store.stopCurrent();
    const stop = t.calls.find((c) => c.path.endsWith("/stop"))!;
    expect(stop.body).toEqual({ generationId: "g2" });
    expect(t.store.streaming).toBe(false);
    expect(t.store.active!.messages[3]!.status).toBe("cancelled");
    t.stream.end();
    await sending;
  });

  it("gives a note the reply never read back to its own chat, once, not to the chat on screen", async () => {
    const finished = [...done("First answer"), { id: "u2", role: "user", content: "More", status: "completed" }, { id: "a2", role: "assistant", content: "Done", status: "completed" }] as Message[];
    const t = await opened({
      "POST /api/conversations/c1/messages": () => ({ body: null }),
      "POST /api/conversations/c1/steer": () => ({}),
      "GET /api/conversations/c2": () => ({ conversation: conversation({ id: "c2", title: "Other" }) }),
    });
    const sending = t.store.send("More");
    await flush();
    t.stream.send("meta", { messageId: "a2", userMessageId: "u2", generationId: "g2" });
    await t.store.steer("Use the newer data");
    // The person goes to another chat and types there while the first one finishes.
    t.store.setRoute(routeOf("/chat/c2"));
    await until(() => t.store.active?.id === "c2");
    t.store.draft = "Half a thought";
    t.save(conversation({ messages: finished }));
    t.stream.send("done", { status: "completed" });
    t.stream.end();
    await sending;
    await until(() => !t.store.operations.has("c1"));
    expect(t.store.draft).toBe("Half a thought");
    // Back in the first chat, the note is in its composer, and only the once.
    t.store.draft = "";
    t.store.setRoute(routeOf("/chat/c1"));
    await until(() => t.store.active?.id === "c1" && !t.store.loadingChat);
    expect(t.store.draft).toBe("Use the newer data");
    t.store.draft = "";
    t.store.setRoute(routeOf("/chat/c2"));
    await until(() => t.store.active?.id === "c2");
    t.store.setRoute(routeOf("/chat/c1"));
    await until(() => t.store.active?.id === "c1" && !t.store.loadingChat);
    expect(t.store.draft).toBe("");
  });

  it("reconnects to the saved reply after the stream drops", async () => {
    const t = await opened({ "POST /api/conversations/c1/messages": () => ({ body: null }) });
    const sending = t.store.send("More");
    await flush();
    t.stream.send("meta", { messageId: "a2", userMessageId: "u2", generationId: "g2" });
    t.stream.send("delta", { content: "Half" });
    await until(() => t.store.active?.messages?.[3]?.content === "Half");
    // The server kept writing while the connection was down.
    t.save(conversation({ messages: [...done("First answer"), { id: "u2", role: "user", content: "More", status: "completed" }, { id: "a2", role: "assistant", content: "Half and the rest", status: "completed" }] }));
    t.stream.fail(new TypeError("network error"));
    await sending;
    expect(t.store.streaming).toBe(false);
    expect(t.store.active!.messages[3]).toMatchObject({ content: "Half and the rest", status: "completed" });
  });

  it("retries and edits a reply Auto chose with only what the API takes", async () => {
    // A reply Auto chose keeps which model and why; none of that goes back with a new version.
    const auto = { model: "glm", resolvedModel: "glm", auto: true, autoWhy: { reason: "fresh", candidates: 8 }, temperature: 0.2 };
    const messages: Message[] = [
      { id: "u1", role: "user", content: "Hello", status: "completed" },
      { id: "a1", role: "assistant", content: "Hi", status: "completed", settings: auto },
    ];
    const allowed = ["content", "model", "attachmentIds", "systemPrompt", "temperature", "topP", "maxTokens", "reasoningEffort", "regenerateMessageId", "editMessageId"];
    for (const [mode, id] of [["regenerate", "a1"], ["edit", "u1"]] as const) {
      const t = await opened({ "POST /api/conversations/c1/messages": () => ({ body: null }) }, structuredClone(messages));
      const sending = t.store.forkAndSend(id, mode, "Hello again");
      await until(() => t.calls.some((c) => c.path.endsWith("/messages")));
      const body = t.calls.find((c) => c.path.endsWith("/messages"))!.body as Record<string, unknown>;
      expect(Object.keys(body).filter((key) => body[key] !== undefined && !allowed.includes(key))).toEqual([]);
      t.stream.send("done", { status: "completed" });
      await sending;
    }
  });

  it("regenerates a reply in place", async () => {
    const t = await opened({ "POST /api/conversations/c1/messages": () => ({ body: null }) });
    const sending = t.store.forkAndSend("a1", "regenerate");
    await until(() => t.calls.some((c) => c.path.endsWith("/messages")));
    const post = t.calls.find((c) => c.path.endsWith("/messages"))!;
    expect(post.body).toMatchObject({ content: "", regenerateMessageId: "a1" });
    expect(t.store.active!.messages.map((m) => m.role)).toEqual(["user", "assistant"]);
    expect(t.store.active!.messages[1]!.status).toBe("pending");
    t.save(conversation({ messages: done("Second answer") }));
    t.stream.send("meta", { messageId: "a1b", generationId: "g3" });
    t.stream.send("delta", { content: "Second answer" });
    t.stream.send("done", { status: "completed" });
    await sending;
    expect(t.store.active!.messages[1]!.content).toBe("Second answer");
  });

  it("edits a message and resends it", async () => {
    const t = await opened({ "POST /api/conversations/c1/messages": () => ({ body: null }) });
    const sending = t.store.forkAndSend("u1", "edit", "Hello again");
    await until(() => t.calls.some((c) => c.path.endsWith("/messages")));
    const post = t.calls.find((c) => c.path.endsWith("/messages"))!;
    expect(post.body).toMatchObject({ content: "Hello again", editMessageId: "u1" });
    expect(t.store.active!.messages[0]!.content).toBe("Hello again");
    expect(t.store.active!.messages).toHaveLength(2);
    t.stream.end();
    t.save(conversation({ messages: [{ ...done("")[0]!, content: "Hello again" }, { id: "a9", role: "assistant", content: "Ok", status: "completed" }] }));
    await sending;
    expect(t.store.streaming).toBe(false);
  });

  it("picks the chat's own model when the model list arrives after the chat", async () => {
    const api = { request: vi.fn(async () => ({ conversation: conversation({ model: "m2" }) })), send: vi.fn() };
    const store = new ChatStore({ api: api as never, readEvents: (() => channel().events()) as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
    stores.push(store);
    store.setRoute(routeOf("/chat/c1"));
    await until(() => !store.loadingChat && !!store.active);
    expect(store.active?.model).toBe("m2");
    store.setCatalog({ models: [{ id: "m1", name: "Model One" }, { id: "m2", name: "Model Two" }] as never });
    expect(store.model).toBe("m2");
    // A later refresh of the list leaves the picker alone.
    store.model = "m1";
    store.setCatalog({ models: [{ id: "m1", name: "Model One" }, { id: "m2", name: "Model Two" }] as never });
    expect(store.model).toBe("m1");
  });

  it("leaves a watched chat alone while the server says it has not changed", async () => {
    const writing = conversation({ activeGenerationId: "g1", messages: [done("")[0]!, { id: "a1", role: "assistant", content: "Half", status: "streaming" }] });
    let saved = { tag: '"v1"', conversation: writing };
    const t = setup({
      "GET /api/conversations/c1": ({ validator }) => {
        if (!validator) return { conversation: structuredClone(saved.conversation) };
        if (validator.tag === saved.tag) return NOT_MODIFIED;
        validator.tag = saved.tag;
        return { conversation: structuredClone(saved.conversation) };
      },
    });
    t.store.setRoute(routeOf("/chat/c1"));
    await until(() => t.store.operations.has("c1"));
    await t.store.reconcileConversation("c1");
    let emits = 0;
    t.store.subscribe(() => emits++);
    await t.store.reconcileConversation("c1");
    expect(t.calls.at(-1)!.validator!.tag).toBe('"v1"');
    expect(emits).toBe(0);
    expect(t.store.operations.has("c1")).toBe(true);
    // The reply finished: a new version, shown at once.
    saved = { tag: '"v2"', conversation: conversation({ messages: done("Whole") }) };
    await t.store.reconcileConversation("c1");
    expect(emits).toBeGreaterThan(0);
    expect(t.store.operations.has("c1")).toBe(false);
    expect(t.store.active!.messages[1]!.content).toBe("Whole");
  });

  it("backs off watching a shared chat while nothing changes", async () => {
    vi.useFakeTimers();
    const t = setup({
      "GET /api/conversations/s1": () => {
        throw new HttpError("Not found", 404);
      },
      "GET /api/shared/s1": ({ validator }) => {
        if (validator?.tag === '"s1"') return NOT_MODIFIED;
        if (validator) validator.tag = '"s1"';
        return { conversation: conversation({ id: "s1", messages: done("Theirs") }), share: { scope: "link", ownerName: "Ana" } };
      },
    });
    t.store.setRoute(routeOf("/chat/s1"));
    await vi.waitFor(() => expect(t.store.shared).toBeTruthy());
    const polls = () => t.calls.filter((c) => c.path === "/api/shared/s1" && c.validator).length;
    await vi.advanceTimersByTimeAsync(4000);
    expect(polls()).toBe(1);
    await vi.advanceTimersByTimeAsync(8000);
    expect(polls()).toBe(2);
    // Not modified: the next look waits twice as long.
    await vi.advanceTimersByTimeAsync(8000);
    expect(polls()).toBe(2);
    await vi.advanceTimersByTimeAsync(8000);
    expect(polls()).toBe(3);
  });

  it("shows a changed owner name or audience of a shared chat, and refetches its Source Checks", async () => {
    vi.useFakeTimers();
    let owner = "Ana";
    const t = setup({
      "GET /api/conversations/s1": () => {
        throw new HttpError("Not found", 404);
      },
      "GET /api/shared/s1": () => ({ conversation: conversation({ id: "s1", messages: done("Theirs") }), share: { scope: "link", ownerName: owner } }),
    });
    const invalidateQueries = vi.fn(async () => {});
    (t.store as any).options.queries = { invalidateQueries };
    t.store.setRoute(routeOf("/chat/s1"));
    await vi.waitFor(() => expect(t.store.shared).toBeTruthy());
    owner = "Ana Lee";
    await vi.advanceTimersByTimeAsync(4000);
    expect(t.store.shared!.ownerName).toBe("Ana Lee");
    expect(invalidateQueries).toHaveBeenCalledWith({ queryKey: ["checks", "s1"] });
  });

  it("keeps someone else's shared chat read-only", async () => {
    const t = setup({
      "GET /api/conversations/s1": () => {
        throw new HttpError("Not found", 404);
      },
      "GET /api/shared/s1": () => ({ conversation: conversation({ id: "s1", messages: done("Theirs") }), share: { scope: "link", ownerName: "Ana" } }),
    });
    t.store.setRoute(routeOf("/chat/s1"));
    await until(() => !!t.store.shared);
    expect(t.store.shared!.ownerName).toBe("Ana");
    expect(t.store.chatError).toBe("");
    expect(t.store.active!.messages[1]!.content).toBe("Theirs");
  });
});

describe("temporary chats", () => {
  it("are left when the person goes elsewhere", async () => {
    sessionStorage.setItem("obleth.chat-page", "/chat/t1");
    const t = setup({ "GET /api/conversations/t1": () => ({ conversation: conversation({ id: "t1", temporary: true }) }) });
    t.store.setRoute(routeOf("/chat/t1"));
    await until(() => t.store.active?.id === "t1");
    t.store.setRoute(routeOf("/history"));
    expect(t.sent).toEqual(["/api/conversations/t1/leave"]);
    // Back to Chat in Settings does not lead to a chat that is gone.
    expect(chatPage()).toBe("/");
  });

  it("are left on sign-out or closing the tab", async () => {
    const t = setup({ "GET /api/conversations/t1": () => ({ conversation: conversation({ id: "t1", temporary: true }) }) });
    t.store.setRoute(routeOf("/chat/t1"));
    await until(() => t.store.active?.id === "t1");
    await t.store.leaveOpenTemporary();
    expect(t.sent).toEqual(["/api/conversations/t1/leave"]);
    await t.store.leaveOpenTemporary();
    expect(t.sent).toHaveLength(1);
  });

  it("are created temporary from the home toggle and not added to Recent", async () => {
    const t = setup({
      "POST /api/conversations": (call) => ({ conversation: conversation({ id: "t2", temporary: !!call.body.temporary }) }),
      "POST /api/conversations/t2/messages": () => ({ body: null }),
      "GET /api/conversations/t2": () => ({ conversation: conversation({ id: "t2", temporary: true, messages: done("Ok") }) }),
    });
    t.store.toggleTemporary();
    expect(t.store.temporaryDraftOn()).toBe(true);
    const sending = t.store.send("Private");
    await until(() => t.calls.some((c) => c.path.endsWith("/messages")));
    expect(t.calls[0]!.body.temporary).toBe(true);
    t.stream.send("done", { status: "completed" });
    await sending;
    expect(t.chats.upsert).not.toHaveBeenCalled();
  });
});

describe("pointing at the preview", () => {
  it("sends the element's selector to the model, while the box and the transcript keep words", async () => {
    const t = setup({
      "POST /api/conversations": () => ({ conversation: conversation({ id: "p1" }) }),
      "POST /api/conversations/p1/messages": () => ({ body: null }),
      "GET /api/conversations/p1": () => ({ conversation: conversation({ id: "p1", messages: done("Ok") }) }),
    });
    const el = { tag: "button", selector: "#hero > button.cta", text: "Sign up", path: "/", width: 120, height: 40 };
    t.store.draft = withPicked("make it bigger", el);
    t.store.picked = [el];
    const sending = t.store.send(t.store.draft);
    await until(() => t.calls.some((c) => c.path.endsWith("/messages")));
    const sent = t.calls.find((c) => c.path.endsWith("/messages"))!.body.content;
    expect(sent).toBe("In the preview, the “Sign up” button: make it bigger\n\n[Pointed at in the preview: the “Sign up” button, `#hero > button.cta`]");
    expect(t.store.picked).toEqual([]);
    t.stream.send("done", { status: "completed" });
    await sending;
  });
});

describe("a new chat", () => {
  it("clears the draft and attachments, but opening / does not", async () => {
    const t = setup({});
    t.store.draft = "Half a thought";
    t.store.setRoute(routeOf("/history"));
    t.store.setRoute(routeOf("/"));
    expect(t.store.draft).toBe("Half a thought");
    t.store.newChat();
    expect(t.store.draft).toBe("");
  });
});

describe("the content signal", () => {
  it("reaches content subscribers only, while emit reaches everyone", () => {
    const store = new ChatStore({ api: { request: vi.fn(), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
    const plain = vi.fn();
    const content = vi.fn();
    store.subscribe(plain);
    store.subscribeContent(content);
    const version = store.version;
    for (let i = 0; i < 50; i++) store.paint();
    expect(plain).not.toHaveBeenCalled();
    expect(content).toHaveBeenCalledTimes(50);
    expect(store.version).toBe(version);
    store.emit();
    expect(plain).toHaveBeenCalledTimes(1);
    expect(content).toHaveBeenCalledTimes(51);
  });
});

it("a project notebook's chat is the chat on screen; the notebook without one is not", () => {
  expect(routeOf("/projects/p1/notebook/c%201")).toEqual({ page: "chat", id: "c 1" });
  expect(routeOf("/projects/p1/notebook")).toEqual({ page: "projects", id: "p1" });
  expect(routeOf("/projects/p1/code/c1")).toEqual({ page: "projects", id: "p1" });
});

describe("answering a step that waits for approval", () => {
  it("names the reply the card was shown for, and settles only that reply's step", async () => {
    const { store, calls } = setup({ "POST /api/conversations/c1/approvals": () => ({}) });
    store.route = { page: "chat", id: "c1" };
    const old = { id: "call_1", generationId: "g1", status: "awaiting" };
    const current = { id: "call_1", generationId: "g2", status: "awaiting" };
    store.active = conversation({ messages: [{ id: "a1", role: "assistant", content: "", status: "completed", activity: [old] }, { id: "a2", role: "assistant", content: "", status: "streaming", activity: [current] }] });
    await store.decide("call_1", "chat", "g2");
    expect(calls.at(-1)).toMatchObject({ path: "/api/conversations/c1/approvals", body: { callId: "call_1", generationId: "g2", decision: "allow", remember: true } });
    expect(current.status).toBe("running");
    expect(old.status).toBe("awaiting");
  });
});
