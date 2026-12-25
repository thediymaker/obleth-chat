import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { ApiError } from "@/lib/api";
import { applyToolsDraft, resetToolsDraft, startAutoDraft } from "@/lib/chat/tools-draft";
import { ToolsButton } from "./chat-tools";
import { addedMessage, connectionBody, isFolder, KINDS, kindOf, TOKEN_HELP, type Connection } from "./connections";
import { McpServersPage } from "./mcp-page";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("next/navigation", () => ({ usePathname: () => "/settings/mcp", useRouter: () => ({ push: vi.fn() }) }));

const server = (more: Partial<Connection> = {}): Connection => ({
  id: "c1",
  kind: "mcp",
  name: "Research tools",
  url: "https://example.com/mcp",
  shared: false,
  enabled: true,
  active: true,
  canManage: true,
  confirmActions: true,
  tools: [
    { name: "search", readOnly: true },
    { name: "write", readOnly: false, description: "Writes a file" },
  ],
  ...more,
});
const folderTools = (n: number) => ["list", "read", "search", "edit", "write", "move", "delete"].slice(0, n).map((name, i) => ({ name, readOnly: i < 3 }));
const form = (values: Record<string, string>) => {
  const f = new FormData();
  for (const [k, v] of Object.entries(values)) f.set(k, v);
  return f;
};

test("a new shared server can ask each person for their own token", () => {
  const body = connectionBody(form({ "connection-name": " Docs ", "connection-url": "https://d/mcp", "connection-token": "t", "connection-confirm": "on", "connection-shared": "on", "connection-personal-tokens": "on" }), null, "mcp", { admin: true, jobOutput: false });
  expect(body).toEqual({ name: "Docs", url: "https://d/mcp", confirmActions: true, kind: "mcp", token: "t", shared: true, options: { personalTokens: true } });
  expect(addedMessage(server({ personalTokens: true, shared: true }))).toEqual({ message: "Research tools shared. Add your own token to use it.", askToken: true });
  expect(addedMessage(server()).message).toBe("Research tools connected with 2 tools");
});

test("a shared cluster takes no token, and a personal one sends its user only when it changed", () => {
  const shared = connectionBody(form({ "connection-name": "HPC", "connection-url": "https://s", "connection-token": "x", "connection-shared": "on", "connection-api-version": "" }), null, "slurm", { admin: true, jobOutput: true });
  expect(shared).toEqual({ name: "HPC", url: "https://s", confirmActions: false, kind: "slurm", shared: true, options: { apiVersion: "", returnOutput: false, files: false } });
  const c = server({ kind: "slurm", user: "jdoe", apiVersion: "" });
  expect(connectionBody(form({ "connection-name": "HPC", "connection-url": "https://s", "connection-user": "jdoe", "connection-api-version": "" }), c, "slurm", { admin: false, jobOutput: false })).toEqual({
    name: "HPC",
    url: "https://s",
    confirmActions: false,
  });
  expect(connectionBody(form({ "connection-name": "HPC", "connection-url": "https://s", "connection-user": "ana", "connection-api-version": "" }), c, "slurm", { admin: false, jobOutput: false }).options).toEqual({ user: "ana", apiVersion: "", files: false });
});

test("a cluster set to reach files sends the session job's settings, and only when they changed", () => {
  const fields = { "connection-name": "HPC", "connection-url": "https://s", "connection-api-version": "", "connection-files": "on", "connection-files-partition": "htc", "connection-files-qos": "", "connection-files-hours": "4", "connection-files-roots": "~,/scratch/$USER" };
  const made = connectionBody(form({ ...fields, "connection-shared": "on" }), null, "slurm", { admin: true, jobOutput: false });
  expect(made.options).toEqual({ apiVersion: "", files: true, filesPartition: "htc", filesQos: "", filesHours: 4, filesRoots: "~,/scratch/$USER" });
  const c = server({ kind: "slurm", shared: true, apiVersion: "", files: true, filesPartition: "htc", filesHours: 4, filesRoots: "~,/scratch/$USER" });
  expect(connectionBody(form(fields), c, "slurm", { admin: true, jobOutput: false }).options).toBeUndefined();
  expect(connectionBody(form({ ...fields, "connection-files-hours": "" }), c, "slurm", { admin: true, jobOutput: false }).options).toEqual({ apiVersion: "", files: true, filesPartition: "htc", filesQos: "", filesRoots: "~,/scratch/$USER" });
  const off = connectionBody(form({ "connection-name": "HPC", "connection-url": "https://s", "connection-api-version": "" }), c, "slurm", { admin: true, jobOutput: false });
  expect(off.options).toEqual({ apiVersion: "", files: false });
});

test("MCP servers lists yours and shared ones, and turns one off", async () => {
  const calls = mockApi(
    (path, options) => {
      if (path === "/api/connections") return { connections: [server(), server({ id: "c2", name: "Campus wiki", shared: true, canManage: false }), server({ id: "k1", kind: "kubernetes", name: "Lab" })] };
      if (options.method === "PATCH") return server({ active: false });
      return {};
    },
    { connections: true },
  );
  renderPage(<McpServersPage />, { user: { role: "user" } });
  expect(await screen.findByText("Research tools")).toBeInTheDocument();
  expect(screen.getByText("Campus wiki")).toBeInTheDocument();
  expect(screen.queryByText("Lab")).toBeNull();
  expect(screen.getAllByText(/1 can make changes/).length).toBe(2);
  const toggle = screen.getByRole("switch", { name: "Use Research tools in my chats" });
  expect(toggle).toBeChecked();
  await userEvent.click(toggle);
  await waitFor(() => expect(calls.find((c) => c.method === "PATCH")).toEqual({ path: "/api/connections/c1", method: "PATCH", body: { enabled: false } }));
  await waitFor(() => expect(screen.getByRole("switch", { name: "Use Research tools in my chats" })).not.toBeChecked());
  await userEvent.click(screen.getAllByRole("button", { name: "2 tools" })[0]!);
  expect(screen.getByText("Asks first")).toBeInTheDocument();
});

test("the page says MCP servers are off when the server answers feature_off", async () => {
  mockApi((path) => (path === "/api/connections" ? new ApiError("Connections are not configured", 503, "feature_off") : {}), { connections: true });
  renderPage(<McpServersPage />);
  expect(await screen.findByRole("heading", { name: "MCP servers are turned off on this server" })).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Retry/ })).toBeNull();
});

test("removing a server is confirmed and says what is deleted", async () => {
  const calls = mockApi(() => ({ connections: [server({ personalTokens: true })] }), { connections: true });
  renderPage(<McpServersPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Remove" }));
  expect(screen.getByText(/Everyone’s saved tokens for it are deleted/)).toBeInTheDocument();
  const dialog = screen.getByRole("alertdialog");
  await userEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(calls.some((c) => c.method === "DELETE" && c.path === "/api/connections/c1")).toBe(true));
});

test("a new chat keeps its tool choices until it exists, then stores them", async () => {
  resetToolsDraft();
  const calls = mockApi(() => ({ connections: [server(), server({ id: "c2", name: "Wiki", shared: true })] }), { connections: true, autoMode: true });
  renderPage(<ToolsButton chatId={null} />);
  await userEvent.click(await screen.findByRole("button", { name: "Tools: 2 of 2 on" }));
  await userEvent.click(screen.getByRole("switch", { name: "Use Wiki in this chat" }));
  await userEvent.click(screen.getByRole("switch", { name: "Auto mode" }));
  expect(screen.getByRole("button", { name: "Tools: 1 of 2 on, Auto mode", hidden: true })).toBeInTheDocument();
  expect(calls.some((c) => c.method === "PATCH")).toBe(false);
  await applyToolsDraft("chat9");
  expect(calls.filter((c) => c.method === "PATCH")).toEqual([
    { path: "/api/conversations/chat9/connections", method: "PATCH", body: { connectionId: "c2", on: false } },
    { path: "/api/conversations/chat9/connections", method: "PATCH", body: { auto: true } },
  ]);
  startAutoDraft();
  resetToolsDraft();
});

test("a folder is its own kind, listed in the chat's tools with its icon, beside a link to Folders, and the Auto note says its changes still ask", async () => {
  const thesis = server({ id: "f1", kind: "folder", name: "thesis", url: "browser://folder", mode: "change", folder: "thesis", tools: folderTools(7) });
  const loose = server({ id: "f2", kind: "folder", name: "plots", url: "browser://folder", mode: "change", folder: "plots", confirmActions: false, tools: folderTools(7) });
  const readOnly = server({ id: "f3", kind: "folder", name: "papers", url: "browser://folder", mode: "read", folder: "papers", tools: folderTools(3) });
  expect(kindOf(thesis)).toBe("folder");
  expect(isFolder(thesis)).toBe(true);
  expect(isFolder(server())).toBe(false);
  expect(KINDS.folder.label).toBe("Folder");
  expect(KINDS.folder.about).toBe("A folder on your computer, opened through this browser: list, read and search its files, and change them when you allow it.");
  expect(TOKEN_HELP.folder).toBe("");
  const note = /Every tool runs without asking/;
  const chooser = async (list: Connection[]) => {
    resetToolsDraft();
    mockApi(() => ({ connections: list }), { connections: true, devices: true, folders: true, autoMode: true });
    const page = renderPage(<ToolsButton chatId={null} />);
    await userEvent.click(await screen.findByRole("button", { name: `Tools: ${list.length} of ${list.length} on` }));
    return page;
  };
  let page = await chooser([server(), thesis]);
  expect(screen.getByText("The model can use the clusters, devices, folders, Globus and MCP servers that are on. Changes apply from the next message.")).toBeInTheDocument();
  const row = screen.getByRole("switch", { name: "Use thesis in this chat" }).parentElement!;
  expect(row.querySelector("svg.lucide-folder-open")).not.toBeNull();
  expect(screen.getByRole("link", { name: "Folders" })).toHaveAttribute("href", "/folders");
  expect(screen.getAllByRole("link").map((a) => a.textContent)).toEqual(["Devices", "Folders", "Connections"]);
  expect(screen.getByText(note).textContent).toMatch(/you won’t be watching\. Changes in your folders still ask\.$/);
  page.unmount();
  // A folder whose changes run without asking adds nothing, nor does one set to Read.
  page = await chooser([server(), loose, readOnly]);
  expect(screen.getByText(note).textContent).toMatch(/you won’t be watching\.$/);
  page.unmount();
  resetToolsDraft();
  // A chat that has read from a folder: Auto mode says its other tools' changes ask too.
  const inChat = [{ id: "k1", kind: "kubernetes", name: "prod", shared: false, tools: 9, on: true, confirmActions: true }];
  // The folder is read after the page loaded its list: opening the dialog reads it again.
  let read = false;
  mockApi(() => ({ connections: inChat, auto: true, afterFolder: read }), { connections: true, clusters: true, folders: true, autoMode: true });
  page = renderPage(<ToolsButton chatId="c1" />);
  const tools = await screen.findByRole("button", { name: "Tools: 1 of 1 on, Auto mode" });
  read = true;
  await userEvent.click(tools);
  await screen.findByText(/so changes through its other tools ask too/);
  expect(screen.getByText(note).textContent).toMatch(/you won’t be watching\. This chat has read from a folder on your computer, so changes through its other tools ask too\.$/);
  page.unmount();
  mockApi(() => ({ connections: inChat, auto: true, afterFolder: false }), { connections: true, clusters: true, folders: true, autoMode: true });
  renderPage(<ToolsButton chatId="c2" />);
  await userEvent.click(await screen.findByRole("button", { name: "Tools: 1 of 1 on, Auto mode" }));
  expect(screen.getByText(note).textContent).toMatch(/you won’t be watching\.$/);
  resetToolsDraft();
});
