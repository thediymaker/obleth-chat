"use client";

// How a reply that used tools shows its work. While it runs: one live
// card (what it is doing now, its stages, the pane of what is happening, the latest
// thought and steps, a Steer box). When it is done: what changed and whether it
// works, checkpoints, and a "Show work" trace in which each thought sits before the
// step it led to.

import { Bookmark, Check, ChevronDown, Clock, Download, File, Globe, MessageSquare, Orbit, PanelLeft, Play, Terminal, Users } from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Pill } from "@/components/manage/kit";
import { api } from "@/lib/api";
import { clock } from "@/lib/chat/composer";
import { steerDraft } from "@/lib/chat/steer-draft";
import { changeOf, FILE_TOOLS, filterOf, gist, isLive, runState, stagesOf, stats as statsOf, steerPlaceholder, stepMark, stepTime, browsing, TOOL_ICONS, workOf, type ChangeItem, type Row, type Stats, type Work } from "@/lib/chat/turn";
import type { ActivityEntry, Message } from "@/lib/chat/types";
import { cn } from "@/lib/utils";
import { versionLabels } from "@/lib/chat/build-view";
import { useChatStore } from "./chat-provider";
import { NamedIcon } from "./icon";
import { Markdown } from "./markdown-view";
import { duration, count, compact } from "@/lib/format";
import { JobCards } from "./job-card";
import { FolderCards } from "./globus-folder";
import { TransferCards } from "./transfer-card";
import { AFTER_FOLDER, FolderChange, folderChangeOf, folderForChat, OWNER_ANSWERS, visibleText } from "./folder-change";
import { UNSUPPORTED } from "@/lib/folders/support";
import { folderConnection, useConnections } from "@/components/connections/connections";

const MARK_TONE: Record<string, string> = {
  bad: "text-destructive-foreground",
  now: "text-signal",
  off: "text-faint",
  warn: "text-amber",
  ok: "text-focus-border",
  next: "text-faint",
};

/** A second counter for live times. */
function useNow(active: boolean) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active]);
  return now;
}

/** Alive: a dot with one soft ring leaving it. Amber when it waits for the person. */
function LiveDot({ tone = "signal", className }: { tone?: "signal" | "amber"; className?: string }) {
  const fill = tone === "amber" ? "bg-amber" : "bg-signal";
  return (
    <span className={cn("relative inline-flex size-2 shrink-0", className)} aria-hidden="true">
      <span className={cn("signal-pulse absolute inset-0 rounded-full", fill)} />
      <span className={cn("absolute inset-0 rounded-full", fill)} />
    </span>
  );
}

// A row of the trace sits on a rail: its mark, and a line down to the next row.
const RAIL_ROW = "relative flex gap-3 pb-3 last:pb-0 before:absolute before:top-[22px] before:bottom-px before:left-[9px] before:w-px before:bg-line-strong last:before:hidden";
const RAIL_MARK: Record<string, string> = {
  ok: "border-line-strong text-text-2",
  now: "border-signal bg-signal/15 text-signal",
  bad: "border-destructive text-destructive-foreground",
  warn: "border-amber/60 text-amber",
  off: "border-dashed border-line-strong text-faint",
  next: "border-dashed border-line-strong text-faint",
};
function RailMark({ mark, children }: { mark: string; children: React.ReactNode }) {
  return (
    <span className={cn("relative z-[1] flex size-[19px] shrink-0 items-center justify-center rounded-full border bg-card [&_svg]:size-[11px]", RAIL_MARK[mark] || RAIL_MARK.ok)} aria-hidden="true">
      {children}
    </span>
  );
}

function Lines({ s }: { s: ActivityEntry }) {
  return (
    <>
      {s.added ? <span className="text-success"> +{s.added}</span> : null}
      {s.removed ? <span className="text-destructive-foreground"> −{s.removed}</span> : null}
    </>
  );
}

function FileButton({ path }: { path: string }) {
  const store = useChatStore();
  return (
    <button type="button" className="font-mono text-[12px] underline-offset-2 hover:underline" onClick={() => store.workspace.openFile(store.route.id, path)}>
      {path}
    </button>
  );
}

/** A step in words: what it did, the file it wrote, the host it browsed. */
function StepText({ s }: { s: ActivityEntry }) {
  const store = useChatStore();
  // A folder step's line is the server's, with what the folder or the model wrote in it drawn as marks.
  if (s.service === "folder") return <>{visibleText(String(s.summary || s.tool || ""))}</>;
  if (s.tool === "delegate") {
    const model = s.workerModel || s.agents?.[0]?.model,
      getting = s.status === "running" && !s.agents && s.detail;
    return (
      <>
        {s.summary || "Sent agents"}
        {model && <span className="text-faint"> · {model}</span>}
        {getting && <span className="text-faint"> · {s.detail}</span>}
      </>
    );
  }
  if (s.path && FILE_TOOLS.has(s.tool || ""))
    return (
      <>
        {s.tool === "write_file" ? "Wrote" : "Edited"} <FileButton path={s.path} />
        <Lines s={s} />
      </>
    );
  if (s.tool === "run_in_terminal" && s.command)
    return (
      <>
        Opened <code className="rounded bg-muted px-1 font-mono text-[12px]">{s.command}</code> in the terminal{" "}
        <button type="button" className="text-sm text-muted-foreground underline-offset-2 hover:underline" onClick={() => store.workspace.runInTerminal(store.route.id, s.command)}>
          Run again
        </button>
      </>
    );
  if (s.tool === "plan" && Array.isArray(s.files)) return <>Planned {count(s.files.length, "file")}</>;
  if (browsing(s) && s.url) {
    let host = "";
    try {
      host = new URL(s.url).host;
    } catch {
      // Not a URL.
    }
    return (
      <>
        {s.summary || s.tool}
        {host && s.tool !== "browser_open" && <span className="text-faint"> · {host}</span>}
      </>
    );
  }
  return <>{s.summary || s.tool}</>;
}

const DECISIONS: ["allow" | "chat" | "routine" | "deny", (s: ActivityEntry) => string, boolean][] = [
  ["allow", (s) => (s.question ? "Allow once" : "Allow"), true],
  ["chat", (s) => s.remember || "Allow for this chat", false],
  ["routine", () => "Allow for this routine", false],
  ["deny", () => "Deny", false],
];
const decisionTitle = (decision: string, s: ActivityEntry) =>
  decision === "chat" && folderForChat(s)
    ? folderForChat(s)
    : decision === "chat"
      ? `Run ${s.summary} without asking for the rest of this chat`
      : decision === "routine"
        ? `Run ${s.summary} without asking in this routine's runs from now on`
        : undefined;
/** The answers a waiting step offers. `denyOnly` when what it would do cannot be shown in
 *  full; a step that always asks (the server marks it `alwaysAsks`) offers no "for this chat". */
function Decisions({ s, size = "xs", denyOnly = false }: { s: ActivityEntry; size?: "xs" | "sm"; denyOnly?: boolean }) {
  const store = useChatStore();
  const [busy, setBusy] = useState(false);
  // A card in a routine's run may allow the tool for the routine, when the change
  // cannot destroy anything (the server says so with `routine`).
  const decisions = DECISIONS.filter(([decision]) => (denyOnly ? decision === "deny" : (decision !== "routine" || s.routine) && !(decision === "chat" && s.alwaysAsks === true)));
  return (
    <>
      {decisions.map(([decision, label, primary]) => (
        <Button
          key={decision}
          size={size}
          variant={primary ? "default" : "outline"}
          disabled={busy}
          title={decisionTitle(decision, s)}
          onClick={async () => {
            setBusy(true);
            await store.decide(s.id!, decision, s.generationId);
            setBusy(false);
          }}
        >
          {label(s)}
        </Button>
      ))}
    </>
  );
}
const EYEBROW_ASK = "text-2xs font-medium tracking-[.08em] text-amber uppercase";
function Approval({ s, denyOnly }: { s: ActivityEntry; denyOnly?: boolean }) {
  const store = useChatStore();
  if (store.shared) return <p className="mt-1 text-sm text-muted-foreground">{OWNER_ANSWERS}</p>;
  return (
    <div className="mt-2 grid gap-2 rounded-lg border border-amber/40 bg-amber/[0.06] px-3 py-2.5">
      <span className={EYEBROW_ASK}>Needs your say</span>
      <span className="text-md">{s.question || `Allow ${s.connection || "this tool"} to run this?`}</span>
      {s.afterFolder === true && <span className="text-sm text-muted-foreground">{AFTER_FOLDER}</span>}
      <div className="flex flex-wrap items-center gap-2">
        <Decisions s={s} denyOnly={denyOnly} />
      </div>
    </div>
  );
}

/** A routine's run that stopped at a step for the person's say, after it ended: what
 *  they can do now, without a run waiting for the answer. */
function Unanswered({ s }: { s: ActivityEntry }) {
  const [state, setState] = useState<"" | "busy" | "done">("");
  const routine = s.routine as { id: string; name: string; connectionId?: string; tool?: string } | undefined;
  async function allow() {
    setState("busy");
    try {
      await api.request(`/api/routines/${encodeURIComponent(routine!.id)}/grants`, { method: "POST", body: { connectionId: routine!.connectionId, tool: routine!.tool } });
      setState("done");
    } catch (e) {
      toast((e as Error).message);
      setState("");
    }
  }
  return (
    <div className="mt-2 grid gap-2 rounded-lg border border-amber/40 bg-amber/[0.06] px-3 py-2.5">
      <span className={EYEBROW_ASK}>Needs your say</span>
      <span className="text-md">The run stopped here, since nobody was there to answer. Reply in this chat to carry on, and you will be asked again.</span>
      {routine?.connectionId && routine.tool && (
        <div className="flex flex-wrap items-center gap-2">
          {state === "done" ? (
            <span className="text-sm text-text-2">Allowed for “{routine.name}” from its next run.</span>
          ) : (
            <Button size="xs" variant="outline" disabled={state === "busy"} onClick={allow} title={`Run ${s.summary} without asking in this routine's runs from now on`}>
              Allow for this routine
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * A device step this browser carries out: what it is doing, or the button that
 * attaches the device when the call waits for it in this tab.
 */
function DeviceStep({ s }: { s: ActivityEntry }) {
  const store = useChatStore();
  const [, bump] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => store.devices.subscribe(() => bump((n) => n + 1)), [store]);
  const waiting = s.id ? store.devices.waiting(s.id) : undefined;
  const progress = s.id ? store.devices.progress(s.id) : "";
  if (!store.devices.supported())
    return <p className="mt-1.5 text-sm text-amber">This browser cannot reach devices. Open this chat in Chrome or Edge, with the device plugged in.</p>;
  if (waiting)
    return (
      <div className="mt-2 flex flex-wrap items-center gap-2 rounded-md border border-amber/40 bg-amber/5 px-2.5 py-2 text-sm">
        <span className="min-w-0 flex-1">{waiting.connection} is not attached in this browser tab. Plug it in and pick its port.</span>
        <Button
          size="xs"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            setError("");
            try {
              await store.devices.attach({ id: waiting.connectionId, name: waiting.connection });
            } catch (e) {
              setError((e as Error).message);
            }
            setBusy(false);
          }}
        >
          Attach {waiting.connection}
        </Button>
        {error && <span className="basis-full text-destructive-foreground">{error}</span>}
      </div>
    );
  return progress ? <p className="mt-1 text-sm text-muted-foreground">{progress}</p> : null;
}

/**
 * A folder step this browser may carry out: the note when this browser cannot open
 * folders, or the button that opens the folder when the call waits for it in this tab.
 * Nothing otherwise, since another tab of this browser may be carrying it out.
 */
function FolderStep({ s }: { s: ActivityEntry }) {
  const store = useChatStore();
  const [, bump] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  // Loaded before the click, so the browser's prompt is the first thing Open waits for.
  const connections = useConnections().data;
  useEffect(() => store.folders.subscribe(() => bump((n) => n + 1)), [store]);
  const support = store.folders.support();
  if (support !== "ok") return <p className="mt-1.5 text-sm text-amber">{UNSUPPORTED[support]}</p>;
  const waiting = s.generationId && s.id ? store.folders.waiting(s.generationId, s.id) : undefined;
  if (!waiting) return null;
  const c = connections?.find((x) => x.id === waiting.connectionId);
  const open = async () => {
    if (!c) return;
    setBusy(true);
    setError("");
    try {
      await store.folders.open(folderConnection(c));
    } catch (e) {
      if ((e as Error).name !== "AbortError") setError((e as Error).message);
    }
    setBusy(false);
  };
  return (
    <div aria-live="polite" className="mt-2 flex flex-wrap items-center gap-2 rounded-md border border-amber/40 bg-amber/5 px-2.5 py-2 text-sm">
      <span className="min-w-0 flex-1">{waiting.connection} is not open in this browser tab. Open it and the reply goes on; unanswered for 10 minutes, the model is told nobody opened it.</span>
      <Button size="xs" disabled={busy || !c} onClick={open}>
        Open {waiting.connection}
      </Button>
      {error && <span className="basis-full text-destructive-foreground">{error}</span>}
    </div>
  );
}

// The most steps a worker takes (the server's limit), so a lane never outgrows its row.
const WORKER_STEPS = 30;
const BAR = "h-2 max-w-3.5 min-w-[3px] flex-1 rounded-[2px]";
/** A worker's steps as bars: one per step taken, the one it is on in the accent. */
function LaneBars({ a }: { a: any }) {
  const steps = Math.min(WORKER_STEPS, Math.max(0, Number(a.steps) || 0));
  const running = a.status === "running";
  const taken = running ? Math.max(0, steps - 1) : steps;
  return (
    <span className="flex gap-[3px]" aria-hidden="true">
      {Array.from({ length: taken }, (_, i) => (
        <span key={i} className={cn(BAR, "bg-focus-border")} />
      ))}
      {running && <span className={cn(BAR, "signal-breathe bg-signal")} />}
      {a.status === "error" && <span className={cn(BAR, "bg-destructive")} />}
      {a.status === "queued" && <span className={cn(BAR, "border border-dashed border-line-strong")} />}
    </span>
  );
}
const workerMark = (a: any) => (a.status === "error" ? "bad" : a.status === "completed" ? "ok" : a.status === "running" ? "now" : "next");
/** Where a worker is, in a few words. */
function workerState(a: any) {
  if (a.status === "completed") return `Reported · ${count(a.steps || 0, "step")}`;
  if (a.status === "error") return "Failed";
  if (a.status === "running") return a.steps ? `Step ${a.steps}` : "Starting";
  return "Waiting to start";
}
const WORKER_TONE: Record<string, string> = { ok: "text-text-2", now: "text-signal", bad: "text-destructive-foreground", next: "text-faint" };
/** The end of a lane: where the worker is, and what it has used. */
function WorkerState({ a, mark }: { a: any; mark: string }) {
  return (
    <span className="grid gap-0.5 text-xs sm:text-right">
      <span className={WORKER_TONE[mark]}>{workerState(a)}</span>
      {a.tokens ? <small className="font-mono text-xs text-faint">{compact(a.tokens)} tokens</small> : null}
    </span>
  );
}

/** The workers a delegate step sent, one lane each: its steps, what it is doing, then its report. */
function Agents({ s }: { s: ActivityEntry }) {
  const list: any[] = Array.isArray(s.agents) ? s.agents : [];
  if (!list.length) return null;
  return (
    <ol className="mt-2 overflow-hidden rounded-lg border">
      {list.map((a, i) => {
        const mark = workerMark(a);
        const head = (
          <span className="grid grid-cols-[minmax(0,11rem)_minmax(0,1fr)_auto] items-center gap-x-4 gap-y-1 px-3 py-2 max-sm:grid-cols-1">
            <span className="min-w-0">
              <strong className="block truncate text-sm font-medium">{a.title}</strong>
              {a.model && <small className="block truncate font-mono text-xs text-muted-foreground">{a.model}</small>}
            </span>
            <span className="grid min-w-0 gap-1.5">
              <LaneBars a={a} />
              {a.status !== "completed" && a.doing && <span className="truncate font-mono text-xs text-muted-foreground">{a.doing}</span>}
            </span>
            <WorkerState a={a} mark={mark} />
          </span>
        );
        return (
          <li key={i} className="border-b border-line-soft last:border-b-0">
            {a.report ? (
              <details>
                <summary className="cursor-pointer list-none hover:bg-accent [&::-webkit-details-marker]:hidden">{head}</summary>
                <div className="max-h-80 overflow-y-auto border-t border-line-soft bg-muted px-3 py-2">
                  <Markdown text={a.report} />
                </div>
              </details>
            ) : (
              head
            )}
          </li>
        );
      })}
    </ol>
  );
}

function Step({ s }: { s: ActivityEntry }) {
  const shared = !!useChatStore().shared;
  const mark = stepMark(s);
  const glyph = s.service === "folder" ? "folder" : s.connection ? "link" : TOOL_ICONS[s.tool || ""] || "terminal";
  const thumb = s.thumb && String(s.thumb).startsWith("data:image/jpeg;base64,") ? s.thumb : "";
  const head = (
    <span className="flex min-w-0 flex-1 items-center gap-2">
      {/* eslint-disable-next-line @next/next/no-img-element -- a screenshot the browser step sent */}
      {thumb && <img className="h-8 w-12 shrink-0 rounded border object-cover" src={thumb} alt="" loading="lazy" />}
      <span className="min-w-0 flex-1 text-md">
        <StepText s={s} />
        {s.decision?.allowed && <span className="text-faint"> · allowed by a decision</span>}
        {s.check === "error" && <span className="text-destructive-foreground"> · preview broke</span>}
      </span>
      <small className="shrink-0 text-xs text-faint">{stepTime(s)}</small>
    </span>
  );
  const detail = s.detail && s.status !== "running" && s.status !== "awaiting" ? String(s.detail) : "";
  let body: React.ReactNode;
  if (s.tool === "delegate")
    body = (
      <>
        <div className="flex items-center">{head}</div>
        {Array.isArray(s.agents) && s.agents.length ? <Agents s={s} /> : s.status === "error" && s.detail ? <Pre text={s.detail} /> : null}
      </>
    );
  else if (s.service === "device" && s.status === "running")
    body = (
      <>
        <div className="flex items-center">{head}</div>
        <DeviceStep s={s} />
      </>
    );
  else if (s.service === "folder" && s.status === "running")
    body = (
      <>
        <div className="flex items-center">{head}</div>
        <FolderStep s={s} />
      </>
    );
  // A folder change shows in full beside its buttons, never as raw arguments.
  else if (s.service === "folder" && s.status === "awaiting")
    body = (
      <>
        <div className="flex items-center">{head}</div>
        {!shared && <FolderChange s={s} compact />}
        <Approval s={s} denyOnly={folderChangeOf(s).malformed} />
      </>
    );
  else if (s.status === "awaiting")
    body = (
      <>
        <div className="flex items-center">{head}</div>
        {s.detail && <Pre text={s.detail} />}
        <Approval s={s} />
      </>
    );
  else if (s.unanswered)
    body = (
      <>
        <div className="flex items-center">{head}</div>
        <Unanswered s={s} />
      </>
    );
  else if (detail && !(FILE_TOOLS.has(s.tool || "") && s.status === "completed"))
    body = (
      <details open={s.status === "error" || !!s.flagged} className="group/step">
        <summary className="flex cursor-pointer list-none items-center [&::-webkit-details-marker]:hidden">{head}</summary>
        <Pre text={detail} />
      </details>
    );
  else body = <div className="flex items-center">{head}</div>;
  return (
    <li className={RAIL_ROW} data-mark={mark}>
      <RailMark mark={mark}>
        <NamedIcon name={glyph} />
      </RailMark>
      <div className="min-w-0 flex-1">{body}</div>
    </li>
  );
}

const Pre = ({ text, className }: { text: string; className?: string }) => (
  <pre className={cn("mt-1.5 max-h-64 overflow-auto rounded-md bg-code px-3 py-2 font-mono text-[12px] leading-relaxed whitespace-pre-wrap text-text-2", className)}>{text}</pre>
);

function TraceRow({ r }: { r: Row }) {
  const store = useChatStore();
  if (r.type === "thought")
    return (
      <li className={RAIL_ROW} data-f="thinking">
        <RailMark mark="off">
          <Orbit />
        </RailMark>
        <details className="min-w-0 flex-1">
          <summary className="flex cursor-pointer list-none items-center gap-2 [&::-webkit-details-marker]:hidden">
            <span className="min-w-0 flex-1 text-md text-text-2">{gist(r.text)}</span>
            <small className="text-xs text-faint">{duration(r.e.durationMs)}</small>
          </summary>
          <div className="mt-1 max-h-96 overflow-y-auto rounded-md bg-muted px-3 py-2 text-text-2">
            <Markdown text={r.text} />
          </div>
        </details>
      </li>
    );
  if (r.type === "note")
    return (
      <li className={RAIL_ROW}>
        <RailMark mark="ok">
          <MessageSquare />
        </RailMark>
        <span className="text-md">
          <span className="text-muted-foreground">You, while it worked:</span> {r.e.summary}
        </span>
      </li>
    );
  if (r.type === "checkpoint")
    return (
      <li className={RAIL_ROW}>
        <RailMark mark="ok">
          <Bookmark />
        </RailMark>
        <span className="min-w-0 flex-1 text-md">
          {checkpointName(store, r.e)} saved <span className="text-faint">· {r.e.stat || "project saved"}</span>
        </span>
        <button type="button" className="text-sm text-muted-foreground hover:text-foreground hover:underline" onClick={() => store.workspace.restoreCheckpoint(store.route.id, r.e.sha, checkpointName(store, r.e))}>
          Restore
        </button>
      </li>
    );
  if (r.type === "deadend") {
    const first = (r.tries[0] as Extract<Row, { type: "step" }>).e;
    return (
      <li className={RAIL_ROW}>
        <RailMark mark="off">
          <span className="size-1.5 rounded-full bg-current" />
        </RailMark>
        <details className="min-w-0 flex-1 rounded-md border px-2.5 py-1.5">
          <summary className="flex cursor-pointer list-none items-center gap-2 [&::-webkit-details-marker]:hidden">
            <span className="min-w-0 flex-1 text-md">Dead end: {first.summary}</span>
            <small className="text-xs text-faint">
              {r.tries.length} tr{r.tries.length === 1 ? "y" : "ies"}
            </small>
          </summary>
          <ol className="mt-1">
            {r.tries.map((t, i) => (
              <Step key={i} s={(t as Extract<Row, { type: "step" }>).e} />
            ))}
          </ol>
        </details>
      </li>
    );
  }
  if (r.type === "problem") {
    const why = r.middle.find((x) => x.type === "thought") as Extract<Row, { type: "thought" }> | undefined;
    const fixes = r.middle.filter((x): x is Extract<Row, { type: "step" }> => x.type === "step");
    const fileFix = FILE_TOOLS.has(r.fix.e.tool || "");
    return (
      <li className={RAIL_ROW}>
        <RailMark mark="warn">
          <span className="size-1.5 rounded-full bg-current" />
        </RailMark>
        <div className="min-w-0 flex-1 rounded-md border border-amber/40 px-3 py-2">
          <div className="mb-1 text-xs font-semibold tracking-wide text-amber uppercase">Problem fixed</div>
          <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-md">
            <dt className="text-muted-foreground">Saw</dt>
            <dd className="min-w-0">
              {r.start.e.check === "error" ? (
                <>
                  <StepText s={r.start.e} />: the preview stopped compiling
                </>
              ) : (
                `${r.start.e.summary}: ${String(r.start.e.detail || "failed").split("\n").find((l) => l.trim()) || "failed"}`
              )}
            </dd>
            {why && (
              <>
                <dt className="text-muted-foreground">Why</dt>
                <dd>{gist(why.text, 220)}</dd>
              </>
            )}
            {(fixes.length > 0 || fileFix) && (
              <>
                <dt className="text-muted-foreground">Fix</dt>
                <dd className="grid">
                  {fixes.length ? fixes.map((x, i) => <span key={i}><StepText s={x.e} /></span>) : <StepText s={r.fix.e} />}
                </dd>
              </>
            )}
            <dt className="text-muted-foreground">Check</dt>
            <dd>
              <span className="text-success">✓</span>{" "}
              {fileFix && !fixes.length ? (
                r.fix.e.check === "ok" ? "The preview compiles again" : "The change went through"
              ) : (
                <>
                  <StepText s={r.fix.e} />
                  {r.fix.e.check === "ok" ? " · the preview compiles" : ""}
                </>
              )}
            </dd>
          </dl>
        </div>
      </li>
    );
  }
  return <Step s={r.e} />;
}

const FILTERS: [string, string][] = [
  ["all", "All"],
  ["thinking", "Thinking"],
  ["files", "Files"],
  ["commands", "Commands"],
  ["problems", "Problems"],
];
function Trace({ m, work }: { m: Message; work: Work }) {
  const { traceFilters } = useChatStore().views;
  const id = m.id || "live";
  const [filter, setFilterState] = useState(traceFilters.get(id) || "all");
  const setFilter = (f: string) => {
    traceFilters.set(id, f);
    setFilterState(f);
  };
  const t0 = statsOf(work).began;
  const groups: { phase: string; rows: Row[] }[] = [];
  for (const r of work.rows) {
    if (!groups.length || groups.at(-1)!.phase !== r.phase) groups.push({ phase: r.phase, rows: [] });
    groups.at(-1)!.rows.push(r);
  }
  const range = (g: { rows: Row[] }) => {
    const es = g.rows
      .flatMap((r) => (r.type === "step" ? [r.e] : r.type === "problem" ? [r.start.e, r.fix.e] : r.type === "deadend" ? r.tries.map((t) => (t as Extract<Row, { type: "step" }>).e) : []))
      .filter((e) => Number.isFinite(Date.parse(e.startedAt || "")));
    if (!es.length || t0 == null) return "";
    const a = Math.min(...es.map((e) => Date.parse(e.startedAt!))),
      b = Math.max(...es.map((e) => Date.parse(e.startedAt!) + (e.durationMs || 0)));
    return `${clock(a - t0)} – ${clock(b - t0)}`;
  };
  const problems = work.rows.filter((r) => r.type === "problem" || r.type === "deadend").length;
  const shown = (r: Row) => filter === "all" || filterOf(r) === filter;
  return (
    <section className="mt-2 rounded-lg border bg-card px-3 py-2" aria-label="The work in this reply">
      <div className="mb-1 flex flex-wrap gap-1" role="group" aria-label="Show">
        {FILTERS.map(([k, label]) => (
          <button
            key={k}
            type="button"
            aria-pressed={filter === k}
            onClick={() => setFilter(k)}
            className={cn(
              "rounded-full border px-2.5 py-0.5 text-xs",
              filter === k ? "border-foreground bg-secondary text-foreground" : "text-muted-foreground hover:text-foreground",
              k === "problems" && problems > 0 && "text-amber",
            )}
          >
            {label}
            {k === "problems" && problems ? ` · ${problems}` : ""}
          </button>
        ))}
      </div>
      <ol>
        {groups.map((g, i) => {
          const rows = g.rows.filter(shown);
          if (!rows.length) return null;
          return (
            <li key={i}>
              <div className="mt-2 flex items-baseline justify-between border-b border-line-soft pb-1 text-2xs font-medium tracking-wider text-muted-foreground uppercase">
                <span>{g.phase}</span>
                <small className="font-mono normal-case">{range(g)}</small>
              </div>
              <ol className="pt-2.5 pb-1">
                {rows.map((r, j) => (
                  <TraceRow key={j} r={r} />
                ))}
              </ol>
            </li>
          );
        })}
      </ol>
    </section>
  );
}

/** Whether a reply's trace is open, kept on the store while the session lasts. */
function useTraceOpen(id: string): [boolean, () => void] {
  const opened = useChatStore().views.openTraces;
  const [open, setOpen] = useState(opened.has(id));
  return [
    open,
    () => {
      if (opened.has(id)) opened.delete(id);
      else opened.add(id);
      setOpen(opened.has(id));
    },
  ];
}

/**
 * One argument of a call waiting for approval, whole: a line beside its name, or a block that scrolls.
 * A value that is not text shows its type as a badge of its own, apart from the name, so a name
 * ending in " (number)" cannot pass for the number it is not.
 */
function Asked({ name, text, type }: { name: string; text: string; type?: string }) {
  const kind = type && type !== "text" ? (
    <span data-kind={type} className="rounded border px-1 font-mono text-[11px] leading-4 text-muted-foreground" title={`Not text: ${type}`}>
      {type}
    </span>
  ) : null;
  const lines = text.split("\n").length;
  if (lines === 1 && text.length <= 120)
    return (
      <div className="flex flex-wrap items-baseline gap-x-2 text-sm">
        <span className="text-muted-foreground">{name}</span>
        {kind}
        <span className="break-all font-mono text-[12px]">{text}</span>
      </div>
    );
  return (
    <div className="grid gap-1">
      <span className="flex flex-wrap items-baseline gap-x-2 text-sm text-muted-foreground">
        <span>{name}</span>
        {kind}
        <span>· {count(lines, "line")}</span>
      </span>
      <Pre text={text} className="max-h-80" />
    </div>
  );
}

/** A Globus transfer waiting for approval: from where to where, each item, and what it does to files already there. */
export function TransferAsk({ c }: { c: ChangeItem }) {
  const t = c.transfer!;
  const side = (label: string, s: { id: string; name: string }) => (
    <div className="grid min-w-0 grid-cols-[2.75rem_minmax(0,1fr)] items-baseline gap-x-2">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="min-w-0">
        <span className="block text-md font-medium break-words">{s.name}</span>
        {s.name !== s.id && <span className="block font-mono text-xs break-all text-muted-foreground">{s.id}</span>}
      </dd>
    </div>
  );
  return (
    <div className="grid min-w-0 gap-2.5 rounded-md border bg-card px-2.5 py-2">
      <div className="flex min-w-0 flex-wrap items-center gap-2 text-md">
        <Pill>{c.verb}</Pill>
        <span className="min-w-0 break-words">{c.what}</span>
      </div>
      <dl className="grid gap-1.5">
        {side("From", t.from)}
        {side("To", t.to)}
      </dl>
      <div className="grid gap-1">
        <span className="text-xs text-muted-foreground">{count(t.items.length, "item")}</span>
        <ul className="grid gap-1.5">
          {t.items.map((item, i) => (
            <li key={i} className="grid min-w-0 gap-0.5 rounded-sm bg-muted/50 px-2 py-1.5">
              <span className="font-mono text-[12px] break-all">{item.from}</span>
              <span className="flex min-w-0 items-baseline gap-1.5 font-mono text-[12px] break-all text-text-2">
                <span aria-hidden="true" className="shrink-0 text-muted-foreground">→</span>
                <span className="min-w-0">{item.to}</span>
              </span>
              {item.folder && <span className="text-xs text-muted-foreground">Folder, with everything in it</span>}
            </li>
          ))}
        </ul>
      </div>
      {t.notes.length > 0 && (
        <ul className="grid gap-0.5 text-sm text-text-2">
          {t.notes.map((note) => (
            <li key={note} className="flex gap-2">
              <span aria-hidden="true" className="text-muted-foreground">·</span>
              <span>{note}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** Why a change waits, in the words that fit where it runs. */
export function changeNote(service?: string): string {
  if (service === "device") return "It changes the device, so it waits for you. Your browser sends it.";
  if (service === "folder") return "It changes a file in a folder on your computer, so it waits for you. Your browser writes it.";
  if (service === "slurm" || service === "kubernetes") return "It changes the cluster, so it waits for you. It runs as your own account.";
  if (service === "globus") return "It acts on Globus as your own account, so it waits for you.";
  return "It changes something outside Chat, so it waits for you. It runs as your own account.";
}

/**
 * A call waiting for approval: what it does, as the server read it, and every argument
 * in full and in view. Nothing the call carries is folded away or cut short, so what
 * the person allows is what they could read.
 */
function AskCard({ s, now }: { s: ActivityEntry; now: number }) {
  const store = useChatStore();
  const change = changeOf(s),
    waits = Date.parse(s.startedAt || "") + 15 * 60000;
  const head = s.question ? s.question : s.readOnly === false && s.service !== "mcp" ? `Allow this change on ${s.connection}?` : `Allow ${s.connection || "this tool"} to run this?`;
  return (
    <div className="grid gap-2.5 rounded-lg border border-amber/40 bg-amber/[0.06] p-3.5">
      <div>
        <span className={cn(EYEBROW_ASK, "mb-1 flex items-baseline justify-between gap-2")}>
          Needs your say
          {Number.isFinite(waits) && <small className="font-normal tracking-normal text-muted-foreground normal-case">Waits {clock(waits - now)} more</small>}
        </span>
        <strong className="block text-base font-semibold">{head}</strong>
        {s.readOnly === false && (
          <span className="text-sm text-muted-foreground">{changeNote(s.service)}</span>
        )}
        {s.afterFolder === true && !store.shared && <span className="block text-sm text-muted-foreground">{AFTER_FOLDER}</span>}
      </div>
      {s.service !== "folder" ? <AskDetails s={s} /> : store.shared ? <span className="text-md">{visibleText(String(s.summary || ""))}</span> : <FolderChange s={s} />}
      {store.shared ? (
        <p className="text-sm text-muted-foreground">{OWNER_ANSWERS}</p>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <Decisions s={s} size="sm" denyOnly={s.service === "folder" && folderChangeOf(s).malformed} />
        </div>
      )}
      {change?.items.some((c) => c.transfer) && <p className="text-xs text-muted-foreground">{TRANSFER_FOR_CHAT}</p>}
    </div>
  );
}

/** What a call other than a folder change does, item by item, and its arguments in full. */
function AskDetails({ s }: { s: ActivityEntry }) {
  const change = changeOf(s);
  return (
    <>
      {change && change.items.length > 0 && (
        <div className="grid gap-2">
          {change.items.map((c, i) =>
            c.transfer ? (
              <TransferAsk key={i} c={c} />
            ) : (
              <div key={i} className="rounded-md border bg-card px-2.5 py-2">
                <div className="flex flex-wrap items-center gap-2 text-md">
                  <Pill tone={c.verb === "Delete" || c.verb === "Cancel" ? "danger" : ""}>{c.verb}</Pill>
                  <span className="break-all font-mono text-[12px]">{c.what}</span>
                  {c.where && <span className="text-sm text-muted-foreground">in {c.where}</span>}
                </div>
                {c.facts.length > 0 && (
                  <dl className="mt-1.5 grid grid-cols-2 gap-x-3 gap-y-0.5 text-sm sm:grid-cols-4">
                    {c.facts.map(([k, v]) => (
                      <div key={k}>
                        <dt className="text-xs text-muted-foreground">{k}</dt>
                        <dd className="break-all font-mono text-[12px]">{v}</dd>
                      </div>
                    ))}
                  </dl>
                )}
              </div>
            ),
          )}
        </div>
      )}
      {change ? (
        change.arguments.length > 0 && (
          <div className="grid gap-2">
            {change.arguments.map((a) => (
              <Asked key={a.name} name={a.name} text={a.text} type={a.type} />
            ))}
          </div>
        )
      ) : (
        s.detail && (
          <div className="grid gap-1">
            <span className="text-sm text-muted-foreground">Arguments · {count(String(s.detail).trim().split("\n").length, "line")}</span>
            <Pre text={String(s.detail)} className="max-h-80" />
          </div>
        )
      )}
    </>
  );
}

/** What "Allow for this chat" covers on a Globus transfer: the tool, not these two collections. */
export const TRANSFER_FOR_CHAT = "Allow for this chat lets every later transfer in this chat start without asking, between any collections.";

/** The workers of a delegate step as lanes: each one's steps as they happen, and the one picked in full.
 *  The worker picked for the detail panel is kept on the store. */
function WorkerGraph({ s, m }: { s: ActivityEntry; m: Message }) {
  const chosen = useChatStore().views.workers;
  const list: any[] = s.agents,
    n = list.length;
  const [pickedState, setPicked] = useState<number | null>(chosen.has(s.id!) ? chosen.get(s.id!)! : null);
  const picked = Math.min(n - 1, pickedState ?? Math.max(0, list.findIndex((a) => a.status === "running")));
  const done = list.filter((a) => a.status === "completed").length,
    bad = list.filter((a) => a.status === "error").length,
    left = n - done - bad;
  const lead = m.settings?.resolvedModel || m.settings?.model || "Lead model";
  const a = list[picked];
  const facts = [a.status === "completed" || a.status === "error" ? count(a.steps || 0, "step") : `step ${a.steps || 0} of ${WORKER_STEPS}`, a.tokens ? `${compact(a.tokens)} tokens` : ""].filter(Boolean).join(" · ");
  const status = ({ completed: "Reported", error: "Failed", running: "Working", queued: "Waiting to start" } as Record<string, string>)[a.status] || "";
  return (
    <div className="overflow-hidden rounded-lg border">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 border-b border-line-soft px-3 py-2 text-sm">
        <strong className="font-semibold">{count(n, "worker")}</strong>
        <span className="min-w-0 truncate text-muted-foreground">
          reporting to <span className="font-mono text-xs">{lead}</span>
        </span>
        <span className={cn("ml-auto text-xs", left ? "text-signal" : bad ? "text-destructive-foreground" : "text-muted-foreground")}>
          {left ? `${left} still working` : bad ? `${bad} failed` : "All reports in"}
          {left > 0 && done > 0 ? ` · ${done} of ${n} reported` : ""}
        </span>
      </div>
      <div role="group" aria-label="Workers">
        {list.map((w, i) => {
          const mark = workerMark(w);
          return (
            <button
              key={i}
              type="button"
              aria-pressed={i === picked}
              onClick={() => {
                chosen.set(s.id!, i);
                setPicked(i);
              }}
              className={cn(
                "grid w-full grid-cols-[minmax(0,11rem)_minmax(0,1fr)_auto] items-center gap-x-4 gap-y-1 border-b border-line-soft px-3 py-2.5 text-left hover:bg-accent max-sm:grid-cols-1",
                i === picked && "bg-muted",
              )}
            >
              <span className="min-w-0">
                <strong className="block truncate text-md font-medium">{w.title}</strong>
                {(w.model || s.workerModel) && <small className="block truncate font-mono text-xs text-muted-foreground">{w.model || s.workerModel}</small>}
              </span>
              <span className="grid min-w-0 gap-1.5">
                <LaneBars a={w} />
                <span className={cn("truncate font-mono text-xs", mark === "now" ? "text-foreground" : "text-muted-foreground")}>{w.status === "completed" ? "Report ready" : w.doing || (w.status === "queued" ? "Waiting to start" : "")}</span>
              </span>
              <WorkerState a={w} mark={mark} />
            </button>
          );
        })}
      </div>
      <div className="bg-muted px-3 py-2.5" aria-live="polite">
        <div className="flex flex-wrap items-baseline gap-2">
          <strong className="text-md">{a.title}</strong>
          <span className={cn("text-sm", WORKER_TONE[workerMark(a)])}>{status}</span>
          <small className="text-xs text-muted-foreground">{facts}</small>
        </div>
        {a.task && <p className="mt-1 text-sm text-text-2">Task: {a.task}</p>}
        {a.report || a.status === "error" ? (
          <>
            <p className="mt-1 text-sm">{a.report ? gist(a.report, 400) : a.doing}</p>
            {a.report && (
              <details className="mt-1">
                <summary className="cursor-pointer text-sm text-muted-foreground">Read the whole report</summary>
                <Markdown text={a.report} />
              </details>
            )}
          </>
        ) : (
          <ol className="mt-1 grid gap-0.5">
            {(a.recent?.length ? a.recent : [a.doing]).filter(Boolean).map((t: string, j: number, all: string[]) => (
              <li key={j} className="flex items-center gap-2 text-sm">
                <span className={cn("size-1.5 shrink-0 rounded-full", j === all.length - 1 && a.status === "running" ? "signal-breathe bg-signal" : "bg-focus-border")} aria-hidden="true" />
                <span className="min-w-0 truncate">{t}</span>
              </li>
            ))}
          </ol>
        )}
      </div>
    </div>
  );
}

/** What the card is working on: the workspace, a cluster, the browser or workers. */
function Target({ s, draft }: { s?: ActivityEntry; draft: unknown }) {
  if (!s && !draft) return null;
  const cls = "inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs text-muted-foreground";
  if (s?.connection) {
    const st = stagesOf(s);
    return (
      <span className={cls}>
        <NamedIcon name={st.icon} className="size-3.5" />
        <span className="max-w-32 truncate text-foreground">{s.connection}</span>
        {st.name && <span>· {st.name}</span>}
      </span>
    );
  }
  if (s && browsing(s))
    return (
      <span className={cls}>
        <Globe className="size-3.5" />
        Browser
      </span>
    );
  if (s?.tool === "delegate")
    return (
      <span className={cls}>
        <Users className="size-3.5" />
        <span className="font-mono">{s.workerModel || s.agents?.[0]?.model || "Workers"}</span>
      </span>
    );
  return (
    <span className={cls}>
      <Terminal className="size-3.5" />
      Workspace
    </span>
  );
}

const RAIL_TONE: Record<string, string> = { done: "bg-text-2", now: "bg-signal signal-breathe", ask: "bg-amber signal-breathe", next: "bg-line-strong" };

function RunCard({ m, work }: { m: Message; work: Work }) {
  const store = useChatStore();
  const now = useNow(true);
  const run = runState(m, work, now);
  const id = m.id || "live";
  const [open, toggle] = useTraceOpen(id);
  const notes = store.queued(store.route.id, m);
  const pane = run.waiting[0] ? (
    <AskCard s={run.waiting[0]} now={now} />
  ) : run.graph ? (
    <WorkerGraph s={run.graph} m={m} />
  ) : (
    <div className="overflow-hidden rounded-md border bg-code">
      <div className="flex items-center gap-2 border-b px-3 py-1.5 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate font-mono text-foreground">{run.pane.label}</span>
        {run.pane.note && <span>{run.pane.note}</span>}
        <span className="inline-flex items-center gap-1">
          <span className="signal-breathe size-1.5 rounded-full bg-signal" aria-hidden="true" />
          live
        </span>
      </div>
      <div className="h-36 overflow-hidden px-3 py-2">
        {run.pane.kind === "draft" || run.pane.kind === "output" || run.pane.kind === "running" ? (
          <pre className="flex h-full flex-col justify-end overflow-hidden font-mono text-[12px] leading-relaxed whitespace-pre-wrap text-text-2">
            {run.pane.kind === "running" ? (
              <>
                {run.pane.text}
                <span className="text-faint">›</span> {run.pane.label} <span className="animate-pulse text-signal">▍</span>
              </>
            ) : (
              <>
                {run.pane.text}
                {run.pane.kind === "draft" && <span className="animate-pulse text-signal">▍</span>}
              </>
            )}
          </pre>
        ) : (
          <div className="text-md text-text-2">
            {run.pane.text}
            {run.pane.kind === "thinking" && <span className="animate-pulse text-signal">▍</span>}
          </div>
        )}
      </div>
    </div>
  );
  return (
    <>
      <section className="grid grid-cols-[minmax(0,1fr)] gap-3 rounded-lg border bg-card p-3" aria-label="Working">
        <div className="flex items-center gap-3">
          <LiveDot tone={run.waiting[0] ? "amber" : "signal"} className="size-2.5" />
          <div className="min-w-0 flex-1">
            <strong className="block truncate text-md font-semibold">{run.headline}</strong>
            <small className="text-xs text-muted-foreground">
              {clock(now - run.began)} · {count(run.stats.steps, "step")}
              {run.stats.files.length ? ` · ${count(run.stats.files.length, "file")} changed` : ""}
            </small>
          </div>
          <Target s={run.lastStep} draft={run.draft} />
        </div>
        {run.rail.length > 1 && (
          <ol className="grid auto-cols-fr grid-flow-col gap-1.5" aria-label="Stages">
            {run.rail.map((p) => (
              <li key={p.phase} className="min-w-0" aria-current={p.status === "now" || p.status === "ask" ? "step" : undefined}>
                <span className={cn("block h-1 rounded-full", RAIL_TONE[p.status])} aria-hidden="true" />
                <span className="mt-1 block truncate text-xs">
                  <span className={p.status === "next" ? "text-faint" : ""}>{p.phase}</span> <small className="text-faint">{p.note}</small>
                </span>
              </li>
            ))}
          </ol>
        )}
        {pane}
        {/* A folder call that waits for this tab says so here while the steps are folded away; unfolded, its step does. */}
        {!open &&
          work.steps
            .filter((x) => x.service === "folder" && x.status === "running")
            .map((x) => <FolderStep key={`${x.generationId}/${x.id}`} s={x} />)}
        <div className="flex items-start gap-2 text-sm text-muted-foreground">
          <Orbit className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
          <span className={cn("line-clamp-1", !run.ticker && "text-faint")}>{run.ticker || "No thinking yet"}</span>
        </div>
        <div>
          <div className="flex items-center justify-between">
            <span className="text-2xs font-medium tracking-wider text-muted-foreground uppercase">Recent steps</span>
            <button type="button" className="text-sm text-muted-foreground hover:text-foreground" aria-expanded={open} onClick={toggle}>
              {open ? "Hide steps" : `Show all ${run.stats.steps}`}
            </button>
          </div>
          <ol className="mt-1 grid gap-0.5">
            {run.recent.map((s, i) =>
              s ? (
                <li key={s.id || i} className="flex items-center gap-2 text-md">
                  <span className={cn("size-1.5 shrink-0 rounded-full bg-current", MARK_TONE[s.status === "error" || s.check === "error" ? "bad" : s.status === "running" ? "now" : s.status === "declined" ? "off" : "ok"])} aria-hidden="true" />
                  <span className="min-w-0 flex-1 truncate">
                    <StepText s={s} />
                  </span>
                  <small className="text-xs text-faint">{s.status === "running" ? "now" : duration(s.durationMs)}</small>
                </li>
              ) : (
                <li key={`empty-${i}`} className="h-5" aria-hidden="true" />
              ),
            )}
          </ol>
        </div>
        {notes.map((n, i) => (
          <p key={i} className="flex items-start gap-2 rounded-md bg-muted px-2.5 py-1.5 text-sm">
            <Clock className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
            <span>
              <span className="block text-xs text-muted-foreground">Queued for the next step</span>
              {n}
            </span>
          </p>
        ))}
      </section>
      {open && <Trace m={m} work={work} />}
    </>
  );
}

function ResultCard({ m, s }: { m: Message; s: Stats }) {
  const store = useChatStore();
  if (!s.files.length) return null;
  const stopped = m.status !== "completed";
  const id = store.route.id;
  const previews = store.capabilities.features?.previews === true;
  return (
    <section className="grid grid-cols-[minmax(0,1fr)] gap-3 rounded-lg border bg-card p-3" aria-label="What changed">
      <div className="flex flex-wrap items-start gap-3">
        <div className="min-w-0 flex-1">
          <span className="text-2xs font-medium tracking-wider text-muted-foreground uppercase">
            {stopped ? "Changed so far" : "Done"}
            {s.span ? ` · ${duration(s.span)}` : ""}
          </span>
          <strong className="block text-md font-semibold">
            {count(s.files.length, "file")} changed <span className="text-success">+{s.added}</span>
            {s.removed ? <span className="text-destructive-foreground"> −{s.removed}</span> : null}
          </strong>
          <ul className="mt-1 grid gap-0.5 text-sm">
            {s.check === "ok" && (
              <li>
                <span className="text-success">✓</span> The preview compiles
              </li>
            )}
            {s.check === "error" && (
              <li>
                <span className="text-destructive-foreground">✗</span> The preview had an error at the end
              </li>
            )}
            {s.fixes > 0 && (
              <li>
                <span className="text-amber">!</span> {s.fixes} problem{s.fixes === 1 ? "" : "s"} found and fixed on the way
              </li>
            )}
            {stopped && (
              <li>
                <span className="text-amber">!</span> Stopped before finishing{m.errorMessage ? `: ${m.errorMessage}` : ""}
              </li>
            )}
          </ul>
        </div>
        <div className="flex flex-wrap gap-1.5">
          {s.served && previews && (
            <Button size="xs" onClick={() => store.workspace.openPreview(id)}>
              <Play /> Open preview
            </Button>
          )}
          <Button size="xs" variant="outline" onClick={() => store.workspace.openFiles(id)}>
            <File /> Files
          </Button>
          {id && (
            <Button size="xs" variant="ghost" title="Download project (.zip, without dependencies)" onClick={() => store.workspace.download(id)}>
              <Download /> Download
            </Button>
          )}
        </div>
      </div>
      <div className="grid gap-0.5">
        {s.files.map((f) => (
          <button key={f.path} type="button" className="flex items-center justify-between gap-2 rounded px-1.5 py-0.5 text-left hover:bg-accent" onClick={() => store.workspace.openFile(id, f.path)}>
            <span className="min-w-0 truncate font-mono text-[12px]">{f.path}</span>
            <span className="shrink-0 text-xs">
              {f.added ? <span className="text-success">+{f.added}</span> : null}
              {f.removed ? <span className="text-destructive-foreground"> −{f.removed}</span> : null}
            </span>
          </button>
        ))}
      </div>
    </section>
  );
}

/** A checkpoint's name as Versions numbers it across the chat. */
function checkpointName(store: ReturnType<typeof useChatStore>, e: ActivityEntry) {
  return versionLabels(store.active?.messages).get(String(e.sha || "")) || String(e.summary || "");
}

function Checkpoints({ s }: { s: Stats }) {
  const store = useChatStore();
  if (!s.checkpoints.length) return null;
  const list = s.checkpoints.slice(-6);
  return (
    <section className="grid gap-2" aria-label="Checkpoints">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <span className="text-2xs font-medium tracking-wider text-muted-foreground uppercase">Checkpoints</span>
        <small className="text-xs text-muted-foreground">
          Saved after each change that compiled{s.checkpoints.length > list.length ? ` · last ${list.length} of ${s.checkpoints.length}` : ""}
        </small>
      </div>
      <div className="flex gap-2 overflow-x-auto pb-1">
        {list.map((c, i) => (
          <div key={c.id || i} className={cn("grid min-w-40 shrink-0 gap-0.5 rounded-md border px-2.5 py-2", i === list.length - 1 && "border-foreground/40")}>
            <strong className="truncate text-sm font-medium">{checkpointName(store, c)}</strong>
            <small className="truncate text-xs text-muted-foreground">{c.stat || "Project saved"}</small>
            <button type="button" className="justify-self-start text-xs text-muted-foreground hover:text-foreground hover:underline" onClick={() => store.workspace.restoreCheckpoint(store.route.id, c.sha, checkpointName(store, c))}>
              {i === list.length - 1 ? "Restore this" : "Restore"}
            </button>
          </div>
        ))}
      </div>
    </section>
  );
}

/** Above the answer: the live card, or the result card, and the cluster jobs the reply touched. */
export function TurnBefore({ m }: { m: Message }) {
  const work = workOf(m);
  return (
    <div className="mb-3 grid gap-2">
      {isLive(m) ? <RunCard m={m} work={work} /> : <ResultCard m={m} s={statsOf(work)} />}
      <JobCards m={m} />
      <TransferCards m={m} />
      <FolderCards m={m} />
    </div>
  );
}

/** Below the answer: checkpoints and the "Show work" trace. */
export function TurnAfter({ m }: { m: Message }) {
  const id = m.id || "live";
  const [open, toggle] = useTraceOpen(id);
  if (isLive(m)) return null;
  const work = workOf(m),
    s = statsOf(work);
  const facts = [count(s.steps, "step"), s.thoughtMs ? `thought for ${duration(s.thoughtMs)}` : "", s.deadEnds ? count(s.deadEnds, "dead end") : "", s.fixes ? `${s.fixes} fix${s.fixes === 1 ? "" : "es"}` : ""]
    .filter(Boolean)
    .join(" · ");
  return (
    <div className="mt-3 grid gap-2">
      <Checkpoints s={s} />
      <button type="button" className="flex items-center gap-2 rounded-md border px-3 py-1.5 text-left text-sm hover:bg-accent" aria-expanded={open} onClick={toggle}>
        <PanelLeft className="size-4 text-muted-foreground" />
        <strong className="font-medium">{open ? "Hide work" : "Show work"}</strong>
        <span className="min-w-0 flex-1 truncate text-muted-foreground">{facts}</span>
        <ChevronDown className={cn("size-4 text-muted-foreground transition-transform", open && "rotate-180")} />
      </button>
      {open && <Trace m={m} work={work} />}
    </div>
  );
}

export function SteerForm({ m }: { m: Message }) {
  const store = useChatStore();
  const [text, setText] = useState(steerDraft.text);
  const [busy, setBusy] = useState(false);
  return (
    <form
      className="mb-3 flex flex-wrap items-center gap-2 rounded-lg border bg-card px-3 py-2"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!text.trim() || busy) return;
        setBusy(true);
        try {
          await store.steer(text);
          setText("");
          steerDraft.text = "";
        } catch (error) {
          store.run(() => {
            throw error;
          });
        } finally {
          setBusy(false);
        }
      }}
    >
      <label htmlFor="steer-text" className="text-sm font-medium">
        Steer
      </label>
      <input
        id="steer-text"
        name="steer-text"
        autoComplete="off"
        maxLength={2000}
        placeholder={steerPlaceholder(m)}
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          steerDraft.text = e.target.value;
        }}
        className="h-8 min-w-0 flex-1 basis-48 rounded-md border bg-background px-2 text-md outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
      />
      <Button size="sm" type="submit" disabled={busy}>
        <Check /> Send at next step
      </Button>
    </form>
  );
}
