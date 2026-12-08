"use client";

// Routines: the person's routines, and one routine with its notes, what it may do
// without asking and its runs. Endpoints in api/src/routines/mod.rs.

import { useQueryClient } from "@tanstack/react-query";
import { CalendarClock, ChevronRight, Forward, MessageSquare, MoreHorizontal, Pause, Pencil, Play, Plus, RotateCcw, SquareKanban, Trash2 } from "lucide-react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { useState } from "react";
import { toast } from "sonner";
import { usePageChrome } from "@/components/app-shell/chrome";
import { EmptyState, ErrorBox, FeatureOff, isFeatureOff, isNotFound, Loading, NotFound, Page, PageHeader } from "@/components/app-shell/page";
import { projectDot } from "@/components/app-shell/sidebar";
import { DangerButton, DetailRow, FormActions, messageOf, Note, Pill, Section, useConfirm } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Textarea } from "@/components/ui/textarea";
import { api } from "@/lib/api";
import { ago, count, when } from "@/lib/format";
import { useModels } from "@/lib/queries";
import { cn } from "@/lib/utils";
import {
  callsTools,
  dayWords,
  daysUntil,
  nextWords,
  NO_TOOLS_NOTES,
  refreshRoutines,
  renewable,
  routineHref,
  routineKeys,
  routinePath,
  RUN_TONE,
  RUN_WORDS,
  scheduleWords,
  stateWords,
  usePickup,
  useRoutine,
  useRoutines,
  type Routine,
  type RoutineDetail,
  type RoutineLimits,
  type RoutineRun,
} from "./api";
import { PickupDialog } from "@/components/board/pickup";
import { GrantsSection } from "./grants";
import { RoutineDialog } from "./routine-dialog";

const chatHref = (id: string) => `/chat/${encodeURIComponent(id)}`;

/** Run now, Pause or Resume, Renew and Delete, for the list and the routine's page. */
function useActions(onDeleted?: () => void) {
  const client = useQueryClient();
  const confirm = useConfirm();
  const act = async (r: Routine, what: "run" | "pause" | "resume" | "renew") => {
    try {
      const saved = await api.request<RoutineDetail>(`${routinePath(r.id)}/${what}`, { method: "POST" });
      client.setQueryData<RoutineDetail>(routineKeys.one(r.id), (old) => (old ? { ...old, ...saved } : saved));
      await refreshRoutines(client);
      toast(
        {
          run: r.kind === "board" ? "Picking up now. Each card it takes is in the history below." : "Running now. Its chat is in the history below when it ends.",
          pause: "Routine paused",
          resume: "Routine resumed",
          renew: `Renewed until ${dayWords(saved.routine.endsOn)}`,
        }[what],
      );
    } catch (e) {
      toast(messageOf(e));
    }
  };
  const remove = (r: Routine) =>
    confirm.ask({
      title: `Delete “${r.name}”?`,
      text:
        r.kind === "board"
          ? "The assistant stops picking up this board’s cards. Cards waiting for it stay where they are, its history and what it may do without asking are deleted, and the chats of its runs stay."
          : "It stops running, and its notes, history and what it may do without asking are deleted, with the chats of runs that had nothing to report and you never opened. Its other chats stay.",
      label: "Delete routine",
      action: async () => {
        await api.request(routinePath(r.id), { method: "DELETE" });
        client.removeQueries({ queryKey: routineKeys.one(r.id) });
        await refreshRoutines(client);
        toast("Routine deleted");
        onDeleted?.();
      },
    });
  return { act, remove, element: confirm.element };
}

function ActionsMenu({ r, onEdit, act, remove, label }: { r: Routine; onEdit: () => void; act: ReturnType<typeof useActions>["act"]; remove: (r: Routine) => void; label: string }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-sm" aria-label={label}>
          <MoreHorizontal />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem disabled={r.status === "ended" || r.running} onSelect={() => act(r, "run")}>
          <Play /> {r.kind === "board" ? "Pick up now" : "Run now"}
        </DropdownMenuItem>
        {r.status === "on" && (
          <DropdownMenuItem onSelect={() => act(r, "pause")}>
            <Pause /> Pause
          </DropdownMenuItem>
        )}
        {r.status === "paused" && (
          <DropdownMenuItem onSelect={() => act(r, "resume")}>
            <Play /> Resume
          </DropdownMenuItem>
        )}
        <DropdownMenuItem onSelect={() => act(r, "renew")}>
          <RotateCcw /> Renew
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={onEdit}>
          <Pencil /> Edit
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" onSelect={() => remove(r)}>
          <Trash2 /> Delete
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** "Ends 5 January", or how soon it ends when that is close. */
function endWords(r: Routine) {
  if (r.status === "ended") return `Ended ${dayWords(r.endsOn)}`;
  const days = daysUntil(r.endsOn);
  if (days <= 0) return "Ends today";
  if (days === 1) return "Ends tomorrow";
  if (days <= 3) return `Ends in ${days} days`;
  return `Ends ${dayWords(r.endsOn)}`;
}

function ProjectName({ project }: { project: NonNullable<Routine["project"]> }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <span className={cn("size-2 shrink-0 rounded-full", projectDot(project.color || "gray"))} />
      <span className="truncate">{project.name}</span>
    </span>
  );
}

/** A board's pickup is named by its board; another routine by its name. */
export function routineTitle(r: Routine) {
  return r.kind === "board" && r.project ? r.project.name : r.name;
}

/** The board's pickup dialog for a board routine, with what it reads of the routine. */
function BoardEdit({ r, onClose }: { r: Routine; onClose: () => void }) {
  const pickup = usePickup(r.projectId ?? "");
  if (!r.projectId || !pickup.data) return null;
  return <PickupDialog open onOpenChange={(open) => !open && onClose()} projectId={r.projectId} pickup={pickup.data} />;
}

/** The dialog that edits a routine: the board's for a pickup, the routine's otherwise. */
function EditDialog({ r, limits, onClose }: { r: Routine | null; limits: RoutineLimits; onClose: () => void }) {
  if (r?.kind === "board") return <BoardEdit r={r} onClose={onClose} />;
  return <RoutineDialog open onOpenChange={(open) => !open && onClose()} routine={r} limits={limits} />;
}

function RoutineRow({ r, limits, onEdit, actions }: { r: Routine; limits: RoutineLimits; onEdit: () => void; actions: ReturnType<typeof useActions> }) {
  const state = stateWords(r, limits);
  const soon = renewable(r, limits);
  const last = r.lastRun;
  return (
    <article className="grid gap-3 rounded-lg border bg-card p-4 lg:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_21rem] lg:items-start lg:gap-5">
      <div className="grid min-w-0 gap-1">
        <Link href={routineHref(r.id)} className="min-w-0 text-md font-semibold [overflow-wrap:anywhere] hover:underline">
          {routineTitle(r)}
        </Link>
        <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground">
          {r.kind === "board" && (
            <span className="flex items-center gap-1.5">
              <Forward className="size-3.5 shrink-0" /> Board pickup
            </span>
          )}
          <span className="flex items-center gap-1.5">
            <CalendarClock className="size-3.5 shrink-0" /> {scheduleWords(r.schedule)}
          </span>
          {/* A board's pickup is named by its project already. */}
          {r.project && r.kind !== "board" && (
            <span className="flex min-w-0 max-w-full">
              <ProjectName project={r.project} />
            </span>
          )}
        </div>
        {state.why && <p className="text-sm text-amber">{state.why}</p>}
      </div>
      <div className="grid min-w-0 gap-1 text-sm">
        <span className="text-muted-foreground">
          {r.running ? (
            <span className="text-signal">Running now</span>
          ) : r.status === "on" ? (
            <>Next: {nextWords(r.nextSlotAt)}</>
          ) : (
            "Not scheduled"
          )}
        </span>
        {last ? (
          <span className="flex min-w-0 items-center gap-2">
            <Pill tone={RUN_TONE[last.status]} className="shrink-0">
              {RUN_WORDS[last.status]}
            </Pill>
            {last.conversationId ? (
              <Link href={chatHref(last.conversationId)} title={last.summary} className="min-w-0 truncate text-text-2 hover:underline">
                {last.summary}
              </Link>
            ) : (
              <span title={last.summary} className="min-w-0 truncate text-text-2">
                {last.summary}
              </span>
            )}
          </span>
        ) : (
          <span className="text-faint">Has not run yet</span>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {/* A slot as wide as the widest state, so the end dates line up. */}
        <span className="w-16 shrink-0">
          <Pill tone={state.tone}>{state.label}</Pill>
        </span>
        <span className={cn("text-sm whitespace-nowrap", soon && r.status !== "ended" ? "text-amber" : "text-muted-foreground")}>{endWords(r)}</span>
        {soon && (
          <Button size="sm" variant="outline" onClick={() => actions.act(r, "renew")}>
            <RotateCcw /> Renew
          </Button>
        )}
        <span className="ml-auto">
          <ActionsMenu r={r} onEdit={onEdit} act={actions.act} remove={actions.remove} label={`Options for ${r.name}`} />
        </span>
      </div>
    </article>
  );
}

export function RoutinesPage() {
  usePageChrome("Routines");
  const routines = useRoutines();
  const actions = useActions();
  const [editing, setEditing] = useState<Routine | null | "new">(null);
  const data = routines.data;
  if (routines.isPending)
    return (
      <Page>
        <Loading label="Loading routines…" />
      </Page>
    );
  if (isFeatureOff(routines.error))
    return (
      <Page>
        <PageHeader title="Routines" />
        <FeatureOff what="Routines" plural icon={CalendarClock} />
      </Page>
    );
  if (routines.error || !data)
    return (
      <Page>
        <ErrorBox error={routines.error} onRetry={() => routines.refetch()} />
      </Page>
    );
  const full = data.routines.length >= data.limits.perPerson;
  const newButton = (
    <Button onClick={() => setEditing("new")} disabled={full} title={full ? `You have ${data.limits.perPerson} routines, the most you may have` : undefined}>
      <Plus /> New routine
    </Button>
  );
  return (
    <Page>
      {actions.element}
      <PageHeader
        title="Routines"
        description="Messages Chat sends for you on a schedule while you are away, such as every weekday at 8:00. Each run is a new chat, and the count beside Routines says when one has something for you."
        actions={data.routines.length > 0 && newButton}
      />
      {data.routines.length === 0 ? (
        <EmptyState
          icon={CalendarClock}
          title="No routines yet"
          text="Ask for something to be done on a schedule: check your Slurm queue every weekday morning, draft your weekly status on Fridays, or look for new papers every night."
          action={newButton}
        />
      ) : (
        <div className="grid gap-3">
          {data.routines.map((r) => (
            <RoutineRow key={r.id} r={r} limits={data.limits} onEdit={() => setEditing(r)} actions={actions} />
          ))}
          <Note className="mt-1">
            {count(data.routines.length, "routine")} of {data.limits.perPerson}. Each runs until its end date, {data.limits.defaultDays} days after you make or renew it. Routines pause when you have not used Chat for {data.limits.idleDays} days, and after three failed runs in a row.
          </Note>
        </div>
      )}
      {editing && <EditDialog r={editing === "new" ? null : editing} limits={data.limits} onClose={() => setEditing(null)} />}
    </Page>
  );
}

// ---- One routine ----

function RunRow({ run, routine }: { run: RoutineRun; routine: Routine }) {
  const client = useQueryClient();
  const [busy, setBusy] = useState(false);
  const fresh = !run.seen && (run.status === "reported" || run.status === "needs");
  async function allow() {
    if (!run.waiting?.connectionId || !run.waiting.tool) return;
    setBusy(true);
    try {
      const saved = await api.request<RoutineDetail>(`${routinePath(routine.id)}/grants`, { method: "POST", body: { connectionId: run.waiting.connectionId, tool: run.waiting.tool } });
      client.setQueryData(routineKeys.one(routine.id), saved);
      toast(`${run.waiting.label} runs without asking in this routine from now on`);
    } catch (e) {
      toast(messageOf(e));
    }
    setBusy(false);
  }
  return (
    <li className="grid gap-1.5 border-b border-line-soft py-3 last:border-b-0">
      <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
        {fresh && <span className="size-2 shrink-0 rounded-full bg-signal" role="img" aria-label="Not opened yet" title="Not opened yet" />}
        <Pill tone={RUN_TONE[run.status]}>{RUN_WORDS[run.status]}</Pill>
        <span className="text-sm text-muted-foreground" title={when(run.startedAt)}>
          {when(run.startedAt)}
          {run.byHand && (routine.kind === "board" ? (run.card ? " · Handed over" : "") : " · Run now")}
        </span>
        {run.conversationId && (
          <Link href={chatHref(run.conversationId)} className="ml-auto inline-flex items-center gap-1 text-sm text-text-2 hover:text-foreground hover:underline">
            <MessageSquare className="size-3.5" /> Open chat
          </Link>
        )}
      </div>
      {run.card && (
        <p className="flex min-w-0 items-start gap-1.5 text-sm">
          <SquareKanban className="mt-[3px] size-3.5 shrink-0 text-muted-foreground" aria-hidden />
          <span className="sr-only">Card: </span>
          {routine.projectId ? (
            <Link href={`/projects/${encodeURIComponent(routine.projectId)}/board`} className="min-w-0 [overflow-wrap:anywhere] hover:underline">
              {run.card.title}
            </Link>
          ) : (
            <span className="min-w-0 [overflow-wrap:anywhere]">{run.card.title}</span>
          )}
        </p>
      )}
      {run.summary && <p className="text-sm [overflow-wrap:anywhere] text-text-2">{run.summary}</p>}
      {run.status === "needs" && run.waiting?.grantable && run.waiting.connectionId && (
        <div className="flex flex-wrap items-center gap-2">
          <Button size="xs" variant="outline" disabled={busy} onClick={allow}>
            Allow for this routine
          </Button>
          <span className="text-xs text-muted-foreground">Its next runs use it without asking.</span>
        </div>
      )}
    </li>
  );
}

function NotesSection({ r }: { r: Routine }) {
  const client = useQueryClient();
  const tools = callsTools(useModels().data, r.model);
  const [text, setText] = useState(r.notes);
  const [busy, setBusy] = useState(false);
  const changed = text.trim() !== r.notes;
  async function save() {
    setBusy(true);
    try {
      const saved = await api.request<RoutineDetail>(`${routinePath(r.id)}/notes`, { method: "PUT", body: { text } });
      client.setQueryData(routineKeys.one(r.id), saved);
      toast("Notes saved");
    } catch (e) {
      toast(messageOf(e));
    }
    setBusy(false);
  }
  return (
    <Section title="Notes" description="What one run leaves for the next, such as the papers it already told you about. Runs read and replace them; you can too.">
      <Textarea aria-label="Notes" value={text} maxLength={8000} rows={6} onChange={(e) => setText(e.target.value)} placeholder="Nothing yet. The first run starts them." className="font-mono text-sm" />
      {!tools && <Note className="text-amber">{NO_TOOLS_NOTES}</Note>}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground">
          {text.length.toLocaleString()} of 8,000 characters{r.notesAt && ` · changed ${ago(r.notesAt)}`}
        </span>
        <FormActions>
          {changed && (
            <Button variant="ghost" size="sm" onClick={() => setText(r.notes)}>
              Undo changes
            </Button>
          )}
          <Button size="sm" variant="outline" disabled={!changed || busy} onClick={save}>
            Save notes
          </Button>
        </FormActions>
      </div>
    </Section>
  );
}

export function RoutinePage({ id }: { id: string }) {
  const router = useRouter();
  const routine = useRoutine(id);
  const actions = useActions(() => router.push("/routines"));
  const [editing, setEditing] = useState(false);
  const [older, setOlder] = useState<{ items: RoutineRun[]; more: boolean } | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const d = routine.data;
  usePageChrome(d ? routineTitle(d.routine) : "Routine", null, "Routines");
  if (routine.isPending)
    return (
      <Page>
        <Loading label="Loading routine…" />
      </Page>
    );
  if (isFeatureOff(routine.error))
    return (
      <Page>
        <PageHeader title="Routines" />
        <FeatureOff what="Routines" plural icon={CalendarClock} />
      </Page>
    );
  if (isNotFound(routine.error))
    return (
      <Page>
        <NotFound what="routine" to="/routines" back="routines" />
      </Page>
    );
  if (routine.error || !d)
    return (
      <Page>
        <ErrorBox error={routine.error} onRetry={() => routine.refetch()} />
      </Page>
    );
  const r = d.routine;
  const board = r.kind === "board";
  const limits = d.limits;
  const state = stateWords(r, limits);
  const runs = [...d.runs, ...(older?.items ?? [])];
  async function loadMore() {
    setLoadingMore(true);
    try {
      const page = await api.request<{ items: RoutineRun[]; more: boolean }>(`${routinePath(id)}/runs?offset=${runs.length}`);
      setOlder((old) => ({ items: [...(old?.items ?? []), ...page.items], more: page.more }));
    } catch (e) {
      toast(messageOf(e));
    }
    setLoadingMore(false);
  }
  const uses = [
    r.workspace && "Workspace",
    r.browser && "Browser",
    r.collectionIds.length > 0 && count(r.collectionIds.length, "knowledge collection"),
    r.connectionsOff.length > 0 && `${count(r.connectionsOff.length, "connection")} off`,
  ].filter(Boolean);
  return (
    <Page>
      {actions.element}
      <PageHeader
        breadcrumb={
          <nav aria-label="Breadcrumb" className="-mb-1 flex min-w-0 items-center gap-1.5 text-sm text-muted-foreground">
            <Link href="/routines" className="shrink-0 hover:text-foreground">
              Routines
            </Link>
            <ChevronRight className="size-3.5 shrink-0 text-faint" />
            <span className="truncate text-text-2">{routineTitle(r)}</span>
          </nav>
        }
        title={<span className="[overflow-wrap:anywhere]">{routineTitle(r)}</span>}
        description={
          <span className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <Pill tone={state.tone}>{state.label}</Pill>
            {board && <span>Board pickup</span>}
            <span>{scheduleWords(r.schedule)}</span>
            {r.status === "on" && !r.running && <span>Next: {nextWords(r.nextSlotAt)}</span>}
            {r.running && <span className="text-signal">Running now</span>}
          </span>
        }
        actions={
          <>
            <Button variant="outline" onClick={() => setEditing(true)}>
              <Pencil /> Edit
            </Button>
            {r.status === "paused" ? (
              <Button variant="outline" onClick={() => actions.act(r, "resume")}>
                <Play /> Resume
              </Button>
            ) : (
              r.status === "on" && (
                <Button variant="outline" onClick={() => actions.act(r, "pause")}>
                  <Pause /> Pause
                </Button>
              )
            )}
            <Button onClick={() => actions.act(r, "run")} disabled={r.status === "ended" || r.running}>
              <Play /> {board ? "Pick up now" : "Run now"}
            </Button>
            <ActionsMenu r={r} onEdit={() => setEditing(true)} act={actions.act} remove={actions.remove} label="More routine actions" />
          </>
        }
      />
      {(state.why || renewable(r, limits)) && (
        <div className={cn("mb-4 flex flex-wrap items-center gap-3 rounded-lg border px-4 py-3 text-sm", r.status === "ended" ? "bg-card" : "border-amber/40 bg-amber/[0.06]")}>
          <span className="min-w-0 grow">{state.why || `${endWords(r)}. Renew it to keep it running another ${limits?.defaultDays ?? 30} days.`}</span>
          {renewable(r, limits) && (
            <Button size="sm" variant="outline" onClick={() => actions.act(r, "renew")}>
              <RotateCcw /> Renew
            </Button>
          )}
        </div>
      )}
      <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1.5fr)_minmax(0,1fr)]">
        <Section
          title="Runs"
          description={
            board
              ? "Each run works one card, in the card’s chat in the project. A card it did not finish waits in Needs you."
              : "Each run is a chat of its own. Runs with nothing to report stay here and out of your chat list. If you never open one, its chat is deleted when it leaves this history."
          }
        >
          {runs.length === 0 ? (
            <Note>It has not run yet.{r.status === "on" && ` The first run is ${nextWords(r.nextSlotAt).toLowerCase()}.`}</Note>
          ) : (
            <ul className="grid">
              {runs.map((run) => (
                <RunRow key={run.id} run={run} routine={r} />
              ))}
            </ul>
          )}
          {(older ? older.more : d.more) && (
            <Button variant="outline" size="sm" className="justify-self-start" disabled={loadingMore} onClick={loadMore}>
              Show older runs
            </Button>
          )}
        </Section>
        <div className="grid min-w-0 gap-4">
          <Section title="Settings" actions={<Button variant="ghost" size="sm" onClick={() => setEditing(true)}>Edit</Button>}>
            <div>
              {board ? (
                <p className="mb-2 line-clamp-6 text-md whitespace-pre-wrap [overflow-wrap:anywhere]">{r.prompt || <span className="text-muted-foreground">No standing instructions.</span>}</p>
              ) : (
                <p className="mb-2 line-clamp-6 text-md whitespace-pre-wrap [overflow-wrap:anywhere]">{r.prompt}</p>
              )}
              <DetailRow label={board ? "Picks up" : "When"}>{scheduleWords(r.schedule)}</DetailRow>
              {board && <DetailRow label="Cards each time">{r.cardsPerSlot}</DetailRow>}
              <DetailRow label="Time zone">{r.timeZone}</DetailRow>
              {!board && <DetailRow label="Tells you">{r.quiet ? "Only when there is something to report" : "After every run"}</DetailRow>}
              <DetailRow label="Model">{r.model}</DetailRow>
              <DetailRow label={board ? "Board" : "Project"}>
                {r.project ? (
                  board ? (
                    <Link href={`/projects/${encodeURIComponent(r.project.id)}/board`} className="min-w-0 hover:underline">
                      <ProjectName project={r.project} />
                    </Link>
                  ) : (
                    <ProjectName project={r.project} />
                  )
                ) : r.projectId ? (
                  "No longer yours to open"
                ) : (
                  "None"
                )}
              </DetailRow>
              {uses.length > 0 && <DetailRow label="Uses">{uses.join(", ")}</DetailRow>}
              <DetailRow label="Time limit">{count(r.minutes, "minute")}</DetailRow>
              <DetailRow label="Ends">{dayWords(r.endsOn)}</DetailRow>
            </div>
          </Section>
          {!board && <NotesSection key={`${r.id}:${r.notesAt ?? ""}`} r={r} />}
          <GrantsSection detail={d} />
        </div>
      </div>
      {editing && limits && <EditDialog r={r} limits={limits} onClose={() => setEditing(false)} />}
    </Page>
  );
}
