"use client";

// Numbers tied to research runs on the Paper tab: the list the status strip's line
// opens, with each marker's file and line, its sentence, what the run printed and the
// fixes, and the dialog that inserts a run's number with its marker.

import { useState } from "react";
import { FormDialog } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { NumberFix, NumberItem, RunValues } from "./api";
import { inFolder } from "./model";
import { needsLook, outcomeText } from "./numbers";

const TAGS: Record<NumberItem["outcome"], string> = {
  matches: "Matches",
  differs: "Differs",
  "no-run": "No such run",
  "no-value": "No such value",
  unfinished: "Did not finish",
};

/** The markers checked, those that need a look first. Clicking an item goes to its
 *  line; a fix changes the person's text and saves nothing. */
export function NumbersList({ items, folder, go, fix }: { items: NumberItem[]; folder: string; go: (item: NumberItem) => void; fix: (item: NumberItem, fix: NumberFix) => void }) {
  const ordered = [...items].sort((a, b) => Number(needsLook(b)) - Number(needsLook(a)));
  return (
    <ul className="grid max-h-64 grid-cols-[minmax(0,1fr)] gap-0.5 overflow-y-auto" aria-label="Numbers tied to runs">
      {ordered.map((item, i) => (
        <li key={`${item.path}:${item.line}:${item.marker.text}:${i}`} className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-1 rounded-md px-1.5 py-1 hover:bg-accent/60">
          <button type="button" onClick={() => go(item)} className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-0.5 text-left text-xs">
            <span className="flex min-w-0 items-baseline gap-2">
              <span className={cn("shrink-0 font-medium", needsLook(item) ? "text-amber" : "text-muted-foreground")}>{item.outcome === "matches" && item.newer ? "Newer run" : TAGS[item.outcome]}</span>
              <span className="max-w-[45%] shrink-0 truncate font-mono text-muted-foreground" title={`${item.path}:${item.line}`}>
                {inFolder(item.path, folder)}:{item.line}
              </span>
              <span className="min-w-0 flex-1 truncate text-text-2" title={item.sentence}>
                {item.sentence}
              </span>
            </span>
            <span className="min-w-0 break-words text-muted-foreground">
              {outcomeText(item)}
              {item.newer ? `. Run ${item.newer.run} is newer and printed ${item.name} ${item.newer.printed}` : ""}
            </span>
          </button>
          {(item.fix || item.newer) && (
            <span className="flex flex-wrap gap-1">
              {item.fix && (
                <Button size="sm" variant="outline" className="h-6 px-2 text-xs" onClick={() => fix(item, item.fix!)}>
                  {item.fix.label}
                </Button>
              )}
              {item.newer && (
                <Button size="sm" variant="outline" className="h-6 px-2 text-xs" onClick={() => fix(item, item.newer!.fix)}>
                  {item.newer.fix.label}
                </Button>
              )}
            </span>
          )}
        </li>
      ))}
    </ul>
  );
}

/** Picks a run and one of the values it printed; `insert` puts it in at the cursor. */
export function InsertNumberDialog({ open, onOpenChange, runs, metric, insert }: { open: boolean; onOpenChange: (open: boolean) => void; runs: RunValues[]; metric: string; insert: (run: number, name: string, value: string) => void }) {
  const usable = runs.filter((r) => r.status === "completed" && r.values.length);
  const [chosen, setChosen] = useState<number | null>(null);
  const run = usable.find((r) => r.number === chosen) ?? usable[0];
  return (
    <FormDialog open={open} onOpenChange={onOpenChange} title="Insert a run's number" description="The value goes in at the cursor, and a marker naming the run ends the line, so the number is checked against the run from now on.">
      {usable.length ? (
        <div className="grid gap-3">
          <label className="grid gap-1 text-xs font-medium text-muted-foreground" htmlFor="insert-run">
            Run
            <select id="insert-run" value={run?.number} onChange={(e) => setChosen(Number(e.target.value))} className="h-9 w-full min-w-0 truncate rounded-md border border-input bg-transparent px-2 text-md font-normal text-foreground">
              {usable.map((r) => (
                <option key={r.number} value={r.number}>
                  Run {r.number} · {r.title}
                </option>
              ))}
            </select>
          </label>
          <div className="grid gap-1">
            <p className="text-xs font-medium text-muted-foreground">What it printed</p>
            <ul className="grid max-h-64 grid-cols-[minmax(0,1fr)] overflow-y-auto rounded-md border" aria-label={`What run ${run?.number} printed`}>
              {run?.values.map((v) => (
                <li key={v.name}>
                  <button
                    type="button"
                    onClick={() => {
                      insert(run.number, v.name, v.value);
                      onOpenChange(false);
                    }}
                    className="flex w-full min-w-0 items-baseline gap-3 px-2.5 py-1.5 text-left text-md hover:bg-accent"
                  >
                    <span className="min-w-0 flex-1 truncate font-mono text-sm" title={v.name}>
                      {v.name}
                      {v.name === metric && <span className="ml-1.5 font-sans text-xs text-muted-foreground">main metric</span>}
                    </span>
                    <span className="shrink-0 font-mono text-sm tabular-nums">{v.value}</span>
                  </button>
                </li>
              ))}
            </ul>
          </div>
        </div>
      ) : (
        <p className="text-md text-muted-foreground">No run has finished with values yet. Numbers come from completed runs.</p>
      )}
    </FormDialog>
  );
}
