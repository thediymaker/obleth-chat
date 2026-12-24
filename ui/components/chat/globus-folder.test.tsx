// A Globus folder in a reply: browsing it, asking about files, and sending them on.

import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
const store = vi.hoisted(() => ({ draft: "", emit: vi.fn() }));
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("./chat-provider", () => ({ useChatStore: () => store }));
import type { FolderEntry } from "@/lib/chat/globus-folder";
import type { Message } from "@/lib/chat/types";
import { FolderCards } from "./globus-folder";
import { polyfillLayout, renderWithQueries } from "./test-queries";

polyfillLayout();
const entry = (name: string, type: FolderEntry["type"] = "file", size = 1000): FolderEntry => ({ name, type, size, modified: "2026-12-20 10:00:00" });
const folder = (path: string, entries: FolderEntry[], more: Record<string, unknown> = {}) => ({ collection: { id: "campus", name: "Campus storage" }, path, entries, offset: 0, more: 0, home: null, ...more });
const message = (f: unknown, more: Record<string, unknown> = {}) => ({ id: "m1", role: "assistant", status: "completed", content: "", activity: [{ status: "completed", card: { kind: "globus-folder", folder: f } }], ...more }) as unknown as Message;
const transfer = { id: "t1", taskId: "7a5c7a5c-0000", label: null, source: { id: "campus", name: "Campus storage" }, destination: { id: "lab", name: "Lab scratch" }, items: [], status: "SUCCEEDED", link: "https://app.globus.org/activity/x" };
let answers: Record<string, unknown>;

beforeEach(() => {
  store.draft = "";
  store.emit.mockReset();
  answers = { "/api/globus/transfers?message=m1": { cards: [] } };
  apiRequest.mockReset();
  apiRequest.mockImplementation(async (path: string, options?: { method?: string }) => {
    const answer = answers[options?.method ? `${options.method} ${path}` : path];
    if (answer instanceof Error) throw answer;
    if (answer === undefined) throw new Error(`unexpected ${options?.method ?? "GET"} ${path}`);
    return answer;
  });
});
const at = (path: string, more = "") => `/api/globus/collections/campus/folder?${new URLSearchParams({ path })}${more}`;

test("a reply without a folder shows nothing and asks for nothing", () => {
  const { container } = renderWithQueries(<FolderCards m={{ id: "m1", role: "assistant", status: "completed", content: "", activity: [] } as unknown as Message} />);
  expect(container.textContent).toBe("");
  expect(apiRequest).not.toHaveBeenCalled();
});

test("folders open in place, the person's own is offered, and more entries load", async () => {
  const user = userEvent.setup();
  answers[at("/ada/")] = { folder: folder("/ada/", [entry("run", "dir"), entry("a.log")], { more: 1 }) };
  answers[at("/ada/", "&offset=2")] = { folder: folder("/ada/", [entry("z.log")], { offset: 2 }) };
  renderWithQueries(<FolderCards m={message(folder("/", [entry("ada", "dir"), entry("bob", "dir")], { home: "/ada/" }))} />);
  await user.click(screen.getByRole("button", { name: /Your folder/ }));
  expect(await screen.findByText("a.log")).toBeTruthy();
  expect(screen.queryByText("bob")).toBeNull();
  await user.click(screen.getByRole("button", { name: /Show more/ }));
  expect(await screen.findByText("z.log")).toBeTruthy();
  expect(screen.getByText("a.log")).toBeTruthy();
  await user.type(screen.getByRole("textbox", { name: "Filter by name" }), "Z.");
  expect(screen.queryByText("a.log")).toBeNull();
});

test("asking about picked files puts them in the message box", async () => {
  const user = userEvent.setup();
  store.draft = "what failed?";
  renderWithQueries(<FolderCards m={message(folder("/ada/", [entry("a.log"), entry("latest", "link")]))} />);
  expect((screen.getByRole("checkbox", { name: "Pick latest" }) as HTMLButtonElement).disabled).toBe(true);
  await user.click(screen.getByRole("checkbox", { name: "Pick a.log" }));
  await user.click(screen.getByRole("button", { name: "Ask about it" }));
  expect(store.draft).toBe("On Campus storage (Globus), `/ada/a.log`: what failed?");
  expect(store.emit).toHaveBeenCalled();
});

test("picked files go to a folder the person finds, and the transfer's card stays", async () => {
  const user = userEvent.setup();
  answers["/api/globus/collections?query="] = { collections: [{ id: "lab", name: "Lab scratch", kind: "guest collection" }] };
  const lab = `/api/globus/collections/lab/folder?path=`;
  answers[lab] = { folder: { ...folder("/in/", []), collection: { id: "lab", name: "Lab scratch" } } };
  answers["POST /api/globus/transfers"] = { card: { kind: "globus-transfer", transfer } };
  renderWithQueries(<FolderCards m={message(folder("/ada/", [entry("run", "dir"), entry("a.log")]))} />);
  await user.click(screen.getByRole("checkbox", { name: "Pick run" }));
  await user.click(screen.getByRole("checkbox", { name: "Pick a.log" }));
  await user.click(screen.getByRole("button", { name: "Transfer…" }));
  const dialog = await screen.findByRole("dialog");
  expect((within(dialog).getByRole("button", { name: "Transfer" }) as HTMLButtonElement).disabled).toBe(true);
  await user.click(await within(dialog).findByRole("button", { name: /Lab scratch/ }));
  await user.click(await within(dialog).findByRole("button", { name: "Transfer to this folder" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const sent = apiRequest.mock.calls.find((c) => c[1]?.method === "POST")![1].body;
  expect(sent).toEqual({
    message: "m1",
    transfer: {
      source_collection: "campus",
      destination_collection: "lab",
      sync_level: "mtime",
      items: [
        { source_path: "/ada/run/", destination_path: "/in/run/", recursive: true },
        { source_path: "/ada/a.log", destination_path: "/in/a.log", recursive: false },
      ],
    },
  });
  expect(screen.getByRole("article", { name: /Transfer: Finished/ })).toBeTruthy();
});

test("what Globus needs shows with its button, and a refusal keeps the folder", async () => {
  const user = userEvent.setup();
  answers[at("/ada/x/")] = { need: { kind: "globus-consent", reason: "consent", scopes: ["s"], parameters: {}, message: "", collections: [{ id: "campus", name: "Campus storage" }] } };
  answers[at("/ada/y/")] = new Error("Globus: Permission denied");
  renderWithQueries(<FolderCards m={message(folder("/ada/", [entry("x", "dir"), entry("y", "dir")]))} />);
  await user.click(screen.getByRole("button", { name: "x" }));
  expect(await screen.findByRole("article", { name: "Allow Chat to reach Campus storage" })).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "y" }));
  expect((await screen.findByRole("alert")).textContent).toBe("Globus: Permission denied");
  expect(screen.getByRole("button", { name: "y" })).toBeTruthy();
});

test("transfers started from a reply come back with it, and an unsaved reply cannot start one", async () => {
  answers["/api/globus/transfers?message=m1"] = { cards: [{ transfer }] };
  const { unmount } = renderWithQueries(<FolderCards m={message(folder("/ada/", [entry("a.log")]))} />);
  expect(await screen.findByRole("article", { name: /Transfer: Finished/ })).toBeTruthy();
  unmount();
  apiRequest.mockClear();
  const user = userEvent.setup();
  renderWithQueries(<FolderCards m={message(folder("/ada/", [entry("a.log")]), { status: "pending" })} />);
  await user.click(screen.getByRole("checkbox", { name: "Pick a.log" }));
  expect((screen.getByRole("button", { name: "Transfer…" }) as HTMLButtonElement).disabled).toBe(true);
  await act(async () => {});
  expect(apiRequest).not.toHaveBeenCalled();
});
