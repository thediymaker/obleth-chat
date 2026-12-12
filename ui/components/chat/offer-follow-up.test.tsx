// An offer accepted in chat A whose setup finishes after the person moved on: its
// follow-up belongs to A and must never go to the chat or new-chat screen on display,
// nor take that screen's typed text or files.
import { fireEvent, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
vi.mock("@/lib/branding-context", () => ({ useBranding: () => ({ assistantName: "Sparky" }) }));
const calls = vi.hoisted(() => ({ start: vi.fn(), app: vi.fn() }));
vi.mock("@/components/projects/api", () => ({ conversationProjectId: async () => "p1", moveChatToNewProject: vi.fn(), moveChatToResearchProject: vi.fn() }));
vi.mock("@/components/paper/api", async (original) => ({ ...(await original<typeof import("@/components/paper/api")>()), startPaper: calls.start }));
vi.mock("@/components/devices/devices-page", () => ({
  AddDeviceDialog: ({ picked, onAdded }: { picked: unknown; onAdded: (item: { name: string }) => void }) =>
    picked ? (
      <button type="button" onClick={() => onAdded({ name: "Board" })}>
        Add device
      </button>
    ) : null,
}));
vi.mock("./offers", async (original) => ({ ...(await original<typeof import("./offers")>()), startApp: calls.app }));
import { BrowserCard } from "@/components/browser/browser-card";
import { DeviceCard } from "@/components/devices/device-card";
import { ChatStore } from "@/lib/chat/store";
import type { Message } from "@/lib/chat/types";
import { ChatStoreProvider } from "./chat-provider";
import { AppOffer, PaperOffer, ResearchOffer, WorkspaceOffer } from "./question-cards";
import { renderWithQueries } from "./test-queries";

type Kind = "research" | "paper" | "workspace" | "app" | "browser";

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((r) => (resolve = r));
  return { promise, resolve };
}
const FILE_B = { id: "fileB", name: "b.csv", kind: "file", size: 10 } as never;
const ENTRIES: Record<Kind, object> = {
  research: { id: "s1", kind: "research", status: "asked", goal: "GOAL-OF-A", metric: "p95", inProject: true },
  paper: { id: "s1", kind: "paper", status: "asked", title: "TITLE-OF-A", what: "paper", template: "article", format: null, inProject: true },
  workspace: { id: "s1", kind: "workspace", reason: "Needs a shell" },
  app: { id: "s1", kind: "app", name: "APP-OF-A", inProject: true },
  browser: { id: "s1", kind: "browser-request", reason: "To read the paper" },
};
const ACCEPT: Record<Kind, string> = { research: "Start research", paper: "Start paper", workspace: "Turn on workspace", app: "Create app", browser: "Turn on browser" };
const TEXT: Record<Kind, string> = { research: "GOAL-OF-A", paper: "TITLE-OF-A", workspace: "The workspace is on.", app: "APP-OF-A", browser: "The browser is on." };

const chatA = (m: Message) => ({ id: "A", title: "Chat A", model: "m1", messages: [{ id: "u1", role: "user", content: "hi", status: "completed" }, m] }) as never;

function setup(kind: Kind) {
  const m: Message = { id: "a1", role: "assistant", content: "", status: "completed", activity: [ENTRIES[kind] as never] };
  const gate = deferred();
  const requests: { path: string; method?: string; body?: any }[] = [];
  const request = vi.fn(async (path: string, o: any = {}) => {
    requests.push({ path, method: o.method, body: o.body });
    if (path.endsWith("/browser") && o.method === "PUT") {
      await gate.promise;
      return { on: true };
    }
    if (path === "/api/conversations" && o.method === "POST") return { id: "NEW", title: "", model: "m1", messages: [] };
    if (path.endsWith("/messages") && o.method === "POST") return { body: null };
    return {};
  });
  const store = new ChatStore({ api: { request, send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() }, readEvents: async function* () {} } as never);
  vi.spyOn(store, "feature").mockReturnValue(true);
  store.model = "m1";
  store.isAdmin = true;
  store.route = { page: "chat", id: "A" } as never;
  store.active = chatA(m);
  vi.spyOn(store.workspace, "has").mockReturnValue(false);
  vi.spyOn(store.workspace, "create").mockImplementation(async () => gate.promise as never);
  vi.spyOn(store, "enableAuto").mockResolvedValue(undefined as never);
  calls.start.mockImplementation(async (_p: string, body: { title: string }) => {
    await gate.promise;
    return { paper: { id: "pp1", title: body?.title ?? "TITLE-OF-A" } };
  });
  calls.app.mockImplementation(async () => {
    await gate.promise;
    return { project: "p1", collection: "" };
  });
  const card = (k: Kind) =>
    k === "research" ? <ResearchOffer m={m} index={1} /> : k === "paper" ? <PaperOffer m={m} index={1} /> : k === "workspace" ? <WorkspaceOffer m={m} index={1} /> : k === "app" ? <AppOffer m={m} index={1} /> : <BrowserCard m={m} index={1} isLast streaming={false} />;
  const render = () => {
    const view = renderWithQueries(<ChatStoreProvider store={store}>{card(kind)}</ChatStoreProvider>);
    (store as any).options.queries = view.client;
    return view;
  };
  const posts = () => requests.filter((r) => r.method === "POST" && (r.path.endsWith("/messages") || r.path === "/api/conversations"));
  return { store, gate, m, render, posts, requests };
}

// What navigate() leaves after opening B: route and active move, the composer's text and files stay.
function openB(store: ChatStore) {
  store.route = { page: "chat", id: "B" } as never;
  store.active = { id: "B", title: "Chat B", model: "m1", messages: [{ id: "ub", role: "user", content: "other", status: "completed" }, { id: "ab", role: "assistant", content: "ok", status: "completed" }] } as never;
  store.setDraft("B typed text, not sent");
  store.attachments.restore([FILE_B]);
}

const settle = () => new Promise((r) => setTimeout(r, 20));

describe("an offer's follow-up stays with the chat it started from", () => {
  beforeEach(() => {
    calls.start.mockReset();
    calls.app.mockReset();
  });

  for (const kind of ["research", "paper", "workspace", "app", "browser"] as Kind[]) {
    it(`${kind}: nothing goes to chat B, which keeps its text and file; A's card holds the message until sent`, async () => {
      const { store, gate, m, render, posts, requests } = setup(kind);
      const view = render();
      fireEvent.click(screen.getByRole("button", { name: ACCEPT[kind] }));
      await settle();
      view.unmount();
      openB(store);
      gate.resolve();
      await settle();
      expect(posts()).toEqual([]);
      expect(store.draft).toBe("B typed text, not sent");
      expect(store.attachments.current()).toEqual([FILE_B]);

      // Back in A: the card says the message is waiting, not that it started.
      store.route = { page: "chat", id: "A" } as never;
      store.active = chatA(m);
      render();
      expect(screen.queryByText(/^Started/)).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: "Send it" }));
      await waitFor(() => expect(posts()).toHaveLength(1));
      const post = requests.find((r) => r.path.endsWith("/messages"))!;
      expect(post.path).toContain("/A/");
      expect(post.body.content).toContain(TEXT[kind]);
      expect(post.body.attachmentIds).toEqual([]);
      expect(store.draft).toBe("B typed text, not sent");
      expect(store.attachments.current()).toEqual([FILE_B]);
    });
  }

  it("does not start a new chat when the person is on the new-chat screen", async () => {
    const { store, gate, render, posts } = setup("research");
    const view = render();
    fireEvent.click(screen.getByRole("button", { name: "Start research" }));
    await settle();
    view.unmount();
    store.route = { page: "chat" } as never;
    store.active = null;
    store.setDraft("a new question");
    gate.resolve();
    await settle();
    expect(posts()).toEqual([]);
    expect(store.draft).toBe("a new question");
    expect(store.heldFollowUps.size).toBe(1);
  });

  it("goes to A with no files and leaves the composer alone when the person stayed", async () => {
    const { store, gate, render, posts, requests } = setup("paper");
    render();
    store.setDraft("typed meanwhile");
    store.attachments.restore([FILE_B]);
    fireEvent.click(screen.getByRole("button", { name: "Start paper" }));
    gate.resolve();
    await waitFor(() => expect(posts()).toHaveLength(1));
    const post = requests.find((r) => r.path.endsWith("/messages"))!;
    expect(post.path).toContain("/A/");
    expect(post.body.attachmentIds).toEqual([]);
    expect(store.draft).toBe("typed meanwhile");
    expect(store.attachments.current()).toEqual([FILE_B]);
  });

  it("holds the message instead of saying Started when A is busy", async () => {
    const { store, gate, render, posts } = setup("research");
    render();
    fireEvent.click(screen.getByRole("button", { name: "Start research" }));
    await settle();
    (store.active as any).activeGenerationId = "g1";
    gate.resolve();
    await waitFor(() => expect(screen.getByRole("button", { name: "Send it" })).toBeInTheDocument());
    expect(posts()).toEqual([]);
    expect(screen.queryByText(/^Started/)).not.toBeInTheDocument();
  });

  it("device: an attach finished after the person left sends nothing to chat B and waits on A's card", async () => {
    const { store, m, posts, requests } = setup("research");
    const device: Message = { ...m, activity: [{ kind: "device-request", reason: "To read the console.", name: "Board" } as never] };
    store.active = chatA(device);
    vi.spyOn(store.devices, "supported").mockReturnValue(true);
    vi.spyOn(store.devices, "pick").mockResolvedValue({ port: {} } as never);
    const render = () => {
      const view = renderWithQueries(
        <ChatStoreProvider store={store}>
          <DeviceCard m={device} index={1} isLast streaming={false} />
        </ChatStoreProvider>,
      );
      (store as any).options.queries = view.client;
      return view;
    };
    const view = render();
    fireEvent.click(screen.getByRole("button", { name: "Attach device" }));
    const add = await screen.findByRole("button", { name: "Add device" });
    openB(store);
    fireEvent.click(add);
    await settle();
    expect(posts()).toEqual([]);
    expect(store.draft).toBe("B typed text, not sent");
    expect(store.attachments.current()).toEqual([FILE_B]);
    view.unmount();

    store.route = { page: "chat", id: "A" } as never;
    store.active = chatA(device);
    render();
    fireEvent.click(screen.getByRole("button", { name: "Send it" }));
    await waitFor(() => expect(posts()).toHaveLength(1));
    const post = requests.find((r) => r.path.endsWith("/messages"))!;
    expect(post.path).toContain("/A/");
    expect(post.body.content).toBe("Board is attached. Go ahead.");
    expect(post.body.attachmentIds).toEqual([]);
    expect(store.draft).toBe("B typed text, not sent");
  });
});
