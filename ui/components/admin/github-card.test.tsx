import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import type { GithubView } from "@/lib/code/github";
import { GithubSetupCard } from "./github-card";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));

const app = { name: "Example Chat Git", slug: "example-chat-git", url: "https://github.com/apps/example-chat-git", installUrl: "https://github.com/apps/example-chat-git/installations/new", createsRepositories: true };
const setup = { homepage: "https://chat.example.edu", callbackUrl: "https://chat.example.edu/api/github/callback", setupUrl: "https://chat.example.edu/settings/mcp?github=installed" };
const view = (more: Partial<GithubView> = {}): GithubView => ({ available: true, app: null, account: null, ...more });

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

test("nothing shows where the server cannot keep connections", async () => {
  const calls = mockApi(() => view({ available: false }), { connections: true });
  const { container } = renderPage(<GithubSetupCard />);
  await waitFor(() => expect(calls.some((c) => c.path === "/api/github")).toBe(true));
  expect(container.textContent).toBe("");
});

test("before it is set up, the card says what the registration is and that it gives no access", async () => {
  mockApi(() => view({ setup }), { connections: true });
  renderPage(<GithubSetupCard />);
  expect(await screen.findByText(/Set up once for this server/)).toBeInTheDocument();
  expect(screen.getByText(/no access to anyone’s GitHub/)).toBeInTheDocument();
  expect(screen.queryByLabelText("Personal access token")).toBeNull();
});

test("an administrator makes the GitHub App with one button: Chat's own page takes them to GitHub", async () => {
  const calls = mockApi((path) => (path === "/api/github/app/manifest" ? { url: "/api/github/app/start?state=s1" } : view({ setup })), { connections: true });
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname: "/settings/admin/system", search: "", assign });
  renderPage(<GithubSetupCard />);
  await userEvent.type(await screen.findByLabelText(/Organization that owns the app/), "example-lab");
  // The permission that also allows deleting repositories is asked for only when ticked.
  expect(screen.getByLabelText("Let Chat create repositories")).not.toBeChecked();
  await userEvent.click(screen.getByRole("button", { name: "Create the GitHub App" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("/api/github/app/start?state=s1"));
  expect(calls.find((c) => c.path === "/api/github/app/manifest")?.body).toEqual({ organization: "example-lab", createRepositories: false });
});

test("an app made by hand is entered with the addresses to register shown", async () => {
  const calls = mockApi((_path, options) => (options.method === "PUT" ? view({ app, setup }) : view({ setup })), { connections: true });
  renderPage(<GithubSetupCard />);
  await userEvent.click(await screen.findByText("Already registered an app at GitHub yourself? Enter it"));
  expect(await screen.findByLabelText("Callback URL")).toHaveValue("https://chat.example.edu/api/github/callback");
  await userEvent.type(screen.getByLabelText("The app’s address or short name"), "https://github.com/apps/hand-made");
  await userEvent.type(screen.getByLabelText("Client ID"), "Iv1.abc");
  await userEvent.type(screen.getByLabelText("Client secret"), "s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Save app" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/github/app", method: "PUT", body: { slug: "https://github.com/apps/hand-made", clientId: "Iv1.abc", clientSecret: "s3cret" } }));
  expect(await screen.findByRole("link", { name: "Example Chat Git" })).toHaveAttribute("href", app.url);
});

test("once set up, the card names the app and can remove it; nobody's account is shown", async () => {
  const calls = mockApi((_path, options) => (options.method === "DELETE" ? view({ setup }) : view({ app, setup, account: { login: "ana", status: "connected" } })), { connections: true });
  renderPage(<GithubSetupCard />);
  expect(await screen.findByRole("link", { name: "Example Chat Git" })).toHaveAttribute("href", app.url);
  expect(screen.getByText(/may create repositories/)).toBeInTheDocument();
  expect(screen.getByText(/also allows deleting the repositories/)).toBeInTheDocument();
  expect(screen.queryByText("ana")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Remove the app" }));
  await userEvent.click(await screen.findByRole("button", { name: "Remove" }));
  await waitFor(() => expect(calls.find((c) => c.method === "DELETE")?.path).toBe("/api/github/app"));
  expect(await screen.findByRole("button", { name: /Create the GitHub App/ })).toBeInTheDocument();
});

test("the address that names a card carries no hash, which Chat would read as an old-style address, and brings the card into view", async () => {
  const { GITHUB_SETUP } = await import("@/lib/code/github");
  const { GLOBUS_SETUP } = await import("@/components/connections/globus-section");
  const { hashPath } = await import("@/lib/hash-links");
  for (const address of [GITHUB_SETUP, GLOBUS_SETUP]) {
    const url = new URL(address, "https://chat.example.edu");
    expect(hashPath(url.hash)).toBeNull();
    expect(url.pathname).toBe("/settings/admin/system");
  }
  const seen = vi.fn();
  Element.prototype.scrollIntoView = seen;
  vi.stubGlobal("location", { ...window.location, pathname: "/settings/admin/system", search: "?show=github", hash: "" });
  mockApi(() => view({ setup }), { connections: true });
  renderPage(<GithubSetupCard />);
  await screen.findByRole("button", { name: /Create the GitHub App/ });
  await waitFor(() => expect(seen).toHaveBeenCalled());
});
