import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { WorkspacesView } from "./workspaces-tab";
import { cores, hours, pointTip, since, until, type WorkspacesOverview } from "./workspaces";
import { bytes } from "@/lib/format";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));

const now = Date.now();
const data: WorkspacesOverview = {
  enabled: true,
  days: 7,
  start: new Date(now - 6 * 864e5).toISOString(),
  slots: 32,
  everyone: true,
  browsers: true,
  metrics: true,
  idleMinutes: { workspace: 60, browser: 15 },
  limits: { cpu: "2", memory: "4Gi", disk: "10Gi", browserCpu: "1", browserMemory: "2Gi" },
  now: { inUse: 27, workspaces: { running: 20, starting: 1, error: 1 }, browsers: { running: 6, starting: 0, error: 0 }, previews: 3, cpuMillis: 2500, memoryBytes: 3 * 2 ** 30 },
  open: [
    {
      kind: "workspace",
      ownerId: "u1",
      username: "ana",
      displayName: "Ana <b>",
      status: "running",
      startedAt: new Date(now - 30 * 60000).toISOString(),
      lastUsedAt: new Date(now - 5 * 60000).toISOString(),
      stopsAt: new Date(now + 55 * 60000).toISOString(),
      chats: 2,
      previews: 1,
      cpuMillis: 250,
      memoryBytes: 64 * 2 ** 20,
      diskBytes: 2 ** 30,
    },
    { kind: "browser", ownerId: "u2", username: "bo", displayName: "Bo", status: "error", errorMessage: "All browser and workspace slots are in use right now.", lastUsedAt: new Date(now).toISOString(), chats: 1, previews: 0, cpuMillis: null, memoryBytes: null, diskBytes: null },
  ],
  history: {
    series: [
      { at: "2026-11-01T00:00:00Z", workspaceHours: 3, browserHours: 1, peak: 30, starts: 9, failed: 1, refused: 2 },
      { at: "2026-11-02T00:00:00Z", workspaceHours: 0.5, browserHours: 0, peak: 2, starts: 1, failed: 0, refused: 0 },
    ],
    totals: { at: "", workspaceHours: 3.5, browserHours: 1, peak: 30, peakAt: "2026-11-01T14:00:00Z", starts: 10, failed: 1, refused: 2, people: 7, medianStartSeconds: 14 },
  },
  recordedSince: new Date(now - 864e5).toISOString(),
};
const view = (d: WorkspacesOverview = data, onStop = vi.fn()) => render(<WorkspacesView data={d} days={7} metric="hours" setMetric={() => {}} onStop={onStop} />);

test("workspaces show pods now, who has them open and the period", async () => {
  const onStop = vi.fn();
  const { container } = view(data, onStop);
  const t = container.textContent!;
  expect(screen.getByRole("heading", { name: "27 of 32 slots in use" })).toBeInTheDocument();
  expect(screen.getByRole("img", { name: "27 of 32 pod slots in use" })).toBeInTheDocument();
  const slots = (query: string) => container.querySelectorAll(`[data-box]${query}`).length;
  expect(slots("")).toBe(32);
  expect(slots('[data-box="running"][data-kind="workspace"]')).toBe(20);
  expect(slots('[data-box="running"][data-kind="browser"]')).toBe(6);
  expect(slots('[data-box="starting"]')).toBe(1);
  expect(slots('[data-box="error"]')).toBe(1);
  expect(slots('[data-box="free"]')).toBe(4);
  // Starting and failed carry a mark, not only a color.
  expect(container.querySelector('[data-box="starting"] svg')).not.toBeNull();
  expect(container.querySelector('[data-box="error"] svg')).not.toBeNull();
  expect(container.querySelector(".bg-signal")).not.toBeNull();
  expect(t).toContain("21 workspaces and 6 browsers");
  expect(t).toContain("1 starting, 1 failed");
  expect(t).toContain("3 previews open");
  expect(t).toContain("Using 2.5 cores of CPU and 3.0 GB of memory now");
  expect(screen.getByText("Ana <b>")).toBeInTheDocument();
  expect(t).toContain("ana");
  expect(t).toContain("2 chats · 1 preview");
  expect(t).toContain("30 min ago");
  expect(t).toContain("5 min ago");
  expect(t).toContain("in 55 min");
  expect(t).toContain("250m of 2.0 cores");
  expect(t).toContain("64.0 MB of 4.0 GB");
  expect(t).toContain("1.0 GB");
  expect(screen.getByRole("meter", { name: "CPU of Ana <b>’s workspace" })).toHaveAttribute("aria-valuemax", "2000");
  expect(screen.getByRole("meter", { name: "Memory of Ana <b>’s workspace" })).toBeInTheDocument();
  expect(t).toContain("All browser and workspace slots are in use");
  expect(t).toMatch(/Turned away2/);
  expect(t).toMatch(/Most at once30 of 32/);
  expect(t).toContain("7 people. Ready in 14 s, typically");
  expect(t).toContain("Chat started keeping this history");
  expect(t).toContain("A workspace stops after 60 minutes without use, a browser after 15");
  expect(t).not.toContain("need permission to read pod metrics");
  // Without runs from the server, the period is drawn as bars.
  expect(screen.getByRole("group", { name: "Show" })).toBeInTheDocument();
  expect(screen.getByRole("img", { name: "Pod hours per day" })).toBeInTheDocument();
  expect(screen.queryByText("Time until ready")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Stop Bo’s browser" }));
  expect(onStop).toHaveBeenCalledWith(expect.objectContaining({ kind: "browser", ownerId: "u2" }));
});

test("with nothing open the page says so in one line, without a table", () => {
  const { container } = view({ ...data, slots: 8, open: [], now: { inUse: 0, workspaces: {}, browsers: {}, previews: 0 } });
  expect(screen.getByRole("heading", { name: "Nothing is running. All 8 slots are free." })).toBeInTheDocument();
  expect(container.querySelectorAll('[data-box="free"]')).toHaveLength(8);
  expect(container.querySelector(".bg-signal")).toBeNull();
  expect(screen.queryByRole("table", { name: "Open pods" })).toBeNull();
});

test("many slots are a meter with the numbers", () => {
  const { container } = view({ ...data, slots: 33 });
  expect(container.querySelector("[data-box]")).toBeNull();
  expect(screen.getByRole("meter", { name: "Pods in use" })).toHaveAttribute("data-level", "near");
  expect(container.textContent).toContain("27 of 33");
});

test("workspaces explain when they are off, have no browser or cannot read metrics", () => {
  expect(view({ enabled: false, off: "No Kubernetes access" }).container.textContent).toContain("No Kubernetes access");
  const blind = view({ ...data, metrics: false }).container.textContent;
  expect(blind).toContain("Chat can’t read pod metrics");
  expect(blind).toContain("metrics.k8s.io, pods, get and list");
  expect(view({ ...data, browsers: false }).container.textContent).toContain("The browser is turned off");
});

test("a short period with runs shows the timeline and the start times", () => {
  const history = { ...data.history, sessions: [{ kind: "workspace" as const, startedAt: new Date(now - 36e5).toISOString() }], sessionsCut: true, ready: { workspace: [4], browser: [] } };
  const { container } = view({ ...data, history });
  expect(screen.getByRole("img", { name: /Pods by day and hour/ })).toBeInTheDocument();
  expect(screen.queryByRole("group", { name: "Show" })).toBeNull();
  expect(container.textContent).toContain("Only the newest 1 pod runs are drawn");
  expect(container.textContent).toContain("Time until ready");
  expect(container.textContent).not.toContain("Ready in 14 s");
  // The longer periods keep the bars, whatever the server sends.
  view({ ...data, days: 28, history });
  expect(screen.getByRole("group", { name: "Show" })).toBeInTheDocument();
});

test("pod numbers read plainly, and each bar says what happened", () => {
  expect(pointTip(data.history!.series![0]!, 7)).toMatch(/3\.0 h of workspaces, 1\.0 h of browsers, at most 30 pods at once, 9 starts, 1 failed, 2 turned away/);
  expect(cores(2500)).toBe("2.5 cores");
  expect(bytes(1536 * 2 ** 20)).toBe("1.5 GB");
  expect(hours(0.25)).toBe("15 min");
  expect(until(new Date(now + 3 * 3600e3).toISOString(), now)).toBe("in 3 hours");
  expect(since(new Date(now - 90 * 60000).toISOString(), now)).toBe("2 h ago");
});
