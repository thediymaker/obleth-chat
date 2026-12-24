import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { beforeEach, expect, test, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { type FakeStore, fakeStore } from "@/components/workspace/test-store";
import { chatDraft } from "@/lib/chat/chat-draft";
import type { CodeLink, GithubView } from "@/lib/code/github";
import type { CodeOverview } from "@/lib/code/model";
import { RepositoryButton } from "./chat-repository";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("@/components/chat/chat-provider", () => import("@/components/workspace/test-store"));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("next/navigation", () => ({ usePathname: () => "/chat/c1", useRouter: () => ({ push: vi.fn() }) }));

const app = { name: "Example Chat Git", slug: "example-chat-git", url: "https://github.com/apps/example-chat-git", installUrl: "https://github.com/apps/example-chat-git/installations/new", createsRepositories: true };
const connected: GithubView = { available: true, app, account: { login: "jen", status: "connected" } };
const link: CodeLink = { repository: "jen/gaudi", owner: "jen", name: "gaudi", branch: "main", url: "https://github.com/jen/gaudi", private: true, autoPush: false, toPush: 2, toPull: 0, checkedAt: new Date().toISOString(), mine: true };
const overview = (more: Partial<CodeOverview> = {}): CodeOverview => ({ main: { sha: "b".repeat(40), commits: 3, bytes: 10 }, chats: [], exports: [], limits: { bytes: 1 }, ...more });
const repos = {
  login: "jen",
  more: false,
  accounts: [{ id: 1, login: "jen", organization: false, all: true }],
  repositories: [
    { id: 10, fullName: "jen/gaudi", owner: "jen", name: "gaudi", private: true, defaultBranch: "main", canPush: true },
    { id: 11, fullName: "jen/site", owner: "jen", name: "site", private: false, defaultBranch: "main", canPush: true },
  ],
};
const gaudi = { id: "p9", name: "gaudi", color: "blue", mine: true };
const features = { connections: true, code: true };

let store: FakeStore;
beforeEach(() => {
  vi.mocked(toast).mockClear();
  chatDraft.reset();
  store = fakeStore();
});

test("nothing shows in a chat until GitHub is set up on this server", async () => {
  const calls = mockApi((path) => (path === "/api/github" ? { available: true, app: null, account: null } : { project: null }), features);
  renderPage(<RepositoryButton conversationId="c1" />);
  await waitFor(() => expect(calls.some((c) => c.path === "/api/github")).toBe(true));
  expect(screen.queryByRole("button", { name: "GitHub" })).not.toBeInTheDocument();
});

test("a chat picks one of the person's repositories and goes into its project, with a workspace", async () => {
  let project: typeof gaudi | null = null;
  const calls = mockApi((path, options) => {
    if (path === "/api/github") return connected;
    if (path === "/api/github/repositories") return repos;
    if (path === "/api/github/project") return { project: { id: "p9", name: "gaudi" }, link: { ...link, toPush: 0 }, made: true, created: false, pulled: 3 };
    if (path === "/api/conversations/c1/project") {
      if (options.method === "PUT") project = gaudi;
      return { project };
    }
    if (path === "/api/projects/p9/code") return overview({ link: { ...link, toPush: 0 } });
    return {};
  }, features);
  renderPage(<RepositoryButton conversationId="c1" />);
  await userEvent.click(await screen.findByRole("button", { name: "GitHub" }));
  const dialog = await screen.findByRole("dialog", { name: "Work on a repository" });
  await userEvent.click(await within(dialog).findByRole("radio", { name: /jen\/gaudi/ }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Work on it" }));
  await waitFor(() => expect(calls.find((c) => c.path === "/api/github/project")).toEqual({ path: "/api/github/project", method: "POST", body: { repository: "jen/gaudi" } }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/conversations/c1/project", method: "PUT", body: { projectId: "p9" } }));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("This chat works on jen/gaudi, in the new project “gaudi”"));
  // The repository's code is of use in a workspace, so the chat gets one.
  await waitFor(() => expect(store.toggleWorkspace).toHaveBeenCalled());
  // The button now names the repository.
  expect(await screen.findByRole("button", { name: "GitHub: jen/gaudi" })).toHaveTextContent("gaudi");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

test("a chat that has not started keeps the repository until its first message", async () => {
  let projects: (typeof gaudi)[] = [];
  const calls = mockApi((path) => {
    if (path === "/api/github") return connected;
    if (path === "/api/github/repositories") return repos;
    if (path === "/api/github/project") {
      projects = [gaudi];
      return { project: { id: "p9", name: "gaudi" }, link, made: false, created: false, pulled: 0 };
    }
    if (path === "/api/projects") return { projects, groups: [] };
    if (path === "/api/projects/p9/code") return overview({ link });
    return {};
  }, features);
  store.route = { page: "home", id: "" };
  renderPage(<RepositoryButton conversationId={null} />);
  await userEvent.click(await screen.findByRole("button", { name: "GitHub" }));
  const dialog = await screen.findByRole("dialog", { name: "Work on a repository" });
  await userEvent.click(await within(dialog).findByRole("radio", { name: /jen\/gaudi/ }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Work on it" }));
  await waitFor(() => expect(chatDraft.get().project).toBe("p9"));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("The new chat works on jen/gaudi, in the project “gaudi”"));
  expect(calls.some((c) => c.method === "PUT")).toBe(false);
  expect(await screen.findByRole("button", { name: "GitHub: jen/gaudi" })).toBeInTheDocument();
});

test("a chat in a linked project shows the repository and pushes from there", async () => {
  const calls = mockApi((path) => {
    if (path === "/api/github") return connected;
    if (path === "/api/conversations/c1/project") return { project: { ...gaudi, id: "p1", name: "Gaudi" } };
    if (path === "/api/projects/p1/code") return overview({ link });
    if (path === "/api/projects/p1/code/push") return { pushed: 2 };
    return {};
  }, features);
  renderPage(<RepositoryButton conversationId="c1" />);
  const button = await screen.findByRole("button", { name: "GitHub: jen/gaudi" });
  // Two commits wait to be pushed.
  expect(button).toHaveTextContent("gaudi2");
  await userEvent.click(button);
  const dialog = await screen.findByRole("dialog", { name: "GitHub" });
  expect(within(dialog).getByText("2 commits to push")).toBeInTheDocument();
  await userEvent.click(within(dialog).getByRole("button", { name: "Push 2" }));
  await waitFor(() => expect(calls.find((c) => c.path === "/api/projects/p1/code/push")?.method).toBe("POST"));
  expect(within(dialog).getByRole("link", { name: "Open the project’s Code tab" })).toHaveAttribute("href", "/projects/p1/code");
});

test("the owner of a project without a link picks one for it from the chat", async () => {
  const calls = mockApi((path, options) => {
    if (path === "/api/github") return connected;
    if (path === "/api/github/repositories") return repos;
    if (path === "/api/conversations/c1/project") return { project: { ...gaudi, id: "p1", name: "Gaudi" } };
    if (path === "/api/projects/p1/code") return overview({ main: null });
    if (options.method === "PUT") return { link: { ...link, toPush: 0 }, created: false };
    return {};
  }, features);
  renderPage(<RepositoryButton conversationId="c1" />);
  await userEvent.click(await screen.findByRole("button", { name: "GitHub" }));
  const dialog = await screen.findByRole("dialog", { name: "Link a repository" });
  await userEvent.click(await within(dialog).findByRole("radio", { name: /jen\/site/ }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Link and copy its code" }));
  await waitFor(() => expect(calls.find((c) => c.method === "PUT")).toEqual({ path: "/api/projects/p1/code/link", method: "PUT", body: { repository: "jen/site" } }));
});

test("someone who has not connected GitHub is asked to, from the chat", async () => {
  mockApi((path) => (path === "/api/github" ? { ...connected, account: null } : { project: null }), features);
  renderPage(<RepositoryButton conversationId="c1" />);
  await userEvent.click(await screen.findByRole("button", { name: "GitHub" }));
  const dialog = await screen.findByRole("dialog", { name: "GitHub" });
  expect(within(dialog).getByRole("button", { name: /Connect GitHub/ })).toBeInTheDocument();
  expect(within(dialog).queryByLabelText(/token/i)).not.toBeInTheDocument();
});
