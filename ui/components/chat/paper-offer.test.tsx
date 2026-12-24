// The suggest_paper card: it shows the suggested paper or slides, starts it on the
// Paper tab of the chat's project (or of a new one the chat moves into), syncs the
// workspace first when the paper is a file written there, and says so as the
// person's next message.

import { fireEvent, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
const calls = vi.hoisted(() => ({ project: "", request: vi.fn(), move: vi.fn(), start: vi.fn() }));
vi.mock("@/lib/api", () => ({ api: { request: calls.request } }));
vi.mock("@/components/projects/api", () => ({ conversationProjectId: async () => calls.project, moveChatToNewProject: calls.move }));
vi.mock("@/components/paper/api", () => ({ LIMITS: { text: 500_000, startBody: 4 * 1024 * 1024 }, paperKeys: { list: (id: string) => ["papers", id] }, startPaper: calls.start }));
import { ChatStore } from "@/lib/chat/store";
import type { Message } from "@/lib/chat/types";
import { ChatStoreProvider } from "./chat-provider";
import { PaperOffer } from "./question-cards";
import { renderWithQueries } from "./test-queries";

const latex = "\\documentclass{article}\n\\begin{document}\nHello\n\\end{document}";
const suggestion = { id: "s1", kind: "paper", status: "asked", title: "Queue waits", what: "paper", template: "article", format: null, text: latex, references: "@misc{k}", inProject: true };
const replyWith = (entry: object): Message => ({ id: "a1", role: "assistant", content: "", status: "completed", activity: [entry as never] });

function card(m = replyWith(suggestion)) {
  const toast = vi.fn();
  const store = new ChatStore({ api: { request: vi.fn(), send: vi.fn() } as never, toast, go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  store.active = { id: "c1", title: "Paper", model: "m1", messages: [{ id: "u1", role: "user", content: "Write a paper", status: "completed" }, m] } as never;
  store.route = { page: "chat", id: "c1" } as never;
  store.model = "m1";
  const send = vi.spyOn(store, "send").mockResolvedValue(undefined);
  const { client } = renderWithQueries(
    <ChatStoreProvider store={store}>
      <PaperOffer m={m} index={1} />
    </ChatStoreProvider>,
  );
  (store as unknown as { options: { queries: unknown } }).options.queries = client;
  return { send, toast };
}

describe("PaperOffer", () => {
  beforeEach(() => {
    calls.project = "p1";
    calls.request.mockReset();
    calls.move.mockReset();
    calls.start.mockReset().mockImplementation(async (_project: string, body: { title: string }) => ({ paper: { id: "pp1", title: body.title } }));
  });

  it("starts the paper in the chat's project with the text written for it", async () => {
    const { send } = card();
    expect(screen.getByText("Queue waits")).toBeTruthy();
    expect(screen.getByText(/A plain article, with the text written for it \(4 lines and its references\)/)).toBeTruthy();
    expect(screen.getByText(/of this chat’s project/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Start paper" }));
    await waitFor(() => expect(send).toHaveBeenCalledWith("I started the paper “Queue waits”. It is on the project’s Paper tab now.", { attached: [], composer: false, heldKey: expect.stringMatching(/:(paper|project)$/) }));
    expect(calls.start).toHaveBeenCalledWith("p1", { title: "Queue waits", kind: "paper", template: "article", text: latex, references: "@misc{k}" });
    expect(calls.move).not.toHaveBeenCalled();
    expect(calls.request).not.toHaveBeenCalled();
    expect(screen.getByRole("link", { name: "Open the Paper tab" }).getAttribute("href")).toBe("/projects/p1/paper?paper=pp1");
  });

  it("moves a chat outside a project into a new one named after the slides", async () => {
    calls.project = "";
    calls.move.mockResolvedValue({ id: "p9", name: "The talk" });
    const { send } = card(replyWith({ id: "s1", kind: "paper", status: "asked", title: "The talk", what: "slides", template: "marp", format: "marp", inProject: false }));
    expect(screen.getByText(/Marp slides \(Markdown\), as the template has it\./)).toBeTruthy();
    expect(screen.getByText(/of a new project, which this chat moves into/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Start slides" }));
    await waitFor(() => expect(send).toHaveBeenCalledWith("I started the slides “The talk”. It is on the project’s Paper tab now.", { attached: [], composer: false, heldKey: expect.stringMatching(/:(paper|project)$/) }));
    expect(calls.move).toHaveBeenCalledWith(expect.anything(), "c1", expect.objectContaining({ name: "The talk" }));
    expect(calls.start).toHaveBeenCalledWith("p9", { title: "The talk", kind: "slides", template: "marp" });
  });

  it("syncs the workspace before using a file written there", async () => {
    calls.request.mockResolvedValue({ state: "synced", shared: true });
    const { send } = card(replyWith({ id: "s1", kind: "paper", status: "asked", title: "Queue waits", what: "paper", main: "paper/main.tex", format: null, inProject: true }));
    expect(screen.getByText("paper/main.tex")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Start paper" }));
    await waitFor(() => expect(send).toHaveBeenCalled());
    expect(calls.request).toHaveBeenCalledWith("/api/conversations/c1/code/sync", { method: "POST", body: { message: "Add the paper “Queue waits”" } });
    expect(calls.start).toHaveBeenCalledWith("p1", { title: "Queue waits", kind: "paper", main: "paper/main.tex" });
  });

  it("starts nothing when the sync stops at a clash, and can be tried again", async () => {
    calls.request.mockResolvedValue({ state: "conflict", conflicts: ["paper/main.tex"] });
    const { send, toast } = card(replyWith({ id: "s1", kind: "paper", status: "asked", title: "Queue waits", what: "paper", main: "paper/main.tex", format: null, inProject: true }));
    fireEvent.click(screen.getByRole("button", { name: "Start paper" }));
    await waitFor(() => expect(toast).toHaveBeenCalled());
    expect(calls.start).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Start paper" })).toBeTruthy();
  });

  it("starts a large paper with text in other scripts, and stops one over the limit before the chat moves", async () => {
    calls.project = "";
    calls.move.mockResolvedValue({ id: "p9", name: "Big" });
    // About 150 kB: LaTeX with backslashes, which JSON doubles, and Greek and CJK text.
    const big = "\\section{Ελληνικά} 日本語の文章です。 \\emph{x}\n".repeat(2600);
    expect(new TextEncoder().encode(big).length).toBeGreaterThan(150_000);
    const first = card(replyWith({ ...suggestion, text: big, inProject: false }));
    fireEvent.click(screen.getByRole("button", { name: "Start paper" }));
    await waitFor(() => expect(first.send).toHaveBeenCalled());
    expect(calls.start).toHaveBeenCalledWith("p9", expect.objectContaining({ text: big }));

    calls.move.mockReset();
    calls.start.mockClear();
    const { send, toast } = card(replyWith({ ...suggestion, text: "ü".repeat(250_001), inProject: false }));
    fireEvent.click(screen.getAllByRole("button", { name: "Start paper" }).at(-1)!);
    await waitFor(() => expect(toast).toHaveBeenCalledWith(expect.stringMatching(/too large to start here/)));
    expect(calls.move).not.toHaveBeenCalled();
    expect(calls.start).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
  });

  it("can be turned down, and is closed on an older reply", () => {
    const { send } = card();
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(screen.getByText(/Not started\./)).toBeTruthy();
    expect(send).not.toHaveBeenCalled();
    card({ ...replyWith(suggestion), status: "streaming" });
    expect(screen.queryByRole("button", { name: "Start paper" })).toBeNull();
  });
});
