// One message of a chat: the answer as Markdown, its
// actions, versions, and a read-only shared chat.

import { fireEvent, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat", display_name: "Pat Lee" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
import { ChatStore } from "@/lib/chat/store";
import type { Message } from "@/lib/chat/types";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ChatStoreProvider } from "./chat-provider";
import { MessageView, messageSignature, thinkingSummary } from "./message";
import { polyfillLayout, renderWithQueries } from "./test-queries";

polyfillLayout();

function view(messages: Message[], index: number, setup?: (store: ChatStore) => void) {
  const store = new ChatStore({ api: { request: vi.fn().mockRejectedValue(new Error("offline")), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  store.active = { id: "c1", title: "Plan", model: "m1", messages } as never;
  store.route = { page: "chat", id: "c1" };
  setup?.(store);
  const m = messages[index]!;
  const { client } = renderWithQueries(
    <TooltipProvider>
      <ChatStoreProvider store={store}>
        <MessageView m={m} index={index} signature={messageSignature(store, m, index, messages.length)} version={0} />
      </ChatStoreProvider>
    </TooltipProvider>,
  );
  return { store, client };
}
const user: Message = { id: "u1", role: "user", content: "Hello", status: "completed" };
const answer: Message = { id: "a1", role: "assistant", content: "Use **bold** text.", status: "completed", settings: { model: "m1" } as never };

describe("MessageView", () => {
  it("renders the answer and regenerates it", () => {
    const { store } = view([user, answer], 1);
    expect(screen.getByText("bold").tagName).toBe("STRONG");
    const regenerate = vi.spyOn(store, "forkAndSend").mockResolvedValue(undefined);
    fireEvent.click(screen.getByRole("button", { name: "Regenerate response" }));
    expect(regenerate).toHaveBeenCalledWith("a1", "regenerate");
    expect(screen.getByRole("button", { name: "Good response" })).toBeTruthy();
  });

  it("offers edit and resend on the person's message", () => {
    const { store } = view([user, answer], 0);
    expect(screen.getByText("You")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Edit and resend message" }));
    expect(store.dialog).toMatchObject({ kind: "edit", messageId: "u1", content: "Hello" });
  });

  it("steps between versions of a reply", () => {
    const { store } = view([user, { ...answer, versionIndex: 2, versions: [{ id: "a0" }, { id: "a1" }] as never }], 1);
    expect(screen.getByLabelText("Version 2 of 2")).toBeTruthy();
    const select = vi.spyOn(store, "selectMessageVersion").mockResolvedValue(undefined);
    fireEvent.click(screen.getByRole("button", { name: "Previous version" }));
    expect(select).toHaveBeenCalledWith("a0");
    expect((screen.getByRole("button", { name: "Next version" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("draws collapsed reasoning only once its panel opens", () => {
    view([user, { ...answer, reasoningContent: "Weigh the **options** first." }], 1);
    const details = document.querySelector("details")!;
    expect(details.open).toBe(false);
    expect(details.querySelector("strong")).toBeNull();
    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(details.querySelector("strong")?.textContent).toBe("options");
  });

  it("reads the chat's project when a reply is saved, without watching it", async () => {
    const { store, client } = view([user, answer], 1, (store) => {
      vi.spyOn(store, "feature").mockReturnValue(true);
    });
    expect(client.getQueryCache().findAll({ queryKey: ["conversation-project"] })).toHaveLength(0);
    client.setQueryData(["conversation-project", "c1"], { id: "p1" });
    const save = vi.spyOn(store, "saveFromChat").mockResolvedValue(undefined as never);
    fireEvent.click(screen.getByRole("button", { name: "Save to Library" }));
    await vi.waitFor(() => expect(save).toHaveBeenCalledWith(expect.objectContaining({ kind: "excerpt" }), 1, "p1"));
  });

  it("is read-only in someone else's shared chat", () => {
    view([user, answer], 1, (store) => {
      store.shared = { scope: "link", ownerName: "Ana" };
    });
    expect(screen.queryByRole("button", { name: "Regenerate response" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Good response" })).toBeNull();
    expect(screen.getByRole("button", { name: "Copy response" })).toBeTruthy();
  });

  it("shows a shared chat's images inline to its viewers", () => {
    const chat = "6f1d2c3b-4a5e-4f60-8a7b-9c0d1e2f3a4b";
    const src = `/api/shared/${chat}/images/0b0c3a52-5f0e-4c6e-9d43-8c1e0f2a9b11`;
    view([user, { ...answer, content: `![Plot](${src})` }], 1, (store) => {
      store.shared = { scope: "link", ownerName: "Ana" };
      (store.active as { id: string }).id = chat;
    });
    expect(screen.getByRole("img", { name: "Plot" })).toHaveAttribute("src", src);
  });
});

describe("the thinking row", () => {
  it("names a gateway's tool step in words when it is the last thing thought", () => {
    const m = { role: "assistant", status: "completed", content: "Here it is.", reasoningContent: 'The user wants a picture.\n\n🔎 Searching `generate_image`: {"prompt": "A rooftop weather station"}\n\n' } as Message;
    expect(thinkingSummary(m).line).toBe("🔎 Making an image");
  });

  it("shows how long a finished reply thought, and none of the model's notes to itself", () => {
    const m = { role: "assistant", status: "completed", content: "The roof holds heat.", reasoningContent: "The deck is concrete.\n\nWe must not mention tools. I'll write the final answer with: one line, then sections.", activity: [{ kind: "thought", durationMs: 18_000 }] } as Message;
    expect(thinkingSummary(m)).toMatchObject({ label: "Thought for 18s", line: "" });
    view([user, { ...m, id: "a2" }], 1);
    expect(screen.getByText("Thought for 18s")).toBeTruthy();
    expect(screen.queryByText(/We must not mention tools/)).toBeNull();
  });

  it("shows the latest sentence while the model is still thinking", () => {
    const m = { role: "assistant", status: "streaming", content: "", reasoningContent: "The deck is concrete.\n\nConcrete stores the day's heat." } as Message;
    expect(thinkingSummary(m)).toMatchObject({ label: "Thinking", line: "The deck is concrete. Concrete stores the day's heat." });
  });
});
