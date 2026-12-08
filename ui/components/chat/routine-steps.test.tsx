// A routine's run in its chat: the approval card can allow the step for the routine,
// and a step the run stopped at offers the same once the run has ended. Also what
// Allow for this chat covers on a Globus transfer's card.

import { fireEvent, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
import { ChatStore } from "@/lib/chat/store";
import type { Message } from "@/lib/chat/types";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ChatStoreProvider } from "./chat-provider";
import { MessageView, messageSignature } from "./message";
import { polyfillLayout, renderWithQueries } from "./test-queries";

polyfillLayout();

const routine = { id: "r1", name: "Morning queue check", connectionId: "k1", tool: "add_note" };
const step = { id: "s1", tool: "lab__add_note", service: "mcp", action: "add_note", summary: "Add a note", readOnly: false, connection: "Lab", startedAt: "2026-12-05T07:02:00Z" };

function view(m: Message) {
  const request = vi.fn().mockResolvedValue({});
  const store = new ChatStore({ api: { request, send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  const messages: Message[] = [{ id: "u1", role: "user", content: "Check my queue", status: "completed" }, m];
  store.active = { id: "c1", title: "Morning queue check · 5 Dec 2026", model: "m1", messages } as never;
  store.route = { page: "chat", id: "c1" };
  renderWithQueries(
    <TooltipProvider>
      <ChatStoreProvider store={store}>
        <MessageView m={m} index={1} signature={messageSignature(store, m, 1, messages.length)} version={0} />
      </ChatStoreProvider>
    </TooltipProvider>,
  );
  return { request };
}

describe("a routine's run", () => {
  it("offers Allow for this routine on a card the server marks, and sends it", async () => {
    const { request } = view({ id: "a1", role: "assistant", content: "", status: "streaming", activity: [{ ...step, status: "awaiting", routine } as never] });
    fireEvent.click(await screen.findByRole("button", { name: "Allow for this routine" }));
    await waitFor(() => expect(request).toHaveBeenCalledWith("/api/conversations/c1/approvals", { method: "POST", body: { callId: "s1", decision: "allow", remember: false, routine: true } }));
  });

  it("does not offer it on a card without the mark", async () => {
    view({ id: "a1", role: "assistant", content: "", status: "streaming", activity: [{ ...step, status: "awaiting" } as never] });
    expect(await screen.findByRole("button", { name: "Allow for this chat" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Allow for this routine" })).toBeNull();
  });

  it("after the run ended at a card, the step can still be allowed for the routine", async () => {
    apiRequest.mockReset();
    apiRequest.mockResolvedValue({});
    view({ id: "a1", role: "assistant", content: "It stopped.", status: "completed", activity: [{ ...step, status: "error", unanswered: true, detail: "The run stopped here for your say", routine } as never] });
    fireEvent.click(screen.getByRole("button", { name: /Show work/ }));
    expect(await screen.findByText(/nobody was there to answer/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Allow for this routine" }));
    await waitFor(() => expect(apiRequest).toHaveBeenCalledWith("/api/routines/r1/grants", { method: "POST", body: { connectionId: "k1", tool: "add_note" } }));
    expect(await screen.findByText(/Allowed for “Morning queue check”/)).toBeTruthy();
  });
});

describe("a Globus transfer's Allow card", () => {
  const transfer = { from: { id: "a", name: "Lab scratch" }, to: { id: "b", name: "Archive" }, items: [{ from: "/run-7/", to: "/~/run-7/", folder: true }], notes: [] };
  it("says Allow for this chat covers every later transfer in the chat, between any collections", async () => {
    view({ id: "a1", role: "assistant", content: "", status: "streaming", activity: [{ ...step, tool: "globus__transfer", service: "globus", connection: "Globus", status: "awaiting", change: { items: [{ verb: "Transfer", what: "Run 7", transfer }] } } as never] });
    expect(await screen.findByRole("button", { name: "Allow for this chat" })).toBeTruthy();
    expect(screen.getByText("Allow for this chat lets every later transfer in this chat start without asking, between any collections.")).toBeTruthy();
  });

  it("is not on a card that moves no data", async () => {
    view({ id: "a1", role: "assistant", content: "", status: "streaming", activity: [{ ...step, status: "awaiting" } as never] });
    expect(await screen.findByRole("button", { name: "Allow for this chat" })).toBeTruthy();
    expect(screen.queryByText(/every later transfer/)).toBeNull();
  });
});
