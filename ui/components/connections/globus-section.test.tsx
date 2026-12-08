import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { vi } from "vitest";
import { ApiError } from "@/lib/api";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { GlobusSection, type GlobusView } from "./globus-section";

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

test("an administrator registers the app with the redirect address shown, and the secret is sent once", async () => {
  const calls = mockApi((path, options) => (options.method === "PUT" ? { ...set(), ...admin({ clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", hasSecret: true, people: 0 }) } : { configured: false, ...admin() }), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "admin" } });
  expect(await screen.findByLabelText("Redirect address")).toHaveValue("https://chat.example.edu/api/globus/callback");
  expect(screen.getByText(/not a native app/)).toBeInTheDocument();
  await userEvent.type(screen.getByLabelText("Client ID"), " 8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70 ");
  await userEvent.type(screen.getByLabelText("Client secret"), "s3cret/+=");
  await userEvent.click(screen.getByRole("button", { name: "Set up Globus" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/globus/app", method: "PUT", body: { clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", clientSecret: "s3cret/+=" } }));
  expect(await screen.findByText("8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70")).toBeInTheDocument();
  expect(screen.getByText(/0 people connected/)).toBeInTheDocument();
  expect(screen.queryByLabelText("Client secret")).toBeNull();
});

test("a client ID and secret Globus refuses are not saved, and the form says so", async () => {
  mockApi((path, options) => (options.method === "PUT" ? new ApiError("Globus did not accept this client ID and secret. Check both at app.globus.org and enter them again.", 400) : { configured: false, ...admin() }), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "admin" } });
  await userEvent.type(await screen.findByLabelText("Client ID"), "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70");
  await userEvent.type(screen.getByLabelText("Client secret"), "wrong");
  await userEvent.click(screen.getByRole("button", { name: "Set up Globus" }));
  expect(await screen.findByText(/Globus did not accept this client ID and secret/)).toBeInTheDocument();
  expect(screen.getByLabelText("Client secret")).toBeInTheDocument();
});

test("when Globus cannot be reached to check them, the app is saved and the toast says they were not checked", async () => {
  vi.mocked(toast).mockClear();
  mockApi((path, options) => (options.method === "PUT" ? { ...set(), ...admin({ clientId: "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70", hasSecret: true, people: 0 }), checked: false } : { configured: false, ...admin() }), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "admin" } });
  await userEvent.type(await screen.findByLabelText("Client ID"), "8d2c6a3e-1f0b-4c5d-9e7a-2b3c4d5e6f70");
  await userEvent.type(screen.getByLabelText("Client secret"), "s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Set up Globus" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Globus is set up, but Globus could not be reached to check the client ID and secret. If connecting fails, check both at app.globus.org."));
});

test("the section says a transfer asks first unless the chat is in Auto mode or allowed for that chat", async () => {
  mockApi(() => set(), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "user" } });
  expect(await screen.findByText(/starting or cancelling a transfer asks you first, unless the chat is in Auto mode or you allowed it for that chat/)).toBeInTheDocument();
});

test("an address Globus will not take is pointed out", async () => {
  mockApi(() => ({ configured: false, ...admin({ redirectUri: "http://chat.example.edu/api/globus/callback", redirectAllowed: false }) }), { connections: true });
  renderPage(<GlobusSection />, { user: { role: "admin" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("Globus takes only https addresses, or http on localhost");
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
  const calls = mockApi((path, options) => (options.method === "DELETE" ? { ...set(), revoked: true } : options.method === "PATCH" ? {} : set({ account: { state: "connected", identity: "ada@uni.example" } })), { connections: true });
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
