import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { forgetKept } from "@/components/admin/state";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { ApiError } from "@/lib/api";
import { keys, timeZone } from "@/lib/queries";
import { UsagePage, requestsNote } from "./usage-page";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));

const run = (n: number, ...last: number[]) => [...Array<number>(n - last.length).fill(0), ...last];
const overview = (days: number) => ({
  days,
  start: days === 1 ? "2026-12-24T00:00:00Z" : new Date(Date.UTC(2026, 11, 24 - (days - 1))).toISOString(),
  step: days === 1 ? "hour" : "day",
  totals: { requests: 166, promptTokens: 1_200_000, completionTokens: 32_000, totalTokens: 1_232_000, errors: 3, stopped: 13, incompleteUsage: 12 },
  byModel: [],
  byPurpose: [
    { name: "chat", requests: 87 },
    { name: "follow_up", requests: 71 },
    { name: "check", requests: 3 },
    { name: "verdict", requests: 5 },
  ],
  splits: { model: [{ name: "glm", tokens: run(days === 1 ? 24 : days, 900, 100), requests: run(days === 1 ? 24 : days, 5, 1), errors: run(days === 1 ? 24 : days, 3, 0) }, { name: null, tokens: run(days === 1 ? 24 : days, 50), requests: [], errors: [] }] },
  hours: [[3, 5, 24]],
  today: { requests: 6, totalTokens: 700, reservedTokens: 200, activeGenerations: 1 },
  limits: { dailyRequests: null, dailyTokens: 1000, concurrentRequests: null },
});
function page(answer: (path: string) => unknown = (path) => overview(Number(new URLSearchParams(path.split("?")[1]).get("days")))) {
  const calls = mockApi((path) => (path === "/api/models" ? { models: [{ id: "glm", name: "GLM" }] } : path.startsWith("/api/usage/overview") ? answer(path) : {}));
  return { calls, ...renderPage(<UsagePage />) };
}
beforeEach(forgetKept);

test("your usage shows the period, the names of the models, and today's allowance", async () => {
  const { calls } = page();
  expect(screen.getByRole("heading", { level: 1, name: "Your usage" })).toBeInTheDocument();
  expect(await screen.findByText("1.2M read, 32K written")).toBeInTheDocument();
  expect(screen.getByText("87 replies, 71 follow-ups, 8 checks")).toBeInTheDocument();
  expect(screen.getByText("13 more stopped early, not failed")).toBeInTheDocument();
  expect(await within(screen.getByTestId("usage-breakdown")).findByText("GLM")).toBeInTheDocument();
  expect(within(screen.getByTestId("usage-breakdown")).getByText("Earlier chats")).toBeInTheDocument();
  expect(screen.getByText(/12 requests did not report their tokens/)).toBeInTheDocument();
  // The hours are asked for in the browser's own time zone.
  const asked = new URLSearchParams(calls.find((c) => c.path.startsWith("/api/usage/overview"))!.path.split("?")[1]);
  expect(Object.fromEntries(asked)).toEqual({ days: "30", tz: timeZone() });
  // Held output counts against the allowance, and an unset limit on replies is twelve.
  const today = screen.getByRole("heading", { name: "Today" }).closest("section")!;
  expect(within(today).getByRole("meter", { name: "Tokens" })).toHaveAttribute("aria-valuenow", "900");
  expect(today).toHaveTextContent("Tokens700 of 1,000");
  expect(today).toHaveTextContent("Requests6 no limit");
  expect(today).toHaveTextContent("Replies at once1 of 12");
  expect(today).toHaveTextContent("200 output tokens are held for responses running now.");
});

test("another period is read again, and the choice of tiles is remembered", async () => {
  const { calls, unmount } = page();
  await userEvent.click(await screen.findByRole("button", { name: "Days" }));
  await userEvent.click(screen.getByRole("button", { name: "90 days" }));
  await waitFor(() => expect(document.querySelectorAll("button[data-moment]")).toHaveLength(90));
  expect(screen.getByRole("button", { name: "Days" })).toHaveAttribute("aria-pressed", "true");
  await userEvent.click(screen.getByRole("button", { name: "Today" }));
  await waitFor(() => expect(document.querySelectorAll("button[data-moment]")).toHaveLength(24));
  expect(screen.queryByRole("button", { name: "Days" })).toBeNull();
  expect(calls.filter((c) => c.path.startsWith("/api/usage/overview")).map((c) => new URLSearchParams(c.path.split("?")[1]).get("days"))).toEqual(["30", "90", "1"]);
  unmount();
  page();
  await userEvent.click(await screen.findByRole("button", { name: "30 days" }));
  expect(await screen.findByRole("button", { name: "Days" })).toHaveAttribute("aria-pressed", "true");
});

test("a finished reply, which refreshes the status bar's usage, refreshes this page too", async () => {
  const { calls, client } = page();
  await screen.findByTestId("usage-breakdown");
  const before = calls.filter((c) => c.path.startsWith("/api/usage/overview")).length;
  await client.invalidateQueries({ queryKey: keys.usage });
  expect(calls.filter((c) => c.path.startsWith("/api/usage/overview"))).toHaveLength(before + 1);
});

test("an answer without the new lists, or an error, does not break the page", async () => {
  const first = page(() => ({ totals: { requests: 2 }, today: {}, limits: {} }));
  expect(await screen.findByText("Nothing used in the last 30 days.")).toBeInTheDocument();
  expect(screen.getByText("No requests in the last 30 days.")).toBeInTheDocument();
  first.unmount();
  page(() => new Error("Usage is not available"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Usage is not available");
  expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
});

test("requests are told apart by what they were for", () => {
  expect(requestsNote([{ name: "chat", requests: 1 }, { name: "agent", requests: 4 }])).toBe("1 reply, 4 other");
  expect(requestsNote(undefined)).toBe("");
});

test("someone who used more models than the chart shows finds them all below", async () => {
  const names = ["a", "b", "c", "d", "e", "f", "g"];
  const { unmount } = page((path) => {
    const base = overview(Number(new URLSearchParams(path.split("?")[1]).get("days")));
    const one = (name: string) => ({ name, tokens: run(30, 10), requests: run(30, 1), errors: run(30, 0) });
    return { ...base, byModel: names.map((name, i) => ({ name, totalTokens: 1000 - i, requests: 7, errors: i })), splits: { model: [...names.slice(0, 5).map(one), { ...one("x"), name: null, other: 2 }] } };
  });
  const table = await screen.findByRole("table", { name: "Models" });
  expect(within(table).getAllByRole("row")).toHaveLength(8);
  expect(within(table).getByRole("row", { name: /^g/ })).toHaveTextContent("99476");
  expect(screen.getByText("Every model you used over the last 30 days.")).toBeInTheDocument();
  unmount();
  page();
  await screen.findByTestId("usage-breakdown");
  expect(screen.queryByRole("table", { name: "Models" })).toBeNull();
});

test("a time zone the server does not know gives the hours in UTC", async () => {
  vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockReturnValue({ timeZone: "Mars/Olympus" } as Intl.ResolvedDateTimeFormatOptions);
  const { calls } = page((path) => (path.includes("Mars") ? new ApiError("That is not a time zone this server knows", 400) : overview(30)));
  expect(await screen.findByText("Requests by hour over the last 30 days, in UTC.")).toBeInTheDocument();
  expect(calls.filter((c) => c.path.startsWith("/api/usage/overview")).map((c) => new URLSearchParams(c.path.split("?")[1]).get("tz"))).toEqual(["Mars/Olympus", "UTC"]);
  vi.restoreAllMocks();
});
