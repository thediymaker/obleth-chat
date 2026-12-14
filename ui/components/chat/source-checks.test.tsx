// Source checks in a reply: Check this in the selection bar, the marked words and their
// result, the list under the reply, and what a reader of a shared chat may do.

import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat", display_name: "Pat Lee" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
import { ChatStore } from "@/lib/chat/store";
import { askForSources, compact, textNodes, type Check } from "@/lib/chat/checks";
import type { Message } from "@/lib/chat/types";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ChatStoreProvider } from "./chat-provider";
import { MessageView, messageSignature } from "./message";
import { SelectionBar } from "./selection-bar";
import { openCheck } from "./source-checks";
import { polyfillLayout, renderWithQueries } from "./test-queries";

polyfillLayout();
if (!Range.prototype.getBoundingClientRect) Range.prototype.getBoundingClientRect = () => new DOMRect(100, 200, 50, 16);

const question: Message = { id: "u1", role: "user", content: "Where does batching stop paying?", status: "completed" };
const TWICE = "In short, the knee is at 320 for the small model.\n\nFor the large one, the knee is at 320 as well.";
const reply = (content = TWICE): Message => ({ id: "a1", role: "assistant", content, status: "completed", settings: { model: "m1" } as never });

/** The reply's text before the second "the knee is at 320", without white space. */
const BEFORE_SECOND = compact("In short, the knee is at 320 for the small model.For the large one,");
const LONG_NAME = "Throughput and latency of continuous batching across three serving stacks, measured 2026.pdf";
const found: Check = {
  id: "k1",
  messageId: "a1",
  statement: "the knee is at 320",
  prefix: "Forthelargeone,",
  suffix: "aswell.",
  position: BEFORE_SECOND.length,
  status: "done",
  outcome: "found",
  model: "m1",
  result: {
    findings: [
      {
        kind: "reading",
        quote: "flat beyond 320 concurrent sequences",
        source: { kind: "document", id: "d1", name: LONG_NAME, page: 4, section: "4 Results" },
        passage: { before: "Throughput is ", match: "flat beyond 320 concurrent sequences", after: " on all three models." },
      },
    ],
    reading: "The passage says gains stop past 320.",
    setAside: 0,
    searched: ["Papers"],
  },
};

function view(checks: Check[], options: { shared?: boolean; features?: string[]; content?: string } = {}) {
  apiRequest.mockReset();
  apiRequest.mockImplementation(async (path: string, init?: { method?: string; body?: unknown }) => {
    if (path === "/api/conversations/c1/checks" && !init?.method) return { checks, mine: !options.shared };
    if (path === "/api/conversations/c1/checks" && init?.method === "POST") return { check: { ...found, id: "k9", status: "running", outcome: null, result: {}, ...(init.body as object) } };
    if (init?.method === "DELETE") return {};
    throw new Error(`unexpected ${path}`);
  });
  const store = new ChatStore({ api: { request: vi.fn().mockRejectedValue(new Error("offline")), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  const messages = [question, reply(options.content)];
  store.active = { id: "c1", title: "Batching", model: "m1", messages } as never;
  store.route = { page: "chat", id: "c1" };
  if (options.shared) store.shared = { ownerName: "Ana", scope: "group" } as never;
  const features = new Set(options.features ?? ["sourceCheck"]);
  vi.spyOn(store, "feature").mockImplementation((name: string) => features.has(name));
  const m = messages[1]!;
  const rendered = renderWithQueries(
    <TooltipProvider>
      <ChatStoreProvider store={store}>
        <MessageView m={m} index={1} signature={messageSignature(store, m, 1, 2)} version={0} />
        <SelectionBar />
      </ChatStoreProvider>
    </TooltipProvider>,
  );
  return { store, ...rendered };
}

/** Selects the nth place `words` appear in the reply, as a person would. */
async function select(words: string, n = 0) {
  const prose = document.querySelector("[data-answer] .chat-prose")!;
  let seen = 0;
  for (const node of textNodes(prose))
    for (let at = node.data.indexOf(words); at >= 0; at = node.data.indexOf(words, at + 1))
      if (seen++ === n) {
        const range = document.createRange();
        range.setStart(node, at);
        range.setEnd(node, at + words.length);
        const selection = window.getSelection()!;
        selection.removeAllRanges();
        selection.addRange(range);
        await act(async () => {
          fireEvent.mouseUp(document);
          await new Promise((r) => setTimeout(r, 5));
        });
        return;
      }
  throw new Error(`no ${words}`);
}

afterEach(() => {
  act(() => openCheck(null));
  window.getSelection()?.removeAllRanges();
});

test("Check this sends the words, where they are, and opens the check on them", async () => {
  view([]);
  await select("the knee is at 320", 1);
  const bar = screen.getByRole("toolbar", { name: "Selected text" });
  fireEvent.click(within(bar).getByRole("button", { name: "Check this" }));
  await waitFor(() => expect(apiRequest).toHaveBeenCalledWith("/api/conversations/c1/checks", expect.objectContaining({ method: "POST" })));
  const body = apiRequest.mock.calls.find((c) => c[1]?.method === "POST")![1].body;
  expect(body).toEqual({ messageId: "a1", statement: "the knee is at 320", prefix: BEFORE_SECOND.slice(-32), suffix: "aswell.", position: BEFORE_SECOND.length });
  // The words are marked as being checked, in the second paragraph, and the result is open beside them.
  const mark = await waitFor(() => {
    const el = document.querySelector<HTMLElement>("mark[data-check='k9']");
    expect(el).toBeTruthy();
    return el!;
  });
  expect(mark.dataset.tone).toBe("now");
  expect(mark.closest("p")?.textContent).toContain("large one");
  const result = await screen.findByLabelText("Source check");
  expect(within(result).getByRole("status").textContent).toBe("Checking…");
});

test("Check this is not offered where the person may not check, and Copy is there all the same", async () => {
  view([], { features: [] });
  await select("the knee is at 320");
  const bar = screen.getByRole("toolbar", { name: "Selected text" });
  expect(within(bar).getByRole("button", { name: "Copy" })).toBeTruthy();
  expect(within(bar).getByRole("button", { name: "Ask about this" })).toBeTruthy();
  expect(within(bar).queryByRole("button", { name: "Check this" })).toBeNull();
  cleanup();
  view([], { features: ["knowledge"] });
  await select("the knee is at 320");
  expect(screen.queryByRole("button", { name: "Check this" })).toBeNull();
  expect(screen.getByRole("button", { name: "Save" })).toBeTruthy();
});

test("a selection too long to check keeps Check this, turned off, with the reason, and Copy", async () => {
  const long = `${"The knee is at 320 for the small model, and latency keeps rising after it. ".repeat(30)}`;
  view([], { content: long });
  const prose = document.querySelector("[data-answer] .chat-prose")!;
  const range = document.createRange();
  range.selectNodeContents(prose);
  window.getSelection()!.removeAllRanges();
  window.getSelection()!.addRange(range);
  await act(async () => {
    fireEvent.mouseUp(document);
    await new Promise((r) => setTimeout(r, 5));
  });
  const bar = screen.getByRole("toolbar", { name: "Selected text" });
  const check = within(bar).getByRole("button", { name: "Check this" });
  expect((check as HTMLButtonElement).disabled).toBe(true);
  expect(within(bar).getByText(/^Check up to 2,000 characters at a time; this selection has 2,\d{3}\.$/)).toBeTruthy();
  expect(within(bar).getByRole("button", { name: "Copy" })).toBeTruthy();
});

test("a kept result goes back on the same words after the chat is opened again", async () => {
  view([found]);
  const mark = await waitFor(() => {
    const el = document.querySelector<HTMLElement>("mark[data-check='k1']");
    expect(el).toBeTruthy();
    return el!;
  });
  expect(document.querySelectorAll("mark[data-check]")).toHaveLength(1);
  expect(mark.closest("p")?.textContent).toContain("large one");
  expect(mark.dataset.tone).toBe("reading");
  // Its result opens beside the words: the passage, with the quoted words marked, and
  // what was established.
  fireEvent.click(mark);
  const result = await screen.findByLabelText("Source check");
  expect(within(result).getByText("Found in a source")).toBeTruthy();
  expect(within(result).getByTitle(LONG_NAME).className).toContain("truncate");
  expect(within(result).getByText("· page 4")).toBeTruthy();
  expect(within(result).getByText("flat beyond 320 concurrent sequences").tagName).toBe("MARK");
  expect(result.textContent).toContain("How the model read it: The passage says gains stop past 320.");
  expect(result.textContent).toContain("not that it is true");
  expect(result.querySelector("[data-tone]")?.getAttribute("data-tone")).toBe("reading");
  // Its owner may check it again or remove it.
  expect(within(result).getByRole("button", { name: "Check again" })).toBeTruthy();
  fireEvent.click(within(result).getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(apiRequest).toHaveBeenCalledWith("/api/conversations/c1/checks/k1", { method: "DELETE" }));
  await waitFor(() => expect(document.querySelector("mark[data-check]")).toBeNull());
});

test("the list under the reply opens each result, and green is only for what code found", async () => {
  const verified: Check = {
    ...found,
    id: "k2",
    statement: "small model",
    prefix: "",
    suffix: "",
    position: 0,
    outcome: "quote_found",
    result: { findings: [{ kind: "quote", found: true, quote: "small model", source: { kind: "attachment", id: "f1", name: "notes.txt" }, passage: { before: "For the ", match: "small model", after: "." } }], searched: ["notes.txt"] },
  };
  view([found, verified]);
  const list = await screen.findByRole("region", { name: "Source checks" });
  const rows = within(list).getAllByRole("button");
  expect(rows.map((r) => r.textContent)).toEqual(["Found in a source“the knee is at 320”", "Quoted words found in a source“small model”"]);
  fireEvent.click(rows[1]!);
  const result = list.querySelector("[data-check-result='k2']")!;
  expect(result.getAttribute("data-tone")).toBe("verified");
  expect(within(result as HTMLElement).getByText("small model", { selector: "mark" }).className).toContain("bg-success");
  expect(document.querySelector("mark[data-check='k2']")?.getAttribute("data-tone")).toBe("verified");
});

test("with nothing to check against, the owner can ask the model to find sources", async () => {
  const none: Check = { ...found, outcome: "no_sources", result: { findings: [], searched: [] } };
  const { store } = view([none]);
  const send = vi.spyOn(store, "send").mockResolvedValue(undefined as never);
  const list = await screen.findByRole("region", { name: "Source checks" });
  fireEvent.click(within(list).getByRole("button", { name: /This chat has no sources to check against/ }));
  expect(screen.getByText(/It has no attached files, knowledge collections or research runs/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Ask the model to find sources" }));
  expect(send).toHaveBeenCalledWith(askForSources("the knee is at 320"));
  expect(askForSources("the knee is at 320")).toBe("Find sources for this statement and say where each comes from:\n\n> the knee is at 320");
});

test("a reader of a shared chat sees results but cannot check, repeat or remove", async () => {
  const notFound: Check = { ...found, outcome: "not_found", result: { findings: [], setAside: 1, searched: ["Papers"] } };
  view([notFound], { shared: true });
  const list = await screen.findByRole("region", { name: "Source checks" });
  fireEvent.click(within(list).getByRole("button", { name: /Not found in this chat’s sources/ }));
  expect(screen.getByText(/That does not mean it is false/)).toBeTruthy();
  expect(screen.getByText(/its reading was set aside/)).toBeTruthy();
  for (const name of ["Check again", "Remove", "Ask the model to find sources"]) expect(screen.queryByRole("button", { name })).toBeNull();
  await select("the knee is at 320");
  expect(screen.queryByRole("button", { name: "Check this" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Ask about this" })).toBeNull();
});

test("a file that could not be read is named apart from words that were not found", async () => {
  const missing: Check = {
    ...found,
    outcome: "quote_missing",
    result: { findings: [{ kind: "quote", found: false, quote: "the knee is at 320" }], searched: ["notes.txt"], unread: ["gone.txt"] },
  };
  view([missing]);
  const list = await screen.findByRole("region", { name: "Source checks" });
  fireEvent.click(within(list).getAllByRole("button")[0]!);
  expect(screen.getByText("Could not be read, so not checked: gone.txt")).toBeTruthy();
  expect(screen.getByText(/Checked against notes.txt/)).toBeTruthy();
});
