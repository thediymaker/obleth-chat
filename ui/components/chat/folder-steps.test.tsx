// A call to a folder on the person's computer, carried out by a tab of this browser:
// its step line is the server's, a call that waits for the folder to be opened here
// says so with an Open button, and a change waits for Allow beside the whole change,
// drawn so that nothing in the text can hide or reorder what is shown.

import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));
import { mockApi } from "@/components/manage/test-utils";
import { TooltipProvider } from "@/components/ui/tooltip";
import { MessageActivity } from "@/components/workspace/message-activity";
import { api } from "@/lib/api";
import { ChatStore } from "@/lib/chat/store";
import type { Message } from "@/lib/chat/types";
import { createFoldersBridge } from "@/lib/folders/bridge";
import { fakeFolder } from "@/lib/folders/fake-fs";
import { memoryStore } from "@/lib/folders/handles";
import type { Support } from "@/lib/folders/support";
import { ChatStoreProvider } from "./chat-provider";
import { AFTER_FOLDER, CANNOT_SHOW, OWNER_ANSWERS, visibleString } from "./folder-change";
import { MessageView, messageSignature } from "./message";
import { polyfillLayout, renderWithQueries } from "./test-queries";
import { changeNote } from "./turn-view";

polyfillLayout();

const base = { generationId: "g1", tool: "thesis__edit", service: "folder", action: "edit", readOnly: false, connection: "thesis", connectionId: "f1", startedAt: new Date().toISOString() };
const edit = (more: Record<string, unknown> = {}) => ({
  ...base,
  id: "call_1",
  status: "awaiting",
  summary: "thesis · edit chapters/ch2.tex",
  change: { items: [{ verb: "Edit", what: "chapters/ch2.tex", facts: [], diff: { added: 1, removed: 1, lines: [[" ", "We measured"], ["-", "a 4% gain"], ["+", "a 4.2% gain"], [" ", "in the end."]] } }], arguments: [] },
  ...more,
});
const THESIS = { id: "f1", kind: "folder", name: "thesis", url: "browser://folder", shared: false, enabled: true, active: true, confirmActions: true, mode: "read", folder: "thesis", tools: [] };

interface Setup {
  support?: Support;
  clock?: { now: number };
  /** Read by someone the chat is shared with. */
  shared?: boolean;
  handler?: (path: string, options: any) => unknown;
}

function view(m: Message, { support = "ok", clock = { now: 0 }, shared = false, handler = () => ({}) }: Setup = {}) {
  const calls = mockApi(handler, { connections: true, folders: true, devices: true });
  const store = new ChatStore({ api: { request: api.request.bind(api), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  store.folders = createFoldersBridge({ api, enabled: () => true, changed: () => store.emit(), store: memoryStore(), support: () => support, channel: () => null, now: () => clock.now });
  vi.spyOn(store, "decide").mockResolvedValue(undefined as never);
  const messages: Message[] = [{ id: "u1", role: "user", content: "Fix the gain", status: "completed" }, m];
  store.active = { id: "c1", title: "Thesis", model: "m1", messages } as never;
  store.route = { page: "chat", id: "c1" };
  if (shared) store.shared = { owner: "Ada" } as never;
  renderWithQueries(
    <TooltipProvider>
      <ChatStoreProvider store={store}>
        <MessageView m={m} index={1} signature={messageSignature(store, m, 1, messages.length)} version={0} />
      </ChatStoreProvider>
    </TooltipProvider>,
  );
  return { store, calls };
}
const live = (activity: unknown[]): Message => ({ id: "a1", role: "assistant", content: "", status: "streaming", activity: activity as never });

describe("a folder step", () => {
  it("someone_reading_a_shared_chat_sees_that_the_change_waits_and_no_buttons", async () => {
    view(live([edit({ change: undefined })]), { shared: true });
    expect(screen.getAllByText(OWNER_ANSWERS).length).toBeGreaterThan(0);
    expect(screen.queryByText(CANNOT_SHOW)).toBeNull();
    for (const name of [/Allow/, "Deny"]) expect(screen.queryByRole("button", { name })).toBeNull();
  });

  it("the_step_shows_the_servers_line", async () => {
    view({
      id: "a1",
      role: "assistant",
      content: "Done.",
      status: "completed",
      activity: [
        { ...base, id: "call_1", tool: "thesis__read", action: "read", readOnly: true, status: "completed", summary: "thesis · read chapters/ch2.tex (lines 100 to 130, 2.1 KB)", detail: "" },
        { ...base, id: "call_2", tool: "thesis__read", action: "read", readOnly: true, status: "error", summary: "thesis · read notes/old.txt", detail: "notes/old.txt holds a private key, so it is never read." },
      ] as never,
    });
    fireEvent.click(screen.getByRole("button", { name: /Show work/ }));
    const line = await screen.findByText("thesis · read chapters/ch2.tex (lines 100 to 130, 2.1 KB)");
    // A completed read has no detail to open.
    expect(line.closest("details")).toBeNull();
    const failed = screen.getByText("thesis · read notes/old.txt").closest("details")!;
    expect(failed.open).toBe(true);
    expect(within(failed).getByText("notes/old.txt holds a private key, so it is never read.")).toBeInTheDocument();
  });

  it("the_waiting_card_shows_after_its_delay_and_opens_the_folder", async () => {
    const clock = { now: 0 };
    const disk = fakeFolder("thesis", { chapters: { "ch2.tex": "We measured\na 4% gain\n" } });
    (window as { showDirectoryPicker?: unknown }).showDirectoryPicker = vi.fn(async () => disk.handle);
    const step = { ...base, id: "call_1", tool: "thesis__read", action: "read", readOnly: true, status: "running", summary: "thesis · read chapters/ch2.tex" };
    const pending = { calls: [{ generationId: "g1", callId: "call_1", connectionId: "f1", kind: "folder", tool: "read", createdAt: "", claimedAt: null, claimedLive: false, here: true }] };
    const { store, calls } = view(live([step]), {
      clock,
      handler: (path, o) => {
        if (path === "/api/connections") return { connections: [THESIS] };
        if (path === "/api/conversations/c1/device-calls") return pending;
        if (path.endsWith("/claim")) return { tool: "read", arguments: { path: "chapters/ch2.tex" }, connectionId: "f1" };
        if (o.method === "POST") return undefined;
        return {};
      },
    });
    act(() => store.folders.sync("c1", [step]));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/conversations/c1/device-calls")).toBe(true));
    await waitFor(() => expect(store.folders.waiting("g1", "call_1")).toBeUndefined());
    // Before the delay nothing shows: a folder a click away never flashes a card.
    expect(screen.queryByText(/is not open in this browser tab/)).toBeNull();
    clock.now = 1500;
    act(() => store.folders.setOffer("redraw", null));
    const text = "thesis is not open in this browser tab. Open it and the reply goes on; unanswered for 10 minutes, the model is told nobody opened it.";
    const card = await screen.findByText(text);
    expect(card.closest("[aria-live]")).toHaveAttribute("aria-live", "polite");
    const open = screen.getByRole("button", { name: "Open thesis" });
    await waitFor(() => expect(open).toBeEnabled());
    fireEvent.click(open);
    await waitFor(() => expect(calls.some((c) => c.method === "POST" && c.path === "/api/conversations/c1/device-calls/call_1")).toBe(true));
    const result = calls.find((c) => c.method === "POST" && c.path === "/api/conversations/c1/device-calls/call_1")!.body as any;
    expect(result.ok).toBe(true);
    expect(result.output).toContain("2: a 4% gain");
    expect(calls.filter((c) => c.path.endsWith("/claim"))).toHaveLength(1);
    expect(store.folders.isOpen("f1")).toBe(true);
    await waitFor(() => expect(screen.queryByText(text)).toBeNull());
  });

  it("an_unsupported_browser_shows_its_note", async () => {
    const step = { ...base, id: "call_1", tool: "thesis__read", action: "read", readOnly: true, status: "running", summary: "thesis · read chapters/ch2.tex" };
    view(live([step]), { support: "missing" });
    expect(await screen.findByText("This browser cannot open folders. Open Chat in Chrome or Edge to add and use folders.")).toBeInTheDocument();
    // With the steps unfolded the note is on its step, and only there.
    fireEvent.click(screen.getByRole("button", { name: /Show all 1/ }));
    await waitFor(() => expect(screen.getByText("This browser cannot open folders. Open Chat in Chrome or Edge to add and use folders.").closest("li")).toHaveTextContent("thesis · read chapters/ch2.tex"));
  });

  it("the_approval_card_draws_the_diff_with_counts_and_size", async () => {
    view(live([edit()]));
    const ask = (await screen.findByText("Allow this change on thesis?")).closest("div.grid") as HTMLElement;
    expect(within(ask).getByText(changeNote("folder"))).toBeInTheDocument();
    expect(changeNote("folder")).toBe("It changes a file in a folder on your computer, so it waits for you. Your browser writes it.");
    expect(within(ask).getByText("Edit")).toBeInTheDocument();
    expect(within(ask).getByText("chapters/ch2.tex")).toBeInTheDocument();
    expect(ask.textContent).toContain("+1 −1");
    const table = within(ask).getByRole("table", { name: "Changes to chapters/ch2.tex" });
    const rows = within(table).getAllByRole("row");
    expect(rows.map((r) => r.textContent)).toEqual([" We measured", "-removed: a 4% gain", "+added: a 4.2% gain", " in the end."]);
    expect(rows[1].className).toContain("bg-destructive/10");
    expect(rows[2].className).toContain("bg-success/10");
    expect(table.className).toContain("max-h-96");
    expect(table.className).toContain("overflow-auto");

    // Create shows what it adds and its size; Replace says it replaces the whole file; Delete is for good.
    const create = { verb: "Create", what: "notes/summary.md", facts: [], bytes: 2048, diff: { added: 2, removed: 0, lines: [["+", "# Summary"], ["+", "Gain 4.2%"]] } };
    const replace = { verb: "Replace", what: "notes.md", facts: [["Replaces", "the whole file"]], bytes: 5, diff: { added: 1, removed: 0, lines: [["+", "hello"]] } };
    const remove = { verb: "Delete", what: "draft.tex", facts: [["Deleted", "for good, not to the trash"]] };
    const move = { verb: "Move", what: "a.tex", facts: [["To", "old/a.tex"]] };
    document.body.innerHTML = "";
    view(live([edit({ action: "write", change: { items: [create, replace, remove, move], arguments: [] } })]));
    const card = (await screen.findByText("Allow this change on thesis?")).closest("div.grid") as HTMLElement;
    const items = within(card).getAllByText(/^(Create|Replace|Delete|Move)$/).map((pill) => pill.parentElement!.parentElement as HTMLElement);
    expect(items[0].textContent).toContain("notes/summary.md+2 2.0 KB");
    expect(within(items[0]).getByRole("table", { name: "Changes to notes/summary.md" })).toBeInTheDocument();
    expect(items[1].textContent).toContain("Replaces · the whole file");
    expect(items[1].textContent).toContain("+1 5 B");
    expect(items[2].textContent).toContain("Deleted · for good, not to the trash");
    expect(within(items[2]).getByText("Delete")).toHaveAttribute("data-tone", "danger");
    expect(items[3].textContent).toContain("To · old/a.tex");
    expect(within(items[3]).queryByRole("table")).toBeNull();
  });

  it("invisible_and_bidi_characters_show_as_marks_and_long_lines_wrap", async () => {
    const lines = [
      ["-", "cost‮exe.txt"],
      ["+", "\tindented  "],
      ["+", "line end\r"],
      ["+", "no break and​zero"],
      ["+", "x".repeat(3000)],
    ];
    view(live([edit({ summary: "thesis · search \"a‮b\"", change: { items: [{ verb: "Edit", what: "chapters/ch2.tex", facts: [], diff: { added: 4, removed: 1, lines } }], arguments: [] } })]));
    const table = await screen.findByRole("table", { name: "Changes to chapters/ch2.tex" });
    const cells = within(table)
      .getAllByRole("row")
      .map((r) => r.querySelectorAll("[role=cell]")[1] as HTMLElement);
    expect(cells[0].textContent).toBe("removed: cost⟨U+202E⟩exe.txt");
    expect(cells[1].textContent).toBe("added: ⇥\tindented··");
    expect(cells[2].textContent).toBe("added: line end⟨CR⟩");
    expect(cells[3].textContent).toBe("added: no⟨U+00A0⟩break and⟨U+200B⟩zero");
    for (const cell of cells) {
      expect(cell).toHaveAttribute("dir", "ltr");
      expect(cell.className).toContain("whitespace-pre-wrap");
      expect(cell.className).toContain("break-all");
      expect(cell.className).toContain("[unicode-bidi:isolate]");
    }
    // Code point marks are amber; tabs, trailing spaces and carriage returns are muted.
    expect(within(cells[0]).getByText("⟨U+202E⟩")).toHaveClass("text-amber");
    expect(within(cells[1]).getByText("··")).toHaveClass("text-faint");
    // The characters themselves never reach the page, nor the step line.
    for (const ch of ["‮", " ", "​", "\r"]) expect(document.body.textContent).not.toContain(ch);
    fireEvent.click(screen.getByRole("button", { name: /Show all 1/ }));
    await screen.findAllByRole("table", { name: "Changes to chapters/ch2.tex" });
    expect(document.body.textContent).toContain('thesis · search "a⟨U+202E⟩b"');
    expect(document.body.textContent).not.toContain("\u202E");
    // Variation selectors and fillers draw nothing by themselves, so they are marked too.
    expect(visibleString("s\u{E0163}\uFE0F\u034F\u3164\u2800")).toBe("s⟨U+E0163⟩⟨U+FE0F⟩⟨U+034F⟩⟨U+3164⟩⟨U+2800⟩");
    expect(visibleString("a⁦b⁩ ")).toBe("a⟨U+2066⟩b⟨U+2069⟩·");
  });

  it("a_malformed_change_offers_deny_only", async () => {
    const wrong = [
      // The counts do not match the lines.
      { items: [{ verb: "Edit", what: "chapters/ch2.tex", facts: [], diff: { added: 0, removed: 1, lines: [["-", "a"], ["+", "b"]] } }], arguments: [] },
      // A line that is not a [sign, text] pair.
      { items: [{ verb: "Edit", what: "chapters/ch2.tex", facts: [], diff: { added: 1, removed: 0, lines: [["+", "b"], ["?", "c"]] } }], arguments: [] },
      // A write without its diff.
      { items: [{ verb: "Create", what: "notes.md", facts: [], bytes: 3 }], arguments: [] },
      // A move without exactly its To.
      { items: [{ verb: "Move", what: "a.tex", facts: [] }], arguments: [] },
      // An edit that shows no changed line.
      { items: [{ verb: "Edit", what: "run.sh", facts: [], diff: { added: 0, removed: 0, lines: [[" ", "# "]] } }], arguments: [] },
      // No change at all.
      undefined,
    ];
    for (const change of wrong) {
      document.body.innerHTML = "";
      view(live([edit({ change })]));
      await screen.findByText("Allow this change on thesis?");
      expect(screen.getAllByText(CANNOT_SHOW).length).toBeGreaterThan(0);
      expect(screen.queryByRole("table")).toBeNull();
      expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
      expect(screen.queryByRole("button", { name: "Allow for this chat" })).toBeNull();
      expect(screen.getAllByRole("button", { name: "Deny" }).length).toBeGreaterThan(0);
    }
  });

  it("two_waiting_folder_changes_each_show_their_diff_beside_their_buttons", async () => {
    const second = edit({
      id: "call_2",
      summary: "thesis · edit chapters/ch3.tex",
      detail: '{"path":"chapters/ch3.tex","old_text":"RAW-ARGUMENTS"}',
      change: { items: [{ verb: "Edit", what: "chapters/ch3.tex", facts: [], diff: { added: 1, removed: 0, lines: [["+", "a new line"]] } }], arguments: [] },
    });
    const { store } = view(live([edit({ detail: '{"path":"chapters/ch2.tex","old_text":"RAW-ARGUMENTS"}' }), second]));
    await screen.findByText("Allow this change on thesis?");
    fireEvent.click(screen.getByRole("button", { name: /Show all 2/ }));
    const steps = await screen.findAllByRole("listitem");
    const rows = steps.filter((li) => li.querySelectorAll("[role=table]").length === 1 && within(li).queryAllByRole("button", { name: "Deny" }).length === 1);
    expect(rows).toHaveLength(2);
    expect(within(rows[0]).getByRole("table", { name: "Changes to chapters/ch2.tex" })).toBeInTheDocument();
    expect(within(rows[0]).queryByRole("table", { name: "Changes to chapters/ch3.tex" })).toBeNull();
    expect(within(rows[1]).getByRole("table", { name: "Changes to chapters/ch3.tex" })).toBeInTheDocument();
    // The raw arguments show nowhere, and no block of them is drawn.
    expect(screen.queryByText(/RAW-ARGUMENTS/)).toBeNull();
    expect(document.querySelector("pre")).toBeNull();
    fireEvent.click(within(rows[1]).getByRole("button", { name: "Allow" }));
    await waitFor(() => expect(store.decide).toHaveBeenCalledWith("call_2", "allow", "g1"));
  });

  it("protected_changes_offer_no_allow_for_this_chat", async () => {
    view(live([edit({ alwaysAsks: true, summary: "thesis · edit Makefile", change: { items: [{ verb: "Edit", what: "Makefile", facts: [], diff: { added: 1, removed: 1, lines: [["-", "a"], ["+", "b"]] } }], arguments: [] } })]));
    await screen.findByText("Allow this change on thesis?");
    fireEvent.click(screen.getByRole("button", { name: /Show all 1/ }));
    await screen.findAllByRole("table", { name: "Changes to Makefile" });
    expect(screen.getAllByRole("button", { name: "Allow" })).toHaveLength(2);
    expect(screen.queryByRole("button", { name: "Allow for this chat" })).toBeNull();
    // An ordinary change does offer it.
    document.body.innerHTML = "";
    view(live([edit()]));
    expect((await screen.findAllByRole("button", { name: "Allow for this chat" })).length).toBeGreaterThan(0);
  });

  it("another_tools_card_says_why_it_asks_in_auto_mode_after_a_folder_read", async () => {
    const apply = (more: Record<string, unknown> = {}) => ({ id: "call_9", generationId: "g1", tool: "prod__apply", service: "kubernetes", action: "apply", readOnly: false, connection: "prod", connectionId: "k1", status: "awaiting", summary: "prod · apply deployment", startedAt: new Date().toISOString(), ...more });
    view(live([apply({ afterFolder: true })]));
    await screen.findByText("Allow this change on prod?");
    expect(screen.getAllByText(AFTER_FOLDER).length).toBeGreaterThan(0);
    document.body.innerHTML = "";
    view(live([apply()]));
    await screen.findByText("Allow this change on prod?");
    expect(screen.queryByText(AFTER_FOLDER)).toBeNull();
    // Someone reading a shared chat is not told of "your computer": it is not theirs.
    document.body.innerHTML = "";
    view(live([apply({ afterFolder: true })]), { shared: true });
    expect((await screen.findAllByText(OWNER_ANSWERS)).length).toBeGreaterThan(0);
    expect(screen.queryByText(AFTER_FOLDER)).toBeNull();
    // The plain list of steps says it as well.
    document.body.innerHTML = "";
    const store = new ChatStore({ api: { request: vi.fn(), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
    renderWithQueries(
      <ChatStoreProvider store={store}>
        <MessageActivity m={{ id: "a1", role: "assistant", content: "", status: "streaming", activity: [apply({ afterFolder: true })] as never }} />
      </ChatStoreProvider>,
    );
    expect(screen.getByText(AFTER_FOLDER)).toBeInTheDocument();
  });

  it("allow_for_this_chat_titles_name_the_folder", async () => {
    const titles: Record<string, string> = {
      edit: "Edit files in thesis without asking for the rest of this chat",
      write: "Create or replace files in thesis without asking for the rest of this chat",
      move: "Move files in thesis without asking for the rest of this chat",
      delete: "Delete files in thesis without asking for the rest of this chat",
    };
    for (const [action, title] of Object.entries(titles)) {
      document.body.innerHTML = "";
      view(live([edit({ action })]));
      const button = await screen.findByRole("button", { name: "Allow for this chat" });
      expect(button).toHaveAttribute("title", title);
    }
  });

  it("a_reply_shown_without_the_turn_view_shows_the_change_too", () => {
    const store = new ChatStore({ api: { request: vi.fn(), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
    const m = (step: unknown): Message => ({ id: "a1", role: "assistant", content: "", status: "streaming", activity: [step] as never });
    const { rerender } = renderWithQueries(
      <ChatStoreProvider store={store}>
        <MessageActivity m={m(edit({ alwaysAsks: true, detail: "RAW-ARGUMENTS" }))} />
      </ChatStoreProvider>,
    );
    expect(screen.getByRole("table", { name: "Changes to chapters/ch2.tex" })).toBeInTheDocument();
    expect(screen.queryByText(/RAW-ARGUMENTS/)).toBeNull();
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Allow", "Deny"]);
    rerender(
      <ChatStoreProvider store={store}>
        <MessageActivity m={m(edit({ change: undefined }))} />
      </ChatStoreProvider>,
    );
    expect(screen.getByText(CANNOT_SHOW)).toBeInTheDocument();
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Deny"]);
  });
});
