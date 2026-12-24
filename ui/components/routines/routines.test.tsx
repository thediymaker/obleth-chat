// Routines: the words a schedule and a run are shown in, the list, one routine's page
// and the dialog's body.

import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { polyfillLayout } from "@/components/chat/test-queries";
import { choose, mockApi, renderPage } from "@/components/manage/test-utils";
import { ApiError } from "@/lib/api";
import { dayFromToday, nextWords, renewable, scheduleWords, stateWords, type Routine, type RoutineDetail, type RoutineLimits } from "./api";
import { RoutineDialog, routineBody } from "./routine-dialog";
import { RoutinePage, RoutinesPage } from "./routines-page";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("sonner", () => ({ toast: vi.fn() }));
const push = vi.fn();
vi.mock("next/navigation", () => ({ useRouter: () => ({ push, replace: vi.fn() }), usePathname: () => "/routines", useSearchParams: () => new URLSearchParams() }));

polyfillLayout();

const limits: RoutineLimits = { minHours: 4, maxDays: 90, defaultDays: 30, maxMinutes: 30, defaultMinutes: 10, perPerson: 10, idleDays: 14, renewDays: 3 };

function routine(over: Partial<Routine> = {}): Routine {
  return {
    id: "r1",
    kind: "prompt",
    cardsPerSlot: 1,
    name: "Morning queue check",
    prompt: "Check my queue.",
    model: "m1",
    projectId: null,
    project: null,
    collectionIds: [],
    connectionsOff: [],
    workspace: false,
    browser: false,
    schedule: { kind: "weekdays", time: "08:00", weekday: null, everyHours: null },
    timeZone: "Europe/Berlin",
    quiet: false,
    minutes: 10,
    notes: "",
    notesAt: null,
    status: "on",
    pausedReason: null,
    endsAt: `${dayFromToday(20)}T22:00:00Z`,
    endsOn: dayFromToday(20),
    nextRunAt: null,
    nextSlotAt: null,
    lastRun: null,
    lastRunAt: null,
    failures: 0,
    createdAt: "2026-11-01T10:00:00Z",
    running: false,
    ...over,
  };
}

describe("words", () => {
  test("a schedule reads as when it runs, about the time", () => {
    expect(scheduleWords({ kind: "daily", time: "07:30" })).toBe("Every day at about 7:30");
    expect(scheduleWords({ kind: "weekdays", time: "08:00" })).toBe("Weekdays at about 8:00");
    expect(scheduleWords({ kind: "weekly", time: "16:00", weekday: 5 })).toBe("Fridays at about 16:00");
    expect(scheduleWords({ kind: "hours", time: "06:15", everyHours: 6 })).toBe("Every 6 hours from about 6:15");
    expect(scheduleWords({ kind: "hours", time: "00:20", everyHours: 1 })).toBe("Every hour at about :20");
  });

  test("the next run says today or tomorrow when it is", () => {
    const now = new Date(2026, 11, 7, 9, 0);
    expect(nextWords(new Date(2026, 11, 7, 17, 0).toISOString(), now)).toBe("Today at about 17:00");
    expect(nextWords(new Date(2026, 11, 8, 8, 0).toISOString(), now)).toBe("Tomorrow at about 8:00");
    expect(nextWords(null, now)).toBe("—");
  });

  test("a paused routine says why, and Renew shows near the end", () => {
    expect(stateWords(routine({ status: "paused", pausedReason: "idle" }), limits).why).toContain("14 days");
    expect(stateWords(routine({ status: "paused", pausedReason: "failures" })).why).toBe("Paused after three failed runs in a row.");
    expect(stateWords(routine()).label).toBe("On");
    expect(renewable(routine(), limits)).toBe(false);
    expect(renewable(routine({ endsOn: dayFromToday(3) }), limits)).toBe(true);
    expect(renewable(routine({ status: "ended", endsOn: dayFromToday(-2) }), limits)).toBe(true);
  });

  test("the dialog's form reads as the body the server takes", () => {
    const form = new FormData();
    form.set("routine-name", "  Weekly status ");
    form.set("routine-prompt", "Draft my status.");
    form.set("routine-model", "m1");
    form.set("routine-kind", "weekly");
    form.set("routine-time", "16:00");
    form.set("routine-weekday", "5");
    form.set("routine-quiet", "on");
    form.set("routine-minutes", "15");
    form.set("routine-ends", "2027-01-05");
    expect(routineBody(form, ["c2"], ["k1"], "Europe/Berlin")).toEqual({
      name: "Weekly status",
      prompt: "Draft my status.",
      model: "m1",
      projectId: null,
      collectionIds: ["k1"],
      connectionsOff: ["c2"],
      workspace: false,
      browser: false,
      schedule: { kind: "weekly", time: "16:00", weekday: 5, everyHours: null },
      timeZone: "Europe/Berlin",
      quiet: true,
      minutes: 15,
      endsOn: "2027-01-05",
    });
  });
});

describe("the Routines page", () => {
  beforeEach(() => push.mockReset());

  test("with none, it offers to make one", async () => {
    mockApi(() => ({ routines: [], limits }), { routines: true });
    renderPage(<RoutinesPage />);
    expect(await screen.findByText("No routines yet")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "New routine" })).toBeEnabled();
  });

  test("off on this server, it says so", async () => {
    mockApi((path) => (path === "/api/routines" ? new ApiError("Routines are turned off", 503, "feature_off") : {}));
    renderPage(<RoutinesPage />);
    expect(await screen.findByRole("heading", { name: "Routines are turned off on this server" })).toBeInTheDocument();
  });

  test("each routine shows its schedule, project, last run, state and end", async () => {
    const list = [
      routine({ project: { id: "p1", name: "Thesis", color: "blue" }, projectId: "p1", lastRun: { status: "reported", summary: "Two jobs failed overnight.", startedAt: "2026-12-05T07:02:00Z", conversationId: "c9" } }),
      routine({ id: "r2", name: "Paper watch", status: "paused", pausedReason: "idle", endsOn: dayFromToday(2) }),
      routine({ id: "r3", name: "Old digest", status: "ended", endsOn: dayFromToday(-3) }),
    ];
    mockApi(() => ({ routines: list, limits }), { routines: true });
    renderPage(<RoutinesPage />);
    const first = (await screen.findByRole("link", { name: "Morning queue check" })).closest("article")!;
    expect(within(first).getByText("Weekdays at about 8:00")).toBeInTheDocument();
    expect(within(first).getByText("Thesis")).toBeInTheDocument();
    expect(within(first).getByText("Reported")).toBeInTheDocument();
    expect(within(first).getByRole("link", { name: "Two jobs failed overnight." })).toHaveAttribute("href", "/chat/c9");
    expect(within(first).queryByRole("button", { name: "Renew" })).toBeNull();
    const paused = screen.getByRole("link", { name: "Paper watch" }).closest("article")!;
    expect(within(paused).getByText("Paused")).toBeInTheDocument();
    expect(within(paused).getByText(/not used Chat for 14 days/)).toBeInTheDocument();
    expect(within(paused).getByText("Ends in 2 days")).toBeInTheDocument();
    expect(within(paused).getByRole("button", { name: "Renew" })).toBeInTheDocument();
    const ended = screen.getByRole("link", { name: "Old digest" }).closest("article")!;
    expect(within(ended).getByText("Ended")).toBeInTheDocument();
    expect(within(ended).getByText("Not scheduled")).toBeInTheDocument();
  });

  test("at the most a person may have, New routine is off", async () => {
    mockApi(() => ({ routines: [routine()], limits: { ...limits, perPerson: 1 } }), { routines: true });
    renderPage(<RoutinesPage />);
    expect(await screen.findByRole("button", { name: "New routine" })).toBeDisabled();
  });

  test("Renew asks the server and says until when", async () => {
    const soon = routine({ endsOn: dayFromToday(1) });
    const calls = mockApi((path) => (path.endsWith("/renew") ? { routine: { ...soon, endsOn: dayFromToday(30) }, grants: [], runs: [], more: false } : { routines: [soon], limits }), { routines: true });
    renderPage(<RoutinesPage />);
    await userEvent.click(await screen.findByRole("button", { name: "Renew" }));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/routines/r1/renew" && c.method === "POST")).toBe(true));
  });
});

describe("a routine's page", () => {
  const detail = (over: Partial<RoutineDetail> = {}): RoutineDetail => ({
    routine: routine({ notes: "Told about job 41.", notesAt: "2026-12-05T07:03:00Z" }),
    grants: [{ connectionId: "c1", connection: "Lab cluster", tool: "squeue", title: "List jobs", createdAt: "2026-12-01T10:00:00Z" }],
    runs: [
      { id: "x1", status: "needs", summary: "Needs your say: Cancel job", waiting: { label: "Cancel job", connectionId: "c1", tool: "scancel", grantable: true }, byHand: false, startedAt: "2026-12-05T07:02:00Z", endedAt: "2026-12-05T07:04:00Z", seen: false, conversationId: "c8" },
      { id: "x2", status: "quiet", summary: "Nothing new in the queue.", waiting: null, byHand: true, startedAt: "2026-12-04T07:02:00Z", endedAt: "2026-12-04T07:03:00Z", seen: false, conversationId: "c7" },
    ],
    more: false,
    limits,
    ...over,
  });

  test("shows the runs with their chats, the settings, notes and grants", async () => {
    mockApi(() => detail(), { routines: true });
    renderPage(<RoutinePage id="r1" />);
    expect(await screen.findByRole("heading", { level: 1, name: "Morning queue check" })).toBeInTheDocument();
    expect(screen.getByText("Needs you")).toBeInTheDocument();
    expect(screen.getByText("Nothing to report")).toBeInTheDocument();
    // Only a new run that reported or needs the person is marked.
    expect(screen.getAllByRole("img", { name: "Not opened yet" })).toHaveLength(1);
    expect(screen.getAllByRole("link", { name: "Open chat" })[0]).toHaveAttribute("href", "/chat/c8");
    expect(screen.getByLabelText("Notes")).toHaveValue("Told about job 41.");
    expect(screen.getByText("List jobs")).toBeInTheDocument();
    expect(screen.getByText("Europe/Berlin")).toBeInTheDocument();
    expect(screen.getByText(/If you never open one, its chat is deleted when it leaves this history/)).toBeInTheDocument();
  });

  test("a run that waited can be allowed for the routine, and a grant removed", async () => {
    const calls = mockApi((path, options) => (path === "/api/routines/r1/grants" && options.method ? detail({ grants: [] }) : detail()), { routines: true });
    renderPage(<RoutinePage id="r1" />);
    await userEvent.click(await screen.findByRole("button", { name: "Allow for this routine" }));
    await waitFor(() => expect(calls).toContainEqual({ path: "/api/routines/r1/grants", method: "POST", body: { connectionId: "c1", tool: "scancel" } }));
  });

  test("removing a grant asks again from the next run", async () => {
    const calls = mockApi((_path, options) => (options.method === "DELETE" ? detail({ grants: [] }) : detail()), { routines: true });
    renderPage(<RoutinePage id="r1" />);
    await userEvent.click(await screen.findByRole("button", { name: "Ask again before List jobs" }));
    await waitFor(() => expect(calls).toContainEqual({ path: "/api/routines/r1/grants", method: "DELETE", body: { connectionId: "c1", tool: "squeue" } }));
    expect(await screen.findByText(/Nothing yet. When a run stops/)).toBeInTheDocument();
  });

  test("notes save as written", async () => {
    const calls = mockApi(() => detail(), { routines: true });
    renderPage(<RoutinePage id="r1" />);
    const notes = await screen.findByLabelText("Notes");
    fireEvent.change(notes, { target: { value: "Start over." } });
    await userEvent.click(screen.getByRole("button", { name: "Save notes" }));
    await waitFor(() => expect(calls).toContainEqual({ path: "/api/routines/r1/notes", method: "PUT", body: { text: "Start over." } }));
  });

  test("a routine that is gone says so", async () => {
    mockApi(() => new ApiError("Not found", 404), { routines: true });
    renderPage(<RoutinePage id="r9" />);
    expect(await screen.findByRole("link", { name: /routines/i })).toHaveAttribute("href", "/routines");
  });
});

describe("the dialog", () => {
  test("a new routine starts on the person's default model, weekdays at 8:00", async () => {
    mockApi(
      (path) =>
        path === "/api/models"
          ? { models: [{ id: "auto", name: "Auto" }, { id: "m1", name: "Model One" }, { id: "m2", name: "Model Two" }] }
          : path === "/api/preferences"
            ? { preferences: { defaultModel: "m2" } }
            : { projects: [], connections: [], collections: [] },
      { routines: true },
    );
    renderPage(<RoutineDialog open onOpenChange={vi.fn()} limits={limits} />);
    await waitFor(() => expect(screen.getByLabelText("Model").textContent).toContain("Model Two"));
    expect(screen.getByLabelText("When").textContent).toContain("Weekdays");
    expect(screen.getByText(/Weekdays at about 8:00, in /)).toBeInTheDocument();
    expect(screen.getByLabelText("Time limit")).toHaveValue(10);
    expect(screen.getByLabelText("Ends on")).toHaveValue(dayFromToday(30));
  });

  test("a folder is never offered to a routine, while other connections are", async () => {
    const connection = (id: string, kind: string, name: string) => ({ id, kind, name, url: "", shared: false, enabled: true, active: true, confirmActions: false, tools: [] });
    mockApi(
      (path) =>
        path === "/api/connections"
          ? { connections: [connection("c1", "slurm", "Sol cluster"), connection("c2", "folder", "thesis")] }
          : path === "/api/models"
            ? { models: [{ id: "m1", name: "Model One" }] }
            : { projects: [], collections: [] },
      { routines: true, connections: true, folders: true },
    );
    renderPage(<RoutineDialog open onOpenChange={vi.fn()} limits={limits} />);
    expect(await screen.findByText("Sol cluster")).toBeInTheDocument();
    expect(screen.queryByText("thesis")).toBeNull();
  });

  const models = (path: string) =>
    path === "/api/models"
      ? { models: [{ id: "m1", name: "Model One", metadata: { supportsFunctionCalling: false } }, { id: "m2", name: "Model Two", metadata: { supportsFunctionCalling: null } }] }
      : path === "/api/preferences"
        ? { preferences: { defaultModel: "m2" } }
        : { projects: [], connections: [], collections: [] };

  test("with no gap the server allows, every few hours is not offered, and an hourly routine says why it cannot be saved", async () => {
    mockApi(models, { routines: true });
    const none = { ...limits, minHours: 24 };
    const { unmount } = renderPage(<RoutineDialog open onOpenChange={vi.fn()} limits={none} />);
    await waitFor(() => expect(screen.getByLabelText("Model").textContent).toContain("Model Two"));
    await userEvent.click(screen.getByLabelText("When"));
    expect(await screen.findByRole("option", { name: "Once a week" })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "Every few hours" })).toBeNull();
    unmount();
    renderPage(<RoutineDialog open onOpenChange={vi.fn()} limits={none} routine={routine({ schedule: { kind: "hours", time: "06:00", weekday: null, everyHours: 6 } })} />);
    expect(await screen.findByText(/Routines every few hours are not offered on this server, so this one cannot be saved as it is/)).toBeInTheDocument();
    expect(screen.queryByLabelText("Every")).toBeNull();
  });

  test("a model that cannot call tools says what the quiet setting and the notes cannot do", async () => {
    mockApi(models, { routines: true });
    renderPage(<RoutineDialog open onOpenChange={vi.fn()} limits={limits} />);
    await waitFor(() => expect(screen.getByLabelText("Model").textContent).toContain("Model Two"));
    expect(screen.queryByText(/This model cannot call tools/)).toBeNull();
    await choose(screen.getByLabelText("Model"), "Model One");
    expect(await screen.findByText(/This model cannot call tools, so its runs cannot say there is nothing to report/)).toBeInTheDocument();
  });
});

describe("notes with a model that cannot call tools", () => {
  test("say the runs read them but cannot change them", async () => {
    mockApi(
      (path) =>
        path === "/api/models"
          ? { models: [{ id: "m1", name: "Model One", metadata: { supportsFunctionCalling: false } }] }
          : { routine: routine(), grants: [], runs: [], more: false, limits },
      { routines: true },
    );
    renderPage(<RoutinePage id="r1" />);
    expect(await screen.findByText("This routine's model cannot call tools, so its runs read these notes but cannot change them.")).toBeInTheDocument();
  });
});
