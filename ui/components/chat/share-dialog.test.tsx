import { fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
import { ChatStore } from "@/lib/chat/store";
import type { ShareInfo } from "@/lib/chat/types";
import { ChatStoreProvider } from "./chat-provider";
import { ShareDialog } from "./chat-dialogs";
import { polyfillLayout, renderWithQueries } from "./test-queries";

polyfillLayout();

const names: Record<string, string> = { alpha: "Alpha", beta: "Beta" };

function serve(start: ShareInfo) {
  const writes: unknown[] = [];
  apiRequest.mockReset();
  apiRequest.mockImplementation(async (_path: string, init?: { method?: string; body?: { scope: string; groupId?: string } }) => {
    if (init?.method === "PUT") {
      writes.push(init.body);
      const g = init.body!.groupId;
      return { share: { scope: init.body!.scope, groupId: g ?? null, groupName: g ? names[g] : null, ownerName: "me" } };
    }
    return { share: start, groups: [{ id: "alpha", name: "Alpha" }, { id: "beta", name: "Beta" }] };
  });
  const store = new ChatStore({ api: { request: vi.fn().mockRejectedValue(new Error("offline")), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  vi.spyOn(store, "shareChanged").mockImplementation(() => undefined as never);
  const close = vi.fn();
  renderWithQueries(
    <ChatStoreProvider store={store}>
      <ShareDialog id="c1" close={close} />
    </ChatStoreProvider>,
  );
  return { writes, close };
}

test("choosing A group shares nothing until a group is picked, then shares with that group only", async () => {
  const { writes } = serve({ scope: "none", groupId: null, groupName: null, ownerName: "me" });
  const group = await screen.findByRole("radio", { name: /A group/ });
  fireEvent.click(group);
  const picker = await screen.findByLabelText("Group");
  expect(picker).toHaveTextContent("Choose a group");
  expect(screen.queryByLabelText("Link to this chat")).toBeNull();
  expect(writes).toHaveLength(0);
  await userEvent.click(picker);
  await userEvent.click(await screen.findByRole("option", { name: "Beta" }));
  await waitFor(() => expect(writes).toHaveLength(1));
  expect(writes[0]).toEqual({ scope: "group", groupId: "beta" });
});

test("going back to Only you before a group is picked writes nothing", async () => {
  const { writes, close } = serve({ scope: "none", groupId: null, groupName: null, ownerName: "me" });
  fireEvent.click(await screen.findByRole("radio", { name: /A group/ }));
  await screen.findByLabelText("Group");
  fireEvent.click(screen.getByRole("radio", { name: /Only you/ }));
  await waitFor(() => expect(screen.queryByLabelText("Group")).toBeNull());
  await userEvent.click(screen.getByRole("button", { name: "Done" }));
  expect(close).toHaveBeenCalled();
  expect(writes).toHaveLength(0);
});

test("a chat shared with a group shows that group and opening the dialog writes nothing", async () => {
  const { writes } = serve({ scope: "group", groupId: "beta", groupName: "Beta", ownerName: "me" });
  expect(await screen.findByLabelText("Group")).toHaveTextContent("Beta");
  expect(screen.getByRole("radio", { name: /A group/ })).toBeChecked();
  expect(writes).toHaveLength(0);
});
