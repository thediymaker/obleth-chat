"use client";

// A project's Paper tab: a LaTeX paper, or slides, kept in the project's code, written
// here. A paper and Beamer slides are built to a PDF in the person's own workspace;
// Marp slides are drawn in the browser as they are typed. Files and the outline on the
// left, the editor with comments in its margin in the middle, the PDF or the slides on
// the right, and above them a status strip with the build, Build, Save and Export, and
// in a project with research, how the numbers tied to its runs stand. On a phone one
// pane shows at a time. Each person's unsaved text is kept on the server as they type;
// Save puts it on main. Others' saves, drafts and builds arrive by polling.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, ChevronDown, CircleAlert, Download, Ellipsis, FilePlus2, FileText, Hammer, Hash, Image as ImageIcon, Loader2, MessageSquare, Pencil, Plus, Presentation, Printer, Save, ScrollText, Trash2, Upload } from "lucide-react";
import Link from "next/link";
import dynamic from "next/dynamic";
import { useRouter } from "next/navigation";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { EmptyState, ErrorBox, Loading } from "@/components/app-shell/page";
import { useChatStore } from "@/components/chat/chat-provider";
import { FormActions, FormDialog, FormError, messageOf, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { ApiError } from "@/lib/api";
import { chatDraft } from "@/lib/chat/chat-draft";
import { useFeature } from "@/lib/queries";
import { cn } from "@/lib/utils";
import {
  addComment,
  buildPaper,
  changeComment,
  type Comment,
  type Conflict,
  deleteComment,
  discardDraft,
  DRAFT_CHANGED,
  fetchFile,
  fetchFiles,
  figureTypes,
  type FileDetail,
  LIMITS,
  type NumberFix,
  type NumberItem,
  OTHERS_DRAFTS,
  type Paper,
  paperKeys,
  pdfUrl,
  type Problem,
  putDraft,
  refreshPaper,
  removePaper,
  renamePaper,
  savePaper,
  uploadFigure,
  useComments,
  useNumbers,
  usePaperDetail,
  usePapers,
  usePaperState,
} from "./api";
import { CommentsPanel, type NewAnchor } from "./comments";
import { kindName, SaveDialog, StartPaperDialog } from "./dialogs";
import type { EditorHandle, EditorMark, Selection } from "./editor";
import type { MarpHandle } from "./marp-view";
import { askPrompt, buildAudience, buildLine, commentAnchor, hasMarkers, inFolder, othersHere, outline, problemsIn, saveMessage, sortedFiles, type Thread, threadsOf } from "./model";
import { applyFix, insertRunNumber, numberMarks, numbersLine, styleOf } from "./numbers";
import { InsertNumberDialog, NumbersList } from "./numbers-panel";
import { slideAt, slideOutline } from "./slides";

// The editor, pdf.js and marp-core load with this tab only.
const PaperEditor = dynamic(() => import("./editor").then((m) => m.PaperEditor), { ssr: false, loading: () => <Loading compact label="Opening the editor…" /> });
const PdfView = dynamic(() => import("./pdf-view").then((m) => m.PdfView), { ssr: false, loading: () => <Loading compact label="Opening the PDF…" /> });
const MarpView = dynamic(() => import("./marp-view").then((m) => m.MarpView), { ssr: false, loading: () => <Loading compact label="Opening the slides…" /> });

/** How long typing pauses before the text is kept on the server. */
const KEEP_AFTER = 800;
const NOT_KEPT = "Your latest changes are not kept yet. Try again once they are.";

/** The open file as the editor has it. */
interface Open {
  path: string;
  /** Main when this text began. */
  base: string;
  /** The text at `base`; typing back to it drops the draft. */
  baseText: string;
  text: string;
  /** Changes when the editor's text is replaced from outside. */
  key: string;
  /** Kept on the server as a draft. */
  draft: boolean;
  /** The stored draft this text was typed over (its updatedAt), or null for none. */
  rev: string | null;
  /** Typed since it was last kept. */
  dirty: boolean;
  /** The file cannot be edited here: a figure, too large, or not text. */
  locked: string | null;
}

function fromDetail(f: FileDetail, mainSha: string): Open {
  const mainText = f.main?.content ?? "";
  const locked = f.kind === "figure" ? "Figures are not edited here." : f.main?.tooLarge ? "This file is over 500,000 bytes, too large to edit here." : f.main?.binary ? "This file is not text." : null;
  if (f.draft) {
    const baseText = f.draft.base === f.main?.sha ? mainText : (f.base?.content ?? "");
    return { path: f.path, base: f.draft.base, baseText, text: f.draft.content, key: `${f.path}@draft@${f.draft.updatedAt}`, draft: true, rev: f.draft.updatedAt, dirty: false, locked };
  }
  const base = f.main?.sha || mainSha;
  return { path: f.path, base, baseText: mainText, text: mainText, key: `${f.path}@${base}`, draft: false, rev: null, dirty: false, locked };
}

/** Text typed but not yet kept on the server, by project, paper and file. It outlives
 *  a switch of file or paper and a failed write, and goes once the server has it. */
export const unkept = new Map<string, Open>();
const unkeptKey = (projectId: string, paperId: string, path: string) => `${projectId}\n${paperId}\n${path}`;

/** Draft writes go out one at a time, so a later text never reaches the server
 *  before an earlier one is answered. */
let writing: Promise<unknown> = Promise.resolve();
function inTurn<T>(job: () => Promise<T>): Promise<T> {
  const next = writing.then(job, job);
  writing = next.catch(() => undefined);
  return next;
}

export function ProjectPaper({ projectId }: { projectId: string }) {
  const { data, error, isPending, refetch } = usePapers(projectId);
  // A link from a chat's card names the paper it started (?paper=…).
  const [chosen, setChosen] = useState<string | null>(() => (typeof window === "undefined" ? null : new URLSearchParams(window.location.search).get("paper")));
  const [starting, setStarting] = useState(false);
  const client = useQueryClient();
  if (isPending) return <Loading />;
  if (error || !data) return <ErrorBox error={error} onRetry={() => refetch()} />;
  const papers = data.papers;
  const paper = papers.find((p) => p.id === chosen) ?? papers[0];
  const started = (made: Paper) => {
    client.invalidateQueries({ queryKey: paperKeys.list(projectId) });
    setChosen(made.id);
    toast(`Started “${made.title}”`);
  };
  const dialog = <StartPaperDialog open={starting} onOpenChange={setStarting} projectId={projectId} onStarted={started} />;
  if (!paper) {
    return (
      <>
        <EmptyState
          icon={ScrollText}
          title="No paper or slides yet"
          text="Write a LaTeX paper or a talk's slides here, with everyone in the project. Their files live in the project's code, where the project's chats can read and edit them too. Build a paper or Beamer slides to a PDF in your workspace, see Marp slides as you type, and discuss them in comments in the margin."
          action={
            <Button onClick={() => setStarting(true)}>
              <Plus /> Start a paper or slides
            </Button>
          }
        />
        {dialog}
      </>
    );
  }
  return (
    <>
      <PaperWorkspace
        key={paper.id}
        projectId={projectId}
        paper={paper}
        papers={papers}
        choose={setChosen}
        start={() => setStarting(true)}
        canStart={papers.length < data.limit}
      />
      {dialog}
    </>
  );
}

type Pane = "write" | "pdf" | "comments";

/** How long after the person's text is kept its numbers are checked again. */
const CHECK_AFTER = 600;

function PaperWorkspace({ projectId, paper, papers, choose, start, canStart }: { projectId: string; paper: Paper; papers: Paper[]; choose: (id: string) => void; start: () => void; canStart: boolean }) {
  const client = useQueryClient();
  const router = useRouter();
  const store = useChatStore();
  const { ask, element: confirm } = useConfirm();
  const state = usePaperState(projectId, paper.id);
  const st = state.data;
  const mainSha = st?.main?.sha ?? null;
  const detail = usePaperDetail(projectId, paper.id, mainSha);
  const comments = useComments(projectId, paper.id);
  const [path, setPath] = useState(paper.mainPath);
  const [open, setOpen] = useState<Open | null>(null);
  const [selection, setSelection] = useState<Selection | null>(null);
  const [draftComment, setDraftComment] = useState<NewAnchor | null>(null);
  const [active, setActive] = useState<string | null>(null);
  const [pane, setPane] = useState<Pane>("write");
  const [saving, setSaving] = useState(false);
  const [conflicts, setConflicts] = useState<{ main: string; list: Conflict[] } | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [naming, setNaming] = useState(false);
  const [showProblems, setShowProblems] = useState(false);
  const [pdfOf, setPdfOf] = useState<"mine" | "main" | null>(null);
  const [keeping, setKeeping] = useState<"idle" | "busy" | "error">("idle");
  /** The last write that failed: its file, and whether a newer draft was stored meanwhile. */
  const [failed, setFailed] = useState<{ path: string; message: string; changed: boolean } | null>(null);
  const [showNumbers, setShowNumbers] = useState(false);
  const [inserting, setInserting] = useState(false);
  const [keptAt, setKeptAt] = useState(0);
  const [checkAt, setCheckAt] = useState(0);
  const marp = paper.format === "marp";
  // The Code tab is for people who may use workspaces; others are not sent to it.
  const codeTab = useFeature("code");
  const handle = useRef<EditorHandle | null>(null);
  const marpView = useRef<MarpHandle | null>(null);
  const pendingJump = useRef<{ path: string; line: number } | null>(null);
  const pendingFix = useRef<{ item: NumberItem; fix: NumberFix } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const openRef = useRef(open);
  openRef.current = open;
  /** Changes the open file now, so a write queued behind this one reads it. */
  const change = useCallback((next: (o: Open | null) => Open | null) => {
    openRef.current = next(openRef.current);
    setOpen(next);
  }, []);
  const figureInput = useRef<HTMLInputElement>(null);
  /** Others with unsaved drafts as a refused removal named them, for the next try. */
  const removeCount = useRef<number | null>(null);

  // The open file, read again when main moves. Each kept draft is written into the
  // cached copy, so coming back to a file shows the text last kept.
  const file = useQuery({
    queryKey: [...paperKeys.file(projectId, paper.id, path), mainSha ?? ""],
    queryFn: () => fetchFile(projectId, paper.id, path),
    enabled: !!mainSha,
    staleTime: Infinity,
  });
  useEffect(() => {
    const f = file.data;
    if (!f || f.path !== path || !mainSha) return;
    setOpen((previous) => {
      if (previous && previous.path === f.path && previous.dirty) return previous;
      const held = unkept.get(unkeptKey(projectId, paper.id, f.path));
      if (held) return held;
      const next = fromDetail(f, mainSha);
      // The same text saved on main keeps the editor as it is, cursor and all.
      if (previous && previous.path === next.path && previous.text === next.text) return { ...next, key: previous.key };
      return next;
    });
  }, [file.data, path, mainSha, projectId, paper.id]);

  // A line to go to once its file is open, and a fix to make there.
  useEffect(() => {
    const jump = pendingJump.current;
    if (!open || !jump || jump.path !== open.path) return;
    pendingJump.current = null;
    const go = () => {
      handle.current?.jump(jump.line);
      const waiting = pendingFix.current;
      pendingFix.current = null;
      if (waiting && waiting.item.path === open.path) fixNumber(waiting.item, waiting.fix);
    };
    if (handle.current) setTimeout(go, 0);
    else setTimeout(go, 300);
  }, [open?.key, open?.path]); // eslint-disable-line react-hooks/exhaustive-deps

  // The numbers are checked again a moment after the person's text is kept.
  useEffect(() => {
    if (!keptAt) return;
    const timer = setTimeout(() => setCheckAt(keptAt), CHECK_AFTER);
    return () => clearTimeout(timer);
  }, [keptAt]);
  const numbers = useNumbers(projectId, paper.id, `${mainSha ?? ""}:${checkAt}`);
  const checked = numbers.data?.available ? numbers.data : null;

  const bufferKey = useCallback((path: string) => unkeptKey(projectId, paper.id, path), [projectId, paper.id]);
  /** The latest text of a file: the open one, or one left unkept. */
  const latest = useCallback((path: string) => (openRef.current?.path === path ? openRef.current : unkept.get(bufferKey(path))), [bufferKey]);

  /** Keeps a file's text on the server: a draft, or none once it is back to where it
   *  began. True once the server has it. */
  const keepFile = useCallback(
    (path: string) =>
      inTurn(async () => {
        const current = latest(path);
        if (!current || !current.dirty) return true;
        setKeeping("busy");
        try {
          let rev: string | null = null;
          if (current.text === current.baseText) {
            if (current.draft || current.rev) await discardDraft(projectId, paper.id, current.path, current.rev);
          } else {
            rev = (await putDraft(projectId, paper.id, { path: current.path, base: current.base, content: current.text, revision: current.rev })).draft.updatedAt;
          }
          const settle = (o: Open): Open => ({ ...o, rev, draft: rev !== null, dirty: o.text !== current.text });
          change((o) => (o && o.path === path ? settle(o) : o));
          const held = unkept.get(bufferKey(path));
          if (held && held.text !== current.text) unkept.set(bufferKey(path), settle(held));
          else unkept.delete(bufferKey(path));
          const fileKey = paperKeys.file(projectId, paper.id, current.path);
          await client.cancelQueries({ queryKey: fileKey });
          client.setQueriesData<FileDetail>({ queryKey: fileKey }, (f) =>
            f
              ? {
                  ...f,
                  draft: rev ? { content: current.text, base: current.base, updatedAt: rev } : null,
                  base: rev && f.main?.sha !== current.base ? { sha: current.base, content: current.baseText } : null,
                }
              : f,
          );
          setKeeping("idle");
          setFailed((f) => (f?.path === path ? null : f));
          setKeptAt(Date.now());
          client.invalidateQueries({ queryKey: paperKeys.state(projectId, paper.id) });
          return true;
        } catch (e) {
          setKeeping("error");
          setFailed({ path, message: messageOf(e), changed: e instanceof ApiError && e.code === DRAFT_CHANGED });
          return false;
        }
      }),
    [bufferKey, change, client, latest, projectId, paper.id],
  );

  /** Keeps the open file and any text of this paper left unkept. True when the server
   *  has all of it, so switching files, Save and Build lose nothing. */
  const flush = useCallback(async () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
    const prefix = bufferKey("");
    const paths = new Set([...unkept.keys()].filter((k) => k.startsWith(prefix)).map((k) => k.slice(prefix.length)));
    if (openRef.current) paths.add(openRef.current.path);
    let ok = true;
    for (const path of paths) ok = (await keepFile(path)) && ok;
    return ok;
  }, [bufferKey, keepFile]);

  // Text left unkept by an earlier visit is tried again, and whatever is typed is kept
  // before the tab goes.
  useEffect(() => {
    void flush();
    return () => void flush();
  }, [flush]);

  /** After a refused write: keeps this text over the draft stored since. */
  async function keepMine() {
    const current = failed && latest(failed.path);
    if (!current) return;
    try {
      const f = await fetchFile(projectId, paper.id, current.path);
      const rev = f.draft?.updatedAt ?? null;
      change((o) => (o && o.path === current.path ? { ...o, rev } : o));
      const held = unkept.get(bufferKey(current.path));
      if (held) unkept.set(bufferKey(current.path), { ...held, rev });
      await keepFile(current.path);
    } catch (e) {
      toast(messageOf(e));
    }
  }

  /** After a refused write: drops this text for the draft stored since. */
  function takeStored() {
    if (!failed) return;
    unkept.delete(bufferKey(failed.path));
    void client.resetQueries({ queryKey: paperKeys.file(projectId, paper.id, failed.path) });
    if (openRef.current?.path === failed.path) change(() => null);
    setFailed(null);
    setKeeping("idle");
  }

  function onChange(text: string) {
    change((o) => (o ? { ...o, text, dirty: true } : o));
    if (openRef.current) unkept.set(bufferKey(openRef.current.path), openRef.current);
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => void flush(), KEEP_AFTER);
  }

  async function goTo(target: string, line?: number) {
    if (target !== path) {
      // Text the server does not have yet stays on screen, with a way to try again.
      if (!(await flush())) return;
      setSelection(null);
      setDraftComment(null);
      setPath(target);
    }
    if (line) {
      if (target === open?.path) handle.current?.jump(line);
      else pendingJump.current = { path: target, line };
      if (marp && target === paper.mainPath) marpView.current?.show(slideAt(slides, line));
    }
    setPane("write");
  }

  const myDrafts = useMemo(() => {
    const paths = new Set((st?.drafts || []).map((d) => d.path));
    const prefix = unkeptKey(projectId, paper.id, "");
    for (const key of unkept.keys()) if (key.startsWith(prefix)) paths.add(key.slice(prefix.length));
    if (open?.dirty && open.text !== open.baseText) paths.add(open.path);
    if (open && !open.dirty && !open.draft) paths.delete(open.path);
    return [...paths].sort();
  }, [st?.drafts, open]);
  const existing = useMemo(() => new Set((detail.data?.files || []).map((f) => f.path)), [detail.data?.files]);

  async function save(message?: string) {
    if (!(await flush())) return toast(NOT_KEPT);
    const result = await savePaper(projectId, paper.id, message ? { message } : {});
    afterSave(result);
  }

  function afterSave(result: Awaited<ReturnType<typeof savePaper>>) {
    if (result.state === "conflict") {
      setConflicts({ main: result.main, list: result.conflicts });
      return;
    }
    setSaving(false);
    setConflicts(null);
    setOpen((o) => (o ? { ...o, draft: false } : o));
    refreshPaper(client, projectId, paper.id);
    toast(result.state === "saved" ? (result.saved.length === 1 ? `Saved ${result.saved[0]}` : `Saved ${result.saved.length} files`) : "Nothing new to save");
  }

  async function saveNow() {
    try {
      await save();
    } catch (e) {
      toast(messageOf(e));
    }
  }

  async function build() {
    try {
      if (!(await flush())) return toast(NOT_KEPT);
      const next = await buildPaper(projectId, paper.id);
      client.setQueryData(paperKeys.state(projectId, paper.id), (old: typeof st) => (old ? { ...old, ...next } : old));
      client.invalidateQueries({ queryKey: paperKeys.state(projectId, paper.id) });
    } catch (e) {
      toast(messageOf(e));
    }
  }

  // The texts the outline reads: the main file and what it brings in, with the open
  // file as it is typed.
  const known: Record<string, string | undefined> = {};
  // One request for all of them, so the project's code is loaded once.
  const outlinePaths = [paper.mainPath, ...(detail.data?.files || []).filter((f) => f.kind === "text" && f.path.endsWith(".tex")).map((f) => f.path)].filter((p, i, all) => all.indexOf(p) === i).slice(0, 30);
  const outlineFiles = useQuery({
    queryKey: [...paperKeys.detail(projectId, paper.id), "outline", mainSha ?? "", ...outlinePaths],
    queryFn: () => fetchFiles(projectId, paper.id, outlinePaths),
    enabled: !!mainSha && outlinePaths.length > 0,
    staleTime: 30_000,
  });
  for (const f of outlineFiles.data || []) known[f.path] = f.draft?.content ?? f.main?.content ?? undefined;
  if (open) known[open.path] = open.text;
  const slides = marp ? slideOutline(known[paper.mainPath] ?? "") : [];
  const sections = marp ? slides.map((s) => ({ level: 1 as const, title: s.title, path: paper.mainPath, line: s.line, slide: s.index })) : outline(known, paper.mainPath, paper.folder, paper.kind === "slides");

  // Read again only when the text or the comments change, not on every render.
  const commentList = comments.data?.comments;
  const openPath = open?.path;
  const openText = open?.text;
  const { placed, changed } = useMemo(
    () => (openPath !== undefined && openText !== undefined ? threadsOf(commentList || [], openPath, openText) : { placed: [] as Thread[], changed: [] as Thread[] }),
    [commentList, openPath, openText],
  );
  const marks: EditorMark[] = placed.filter((t) => !t.first.resolvedAt || t.first.id === active).map((t) => ({ id: t.first.id, from: t.range![0], to: t.range![1], active: t.first.id === active }));
  const last = st?.build ?? null;
  const problems = last?.problems || [];
  const fileProblems = open ? problemsIn(problems, open.path).map((p) => ({ line: p.line!, severity: p.severity, message: p.message })) : [];
  const files = sortedFiles(
    [...(detail.data?.files || []), ...myDrafts.filter((p) => !existing.has(p)).map((p) => ({ path: p, size: null, kind: "text" as const }))],
    paper.mainPath,
  );
  const others = open ? othersHere(st?.others || [], open.path) : null;
  const moved = !!(open?.draft && mainSha && open.base !== mainSha);
  const busy = last?.status === "running" || last?.status === "waiting";
  const hasMine = !!last?.pdf;
  const hasMain = !!st?.mainPdf;
  const showing: "mine" | "main" | null = pdfOf === "main" && hasMain ? "main" : pdfOf === "mine" && hasMine ? "mine" : hasMine ? "mine" : hasMain ? "main" : null;
  const pdfVersion = showing === "mine" ? last?.pdfAt || "" : st?.mainPdf?.builtAt || "";
  const commentCount = placed.filter((t) => !t.first.resolvedAt).length + changed.filter((t) => !t.first.resolvedAt).length;
  const numberItems = checked?.items || [];
  const lineMarks = open ? numberMarks(numberItems, open.path) : [];
  const openStyle = open ? styleOf(open.path) : null;
  const canInsert = !!checked && !!open && !open.locked && !!openStyle;
  const summary = numbersLine(numbers.data);

  /** Makes a fix in the person's text, as typing would: it can be undone, and Save is
   *  still theirs to press. */
  function fixNumber(item: NumberItem, fix: NumberFix) {
    const current = openRef.current;
    if (!current || current.path !== item.path || !handle.current) {
      pendingFix.current = { item, fix };
      void goTo(item.path, item.line);
      return;
    }
    const next = applyFix(current.text, item, fix);
    if (next === null) return toast("That line has changed since it was checked. Its numbers are checked again in a moment.");
    const lines = next.split("\n").slice(0, item.line - 1);
    const lineStart = lines.join("\n").length + (lines.length ? 1 : 0);
    handle.current.edit(next, lineStart);
  }

  function insertNumber(run: number, name: string, value: string) {
    const current = openRef.current;
    const style = current ? styleOf(current.path) : null;
    if (!current || !style || !handle.current) return;
    const result = insertRunNumber(current.text, handle.current.cursor(), style, run, name, value);
    if ("error" in result) return toast(result.error);
    handle.current.edit(result.text, result.cursor);
  }

  const commentActions = {
    add: async (anchor: NewAnchor, body: string) => {
      const made = await addComment(projectId, paper.id, { ...anchor, body });
      setDraftComment(null);
      setActive(made.comment.id);
      client.invalidateQueries({ queryKey: paperKeys.comments(projectId, paper.id) });
    },
    reply: async (first: Comment, body: string) => {
      await addComment(projectId, paper.id, { parentId: first.id, body });
      client.invalidateQueries({ queryKey: paperKeys.comments(projectId, paper.id) });
    },
    resolve: async (first: Comment, resolved: boolean) => {
      try {
        await changeComment(projectId, paper.id, first.id, { resolved });
        client.invalidateQueries({ queryKey: paperKeys.comments(projectId, paper.id) });
      } catch (e) {
        toast(messageOf(e));
      }
    },
    edit: async (comment: Comment, body: string) => {
      await changeComment(projectId, paper.id, comment.id, { body });
      client.invalidateQueries({ queryKey: paperKeys.comments(projectId, paper.id) });
    },
    remove: async (comment: Comment) =>
      ask({
        title: comment.parentId ? "Delete this reply?" : "Delete this comment?",
        text: comment.parentId ? "The reply goes for everyone." : "The comment and its replies go for everyone.",
        label: "Delete",
        action: async () => {
          await deleteComment(projectId, paper.id, comment.id);
          client.invalidateQueries({ queryKey: paperKeys.comments(projectId, paper.id) });
        },
      }),
  };

  function focusThread(thread: Thread) {
    setActive(thread.first.id);
    if (thread.range) {
      setPane("write");
      setTimeout(() => handle.current?.select(thread.range![0], thread.range![1]), 0);
    }
  }

  function commentOnSelection() {
    if (!open || !selection) return;
    setDraftComment({ path: open.path, ...commentAnchor(open.text, selection.from, selection.to, open.baseText) });
    setPane("comments");
  }

  function askAssistant() {
    if (!open || !selection) return;
    store.newChat();
    chatDraft.setProject(projectId);
    store.starter(askPrompt(open.path, selection.fromLine, selection.toLine, selection.text), false);
    router.push("/");
  }

  async function addFigure(fileList: FileList | null) {
    const chosen = fileList?.[0];
    if (!chosen) return;
    const ext = chosen.name.split(".").pop()?.toLowerCase() || "";
    if (ext === "eps") return toast("An EPS figure cannot be built here. Save it as a PDF and add that.");
    if (ext === "pdf" && marp) return toast("A slide cannot show a PDF. Save the figure as a PNG or SVG and add that.");
    if (ext === "svg" && !marp) return toast("LaTeX cannot place an SVG figure. Save it as a PDF and add that.");
    if ((ext === "gif" || ext === "webp") && !marp) return toast(`LaTeX cannot place a ${ext === "gif" ? "GIF" : "WebP"} figure. Save it as a PNG and add that.`);
    if (!figureTypes(paper.format).includes(ext)) return toast(marp ? "A figure is a PNG, JPEG, GIF, WebP or SVG file" : "A figure is a PNG, JPEG or PDF file");
    if (chosen.size > LIMITS.figure) return toast("A figure may be up to 10 MB");
    const name = chosen.name.replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+/, "");
    const target = paper.folder ? `${paper.folder}/figures/${name}` : `figures/${name}`;
    try {
      await uploadFigure(projectId, paper.id, target, chosen);
      const name = inFolder(target, paper.folder);
      toast(marp ? `Added ${name}. Use it with ![](${name})` : `Added ${name}. Use it with \\includegraphics{${name}}`);
      refreshPaper(client, projectId, paper.id);
    } catch (e) {
      toast(messageOf(e));
    }
  }

  if (state.error && !st) return <ErrorBox error={state.error} onRetry={() => state.refetch()} />;

  const editorPane = (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      {/* The open file, who else is on it, and what the selection can do. */}
      <div className="flex min-h-9 min-w-0 flex-wrap items-center gap-x-2 gap-y-1 border-b border-line-soft px-2 py-1">
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-text-2" title={open?.path || path}>
          {inFolder(open?.path || path, paper.folder)}
          {open?.dirty || open?.draft ? <span className="ml-1.5 font-sans text-faint">· {keeping === "busy" ? "keeping…" : keeping === "error" ? "not kept" : "unsaved"}</span> : null}
        </span>
        {canInsert && (
          <Button size="sm" variant="ghost" className="h-7 shrink-0 px-2" onClick={() => setInserting(true)} title="Insert a run's number (Ctrl+Alt+N, ⌘⌥N)">
            <Hash /> Insert a run's number
          </Button>
        )}
        {selection && open && !open.locked && (
          <span className="flex shrink-0 gap-1">
            <Button size="sm" variant="outline" className="h-7 px-2" onClick={commentOnSelection}>
              <MessageSquare /> Comment
            </Button>
            <Button size="sm" variant="outline" className="h-7 px-2" onClick={askAssistant}>
              Ask the assistant
            </Button>
          </span>
        )}
      </div>
      {failed && (
        <div role="alert" className="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-line-soft bg-destructive/10 px-2.5 py-1.5 text-xs">
          <p className="min-w-0 flex-1">
            {failed.changed
              ? `Your text of ${inFolder(failed.path, paper.folder)} was changed in another tab or window. This text is not kept yet.`
              : `Your changes to ${inFolder(failed.path, paper.folder)} are not kept yet: ${failed.message}`}
          </p>
          {failed.changed ? (
            <>
              <Button size="sm" variant="outline" className="h-7 px-2" onClick={() => void keepMine()}>
                Keep this text
              </Button>
              <Button size="sm" variant="ghost" className="h-7 px-2" onClick={takeStored}>
                Show the other text
              </Button>
            </>
          ) : (
            <Button size="sm" variant="outline" className="h-7 px-2" onClick={() => void flush()}>
              Try again
            </Button>
          )}
        </div>
      )}
      {(others || moved || (open && hasMarkers(open.text)) || open?.locked) && (
        <div className="grid gap-0.5 border-b border-line-soft bg-muted/40 px-2.5 py-1.5 text-xs text-muted-foreground">
          {others && <p className="truncate">{others}</p>}
          {moved && <p>Main has moved since you began this file. Save will combine your changes with what was saved.</p>}
          {open && hasMarkers(open.text) && <p>Keep the text you want between the &lt;&lt;&lt;&lt;&lt;&lt;&lt; and &gt;&gt;&gt;&gt;&gt;&gt;&gt; lines, remove those lines, then Save.</p>}
          {open?.locked && <p>{open.locked}</p>}
        </div>
      )}
      <div className="min-h-0 flex-1">
        {open && open.path === path ? (
          <PaperEditor
            docKey={open.key}
            value={open.text}
            readOnly={!!open.locked}
            label={`Text of ${open.path}`}
            language={openStyle === "markdown" ? "markdown" : "tex"}
            problems={fileProblems}
            marks={marks}
            lineMarks={lineMarks}
            onInsert={canInsert ? () => setInserting(true) : undefined}
            onChange={onChange}
            onSave={() => void saveNow()}
            onSelect={setSelection}
            onMark={(id) => setActive(id)}
            handle={handle}
          />
        ) : file.error ? (
          <ErrorBox error={file.error} compact onRetry={() => file.refetch()} />
        ) : (
          <Loading compact />
        )}
      </div>
    </div>
  );

  const commentsPanel = (
    <CommentsPanel
      placed={placed}
      changed={changed}
      draft={draftComment}
      actions={commentActions}
      active={active}
      focus={focusThread}
      cancelDraft={() => setDraftComment(null)}
      fileName={inFolder(open?.path || path, paper.folder)}
      className="p-2"
    />
  );

  const leftColumn = (
    <nav aria-label="Files and outline" className="flex min-h-0 min-w-0 flex-col gap-3 overflow-y-auto p-2">
      <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-0.5">
        <h3 className="px-1.5 text-2xs font-medium tracking-wider text-muted-foreground uppercase">Files</h3>
        <ul className="grid grid-cols-[minmax(0,1fr)]">
          {files.map((f) => (
            <li key={f.path}>
              <button
                type="button"
                onClick={() => f.kind !== "figure" && void goTo(f.path)}
                disabled={f.kind === "figure"}
                aria-current={f.path === path ? "true" : undefined}
                title={f.path}
                className={cn(
                  "flex w-full min-w-0 items-center gap-1.5 rounded-md px-1.5 py-1 text-left text-xs enabled:hover:bg-accent",
                  f.path === path && "bg-secondary",
                  f.kind === "figure" && "text-muted-foreground",
                )}
              >
                {f.kind === "figure" ? <ImageIcon className="size-3.5 shrink-0" /> : <FileText className="size-3.5 shrink-0 text-muted-foreground" />}
                <span className="min-w-0 flex-1 truncate font-mono">{inFolder(f.path, paper.folder)}</span>
                {myDrafts.includes(f.path) && <span className="size-1.5 shrink-0 rounded-full bg-amber" aria-label="unsaved changes" />}
              </button>
            </li>
          ))}
        </ul>
      </div>
      <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-0.5">
        <h3 className="px-1.5 text-2xs font-medium tracking-wider text-muted-foreground uppercase">Outline</h3>
        {sections.length ? (
          <ul className="grid grid-cols-[minmax(0,1fr)]">
            {sections.map((s, i) => (
              <li key={`${s.path}:${s.line}:${i}`}>
                <button
                  type="button"
                  onClick={() => void goTo(s.path, s.line)}
                  className={cn("w-full min-w-0 truncate rounded-md py-1 pr-1.5 text-left text-xs hover:bg-accent", s.level === 1 ? "pl-1.5 text-text-2" : s.level === 2 ? "pl-4 text-muted-foreground" : "pl-6 text-muted-foreground")}
                  title={s.title}
                >
                  {s.title}
                </button>
              </li>
            ))}
          </ul>
        ) : (
          <p className="px-1.5 text-xs text-muted-foreground">{marp ? "No slides yet." : "No sections yet."}</p>
        )}
      </div>
    </nav>
  );

  const slidesPane = (
    <MarpView handle={marpView} projectId={projectId} paperId={paper.id} folder={paper.folder} deckFolder={paper.folder} text={known[paper.mainPath]} mainSha={mainSha ?? ""} title={paper.title} className="min-h-0 flex-1" />
  );
  const pdfPane =
    showing && st ? (
      <div className="flex min-h-0 flex-1 flex-col">
        <div className="flex min-w-0 items-center gap-2 border-b border-line-soft px-2 py-1 text-xs text-muted-foreground">
          <span className="min-w-0 flex-1 truncate">
            {showing === "mine"
              ? last?.drafts
                ? "Your last build, with your unsaved changes"
                : "Your last build"
              : `Main, built by ${st.mainPdf?.builtBy || "someone"}${mainSha && st.mainPdf?.mainSha !== mainSha ? " before the latest save" : ""}`}
          </span>
          {hasMine && hasMain && (
            <span className="flex shrink-0 rounded-md border p-0.5">
              {(["mine", "main"] as const).map((which) => (
                <button key={which} type="button" onClick={() => setPdfOf(which)} aria-pressed={showing === which} className={cn("rounded px-1.5 py-0.5", showing === which && "bg-secondary text-foreground")}>
                  {which === "mine" ? "Yours" : "Main"}
                </button>
              ))}
            </span>
          )}
        </div>
        <PdfView url={pdfUrl(projectId, paper.id, showing)} version={`${showing}:${pdfVersion}`} label="The paper's PDF" className="min-h-0 flex-1" />
      </div>
    ) : (
      <div className="grid flex-1 place-items-center p-6 text-center text-md text-muted-foreground">
        <p className="max-w-xs">{st?.canBuild.ok ? "No PDF yet. Build the paper to see it here." : "No PDF yet. Someone with a workspace can build it, and the PDF of main shows here for everyone."}</p>
      </div>
    );

  return (
    <div className="grid gap-2">
      {/* The status strip: the paper, its build, and what can be done. Room is left
          under the build line for a line of checks. */}
      <div className="grid gap-1.5 rounded-lg border bg-card px-2.5 py-2">
        <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2">
          <div className="flex min-w-0 flex-1 basis-64 flex-wrap items-center gap-x-2 gap-y-0.5">
            {papers.length > 1 ? (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button variant="ghost" size="sm" className="min-w-0 max-w-full justify-start px-1.5 font-medium">
                    <span className="truncate">{paper.title}</span>
                    <ChevronDown className="shrink-0" />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="start" className="max-w-[min(28rem,90vw)]">
                  <DropdownMenuLabel>Papers and slides</DropdownMenuLabel>
                  {papers.map((p) => (
                    <DropdownMenuItem key={p.id} onSelect={() => choose(p.id)} className="min-w-0">
                      {p.kind === "slides" ? <Presentation className="shrink-0" /> : <FileText className="shrink-0" />}
                      <span className="grid min-w-0 flex-1">
                        <span className="truncate">{p.title}</span>
                        <span className="truncate text-xs text-muted-foreground">
                          {kindName(p)} · <span className="font-mono">{p.folder || "/"}</span>
                        </span>
                      </span>
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            ) : (
              <span className="min-w-0 truncate px-1.5 text-md font-medium" title={paper.title}>
                {paper.title}
              </span>
            )}
            {paper.kind === "slides" && <span className="shrink-0 rounded border px-1.5 py-px text-2xs text-muted-foreground">{kindName(paper)}</span>}
            <span className="flex min-w-0 items-center gap-1.5 px-1.5 text-xs text-muted-foreground" role="status">
              {marp ? null : busy ? <Loader2 className="size-3.5 shrink-0 animate-spin" /> : last?.status === "failed" ? <CircleAlert className="size-3.5 shrink-0 text-destructive-foreground" /> : null}
              <span className="truncate">{marp ? "Rendered in your browser" : buildLine(last, Date.now(), st?.runningOther)}</span>
            </span>
          </div>
          <div className="flex shrink-0 flex-wrap items-center gap-1.5">
            {!marp && (
              <Button size="sm" variant="outline" onClick={() => void build()} disabled={!st?.canBuild.ok || busy} title={st?.canBuild.ok ? `Build the PDF in your workspace. ${buildAudience(myDrafts.length)}` : st?.canBuild.reason || undefined}>
                <Hammer /> Build
              </Button>
            )}
            <Button size="sm" onClick={() => setSaving(true)} disabled={!myDrafts.length}>
              <Save /> Save{myDrafts.length ? ` (${myDrafts.length})` : ""}
            </Button>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="sm" variant="outline">
                  <Download /> Export <ChevronDown />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {marp ? (
                  <DropdownMenuItem onSelect={() => marpView.current?.print()}>
                    <Printer /> Print or save as PDF
                  </DropdownMenuItem>
                ) : (
                  <DropdownMenuItem asChild disabled={!showing}>
                    <a href={showing ? pdfUrl(projectId, paper.id, showing, true) : undefined} download>
                      <Download /> Download PDF
                    </a>
                  </DropdownMenuItem>
                )}
                {codeTab && (
                  <DropdownMenuItem asChild>
                    <Link href={`/projects/${encodeURIComponent(projectId)}/code`}>
                      <FileText /> Source, with the project's code
                    </Link>
                  </DropdownMenuItem>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="icon" variant="ghost" className="size-8" aria-label={paper.kind === "slides" ? "More for these slides" : "More for this paper"}>
                  <Ellipsis />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onSelect={() => setNaming(true)}>
                  <FilePlus2 /> New file
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={() => figureInput.current?.click()}>
                  <Upload /> Upload a figure
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={() => setRenaming(true)}>
                  <Pencil /> Rename
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem onSelect={start} disabled={!canStart}>
                  <Plus /> Start another paper or slides
                </DropdownMenuItem>
                <DropdownMenuItem
                  onSelect={() => {
                    const people = st?.othersPeople || [];
                    ask({
                      title: paper.kind === "slides" ? "Remove these slides from the list?" : "Remove this paper from the list?",
                      text: `Its files stay in the project's code. Its comments, drafts and builds go.${
                        people.length ? ` ${namesList(people.map((p) => p.name))} ${people.length === 1 ? "has" : "have"} unsaved changes in it, not in the code, which go too.` : ""
                      }`,
                      label: "Remove",
                      action: async () => {
                        // Asked again with the names now, when they changed since.
                        try {
                          await removePaper(projectId, paper.id, removeCount.current ?? people.length);
                        } catch (e) {
                          if (e instanceof ApiError && e.code === OTHERS_DRAFTS) removeCount.current = (await state.refetch()).data?.othersPeople?.length ?? 0;
                          throw e;
                        }
                        client.invalidateQueries({ queryKey: paperKeys.list(projectId) });
                        toast(`Removed “${paper.title}” from the list`);
                      },
                    });
                    removeCount.current = null;
                  }}
                >
                  <Trash2 /> Remove from the list
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
            <input ref={figureInput} type="file" className="hidden" accept={figureTypes(paper.format).map((t) => `.${t}`).join(",")} onChange={(e) => void addFigure(e.target.files).finally(() => (e.target.value = ""))} />
          </div>
        </div>
        {!marp && !st?.canBuild.ok && st?.canBuild.reason && <p className="px-1.5 text-xs text-muted-foreground">{st.canBuild.reason}</p>}
        {!marp && st?.canBuild.ok && <p className="px-1.5 text-xs text-muted-foreground">{buildAudience(myDrafts.length)}</p>}
        {last?.status === "failed" && last.error && !problems.length && <p className="px-1.5 text-xs text-destructive-foreground">{last.error}</p>}
        {problems.length > 0 && (
          <div className="grid gap-1">
            <button type="button" onClick={() => setShowProblems((v) => !v)} aria-expanded={showProblems} className="flex w-fit items-center gap-1 px-1.5 text-xs text-muted-foreground hover:text-foreground">
              <AlertTriangle className="size-3.5" /> {problemSummary(problems)}
              <ChevronDown className={cn("size-3.5 transition-transform", showProblems && "rotate-180")} />
            </button>
            {showProblems && (
              <ul className="grid max-h-48 grid-cols-[minmax(0,1fr)] overflow-y-auto">
                {problems.map((p, i) => (
                  <li key={i}>
                    <button
                      type="button"
                      disabled={!p.path || !p.line}
                      onClick={() => p.path && p.line && void goTo(p.path, p.line)}
                      className="flex w-full min-w-0 items-baseline gap-2 rounded-md px-1.5 py-0.5 text-left text-xs enabled:hover:bg-accent"
                    >
                      <span className={cn("shrink-0 font-medium", p.severity === "error" ? "text-destructive-foreground" : "text-amber")}>{p.severity === "error" ? "Error" : "Warning"}</span>
                      <span className="max-w-[40%] shrink-0 truncate font-mono text-muted-foreground">
                        {p.path ? inFolder(p.path, paper.folder) : p.file || ""}
                        {p.line ? `:${p.line}` : ""}
                      </span>
                      <span className="min-w-0 flex-1 truncate" title={p.message}>
                        {p.message}
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
        <BuildLogs mine={last && (last.status === "done" || last.status === "failed") ? last.logTail || "" : null} main={st?.mainPdf ? st.mainPdf.logTail || "" : null} />
        {summary && (
          <div className="grid gap-1">
            <button
              type="button"
              onClick={() => setShowNumbers((v) => !v)}
              aria-expanded={showNumbers}
              disabled={!numberItems.length}
              className="flex w-fit max-w-full min-w-0 items-center gap-1 px-1.5 text-left text-xs text-muted-foreground enabled:hover:text-foreground"
            >
              <Hash className={cn("size-3.5 shrink-0", numberItems.some((i) => i.outcome !== "matches" || i.newer) && "text-amber")} />
              <span className="min-w-0">{summary}</span>
              {numberItems.length > 0 && <ChevronDown className={cn("size-3.5 shrink-0 transition-transform", showNumbers && "rotate-180")} />}
            </button>
            {showNumbers && numberItems.length > 0 && <NumbersList items={numberItems} folder={paper.folder} go={(item) => void goTo(item.path, item.line)} fix={fixNumber} />}
          </div>
        )}
      </div>

      {/* One pane at a time on a phone or a narrow window. */}
      <div role="tablist" aria-label="Show" className="flex rounded-lg border bg-card p-0.5 xl:hidden">
        {(
          [
            ["write", "Write"],
            ["pdf", marp ? "Slides" : "PDF"],
            ["comments", commentCount ? `Comments (${commentCount})` : "Comments"],
          ] as const
        ).map(([id, label]) => (
          <button key={id} type="button" role="tab" aria-selected={pane === id} onClick={() => setPane(id)} className={cn("flex-1 rounded-md px-2 py-1.5 text-md", pane === id ? "bg-secondary font-medium" : "text-muted-foreground")}>
            {label}
          </button>
        ))}
      </div>

      {/* Wide: the text with its comments beside the PDF, and the files and outline to
          the left once there is room for them. */}
      <div className="grid h-[calc(100dvh-13rem)] min-h-[480px] grid-cols-1 overflow-hidden rounded-lg border bg-card xl:h-[calc(100dvh-15rem)] xl:min-h-[560px] xl:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)] 2xl:grid-cols-[11rem_minmax(0,1.4fr)_minmax(0,1fr)]">
        <div className="hidden min-h-0 border-r border-line-soft 2xl:flex 2xl:flex-col">{leftColumn}</div>
        <div className={cn("min-h-0 min-w-0 flex-col xl:flex xl:border-r xl:border-line-soft", pane === "write" ? "flex" : "hidden")}>
          {/* Narrower, the files and outline fold above the text. */}
          <details className="shrink-0 border-b border-line-soft 2xl:hidden">
            <summary className="cursor-pointer px-2.5 py-1.5 text-xs text-muted-foreground">Files and outline</summary>
            <div className="max-h-64 overflow-y-auto">{leftColumn}</div>
          </details>
          <div className="flex min-h-0 min-w-0 flex-1">
            {editorPane}
            <div className="hidden w-56 shrink-0 border-l border-line-soft xl:flex xl:min-h-0 xl:flex-col">{commentsPanel}</div>
          </div>
        </div>
        <div className={cn("min-h-0 min-w-0 flex-col xl:flex", pane === "pdf" ? "flex" : "hidden")}>{marp ? slidesPane : pdfPane}</div>
        <div className={cn("min-h-0 min-w-0 flex-col xl:hidden", pane === "comments" ? "flex" : "hidden")}>{commentsPanel}</div>
      </div>

      <SaveDialog
        open={saving}
        onOpenChange={(o) => {
          setSaving(o);
          if (!o) setConflicts(null);
        }}
        paths={myDrafts}
        placeholder={saveMessage(myDrafts, existing)}
        onSave={async (message) => {
          if (!(await flush())) throw new Error(NOT_KEPT);
          afterSave(await savePaper(projectId, paper.id, message ? { message } : {}));
        }}
        conflicts={conflicts?.list ?? null}
        at={conflicts?.main}
        onChoose={async (choices) =>
          afterSave(await savePaper(projectId, paper.id, { choices, main: conflicts!.main, revisions: Object.fromEntries(conflicts!.list.map((c) => [c.path, c.revision])) }))
        }
        onEdit={async (c) => {
          await putDraft(projectId, paper.id, { path: c.path, base: conflicts!.main, content: c.merged!, revision: c.revision });
          setConflicts(null);
          setSaving(false);
          client.removeQueries({ queryKey: paperKeys.file(projectId, paper.id, c.path) });
          setOpen(null);
          setPath(c.path);
          refreshPaper(client, projectId, paper.id);
        }}
      />
      {checked && <InsertNumberDialog open={inserting} onOpenChange={setInserting} runs={checked.runs} metric={checked.metric} insert={insertNumber} />}
      <NameDialog
        open={renaming}
        onOpenChange={setRenaming}
        title={paper.kind === "slides" ? "Rename the slides" : "Rename the paper"}
        label="Title"
        initial={paper.title}
        maxLength={LIMITS.title}
        submit={async (title) => {
          await renamePaper(projectId, paper.id, title);
          client.invalidateQueries({ queryKey: paperKeys.list(projectId) });
        }}
      />
      <NameDialog
        open={naming}
        onOpenChange={setNaming}
        title="New file"
        label={paper.folder ? `Name, in ${paper.folder}/` : "Name"}
        initial="sections/"
        maxLength={300}
        submit={async (name) => {
          const clean = name.replace(/^\/+/, "");
          const target = paper.folder ? `${paper.folder}/${clean}` : clean;
          await goTo(target);
        }}
      />
      {confirm}
    </div>
  );
}

/** The end of a finished build's log, opened from the problems area: the person's own
 *  build, and the build that made the PDF of main, for everyone who may read that PDF.
 *  It scrolls inside its box and wraps long lines, so the pane keeps its width. */
export function BuildLogs({ mine, main }: { mine: string | null; main: string | null }) {
  const [open, setOpen] = useState<"mine" | "main" | null>(null);
  const logs = ([["mine", mine, "Log of your build"], ["main", main, "Log of main’s build"]] as const).filter(([, text]) => text !== null);
  if (!logs.length) return null;
  const shown = logs.find(([which]) => which === open);
  return (
    <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-1">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-1.5">
        {logs.map(([which, , label]) => (
          <button
            key={which}
            type="button"
            onClick={() => setOpen((v) => (v === which ? null : which))}
            aria-expanded={open === which}
            className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground"
          >
            <ScrollText className="size-3.5" /> {label}
            <ChevronDown className={cn("size-3.5 transition-transform", open === which && "rotate-180")} />
          </button>
        ))}
      </div>
      {shown && (
        <pre
          tabIndex={0}
          aria-label={shown[2]}
          className="max-h-64 min-w-0 overflow-auto whitespace-pre-wrap rounded-md border bg-muted/40 p-2 font-mono text-[11px] leading-snug [overflow-wrap:anywhere]"
        >
          {shown[1] || "This build left no log."}
        </pre>
      )}
    </div>
  );
}

/** "Ana", "Ana and Ben", "Ana, Ben and Cat". */
function namesList(names: string[]) {
  return names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names.at(-1)}` : names.join("");
}

function problemSummary(problems: Problem[]) {
  const errors = problems.filter((p) => p.severity === "error").length;
  const warnings = problems.length - errors;
  return [errors ? `${errors} error${errors === 1 ? "" : "s"}` : "", warnings ? `${warnings} warning${warnings === 1 ? "" : "s"}` : ""].filter(Boolean).join(" · ");
}

function NameDialog({
  open,
  onOpenChange,
  title,
  label,
  initial,
  maxLength,
  submit,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  label: string;
  initial: string;
  maxLength: number;
  submit: (value: string) => Promise<unknown>;
}) {
  const { busy, error, onSubmit } = useSubmit(async (data) => {
    const value = String(data.get("paper-name") || "").trim();
    if (!value) return;
    await submit(value);
    onOpenChange(false);
  });
  return (
    <FormDialog open={open} onOpenChange={onOpenChange} title={title}>
      <form onSubmit={onSubmit} className="grid gap-4">
        <TextField id="paper-name" label={label} defaultValue={initial} maxLength={maxLength} required autoFocus />
        <FormError message={error} />
        <FormActions>
          <Button type="submit" disabled={busy}>
            {title === "New file" ? "Open" : "Save"}
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}
