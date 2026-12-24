"use client";

// The dialog that makes or changes a routine: what to do, when, what each run's chat
// starts with (as a new chat's choices), when it ends, and whether it only speaks up
// when there is something to report. Its parts (the schedule, the model, what each run
// can use, the time limit and end date) are shared with a board's pickup dialog.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { toast } from "sonner";
import { isFolder, KINDS, type Connection } from "@/components/connections/connections";
import { useCollections } from "@/components/knowledge/api";
import { CheckField, Columns, Field, FormActions, FormDialog, FormError, Note, SelectField, TextAreaField, TextField, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { api } from "@/lib/api";
import { useCapabilities, useModels, usePreferences, useProjects } from "@/lib/queries";
import { browserZone, callsTools, dayFromToday, HOURS, NO_TOOLS_QUIET, refreshRoutines, routinePath, scheduleWords, WEEKDAYS, type Routine, type RoutineBody, type RoutineDetail, type RoutineLimits, type Schedule, type ScheduleKind } from "./api";

const KIND_OPTIONS: [ScheduleKind, string][] = [
  ["daily", "Every day"],
  ["weekdays", "Weekdays"],
  ["weekly", "Once a week"],
  ["hours", "Every few hours"],
];

/** The connections the person may turn on for a chat. */
function useConnections(on: boolean) {
  return useQuery({
    queryKey: ["routines", "connections"],
    // A folder's tools are never offered to an unattended run.
    queryFn: async () => ((await api.request<{ connections?: Connection[] }>("/api/connections")).connections ?? []).filter((c) => c.active && !isFolder(c)),
    enabled: on,
  });
}

/** The schedule the form says. */
export function scheduleOf(form: FormData): Schedule {
  const kind = String(form.get("routine-kind") || "daily") as ScheduleKind;
  return {
    kind,
    time: String(form.get("routine-time") || "08:00"),
    weekday: kind === "weekly" ? Number(form.get("routine-weekday") || 1) : null,
    everyHours: kind === "hours" ? Number(form.get("routine-every") || 4) : null,
  };
}

/** What the form says, as the body the server takes. */
export function routineBody(form: FormData, off: string[], collectionIds: string[], zone: string): RoutineBody {
  const projectId = String(form.get("routine-project") || "");
  return {
    name: String(form.get("routine-name") || "").trim(),
    prompt: String(form.get("routine-prompt") || "").trim(),
    model: String(form.get("routine-model") || ""),
    projectId: projectId || null,
    collectionIds,
    connectionsOff: off,
    workspace: form.get("routine-workspace") === "on",
    browser: form.get("routine-browser") === "on",
    schedule: scheduleOf(form),
    timeZone: zone,
    quiet: form.get("routine-quiet") === "on",
    minutes: Number(form.get("routine-minutes") || 10),
    endsOn: String(form.get("routine-ends") || ""),
  };
}

/** When it runs: how often, at what time, and the day or the gap. */
export function ScheduleFields({ schedule, limits }: { schedule?: Schedule; limits: RoutineLimits }) {
  const [kind, setKind] = useState<ScheduleKind>(schedule?.kind ?? "weekdays");
  const [time, setTime] = useState(schedule?.time ?? "08:00");
  const [weekday, setWeekday] = useState(String(schedule?.weekday ?? 1));
  const [every, setEvery] = useState(String(schedule?.everyHours ?? Math.max(limits.minHours, 4)));
  // A routine keeps the zone it was made in until it is saved from another one.
  const zone = browserZone();
  const hours = HOURS.filter((h) => h >= limits.minHours);
  // With no gap the server allows, every few hours is offered only to a routine that
  // already runs so, to say why it cannot be saved as it is.
  const kinds = hours.length > 0 || schedule?.kind === "hours" ? KIND_OPTIONS : KIND_OPTIONS.filter(([k]) => k !== "hours");
  const preview = scheduleWords({ kind, time, weekday: Number(weekday), everyHours: Number(every) });
  return (
    <Columns>
      <SelectField id="routine-kind" label="When" options={kinds} value={kind} onChange={(e) => setKind(e.target.value as ScheduleKind)} />
      <Field id="routine-time" label={kind === "hours" ? "Starting at" : "At"} help={`${preview}, in ${zone}.`}>
        <Input id="routine-time" name="routine-time" type="time" required value={time} onChange={(e) => setTime(e.target.value)} />
      </Field>
      {kind === "weekly" && <SelectField id="routine-weekday" label="Day" options={WEEKDAYS.map((d, i) => [String(i + 1), d] as const)} value={weekday} onChange={(e) => setWeekday(e.target.value)} />}
      {kind === "hours" && hours.length === 0 && (
        <Note role="status" className="sm:col-span-2">
          Routines every few hours are not offered on this server, so this one cannot be saved as it is. Choose another schedule to save it.
        </Note>
      )}
      {kind === "hours" && hours.length > 0 && (
        <SelectField
          id="routine-every"
          label="Every"
          options={hours.map((h) => [String(h), h === 1 ? "1 hour" : `${h} hours`] as const)}
          value={hours.includes(Number(every) as (typeof HOURS)[number]) ? every : String(hours[0] ?? 12)}
          onChange={(e) => setEvery(e.target.value)}
        />
      )}
    </Columns>
  );
}

/** The models the person may pick, and the one the form starts on: the routine's,
 *  else the person's default. */
function useModelChoice(value?: string) {
  const models = (useModels().data ?? []).filter((m) => m.id);
  const preferences = (usePreferences().data as { preferences?: { defaultModel?: string } } | undefined)?.preferences;
  const model = value ?? (models.some((m) => m.id === preferences?.defaultModel) ? preferences!.defaultModel! : (models[0]?.id ?? "auto"));
  return { models, model };
}

/** The model each run uses: the routine's, else the person's default. */
export function ModelField({ value, onChange }: { value?: string; onChange?: (model: string) => void }) {
  const { models, model } = useModelChoice(value);
  // Picked again once the models and the person's default have loaded.
  return <SelectField key={model} id="routine-model" label="Model" options={models.map((m) => [m.id, m.name || m.id] as const)} defaultValue={model} onChange={(e) => onChange?.(e.target.value)} />;
}

/** Which connections are off and which collections are on, as the form keeps them. */
export function useUses(routine?: Pick<Routine, "connectionsOff" | "collectionIds"> | null) {
  const [off, setOff] = useState<string[]>(routine?.connectionsOff ?? []);
  const [picked, setPicked] = useState<string[]>(routine?.collectionIds ?? []);
  return { off, setOff, picked, setPicked };
}

/** What each run can use: connections, a workspace, the browser and knowledge collections. */
export function UsesFields({ open, routine, uses }: { open: boolean; routine?: Pick<Routine, "workspace" | "browser"> | null; uses: ReturnType<typeof useUses> }) {
  const features = useCapabilities().data?.features ?? {};
  const collections = useCollections(!!features.knowledge).data?.collections ?? [];
  const connections = useConnections(!!features.connections && open).data ?? [];
  const { off, setOff, picked, setPicked } = uses;
  if (!(connections.length > 0 || features.workspaces || features.browser || (features.knowledge && collections.length > 0))) return null;
  return (
    <fieldset className="grid gap-2.5 rounded-md border p-3">
      <legend className="px-1 text-md font-medium">What each run can use</legend>
      {connections.map((c) => (
        <CheckField
          key={c.id}
          id={`routine-connection-${c.id}`}
          label={c.name}
          description={KINDS[c.kind as keyof typeof KINDS]?.label}
          checked={!off.includes(c.id)}
          onCheckedChange={(on) => setOff((old) => (on ? old.filter((x) => x !== c.id) : [...old, c.id]))}
        />
      ))}
      {features.workspaces && <CheckField id="routine-workspace" label="Workspace" description="A workspace of its own, started for each run." defaultChecked={routine?.workspace ?? false} />}
      {features.browser && <CheckField id="routine-browser" label="Browser" description="For pages that need a real browser." defaultChecked={routine?.browser ?? false} />}
      {features.knowledge &&
        collections.map((c) => (
          <CheckField
            key={c.id}
            id={`routine-collection-${c.id}`}
            label={c.name}
            description="Knowledge collection"
            checked={picked.includes(c.id)}
            onCheckedChange={(on) => setPicked((old) => (on ? [...old, c.id] : old.filter((x) => x !== c.id)))}
          />
        ))}
    </fieldset>
  );
}

/** Each run's time limit and the last day it runs. */
export function LimitFields({ routine, limits }: { routine?: Pick<Routine, "minutes" | "endsOn"> | null; limits: RoutineLimits }) {
  return (
    <Columns>
      <TextField id="routine-minutes" label="Time limit" type="number" min={1} max={limits.maxMinutes} required defaultValue={routine?.minutes ?? limits.defaultMinutes} help={`Minutes, up to ${limits.maxMinutes}. A run still going then is stopped.`} />
      <TextField
        id="routine-ends"
        label="Ends on"
        type="date"
        required
        min={dayFromToday(0)}
        max={dayFromToday(limits.maxDays)}
        defaultValue={routine?.endsOn ?? dayFromToday(limits.defaultDays)}
        help={`Up to ${limits.maxDays} days away. You can renew it near the end.`}
      />
    </Columns>
  );
}

export function RoutineDialog({ open, onOpenChange, routine, limits, onSaved }: { open: boolean; onOpenChange: (open: boolean) => void; routine?: Routine | null; limits: RoutineLimits; onSaved?: (id: string) => void }) {
  const client = useQueryClient();
  const projects = useProjects().data?.projects ?? [];
  const uses = useUses(routine);
  const zone = browserZone();
  const choice = useModelChoice(routine?.model);
  const [picked, setPicked] = useState<string | null>(null);
  const tools = callsTools(choice.models, picked ?? choice.model);
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const body = routineBody(form, uses.off, uses.picked, zone);
    const saved = routine
      ? await api.request<RoutineDetail>(routinePath(routine.id), { method: "PUT", body })
      : await api.request<RoutineDetail>("/api/routines", { method: "POST", body });
    client.setQueryData(["routines", saved.routine.id], (old: RoutineDetail | undefined) => ({ ...old, ...saved }));
    await refreshRoutines(client);
    toast(routine ? "Routine saved" : "Routine made");
    onOpenChange(false);
    onSaved?.(saved.routine.id);
  });
  return (
    <FormDialog open={open} onOpenChange={onOpenChange} wide title={routine ? "Edit routine" : "New routine"} description="Chat runs it for you on its schedule, in a new chat each time, as you.">
      <form onSubmit={onSubmit} className="grid gap-4">
        <TextField id="routine-name" label="Name" required maxLength={120} defaultValue={routine?.name ?? ""} placeholder="Morning queue check" autoComplete="off" />
        <TextAreaField
          id="routine-prompt"
          label="What to do"
          required
          maxLength={8000}
          rows={5}
          defaultValue={routine?.prompt ?? ""}
          placeholder="Check my Slurm queue and tell me if a job failed since yesterday, with its error."
          help="Written as you would write a message. Nobody is there to answer questions while it runs."
        />
        <ScheduleFields schedule={routine?.schedule} limits={limits} />
        <CheckField
          id="routine-quiet"
          label="Only tell me when there is something to report"
          defaultChecked={routine?.quiet ?? false}
          description={
            <>
              A run with nothing new is kept in the routine's history, but it does not show in your chats or in the count.
              {!tools && <span className="mt-1 block text-amber">{NO_TOOLS_QUIET}</span>}
            </>
          }
        />
        <Columns>
          <ModelField value={routine?.model} onChange={setPicked} />
          <SelectField id="routine-project" label="Project" options={[["", "No project"] as const, ...projects.map((p) => [p.id, p.name] as const)]} defaultValue={routine?.projectId ?? ""} help="Each run's chat goes in it, with what a project chat gets." />
        </Columns>
        <UsesFields open={open} routine={routine} uses={uses} />
        <LimitFields routine={routine} limits={limits} />
        <FormError message={error} />
        <FormActions>
          <Button type="submit" disabled={busy}>
            {routine ? "Save" : "Make routine"}
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}
