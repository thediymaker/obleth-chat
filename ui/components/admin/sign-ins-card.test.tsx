import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { auditSentence, sentenceText, type AuditEvent } from "./audit";
import { SystemTab } from "./system-tab";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));

beforeEach(() => window.history.replaceState(null, "", "/settings/admin/system?show=sign-ins"));

const puts = (calls: { method: string }[]) => calls.filter((c) => c.method === "PUT");
function tab(sessionHours = 2160) {
  const calls = mockApi((path, options) => (path === "/api/admin/sign-ins" ? { idleDays: 30, sessionHours, ...(options.body as object) } : {}));
  renderPage(<SystemTab />);
  return calls;
}
const field = () => screen.findByLabelText("End unused sign-ins after");

test("the days are saved, and an empty field means never", async () => {
  const calls = tab();
  expect(await field()).toHaveValue(30);
  expect(screen.getByText(/lasts 90 days at most/)).not.toHaveTextContent("New ones expire");
  await userEvent.clear(await field());
  await userEvent.type(await field(), "14");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(puts(calls)).toEqual([{ path: "/api/admin/sign-ins", method: "PUT", body: { idleDays: 14 } }]));
  await waitFor(() => expect(screen.getAllByText("End after 14 days unused").length).toBeGreaterThan(0));
  await userEvent.clear(await field());
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(puts(calls).at(-1)).toMatchObject({ body: { idleDays: null } }));
  await waitFor(() => expect(screen.getAllByText("Last until they expire").length).toBeGreaterThan(0));
});

test("it says when sign-ins expire before the limit is reached", async () => {
  tab(12);
  await field();
  expect(screen.getByText(/lasts 12 hours at most/)).toHaveTextContent("New ones expire before this limit is reached");
});

test("Activity tells of the setting and of what the cleanup ended", () => {
  const e = (action: string, metadata: object) => sentenceText(auditSentence({ action, metadata, actorName: "Ana" } as unknown as AuditEvent));
  expect(e("sign_ins.update", { idleDays: 1 })).toBe("Ana set unused sign-ins to end after 1 day");
  expect(e("sign_ins.update", { idleDays: null })).toBe("Ana set sign-ins to last until they expire");
  expect(e("retention.cleanup", { idleSessions: 3 })).toBe("Automatic cleanup removed 3 unused sign-ins");
});
