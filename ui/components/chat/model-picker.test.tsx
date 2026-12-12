// The thinking effort for a model the gateway says cannot think: Chat sends that model no
// effort, so the slider is off and says so, and the model button shows no effort.

import { screen } from "@testing-library/react";
import { vi } from "vitest";
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat", display_name: "Pat Lee" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
import { ChatStore } from "@/lib/chat/store";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ChatStoreProvider } from "./chat-provider";
import { EffortControl, ModelPicker } from "./model-picker";
import { polyfillLayout, renderWithQueries } from "./test-queries";

polyfillLayout();

function setup(model: string) {
  const store = new ChatStore({ api: { request: vi.fn().mockRejectedValue(new Error("offline")), send: vi.fn() } as never, toast: vi.fn(), go: vi.fn(), chats: { upsert: vi.fn(), remove: vi.fn(), refresh: vi.fn(), find: vi.fn() } });
  store.route = { page: "chat", id: "" };
  store.models = [
    { id: "plain", name: "Plain", metadata: { supportsReasoning: false } },
    { id: "thinker", name: "Thinker", metadata: { supportsReasoning: true } },
    { id: "unknown", name: "Unknown", metadata: {} },
  ] as never;
  store.model = model;
  store.reasoningEffort = "high";
  renderWithQueries(
    <TooltipProvider>
      <ChatStoreProvider store={store}>
        <ModelPicker />
        <EffortControl />
      </ChatStoreProvider>
    </TooltipProvider>,
  );
}

test("a model that cannot think has the slider off, says why, and shows no effort on its button", () => {
  setup("plain");
  expect(screen.getByRole("slider").getAttribute("aria-disabled") ?? screen.getByRole("slider").getAttribute("data-disabled")).not.toBeNull();
  expect(screen.getByText("This model does not think, so Chat sends it no thinking effort. Your setting is kept for models that do.")).toBeTruthy();
  expect(screen.queryByText("Deep thought")).toBeNull();
  const button = screen.getByRole("button", { name: /^Model: Plain/ });
  expect(button.getAttribute("aria-label")).not.toContain("Thinking effort");
  expect(button.getAttribute("title")).not.toContain("thinking");
});

test.each(["thinker", "unknown"])("a model that thinks, or one the gateway says nothing about, keeps the slider: %s", (model) => {
  setup(model);
  expect(screen.getByRole("slider").getAttribute("data-disabled")).toBeNull();
  expect(screen.getByText("Deep thought")).toBeTruthy();
  expect(screen.getByRole("button", { name: /^Model: / }).getAttribute("aria-label")).toContain("Thinking effort: High");
});

test("the slider that takes focus is named and says its value in words", () => {
  setup("thinker");
  const thumb = screen.getByRole("slider", { name: "Thinking effort" });
  expect(thumb).toHaveAttribute("tabindex", "0");
  expect(thumb).toHaveAttribute("aria-valuetext", "High");
  expect(thumb.getAttribute("aria-describedby")).toBe("effort-description effort-help");
});
