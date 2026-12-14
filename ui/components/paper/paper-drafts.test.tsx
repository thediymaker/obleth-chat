// The person's unsaved text through file switches, failed writes and slow answers,
// against a stand-in server that keeps drafts with their revisions as the API does.
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { fakeStore } from "@/components/workspace/test-store";
import { chatDraft } from "@/lib/chat/chat-draft";
import { ApiError, type RequestOptions } from "@/lib/api";
import type { FileDetail, Paper, PaperDetail } from "./api";
import { ProjectPaper, unkept } from "./paper-page";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("@/components/chat/chat-provider", () => import("@/components/workspace/test-store"));
vi.mock("next/navigation", () => ({ useRouter: () => ({ push: vi.fn(), replace: vi.fn() }), usePathname: () => "/projects/p1/paper" }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("next/dynamic", async () => {
  const React = await import("react");
  return {
    default: (loader: () => Promise<React.ComponentType<any>>) => {
      const Lazy = React.lazy(async () => ({ default: await loader() }));
      return (props: any) => React.createElement(React.Suspense, { fallback: null }, React.createElement(Lazy, props));
    },
  };
});
vi.mock("./editor", () => ({
  PaperEditor: (props: any) => {
    if (props.handle) props.handle.current = { jump() {}, select() {}, cursor: () => 0, edit: (t: string) => props.onChange(t) };
    return <textarea aria-label={props.label} value={props.value} readOnly={props.readOnly} onChange={(e) => props.onChange(e.target.value)} />;
  },
}));
vi.mock("./pdf-view", () => ({ PdfView: () => <div /> }));
vi.mock("./marp-view", () => ({ MarpView: () => <div /> }));

const paper: Paper = { id: "pa1", projectId: "p1", kind: "paper", format: null, title: "T", folder: "paper", mainFile: "main.tex", mainPath: "paper/main.tex", template: "acm", createdBy: { id: "u1", name: "Ana" }, createdAt: "x", updatedAt: "x" };
const SHA = "a".repeat(40);
const MAIN = "\\documentclass{article}\n\\begin{document}\nWords.\n\\end{document}\n";
const BIB = "@book{x,}\n";
const detail = (): PaperDetail =>
  ({ paper, main: { sha: SHA, commits: 1 }, drafts: [], others: [], build: null, mainPdf: null, canBuild: { ok: true, reason: null }, files: [{ path: "paper/main.tex", size: 10, kind: "text" }, { path: "paper/refs.bib", size: 10, kind: "text" }], filesAt: SHA }) as any;

/** Drafts with revisions; a write over an older revision is refused, as keep_draft does. */
function server({ fail = () => false, hold }: { fail?: () => boolean; hold?: () => Promise<void> } = {}) {
  const drafts: Record<string, { content: string; rev: string }> = {};
  let n = 0;
  const file = (path: string, content: string): FileDetail =>
    ({ path, kind: "text", main: { sha: SHA, exists: true, size: content.length, content, binary: false }, draft: drafts[path] ? { content: drafts[path]!.content, base: SHA, updatedAt: drafts[path]!.rev } : null, base: null }) as any;
  const calls = mockApi(async (path: string, o: RequestOptions) => {
    if (path === "/api/projects/p1/papers") return { papers: [paper], limit: 10, templates: [], decks: [] };
    if (path === "/api/projects/p1/papers/pa1" || path === "/api/projects/p1/papers/pa1/state") return detail();
    if (path.startsWith("/api/projects/p1/papers/pa1/file?path=")) {
      const p = decodeURIComponent(path.split("path=")[1]!);
      return file(p, p.endsWith("main.tex") ? MAIN : BIB);
    }
    if (path === "/api/projects/p1/papers/pa1/comments") return { comments: [] };
    if (path === "/api/projects/p1/papers/pa1/numbers") return { available: false };
    if (path === "/api/projects/p1/papers/pa1/draft" && o.method === "PUT") {
      if (hold) await hold();
      if (fail()) return new Error("Simulated 503");
      const b = o.body as any;
      const stored = drafts[b.path];
      if (stored && stored.rev !== b.revision) return new ApiError("Changed in another tab", 409, "draft_changed");
      drafts[b.path] = { content: b.content, rev: `2026-12-12T10:00:00.${String(++n).padStart(6, "0")}Z` };
      return { draft: { path: b.path, base: SHA, updatedAt: drafts[b.path]!.rev } };
    }
    return {};
  });
  return { calls, drafts };
}
const nav = () => screen.getAllByRole("navigation", { name: "Files and outline" })[0]!;
const puts = (calls: any[]) => calls.filter((c) => c.path.endsWith("/draft") && c.method === "PUT");
const editor = (path: string) => screen.findByLabelText(`Text of ${path}`) as Promise<HTMLTextAreaElement>;

beforeEach(() => {
  fakeStore();
  chatDraft.reset();
  unkept.clear();
});

describe("the person's unsaved text", () => {
  it("shows a kept draft again after switching files, and the next edit adds to it", async () => {
    const { calls, drafts } = server();
    renderPage(<ProjectPaper projectId="p1" />);
    fireEvent.change(await editor("paper/main.tex"), { target: { value: MAIN + "PARAGRAPH\n" } });
    await waitFor(() => expect(puts(calls)).toHaveLength(1), { timeout: 3000 });
    await waitFor(() => expect(screen.queryByText(/keeping/)).toBeNull());
    fireEvent.click(within(nav()).getByText("refs.bib"));
    expect(await editor("paper/refs.bib")).toHaveValue(BIB);
    fireEvent.click(within(nav()).getByText("main.tex"));
    const back = await editor("paper/main.tex");
    expect(back).toHaveValue(MAIN + "PARAGRAPH\n");
    fireEvent.change(back, { target: { value: MAIN + "PARAGRAPH\nNEXT\n" } });
    await waitFor(() => expect(puts(calls)).toHaveLength(2), { timeout: 3000 });
    await waitFor(() => expect(drafts["paper/main.tex"]?.content).toBe(MAIN + "PARAGRAPH\nNEXT\n"));
    expect((puts(calls)[1]!.body as any).revision).toBe("2026-12-12T10:00:00.000001Z");
  }, 20000);

  it("sends one write at a time, each over the revision the last one stored", async () => {
    let release: () => void = () => {};
    const { calls, drafts } = server({ hold: () => new Promise<void>((r) => (release = r)) });
    renderPage(<ProjectPaper projectId="p1" />);
    const ed = await editor("paper/main.tex");
    fireEvent.change(ed, { target: { value: MAIN + "one\n" } });
    await waitFor(() => expect(puts(calls)).toHaveLength(1), { timeout: 3000 });
    // More typing while the first write is unanswered; its own write waits its turn.
    fireEvent.change(ed, { target: { value: MAIN + "one\ntwo\n" } });
    await new Promise((r) => setTimeout(r, 1200));
    expect(puts(calls)).toHaveLength(1);
    release();
    await waitFor(() => expect(puts(calls)).toHaveLength(2), { timeout: 3000 });
    release();
    await waitFor(() => expect(drafts["paper/main.tex"]?.content).toBe(MAIN + "one\ntwo\n"));
    expect(puts(calls).map((c) => (c.body as any).revision)).toEqual([null, "2026-12-12T10:00:00.000001Z"]);
  }, 20000);
});

describe("a write the server does not take", () => {
  it("keeps the text on screen, with a way to try again, and lets nothing switch, save or build over it", async () => {
    let down = true;
    const { calls, drafts } = server({ fail: () => down });
    renderPage(<ProjectPaper projectId="p1" />);
    fireEvent.change(await editor("paper/main.tex"), { target: { value: MAIN + "UNKEPT\n" } });
    await waitFor(() => expect(puts(calls)).toHaveLength(1), { timeout: 3000 });
    expect(await screen.findByRole("alert")).toHaveTextContent(/changes to main.tex are not kept yet/);
    fireEvent.click(within(nav()).getByText("refs.bib"));
    await waitFor(() => expect(puts(calls)).toHaveLength(2));
    await new Promise((r) => setTimeout(r, 100));
    expect(screen.queryByLabelText("Text of paper/refs.bib")).toBeNull();
    expect(await editor("paper/main.tex")).toHaveValue(MAIN + "UNKEPT\n");
    fireEvent.click(screen.getByRole("button", { name: /Build/ }));
    await waitFor(() => expect(puts(calls)).toHaveLength(3));
    await new Promise((r) => setTimeout(r, 100));
    expect(calls.some((c) => c.path.endsWith("/build") || c.path.endsWith("/save"))).toBe(false);

    down = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(drafts["paper/main.tex"]?.content).toBe(MAIN + "UNKEPT\n"));
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    fireEvent.click(within(nav()).getByText("refs.bib"));
    expect(await editor("paper/refs.bib")).toHaveValue(BIB);
    fireEvent.click(within(nav()).getByText("main.tex"));
    expect(await editor("paper/main.tex")).toHaveValue(MAIN + "UNKEPT\n");
  }, 20000);

  it("holds text left unkept when the paper closes, and keeps it when the paper opens again", async () => {
    let down = true;
    const { calls, drafts } = server({ fail: () => down });
    const first = renderPage(<ProjectPaper projectId="p1" />);
    fireEvent.change(await editor("paper/main.tex"), { target: { value: MAIN + "HELD\n" } });
    await waitFor(() => expect(puts(calls)).toHaveLength(1), { timeout: 3000 });
    first.unmount();
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await editor("paper/main.tex")).toHaveValue(MAIN + "HELD\n");
    expect(drafts["paper/main.tex"]).toBeUndefined();
    down = false;
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
    await waitFor(() => expect(drafts["paper/main.tex"]?.content).toBe(MAIN + "HELD\n"));
  }, 20000);

  it("after a newer draft from another tab, keeps this text only when the person says so", async () => {
    const { calls, drafts } = server();
    renderPage(<ProjectPaper projectId="p1" />);
    const ed = await editor("paper/main.tex");
    drafts["paper/main.tex"] = { content: MAIN + "OTHER TAB\n", rev: "2026-12-12T09:00:00.000000Z" };
    fireEvent.change(ed, { target: { value: MAIN + "THIS TAB\n" } });
    await waitFor(() => expect(puts(calls)).toHaveLength(1), { timeout: 3000 });
    expect(await screen.findByRole("alert")).toHaveTextContent(/changed in another tab or window/);
    expect(drafts["paper/main.tex"]?.content).toBe(MAIN + "OTHER TAB\n");
    fireEvent.click(screen.getByRole("button", { name: "Keep this text" }));
    await waitFor(() => expect(drafts["paper/main.tex"]?.content).toBe(MAIN + "THIS TAB\n"));
    expect(puts(calls).at(-1)?.body).toMatchObject({ revision: "2026-12-12T09:00:00.000000Z" });
  }, 20000);
});
