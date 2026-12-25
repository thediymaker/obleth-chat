"use client";

// An app's own page when it is a form (/a/<id>/<slug>): the person fills its inputs
// and starts a run, which goes on without the page. Their runs stay listed below, each
// with the steps it went through, its transfers and what it answered.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlert, CircleCheck, Play, RotateCcw, Square } from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { ErrorBox, Eyebrow, Loading } from "@/components/app-shell/page";
import { Markdown } from "@/components/chat/markdown-view";
import { TransferCard } from "@/components/chat/transfer-card";
import { FormError, messageOf } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { ApiError } from "@/lib/api";
import { when } from "@/lib/format";
import { cn } from "@/lib/utils";
import { type AppPage, appPageKey, type AppRun, getMyRun, listMyRuns, myRunKey, myRunsKey, startRun, stopRun, type ToldPlace } from "./api";
import { inputLabel, InputFields } from "./input-fields";
import { type Field, isPlace, placeText } from "./model";
import { RunNowLine, took } from "./run-parts";
import { type InputValues, readTryInputs } from "./step-draft";
import { Json, RunStatus } from "./try-panel";

/** The form's values from what a run was given, to run it again. */
export function valuesOf(inputs: Field[], given: unknown): InputValues {
  const from = (given ?? {}) as Record<string, unknown>;
  const out: InputValues = {};
  for (const f of inputs) {
    const v = from[f.name];
    if (v == null) continue;
    if (f.type === "file" || f.type === "folder") {
      if (isPlace(v)) out[f.name] = v;
    } else if (f.type === "boolean") out[f.name] = !!v;
    else out[f.name] = f.type === "json" ? JSON.stringify(v) : String(v);
  }
  return out;
}
/** A run in the list by what it was given: "run-7 · S-12". */
export function runTitle(inputs: Field[], given: unknown): string {
  const from = (given ?? {}) as Record<string, unknown>;
  return inputs
    .map((f) => from[f.name])
    .filter((v) => v != null && v !== "" && typeof v !== "boolean")
    .map((v) => (isPlace(v) ? v.path.split("/").filter(Boolean).at(-1) || v.path : typeof v === "string" ? v : JSON.stringify(v)))
    .slice(0, 3)
    .join(" · ");
}

/** What a run answered: text as it reads, an object field by field, anything else as JSON. */
export function Answer({ value }: { value: unknown }) {
  if (value == null || value === "") return <p className="text-sm text-muted-foreground">It gave no answer.</p>;
  if (typeof value === "string") return <Markdown text={value} className="text-base leading-[1.75]" />;
  if (typeof value !== "object") return <p className="text-base">{String(value)}</p>;
  if (Array.isArray(value) || isPlace(value)) return isPlace(value) ? <p className="font-mono text-sm break-all">{placeText(value)}</p> : <Json value={value} />;
  return (
    <dl className="grid gap-3">
      {Object.entries(value).map(([name, v]) => (
        <div key={name} className="grid min-w-0 gap-0.5">
          <dt className="text-xs text-muted-foreground">{inputLabel(name)}</dt>
          <dd className="min-w-0">{v != null && typeof v === "object" && !isPlace(v) ? <Json value={v} /> : <Answer value={v} />}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Text with an app's references in words: an input by its label, anything else as what it is. */
export const inWords = (text: string) =>
  text.replace(/\{\{\s*([^{}]*?)\s*\}\}/g, (_, path: string) => {
    const input = path.match(/^inputs\.([a-z0-9_]+)$/)?.[1];
    return input ? `‹${inputLabel(input)}›` : "‹worked out during the run›";
  });
/** What a step does on Globus that the person does not pick, as one line. */
export function toldLine(t: ToldPlace): string {
  const write = t.does === "copy_to" || t.does === "write";
  const at = t.input
    ? `the ${write ? "folder" : "place"} you choose as ${inputLabel(t.input)}`
    : isPlace(t.place)
      ? `${inWords(t.place.path)} on ${t.place.name || t.place.collection}`
      : t.place != null
        ? `a ${write || t.does === "list" ? "folder" : "file"} the app works out during the run`
        : write || t.does === "list"
          ? `a folder from the step “${t.from}”`
          : `files from the step “${t.from}”`;
  const name = inWords(t.name || "");
  if (t.does === "list") return `Lists ${at}`;
  if (t.does === "read") return `Reads ${at}`;
  if (t.does === "copy_from") return `Copies ${at}`;
  if (t.does === "copy_to") return `Copies into ${name ? `${name} in ` : ""}${at}, and replaces files there ${t.replaces === "older" ? "that are older" : "whose contents differ"}`;
  return `Writes ${name} in ${at}${t.replaces === "any" ? ", and replaces a file of that name" : ""}`;
}

/** What the person should know before they run it: what it does with files of its own
 *  accord, and who reads the runs. */
function BeforeRunning({ app }: { app: AppPage }) {
  if (!app.places.length && (!app.owner || app.projectId)) return null;
  return (
    <div className="grid gap-2 text-sm text-text-2">
      {!!app.places.length && (
        <div className="grid gap-1">
          <p>As your Globus account, and without asking again, this app also:</p>
          <ul className="grid list-disc gap-1 pl-5" aria-label="What the app does with files">
            {app.places.map((t, i) => (
              <li key={i} className="break-words" title={isPlace(t.place) ? `Collection ${t.place.collection}` : undefined}>
                {toldLine(t)}
              </li>
            ))}
          </ul>
        </div>
      )}
      {app.owner && !app.projectId && (
        <p>
          {app.owner} owns this app and can read what you enter, the answer and part of what each step gave{app.globus ? ", which includes the text of files it reads" : ""}.
        </p>
      )}
    </div>
  );
}

/** One run, followed until it ends. */
function RunView({ app, id, onAgain }: { app: AppPage; id: string; onAgain: (run: AppRun) => void }) {
  const client = useQueryClient();
  const [stopping, setStopping] = useState(false);
  const q = useQuery({
    queryKey: myRunKey(app.id, id),
    queryFn: () => getMyRun(app.id, id),
    // Often while it is young, then every ten seconds: a transfer can take hours.
    refetchInterval: (query) => {
      const run = query.state.data;
      if (!run || run.status !== "running") return false;
      return Date.now() - new Date(run.startedAt).getTime() < 60_000 ? 2_000 : 10_000;
    },
  });
  const run = q.data;
  const ended = !!run && run.status !== "running";
  useEffect(() => {
    if (ended) void client.invalidateQueries({ queryKey: myRunsKey(app.id), exact: true });
  }, [ended, client, app.id]);
  if (!run) return q.error ? <ErrorBox compact error={messageOf(q.error)} onRetry={() => q.refetch()} /> : <Loading />;
  const stop = async () => {
    setStopping(true);
    try {
      await stopRun(app.id, id);
    } catch (e) {
      toast(messageOf(e));
    }
    await q.refetch();
    setStopping(false);
  };
  return (
    <div className="grid min-w-0 gap-4 px-3 pt-1 pb-4">
      {!!run.trace?.length && (
        <ol className="grid gap-1.5" aria-label="Steps">
          {run.trace.map((t, i) => (
            <li key={i} className="flex items-center gap-2 text-sm">
              {t.ok ? <CircleCheck className="size-3.5 shrink-0 text-success" aria-label="Done" /> : <CircleAlert className="size-3.5 shrink-0 text-destructive-foreground" aria-label="Failed" />}
              <span className="grid min-w-0 grow">
                <span className="truncate">{t.title || inputLabel(t.id)}</span>
                {t.note && <span className="text-xs text-muted-foreground">{t.note}</span>}
              </span>
              <span className="shrink-0 font-mono text-xs text-muted-foreground tabular-nums">{took(t.ms)}</span>
            </li>
          ))}
        </ol>
      )}
      {!ended && <RunNowLine now={run.now} />}
      {run.transfers?.map((t) => <TransferCard key={t.transfer.id} item={{ key: t.transfer.id, connectionId: t.connectionId, transfer: t.transfer }} />)}
      {ended && (run.error ? <p className="text-sm break-words text-destructive-foreground">{run.error}</p> : <Answer value={run.output} />)}
      {ended ? (
        <Button variant="outline" size="sm" className="justify-self-start" onClick={() => onAgain(run)}>
          <RotateCcw /> Fill the form with these inputs
        </Button>
      ) : (
        <div className="flex flex-wrap items-center gap-3">
          <Button variant="outline" size="sm" disabled={stopping} onClick={stop}>
            <Square /> {stopping ? "Stopping…" : "Stop"}
          </Button>
          <span className="text-xs text-muted-foreground">You can close this page: the run goes on.</span>
        </div>
      )}
    </div>
  );
}

export function AppFormPage({ app }: { app: AppPage }) {
  const client = useQueryClient();
  const [values, setValues] = useState<InputValues>({});
  const [error, setError] = useState("");
  const [starting, setStarting] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const runs = useQuery({ queryKey: myRunsKey(app.id), queryFn: () => listMyRuns(app.id) });
  // A run under way opens by itself, as after a trip to Globus for its consent.
  const [looked, setLooked] = useState(false);
  useEffect(() => {
    if (looked || !runs.data) return;
    setLooked(true);
    setOpen((now) => now ?? runs.data.find((r) => r.status === "running")?.id ?? null);
  }, [looked, runs.data]);
  const start = async () => {
    setError("");
    setStarting(true);
    try {
      const missing = app.inputs.find((f) => f.required && f.type !== "boolean" && (values[f.name] == null || values[f.name] === ""));
      if (missing) throw new Error(`${inputLabel(missing.name)} is needed`);
      setOpen(await startRun(app, readTryInputs(app.inputs, values)));
      await client.invalidateQueries({ queryKey: myRunsKey(app.id), exact: true });
    } catch (e) {
      setError(messageOf(e));
      // Published again meanwhile: the form becomes the new version's, with what was filled in.
      if (e instanceof ApiError && e.status === 409) await client.invalidateQueries({ queryKey: appPageKey(app.id) });
    }
    setStarting(false);
  };
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto grid w-full max-w-[820px] grid-cols-[minmax(0,1fr)] gap-8 px-4 py-8 sm:px-6">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">{app.name}</h1>
          {app.description && <p className="mt-2 text-md text-muted-foreground">{app.description}</p>}
        </div>
        <form
          className="grid gap-4 rounded-xl border bg-card p-4 sm:p-5"
          aria-label="Start a run"
          onSubmit={(e) => {
            e.preventDefault();
            void start();
          }}
        >
          <InputFields inputs={app.inputs} values={values} onChange={(name, value) => setValues((v) => ({ ...v, [name]: value }))} prefix="app-form" />
          <BeforeRunning app={app} />
          <FormError message={error} />
          <div className="flex flex-wrap items-center gap-3">
            <Button type="submit" disabled={starting}>
              <Play /> {starting ? "Starting…" : "Run"}
            </Button>
            <span className="text-xs text-muted-foreground">{app.globus ? "It works with your files, as your Globus account." : "It runs with your access."}</span>
          </div>
        </form>
        <section className="grid gap-3" aria-label="Your runs">
          <Eyebrow>Your runs</Eyebrow>
          {runs.error ? (
            <ErrorBox compact error={messageOf(runs.error)} onRetry={() => runs.refetch()} />
          ) : !runs.data ? (
            <Loading />
          ) : !runs.data.length ? (
            <p className="text-sm text-muted-foreground">None yet.</p>
          ) : (
            <ul className="divide-y rounded-lg border">
              {runs.data.map((r) => (
                <li key={r.id}>
                  <button type="button" aria-expanded={open === r.id} onClick={() => setOpen(open === r.id ? null : r.id)} className="flex w-full min-w-0 items-center gap-3 px-3 py-2.5 text-left hover:bg-accent">
                    <RunStatus status={r.status} className="w-20 shrink-0 justify-center" />
                    <span className={cn("min-w-0 grow truncate text-md", open === r.id && "font-medium")}>{runTitle(app.inputs, r.inputs) || `Version ${r.version}`}</span>
                    <span className="shrink-0 text-xs text-faint">{when(r.startedAt)}</span>
                  </button>
                  {open === r.id && (
                    <RunView
                      app={app}
                      id={r.id}
                      onAgain={(run) => {
                        setValues(valuesOf(app.inputs, run.inputs));
                        window.scrollTo?.({ top: 0 });
                        document.getElementById("main")?.querySelector("form")?.scrollIntoView?.({ block: "center" });
                      }}
                    />
                  )}
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>
    </div>
  );
}
