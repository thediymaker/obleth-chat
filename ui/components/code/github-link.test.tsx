import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { beforeEach, expect, test, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { ApiError } from "@/lib/api";
import type { CodeLink, GithubView } from "@/lib/code/github";
import type { CodeOverview } from "@/lib/code/model";
import { GithubCard } from "./github-link";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("next/navigation", () => ({ usePathname: () => "/projects/p1/code", useRouter: () => ({ push: vi.fn() }) }));

const app = { name: "Example Chat Git", slug: "example-chat-git", url: "https://github.com/apps/example-chat-git", installUrl: "https://github.com/apps/example-chat-git/installations/new", createsRepositories: true };
const connected: GithubView = { available: true, app, account: { login: "jen", status: "connected" } };
const link = (more: Partial<CodeLink> = {}): CodeLink => ({
  repository: "jen/gaudi",
  owner: "jen",
  name: "gaudi",
  branch: "main",
  url: "https://github.com/jen/gaudi",
  private: true,
  autoPush: false,
  toPush: 2,
  toPull: 0,
  checkedAt: new Date().toISOString(),
  mine: true,
  ...more,
});
const overview = (more: Partial<CodeOverview> = {}): CodeOverview => ({ main: { sha: "b".repeat(40), commits: 3, bytes: 10 }, chats: [], exports: [], limits: { bytes: 1 }, ...more });
const repos = {
  login: "jen",
  more: false,
  accounts: [
    { id: 1, login: "jen", organization: false, all: false },
    { id: 2, login: "example-lab", organization: true, all: true },
  ],
  repositories: [
    { id: 10, fullName: "jen/gaudi", owner: "jen", name: "gaudi", private: true, defaultBranch: "main", canPush: true },
    { id: 11, fullName: "example-lab/site", owner: "example-lab", name: "site", private: false, defaultBranch: "main", canPush: true },
  ],
};

beforeEach(() => vi.mocked(toast).mockClear());

test("a linked project shows what waits and pushes with one click", async () => {
  const calls = mockApi((path) => (path === "/api/github" ? connected : path.endsWith("/push") ? { pushed: 2 } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link() })} mine />);
  expect(await screen.findByText("2 commits to push")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /jen\/gaudi/ })).toHaveAttribute("href", "https://github.com/jen/gaudi");
  await userEvent.click(await screen.findByRole("button", { name: "Push 2" }));
  await waitFor(() => expect(calls.find((c) => c.path === "/api/projects/p1/code/push")?.method).toBe("POST"));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Pushed 2 commits to GitHub"));
  // It was looked at a moment ago, so GitHub is not asked again on opening.
  expect(calls.some((c) => c.path.endsWith("/link/check"))).toBe(false);
});

test("a stale look at GitHub is refreshed quietly when the tab opens", async () => {
  const calls = mockApi((path) => (path === "/api/github" ? connected : { link: link() }), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link({ checkedAt: new Date(Date.now() - 600_000).toISOString() }) })} mine />);
  await waitFor(() => expect(calls.some((c) => c.path === "/api/projects/p1/code/link/check")).toBe(true));
});

test("a branch that takes only pull requests gets one", async () => {
  const calls = mockApi(
    (path) =>
      path === "/api/github"
        ? connected
        : path.endsWith("/push")
          ? new ApiError("GitHub takes changes to main only through pull requests. Open a pull request instead", 409, "github_protected")
          : path.endsWith("/pull-request")
            ? { url: "https://github.com/jen/gaudi/pull/3", branch: "chat/gaudi", existing: false }
            : {},
    { connections: true },
  );
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link() })} mine />);
  await userEvent.click(await screen.findByRole("button", { name: "Push 2" }));
  await userEvent.click(await screen.findByRole("button", { name: "Open a pull request" }));
  expect(await screen.findByRole("link", { name: /Open the pull request/ })).toHaveAttribute("href", "https://github.com/jen/gaudi/pull/3");
  expect(calls.find((c) => c.path.endsWith("/pull-request"))?.method).toBe("POST");
});

test("a branch that got commits on GitHub is said to stay as it is", async () => {
  mockApi(
    (path) =>
      path === "/api/github" ? connected : path.endsWith("/pull") ? new ApiError("GitHub and this project both changed plot.py", 409, "github_conflict") : path.endsWith("/pull-request") ? { url: "https://github.com/jen/gaudi/pull/4", branch: "chat/gaudi-1-2", existing: false, left: "chat/gaudi-1" } : {},
    { connections: true },
  );
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link({ toPull: 1 }) })} mine />);
  await userEvent.click(await screen.findByRole("button", { name: "Pull 1" }));
  await userEvent.click(await screen.findByRole("button", { name: "Open a pull request" }));
  expect(await screen.findByText(/chat\/gaudi-1 has commits this project does not have, so it stays as it is/)).toBeInTheDocument();
});

test("a public repository is said to be public, and the first push asks", async () => {
  const calls = mockApi((path) => (path === "/api/github" ? connected : path.endsWith("/push") ? new ApiError("jen/gaudi is public: everyone can read the code pushed there, and its whole history", 409, "github_public") : path.endsWith("/push?public=true") ? { pushed: 2 } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link({ private: false }) })} mine />);
  expect(await screen.findByText("Public")).toBeInTheDocument();
  await userEvent.click(await screen.findByRole("button", { name: "Push 2" }));
  const dialog = await screen.findByRole("alertdialog");
  expect(within(dialog).getByText(/2 commits would go there now/)).toBeInTheDocument();
  expect(toast).not.toHaveBeenCalled();
  await userEvent.click(within(dialog).getByRole("button", { name: "Push" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Pushed 2 commits to GitHub"));
  expect(calls.filter((c) => c.path.includes("/push")).map((c) => c.path)).toEqual(["/api/projects/p1/code/push", "/api/projects/p1/code/push?public=true"]);
});

test("someone who has not connected is asked to, not for a token", async () => {
  mockApi((path) => (path === "/api/github" ? { available: true, app, account: null } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link({ mine: false }) })} mine={false} />);
  expect(await screen.findByRole("button", { name: "Connect GitHub" })).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Push/ })).not.toBeInTheDocument();
  // Nobody to push as yet, and the link itself is the owner's.
  expect(screen.queryByLabelText("Push after your Syncs")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Remove link" })).not.toBeInTheDocument();
});

test("a member who is not the owner chooses for their own Syncs", async () => {
  const calls = mockApi((path, options) => (path === "/api/github" ? connected : options.method === "PATCH" ? { link: link({ mine: false, autoPush: true }) } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link({ mine: false }) })} mine={false} />);
  const own = await screen.findByRole("switch", { name: /Push after your Syncs/ });
  expect(own).not.toBeChecked();
  expect(screen.getByText(/Everyone in the project chooses this for themselves/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Remove link" })).not.toBeInTheDocument();
  await userEvent.click(own);
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Your Syncs now go on to GitHub"));
  expect(calls.find((c) => c.method === "PATCH")).toMatchObject({ path: "/api/projects/p1/code/link", body: { autoPush: true } });
});

test("a push whose link was changed meanwhile says so", async () => {
  const notice = "The code went to jen/gaudi, but the project is no longer linked there";
  mockApi((path) => (path === "/api/github" ? connected : path.endsWith("/push") ? { pushed: 2, notice } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ link: link() })} mine />);
  await userEvent.click(await screen.findByRole("button", { name: "Push 2" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith(notice));
});

test("the owner links a project to a repository picked from a list", async () => {
  const calls = mockApi((path, options) => (path === "/api/github" ? connected : path === "/api/github/repositories" ? repos : options.method === "PUT" ? { link: link({ repository: "example-lab/site", toPush: 3 }), created: false } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview()} mine />);
  await userEvent.click(await screen.findByRole("button", { name: "Link a repository" }));
  const dialog = await screen.findByRole("dialog");
  // A project that has code starts on "A new one", with its name as the repository's.
  expect(within(dialog).getByLabelText("Repository")).toHaveValue("gaudi");
  await userEvent.click(within(dialog).getByLabelText("One of yours"));
  await userEvent.type(within(dialog).getByLabelText("Find a repository"), "site");
  await userEvent.click(await within(dialog).findByRole("radio", { name: /example-lab\/site/ }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Link" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/projects/p1/code/link", method: "PUT", body: { repository: "example-lab/site" } }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Linked to example-lab/site"));
  expect(calls.some((c) => c.path.endsWith("/pull"))).toBe(false);
});

test("a new repository is created under the chosen owner and gets the code", async () => {
  const calls = mockApi((path, options) => (path === "/api/github" ? connected : path === "/api/github/repositories" ? repos : options.method === "PUT" ? { link: link({ toPush: 0 }), created: true } : {}), { connections: true });
  renderPage(<GithubCard projectId="p1" name="Gaudi benchmarks" overview={overview()} mine />);
  await userEvent.click(await screen.findByRole("button", { name: "Link a repository" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.change(within(dialog).getByLabelText("Repository"), { target: { value: "gaudi" } });
  await userEvent.click(within(dialog).getByRole("button", { name: "Create and link" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")?.body).toEqual({ create: { owner: "jen", name: "gaudi", private: true } }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Created jen/gaudi and pushed the project’s code"));
});

test("an empty project takes the linked repository's code", async () => {
  const calls = mockApi(
    (path, options) => (path === "/api/github" ? connected : path === "/api/github/repositories" ? repos : options.method === "PUT" ? { link: link({ toPush: 0 }), created: false, pulled: 12 } : {}),
    { connections: true },
  );
  renderPage(<GithubCard projectId="p1" name="Gaudi" overview={overview({ main: null })} mine />);
  await userEvent.click(await screen.findByRole("button", { name: "Link a repository" }));
  const dialog = await screen.findByRole("dialog");
  await userEvent.click(await within(dialog).findByRole("radio", { name: /jen\/gaudi/ }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Link and copy its code" }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("Linked to jen/gaudi and copied 12 commits"));
  // The server copies the code as it links.
  expect(calls.some((c) => c.path.endsWith("/pull"))).toBe(false);
});
