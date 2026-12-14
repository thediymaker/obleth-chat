// A board's pickup on the board: the header's state, handing a card over (setting
// pickup up first when there is none), taking it back, the marks of a waiting card
// and of one the assistant works on its own, and the Routines page's board rows.

import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { polyfillLayout } from "@/components/chat/test-queries";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { dayFromToday, pickupWords, type Pickup, type Routine, type RoutineDetail, type RoutineLimits } from "@/components/routines/api";
import { RoutinePage, RoutinesPage } from "@/components/routines/routines-page";
import type { Card } from "./api";
import { ProjectBoard } from "./board-page";
import { answeredWords } from "./card-parts";
import { pickupBody } from "./pickup";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("@/components/chat/chat-provider", () => import("@/components/workspace/test-store"));
const push = vi.fn();
vi.mock("next/navigation", () => ({ useRouter: () => ({ push, replace: vi.fn() }), usePathname: () => "/projects/p1/board", useSearchParams: () => new URLSearchParams() }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
const LONG = "Decode throughput under continuous batching on mixed GPU partitions (workshop paper)";
vi.mock("@/components/projects/project-frame", () => ({ useProjectFrame: () => ({ detail: { project: { id: "p1", name: LONG, mine: true } } }) }));

polyfillLayout();

const limits: RoutineLimits = { minHours: 4, maxDays: 90, defaultDays: 30, maxMinutes: 30, defaultMinutes: 10, perPerson: 10, idleDays: 14, renewDays: 3 };

const card = (id: string, title: string, rest: Partial<Card> = {}): Card => ({
  id,
  projectId: "p1",
  title,
  notes: "",
  kind: "",
  status: "idea",
  position: 0,
  madeBy: "person",
  maker: { id: "u1", name: "Ana" },
  worker: null,
  workerUser: null,
  chat: null,
  sourceChat: null,
  steps: [],
  progress: "",
  question: "",
  options: [],
  answer: "",
  answeredAt: null,
  links: [],
  createdAt: "2026-11-20T10:00:00Z",
  updatedAt: "2026-11-20T10:00:00Z",
  startedAt: null,
  doneAt: null,
  nextBy: null,
  queued: null,
  pickup: null,
  ...rest,
});

function routine(over: Partial<Routine> = {}): Routine {
  return {
    id: "r9",
    kind: "board",
    cardsPerSlot: 2,
    name: `Board pickup: ${LONG}`,
    prompt: "Figures go in figures/ as PDF.",
    model: "m1",
    projectId: "p1",
    project: { id: "p1", name: LONG, color: "violet" },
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

const board = {
  doneCount: 0,
  cards: [
    card("c-work", "Plot the decode sweep against batch size for every partition and both precisions", {
      status: "doing",
      worker: "assistant",
      workerUser: { id: "u1", name: "Ana" },
      chat: { id: "chat-1", mine: true, title: "Plot the decode sweep", working: true, waiting: false },
      pickup: { running: true },
    }),
    card("c-wait", "Write the caption", { status: "next", position: 0, nextBy: "person", queued: { mine: true, at: "2026-12-06T10:00:00Z" } }),
    card("c-found", "Fetch the page it found", { status: "next", position: 1, nextBy: "assistant", madeBy: "assistant" }),
    card("c-idea", "Check the units", { status: "idea" }),
    card("c-ask", "Choose the axis", {
      status: "waiting",
      worker: "assistant",
      chat: { id: "chat-2", mine: true, title: "Choose the axis", working: false, waiting: false },
      pickup: { running: false },
      question: "The assistant stopped without marking this card done. Its chat has what it did.",
    }),
  ],
};

const off: Pickup = { available: true, routine: null, grants: [], runs: [], limits };
const on = (over: Partial<Routine> = {}): Pickup => ({ available: true, routine: routine(over), grants: [], runs: [], limits });

function api(pickup: Pickup) {
  return (path: string) => {
    if (path === "/api/projects/p1/cards") return board;
    if (path === "/api/projects/p1/pickup") return pickup;
    if (path === "/api/models") return { models: [{ id: "m1", name: "Model One" }] };
    if (path === "/api/preferences") return { preferences: { defaultModel: "m1" } };
    if (path.endsWith("/hand") || path.endsWith("/take-back")) return { card: board.cards[3] };
    return { projects: [], connections: [], collections: [] };
  };
}

const menu = async (title: string) => {
  await userEvent.click(await screen.findByRole("button", { name: `Actions for ${title}` }));
  return screen.findByRole("menu");
};

beforeEach(() => push.mockClear());

describe("the board's pickup", () => {
  it("is hidden entirely while Routines are off", async () => {
    const calls = mockApi(api(on()), { routines: false });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    await screen.findByRole("region", { name: "Ideas" });
    expect(screen.queryByRole("button", { name: /Pickup by the assistant/ })).toBeNull();
    const open = await menu("Check the units");
    expect(within(open).queryByRole("menuitem", { name: /Hand to the assistant/ })).toBeNull();
    expect(calls.some((c) => c.path.endsWith("/pickup"))).toBe(false);
  });

  it("is hidden when the server says routines are not available", async () => {
    mockApi(api({ available: false, routine: null }), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    await screen.findByRole("region", { name: "Ideas" });
    await waitFor(() => expect(screen.queryByRole("button", { name: /Pickup by the assistant/ })).toBeNull());
  });

  it("says its state in the header", () => {
    expect(pickupWords(null).label).toBe("Off");
    expect(pickupWords(routine({ running: true })).detail).toBe("Working a card now");
    expect(pickupWords(routine({ status: "paused", pausedReason: "person" })).detail).toBe("You paused it; cards you hand over still run");
    expect(pickupWords(routine({ status: "paused", pausedReason: "failures" })).detail).toBe("Three runs in a row failed");
    expect(pickupWords(routine({ status: "ended" })).label).toBe("Ended");
  });

  it("without a pickup, handing a card over sets it up first and then hands it over", async () => {
    const calls = mockApi(api(off), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    expect(await screen.findByRole("button", { name: "Pickup by the assistant: Off" })).toBeInTheDocument();
    const open = await menu("Check the units");
    await userEvent.click(within(open).getByRole("menuitem", { name: /Hand to the assistant/ }));
    const dialog = await screen.findByRole("dialog", { name: "Hand cards to the assistant" });
    expect(within(dialog).getByLabelText("Cards each time")).toBeInTheDocument();
    expect(within(dialog).getByText("May do without asking")).toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole("button", { name: "Turn on and hand over" }));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/projects/p1/cards/c-idea/hand" && c.method === "POST")).toBe(true));
    const put = calls.find((c) => c.path === "/api/projects/p1/pickup" && c.method === "PUT")!;
    expect(put.body).toMatchObject({ prompt: "", model: "m1", cardsPerSlot: 1, schedule: { kind: "weekdays", time: "08:00" }, minutes: 10, endsOn: dayFromToday(30) });
    expect(calls.findIndex((c) => c.method === "PUT")).toBeLessThan(calls.findIndex((c) => c.path.endsWith("/hand")));
  });

  it("with a pickup on, hands a card over at once, marks a waiting card and takes it back", async () => {
    const calls = mockApi(api(on({ nextSlotAt: new Date(Date.now() + 86_400_000).toISOString() })), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    const control = await screen.findByRole("button", { name: /Pickup by the assistant: On\. Next: Tomorrow at about/ });
    expect(control).toBeInTheDocument();
    let open = await menu("Check the units");
    await userEvent.click(within(open).getByRole("menuitem", { name: /Hand to the assistant/ }));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/projects/p1/cards/c-idea/hand")).toBe(true));
    expect(calls.some((c) => c.method === "PUT")).toBe(false);
    // The waiting card is marked, quietly, and can be taken back.
    const waiting = within(screen.getByRole("region", { name: "Up next" })).getByRole("article", { name: "Write the caption" });
    expect(within(waiting).getByText("Waiting for the assistant")).toBeInTheDocument();
    open = await menu("Write the caption");
    expect(within(open).queryByRole("menuitem", { name: /Hand to the assistant/ })).toBeNull();
    await userEvent.click(within(open).getByRole("menuitem", { name: /Take back/ }));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/projects/p1/cards/c-wait/take-back" && c.method === "POST")).toBe(true));
    // A card the assistant put in Up next says scheduled pickup skips it.
    const found = within(screen.getByRole("region", { name: "Up next" })).getByRole("article", { name: "Fetch the page it found" });
    expect(within(found).getByText(/scheduled pickup skips it/)).toBeInTheDocument();
  });

  it("shows the assistant working a card on its own, and a card it left in Needs you", async () => {
    mockApi(api(on()), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    // The marks show once the board knows pickup is available.
    await screen.findByText("On its own");
    const now = screen.getByRole("region", { name: /Now/ });
    const working = within(now).getByRole("article", { name: /Plot the decode sweep/ });
    expect(within(working).getByText("On its own")).toBeInTheDocument();
    expect(within(working).getByText("Working on its own")).toBeInTheDocument();
    const open = await menu(board.cards[0]!.title);
    expect(within(open).queryByRole("menuitem", { name: /Hand to the assistant/ })).toBeNull();
    await userEvent.keyboard("{Escape}");
    const asked = within(screen.getByRole("region", { name: "Needs you" })).getByRole("article", { name: "Choose the axis" });
    expect(within(asked).getByText(/stopped without marking this card done/)).toBeInTheDocument();
    expect(within(asked).getByText("Your answer sends it back to the assistant, in the same chat.")).toBeInTheDocument();
  });

  it("with the pickup paused for anything but the person, the answer line does not promise the assistant goes on, and a waiting card says the pickup is paused", async () => {
    const paused = { ...board, cards: [...board.cards, card("c-held", "Label the axes", { status: "next", position: 2, nextBy: "person", queued: { mine: true, at: "2026-12-06T10:00:00Z", paused: true } })] };
    mockApi((path) => (path === "/api/projects/p1/cards" ? paused : api(on({ status: "paused", pausedReason: "idle" }))(path)), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    const held = await within(await screen.findByRole("region", { name: "Up next" })).findByRole("article", { name: "Label the axes" });
    expect(within(held).getByText("Waiting for your pickup, which is paused")).toBeInTheDocument();
    const asked = within(screen.getByRole("region", { name: "Needs you" })).getByRole("article", { name: "Choose the axis" });
    expect(within(asked).queryByText("Your answer sends it back to the assistant, in the same chat.")).toBeNull();
  });

  it("an answer says where the card went, from the card the server sent back", () => {
    expect(answeredWords(card("a", "x", { status: "next", queued: { mine: true, at: "2026-12-06T10:00:00Z" } }))).toBe("Answered; the assistant goes on with it");
    expect(answeredWords(card("a", "x", { status: "next", queued: { mine: true, at: "2026-12-06T10:00:00Z", paused: true }, progress: "Answered. Your pickup for this board is paused: resume it to go on, or take the card." }))).toBe("Answered; the card is back in Up next");
    expect(answeredWords(card("a", "x", { status: "doing" }))).toBe("Answered; the card is back in Now");
  });

  it("handing over a card someone else is on asks first, naming them", async () => {
    const taken = { ...board, cards: [...board.cards, card("c-ben", "Check the units twice", { status: "doing", position: 1, worker: "person", workerUser: { id: "u2", name: "Ben" } })] };
    const calls = mockApi((path) => (path === "/api/projects/p1/cards" ? taken : api(on())(path)), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    await screen.findByText("On its own");
    const open = await menu("Check the units twice");
    await userEvent.click(within(open).getByRole("menuitem", { name: /Hand to the assistant/ }));
    const ask = await screen.findByRole("alertdialog", { name: "Hand this card to the assistant?" });
    expect(within(ask).getByText(/Ben is on “Check the units twice”/)).toBeInTheDocument();
    expect(calls.some((c) => c.path.endsWith("/hand"))).toBe(false);
    await userEvent.click(within(ask).getByRole("button", { name: "Hand it over" }));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/projects/p1/cards/c-ben/hand" && c.method === "POST")).toBe(true));
  });

  it("paused for failures says why; ended offers Renew", async () => {
    mockApi(api(on({ status: "paused", pausedReason: "failures" })), { routines: true });
    const { unmount } = renderPage(<ProjectBoard />, { user: { role: "user" } });
    expect(await screen.findByRole("button", { name: "Pickup by the assistant: Paused. Three runs in a row failed" })).toBeInTheDocument();
    unmount();
    const calls = mockApi(api(on({ status: "ended" })), { routines: true });
    renderPage(<ProjectBoard />, { user: { role: "user" } });
    await userEvent.click(await screen.findByRole("button", { name: "Renew" }));
    await waitFor(() => expect(calls.some((c) => c.path === "/api/routines/r9/renew" && c.method === "POST")).toBe(true));
  });

  it("the dialog's form reads as the body the server takes", () => {
    const form = new FormData();
    form.set("routine-prompt", "  Figures as PDF. ");
    form.set("routine-model", "m1");
    form.set("routine-kind", "hours");
    form.set("routine-time", "06:00");
    form.set("routine-every", "6");
    form.set("routine-minutes", "20");
    form.set("routine-ends", "2027-01-05");
    form.set("pickup-cards", "3");
    expect(pickupBody(form, ["c2"], [], "Europe/Berlin")).toEqual({
      prompt: "Figures as PDF.",
      model: "m1",
      collectionIds: [],
      connectionsOff: ["c2"],
      workspace: false,
      browser: false,
      schedule: { kind: "hours", time: "06:00", weekday: null, everyHours: 6 },
      timeZone: "Europe/Berlin",
      minutes: 20,
      endsOn: "2027-01-05",
      cardsPerSlot: 3,
    });
  });
});

describe("a board's pickup among the routines", () => {
  it("is listed by its board's name and marked as a board's pickup", async () => {
    mockApi(() => ({ routines: [routine()], limits }), { routines: true });
    renderPage(<RoutinesPage />);
    const row = (await screen.findByRole("link", { name: LONG })).closest("article")!;
    expect(within(row).getByText("Board pickup")).toBeInTheDocument();
    await userEvent.click(within(row).getByRole("button", { name: `Options for ${routine().name}` }));
    expect(await screen.findByRole("menuitem", { name: /Pick up now/ })).toBeInTheDocument();
  });

  it("its page names each run's card, and Edit opens the board's dialog", async () => {
    const detail: RoutineDetail = {
      routine: routine(),
      grants: [],
      runs: [
        { id: "x1", status: "reported", summary: "Marked “Plot the decode sweep” done", waiting: null, byHand: true, startedAt: "2026-12-05T07:02:00Z", endedAt: "2026-12-05T07:09:00Z", seen: true, conversationId: "c8", card: { id: "c-work", title: "Plot the decode sweep" } },
      ],
      more: false,
      limits,
    };
    mockApi((path) => (path === "/api/routines/r9" ? detail : path === "/api/projects/p1/pickup" ? on() : path === "/api/models" ? { models: [{ id: "m1", name: "Model One" }] } : {}), { routines: true });
    renderPage(<RoutinePage id="r9" />);
    expect(await screen.findByRole("heading", { level: 1, name: LONG })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Plot the decode sweep" })).toHaveAttribute("href", "/projects/p1/board");
    expect(screen.getByText("Figures go in figures/ as PDF.")).toBeInTheDocument();
    expect(screen.queryByLabelText("Notes")).toBeNull();
    await userEvent.click(screen.getAllByRole("button", { name: "Edit" })[0]!);
    expect(await screen.findByRole("dialog", { name: "Pickup for this board" })).toBeInTheDocument();
  });
});
