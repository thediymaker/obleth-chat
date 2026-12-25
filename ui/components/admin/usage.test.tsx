import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { mockApi } from "@/components/manage/test-utils";
import { ApiError } from "@/lib/api";
import { UsageTab, UsageView, type UsageState } from "./usage-tab";
import { buckets, limitsLine, purposeCount, purposeName } from "./usage";
import { change } from "./insights";
import { ChangeNote } from "./parts";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));

const counts = (requests: number, totalTokens: number, people = 1) => ({
  requests,
  promptTokens: totalTokens * 0.8,
  completionTokens: totalTokens * 0.2,
  totalTokens,
  errors: 0,
  activeGenerations: 0,
  incompleteUsage: 0,
  reservedTokens: 0,
  people,
});
const data = {
  days: 7,
  start: "2026-10-27T00:00:00Z",
  groups: [{ id: "g1", name: "Lab" }],
  models: ["glm", "gemma"],
  totals: { ...counts(120, 600000, 6), errors: 6, stopped: 13, incompleteUsage: 4, activeGenerations: 2 },
  previous: { ...counts(100, 500000, 5), errors: 2 },
  series: [
    { at: "2026-10-29", ...counts(40, 200000, 4) },
    { at: "2026-11-02", ...counts(80, 400000, 5) },
  ],
  byModel: [
    { name: "glm", ...counts(90, 500000, 5), errors: 6, trend: [0, 0, 200000, 0, 0, 0, 300000] },
    { name: null, ...counts(30, 100000, 2) },
  ],
  byPurpose: [
    { name: "chat", ...counts(80, 550000, 6), stopped: 1 },
    { name: "follow_up", ...counts(30, 40000, 6), errors: 6, stopped: 12 },
    { name: "verdict", ...counts(10, 10000, 1) },
  ],
  splits: {
    model: [
      { name: "glm", tokens: [0, 0, 200000, 0, 0, 0, 300000], requests: [0, 0, 40, 0, 0, 0, 50], errors: [0, 0, 0, 0, 0, 0, 6] },
      { name: null, tokens: [0, 0, 0, 0, 0, 0, 100000], requests: [0, 0, 0, 0, 0, 0, 30], errors: [0, 0, 0, 0, 0, 0, 0] },
    ],
    purpose: [
      { name: "chat", tokens: [0, 0, 200000, 0, 0, 0, 350000], requests: [0, 0, 40, 0, 0, 0, 40], errors: [0, 0, 0, 0, 0, 0, 0] },
      { name: "follow_up", tokens: [0, 0, 0, 0, 0, 0, 40000], requests: [0, 0, 0, 0, 0, 0, 30], errors: [0, 0, 0, 0, 0, 0, 6] },
      { name: "verdict", tokens: [0, 0, 0, 0, 0, 0, 10000], requests: [0, 0, 0, 0, 0, 0, 10], errors: [0, 0, 0, 0, 0, 0, 0] },
    ],
    person: [
      { name: "Ana <i>", tokens: [0, 0, 200000, 0, 0, 0, 200000], requests: [0, 0, 40, 0, 0, 0, 20], errors: [] },
      { name: null, other: 4, tokens: [0, 0, 0, 0, 0, 0, 200000], requests: [0, 0, 0, 0, 0, 0, 60], errors: [] },
    ],
  },
  problems: [{ model: "glm", purpose: "follow_up", errors: 6, requests: 90, lastAt: "2026-11-02T11:00:00Z" }],
  people: [
    {
      id: "p1",
      username: "ana",
      displayName: "Ana <i>",
      enabled: true,
      trend: [0, 0, 200000, 0, 0, 0, 200000],
      lastActive: "2026-11-02T10:00:00Z",
      ...counts(60, 400000),
      today: { requests: 9, totalTokens: 950000, reservedTokens: 0, fraction: 0.95 },
      limits: { dailyRequests: null, dailyTokens: 1000000 },
      override: true,
    },
    {
      id: "p2",
      username: "bo",
      displayName: "Bo",
      enabled: true,
      lastActive: "2026-11-02T12:00:00Z",
      ...counts(60, 200000),
      today: { requests: 1, totalTokens: 10, reservedTokens: 0, fraction: 0 },
      limits: { dailyRequests: null, dailyTokens: null },
    },
  ],
  limits: { dailyRequests: null, dailyTokens: 1000000, concurrentRequests: 3 },
  overrides: 1,
  atLimit: 0,
  nearLimit: 1,
  limited: [{ id: "p1", username: "ana", displayName: "Ana <i>", atLimit: false }],
  mix: {
    enabled: true,
    sessions: 30,
    people: 12,
    tokens: 900,
    minPeople: 5,
    kinds: [
      { name: "research", sessions: 20, tokens: 600 },
      { name: "play", sessions: 10, tokens: 300 },
    ],
    byModel: [{ model: "glm", sessions: 30, tokens: 900, kinds: [{ name: "research", sessions: 20, tokens: 600 }] }],
    heavy: { top: { people: 5, tokens: 600, kinds: [{ name: "research", sessions: 10, tokens: 600 }] }, rest: { people: 7, tokens: 300, kinds: [{ name: "play", sessions: 10, tokens: 300 }] } },
  },
};
const state: UsageState = { days: 7, group: "g1", model: "", query: "", sort: "totalTokens", metric: "tokens", split: "model" };
const on = { setDays: vi.fn(), setGroup: vi.fn(), setModel: vi.fn(), setQuery: vi.fn(), setSort: vi.fn(), setMetric: vi.fn(), setSplit: vi.fn(), editLimits: vi.fn() };
const view = (d: object = data, s: Partial<UsageState> = {}) => render(<UsageView data={d as typeof data} state={{ ...state, ...s }} on={on} />);

test("usage shows totals against the period before, models, people and limits, with names as text", () => {
  const { container } = view();
  expect(container.textContent).toContain("↑ 20% on the 7 days before");
  expect(container.textContent).toContain("5% of requests");
  expect(screen.getByRole("button", { name: "glm" })).toHaveAttribute("title", "Show only this model");
  expect(within(screen.getByTestId("usage-models")).getByText("Earlier chats")).toBeInTheDocument();
  expect(screen.getByText("Suggested follow-ups")).toBeInTheDocument();
  // A name is text, never markup.
  expect(screen.getAllByText("Ana <i>").length).toBeGreaterThan(0);
  expect(screen.getByText("Near limit")).toBeInTheDocument();
  expect(container.querySelector('[data-level="near"]')).not.toBeNull();
  expect(screen.getByText("No daily limit")).toBeInTheDocument();
  expect(screen.getByText("The 5 who used the most")).toBeInTheDocument();
  expect(screen.getByText("Everyone else (7)")).toBeInTheDocument();
  expect(screen.getByRole("group", { name: /^Tokens per day, the last 7 days: 600K in all/ })).toBeInTheDocument();
  expect(container.textContent).toContain("5% of requests, 2 in the 7 days before");
  expect(container.textContent).toContain("4 requests did not report usage. 2 replies are being written now.");
  expect(container.textContent).toContain("Default limits: unlimited requests and 1,000,000 tokens a day, 3 replies at once.");
  expect(container.textContent).toContain("1 person has their own limits.");
});

test("what needs a look tells failures from requests that were only stopped", async () => {
  on.setModel.mockClear();
  const first = view();
  const card = () => screen.getByRole("heading", { name: "What needs a look" }).closest("section")!;
  expect(within(card()).getByRole("heading", { name: "6 follow-up suggestions failed on glm" })).toBeInTheDocument();
  expect(card()).toHaveTextContent("This model had 90 requests in all in the last 7 days. The last failure was");
  expect(card()).toHaveTextContent("13 requests were stopped, not failed");
  expect(card()).toHaveTextContent("12 follow-up suggestions gave way because the person sent their next message first. 1 chat reply stopped before it was finished.");
  await userEvent.click(within(card()).getByRole("button", { name: "Show only this model" }));
  expect(on.setModel).toHaveBeenCalledWith("glm");
  first.unmount();
  // Already on that model, the button has nothing to do.
  const filtered = view(data, { model: "glm" });
  expect(within(card()).queryByRole("button")).toBeNull();
  filtered.unmount();
  view({ ...data, problems: [], totals: { ...data.totals, errors: 0, stopped: 0 } });
  expect(card()).toHaveTextContent("Nothing failed in the last 7 days");
});

test("requests are named by what they were for, also a purpose this page does not know", () => {
  view();
  const card = screen.getByRole("heading", { name: "What requests were for" }).closest("section")!;
  expect(within(card).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["Chat replies80 550K tokens6 people", "Suggested follow-ups30 40K tokens6 people, 6 failed", "Decision checks10 10K tokens1 person"]);
  expect(card).toHaveTextContent("Decision checks are short questions Chat asks a model");
  expect(card).not.toHaveTextContent("Agents are");
  expect(purposeName("paper_review")).toBe("Paper review");
  expect(purposeCount(2, "paper_review")).toBe("2 paper review requests");
  expect(purposeCount(1, null)).toBe("1 request");
});

test("the chart splits by model, purpose or person, and a model has one color everywhere", async () => {
  on.setSplit.mockClear();
  on.setMetric.mockClear();
  const { rerender } = view();
  const rows = () => within(screen.getByTestId("usage-breakdown")).getAllByRole("listitem").map((li) => li.textContent);
  expect(rows()).toEqual(["glm500K83%", "Earlier chats100K17%"]);
  const swatch = () => screen.getByRole("button", { name: "glm" }).previousElementSibling as HTMLElement;
  expect(swatch().style.background).toBe("var(--chart-1)");
  await userEvent.click(within(screen.getByRole("group", { name: "Split by" })).getByRole("button", { name: "Purpose" }));
  expect(on.setSplit).toHaveBeenCalledWith("purpose");
  rerender(<UsageView data={data as never} state={{ ...state, split: "purpose" }} on={on} />);
  expect(rows()[2]).toBe("Decision checks10K2%");
  rerender(<UsageView data={data as never} state={{ ...state, split: "person" }} on={on} />);
  expect(rows()).toEqual(["Ana <i>400K67%", "Other, 4 people200K33%"]);
  // Another model comes first in the next answer: glm keeps its color.
  const next = { ...data, splits: { ...data.splits, model: [{ name: "gemma", tokens: [0, 0, 0, 0, 0, 0, 900000] }, ...data.splits.model] } };
  rerender(<UsageView data={next as never} state={state} on={on} />);
  expect(rows()[0]).toMatch(/^glm/);
  expect(swatch().style.background).toBe("var(--chart-1)");
  // People are counted, so choosing a split there goes back to tokens.
  rerender(<UsageView data={data as never} state={{ ...state, metric: "people" }} on={on} />);
  expect(rows()).toEqual(["Ana <i>2 days", "Other, 4 people1 day"]);
  expect(screen.getByTestId("usage-breakdown")).toHaveTextContent("6 people");
  fireEvent.pointerEnter(screen.getByRole("button", { name: /Oct 29: 4 people/ }), { pointerType: "mouse" });
  expect(rows()).toEqual(["Ana <i>Used Chat", "Other, 4 peopleNo use"]);
  await userEvent.click(within(screen.getByRole("group", { name: "Split by" })).getByRole("button", { name: "Model" }));
  expect(on.setMetric).toHaveBeenCalledWith("tokens");
});

test("the models table shows eight and the rest on request, with what failed in words", async () => {
  const many = Array.from({ length: 11 }, (_, i) => ({ name: `model-${i}`, ...counts(10, 1000 * (11 - i)), errors: i ? 0 : 3 }));
  view({ ...data, byModel: many });
  const table = screen.getByTestId("usage-models");
  expect(within(table).getAllByRole("row")).toHaveLength(9);
  expect(within(table).getAllByRole("row")[1]).toHaveTextContent("3 of 10");
  expect(within(table).getAllByRole("row")[2]).toHaveTextContent("None");
  await userEvent.click(screen.getByRole("button", { name: "Show 3 more" }));
  expect(within(table).getAllByRole("row")).toHaveLength(12);
  await userEvent.click(screen.getByRole("button", { name: "Show fewer" }));
  expect(within(table).getAllByRole("row")).toHaveLength(9);
});

test("an older server's answer still draws the whole of it", () => {
  const { splits: _splits, problems: _problems, ...old } = data;
  view(old);
  expect(within(screen.getByTestId("usage-breakdown")).getByRole("listitem")).toHaveTextContent("All use600K100%");
  expect(screen.getByText("6 requests failed")).toBeInTheDocument();
  view({ start: data.start });
  expect(screen.getAllByText("Nothing failed in the last 7 days").length).toBe(1);
});

test("people sort by tokens by default, and by last use on request", () => {
  const order = () => within(screen.getByTestId("usage-people")).getAllByText(/^(ana|bo)$/).map((n) => n.textContent);
  const first = view();
  expect(order()).toEqual(["ana", "bo"]);
  first.unmount();
  view(data, { sort: "lastActive" });
  expect(order()).toEqual(["bo", "ana"]);
});

test("usage explains when Insights are off or the group is too small", () => {
  const text = (d: object) => {
    const { container, unmount } = view(d);
    const t = container.textContent;
    unmount();
    return t;
  };
  expect(text({ ...data, mix: { enabled: false } })).toContain("Turn on Insights");
  expect(text({ ...data, mix: { enabled: true, tooFew: true, people: 2, minPeople: 5 } })).toContain("2 people in the last 7 days. Kinds of use show from 5 people");
  expect(text({ ...data, mix: { ...data.mix, heavy: undefined } })).toContain("shows once 10 people");
  expect(text({ ...data, people: [] })).toContain("Nobody used Chat");
  expect(text({ ...data, limited: [] })).toContain("Nobody is near a daily limit today");
});

test("every day or hour of the period is drawn, with zeros where nothing was used", () => {
  const days = buckets(data.series, 7, data.start);
  expect(days).toHaveLength(7);
  expect(days[2]!.requests).toBe(40);
  expect(days[0]!.requests).toBe(0);
  expect(days[6]!.key).toBe("2026-11-02");
  const hours = buckets([{ at: "2026-11-02T13", requests: 3 }], 1, "2026-11-02T00:00:00Z");
  expect(hours).toHaveLength(24);
  expect(hours[13]!.requests).toBe(3);
  expect(hours[13]!.label).toBe("13:00");
  view(data, { metric: "people" });
  // Six people in all: nobody is counted once per day.
  expect(screen.getByRole("group", { name: "People per day, the last 7 days: 6 in all, most on Nov 2 with 5" })).toBeInTheDocument();
  expect(change(5, 0, 7)).toBeNull();
  expect(render(<ChangeNote change={change(90, 100, 1)} />).container).toHaveTextContent("↓ 10% on yesterday");
  expect(render(<ChangeNote change={change(100, 100, 7)} />).container).toHaveTextContent("Same as the 7 days before");
});

test("the default limits read as one line", () => {
  expect(limitsLine({ concurrentRequests: 12 })).toBe("unlimited requests and tokens a day, 12 replies at once");
  expect(limitsLine({ dailyRequests: 1, dailyTokens: null, concurrentRequests: 1 })).toBe("1 request and unlimited tokens a day, 1 reply at once");
});

test("an overview that took too long is not asked for again, and says what to do", async () => {
  const slow = new ApiError("Reading the usage took too long. Choose a shorter period.", 503);
  const calls = mockApi((path) => (path.startsWith("/api/admin/usage/overview") ? slow : {}));
  // The page asks for most things a second time, as the app's client does.
  const client = new QueryClient({ defaultOptions: { queries: { retry: 1, retryDelay: 0 } } });
  render(
    <QueryClientProvider client={client}>
      <UsageTab />
    </QueryClientProvider>,
  );
  await screen.findByText(/Choose a shorter period/);
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(calls.filter((c) => c.path.startsWith("/api/admin/usage/overview"))).toHaveLength(1);
});
