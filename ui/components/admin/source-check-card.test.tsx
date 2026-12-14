// Administration › System › Source check.

import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("@/lib/queries", async (original) => ({ ...(await original<typeof import("@/lib/queries")>()), useModels: () => ({ data: [{ id: "auto" }, { id: "judge" }] }) }));
import { polyfillLayout } from "@/components/chat/test-queries";
import { SourceCheckCard, sourceCheckBody, type SourceCheckSettings } from "./source-check-card";

polyfillLayout();

const installed: SourceCheckSettings = { enabled: true, model: null, dailyLimit: 200, gateway: true };

test("the form reads as the API takes it", () => {
  const form = new FormData();
  form.set("check-on", "on");
  form.set("check-model", "  judge ");
  form.set("check-daily", "50");
  expect(sourceCheckBody(form)).toEqual({ enabled: true, model: "judge", dailyLimit: 50 });
  const off = new FormData();
  off.set("check-model", "");
  off.set("check-daily", "200");
  expect(sourceCheckBody(off)).toEqual({ enabled: false, model: null, dailyLimit: 200 });
});

test("it is on as installed, offers the models people may use, and saves a change", async () => {
  apiRequest.mockReset();
  apiRequest.mockResolvedValue({ ...installed, enabled: false });
  const onSaved = vi.fn();
  render(<SourceCheckCard check={installed} onSaved={onSaved} />);
  expect(screen.getByText("On")).toBeTruthy();
  expect(screen.getByText(/never on the web/)).toBeTruthy();
  expect([...document.querySelectorAll("#check-models option")].map((o) => o.getAttribute("value"))).toEqual(["judge"]);
  fireEvent.click(screen.getByLabelText("Offer Check this"));
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(onSaved).toHaveBeenCalled());
  expect(apiRequest).toHaveBeenCalledWith("/api/admin/source-check", { method: "PUT", body: { enabled: false, model: null, dailyLimit: 200 } });
});

test("without a gateway it says why nothing can be checked", () => {
  render(<SourceCheckCard check={{ ...installed, gateway: false }} onSaved={vi.fn()} />);
  expect(screen.getByText("Checks ask models through the gateway; connect one first.")).toBeTruthy();
});
