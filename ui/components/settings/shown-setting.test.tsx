import { act, render, screen } from "@testing-library/react";
import { vi } from "vitest";
import { showAgain, useShownSetting } from "./shown-setting";

vi.mock("next/navigation", () => ({ useSearchParams: () => new URLSearchParams(window.location.search) }));

function Page({ ready }: { ready: boolean }) {
  useShownSetting(ready, (id) => document.getElementById(id));
  return (
    <>
      <input aria-label="Name" />
      <h2 id="favorites">Favorites</h2>
      <h2 id="density">Density</h2>
    </>
  );
}
const at = (id: string) => window.history.replaceState(null, "", `/settings?show=${id}`);
afterEach(() => window.history.replaceState(null, "", "/"));

test("a named setting is shown once: a page that loads again leaves the focus where it is", () => {
  at("favorites");
  const { rerender } = render(<Page ready={false} />);
  expect(document.body).toHaveFocus();
  rerender(<Page ready />);
  expect(screen.getByRole("heading", { name: "Favorites" })).toHaveFocus();
  act(() => screen.getByLabelText("Name").focus());
  rerender(<Page ready={false} />);
  rerender(<Page ready />);
  expect(screen.getByLabelText("Name")).toHaveFocus();
  // Its link pressed again shows it again, and so does another address.
  act(() => showAgain("/settings?show=favorites"));
  expect(screen.getByRole("heading", { name: "Favorites" })).toHaveFocus();
  at("density");
  rerender(<Page ready />);
  expect(screen.getByRole("heading", { name: "Density" })).toHaveFocus();
});
