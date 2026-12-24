// The card at the end of a reply in which the model asked for a folder on the person's computer.

import { fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { fakeStore } from "@/components/workspace/test-store";
import { fakeFolder } from "@/lib/folders/fake-fs";
import { FolderRequestCard } from "./folder-request-card";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("@/components/chat/chat-provider", () => import("@/components/workspace/test-store"));
vi.mock("sonner", () => ({ toast: vi.fn() }));

const request = { id: "m1", role: "assistant", content: "", status: "completed", activity: [{ kind: "folder-request", reason: "To read the chapters of your thesis.", name: "thesis" }] };

beforeEach(() => {
  fakeStore();
});

describe("the folder request card", () => {
  it("add_folder_adds_it_and_follows_up", async () => {
    const store = fakeStore();
    const thesis = fakeFolder("my-thesis", {});
    vi.spyOn(store.folders, "support").mockReturnValue("ok");
    vi.spyOn(store.folders, "pick").mockResolvedValue(thesis.handle);
    const calls = mockApi((path, o) => (path === "/api/connections" && o.method === "POST" ? { id: "f1", name: (o.body as any).name, kind: "folder", mode: "read", folder: "my-thesis", tools: [] } : {}));
    renderPage(<FolderRequestCard m={request} index={0} isLast streaming={false} />);
    expect(screen.getByRole("region", { name: "Add a folder" })).toBeInTheDocument();
    expect(screen.getByText("This needs a folder on your computer")).toBeInTheDocument();
    expect(screen.getByText("To read the chapters of your thesis.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Add folder" }));
    expect(await screen.findByText("Folder picked: my-thesis.")).toBeInTheDocument();
    // The name the model gave goes first; the folder's own name is what the server keeps.
    expect(screen.getByLabelText("Name")).toHaveValue("thesis");
    await userEvent.click(screen.getByRole("button", { name: "Add folder" }));
    await waitFor(() => expect(store.say).toHaveBeenCalledWith("c1", "thesis is added. Go ahead."));
    expect(store.followUp).toHaveBeenCalledWith("m1:folder", "c1", "thesis is added. Go ahead.");
    expect(calls).toContainEqual({ path: "/api/connections", method: "POST", body: { kind: "folder", name: "thesis", url: "", confirmActions: true, options: { mode: "read", folder: "my-thesis" } } });
    expect(store.folders.isOpen("f1")).toBe(true);
    expect(await screen.findByText("Added for your chats.")).toBeInTheDocument();
    expect(store.folders.offer("m1")).toBe("done");
  });

  it("not_now_keeps_the_reason", () => {
    const store = fakeStore();
    vi.spyOn(store.folders, "support").mockReturnValue("ok");
    renderPage(<FolderRequestCard m={request} index={0} isLast streaming={false} />);
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(screen.getByText("To read the chapters of your thesis.")).toBeInTheDocument();
    expect(screen.getByText("Not added. Add it under Compute › Folders whenever you want it.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add folder" })).toBeNull();
  });

  it("an_unsupported_browser_says_so_and_cannot_add_and_older_replies_show_only_the_reason", () => {
    renderPage(<FolderRequestCard m={request} index={0} isLast streaming={false} />);
    expect(screen.getByText("This browser cannot open folders. Open Chat in Chrome or Edge to add and use folders.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add folder" })).toBeDisabled();
    const older = renderPage(<FolderRequestCard m={{ ...request, activity: [{ kind: "folder-request" }] }} index={0} isLast={false} streaming={false} />);
    expect(older.getByText("Asked for a folder on your computer.")).toBeInTheDocument();
    const { container } = renderPage(<FolderRequestCard m={{ role: "assistant", content: "hi" }} index={1} isLast streaming={false} />);
    expect(container).toBeEmptyDOMElement();
  });
});
