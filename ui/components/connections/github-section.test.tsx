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

test("an administrator makes the GitHub App with one button: Chat's own page takes them to GitHub", async () => {
  const calls = mockApi((path) => (path === "/api/github/app/manifest" ? { url: "/api/github/app/start?state=s1" } : view({ setup })), { connections: true });
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname: "/settings/mcp", search: "", assign });
  renderPage(<GithubSection />, { user: { role: "admin" } });
  await userEvent.type(await screen.findByLabelText(/Organization that owns the app/), "example-lab");
  expect(screen.getByLabelText("Let Chat create repositories")).toBeChecked();
  await userEvent.click(screen.getByRole("button", { name: "Create the GitHub App" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("/api/github/app/start?state=s1"));
  expect(calls.find((c) => c.path === "/api/github/app/manifest")?.body).toEqual({ organization: "example-lab", createRepositories: true });
});

test("an app made by hand is entered with the addresses to register shown", async () => {
  const calls = mockApi((_path, options) => (options.method === "PUT" ? view({ app, setup }) : view({ setup })), { connections: true });
  renderPage(<GithubSection />, { user: { role: "admin" } });
  await userEvent.click(await screen.findByText("Enter an app made by hand"));
  expect(await screen.findByLabelText("Callback URL")).toHaveValue("https://chat.example.edu/api/github/callback");
  await userEvent.type(screen.getByLabelText("The app’s address or short name"), "https://github.com/apps/hand-made");
  await userEvent.type(screen.getByLabelText("Client ID"), "Iv1.abc");
  await userEvent.type(screen.getByLabelText("Client secret"), "s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Save app" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/github/app", method: "PUT", body: { slug: "https://github.com/apps/hand-made", clientId: "Iv1.abc", clientSecret: "s3cret" } }));
  expect(await screen.findByRole("link", { name: "Example Chat Git" })).toHaveAttribute("href", app.url);
});

test("a person connects with one button and comes back to the page they were on", async () => {
  const calls = mockApi((path) => (path === "/api/github/connect" ? { url: "https://github.com/login/oauth/authorize?state=s" } : view({ app })), { connections: true });
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname: "/settings/mcp", search: "", assign });
  renderPage(<GithubSection />, { user: { role: "user" } });
  await userEvent.click(await screen.findByRole("button", { name: "Connect GitHub" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?state=s"));
  expect(calls.find((c) => c.path === "/api/github/connect")?.body).toEqual({ next: "/settings/mcp" });
  // People never see the app's setup.
  expect(screen.queryByText("GitHub App")).not.toBeInTheDocument();
});

test("someone connected sees who they are, chooses repositories on GitHub, and can disconnect", async () => {
  const connected = view({ app, account: { kind: "app", login: "jen", status: "connected" } });
  const calls = mockApi((_path, options) => (options.method === "DELETE" ? { ...view({ app }), revoked: true } : connected), { connections: true });
  renderPage(<GithubSection />, { user: { role: "user" } });
  expect(await screen.findByText("jen")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /Choose repositories/ })).toHaveAttribute("href", app.installUrl);
  await userEvent.click(screen.getByRole("button", { name: "Disconnect" }));
  await userEvent.click(await screen.findByRole("button", { name: "Disconnect" }));
  await waitFor(() => expect(calls.find((c) => c.method === "DELETE")?.path).toBe("/api/github/account"));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub disconnected"));
});

test("without an app, a person saves a token once", async () => {
  const calls = mockApi((_path, options) => (options.method === "PUT" ? view({ account: { kind: "token", login: "kim", status: "connected" } }) : view()), { connections: true });
  renderPage(<GithubSection />, { user: { role: "user" } });
  await userEvent.type(await screen.findByLabelText("Personal access token"), "github_pat_abc123456789");
  await userEvent.click(screen.getByRole("button", { name: "Save token" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/github/token", method: "PUT", body: { token: "github_pat_abc123456789" } }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub connected as kim"));
});

test("a connection that ended asks to connect again", async () => {
  mockApi(() => view({ app, account: { kind: "app", login: "jen", status: "reconnect" } }), { connections: true });
  renderPage(<GithubSection />, { user: { role: "user" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("has ended");
  expect(screen.getByRole("button", { name: "Connect again" })).toBeInTheDocument();
});
