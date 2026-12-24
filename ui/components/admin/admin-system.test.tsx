import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClientProvider } from "@tanstack/react-query";
import { vi } from "vitest";
import { choose, mockApi, renderPage } from "@/components/manage/test-utils";
import { AboutCard, workspaceStatus } from "./about-card";
import { bannerBody } from "./banner-card";
import { SystemTab } from "./system-tab";
import { showAgain } from "@/components/settings/shown-setting";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));

beforeEach(() => window.history.replaceState(null, "", "/settings/admin/system"));

/** The row of an item in the list. */
const row = (name: string) => screen.findByRole("button", { name: new RegExp(`^${name}`) });
/** Opens an item from the list. */
const open = async (name: string) => userEvent.click(await row(name));

test("the system tab says where workspaces run, or why they are off", () => {
  expect(workspaceStatus({ workspaces: { enabled: true, namespace: "obleth-chat", browser: true, off: null } })).toBe("On, in namespace obleth-chat, with the browser");
  expect(workspaceStatus({ workspaces: { enabled: false, namespace: null, browser: false, off: "Turned off with OBLETH_CHAT_WORKSPACES=off" } })).toBe("Off: Turned off with OBLETH_CHAT_WORKSPACES=off");
});

test("the About card says which Chat this is, with its source and release notes", () => {
  const about = {
    version: "0.16.0",
    repository: "https://github.com/thediymaker/obleth-chat",
    migration: { version: 60, description: "workspace sessions" },
    buildMigration: 60,
    replica: "obleth-chat-7d9f",
    startedAt: "2026-11-02T12:00:00Z",
    images: { workspace: "ghcr.io/thediymaker/obleth-chat/workspace:v0.16.0@sha256:0123456789abcdef", browser: null },
  };
  const { container, unmount } = render(<AboutCard health={{ about }} />);
  expect(screen.getByText("v0.16.0").tagName).toBe("STRONG");
  expect(screen.getByRole("link", { name: /Release notes/ })).toHaveAttribute("href", "https://github.com/thediymaker/obleth-chat/releases/tag/v0.16.0");
  expect(screen.getByRole("link", { name: /github.com\/thediymaker\/obleth-chat/ })).toHaveTextContent("Source");
  expect(container.textContent).toContain("Migration 060, workspace sessions");
  expect(screen.getByText("workspace:v0.16.0").tagName).toBe("CODE");
  expect(screen.getByText("0123456789ab")).toBeInTheDocument();
  expect(container.textContent).not.toContain("Browser image");
  expect(container.textContent).not.toContain("newer than this replica");
  unmount();
  render(<AboutCard health={{ about: { version: "0.15.0", repository: "https://x", migration: { version: 60, description: "w" }, buildMigration: 57 } }} />);
  expect(screen.getByText(/newer than this replica/)).toBeInTheDocument();
});

test("the banner card shows the saved banner and saves what the form says", async () => {
  const calls = mockApi((path, options) => {
    if (path === "/api/admin/banner" && options.method === "PATCH") return { ...(options.body as object), updatedAt: "2026-10-29T12:00:00Z" };
    if (path === "/api/admin/banner") return { text: "In development", link: null, tone: "warning", signedOut: true, dismissible: false, updatedAt: "2026-10-29T00:00:00Z" };
    if (path === "/api/admin/retention") return { conversationDays: null, unusedFileDays: null, auditDays: null };
    return {};
  });
  const { session } = renderPage(<SystemTab />);
  await open("Banner");
  const text = await screen.findByLabelText("Text");
  expect(text).toHaveValue("In development");
  expect(screen.getByLabelText("Style")).toHaveTextContent("Warning");
  expect(screen.getByRole("switch", { name: "Show it on the sign-in page" })).toBeChecked();
  await userEvent.clear(text);
  await userEvent.type(text, "Maintenance Friday");
  await userEvent.type(screen.getByLabelText("Link text"), "Details");
  await userEvent.type(screen.getByLabelText("Link address"), "https://status.example.edu");
  await choose(screen.getByLabelText("Style"), "Notice");
  await userEvent.click(screen.getByRole("switch", { name: "Show it on the sign-in page" }));
  await userEvent.click(screen.getByRole("switch", { name: "Let people close it" }));
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(calls.find((c) => c.method === "PATCH")?.body).toEqual({ text: "Maintenance Friday", link: { label: "Details", url: "https://status.example.edu" }, tone: "info", signedOut: false, dismissible: true }),
  );
  await waitFor(() => expect(session.setBanner).toHaveBeenCalledWith(expect.objectContaining({ text: "Maintenance Friday" })));
});

test("a banner link needs both its text and its address", () => {
  const form = new FormData();
  form.set("banner-text", "Hi");
  form.set("banner-link-label", "Details");
  expect(() => bannerBody(form)).toThrow("A link needs both its text and its address.");
});

test("knowledge search is asked for only where knowledge is on, and a failed part shows on its own row and panel", async () => {
  const calls = mockApi((path) => {
    if (path === "/api/admin/retention") return { conversationDays: null, unusedFileDays: null, auditDays: null };
    if (path === "/api/admin/decisions") return new Error("Decisions are unavailable");
    return {};
  });
  renderPage(<SystemTab />);
  await waitFor(async () => expect(await row("Decisions")).toHaveTextContent("Could not load"));
  await open("Decisions");
  expect(screen.getByRole("alert")).toHaveTextContent("Decisions are unavailable");
  expect(calls.some((c) => c.path === "/api/admin/knowledge/embedding")).toBe(false);
  expect(screen.queryByRole("button", { name: /^Knowledge search/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /^Notebook guides/ })).toBeNull();
  await open("Data retention");
  expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();
});

test("the deployment guides stay linked, Globus among what connections set up", () => {
  mockApi(() => ({}));
  renderPage(<SystemTab />);
  for (const name of ["Gateway", "Sign-in", "Knowledge", "Workspaces", "Connections", "Reverse proxies", "Operations", "Environment variables"])
    expect(screen.getByRole("link", { name }).getAttribute("href")).toMatch(/^https:\/\/www\.obleth\.com\/docs\/run-chat\//);
  expect(screen.getByRole("link", { name: "Connections" })).toHaveAttribute("title", "MCP servers, Slurm, Kubernetes and Globus");
});

const saved = (path: string) => {
  if (path === "/api/admin/retention") return { conversationDays: null, unusedFileDays: null, auditDays: null };
  if (path === "/api/admin/routines") return { enabled: false, minHours: 4, maxDays: 90, idleDays: 14, perPerson: 10, maxMinutes: 30, atOnce: 4, routines: 0, people: 0, on: 0, runsThisWeek: 0, gateway: true };
  if (path === "/api/admin/decisions") return { endpoint: "gateway", checkRuns: true, checkTree: true, checkReports: true, pickSections: true, checkMemories: false, checkActions: false };
  if (path === "/api/admin/banner") return { text: "" };
  return {};
};

test("each row says its present state, and choosing one puts it in the address without a new history entry", async () => {
  mockApi(saved);
  renderPage(<SystemTab />);
  await waitFor(async () => expect(await row("Routines")).toHaveTextContent("Off"));
  expect(await row("Data retention")).toHaveTextContent("Keep everything");
  expect(await row("Decisions")).toHaveTextContent("4 of 6 on");
  expect(await row("About")).toHaveAttribute("aria-current", "true");
  const length = window.history.length;
  await open("Routines");
  expect(window.location.search).toBe("?show=routines");
  expect(window.history.length).toBe(length);
  expect(await row("Routines")).toHaveAttribute("aria-current", "true");
  expect(screen.getByRole("heading", { level: 2, name: "Routines" })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: "All settings" }));
  expect(window.location.search).toBe("");
  expect(await row("Routines")).toHaveFocus();
});

test("typed changes survive looking at another item, say they are not saved, and can be undone", async () => {
  const calls = mockApi(saved);
  renderPage(<SystemTab />);
  await open("Routines");
  const runs = await screen.findByLabelText("Runs at once");
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
  expect(screen.queryByText("Not saved yet")).toBeNull();
  await userEvent.clear(runs);
  await userEvent.type(runs, "8");
  await waitFor(async () => expect(await row("Routines")).toHaveTextContent("Not saved yet"));
  await open("Banner");
  expect(await row("Routines")).toHaveTextContent("Not saved yet");
  await open("Routines");
  expect(screen.getByLabelText("Runs at once")).toHaveValue(8);
  // A switch counts too, and putting everything back is no change.
  await userEvent.clear(screen.getByLabelText("Runs at once"));
  await userEvent.type(screen.getByLabelText("Runs at once"), "4");
  await waitFor(() => expect(screen.queryByText("Not saved yet")).toBeNull());
  await userEvent.click(screen.getByRole("switch", { name: "Turn on routines" }));
  await waitFor(async () => expect(await row("Routines")).toHaveTextContent("Not saved yet"));
  await userEvent.click(screen.getByRole("button", { name: "Undo" }));
  await waitFor(() => expect(screen.queryByText("Not saved yet")).toBeNull());
  expect(screen.getByRole("switch", { name: "Turn on routines" })).not.toBeChecked();
  // The button is gone with the old form, so the heading has the focus, on a wide screen too.
  expect(screen.getByRole("heading", { level: 2, name: "Routines" })).toHaveFocus();
  expect(calls.some((c) => c.method === "PUT")).toBe(false);
});

test("the filter narrows the list", async () => {
  mockApi(saved);
  renderPage(<SystemTab />);
  await userEvent.type(screen.getByLabelText("Filter this page"), "routi");
  expect(await row("Routines")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Banner/ })).toBeNull();
  await userEvent.type(screen.getByLabelText("Filter this page"), "zzz");
  expect(screen.getByText("Nothing on this page matches.")).toBeInTheDocument();
});

test("an address that names an item opens it, also when it changes while the page is open", async () => {
  mockApi(saved);
  window.history.replaceState(null, "", "/settings/admin/system?show=routines");
  const { rerender, client } = renderPage(<SystemTab />);
  expect(await screen.findByRole("heading", { level: 2, name: "Routines" })).toBeInTheDocument();
  window.history.replaceState(null, "", "/settings/admin/system?show=banner");
  rerender(
    <QueryClientProvider client={client}>
      <SystemTab />
    </QueryClientProvider>,
  );
  expect(await screen.findByRole("heading", { level: 2, name: "Banner" })).toBeInTheDocument();
  expect(await row("Banner")).toHaveAttribute("aria-current", "true");
});

test("GitHub and Globus are set up on the system tab, where this server keeps connections", async () => {
  const answers = (path: string) =>
    path === "/api/github"
      ? { available: true, app: null, account: null }
      : path === "/api/globus"
        ? { configured: false, redirectUri: "https://chat.example.edu/api/globus/callback", redirectAllowed: true }
        : saved(path);
  mockApi(answers, { connections: true });
  // GitHub sends the administrator back with its own word, not with ?show=.
  window.history.replaceState(null, "", "/settings/admin/system?github=app");
  const on = renderPage(<SystemTab />);
  expect(await screen.findByRole("button", { name: /Create the GitHub App/ })).toBeInTheDocument();
  expect(await row("GitHub")).toHaveAttribute("aria-current", "true");
  await open("Globus");
  expect(window.location.search).toBe("?show=globus");
  expect(await screen.findByRole("button", { name: "Set up Globus" })).toBeInTheDocument();
  on.unmount();
  // Without connections neither service is asked about, and neither is listed.
  const calls = mockApi(answers);
  renderPage(<SystemTab />);
  await waitFor(async () => expect(await row("Data retention")).toHaveTextContent("Keep everything"));
  expect(screen.queryByRole("button", { name: /^GitHub/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /^Globus/ })).toBeNull();
  expect(calls.some((c) => c.path === "/api/github" || c.path === "/api/globus")).toBe(false);
});

test("a later look that fails leaves a form and what is typed in it", async () => {
  let down = false;
  mockApi((path) => (down ? new Error("Bad gateway") : saved(path)));
  const { client } = renderPage(<SystemTab />);
  await open("Routines");
  const runs = await screen.findByLabelText("Runs at once");
  await userEvent.clear(runs);
  await userEvent.type(runs, "8");
  down = true;
  await client.refetchQueries({ queryKey: ["admin", "routines"] });
  expect(screen.getByLabelText("Runs at once")).toHaveValue(8);
  expect(await row("Routines")).toHaveTextContent("Not saved yet");
  expect(screen.queryByRole("alert")).toBeNull();
});

test("an address for something this server does not have says so", async () => {
  mockApi(saved);
  window.history.replaceState(null, "", "/settings/admin/system?show=search");
  renderPage(<SystemTab />);
  expect(await screen.findByText("Knowledge search is not available on this server.")).toBeInTheDocument();
  await open("Banner");
  expect(screen.queryByText(/is not available on this server/)).toBeNull();
});

test("after a save the heading has the focus, unless the person moved on meanwhile", async () => {
  let answer: (() => void) | undefined;
  mockApi((path, options) =>
    path === "/api/admin/banner" && options.method === "PATCH"
      ? new Promise((done) => {
          answer = () => done({ ...(options.body as object), updatedAt: "2026-12-24T12:00:00Z" });
        })
      : saved(path),
  );
  renderPage(<SystemTab />);
  await open("Banner");
  await userEvent.type(await screen.findByLabelText("Text"), "Maintenance");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(answer).toBeDefined());
  await act(async () => answer!());
  await waitFor(() => expect(screen.getByRole("heading", { level: 2, name: "Banner" })).toHaveFocus());

  answer = undefined;
  await userEvent.type(screen.getByLabelText("Text"), " Friday");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(answer).toBeDefined());
  const search = screen.getByLabelText("Filter this page");
  act(() => search.focus());
  await act(async () => answer!());
  await waitFor(async () => expect(await row("Banner")).not.toHaveTextContent("Not saved yet"));
  expect(search).toHaveFocus();
});

test("a found setting whose address is already open comes back over the filtered list", async () => {
  // On a narrow screen, where the list and the form take turns.
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  mockApi(saved);
  window.history.replaceState(null, "", "/settings/admin/system?show=routines");
  renderPage(<SystemTab />);
  await screen.findByRole("heading", { level: 2, name: "Routines" });
  const back = () => screen.getByRole("button", { name: "All settings" }).parentElement!;
  expect(back()).not.toHaveClass("max-lg:hidden");
  await userEvent.type(screen.getByLabelText("Filter this page"), "ban");
  expect(back()).toHaveClass("max-lg:hidden");
  act(() => showAgain("/settings/admin/system?show=routines"));
  expect(back()).not.toHaveClass("max-lg:hidden");
  expect(screen.getByLabelText("Filter this page")).toHaveValue("");
  expect(screen.getByRole("heading", { level: 2, name: "Routines" })).toHaveFocus();
});
