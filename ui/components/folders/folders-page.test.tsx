// Compute › Folders: adding a folder picked in the browser, its card, and what a browser
// that cannot open folders sees.

import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { fakeStore, type FakeStore } from "@/components/workspace/test-store";
import type { Connection } from "@/components/connections/connections";
import { ApiError } from "@/lib/api";
import { fakeFolder } from "@/lib/folders/fake-fs";
import { FoldersPage } from "./folders-page";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("@/components/chat/chat-provider", () => import("@/components/workspace/test-store"));
const push = vi.fn();
vi.mock("next/navigation", () => ({ usePathname: () => "/folders", useRouter: () => ({ push }) }));
vi.mock("sonner", () => ({ toast: vi.fn() }));

const ON = { connections: true, devices: true, folders: true };
const tools = (n: number) => ["list", "read", "search", "edit", "write", "move", "delete"].slice(0, n).map((name) => ({ name, readOnly: n === 3 }));
const folder = (more: Partial<Connection> = {}): Connection => ({
  id: "f1",
  kind: "folder",
  name: "thesis",
  url: "browser://folder",
  shared: false,
  enabled: true,
  active: true,
  confirmActions: true,
  mode: "read",
  folder: "thesis",
  tools: tools(3),
  ...more,
});

let store: FakeStore;
const supported = () => vi.spyOn(store.folders, "support").mockReturnValue("ok");

beforeEach(() => {
  store = fakeStore();
  vi.mocked(toast).mockClear();
  push.mockClear();
});
afterEach(() => {
  delete (window as { showDirectoryPicker?: unknown }).showDirectoryPicker;
});

test("with_folders_off_the_page_says_so_under_compute", async () => {
  mockApi(() => ({ connections: [] }), { workspaces: true, clusters: true, connections: true, devices: false, folders: false });
  renderPage(<FoldersPage />);
  expect(await screen.findByRole("heading", { name: "Folders are turned off on this server" })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 1, name: "Compute" })).toBeInTheDocument();
  const tabs = screen.getByRole("navigation", { name: "Compute" });
  expect(within(tabs).getByRole("link", { name: "Workspaces" })).toHaveAttribute("href", "/workspaces");
  expect(within(tabs).queryByRole("link", { name: "Folders" })).toBeNull();
});

test("the_empty_page_says_what_to_pick", async () => {
  supported();
  mockApi(() => ({ connections: [] }), ON);
  renderPage(<FoldersPage />);
  expect(await screen.findByText("No folders yet")).toBeInTheDocument();
  expect(screen.getByText("Pick a project folder and add it. Your browser asks you before it opens, and it refuses your whole home, Desktop, Documents or Downloads folder: pick a folder inside one of them.")).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 1, name: "Compute" })).toBeInTheDocument();
  expect(screen.getByText("Folders on your computer, opened through this browser. In a chat the model can list, read and search the files there, and change them when you allow it. The chat keeps its workspace, its browser and its other tools.")).toBeInTheDocument();
  const add = screen.getAllByRole("button", { name: "Add folder" });
  expect(add).toHaveLength(2);
  for (const b of add) expect(b).toBeEnabled();
  // A supported browser sees no note about browsers.
  expect(screen.queryByText(/This browser cannot open folders/)).toBeNull();
});

test("adding_sends_the_kind_name_mode_folder_and_switch_and_opens_it_here", async () => {
  supported();
  const thesis = fakeFolder("thesis", { chapters: {} });
  vi.spyOn(store.folders, "pick").mockResolvedValue(thesis.handle);
  let added = false;
  const calls = mockApi((path, o) => {
    if (path === "/api/connections" && o.method === "POST") {
      added = true;
      return folder({ name: (o.body as any).name });
    }
    return { connections: added ? [folder()] : [] };
  }, ON);
  renderPage(<FoldersPage />);
  await userEvent.click((await screen.findAllByRole("button", { name: "Add folder" }))[0]);
  const dialog = await screen.findByRole("dialog", { name: "Add a folder" });
  expect(within(dialog).getByText("Folder picked: thesis.")).toBeInTheDocument();
  const name = within(dialog).getByLabelText("Name");
  expect(name).toHaveValue("thesis");
  expect(name).toHaveFocus();
  expect(within(dialog).getByRole("radio", { name: /^Read(?! and)/ })).toBeChecked();
  // In Read mode there is no switch: reading never asks.
  expect(within(dialog).queryByLabelText("Ask before changing calls")).toBeNull();
  expect(within(dialog).getByText("The folder is reached only from a browser tab where you opened it: this one, now. Key files, .env files and .git are never read. Once you close every Chat tab, your browser may ask again before the folder opens.")).toBeInTheDocument();
  await userEvent.click(within(dialog).getByRole("button", { name: "Add folder" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("thesis added. Its tools are on in your chats."));
  expect(calls.filter((c) => c.method === "POST")).toEqual([{ path: "/api/connections", method: "POST", body: { kind: "folder", name: "thesis", url: "", confirmActions: true, options: { mode: "read", folder: "thesis" } } }]);
  expect(store.folders.isOpen("f1")).toBe(true);
  // Read only: the browser was not asked for anything more than the pick.
  expect(thesis.requests).toEqual([]);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(await screen.findByText("Open here")).toBeInTheDocument();
});

test("read_and_change_asks_for_write_permission_first_and_stops_when_refused", async () => {
  supported();
  const order: string[] = [];
  let answer: PermissionState = "denied";
  const thesis = fakeFolder("thesis", {}, { onRequest: () => (order.push("permission"), answer) });
  vi.spyOn(store.folders, "pick").mockResolvedValue(thesis.handle);
  const calls = mockApi((_path, o) => {
    if (o.method === "POST") {
      order.push("post");
      return folder({ mode: "change", confirmActions: false, tools: tools(7) });
    }
    return { connections: [] };
  }, ON);
  renderPage(<FoldersPage />);
  await userEvent.click((await screen.findAllByRole("button", { name: "Add folder" }))[0]);
  const dialog = await screen.findByRole("dialog", { name: "Add a folder" });
  await userEvent.click(within(dialog).getByRole("radio", { name: /^Read and change/ }));
  expect(within(dialog).getByText("Also edit, create, move and delete files, each after your Allow.")).toBeInTheDocument();
  const ask = within(dialog).getByRole("checkbox", { name: "Ask before changing calls" });
  expect(ask).toBeChecked();
  expect(within(dialog).getByText("Editing, creating, moving and deleting wait for your Allow. Reading never asks.")).toBeInTheDocument();
  await userEvent.click(within(dialog).getByRole("button", { name: "Add folder" }));
  expect(await within(dialog).findByText("Your browser did not allow changes in thesis. Choose Read, or try again.")).toBeInTheDocument();
  expect(calls.some((c) => c.method === "POST")).toBe(false);
  expect(thesis.requests).toEqual(["readwrite"]);
  // Allowed the second time, with the switch off: the permission comes before the request.
  answer = "granted";
  await userEvent.click(ask);
  await userEvent.click(within(dialog).getByRole("button", { name: "Add folder" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("thesis added. Its tools are on in your chats."));
  expect(order).toEqual(["permission", "permission", "post"]);
  expect(calls.find((c) => c.method === "POST")?.body).toEqual({ kind: "folder", name: "thesis", url: "", confirmActions: false, options: { mode: "change", folder: "thesis" } });
  expect(store.folders.isOpen("f1")).toBe(true);
});

test("a_name_taken_says_choose_another", async () => {
  supported();
  vi.spyOn(store.folders, "pick").mockResolvedValue(fakeFolder("thesis", {}).handle);
  mockApi((_path, o) => (o.method === "POST" ? new ApiError("A connection with this name already exists", 409) : { connections: [] }), ON);
  renderPage(<FoldersPage />);
  await userEvent.click((await screen.findAllByRole("button", { name: "Add folder" }))[0]);
  const dialog = await screen.findByRole("dialog", { name: "Add a folder" });
  await userEvent.click(within(dialog).getByRole("button", { name: "Add folder" }));
  expect(await within(dialog).findByText("You already have a connection named thesis. Choose another name.")).toBeInTheDocument();
  expect(store.folders.isOpen("f1")).toBe(false);
});

test("the_browser_refusing_or_backing_out_of_the_pick_adds_nothing", async () => {
  supported();
  const pick = vi.spyOn(store.folders, "pick");
  mockApi(() => ({ connections: [] }), ON);
  renderPage(<FoldersPage />);
  const add = (await screen.findAllByRole("button", { name: "Add folder" }))[0];
  pick.mockRejectedValueOnce(new DOMException("The user aborted a request.", "AbortError"));
  await userEvent.click(add);
  pick.mockRejectedValueOnce(new DOMException("Refused.", "SecurityError"));
  await userEvent.click(add);
  pick.mockRejectedValueOnce(new Error("Chat does not open hidden folders such as .config: pick a project folder."));
  await userEvent.click(add);
  expect(vi.mocked(toast).mock.calls).toEqual([["Your browser did not allow this folder."], ["Chat does not open hidden folders such as .config: pick a project folder."]]);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a_card_shows_open_here_mode_and_line", async () => {
  supported();
  const thesis = folder({ mode: "change", tools: tools(7) });
  const plots = folder({ id: "f2", name: "plots", folder: "plots" });
  const loose = folder({ id: "f3", name: "notes", folder: "notes", mode: "change", confirmActions: false, tools: tools(7) });
  await store.folders.adopt({ id: "f1", name: "thesis", mode: "change", folder: "thesis" }, fakeFolder("thesis", {}).handle);
  mockApi(() => ({ connections: [thesis, plots, loose, { ...folder({ id: "m1", name: "Research tools" }), kind: "mcp" }] }), ON);
  renderPage(<FoldersPage />);
  const card = (name: string) => screen.getByRole("heading", { level: 3, name: new RegExp(`^${name}`) }).closest("article") as HTMLElement;
  await screen.findByText("thesis · 7 tools · changes ask first");
  expect(within(card("thesis")).getByText("Open here")).toBeInTheDocument();
  expect(within(card("thesis")).getByText("Read and change")).toBeInTheDocument();
  expect(within(card("plots")).getByText("Not open")).toBeInTheDocument();
  expect(within(card("plots")).getByText("Read")).toBeInTheDocument();
  expect(within(card("plots")).getByText("plots · 3 tools")).toBeInTheDocument();
  expect(within(card("notes")).getByText("notes · 7 tools · changes run without asking")).toBeInTheDocument();
  // Only folders: another kind of connection is not listed here.
  expect(screen.queryByText("Research tools")).toBeNull();
  // Each button names its folder, in this order.
  expect(within(card("thesis")).getAllByRole("button").map((b) => b.getAttribute("aria-label"))).toEqual(["Use thesis in a chat", "Close thesis", "Edit thesis", "Remove thesis"]);
  expect(within(card("plots")).getAllByRole("button").map((b) => b.getAttribute("aria-label"))).toEqual(["Use plots in a chat", "Open plots", "Edit plots", "Remove plots"]);
});

test("open_close_and_remove", async () => {
  supported();
  const picked = vi.fn(async () => fakeFolder("plots", {}).handle);
  (window as { showDirectoryPicker?: unknown }).showDirectoryPicker = picked;
  const forget = vi.spyOn(store.folders, "forget");
  const calls = mockApi(() => ({ connections: [folder()] }), ON);
  renderPage(<FoldersPage />);
  const open = await screen.findByRole("button", { name: "Open thesis" });
  // A folder with another name is refused, and said so.
  await userEvent.click(open);
  await waitFor(() => expect(toast).toHaveBeenCalledWith("You picked plots; thesis was added from a folder named thesis."));
  expect(picked).toHaveBeenCalledWith({ id: "obleth-chat-folders", mode: "read" });
  expect(store.folders.isOpen("f1")).toBe(false);
  // Backing out of the picker says nothing.
  picked.mockRejectedValueOnce(new DOMException("The user aborted a request.", "AbortError"));
  await userEvent.click(open);
  expect(toast).toHaveBeenCalledTimes(1);
  picked.mockResolvedValueOnce(fakeFolder("thesis", {}).handle);
  await userEvent.click(open);
  await userEvent.click(await screen.findByRole("button", { name: "Close thesis" }));
  expect(await screen.findByText("Not open")).toBeInTheDocument();
  expect(store.folders.isOpen("f1")).toBe(false);
  await userEvent.click(screen.getByRole("button", { name: "Remove thesis" }));
  const confirm = await screen.findByRole("alertdialog");
  expect(within(confirm).getByText("Remove thesis?")).toBeInTheDocument();
  expect(within(confirm).getByText("Chats lose its tools. The folder and its files are not touched.")).toBeInTheDocument();
  await userEvent.click(within(confirm).getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("thesis removed"));
  expect(calls.some((c) => c.method === "DELETE" && c.path === "/api/connections/f1")).toBe(true);
  expect(forget).toHaveBeenCalledWith("f1");
});

test("use_in_a_chat_opens_it_first_and_starts_a_new_chat_with_it_on", async () => {
  supported();
  (window as { showDirectoryPicker?: unknown }).showDirectoryPicker = vi.fn(async () => fakeFolder("thesis", {}).handle);
  mockApi(() => ({ connections: [folder()] }), ON);
  renderPage(<FoldersPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Use thesis in a chat" }));
  await waitFor(() => expect(push).toHaveBeenCalledWith("/"));
  expect(store.folders.isOpen("f1")).toBe(true);
  expect(store.newChat).toHaveBeenCalled();
});

test("edit_to_read_and_change_asks_permission_when_open", async () => {
  supported();
  let answer: PermissionState = "denied";
  const thesis = fakeFolder("thesis", {}, { onRequest: () => answer });
  await store.folders.adopt({ id: "f1", name: "thesis", mode: "read", folder: "thesis" }, thesis.handle);
  const calls = mockApi(() => ({ connections: [folder()] }), ON);
  renderPage(<FoldersPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Edit thesis" }));
  const dialog = await screen.findByRole("dialog", { name: "Edit folder" });
  expect(within(dialog).queryByLabelText("Ask before changing calls")).toBeNull();
  await userEvent.click(within(dialog).getByRole("radio", { name: /^Read and change/ }));
  expect(within(dialog).getByRole("checkbox", { name: "Ask before changing calls" })).toBeChecked();
  await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  expect(await within(dialog).findByText("Your browser did not allow changes in thesis.")).toBeInTheDocument();
  expect(calls.some((c) => c.method === "PATCH")).toBe(false);
  answer = "granted";
  await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("thesis saved"));
  expect(thesis.requests).toEqual(["readwrite", "readwrite"]);
  expect(calls.filter((c) => c.method === "PATCH")).toEqual([{ path: "/api/connections/f1", method: "PATCH", body: { name: "thesis", confirmActions: true, options: { mode: "change" } } }]);
});

test("edit_of_a_folder_not_open_here_asks_nothing", async () => {
  supported();
  const calls = mockApi(() => ({ connections: [folder({ mode: "change", tools: tools(7) })] }), ON);
  const allow = vi.spyOn(store.folders, "allowChanges");
  renderPage(<FoldersPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Edit thesis" }));
  const dialog = await screen.findByRole("dialog", { name: "Edit folder" });
  expect(within(dialog).getByRole("radio", { name: /^Read and change/ })).toBeChecked();
  await userEvent.click(within(dialog).getByRole("radio", { name: /^Read(?! and)/ }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("thesis saved"));
  expect(allow).not.toHaveBeenCalled();
  expect(calls.find((c) => c.method === "PATCH")?.body).toEqual({ name: "thesis", confirmActions: true, options: { mode: "read" } });
});

test("an_unsupported_browser_shows_its_note_and_disables_add_open_and_use", async () => {
  // The test store's browser cannot open folders.
  mockApi(() => ({ connections: [folder()] }), ON);
  renderPage(<FoldersPage />);
  expect(await screen.findByText("This browser cannot open folders. Open Chat in Chrome or Edge to add and use folders.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Add folder" })).toBeDisabled();
  expect(await screen.findByRole("button", { name: "Open thesis" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Use thesis in a chat" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Edit thesis" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Remove thesis" })).toBeEnabled();
  vi.spyOn(store.folders, "support").mockReturnValue("insecure");
  // Any change of the bridge draws the page again.
  act(() => store.folders.setOffer("redraw", null));
  expect(await screen.findByText("Folders need Chat on an https address.")).toBeInTheDocument();
});
