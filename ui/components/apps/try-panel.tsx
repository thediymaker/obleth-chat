"use client";

// Try the draft: a field per input, Run, then the answer and each step's trace.
// The canvas shows the same trace on its cards.

import { CircleAlert, CircleCheck, Play, Square, X } from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { FormError, messageOf, Pill, type Tone } from "@/components/manage/kit";
import { cn } from "@/lib/utils";
import { InputFields } from "./input-fields";
import type { TraceEntry } from "./layout";
import { type Field, pretty } from "./model";
import { RunNowLine, took } from "./run-parts";
import { type InputValues, readTryInputs } from "./step-draft";
import type { TryResult } from "./api";

export function Json({ value, className }: { value: unknown; className?: string }) {
  return <pre className={cn("max-h-80 overflow-auto rounded-md bg-code p-3 font-mono text-xs leading-relaxed whitespace-pre-wrap break-words", className)}>{pretty(value)}</pre>;
}

/** A run's status as a Pill: completed, running, or anything else as failed. */
const RUN_STATUS: Record<string, [string, Tone]> = { completed: ["Completed", "accent"], running: ["Running", ""] };
export function RunStatus({ status, className }: { status: string; className?: string }) {
  const [label, tone] = RUN_STATUS[status] ?? ["Failed", "danger"];
  return (
    <Pill tone={tone} className={className}>
      {label}
    </Pill>
  );
}

/** The steps a run went through: time, the path a branch took, and on opening its output or error. */
export function Trace({ trace, open = false }: { trace: TraceEntry[]; open?: boolean }) {
  if (!trace.length) return null;
  return (
    <ol className="grid divide-y rounded-md border">
      {trace.map((t, i) => (
        <li key={i}>
          <details open={open && !t.ok} className="group">
            <summary className="flex cursor-pointer list-none items-center gap-2 px-3 py-2 text-sm hover:bg-accent [&::-webkit-details-marker]:hidden">
              {t.ok ? <CircleCheck className="size-3.5 shrink-0 text-success" /> : <CircleAlert className="size-3.5 shrink-0 text-destructive-foreground" />}
              <span className="min-w-0 grow truncate">
                {t.title || t.id}
                {t.path && <span className="text-muted-foreground"> → {t.path}</span>}
              </span>
              <span className="shrink-0 text-xs text-faint">{t.ok ? took(t.ms) : "failed"}</span>
            </summary>
            <div className="grid gap-2 px-3 pb-3">
              {t.note && <p className="text-xs text-muted-foreground">{t.note}</p>}
              <Json value={t.ok ? t.output : t.error} />
            </div>
          </details>
        </li>
      ))}
    </ol>
  );
}

export function TryPanel({ inputs, result, onRun, onStop, onClear }: { inputs: Field[]; result: TryResult | null; onRun: (inputs: Record<string, unknown>) => Promise<void>; onStop: () => void; onClear: () => void }) {
  const [values, setValues] = useState<InputValues>({});
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const set = (name: string, value: InputValues[string]) => setValues((v) => ({ ...v, [name]: value }));
  return (
    <div className="grid gap-4">
      <form
        id="app-test-form"
        className="grid gap-3"
        onSubmit={async (e) => {
          e.preventDefault();
          setError("");
          setBusy(true);
          try {
            await onRun(readTryInputs(inputs, values));
          } catch (err) {
            setError(messageOf(err));
          } finally {
            setBusy(false);
          }
        }}
      >
        <div>
          <h3 className="text-base font-semibold">Try the draft</h3>
          <p className="text-xs text-muted-foreground">Runs the steps as they are now, published or not. Each card shows how its step went.</p>
        </div>
        <InputFields inputs={inputs} values={values} onChange={set} names prefix="app-try" />
        <FormError message={error} />
        <div className="flex items-center gap-2">
          <Button type="submit" size="sm" disabled={busy}>
            <Play /> {busy ? "Running…" : "Run"}
          </Button>
          {busy && result?.status === "running" && (
            <Button type="button" size="sm" variant="outline" onClick={onStop}>
              <Square /> Stop
            </Button>
          )}
          {result && !busy && (
            <Button type="button" size="sm" variant="ghost" onClick={onClear}>
              <X /> Clear
            </Button>
          )}
        </div>
      </form>
      {result && (
        <div className="grid gap-3" aria-live="polite">
          <div className="flex items-center justify-between">
            <RunStatus status={result.status} />
            <span className="text-xs text-faint">{took(result.ms)}</span>
          </div>
          {result.status === "running" ? <RunNowLine now={result.now} /> : result.error ? <p className="text-sm text-destructive-foreground">{result.error}</p> : <Json value={result.output} />}
          <Trace trace={result.trace ?? []} open />
        </div>
      )}
    </div>
  );
}
