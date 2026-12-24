import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/api", async (original) => ({ ...(await original<object>()), api: { request: vi.fn() } }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
import { api } from "@/lib/api";
import type { AppPage, AppRun } from "./api";
import { AppFormPage, runTitle, valuesOf } from "./app-form";
import { took } from "./run-parts";

const request = api.request as unknown as ReturnType<typeof vi.fn>;
const place = { collection: "c1", path: "/data/run-7/", name: "Campus storage" };
const app: AppPage = {
  id: "k7f3q2xm",
  name: "Reduce a run",
  slug: "reduce-a-run",
  description: "Copies a run and summarises it.",
  version: 3,
  publishedAt: null,
  message: "sample_id",
  history: false,
  missing: ["data"],
  form: true,
  globus: true,
  inputs: [
    { name: "data", type: "folder", required: true, description: "The run’s folder" },
    { name: "sample_id", type: "text", required: true },
    { name: "energy", type: "number" },
  ],
  projectId: null,
};
let runs: AppRun[];
let detail: AppRun;
let started: unknown[];

beforeEach(() => {
  runs = [];
  started = [];
  request.mockReset();
  request.mockImplementation(async (path: string, options: { method?: string; body?: unknown } = {}) => {
    if (path === "/api/apps/k7f3q2xm/mine" && options.method === "POST") {
      started.push(options.body);
      runs = [detail];
      return { runId: detail.id };
    }
    if (path === "/api/apps/k7f3q2xm/mine") return { runs };
    if (path === `/api/apps/k7f3q2xm/mine/${detail.id}/stop`) {
      detail = { ...detail, status: "failed", error: "Stopped", now: null };
      return null;
    }
    if (path === `/api/apps/k7f3q2xm/mine/${detail.id}`) return { run: detail };
    if (path.startsWith("/api/globus/collections?")) return { collections: [{ id: "c1", name: "Campus storage", kind: "Mapped collection" }] };
    if (path.startsWith("/api/globus/collections/c1/folder"))
      return { folder: { collection: { id: "c1", name: "Campus storage" }, path: "/data/run-7/", entries: [{ name: "a.csv", type: "file", size: 10, modified: "" }], offset: 0, more: 0 } };
    throw new Error(`unexpected ${path}`);
  });
  detail = { id: "r1", trigger: "form", version: 3, status: "running", error: null, startedAt: new Date().toISOString(), ms: null, inputs: { data: place, sample_id: "S-12" }, trace: [], now: { id: "copy", type: "copy_files", title: "Copy to scratch" }, transfers: [] };
});
const show = () =>
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <AppFormPage app={app} />
    </QueryClientProvider>,
  );

describe("an app's form page", () => {
  it("picks a folder, starts a run and follows it; Stop ends it", async () => {
    show();
    expect(await screen.findByText("None yet.")).toBeInTheDocument();
    expect(screen.getByText("The run’s folder")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Run" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Data is needed");
    expect(started).toHaveLength(0);
    await userEvent.click(screen.getByRole("button", { name: "Data" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(await within(dialog).findByRole("button", { name: /Campus storage/ }));
    await within(dialog).findByText("a.csv");
    await userEvent.click(within(dialog).getByRole("button", { name: "Choose this folder" }));
    expect(screen.getByText("/data/run-7/")).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText("Sample id"), "S-12");
    await userEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => expect(started).toEqual([{ inputs: { data: place, sample_id: "S-12" } }]));
    expect(await screen.findByText("Copy to scratch")).toBeInTheDocument();
    expect(screen.getByText("run-7 · S-12")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(await screen.findByText("Stopped")).toBeInTheDocument();
  });

  it("opens the run under way by itself and shows what Globus needs", async () => {
    detail.now = { ...detail.now!, waiting: "Globus needs your consent", need: { reason: "consent", scopes: ["s"], parameters: {}, message: "", collections: [{ id: "c1", name: "Campus storage" }] } as never };
    runs = [detail];
    show();
    expect(await screen.findByText("Globus needs you")).toBeInTheDocument();
    expect(screen.getByText(/The run then goes on by itself/)).toBeInTheDocument();
  });

  it("shows an answer field by field and fills the form from an earlier run", async () => {
    detail = { ...detail, status: "completed", now: null, ms: 8_100_000, output: { summary: "All **good**", saved_to: place }, trace: [{ id: "copy", type: "copy_files", title: "Copy to scratch", ok: true, ms: 7_800_000 } as never] };
    runs = [detail];
    show();
    await userEvent.click(await screen.findByRole("button", { name: /S-12/ }));
    expect(await screen.findByText("good")).toBeInTheDocument();
    expect(screen.getByText("Saved to")).toBeInTheDocument();
    expect(screen.getByText("/data/run-7/ on Campus storage")).toBeInTheDocument();
    expect(screen.getByText("2 h 10 min")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Fill the form/ }));
    expect(screen.getByLabelText("Sample id")).toHaveValue("S-12");
  });

  it("reads runs and times in words", () => {
    expect(valuesOf(app.inputs, { data: place, energy: 12, gone: 1 })).toEqual({ data: place, energy: "12" });
    expect(runTitle(app.inputs, { data: place, sample_id: "", energy: 12 })).toBe("run-7 · 12");
    expect([took(80), took(12_000), took(300_000), took(7_200_000)]).toEqual(["80 ms", "12 s", "5 min", "2 h"]);
  });
});
