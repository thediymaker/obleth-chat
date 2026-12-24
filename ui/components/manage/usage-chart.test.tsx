import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { vi } from "vitest";
import { TimeBars } from "./bar-chart";
import { UsageChart, type UsageMetric, type UsageView } from "./usage-chart";
import { UsageHours, hoursSentence } from "./usage-chart-hours";
import { ColorSlots, seriesOf, type Split } from "./usage-colors";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));

/** Thirty days ending Dec 24 with use on the last three. */
const run = (...last: number[]) => [...Array<number>(30 - last.length).fill(0), ...last];
const splits: Split[] = [
  { name: "glm", tokens: run(400_000, 100_000, 20_000), requests: run(4, 2, 1), errors: run(3, 0, 0) },
  { name: "gemma", tokens: run(200_000, 0, 60_000), requests: run(2, 0, 1), errors: run(0, 0, 0) },
  { name: null, other: 2, tokens: run(33_000, 0, 0), requests: run(1, 0, 0), errors: run(0, 0, 0) },
];
const tiles = [
  { id: "tokens" as const, label: "Tokens", value: "813K" },
  { id: "requests" as const, label: "Requests", value: "11" },
  { id: "failed" as const, label: "Failed", value: "3" },
];
function Chart({ list = splits, days = 30, start = "2026-11-25T00:00:00Z", views = true }: { list?: Split[]; days?: number; start?: string; views?: boolean }) {
  const [metric, setMetric] = useState<UsageMetric>("tokens");
  const [view, setView] = useState<UsageView>("bars");
  const [slots] = useState(() => new ColorSlots());
  return <UsageChart tiles={tiles} metric={metric} onMetric={setMetric} days={days} start={start} series={seriesOf(list, slots, (n) => n ?? "Earlier chats", ["model", "models"])} most="Most used model" view={view} onView={views ? setView : undefined} note="Days run in UTC." />;
}
const list = () => screen.getByTestId("usage-breakdown");
const day = (name: RegExp) => screen.getByRole("button", { name });

test("the figures choose what the chart shows, and the list covers the whole period", async () => {
  render(<Chart />);
  expect(screen.getByRole("button", { name: /^Tokens/ })).toHaveAttribute("aria-pressed", "true");
  expect(list()).toHaveTextContent("Last 30 days813K tokens");
  expect(within(list()).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["glm520K64%", "gemma260K32%", "Other, 2 models33K4%"]);
  expect(screen.getByRole("group", { name: /^Tokens per day, the last 30 days: 813K in all, most on Dec 22 with 633K$/ })).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /^Requests/ }));
  expect(screen.getByRole("button", { name: /^Requests/ })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: /^Tokens/ })).toHaveAttribute("aria-pressed", "false");
  expect(list()).toHaveTextContent("11 requests");
});

test("bars stack in the order of the list, empty days keep a stub, and the peak is labelled", () => {
  const { container } = render(<Chart />);
  const busy = day(/Dec 22: 633K tokens/);
  expect([...busy.querySelectorAll<HTMLElement>("[data-part]")].map((p) => p.style.background)).toEqual(["var(--chart-1)", "var(--chart-2)", "var(--chart-other)"]);
  // Only the part on top is rounded.
  expect([...busy.querySelectorAll("[data-part]")].map((p) => p.className.includes("rounded-t"))).toEqual([false, false, true]);
  expect(container.querySelectorAll("[data-stub]")).toHaveLength(27);
  expect(container.querySelector("[data-peak]")).toHaveTextContent("633K");
  expect(container.textContent).toContain("750K");
});

test("pointing at a day shows it, and leaving shows the period again", () => {
  render(<Chart />);
  const target = day(/Dec 23/);
  fireEvent.pointerEnter(target, { pointerType: "mouse" });
  expect(list()).toHaveTextContent("Wednesday, Dec 23100K tokens");
  expect(list()).toHaveTextContent("gemma00%");
  fireEvent.pointerLeave(target.parentElement!, { pointerType: "mouse" });
  expect(list()).toHaveTextContent("Last 30 days");
  // What the pointer passes over is not read out.
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

test("a tap keeps a day, and a second one lets it go", async () => {
  render(<Chart />);
  await userEvent.click(day(/Dec 22/));
  fireEvent.pointerLeave(day(/Dec 22/).parentElement!);
  expect(list()).toHaveTextContent("Tuesday, Dec 22");
  await userEvent.click(day(/Dec 22/));
  fireEvent.pointerLeave(day(/Dec 22/).parentElement!);
  expect(list()).toHaveTextContent("Last 30 days");
});

test("the days are one tab stop, moved along with the arrow keys and said aloud", async () => {
  render(<Chart />);
  expect(document.querySelectorAll('button[data-moment][tabindex="0"]')).toHaveLength(1);
  screen.getByRole("button", { name: "Days" }).focus();
  await userEvent.tab();
  expect(day(/Dec 24/)).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}{ArrowLeft}");
  expect(day(/Dec 22/)).toHaveFocus();
  expect(screen.getByRole("status")).toHaveTextContent("Tuesday, Dec 22: 633K tokens. glm 400K, gemma 200K, Other, 2 models 33K.");
  expect(list()).toHaveTextContent("Tuesday, Dec 22");
  // Letting go of a day keeps the place among them.
  await userEvent.keyboard("{Escape}");
  expect(list()).toHaveTextContent("Last 30 days");
  await userEvent.keyboard("{ArrowLeft}");
  expect(day(/Dec 21/)).toHaveFocus();
  await userEvent.keyboard("{Home}{ArrowLeft}");
  expect(day(/Nov 25/)).toHaveFocus();
  // The next stop is past the days, and the list is the period's again.
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "Show as a table" })).toHaveFocus();
  expect(list()).toHaveTextContent("Last 30 days");
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

test("failures are red and list only what failed, or say that nothing did", async () => {
  const { unmount } = render(<Chart />);
  await userEvent.click(screen.getByRole("button", { name: /^Failed/ }));
  expect(within(list()).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["glm3100%"]);
  expect(day(/Dec 22: 3 failed/).querySelector<HTMLElement>("[data-part]")!.style.background).toBe("var(--chart-bad)");
  fireEvent.pointerEnter(day(/Dec 23/), { pointerType: "mouse" });
  expect(list()).toHaveTextContent("Nothing failed on Dec 23.");
  unmount();
  render(<Chart list={splits.slice(1)} />);
  await userEvent.click(screen.getByRole("button", { name: /^Failed/ }));
  expect(list()).toHaveTextContent("Nothing failed in the last 30 days.");
});

test("the days as tiles are whole weeks with the value in them, and share the list", async () => {
  const { container } = render(<Chart />);
  await userEvent.click(screen.getByRole("button", { name: "Days" }));
  expect(container.querySelectorAll("button[data-moment]")).toHaveLength(30);
  // Nov 25 is a Wednesday: two empty places before it.
  expect(container.querySelector<HTMLElement>('[style*="span 2"]')).not.toBeNull();
  const busy = day(/Dec 22/);
  expect(busy).toHaveTextContent("22633K");
  expect(busy).toHaveAttribute("data-level", "5");
  expect(busy).toHaveStyle({ color: "var(--heat-ink-high)" });
  expect(day(/Dec 1:/)).toHaveAttribute("data-level", "0");
  fireEvent.pointerEnter(busy, { pointerType: "mouse" });
  expect(list()).toHaveTextContent("Tuesday, Dec 22633K tokens");
  await userEvent.click(busy);
  await userEvent.keyboard("{ArrowUp}");
  expect(day(/Dec 15/)).toHaveFocus();
});

test("tiles are for whole weeks: a week or a day has only bars", () => {
  render(<Chart days={7} start="2026-12-18T00:00:00Z" />);
  expect(screen.queryByRole("group", { name: "How the days are drawn" })).toBeNull();
  expect(document.querySelectorAll("button[data-moment]")).toHaveLength(7);
});

test("the table lists the days with use, newest first, with their most used model", async () => {
  render(<Chart />);
  await userEvent.click(screen.getByRole("button", { name: "Show as a table" }));
  const rows = within(screen.getByRole("table", { name: "Use by day" })).getAllByRole("row");
  expect(rows.map((r) => [...r.children].map((c) => c.textContent))).toEqual([
    ["Day (UTC)", "Tokens", "Requests", "Failed", "Most used model"],
    ["Dec 24", "80,000", "2", "0", "gemma"],
    ["Dec 23", "100,000", "2", "0", "glm"],
    ["Dec 22", "633,000", "7", "3", "glm"],
  ]);
  expect(screen.queryByTestId("usage-breakdown")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Show as a chart" }));
  expect(list()).toBeInTheDocument();
});

test("missing or short lists draw an empty chart", () => {
  render(<Chart list={[]} />);
  expect(list()).toHaveTextContent("Nothing used in the last 30 days.");
  expect(document.querySelectorAll("[data-stub]")).toHaveLength(30);
  render(<Chart list={[{ name: "glm" }, { name: "gemma", tokens: [1] }]} />);
  expect(screen.getAllByTestId("usage-breakdown")[1]).toHaveTextContent("1 token");
});

test("the hours grid names its busiest hour, and says when there is nothing", () => {
  const hours: [number, number, number][] = [
    [3, 5, 24],
    [7, 23, 1],
  ];
  expect(hoursSentence(hours)).toMatch(/25 in all\. Busiest is Wednesday at 5.AM, with 24 requests\.$/);
  const { container, unmount } = render(<UsageHours hours={hours} days={30} />);
  expect(screen.getByRole("img", { name: /Busiest is Wednesday/ })).toBeInTheDocument();
  expect(container.querySelectorAll("[data-level]")).toHaveLength(7 * 24);
  expect(container.querySelectorAll('[data-level="5"]')).toHaveLength(1);
  unmount();
  render(<UsageHours hours={undefined} days={1} />);
  expect(screen.getByText("No requests today.")).toBeInTheDocument();
});

test("bars over time say their day under the pointer and by key, and round the top part", async () => {
  const data = [
    { label: "Mon", a: 2, b: 1 },
    { label: "Tue", a: 3, b: 0 },
  ];
  const { container } = render(<TimeBars data={data} series={[{ key: "a", name: "A", color: "red" }, { key: "b", name: "B", color: "blue" }]} label="Things per day" tip={(d) => `${d.label}: ${d.a + d.b}`} limit={{ value: 4 }} />);
  const chart = screen.getByRole("img", { name: "Things per day" });
  const bars = [...container.querySelectorAll("[data-bar]")];
  const rounded = (bar: Element) => [...bar.querySelectorAll("[data-part]")].map((p) => p.className.includes("rounded-t"));
  expect(rounded(bars[0]!)).toEqual([false, true]);
  // Nothing of B on Tuesday, so A is the one on top.
  expect(rounded(bars[1]!)).toEqual([true]);
  expect(container.querySelector("[data-limit]")).not.toBeNull();
  fireEvent.pointerEnter(bars[0]!);
  expect(chart).toHaveTextContent("Mon: 3");
  fireEvent.pointerLeave(chart);
  expect(chart).not.toHaveTextContent("Mon: 3");
  await userEvent.tab();
  await userEvent.keyboard("{ArrowLeft}");
  expect(screen.getByRole("status")).toHaveTextContent("Tue: 3");
});

test("tokens read and written are in the table and with a chosen day", async () => {
  const slots = new ColorSlots();
  const at = (n: number) => [...Array<number>(28).fill(0), n, 0];
  render(<UsageChart tiles={tiles} metric="tokens" onMetric={() => {}} days={30} start="2026-11-25T00:00:00Z" series={seriesOf(splits, slots, (n) => n ?? "", ["model", "models"])} flow={{ promptTokens: at(90_000), completionTokens: at(10_000) }} most="Most used model" />);
  // The line is there for the period too, so choosing a day moves nothing.
  expect(list()).toHaveTextContent("90K read, 10K written");
  fireEvent.pointerEnter(day(/Dec 24/), { pointerType: "mouse" });
  expect(list()).toHaveTextContent("0 read, 0 written");
  await userEvent.click(screen.getByRole("button", { name: "Show as a table" }));
  expect(screen.getByRole("columnheader", { name: "Written" })).toBeInTheDocument();
  expect(screen.getByRole("row", { name: /Dec 23/ })).toHaveTextContent("90,00010,000");
});

test("people an older server counts but does not name are not said to be nobody", () => {
  render(<UsageChart tiles={[{ id: "people", label: "People", value: "12" }]} metric="people" onMetric={() => {}} days={7} start="2026-12-18T00:00:00Z" series={[]} people={{ counts: [1, 2, 3, 4, 5, 6, 7], total: 12, series: [] }} most="Most used model" />);
  expect(list()).toHaveTextContent("This server does not say who they are.");
});

test("after Escape the next stop is still past the days", async () => {
  render(<Chart />);
  screen.getByRole("button", { name: "Days" }).focus();
  await userEvent.tab();
  await userEvent.keyboard("{ArrowLeft}{ArrowLeft}{Escape}");
  expect(day(/Dec 22/)).toHaveFocus();
  await userEvent.tab();
  expect(screen.getByRole("button", { name: "Show as a table" })).toHaveFocus();
  expect(list()).toHaveTextContent("Last 30 days");
});

test("a chosen day is let go of when the chart becomes a table", async () => {
  render(<Chart />);
  await userEvent.click(day(/Dec 22/));
  await userEvent.click(screen.getByRole("button", { name: "Show as a table" }));
  expect(screen.getByRole("button", { name: "Show as a chart" })).toHaveFocus();
  await userEvent.click(screen.getByRole("button", { name: "Show as a chart" }));
  expect(list()).toHaveTextContent("Last 30 days");
});
