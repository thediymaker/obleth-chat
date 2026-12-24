import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import type { GithubView } from "@/lib/code/github";
import { GithubSection } from "./github-section";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("next/navigation", () => ({ usePathname: () => "/settings/mcp", useRouter: () => ({ push: vi.fn() }) }));

const app = { name: "Example Chat Git", slug: "example-chat-git", url: "https://github.com/apps/example-chat-git", installUrl: "https://github.com/apps/example-chat-git/installations/new", createsRepositories: true };
const setup = { homepage: "https://chat.example.edu", callbackUrl: "https://chat.example.edu/api/github/callback", setupUrl: "https://chat.example.edu/settings/mcp?github=installed" };
const view = (more: Partial<GithubView> = {}): GithubView => ({ available: true, app: null, account: null, ...more });

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

test("nothing shows where the server cannot keep connections", async () => {
  const calls = mockApi(() => view({ available: false }), { connections: true });
  const { container } = renderPage(<GithubSection />, { user: { role: "user" } });
  await waitFor(() => expect(calls.some((c) => c.path === "/api/github")).toBe(true));
  expect(container.textContent).toBe("");
});

test("a person connects with one button and comes back to the page they were on", async () => {
  const calls = mockApi((path) => (path === "/api/github/connect" ? { url: "https://github.com/login/oauth/authorize?state=s" } : view({ app })), { connections: true });
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname: "/settings/mcp", search: "", assign });
  renderPage(<GithubSection />, { user: { role: "user" } });
  await userEvent.click(await screen.findByRole("button", { name: "Connect GitHub" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?state=s"));
  expect(calls.find((c) => c.path === "/api/github/connect")?.body).toEqual({ next: "/settings/mcp" });
  // The app's setup is not on this page.
  expect(screen.queryByRole("button", { name: /Create the GitHub App/ })).toBeNull();
});

test("someone connected sees who they are, chooses repositories on GitHub, and can disconnect", async () => {
  const connected = view({ app, account: { login: "jen", status: "connected" } });
  const calls = mockApi((_path, options) => (options.method === "DELETE" ? { ...view({ app }), revoked: true } : connected), { connections: true });
  renderPage(<GithubSection />, { user: { role: "user" } });
  expect(await screen.findByText("jen")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /Choose repositories/ })).toHaveAttribute("href", app.installUrl);
  await userEvent.click(screen.getByRole("button", { name: "Disconnect" }));
  await userEvent.click(await screen.findByRole("button", { name: "Disconnect" }));
  await waitFor(() => expect(calls.find((c) => c.method === "DELETE")?.path).toBe("/api/github/account"));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub disconnected"));
});

test("until the server is registered, people see nothing and an administrator is pointed to the admin page", async () => {
  mockApi(() => view({ setup }), { connections: true });
  const person = renderPage(<GithubSection />, { user: { role: "user" } });
  await waitFor(() => expect(person.container).toBeEmptyDOMElement());
  person.unmount();
  renderPage(<GithubSection />, { user: { role: "admin" } });
  expect(await screen.findByRole("link", { name: "Set it up once in Administration › System" })).toHaveAttribute("href", "/settings/admin/system?show=github");
  // The setup itself is not on this page, and nobody is asked for a token.
  expect(screen.queryByRole("button", { name: /Create the GitHub App/ })).toBeNull();
  expect(screen.queryByLabelText("Personal access token")).toBeNull();
});

test("an administrator sees only their own account here once the server is registered", async () => {
  mockApi(() => view({ app, setup, account: { login: "ana", status: "connected" } }), { connections: true });
  renderPage(<GithubSection />, { user: { role: "admin" } });
  expect(await screen.findByText("ana")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Remove the app" })).toBeNull();
  expect(screen.queryByRole("link", { name: /Administration › System/ })).toBeNull();
});

test("a connection that ended asks to connect again", async () => {
  mockApi(() => view({ app, account: { login: "jen", status: "reconnect" } }), { connections: true });
  renderPage(<GithubSection />, { user: { role: "user" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("has ended");
  expect(screen.getByRole("button", { name: "Connect again" })).toBeInTheDocument();
});
