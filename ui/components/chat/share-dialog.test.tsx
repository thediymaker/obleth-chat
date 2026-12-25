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

function serve(start: ShareInfo, app: { ownerOnly: boolean } | null = null) {
  const writes: unknown[] = [];
  apiRequest.mockReset();
  apiRequest.mockImplementation(async (_path: string, init?: { method?: string; body?: { scope: string; groupId?: string; preview?: boolean } }) => {
    if (init?.method === "PUT") {
      writes.push(init.body);
      const g = init.body!.groupId;
      return { share: { scope: init.body!.scope, groupId: g ?? null, groupName: g ? names[g] : null, ownerName: "me", previewShared: !!init.body!.preview } };
    }
    return { share: start, app, groups: [{ id: "alpha", name: "Alpha" }, { id: "beta", name: "Beta" }] };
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
  const { writes } = serve({ scope: "none", ownerName: "me" });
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
  const { writes, close } = serve({ scope: "none", ownerName: "me" });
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

test("the app is shared only by its own switch, and changing who sees the chat turns that off", async () => {
  const { writes } = serve({ scope: "group", groupId: "beta", groupName: "Beta", ownerName: "me", previewShared: false }, { ownerOnly: false });
  const app = await screen.findByRole("switch", { name: /open the app/ });
  expect(app).not.toBeChecked();
  // No promise about a tool Chat cannot tell from an app.
  expect(screen.getByText(/one it does not recognise lets them run commands/)).toBeTruthy();
  expect(screen.getByText(/They can’t use your workspace/)).toBeTruthy();
  await userEvent.click(app);
  await waitFor(() => expect(app).toBeChecked());
  expect(writes[0]).toEqual({ scope: "group", groupId: "beta", preview: true });
  expect(screen.getByText(/Apart from the app, they can’t use your workspace/)).toBeTruthy();
  fireEvent.click(screen.getByRole("radio", { name: /Anyone signed in/ }));
  await waitFor(() => expect(app).not.toBeChecked());
  expect(writes[1]).toEqual({ scope: "signed_in" });
});

test("a chat without an app to share offers no switch, and a notebook server says it stays private", async () => {
  serve({ scope: "signed_in", ownerName: "me" });
  await screen.findByLabelText("Link to this chat");
  expect(screen.queryByRole("switch")).toBeNull();
  serve({ scope: "signed_in", ownerName: "me", previewShared: true }, { ownerOnly: true });
  expect(await screen.findByText(/Only you can open that/)).toBeTruthy();
});
