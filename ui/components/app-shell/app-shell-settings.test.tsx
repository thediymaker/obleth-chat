// The frame in Settings: the settings menu stays on wide screens in focus mode, and a
// page's own button can open the drawer.

import { act, screen } from "@testing-library/react";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { OPEN_NAVIGATION_EVENT } from "@/components/settings/settings-menu";
import { chatPage } from "@/lib/chat-page";
import { AppShell } from "./app-shell";

const nav = vi.hoisted(() => ({ path: "/settings" }));
vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("next/navigation", () => ({ usePathname: () => nav.path, useRouter: () => ({ push: vi.fn(), replace: vi.fn() }) }));
vi.mock("@/components/app-shell/sidebar", () => ({ Sidebar: () => <aside>the sidebar</aside> }));
vi.mock("@/components/app-shell/feedback-dialog", () => ({ FeedbackDialog: () => null }));
vi.mock("@/components/chat/chat-dialogs", () => ({ ChatDialogs: () => null }));
vi.mock("@/components/chat/chat-provider", () => ({ NEW_CHAT_EVENT: "new-chat", OPEN_SEARCH_EVENT: "open-search" }));
vi.mock("@/components/chat/search-dialog", () => ({ SearchDialog: () => null }));
vi.mock("@/components/chat/status-bar", () => ({ StatusBar: () => null }));
vi.mock("@/components/chat/focus-toggle", () => ({ FocusToggle: () => <button type="button">Focus mode</button> }));
vi.mock("@/components/scratch/scratch-pad", () => ({ ScratchPad: () => null }));
vi.mock("@/components/theme-toggle", () => ({ ThemeToggle: () => null }));

function frame(path: string) {
  nav.path = path;
  mockApi((p) => (p === "/api/preferences" ? { preferences: { focus: true } } : {}));
  return renderPage(<AppShell>page</AppShell>);
}
// The inline sidebar's box; the drawer's copy is only there while open.
const column = () => screen.getByText("the sidebar").parentElement!;

test("focus mode hides the navigation elsewhere", async () => {
  frame("/chat/c1");
  await vi.waitFor(() => expect(column().className).not.toContain("min-[761px]:flex"));
  expect(screen.getByRole("button", { name: "Open navigation" }).className).not.toContain("min-[761px]:hidden");
  expect(chatPage()).toBe("/chat/c1");
});

test("focus mode keeps the settings menu, and its switch", async () => {
  frame("/settings/usage");
  await act(() => new Promise((r) => setTimeout(r, 20)));
  expect(column().className).toContain("min-[761px]:flex");
  expect(screen.getByRole("button", { name: "Open navigation" }).className).toContain("min-[761px]:hidden");
  expect(screen.getByRole("button", { name: "Focus mode" })).toBeInTheDocument();
});

test("a settings page's button opens the drawer", async () => {
  frame("/settings");
  expect(screen.queryByRole("dialog")).toBeNull();
  act(() => void window.dispatchEvent(new Event(OPEN_NAVIGATION_EVENT)));
  expect(await screen.findByRole("dialog", { name: "Navigation" })).toBeInTheDocument();
});
