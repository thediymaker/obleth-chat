import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { fakeStore } from "@/components/workspace/test-store";
import { chatDraft } from "@/lib/chat/chat-draft";
import { ApiError, type RequestOptions } from "@/lib/api";
import type { Comment, FileDetail, NumberItem, Numbers, Paper, PaperDetail } from "./api";
import { ProjectPaper } from "./paper-page";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("@/components/chat/chat-provider", () => import("@/components/workspace/test-store"));
const push = vi.fn();
vi.mock("next/navigation", () => ({ useRouter: () => ({ push, replace: vi.fn() }), usePathname: () => "/projects/p1/paper" }));
vi.mock("sonner", () => ({ toast: vi.fn() }));
// The editor and the PDF load with next/dynamic; here they load at once, as stand-ins.
vi.mock("next/dynamic", async () => {
  const React = await import("react");
  return {
    default: (loader: () => Promise<React.ComponentType<any>>) => {
      const Lazy = React.lazy(async () => ({ default: await loader() }));
      return (props: any) => React.createElement(React.Suspense, { fallback: null }, React.createElement(Lazy, props));
    },
  };
});
let cursorAt = 0;
vi.mock("./editor", () => ({
  PaperEditor: (props: any) => {
    // As the editor offers it: an edit goes in as typing would.
    if (props.handle) props.handle.current = { jump() {}, select() {}, cursor: () => cursorAt, edit: (text: string) => props.onChange(text) };
    return (
      <div>
        <textarea aria-label={props.label} value={props.value} readOnly={props.readOnly} onChange={(e) => props.onChange(e.target.value)} />
        <span data-testid="problems">{props.problems.map((p: any) => `${p.severity}@${p.line}`).join(",")}</span>
        <span data-testid="marks">{props.marks.map((m: any) => m.id).join(",")}</span>
        <span data-testid="line-marks">{props.lineMarks.map((m: any) => `${m.line}${m.look ? "!" : ""}`).join(",")}</span>
        <span data-testid="language">{props.language}</span>
        <button type="button" onClick={() => props.onSelect({ from: 0, to: 14, text: "\\documentclass", fromLine: 1, toLine: 1 })}>
          select first words
        </button>
      </div>
    );
  },
}));
vi.mock("./pdf-view", () => ({ PdfView: (props: any) => <div data-testid="pdf">{props.url}</div> }));
vi.mock("./marp-view", () => ({ MarpView: (props: any) => <div data-testid="slides">{props.text}</div> }));

const paper: Paper = {
  id: "pa1",
  projectId: "p1",
  kind: "paper",
  format: null,
  title: "Decode throughput",
  folder: "paper",
  mainFile: "main.tex",
  mainPath: "paper/main.tex",
  template: "acm",
  createdBy: { id: "u1", name: "Ana" },
  createdAt: "2026-12-01T10:00:00Z",
  updatedAt: "2026-12-01T10:00:00Z",
};
const SHA = "a".repeat(40);
const MAIN = "\\documentclass{article}\n\\begin{document}\n\\section{Introduction}\nWords here.\n\\section{Results}\n\\end{document}\n";

function state(rest: Partial<PaperDetail> = {}): PaperDetail {
  return {
    paper,
    main: { sha: SHA, commits: 3 },
    drafts: [],
    others: [],
    build: {
      status: "done",
      waiting: false,
      finishedAt: new Date(Date.now() - 12_000).toISOString(),
      pages: 8,
      problems: [],
      pdf: true,
      pdfAt: "2026-12-06T10:00:00Z",
      drafts: false,
    },
    mainPdf: null,
    canBuild: { ok: true, reason: null },
    files: [
      { path: "paper/main.tex", size: 100, kind: "text" },
      { path: "paper/refs.bib", size: 10, kind: "text" },
      { path: "paper/figures/plot.png", size: 1000, kind: "figure" },
    ],
    filesAt: SHA,
    ...rest,
  };
}
const file = (path: string, content: string, rest: Partial<FileDetail> = {}): FileDetail => ({
  path,
  kind: "text",
  main: { sha: SHA, exists: true, size: content.length, content, binary: false },
  draft: null,
  base: null,
  ...rest,
});
const comment = (rest: Partial<Comment>): Comment => ({
  id: "c1",
  parentId: null,
  path: "paper/main.tex",
  quote: "Words here",
  prefix: "",
  suffix: "",
  position: 0,
  line: 4,
  body: "Say which words.",
  madeBy: "person",
  author: { id: "u2", name: "Ben" },
  mine: false,
  createdAt: "2026-12-06T10:00:00Z",
  editedAt: null,
  resolvedBy: null,
  resolvedAt: null,
  ...rest,
});

interface Setup {
  papers?: Paper[];
  detail?: PaperDetail;
  files?: Record<string, FileDetail>;
  comments?: Comment[];
  save?: unknown;
  numbers?: Numbers;
  features?: Record<string, boolean>;
  remove?: (path: string) => unknown;
}
function setup({ papers = [paper], detail = state(), files = {}, comments = [], save, numbers = { available: false }, features = {}, remove }: Setup = {}) {
  const all: Record<string, FileDetail> = { "paper/main.tex": file("paper/main.tex", MAIN), "paper/refs.bib": file("paper/refs.bib", "@book{x,}\n"), ...files };
  return mockApi((path: string, options: RequestOptions) => {
    if (path === "/api/projects/p1/papers" && options.method === "POST") return { paper };
    if (path === "/api/projects/p1/papers") return { papers, limit: 10, templates: [], decks: [] };
    if (remove && options.method === "DELETE" && path.startsWith("/api/projects/p1/papers/pa1?")) return remove(path);
    if (path === "/api/projects/p1/papers/pa1" || path === "/api/projects/p1/papers/pa1/state") return detail;
    if (path.startsWith("/api/projects/p1/papers/pa1/file?path=")) return all[decodeURIComponent(path.split("path=")[1]!)] ?? file("x", "");
    if (path === "/api/projects/p1/papers/pa1/files") return { files: (options.body as { paths: string[] }).paths.map((p) => all[p] ?? file(p, "")) };
    if (path === "/api/projects/p1/papers/pa1/comments") return { comments };
    if (path === "/api/projects/p1/papers/pa1/numbers") return numbers;
    if (path === "/api/projects/p1/papers/pa1/save") return save ?? { state: "saved", main: SHA, saved: ["paper/main.tex"], message: "Update paper/main.tex" };
    if (path === "/api/projects/p1/papers/pa1/draft") return { draft: { path: "paper/main.tex", base: SHA, updatedAt: "now" } };
    if (path === "/api/projects/p1/papers/pa1/build") return detail;
    if (path === "/api/projects/p1/code/files") return { files: [{ path: "notes/report.tex" }, { path: "src/run.py" }] };
    return {};
  }, features);
}

let store: ReturnType<typeof fakeStore>;
beforeEach(() => {
  store = fakeStore();
  push.mockClear();
  chatDraft.reset();
});

describe("the Paper tab", () => {
  it("starts a paper from a template or from a file already in the project", async () => {
    const calls = setup({ papers: [] });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("No paper or slides yet")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Start a paper/ }));
    const dialog = await screen.findByRole("dialog");
    for (const name of ["Plain article", "ACM conference paper", "IEEE conference paper", "Use files already in the project"]) expect(within(dialog).getByText(name)).toBeInTheDocument();
    await userEvent.click(within(dialog).getByText("ACM conference paper"));
    await userEvent.click(within(dialog).getByRole("button", { name: "Start the paper" }));
    await waitFor(() => expect(calls.find((c) => c.method === "POST")?.body).toEqual({ title: "Paper", kind: "paper", template: "acm" }));
  });

  it("opens the paper a link names, as a chat's card does", async () => {
    window.history.replaceState({}, "", "/projects/p1/paper?paper=pa1");
    try {
      const calls = setup({ papers: [{ ...paper, id: "pa0", title: "An earlier one", folder: "old", mainPath: "old/main.tex" }, paper] });
      renderPage(<ProjectPaper projectId="p1" />);
      expect(await screen.findByLabelText("Text of paper/main.tex")).toHaveValue(MAIN);
      expect(calls.some((c) => c.path.startsWith("/api/projects/p1/papers/pa0"))).toBe(false);
    } finally {
      window.history.replaceState({}, "", "/");
    }
  });

  it("shows the build, the files, the outline and the PDF", async () => {
    setup();
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText(/Built \d+ s ago · 8 pages · no errors/)).toBeInTheDocument();
    const nav = screen.getAllByRole("navigation", { name: "Files and outline" })[0]!;
    expect(within(nav).getByText("main.tex")).toBeInTheDocument();
    expect(within(nav).getByText("figures/plot.png").closest("button")).toBeDisabled();
    expect(await within(nav).findByRole("button", { name: "Results" })).toBeInTheDocument();
    expect(screen.getByTestId("pdf")).toHaveTextContent("/api/projects/p1/papers/pa1/pdf?build=mine");
    expect(await screen.findByLabelText("Text of paper/main.tex")).toHaveValue(MAIN);
  });

  it("reads the outline's other files in one request", async () => {
    const calls = setup({
      detail: state({ files: [...state().files, { path: "paper/intro.tex", size: 30, kind: "text" }, { path: "paper/method.tex", size: 30, kind: "text" }] }),
      files: {
        "paper/main.tex": file("paper/main.tex", MAIN.replace("\\section{Results}", "\\input{intro}\n\\input{method}\n\\section{Results}")),
        "paper/intro.tex": file("paper/intro.tex", "\\section{Background}\n"),
        "paper/method.tex": file("paper/method.tex", "\\section{Method}\n"),
      },
    });
    renderPage(<ProjectPaper projectId="p1" />);
    expect((await screen.findAllByRole("button", { name: "Method" })).length).toBeGreaterThan(0);
    expect(screen.getAllByRole("button", { name: "Background" }).length).toBeGreaterThan(0);
    const reads = calls.filter((c) => c.path.endsWith("/files"));
    expect(reads.length).toBeGreaterThan(0);
    expect(reads).toHaveLength(1);
    expect(reads[0]!.body).toEqual({ paths: ["paper/main.tex", "paper/intro.tex", "paper/method.tex"] });
    expect(calls.filter((c) => c.path.includes("/file?path=paper%2Fintro") || c.path.includes("/file?path=paper/intro"))).toHaveLength(0);
  });

  it("keeps typing as a draft from the main it began with, and counts it for Save", async () => {
    const calls = setup();
    renderPage(<ProjectPaper projectId="p1" />);
    const editor = await screen.findByLabelText("Text of paper/main.tex");
    fireEvent.change(editor, { target: { value: MAIN + "More.\n" } });
    expect(await screen.findByRole("button", { name: "Save (1)" })).toBeEnabled();
    await waitFor(() => expect(calls.find((c) => c.path.endsWith("/draft"))?.body).toEqual({ path: "paper/main.tex", base: SHA, content: MAIN + "More.\n", revision: null }), { timeout: 3000 });
  });

  it("says quietly who else has unsaved changes, and when main moved under a draft", async () => {
    setup({
      detail: state({ main: { sha: "b".repeat(40), commits: 4 }, others: [{ path: "paper/main.tex", person: { id: "u3", name: "Maria" }, updatedAt: "2026-12-06T10:00:00Z" }], drafts: [{ path: "paper/main.tex", base: SHA, updatedAt: "x", bytes: 10 }] }),
      files: { "paper/main.tex": file("paper/main.tex", MAIN, { main: { sha: "b".repeat(40), exists: true, content: MAIN }, draft: { content: MAIN + "Mine\n", base: SHA, updatedAt: "x" }, base: { sha: SHA, content: MAIN } }) },
    });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("Maria has unsaved changes here")).toBeInTheDocument();
    expect(await screen.findByText(/Main has moved since you began this file/)).toBeInTheDocument();
    expect(await screen.findByLabelText("Text of paper/main.tex")).toHaveValue(MAIN + "Mine\n");
  });

  it("lists build problems and marks them on their lines", async () => {
    setup({ detail: state({ build: { status: "failed", waiting: false, problems: [{ file: "main.tex", path: "paper/main.tex", line: 4, severity: "error", message: "Undefined control sequence" }], pdf: false, error: null } }) });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("Build failed · 1 error")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /1 error/ }));
    expect(screen.getByText("Undefined control sequence")).toBeInTheDocument();
    expect(await screen.findByTestId("problems")).toHaveTextContent("error@4");
  });

  it("opens the end of a failed build's log from the problems area, scrolling inside its box", async () => {
    const LONG = "! LaTeX Error: File `a-very-long-package-name-that-does-not-exist-anywhere-on-this-system-at-all.sty' not found.".repeat(3);
    setup({ detail: state({ build: { status: "failed", waiting: false, problems: [], pdf: false, error: "The build failed. Its log says why", logTail: `This is pdfTeX\n${LONG}\nNo pages of output.` } }) });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("The build failed. Its log says why")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Log of main’s build/ })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: /Log of your build/ }));
    const log = screen.getByLabelText("Log of your build");
    expect(log.tagName).toBe("PRE");
    expect(log.textContent).toContain("No pages of output.");
    expect(log.className).toMatch(/overflow-auto/);
    expect(log.className).toMatch(/max-h-64/);
    expect(log.className).toMatch(/whitespace-pre-wrap/);
    expect(log.className).toMatch(/overflow-wrap:anywhere/);
    await userEvent.click(screen.getByRole("button", { name: /Log of your build/ }));
    expect(screen.queryByLabelText("Log of your build")).toBeNull();
  });

  it("offers the log of main's build to someone who reads main's PDF, and of a build that worked", async () => {
    setup({ detail: state({ build: { ...state().build!, logTail: "Output written on main.pdf (8 pages)." }, mainPdf: { bytes: 10, pages: 8, mainSha: SHA, builtBy: "Ana", builtAt: "2026-12-06T10:00:00Z", logTail: "Latexmk: All targets are up-to-date" }, canBuild: { ok: false, reason: null } }) });
    renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: /Log of main’s build/ }));
    expect(screen.getByLabelText("Log of main’s build").textContent).toBe("Latexmk: All targets are up-to-date");
    await userEvent.click(screen.getByRole("button", { name: /Log of your build/ }));
    expect(screen.getByLabelText("Log of your build").textContent).toBe("Output written on main.pdf (8 pages).");
    expect(screen.queryByLabelText("Log of main’s build")).toBeNull();
  });

  it("offers no log while a build runs and none has finished", async () => {
    setup({ detail: state({ build: { status: "running", waiting: false, problems: [], pdf: false } }) });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByLabelText("Text of paper/main.tex")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Log of/ })).toBeNull();
  });

  it("links to the Code tab only for people who get it", async () => {
    setup({ features: { code: true } });
    const first = renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: /Export/ }));
    expect(await screen.findByRole("menuitem", { name: /Source, with the project's code/ })).toHaveAttribute("href", "/projects/p1/code");
    first.unmount();
    setup({ features: { code: false } });
    renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: /Export/ }));
    expect(await screen.findByRole("menuitem", { name: /Download PDF/ })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: /Source, with the project's code/ })).toBeNull();
    expect(screen.queryByRole("link", { name: /project's code/ })).toBeNull();
  });

  it("asks before saving over a clash, and saves the choices made", async () => {
    const calls = setup({
      detail: state({ drafts: [{ path: "paper/main.tex", base: SHA, updatedAt: "x", bytes: 10 }] }),
      files: { "paper/main.tex": file("paper/main.tex", MAIN, { draft: { content: MAIN + "my text\n", base: SHA, updatedAt: "x" } }) },
      save: { state: "conflict", main: SHA, conflicts: [{ path: "paper/main.tex", mine: "my text", theirs: "their text", merged: "<<<<<<< your version", removed: false, by: ["Ana"], revision: "x" }] },
    });
    renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: "Save (1)" }));
    const saveDialog = await screen.findByRole("dialog");
    expect(within(saveDialog).getByPlaceholderText("Update paper/main.tex")).toBeInTheDocument();
    await userEvent.click(within(saveDialog).getByRole("button", { name: "Save" }));
    const clash = await screen.findByRole("dialog", { name: "Someone else changed the same lines" });
    expect(within(clash).getByText(/changed by Ana since you began/)).toBeInTheDocument();
    expect(within(clash).getByText("their text")).toBeInTheDocument();
    expect(within(clash).getByRole("button", { name: "Save with these choices" })).toBeDisabled();
    await userEvent.click(within(clash).getByRole("button", { name: "Keep mine" }));
    await userEvent.click(within(clash).getByRole("button", { name: "Save with these choices" }));
    await waitFor(() => expect(calls.filter((c) => c.path.endsWith("/save")).at(-1)?.body).toEqual({ choices: { "paper/main.tex": "mine" }, main: SHA, revisions: { "paper/main.tex": "x" } }));
  });

  it("asks again when the clash changed before the choices were saved", async () => {
    const clash = (revision: string, theirs: string) => ({ state: "conflict", main: SHA, conflicts: [{ path: "paper/main.tex", mine: "my text", theirs, merged: null, removed: false, by: ["Ana"], revision }] });
    const answer = clash("r1", "their text");
    const calls = setup({
      detail: state({ drafts: [{ path: "paper/main.tex", base: SHA, updatedAt: "r1", bytes: 10 }] }),
      files: { "paper/main.tex": file("paper/main.tex", MAIN, { draft: { content: MAIN + "my text\n", base: SHA, updatedAt: "r1" } }) },
      save: answer,
    });
    renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: "Save (1)" }));
    await userEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Save" }));
    const first = await screen.findByRole("dialog", { name: "Someone else changed the same lines" });
    await userEvent.click(within(first).getByRole("button", { name: "Keep mine" }));
    Object.assign(answer, clash("r2", "Cat's text"));
    await userEvent.click(within(first).getByRole("button", { name: "Save with these choices" }));
    const again = await screen.findByRole("dialog", { name: "Someone else changed the same lines" });
    expect(await within(again).findByText("Cat's text")).toBeInTheDocument();
    expect(within(again).getByRole("button", { name: "Save with these choices" })).toBeDisabled();
    expect(calls.filter((c) => c.path.endsWith("/save")).at(-1)?.body).toEqual({ choices: { "paper/main.tex": "mine" }, main: SHA, revisions: { "paper/main.tex": "r1" } });
  });

  it("names who loses unsaved changes when the paper is removed, and asks again when that changed", async () => {
    const detail = state({ othersPeople: [{ id: "u2", name: "Ben" }] });
    const removes: string[] = [];
    setup({
      detail,
      remove: (path) => {
        removes.push(path);
        if (removes.length > 1) return {};
        detail.othersPeople = [{ id: "u2", name: "Ben" }, { id: "u3", name: "Cat" }];
        return new ApiError("Ben and Cat have unsaved changes in it, which removing it deletes. Remove it again to delete them too", 409, "others_drafts");
      },
    });
    renderPage(<ProjectPaper projectId="p1" />);
    await screen.findByLabelText("Text of paper/main.tex");
    await userEvent.click(screen.getByRole("button", { name: "More for this paper" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: /Remove from the list/ }));
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog).toHaveTextContent("Ben has unsaved changes in it, not in the code, which go too.");
    await userEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
    expect(await within(dialog).findByText(/Ben and Cat have unsaved changes/)).toBeInTheDocument();
    expect(removes).toEqual(["/api/projects/p1/papers/pa1?others=1"]);
    await userEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(removes).toEqual(["/api/projects/p1/papers/pa1?others=1", "/api/projects/p1/papers/pa1?others=2"]));
  });

  it("tells a person without a workspace why Build is not offered", async () => {
    setup({ detail: state({ build: null, mainPdf: { bytes: 10, pages: 8, mainSha: SHA, builtBy: "Ana", builtAt: "2026-12-06T10:00:00Z" }, canBuild: { ok: false, reason: "Building runs in your own workspace, and workspaces here are for administrators." } }) });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText(/workspaces here are for administrators/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Build/ })).toBeDisabled();
    // They still read the PDF of main.
    expect(await screen.findByTestId("pdf")).toHaveTextContent("pdf?build=main");
    expect(screen.getByText("Main, built by Ana")).toBeInTheDocument();
  });

  it("says who gets the PDF before Build is pressed", async () => {
    setup({ detail: state() });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("Build uses the saved paper, so everyone in the project gets the PDF.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Build/ })).toHaveAttribute("title", expect.stringContaining("everyone in the project"));
  });

  it("says a build with unsaved changes is the person's alone", async () => {
    setup({ detail: state({ drafts: [{ path: "paper/main.tex", base: SHA, updatedAt: "2026-12-06T10:00:00Z", bytes: 4 }] }) });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("Build includes your unsaved changes, so only you get the PDF.")).toBeInTheDocument();
  });

  it("shows open, changed and resolved comments, and marks the open ones' words", async () => {
    setup({
      comments: [
        comment({ id: "open" }),
        comment({ id: "reply", parentId: "open", body: "Done", author: { id: "u1", name: "Ana" }, mine: true }),
        comment({ id: "lost", quote: "text that is gone", body: "Old point" }),
        comment({ id: "done", quote: "Introduction", body: "Fine now", resolvedAt: "2026-12-06T11:00:00Z", resolvedBy: { id: "u1", name: "Ana" } }),
      ],
    });
    renderPage(<ProjectPaper projectId="p1" />);
    const panel = (await screen.findAllByRole("region", { name: "Comments" }))[0]!;
    expect(await within(panel).findByText("Say which words.")).toBeInTheDocument();
    expect(within(panel).getByText("Done")).toBeInTheDocument();
    expect(within(panel).getByText("The text it was on has changed")).toBeInTheDocument();
    expect(within(panel).getByText("Resolved (1)")).toBeInTheDocument();
    expect(screen.getByTestId("marks")).toHaveTextContent("open");
    expect(screen.getByTestId("marks")).not.toHaveTextContent("done");
  });

  it("opens a chat in the project with the selected lines quoted", async () => {
    setup();
    renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: "select first words" }));
    await userEvent.click(screen.getByRole("button", { name: "Ask the assistant" }));
    expect(store.newChat).toHaveBeenCalled();
    expect(chatDraft.get().project).toBe("p1");
    expect(store.starter).toHaveBeenCalledWith("In paper/main.tex, line 1:\n\n> \\documentclass\n\n", false);
    expect(push).toHaveBeenCalledWith("/");
  });
  it("starts slides from a Beamer or a Marp deck", async () => {
    const calls = setup({ papers: [] });
    renderPage(<ProjectPaper projectId="p1" />);
    await userEvent.click(await screen.findByRole("button", { name: /Start a paper or slides/ }));
    const dialog = await screen.findByRole("dialog", {
      name: "Start a paper or slides",
    });
    await userEvent.click(within(dialog).getByRole("radio", { name: /^Slides/ }));
    for (const name of ["Beamer (LaTeX)", "Marp (Markdown)", "Use files already in the project"]) expect(within(dialog).getByText(name)).toBeInTheDocument();
    await userEvent.click(within(dialog).getByText("Beamer (LaTeX)"));
    await userEvent.click(within(dialog).getByRole("button", { name: "Start the slides" }));
    await waitFor(() =>
      expect(calls.find((c) => c.method === "POST")?.body).toEqual({
        title: "Slides",
        kind: "slides",
        template: "beamer",
      }),
    );
  });

  it("draws a Marp deck in the browser, with an outline of its slides and nothing to build", async () => {
    const deck: Paper = {
      ...paper,
      kind: "slides",
      format: "marp",
      template: "marp",
      folder: "slides",
      mainFile: "slides.md",
      mainPath: "slides/slides.md",
    };
    const text = "---\nmarp: true\n---\n\n# Decode throughput\n\n---\n\n## Results\n\nDecode ran at **4,920** tokens/s.\n";
    setup({
      papers: [deck],
      detail: state({
        paper: deck,
        build: null,
        canBuild: {
          ok: false,
          reason: "Marp slides are drawn in your browser as you write, so there is nothing to build.",
        },
        files: [
          { path: "slides/slides.md", size: text.length, kind: "text" },
          { path: "slides/figures/placeholder.svg", size: 10, kind: "figure" },
        ],
      }),
      files: { "slides/slides.md": file("slides/slides.md", text) },
    });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByText("Rendered in your browser")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Build/ })).not.toBeInTheDocument();
    expect(screen.queryByText(/nothing to build/)).not.toBeInTheDocument();
    expect(await screen.findByLabelText("Text of slides/slides.md")).toHaveValue(text);
    expect(screen.getByTestId("language")).toHaveTextContent("markdown");
    expect(await screen.findByTestId("slides")).toHaveTextContent("Decode ran at");
    const nav = screen.getAllByRole("navigation", {
      name: "Files and outline",
    })[0]!;
    expect(await within(nav).findByRole("button", { name: "Decode throughput" })).toBeInTheDocument();
    expect(within(nav).getByRole("button", { name: "Results" })).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "Slides" })).toBeInTheDocument();
  });

  it("a Marp deck takes GIF and WebP figures and turns a PDF away with what to do; LaTeX takes neither", async () => {
    const { toast } = await import("sonner");
    const deck: Paper = { ...paper, kind: "slides", format: "marp", template: "marp", folder: "slides", mainFile: "slides.md", mainPath: "slides/slides.md" };
    const calls = setup({ papers: [deck], detail: state({ paper: deck, build: null }), files: { "slides/slides.md": file("slides/slides.md", "---\nmarp: true\n---\n") } });
    const page = renderPage(<ProjectPaper projectId="p1" />);
    await screen.findByLabelText("Text of slides/slides.md");
    const input = page.container.querySelector<HTMLInputElement>('input[type="file"]')!;
    expect(input.accept).toBe(".png,.jpg,.jpeg,.gif,.webp,.svg");
    fireEvent.change(input, { target: { files: [new File(["%PDF-1.5"], "plot.pdf", { type: "application/pdf" })] } });
    expect(toast).toHaveBeenLastCalledWith("A slide cannot show a PDF. Save the figure as a PNG or SVG and add that.");
    fireEvent.change(input, { target: { files: [new File(["GIF89a"], "anim.gif", { type: "image/gif" })] } });
    await waitFor(() => expect(calls.some((c) => c.method === "POST" && c.path === "/api/projects/p1/papers/pa1/figures?path=slides%2Ffigures%2Fanim.gif")).toBe(true));
    expect(calls.some((c) => c.path.includes("plot.pdf"))).toBe(false);
    page.unmount();

    setup();
    const latex = renderPage(<ProjectPaper projectId="p1" />);
    await screen.findByLabelText("Text of paper/main.tex");
    const own = latex.container.querySelector<HTMLInputElement>('input[type="file"]')!;
    expect(own.accept).toBe(".png,.jpg,.jpeg,.pdf");
    fireEvent.change(own, { target: { files: [new File(["RIFF"], "photo.webp", { type: "image/webp" })] } });
    expect(toast).toHaveBeenLastCalledWith("LaTeX cannot place a WebP figure. Save it as a PNG and add that.");
  });

  const NUMBERED = MAIN.replace("Words here.", "Words here 4,950. % run 3");
  const item = (rest: Partial<NumberItem>): NumberItem => ({
    path: "paper/main.tex",
    line: 4,
    lineText: "Words here 4,950. % run 3",
    sentence: "Words here 4,950.",
    marker: { text: "run 3", run: 3, name: null },
    outcome: "differs",
    name: "tokens_per_s",
    printed: "4920.4",
    status: "completed",
    number: { written: "4,950", relative: 0.006 },
    fix: { label: "Use 4,920", edits: [{ from: 11, to: 16, text: "4,920" }] },
    newer: null,
    ...rest,
  });
  const numbers: Numbers = {
    available: true,
    metric: "tokens_per_s",
    counts: {
      total: 2,
      matches: 1,
      differs: 1,
      noRun: 0,
      noValue: 0,
      unfinished: 0,
      newer: 0,
    },
    items: [
      item({
        line: 2,
        lineText: "\\begin{document}",
        outcome: "matches",
        fix: null,
      }),
      item({}),
    ],
    runs: [
      {
        number: 3,
        title: "Baseline",
        status: "completed",
        values: [
          { name: "p50_ms", value: "12.1" },
          { name: "tokens_per_s", value: "4920.4" },
        ],
      },
    ],
  };

  it("lists numbers tied to runs, marks their lines and makes a fix in the text without saving", async () => {
    const calls = setup({
      numbers,
      files: { "paper/main.tex": file("paper/main.tex", NUMBERED) },
    });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByLabelText("Text of paper/main.tex")).toHaveValue(NUMBERED);
    const line = (
      await screen.findAllByRole("button", {
        name: /1 number matches its run · 1 differs/,
      })
    )[0]!;
    expect(screen.getByTestId("line-marks")).toHaveTextContent("2,4!");
    await userEvent.click(line);
    const list = screen.getAllByRole("list", {
      name: "Numbers tied to runs",
    })[0]!;
    expect(within(list).getByText("Run 3 printed tokens_per_s 4920.4; the nearest number here is 4,950, 0.60% off")).toBeInTheDocument();
    expect(within(list).getByText("main.tex:4")).toBeInTheDocument();
    await userEvent.click(within(list).getByRole("button", { name: "Use 4,920" }));
    expect(screen.getByLabelText("Text of paper/main.tex")).toHaveValue(MAIN.replace("Words here.", "Words here 4,920. % run 3"));
    expect(calls.some((c) => c.path.endsWith("/save"))).toBe(false);
  });

  it("inserts a run's number at the cursor with its marker", async () => {
    setup({ numbers });
    renderPage(<ProjectPaper projectId="p1" />);
    expect(await screen.findByLabelText("Text of paper/main.tex")).toHaveValue(MAIN);
    cursorAt = MAIN.indexOf("Words here") + "Words here".length;
    await userEvent.click(await screen.findByRole("button", { name: "Insert a run's number" }));
    const dialog = await screen.findByRole("dialog", {
      name: "Insert a run's number",
    });
    expect(within(dialog).getByText("main metric")).toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole("button", { name: /p50_ms/ }));
    expect(screen.getByLabelText("Text of paper/main.tex")).toHaveValue(MAIN.replace("Words here.", "Words here 12.1. % run 3: p50_ms"));
  });
});
