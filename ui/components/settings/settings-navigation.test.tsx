import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, vi } from "vitest";
import { AdminPage, adminLocation } from "@/components/admin/admin-page";
import { Sidebar } from "@/components/app-shell/sidebar";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { ApiError, api, type RequestOptions } from "@/lib/api";
import { hashPath } from "@/lib/hash-links";
import { TokensCard } from "./account-cards";
import { SettingsFrame } from "./settings-frame";
import { SETTINGS, findSettings, menuHref, pageName } from "./settings-index";
import { chatPage, forgetChatPage, rememberChatPage } from "@/lib/chat-page";
import { OPEN_NAVIGATION_EVENT } from "./settings-menu";

const nav = vi.hoisted(() => ({ path: "/settings", push: vi.fn() }));
vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("next/navigation", () => ({ usePathname: () => nav.path, useRouter: () => ({ push: nav.push, replace: vi.fn() }), useSearchParams: () => new URLSearchParams(window.location.search) }));
vi.mock("@/components/chat/chat-provider", () => ({ NEW_CHAT_EVENT: "new-chat", useChatSelect: () => "" }));
vi.mock("@/components/chat/chat-menu", () => ({ ChatMenuItems: () => null }));
vi.mock("@/components/routines/api", () => ({ useRoutineBadge: () => ({ data: 0 }) }));

beforeEach(() => {
  nav.path = "/settings";
  nav.push.mockClear();
  sessionStorage.clear();
});

const sidebar = (path: string, { role = "admin" as "admin" | "user", features = { connections: true } as Record<string, boolean>, onNavigate = undefined as (() => void) | undefined } = {}) => {
  nav.path = path;
  mockApi((p) => (p === "/api/conversations" ? [] : {}), features);
  return renderPage(<Sidebar onNavigate={onNavigate} onSearch={() => {}} onFeedback={() => {}} />, { user: { role } });
};
const menu = () => screen.getByRole("navigation", { name: "Settings" });
const links = (el: HTMLElement) => within(el).queryAllByRole("link").map((a) => a.textContent);

test("old administration links land on the same page, and groups keep their id", () => {
  expect(hashPath("#admin/models")).toBe("/settings/admin/models");
  expect(hashPath("#settings/admin/groups/group-123")).toBe("/settings/admin/groups/group-123");
  expect(adminLocation(["groups", "group-123"])).toEqual({ section: "groups", groupId: "group-123" });
  expect(adminLocation([])).toEqual({ section: "users", groupId: "" });
  expect(adminLocation(["nope"])).toEqual({ section: "users", groupId: "" });
  expect(adminLocation(["models", "x"])).toEqual({ section: "models", groupId: "" });
});

test("every address has its page in the menu", () => {
  expect(menuHref("/settings")).toBe("/settings");
  expect(menuHref("/settings/usage")).toBe("/settings/usage");
  expect(menuHref("/settings/admin")).toBe("/settings/admin/users");
  expect(menuHref("/settings/admin/nope")).toBe("/settings/admin/users");
  expect(menuHref("/settings/admin/groups/group-123")).toBe("/settings/admin/groups");
  expect(pageName("/settings/usage", { admin: false, features: {} })).toBe("Usage");
  expect(pageName("/settings/admin/system", { admin: false, features: {} })).toBe("");
});

test("Settings puts its menu where the chat list was, with every page for an administrator", async () => {
  sidebar("/settings/usage");
  await waitFor(() => expect(links(menu())).toContain("Secrets"));
  expect(links(menu())).toEqual(["Personal", "Usage", "Connections", "Secrets", "People", "Groups", "Usage & limits", "Insights", "Feedback", "Activity", "Models", "Workspaces", "Branding", "System"]);
  for (const name of ["You", "People", "Use", "Server"]) expect(within(menu()).getByRole("group", { name })).toBeInTheDocument();
  expect(within(menu()).getByText("Administration")).toBeInTheDocument();
  expect(within(menu()).getByRole("link", { name: "Usage" })).toHaveAttribute("aria-current", "page");
  expect(within(menu()).getByRole("link", { name: "Usage" })).toHaveAttribute("href", "/settings/usage");
  expect(screen.queryByRole("button", { name: /New chat/ })).toBeNull();
  expect(screen.queryByText("Recent")).toBeNull();
  // The profile menu stays at the bottom, with Sign out.
  await userEvent.click(screen.getByRole("button", { name: /Ana/ }));
  expect(await screen.findByRole("menuitem", { name: "Sign out" })).toBeInTheDocument();
});

test("an ordinary person sees only their own pages, and connections only where they are on", async () => {
  const first = sidebar("/settings", { role: "user", features: {} });
  expect(links(menu())).toEqual(["Personal", "Usage"]);
  expect(screen.queryByText("Administration")).toBeNull();
  first.unmount();
  sidebar("/settings/mcp", { role: "user" });
  await waitFor(() => expect(links(menu())).toEqual(["Personal", "Usage", "Connections", "Secrets"]));
  expect(within(menu()).getByRole("link", { name: "Connections" })).toHaveAttribute("aria-current", "page");
});

test("a group's page marks Groups", () => {
  sidebar("/settings/admin/groups/group-123");
  expect(within(menu()).getByRole("link", { name: "Groups" })).toHaveAttribute("aria-current", "page");
});

test("outside Settings the sidebar keeps the chat list and no settings menu", () => {
  sidebar("/projects");
  expect(screen.getByRole("button", { name: /New chat/ })).toBeInTheDocument();
  expect(screen.queryByRole("searchbox", { name: "Find a setting" })).toBeNull();
});

test("Settings and Feedback are in the account menu only, and close the phone's drawer", async () => {
  nav.path = "/projects";
  mockApi((p) => (p === "/api/conversations" ? [] : {}));
  const base = vi.mocked(api.request).getMockImplementation()!;
  let mode = "sidebar";
  vi.mocked(api.request).mockImplementation((async (path: string, options?: RequestOptions) => (path === "/api/capabilities" ? { features: {}, feedback: mode } : base(path, options))) as typeof api.request);
  const onNavigate = vi.fn();
  const onFeedback = vi.fn();
  const show = () => renderPage(<Sidebar onNavigate={onNavigate} onSearch={() => {}} onFeedback={onFeedback} />);
  const first = show();
  const account = () => userEvent.click(screen.getByRole("button", { name: /Ana/ }));
  await account();
  await userEvent.click(await screen.findByRole("menuitem", { name: "Feedback" }));
  await waitFor(() => expect(onFeedback).toHaveBeenCalledTimes(1));
  expect(onNavigate).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("link", { name: "Settings" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Feedback" })).toBeNull();
  await account();
  const settings = await screen.findByRole("menuitem", { name: "Settings" });
  expect(settings).toHaveAttribute("href", "/settings");
  settings.addEventListener("click", (event) => event.preventDefault());
  await userEvent.click(settings);
  expect(onNavigate).toHaveBeenCalledTimes(2);
  first.unmount();

  // Highlighted keeps its card, and is not in the menu a second time.
  mode = "highlighted";
  show();
  await userEvent.click(await screen.findByRole("button", { name: /Send feedback/ }));
  expect(onFeedback).toHaveBeenCalledTimes(2);
  await account();
  expect(await screen.findByRole("menuitem", { name: "Sign out" })).toBeInTheDocument();
  expect(screen.queryByRole("menuitem", { name: "Feedback" })).toBeNull();
});

test("Back to Chat returns to the chat page last open in this tab", () => {
  expect(chatPage()).toBe("/");
  rememberChatPage("/chat/c1");
  rememberChatPage("/projects/p1");
  rememberChatPage("/settings/usage");
  sidebar("/settings");
  const link = screen.getByRole("link", { name: "Back to Chat" });
  expect(link).toHaveAttribute("href", "/chat/c1");
  // Another chat that is gone changes nothing; this one is not offered any more.
  act(() => forgetChatPage("c2"));
  expect(link).toHaveAttribute("href", "/chat/c1");
  act(() => forgetChatPage("c1"));
  expect(link).toHaveAttribute("href", "/");
});

test("Find a setting matches names and synonyms, and only what the person can open", () => {
  const admin = { admin: true, features: { connections: true } as Record<string, boolean> };
  const user = { admin: false, features: {} as Record<string, boolean> };
  const found = (q: string, who = admin) => findSettings(q, who).map((s) => s.href);
  for (const word of ["retention", "delete", "CLEANUP"]) expect(found(word)).toContain("/settings/admin/system?show=retention");
  expect(found("data retention")[0]).toBe("/settings/admin/system?show=retention");
  expect(found("retention", user)).toEqual([]);
  expect(found("")).toEqual([]);
  expect(found("theme", user)).toEqual(["/settings?show=appearance"]);
  expect(found("secrets", user)).toEqual([]);
  expect(found("agent instructions", user)).toEqual([]);
  expect(found("password")[0]).toBe("/settings?show=security");
  // What this server does not have is not offered.
  expect(found("embedding")).toEqual([]);
  expect(found("embedding", { admin: true, features: { knowledge: true } })).toEqual(["/settings/admin/system?show=search"]);
  expect(found("globus", { admin: true, features: {} })).toEqual([]);
  expect(findSettings("e", user).every((s) => !s.admin && !s.href.startsWith("/settings/admin"))).toBe(true);
  const ids = SETTINGS.flatMap((s) => s.href.match(/system\?show=(.+)$/)?.[1] ?? []);
  expect(ids).toEqual(["about", "banner", "retention", "sign-ins", "github", "globus", "search", "source", "decisions", "memory", "routines", "log", "notebook", "compare"]);
});

test("typing shows links, Enter opens the first and Escape clears", async () => {
  const onNavigate = vi.fn();
  sidebar("/settings", { onNavigate });
  const field = screen.getByRole("searchbox", { name: "Find a setting" });
  await userEvent.type(field, "cleanup");
  const results = screen.getByRole("list", { name: "Settings found" });
  expect(within(results).getByRole("link", { name: /Data retention/ })).toHaveAttribute("href", "/settings/admin/system?show=retention");
  expect(screen.queryByRole("navigation", { name: "Settings" })).toBeNull();
  await userEvent.keyboard("{Escape}");
  expect(field).toHaveValue("");
  expect(menu()).toBeInTheDocument();
  await userEvent.type(field, "zzz");
  expect(screen.getByRole("status")).toHaveTextContent("Nothing found");
  await userEvent.keyboard("{Enter}");
  expect(nav.push).not.toHaveBeenCalled();
  fireEvent.change(field, { target: { value: "banner" } });
  await userEvent.type(field, "{Enter}");
  expect(nav.push).toHaveBeenCalledWith("/settings/admin/system?show=banner");
  expect(onNavigate).toHaveBeenCalled();
  expect(field).toHaveValue("");
});

test("each page starts with a phone button that names it and opens the menu", async () => {
  nav.path = "/settings/usage";
  mockApi(() => ({}));
  renderPage(<SettingsFrame>page</SettingsFrame>);
  const opened = vi.fn();
  window.addEventListener(OPEN_NAVIGATION_EVENT, opened);
  const button = screen.getByRole("button", { name: "Settings: Usage" });
  expect(button.className).toContain("min-[761px]:hidden");
  await userEvent.click(button);
  expect(opened).toHaveBeenCalledTimes(1);
  window.removeEventListener(OPEN_NAVIGATION_EVENT, opened);
  expect(screen.queryByRole("heading")).toBeNull();
  expect(screen.queryByRole("navigation")).toBeNull();
});

test("an Administration section has one h1, its own name, and no tabs", () => {
  nav.path = "/settings/admin/users";
  mockApi(() => ({}));
  renderPage(
    <SettingsFrame>
      <AdminPage segments={["users"]} />
    </SettingsFrame>,
  );
  expect(screen.getAllByRole("heading", { level: 1 }).map((h) => h.textContent)).toEqual(["People"]);
  expect(screen.queryByRole("navigation")).toBeNull();
});

test("administration deep links stay denied without asking for administrator data", async () => {
  const calls = mockApi(() => ({}));
  renderPage(<AdminPage segments={["models"]} />, { user: { role: "user" } });
  expect(screen.getByText("Administrator access required")).toBeInTheDocument();
  expect(screen.getAllByRole("heading", { level: 1 })).toHaveLength(1);
  await new Promise((r) => setTimeout(r, 20));
  expect(calls.filter((c) => c.path.startsWith("/api/admin"))).toEqual([]);
});

test("a token refused for an old sign-in offers to sign in again", async () => {
  let answer: () => unknown = () => new ApiError("Sign in again to create a token", 403, "stale_sign_in");
  const calls = mockApi((_path, options) => (options.method === "POST" ? answer() : {}));
  const { session } = renderPage(<TokensCard tokens={[]} onChange={() => {}} />);
  const create = async () => {
    await userEvent.click(screen.getByRole("button", { name: "New token" }));
    await userEvent.type(screen.getByLabelText("Name"), "Laptop");
    await userEvent.click(screen.getByRole("button", { name: "Create token" }));
  };
  await create();
  expect(await screen.findByText("Sign in again", { selector: "h2" })).toBeInTheDocument();
  expect(screen.getByText(/Sign in again to create a token\. For your security/)).toBeInTheDocument();
  expect(calls.at(-1)).toEqual({ path: "/api/auth/tokens", method: "POST", body: { name: "Laptop", days: 7, readOnly: false } });
  await userEvent.click(screen.getByRole("button", { name: "Sign out to sign in again" }));
  expect(session.signOut).toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: "Not now" }));

  // Other refusals are not about the sign-in's age and are shown as they are.
  answer = () => new ApiError("Change your password before continuing", 403);
  await create();
  expect(await screen.findByText("Change your password before continuing")).toBeInTheDocument();
  expect(screen.queryByText("Sign in again", { selector: "h2" })).toBeNull();
  await userEvent.keyboard("{Escape}");

  answer = () => ({ token: "obc_secret" });
  await create();
  expect(await screen.findByText("Copy your token now")).toBeInTheDocument();
  expect(screen.getByLabelText("Token")).toHaveValue("obc_secret");
  await waitFor(() => expect((screen.getByLabelText("Add it to Claude Code") as HTMLTextAreaElement).value).toMatch(/claude mcp add --transport http obleth-chat .*\/mcp --header "Authorization: Bearer obc_secret"/));
});
