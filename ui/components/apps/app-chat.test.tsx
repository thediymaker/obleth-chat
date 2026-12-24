import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const replace = vi.fn();
vi.mock("next/navigation", () => ({ useRouter: () => ({ replace }) }));
vi.mock("@/lib/api", () => ({
  api: { request: vi.fn() },
  ApiError: class extends Error {
    status = 0;
  },
}));
const who = vi.hoisted(() => ({ user: { id: "u1", username: "ada", display_name: "Ada Lovelace", role: "admin" } }));
vi.mock("@/lib/session", () => ({ appChatStoragePrefix: "obleth-chat:app-chat:", useSession: () => ({ phase: "ready" }), useUser: () => who.user }));
vi.mock("@/components/brand", () => ({ Brand: () => null }));
vi.mock("@/components/theme-toggle", () => ({ ThemeToggle: () => null }));
vi.mock("@/components/chat/markdown-view", () => ({ Markdown: ({ text }: { text: string }) => <div data-testid="reply">{text}</div> }));
import { api } from "@/lib/api";
import { AppChatPage, replyText } from "./app-chat";
import type { Definition } from "./model";
import { pageHints } from "./app-tab";

const request = api.request as unknown as ReturnType<typeof vi.fn>;
const page = { id: "k7f3q2xm", name: "Assay Lab", slug: "assay-lab", description: "Answers about samples", version: 3, publishedAt: null, message: "question", history: true, missing: [] as string[], projectId: null as string | null };
let shown: typeof page;
let sent: { message: string; history: unknown[] }[];
let replies: unknown[];

function renderPage(slug?: string) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const ui = () => (
    <QueryClientProvider client={client}>
      <AppChatPage id="k7f3q2xm" slug={slug} />
    </QueryClientProvider>
  );
  const shown = render(ui());
  return { ...shown, again: () => shown.rerender(ui()) };
}

beforeEach(() => {
  who.user = { id: "u1", username: "ada", display_name: "Ada Lovelace", role: "admin" };
  sessionStorage.clear();
  replace.mockReset();
  shown = { ...page };
  sent = [];
  replies = [];
  request.mockReset();
  request.mockImplementation(async (path: string, options: { body?: { message: string; history: unknown[] } } = {}) => {
    if (path.endsWith("/page")) return { app: shown };
    if (path.endsWith("/chat")) {
      sent.push(options.body!);
      const next = replies.shift();
      if (next instanceof Error) throw next;
      return next;
    }
    throw new Error(`unexpected ${path}`);
  });
});

describe("replyText", () => {
  it("shows text, an answer field, or else the JSON", () => {
    expect(replyText("Hello")).toBe("Hello");
    expect(replyText({ answer: "42", count: 2 })).toBe("42");
    expect(replyText({ summary: "Short" })).toBe("Short");
    expect(replyText({ a: 1, b: 2 })).toContain('"a": 1');
    expect(replyText(null)).toBe("");
  });
});

describe("AppChatPage", () => {
  it("corrects the name in the address", async () => {
    renderPage("old-name");
    await screen.findByRole("heading", { name: "Assay Lab" });
    expect(replace).toHaveBeenCalledWith("/a/k7f3q2xm/assay-lab");
  });

  it("sends each message with the earlier turns and shows the reply", async () => {
    replies = [{ runId: "r1", status: "completed", output: { answer: "Four samples" }, error: null }, { runId: "r2", status: "completed", output: "Two passed", error: null }];
    renderPage("assay-lab");
    const box = await screen.findByLabelText("Message Assay Lab");
    await userEvent.type(box, "How many?{Enter}");
    expect(await screen.findByText("Four samples")).toBeTruthy();
    await userEvent.type(box, "Which passed?{Enter}");
    expect(await screen.findByText("Two passed")).toBeTruthy();
    expect(sent).toEqual([
      { message: "How many?", history: [] },
      { message: "Which passed?", history: [{ role: "user", content: "How many?" }, { role: "assistant", content: "Four samples" }] },
    ]);
    expect(replace).not.toHaveBeenCalled();
    // A reload in this tab keeps the conversation.
    expect(JSON.parse(sessionStorage.getItem("obleth-chat:app-chat:u1:k7f3q2xm")!)).toHaveLength(4);
  });

  it("keeps each person's conversation apart in a shared tab", async () => {
    replies = [{ runId: "r1", status: "completed", output: "Ada's answer", error: null }, { runId: "r2", status: "completed", output: "Hello Bob", error: null }];
    const first = renderPage("assay-lab");
    await userEvent.type(await screen.findByLabelText("Message Assay Lab"), "Ada's question{Enter}");
    await screen.findByText("Ada's answer");
    first.unmount();
    who.user = { id: "u2", username: "bob", display_name: "Bob", role: "admin" };
    const second = renderPage("assay-lab");
    const box = await screen.findByLabelText("Message Assay Lab");
    expect(screen.queryByText("Ada's question")).toBeNull();
    await userEvent.type(box, "Hi{Enter}");
    expect(await screen.findByText("Hello Bob")).toBeTruthy();
    expect(sent[1]).toEqual({ message: "Hi", history: [] });
    second.unmount();
    who.user = { id: "u1", username: "ada", display_name: "Ada Lovelace", role: "admin" };
    renderPage("assay-lab");
    expect(await screen.findByText("Ada's answer")).toBeTruthy();
    expect(screen.queryByText("Hello Bob")).toBeNull();
  });

  it("drops a reply that arrives after the person changed", async () => {
    let answer!: (v: unknown) => void;
    request.mockImplementation(async (path: string) => {
      if (path.endsWith("/page")) return { app: shown };
      return new Promise((resolve) => (answer = resolve));
    });
    const view = renderPage("assay-lab");
    await userEvent.type(await screen.findByLabelText("Message Assay Lab"), "Secret{Enter}");
    await waitFor(() => expect(answer).toBeTypeOf("function"));
    who.user = { id: "u2", username: "bob", display_name: "Bob", role: "admin" };
    view.again();
    await waitFor(() => expect(screen.queryByText("Secret")).toBeNull());
    sessionStorage.removeItem("obleth-chat:app-chat:u1:k7f3q2xm");
    answer({ runId: "r1", status: "completed", output: "Late reply", error: null });
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByText("Late reply")).toBeNull();
    expect(sessionStorage.length).toBe(0);
  });

  it("sends only the newest turns that fit the request, and waits as long as the run may take", async () => {
    const long = "x".repeat(30_000);
    const saved = Array.from({ length: 4 }, (_, i) => [{ role: "user", content: `q${i} ${long}` }, { role: "assistant", content: `a${i} ${long}` }]).flat();
    sessionStorage.setItem("obleth-chat:app-chat:u1:k7f3q2xm", JSON.stringify(saved));
    replies = [{ runId: "r1", status: "completed", output: "ok", error: null }];
    renderPage("assay-lab");
    await userEvent.type(await screen.findByLabelText("Message Assay Lab"), "Next{Enter}");
    await screen.findByText("ok");
    const history = sent[0].history as { role: string; content: string }[];
    expect(history.map((t) => t.content.slice(0, 2))).toEqual(["q3", "a3"]);
    expect(new TextEncoder().encode(JSON.stringify(sent[0])).length).toBeLessThan(128 * 1024);
    const options = request.mock.calls.find(([path]) => String(path).endsWith("/chat"))![1];
    expect(options.timeout).toBeGreaterThan(300_000);
  });

  it("shows a failed run with Retry, and leaves it out of the history", async () => {
    replies = [{ runId: "r1", status: "failed", output: null, error: "The model timed out" }, { runId: "r2", status: "completed", output: "Done", error: null }];
    renderPage("assay-lab");
    await userEvent.type(await screen.findByLabelText("Message Assay Lab"), "Run it{Enter}");
    expect(await screen.findByText("The model timed out")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /Retry/ }));
    expect(await screen.findByText("Done")).toBeTruthy();
    expect(sent[1]).toEqual({ message: "Run it", history: [] });
    expect(screen.queryByText("The model timed out")).toBeNull();
  });

  it("sends no history to an app without a history input", async () => {
    shown = { ...page, history: false };
    replies = [{ runId: "r1", status: "completed", output: "A", error: null }, { runId: "r2", status: "completed", output: "B", error: null }];
    renderPage("assay-lab");
    const box = await screen.findByLabelText("Message Assay Lab");
    await userEvent.type(box, "one{Enter}");
    await screen.findByText("A");
    await userEvent.type(box, "two{Enter}");
    await screen.findByText("B");
    expect(sent[1].history).toEqual([]);
    expect(screen.getByText(/sees each message on its own/)).toBeTruthy();
  });

  it("explains an app a chat can't fill, and offers the owner a way back", async () => {
    shown = { ...page, missing: ["limit"], projectId: "p1" };
    renderPage("assay-lab");
    expect(await screen.findByText(/also needs limit/)).toBeTruthy();
    expect(screen.queryByLabelText("Message Assay Lab")).toBeNull();
    expect(screen.getByRole("link", { name: /Edit app/ }).getAttribute("href")).toBe("/projects/p1/app");
  });

  it("says when the app isn't published", async () => {
    request.mockImplementation(async () => {
      throw Object.assign(new Error("This app isn't published"), { status: 404 });
    });
    renderPage("assay-lab");
    await waitFor(() => expect(screen.getByText("This app isn’t available")).toBeTruthy());
  });
});

describe("pageHints", () => {
  const hints = (inputs: Definition["inputs"], steps: Definition["steps"] = []) => pageHints({ inputs, steps });
  it("says when the page is a form, and how to have a chat", () => {
    expect(hints([{ name: "limit", type: "number", required: true }])).toEqual({ form: true, tip: expect.stringMatching(/With a text input/) });
    expect(hints([{ name: "question", required: true }, { name: "limit", type: "number", required: true }]).tip).toMatch(/Make limit optional/);
    expect(hints([{ name: "question", required: true }], [{ type: "for_each", id: "each", steps: [{ type: "read_file", id: "read", file: "{{item}}" }] }])).toEqual({ form: true, tip: expect.stringMatching(/works on Globus/) });
    expect(hints([{ name: "question", required: true }])).toEqual({ form: false, tip: expect.stringMatching(/Add a JSON input named history/) });
    expect(hints([{ name: "question", required: true }, { name: "history", type: "json" }]).tip).toMatch(/earlier turns into history/);
  });
});
