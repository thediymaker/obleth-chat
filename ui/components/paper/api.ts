"use client";

// A project's papers and slides (api/src/paper): the list, one paper's files and
// state, each file with the person's draft, Save, figures, builds, comments, and the
// numbers tied to research runs. The Paper tab learns of other people's saves, drafts
// and builds by polling the light state route.

import { useQuery, type QueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api";

export type TemplateId = "article" | "acm" | "ieee";
export type DeckFormat = "beamer" | "marp";
export interface Person {
  id: string;
  name: string;
}
export interface Paper {
  id: string;
  projectId: string;
  kind: "paper" | "slides";
  /** How slides are written; null for a paper. */
  format: DeckFormat | null;
  title: string;
  folder: string;
  mainFile: string;
  mainPath: string;
  template: TemplateId | DeckFormat | null;
  createdBy: Person | null;
  createdAt: string;
  updatedAt: string;
}
export interface PaperList {
  papers: Paper[];
  limit: number;
  templates: { id: TemplateId; name: string }[];
  decks?: { id: DeckFormat; name: string }[];
}
export interface PaperFile {
  path: string;
  size: number | null;
  kind: "text" | "figure" | "other";
}
export interface Problem {
  /** The file as TeX named it. */
  file: string | null;
  /** Its place in the project, when it is one of the paper's files. */
  path: string | null;
  line: number | null;
  severity: "error" | "warning";
  message: string;
}
export interface Build {
  status: "running" | "done" | "failed" | "waiting";
  waiting: boolean;
  startedAt?: string;
  finishedAt?: string | null;
  durationMs?: number | null;
  mainSha?: string | null;
  drafts?: boolean;
  pages?: number | null;
  logTail?: string;
  problems: Problem[];
  error?: string | null;
  pdf: boolean;
  pdfAt?: string | null;
}
export interface MainPdf {
  bytes: number;
  pages: number | null;
  mainSha: string | null;
  builtBy: string | null;
  builtAt: string;
  /** The end of the log of the build that made it. */
  logTail?: string;
}
export interface DraftInfo {
  path: string;
  base: string;
  updatedAt: string;
  bytes: number;
}
export interface OtherDraft {
  path: string;
  person: Person;
  updatedAt: string;
}
export interface PaperState {
  paper: Paper;
  main: { sha: string; commits: number } | null;
  drafts: DraftInfo[];
  others: OtherDraft[];
  /** Everyone else with unsaved text in the paper. */
  othersPeople?: Person[];
  build: Build | null;
  mainPdf: MainPdf | null;
  canBuild: { ok: boolean; reason: string | null };
  /** The title of another paper of the person's that is building now. */
  runningOther?: string | null;
}
export interface PaperDetail extends PaperState {
  files: PaperFile[];
  filesAt: string | null;
}
export interface FileDetail {
  path: string;
  kind: PaperFile["kind"];
  main: { sha: string; exists: boolean; size?: number; tooLarge?: boolean; binary?: boolean; content?: string | null } | null;
  draft: { content: string; base: string; updatedAt: string } | null;
  /** The text the draft began from, when main has moved since. */
  base: { sha: string; content: string | null } | null;
}
export interface Conflict {
  path: string;
  mine: string;
  theirs: string | null;
  merged: string | null;
  removed: boolean;
  by: string[];
  /** The person's stored draft of the file when the clash was found. */
  revision: string;
}
export type SaveResult =
  | { state: "saved"; main: string; saved: string[]; message: string }
  | { state: "unchanged"; main?: string }
  | { state: "conflict"; main: string; conflicts: Conflict[] };
/** A change to one line, in the editor's own units (UTF-16). */
export interface LineEdit {
  from: number;
  to: number;
  text: string;
}
export interface NumberFix {
  label: string;
  /** Last first, so each applies to the line as it was. */
  edits: LineEdit[];
}
export type NumberOutcome = "matches" | "differs" | "no-run" | "no-value" | "unfinished";
/** One marker at the end of a line, checked against its run. */
export interface NumberItem {
  path: string;
  line: number;
  /** The line as the check read it; a fix applies only while the line is still this. */
  lineText: string;
  sentence: string;
  marker: { text: string; run: number; name: string | null };
  outcome: NumberOutcome;
  /** The value's name as the runs print it. */
  name: string;
  /** What the run printed under it. */
  printed: string | null;
  status: string | null;
  /** The number of the line that matches, or the nearest one. */
  number: { written: string; relative: number | null } | null;
  fix: NumberFix | null;
  newer: { run: number; printed: string; fix: NumberFix } | null;
}
export interface RunValues {
  number: number;
  title: string;
  status: string;
  values: { name: string; value: string }[];
}
export type Numbers =
  | { available: false }
  | {
      available: true;
      metric: string;
      counts: { total: number; matches: number; differs: number; noRun: number; noValue: number; unfinished: number; newer: number };
      items: NumberItem[];
      runs: RunValues[];
    };
export interface Comment {
  id: string;
  parentId: string | null;
  path: string;
  quote: string;
  prefix: string;
  suffix: string;
  position: number;
  line: number;
  body: string;
  madeBy: "person" | "assistant";
  author: Person | null;
  mine: boolean;
  createdAt: string;
  editedAt: string | null;
  resolvedBy: Person | null;
  resolvedAt: string | null;
}

/** The limits the API keeps to (api/src/paper). */
export const LIMITS = { title: 200, comment: 2000, openComments: 500, papers: 10, text: 500_000, figure: 10 * 1024 * 1024, startBody: 4 * 1024 * 1024 } as const;
/** The figures a paper's folder takes: LaTeX places PNG, JPEG and PDF; a Marp deck, drawn by the browser, shows PNG, JPEG, GIF, WebP and SVG, and no PDF. */
export function figureTypes(format: string | null | undefined): string[] {
  return format === "marp" ? ["png", "jpg", "jpeg", "gif", "webp", "svg"] : ["png", "jpg", "jpeg", "pdf"];
}

const enc = encodeURIComponent;
export const papersPath = (projectId: string) => `/api/projects/${enc(projectId)}/papers`;
export const paperPath = (projectId: string, paperId: string) => `${papersPath(projectId)}/${enc(paperId)}`;
export const pdfUrl = (projectId: string, paperId: string, build: "mine" | "main", download = false) =>
  `${paperPath(projectId, paperId)}/pdf?build=${build}${download ? "&download=true" : ""}`;
export const figureUrl = (projectId: string, paperId: string, path: string) => `${paperPath(projectId, paperId)}/figures?path=${enc(path)}`;

export const paperKeys = {
  list: (projectId: string) => ["papers", projectId] as const,
  detail: (projectId: string, paperId: string) => ["paper", projectId, paperId] as const,
  state: (projectId: string, paperId: string) => ["paper-state", projectId, paperId] as const,
  file: (projectId: string, paperId: string, path: string) => ["paper-file", projectId, paperId, path] as const,
  comments: (projectId: string, paperId: string) => ["paper-comments", projectId, paperId] as const,
  numbers: (projectId: string, paperId: string) => ["paper-numbers", projectId, paperId] as const,
  figure: (projectId: string, paperId: string, path: string) => ["paper-figure", projectId, paperId, path] as const,
};

export function usePapers(projectId: string) {
  return useQuery({ queryKey: paperKeys.list(projectId), queryFn: () => api.request<PaperList>(papersPath(projectId)) });
}

/** The paper with its files, read again when main moves (`at`). */
export function usePaperDetail(projectId: string, paperId: string | null, at: string | null | undefined) {
  return useQuery({
    queryKey: [...paperKeys.detail(projectId, paperId || ""), at ?? ""],
    queryFn: () => api.request<PaperDetail>(paperPath(projectId, paperId!)),
    enabled: !!paperId,
    placeholderData: (previous) => previous,
  });
}

/** Read closely while a build runs or waits, now and then otherwise. */
export const stateRefetch = (state: PaperState | undefined) =>
  state?.build && (state.build.status === "running" || state.build.status === "waiting" || state.build.waiting) ? 2_000 : 10_000;

export function usePaperState(projectId: string, paperId: string | null) {
  return useQuery({
    queryKey: paperKeys.state(projectId, paperId || ""),
    queryFn: () => api.request<PaperState>(`${paperPath(projectId, paperId!)}/state`),
    enabled: !!paperId,
    refetchInterval: (query) => stateRefetch(query.state.data),
  });
}

export function useComments(projectId: string, paperId: string | null) {
  return useQuery({
    queryKey: paperKeys.comments(projectId, paperId || ""),
    queryFn: () => api.request<{ comments: Comment[] }>(`${paperPath(projectId, paperId!)}/comments`),
    enabled: !!paperId,
    refetchInterval: 15_000,
  });
}

/** The paper's numbers checked against its runs, read again when `at` changes (main
 *  moved, or the person's drafts were kept). */
export function useNumbers(projectId: string, paperId: string, at: string) {
  return useQuery({
    queryKey: [...paperKeys.numbers(projectId, paperId), at],
    queryFn: () => api.request<Numbers>(`${paperPath(projectId, paperId)}/numbers`),
    placeholderData: (previous) => previous,
    refetchInterval: 60_000,
  });
}

export const fetchFile = (projectId: string, paperId: string, path: string) =>
  api.request<FileDetail>(`${paperPath(projectId, paperId)}/file?path=${enc(path)}`);
/** Up to 30 text files of one revision of main in one request, each with the person's draft (no `base`). */
export const fetchFiles = async (projectId: string, paperId: string, paths: string[]) =>
  (await api.request<{ files: FileDetail[] }>(`${paperPath(projectId, paperId)}/files`, { method: "POST", body: { paths } })).files;

/** `text` and `references` take the place of a template's main file and refs.bib, as a chat's suggestion wrote them. */
export const startPaper = (projectId: string, body: { title: string; kind?: "paper" | "slides"; template?: TemplateId | DeckFormat; folder?: string; main?: string; text?: string; references?: string }) =>
  api.request<{ paper: Paper }>(papersPath(projectId), { method: "POST", body });
export const renamePaper = (projectId: string, paperId: string, title: string) =>
  api.request<{ paper: Paper }>(paperPath(projectId, paperId), { method: "PATCH", body: { title } });
/** `others` is how many other people the person was told have unsaved drafts in it; the server refuses (OTHERS_DRAFTS) when that changed. */
export const removePaper = (projectId: string, paperId: string, others: number) => api.request(`${paperPath(projectId, paperId)}?others=${others}`, { method: "DELETE" });
/** The error code of a removal refused because others' unsaved drafts changed since. */
export const OTHERS_DRAFTS = "others_drafts";
/** `revision` is the stored draft the text was typed over (its `updatedAt`), or null for
 *  none; the server refuses the write (DRAFT_CHANGED) when a newer one is stored. */
export const putDraft = (projectId: string, paperId: string, body: { path: string; base: string; content: string; revision: string | null }) =>
  api.request<{ draft: { path: string; base: string; updatedAt: string } }>(`${paperPath(projectId, paperId)}/draft`, { method: "PUT", body });
export const discardDraft = (projectId: string, paperId: string, path: string, revision: string | null) =>
  api.request(`${paperPath(projectId, paperId)}/draft?path=${enc(path)}${revision ? `&revision=${enc(revision)}` : ""}`, { method: "DELETE" });
/** The error code of a draft write refused because the stored draft changed since. */
export const DRAFT_CHANGED = "draft_changed";
/** Choices on a clash carry the main and the draft revisions it showed; when either moved since, the clash comes back. */
export const savePaper = (
  projectId: string,
  paperId: string,
  body: { message?: string; paths?: string[]; choices?: Record<string, "mine" | "theirs">; main?: string; revisions?: Record<string, string> },
) =>
  api.request<SaveResult>(`${paperPath(projectId, paperId)}/save`, { method: "POST", body });
export const buildPaper = (projectId: string, paperId: string) => api.request<PaperState>(`${paperPath(projectId, paperId)}/build`, { method: "POST" });
export const uploadFigure = (projectId: string, paperId: string, path: string, file: Blob) =>
  api.request<{ path: string; main: string }>(`${paperPath(projectId, paperId)}/figures?path=${enc(path)}`, {
    method: "POST",
    raw: file,
    contentType: "application/octet-stream",
  });
export const addComment = (
  projectId: string,
  paperId: string,
  body: { path?: string; quote?: string; prefix?: string; suffix?: string; position?: number; line?: number; body: string; parentId?: string },
) => api.request<{ comment: Comment }>(`${paperPath(projectId, paperId)}/comments`, { method: "POST", body });
export const changeComment = (projectId: string, paperId: string, id: string, body: { body?: string; resolved?: boolean }) =>
  api.request<{ comment: Comment }>(`${paperPath(projectId, paperId)}/comments/${enc(id)}`, { method: "PATCH", body });
export const deleteComment = (projectId: string, paperId: string, id: string) =>
  api.request(`${paperPath(projectId, paperId)}/comments/${enc(id)}`, { method: "DELETE" });

/** Reads every query of one paper again, after a change of the person's own. */
export function refreshPaper(client: QueryClient, projectId: string, paperId: string) {
  client.invalidateQueries({ queryKey: paperKeys.state(projectId, paperId) });
  client.invalidateQueries({ queryKey: paperKeys.detail(projectId, paperId) });
}
