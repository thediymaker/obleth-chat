import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import type { GlobusView } from "@/lib/globus";
import { GlobusSection } from "./globus-section";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("next/navigation", () => ({ usePathname: () => "/settings/mcp", useRouter: () => ({ push: vi.fn() }) }));

const set = (more: Partial<GlobusView> = {}): GlobusView => ({ configured: true, connectionId: "g1", enabled: true, optedOut: false, account: { state: "none" }, ...more });
const admin = (more: Partial<GlobusView> = {}): Partial<GlobusView> => ({ redirectUri: "https://chat.example.edu/api/globus/callback", redirectAllowed: true, ...more });

afterEach(() => vi.unstubAllGlobals());

test("people see nothing about Globus until an administrator sets it up", async () => {
  const calls = mockApi(() => ({ configured: false }), { connections: true });
  const { container } = renderPage(<GlobusSection />, { user: { role: "user" } });
  await waitFor(() => expect(calls.some((c) => c.path === "/api/globus")).toBe(true));
  expect(container.textContent).toBe("");
});

test("an administrator is pointed to the admin page until Globus is set up, and sees only their own account after", async () => {
  mockApi(() => ({ configured: false, ...admin() }), { connections: true });
  const before = renderPage(<GlobusSection />, { user: { role: "admin" } });
  expect(await screen.findByRole("link", { name: "Set it up in Administration › System" })).toHaveAttribute("href", "/settings/admin/system?show=globus");
  expect(screen.queryByLabelText("Client secret")).toBeNull();
  before.unmount();
  mockApi(() => ({ ...set({ account: { state: "connected", identity: "ada@uni.example" } }), ...admin({ clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", people: 1 }) }), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "admin" } });
  expect(await screen.findByText("ada@uni.example")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Remove Globus" })).toBeNull();
  expect(screen.queryByText("8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70")).toBeNull();
});

test("the section says a transfer asks first unless the chat is in Auto mode or allowed for that chat", async () => {
  mockApi(() => set(), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "user" } });
  expect(await screen.findByText(/writing a file and starting or cancelling a transfer ask you first, unless the chat is in Auto mode or you allowed it for that chat/)).toBeInTheDocument();
});

test("a person connects through Globus, and sees whom they are connected as", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname: "/settings/mcp", assign });
  const calls = mockApi((path) => (path === "/api/globus/connect" ? { url: "https://auth.globus.org/v2/oauth2/authorize?state=s" } : set()), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "user" } });
  expect(await screen.findByText(/Not connected/)).toBeInTheDocument();
  expect(screen.queryByText("Globus app")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: /Connect/ }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://auth.globus.org/v2/oauth2/authorize?state=s"));
  expect(calls.find((c) => c.path === "/api/globus/connect")).toEqual({ path: "/api/globus/connect", method: "POST", body: { scopes: [], parameters: {}, next: "/settings/mcp" } });
});

test("connected: Globus can be switched off for one's chats, and disconnecting is confirmed", async () => {
  const calls = mockApi((_path, options) => (options.method === "DELETE" ? { ...set(), revoked: true } : options.method === "PATCH" ? {} : set({ account: { state: "connected", identity: "ada@uni.example" } })), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "user" } });
  expect(await screen.findByText("ada@uni.example")).toBeInTheDocument();
  expect(screen.getByText(/Connected as/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("switch", { name: "Use Globus in my chats" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PATCH")).toEqual({ path: "/api/connections/g1", method: "PATCH", body: { optedOut: true } }));
  await userEvent.click(screen.getByRole("button", { name: "Disconnect" }));
  const dialog = screen.getByRole("alertdialog");
  expect(dialog).toHaveTextContent("revoke its access");
  await userEvent.click(within(dialog).getByRole("button", { name: "Disconnect" }));
  await waitFor(() => expect(calls.some((c) => c.method === "DELETE" && c.path === "/api/globus/account")).toBe(true));
  expect(await screen.findByText(/Not connected/)).toBeInTheDocument();
});

test("a sign-in Globus ended asks the person to connect again", async () => {
  mockApi(() => set({ account: { state: "reconnect", identity: "ada@uni.example" } }), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "user" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("Your Globus sign-in as ada@uni.example has ended");
  expect(screen.getByRole("button", { name: /Connect again/ })).toBeInTheDocument();
  expect(screen.queryByRole("switch")).toBeNull();
});
