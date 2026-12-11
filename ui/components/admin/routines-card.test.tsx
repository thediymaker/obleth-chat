// Administration › System › Routines.

import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
import { polyfillLayout } from "@/components/chat/test-queries";
import { RoutinesCard, routinesBody, type RoutineSettings } from "./routines-card";

polyfillLayout();

const installed: RoutineSettings = { enabled: false, minHours: 4, maxDays: 90, idleDays: 14, perPerson: 10, maxMinutes: 30, atOnce: 4, routines: 0, people: 0, on: 0, runsThisWeek: 0, gateway: true };

test("the form reads as the API takes it", () => {
  const form = new FormData();
  form.set("routines-enabled", "on");
  for (const [name, value] of [
    ["min-hours", "6"],
    ["max-days", "60"],
    ["idle-days", "7"],
    ["per-person", "5"],
    ["max-minutes", "20"],
    ["at-once", "2"],
  ])
    form.set(`routines-${name}`, value!);
  expect(routinesBody(form)).toEqual({ enabled: true, minHours: 6, maxDays: 60, idleDays: 7, perPerson: 5, maxMinutes: 20, atOnce: 2 });
});

test("off as installed, it turns on and saves the numbers", async () => {
  apiRequest.mockReset();
  apiRequest.mockResolvedValue({ ...installed, enabled: true });
  const onSaved = vi.fn();
  render(<RoutinesCard routines={installed} onSaved={onSaved} />);
  expect(screen.getByText("Off")).toBeTruthy();
  expect(screen.getByText(/0 routines for 0 people/)).toBeTruthy();
  fireEvent.click(screen.getByLabelText("Turn on routines"));
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(onSaved).toHaveBeenCalled());
  expect(apiRequest).toHaveBeenCalledWith("/api/admin/routines", { method: "PUT", body: { enabled: true, minHours: 4, maxDays: 90, idleDays: 14, perPerson: 10, maxMinutes: 30, atOnce: 4 } });
});

test("without a gateway it cannot be turned on", () => {
  render(<RoutinesCard routines={{ ...installed, gateway: false }} onSaved={vi.fn()} />);
  expect((screen.getByLabelText("Turn on routines") as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByText(/connect one first/)).toBeTruthy();
});

test("a shortest gap of 24 hours reads as routines every few hours not offered", () => {
  render(<RoutinesCard routines={{ ...installed, minHours: 24 }} onSaved={vi.fn()} />);
  expect(screen.getByLabelText("Shortest gap").textContent).toBe("Not offered");
  expect(screen.getByText(/Not offered leaves people daily and weekly routines only/)).toBeTruthy();
});
