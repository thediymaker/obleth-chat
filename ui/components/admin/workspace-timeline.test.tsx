import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { PodTimeline, ReadyTimes, runText } from "./workspace-timeline";
import { dayPieces, packLanes, quantity, roundStep, utcDays, type PodRun } from "./workspaces";

const day = Date.parse("2026-11-02T00:00:00Z");
const now = Date.parse("2026-11-03T12:00:00Z");
const run = (kind: PodRun["kind"], start: string, stop?: string, outcome?: string): PodRun => ({ kind, startedAt: `2026-11-${start}:00Z`, stoppedAt: stop ? `2026-11-${stop}:00Z` : null, outcome });

test("overlapping runs go into lanes, and a free lane is used again", () => {
  const at = (from: number, to: number) => ({ from, to });
  const { placed, lanes } = packLanes([at(0.5, 0.6), at(0.1, 0.4), at(0.2, 0.3), at(0.35, 0.45), at(0.4, 0.5)]);
  expect(lanes).toBe(2);
  expect(placed.map((p) => [p.from, p.lane])).toEqual([
    [0.1, 0],
    [0.2, 1],
    [0.35, 1],
    [0.4, 0],
    [0.5, 0],
  ]);
  // Short runs side by side do not cover each other once drawn at their narrowest.
  expect(packLanes([at(0.1, 0.1001), at(0.102, 0.103)], 0.008).lanes).toBe(2);
  expect(packLanes([at(0.999, 1), at(0.9995, 1)], 0.008).lanes).toBe(2);
  // Thirty-two pods at once take thirty-two lanes.
  expect(packLanes(Array.from({ length: 32 }, () => at(0, 1))).lanes).toBe(32);
  expect(packLanes([]).lanes).toBe(0);
});

test("runs are split over midnight and open ones reach to now", () => {
  const overnight = run("workspace", "02T23:00", "03T01:00");
  expect(dayPieces([overnight], day, now)[0]).toMatchObject({ from: 23 / 24, to: 1 });
  expect(dayPieces([overnight], day + 864e5, now)[0]).toMatchObject({ from: 0, to: 1 / 24 });
  expect(dayPieces([run("browser", "03T06:00")], day + 864e5, now)[0]).toMatchObject({ from: 0.25, to: 0.5 });
  expect(dayPieces([run("browser", "02T23:00", "03T00:00")], day + 864e5, now)).toEqual([]);
  expect(dayPieces([run("browser", "03T00:00", "03T00:00", "error")], day + 864e5, now)).toHaveLength(1);
  expect(utcDays("2026-11-01T00:00:00Z", now)).toHaveLength(3);
});

test("quantities and ticks read as numbers", () => {
  expect(quantity("500m")).toBe(0.5);
  expect(quantity("2")).toBe(2);
  expect(quantity("8Gi")).toBe(8 * 2 ** 30);
  expect(quantity("lots")).toBeNull();
  expect(quantity(undefined)).toBeNull();
  expect(roundStep(75)).toBe(20);
  expect(roundStep(3)).toBe(1);
  expect(roundStep(600)).toBe(200);
});

test("the timeline has a row a day, says what it shows and offers a table", async () => {
  const runs = [run("workspace", "02T10:00", "02T11:00"), run("browser", "02T10:30", "02T10:45", "error"), run("workspace", "03T11:00")];
  const series = [{ at: "2026-11-02T00:00:00Z", workspaceHours: 1, browserHours: 0.25 }];
  const { container } = render(<PodTimeline runs={runs} series={series} start="2026-11-01T00:00:00Z" now={now} />);
  const rows = container.querySelectorAll("[data-day]");
  expect(rows).toHaveLength(3);
  // A day without pods: its name and no hours.
  expect(rows[0]!.textContent).toBe("Sun 100");
  expect(rows[1]!.textContent).toContain("1.3 h");
  expect(rows[1]!.querySelector("[data-lanes]")).toHaveAttribute("data-lanes", "2");
  expect(screen.getByRole("img", { name: /2 workspace runs and 1 browser run, of which 1 did not start/ })).toBeInTheDocument();
  expect(screen.getByTitle("Workspace, 10:00 to 11:00 UTC, 1.0 h")).toBeInTheDocument();
  expect(screen.getByTitle("Browser, 10:30 to 10:45 UTC, 15 min, did not start")).toBeInTheDocument();
  expect(screen.getByTitle("Workspace, from 11:00 UTC, still running, 1.0 h")).toBeInTheDocument();
  expect(runText(run("workspace", "02T23:00", "03T01:00"), now)).toMatch(/2.* 23:00 to .*3.* 01:00 UTC, 2\.0 h/);
  expect(screen.queryByRole("table")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Show as a table" }));
  expect(screen.getAllByRole("row")).toHaveLength(4);
  expect(screen.getByRole("cell", { name: "Still running" })).toBeInTheDocument();
  expect(screen.getByRole("cell", { name: "Did not start" })).toBeInTheDocument();
});

test("start times are a dot each, with the slowest and the typical one said", () => {
  const { container } = render(<ReadyTimes ready={{ workspace: [1, 1, 75], browser: [6, 7, 29] }} />);
  expect(container.querySelectorAll('[data-dot="workspace"]')).toHaveLength(3);
  expect(container.querySelectorAll('[data-dot="browser"]')).toHaveLength(3);
  expect(container.textContent).toContain("Half were ready within 7 seconds");
  expect(container.textContent).toContain("75 s");
  expect(container.textContent).toContain("80 s");
  expect(screen.getByRole("img", { name: /3 workspace starts took 1 to 75 seconds/ })).toBeInTheDocument();
});

test("nothing is drawn without starts, and many dots are faint", () => {
  expect(render(<ReadyTimes ready={{ workspace: [], browser: [] }} />).container.textContent).toBe("");
  const { container } = render(<ReadyTimes ready={{ workspace: Array.from({ length: 200 }, (_, i) => i % 30) }} />);
  expect(container.querySelector<HTMLElement>("[data-dot]")!.style.opacity).toBe("0.3");
  expect(container.textContent).toContain("Only the newest 200 of each kind");
});

test("the timeline says the most pods at once and who was turned away, by the day or the hour", () => {
  const runs = [run("workspace", "02T10:00", "02T11:00")];
  const { container, unmount } = render(<PodTimeline runs={runs} series={[{ at: "2026-11-02T00:00:00Z", workspaceHours: 1, peak: 4, refused: 3 }]} start="2026-11-02T00:00:00Z" now={now} slots={6} />);
  expect(container.querySelector('[data-day="2026-11-02"]')!.textContent).toBe("Mon 21.0 h4 of 63");
  expect(screen.getByRole("img", { name: /Turned away: 3 on Nov 2\.$/ })).toBeInTheDocument();
  unmount();
  render(<PodTimeline runs={runs} series={[{ at: "2026-11-02T14:00:00Z", refused: 2 }]} start="2026-11-02T00:00:00Z" now={Date.parse("2026-11-02T20:00:00Z")} slots={6} />);
  expect(screen.getByText("Turned away: 2 from 14:00.")).toBeInTheDocument();
});
