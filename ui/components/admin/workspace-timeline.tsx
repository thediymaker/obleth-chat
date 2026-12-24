"use client";

// Two pictures for Administration › Workspaces: a row per day with one bar for each pod
// from its start to its stop, and a dot for each start by how long the pod took to be
// ready. Both say the same in words, and the timeline also as a table.

import { useState } from "react";
import { Button } from "@/components/ui/button";
import { count, num } from "@/lib/format";
import { cn } from "@/lib/utils";
import { td, th } from "@/components/manage/kit";
import { DAY, dayPieces, hours, packLanes, pointLabel, roundStep, utcDays, type HistoryPoint, type PodRun } from "./workspaces";

const KIND = {
  workspace: { name: "Workspace", color: "var(--chart-1)" },
  browser: { name: "Browser", color: "var(--chart-3)" },
} as const;
const BAD = "var(--chart-bad)";
const failed = (run: PodRun) => run.outcome === "error";

const utc = (at: number, options: Intl.DateTimeFormatOptions) => new Date(at).toLocaleDateString(undefined, { ...options, timeZone: "UTC" });
const clock = (at: number) => new Date(at).toISOString().slice(11, 16);
const dayName = (at: number) => utc(at, { month: "short", day: "numeric" });
const rowName = (at: number) => `${utc(at, { weekday: "short" })} ${new Date(at).getUTCDate()}`;
const length = (run: PodRun, now: number) => hours(Math.max(0, (run.stoppedAt ? Date.parse(run.stoppedAt) : now) - Date.parse(run.startedAt)) / 36e5);

/** One run in words: kind, times and length. */
export function runText(run: PodRun, now: number) {
  const a = Date.parse(run.startedAt);
  const b = run.stoppedAt ? Date.parse(run.stoppedAt) : now;
  const overnight = Math.floor(a / DAY) !== Math.floor(b / DAY);
  const at = (t: number) => (overnight ? `${dayName(t)} ${clock(t)}` : clock(t));
  const times = run.stoppedAt ? `${at(a)} to ${at(b)} UTC` : `from ${at(a)} UTC, still running`;
  return `${KIND[run.kind]?.name ?? run.kind}, ${times}, ${length(run, now)}${failed(run) ? ", did not start" : ""}`;
}

/** What the whole timeline shows, in one sentence. */
function summary(runs: PodRun[], days: number[]) {
  const span = days.length > 1 ? `${dayName(days[0]!)} to ${dayName(days.at(-1)!)}` : dayName(days[0]!);
  if (!runs.length) return `Pods by day and hour, ${span}: no pod ran.`;
  const browsers = runs.filter((r) => r.kind === "browser").length;
  const bad = runs.filter(failed).length;
  return `Pods by day and hour, ${span}: ${count(runs.length - browsers, "workspace run", "workspace runs")} and ${count(browsers, "browser run", "browser runs")}${bad ? `, of which ${num(bad)} did not start` : ""}.`;
}

/** Bar height and gap: thinner as a day needs more lanes. */
const lane = (lanes: number) => (lanes <= 2 ? [12, 4] : lanes <= 4 ? [9, 3] : lanes <= 8 ? [7, 2] : lanes <= 16 ? [5, 1] : lanes <= 48 ? [3, 1] : [2, 0]);

/** The key to the bars. A start that failed is a hollow bar, not only another color. */
export function TimelineKey({ runs }: { runs: PodRun[] }) {
  return (
    <ul className="flex flex-wrap items-center gap-x-4 gap-y-1 text-sm">
      {Object.values(KIND).map((k) => (
        <li key={k.name} className="inline-flex items-center gap-1.5">
          <i aria-hidden className="inline-block size-2.5 rounded-[3px]" style={{ background: k.color }} />
          {k.name}
        </li>
      ))}
      {runs.some(failed) && (
        <li className="inline-flex items-center gap-1.5">
          <i aria-hidden className="inline-block size-2.5 rounded-[3px] border-2" style={{ borderColor: BAD }} />
          Did not start (hollow)
        </li>
      )}
    </ul>
  );
}

const GRID = "grid grid-cols-[4.5rem_minmax(0,1fr)_4.5rem_4.5rem]";
const GRID_REFUSED = "grid grid-cols-[4.5rem_minmax(0,1fr)_4.5rem_4.5rem_5.5rem]";
const TICKS = [0, 4, 8, 12, 16, 20, 24];

export function PodTimeline({ runs, series, start, now, slots = 0 }: { runs: PodRun[]; series: HistoryPoint[]; start?: string; now: number; slots?: number }) {
  const [table, setTable] = useState(false);
  const days = utcDays(start, now);
  if (!days.length) return null;
  // Pod hours come from the server's figures, which count every run even when not all are drawn.
  const of = (day: number) => {
    const points = series.filter((p) => Math.floor(Date.parse(p.at) / DAY) * DAY === day);
    return {
      ran: points.reduce((sum, p) => sum + (Number(p.workspaceHours) || 0) + (Number(p.browserHours) || 0), 0),
      peak: Math.max(0, ...points.map((p) => Number(p.peak) || 0)),
      refused: points.reduce((sum, p) => sum + (Number(p.refused) || 0), 0),
    };
  };
  const refusals = series.filter((p) => Number(p.refused) > 0);
  const grid = refusals.length ? GRID_REFUSED : GRID;
  // Only runs that reach into the period are counted and listed.
  const shown = runs.filter((r) => days.some((day) => dayPieces([r], day, now).length));
  // By the hour for today, by the day otherwise; the same words the picture is read out as.
  const away = refusals.length ? `Turned away: ${refusals.map((p) => `${num(p.refused)} ${days.length === 1 ? "from" : "on"} ${pointLabel(p.at, days.length)}`).join(", ")}.` : "";
  return (
    <div className="grid gap-3 [&>*]:min-w-0">
      <div role="region" aria-label="Pod timeline" tabIndex={0} className="relative overflow-x-auto">
        <div role="img" aria-label={`${summary(shown, days)}${away && ` ${away}`}`} className="min-w-[700px]">
          <div className={cn(grid, "text-2xs text-muted-foreground")}>
            <span className="sticky left-0 bg-card" />
            <div className="relative h-6">
              {TICKS.map((h) => (
                <span key={h} className={cn("absolute", h === 24 ? "-translate-x-full" : h > 0 && "-translate-x-1/2")} style={{ left: `${(h / 24) * 100}%` }}>
                  {String(h).padStart(2, "0")}:00
                </span>
              ))}
            </div>
            <span className="text-right">Pod hours</span>
            <span className="text-right">At once</span>
            {refusals.length > 0 && <span className="text-right">Turned away</span>}
          </div>
          {days.map((day) => {
            const { placed, lanes } = packLanes(dayPieces(shown, day, now), 0.008);
            const [height, gap] = lane(lanes) as [number, number];
            const { ran, peak, refused } = of(day);
            const quiet = !placed.length && !ran && !refused;
            return (
              <div key={day} data-day={new Date(day).toISOString().slice(0, 10)} className={cn(grid, "border-t border-line-soft text-sm", quiet && "text-muted-foreground")}>
                <span className="sticky left-0 z-10 flex items-center bg-card">{rowName(day)}</span>
                <div
                  className="relative"
                  data-lanes={lanes}
                  style={{
                    height: Math.max(26, lanes * height + Math.max(0, lanes - 1) * gap + 16),
                    backgroundImage: "repeating-linear-gradient(90deg, var(--line-soft) 0 1px, transparent 1px 16.6667%)",
                  }}
                >
                  {placed.map((p, i) => {
                    const color = failed(p.run) ? BAD : (KIND[p.run.kind]?.color ?? "var(--chart-other)");
                    return (
                      <span
                        key={i}
                        title={runText(p.run, now)}
                        data-run={p.run.kind}
                        className={cn("absolute min-w-[5px] rounded-[3px]", failed(p.run) && "border")}
                        style={{
                          top: 8 + p.lane * (height + gap),
                          height,
                          width: `${((p.to - p.from) * 100).toFixed(2)}%`,
                          // Against the right edge, so a short late run stays inside the day.
                          ...(p.from > 0.992 ? { right: 0 } : { left: `${(p.from * 100).toFixed(2)}%` }),
                          ...(failed(p.run) ? { borderColor: color } : { background: color }),
                        }}
                      />
                    );
                  })}
                </div>
                <span className="flex items-center justify-end whitespace-nowrap">{ran ? hours(ran) : "0"}</span>
                <span className="flex items-center justify-end whitespace-nowrap">{peak && slots ? `${num(peak)} of ${num(slots)}` : num(peak)}</span>
                {refusals.length > 0 && <span className={cn("flex items-center justify-end tabular-nums", refused > 0 && "font-medium text-destructive-foreground")}>{num(refused)}</span>}
              </div>
            );
          })}
        </div>
      </div>
      {away && days.length === 1 && <p className="text-sm text-muted-foreground">{away}</p>}
      {shown.length > 0 && (
        <div>
          <Button size="xs" variant="outline" aria-expanded={table} onClick={() => setTable(!table)}>
            {table ? "Hide the table" : "Show as a table"}
          </Button>
        </div>
      )}
      {table && shown.length > 0 && (
        <div role="region" aria-label="Pod runs" tabIndex={0} className="relative max-h-80 overflow-auto rounded-lg border">
          <table className="w-full min-w-[520px] text-left">
            <thead className="border-b">
              <tr>
                {["Kind", "Started (UTC)", "Stopped (UTC)", "Length", "Result"].map((h) => (
                  <th key={h} scope="col" className={th}>
                    {h}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {[...shown]
                .sort((a, b) => Date.parse(b.startedAt) - Date.parse(a.startedAt))
                .map((r, i) => (
                  <tr key={i} className="border-b border-line-soft last:border-0">
                    <td className={td}>{KIND[r.kind]?.name ?? r.kind}</td>
                    <td className={td}>{`${dayName(Date.parse(r.startedAt))} ${clock(Date.parse(r.startedAt))}`}</td>
                    <td className={td}>{r.stoppedAt ? `${dayName(Date.parse(r.stoppedAt))} ${clock(Date.parse(r.stoppedAt))}` : "Still running"}</td>
                    <td className={td}>{length(r, now)}</td>
                    <td className={td}>{failed(r) ? "Did not start" : r.stoppedAt ? "Ran" : "Running"}</td>
                  </tr>
                ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

const seconds = (s: number) => count(Math.round(s), "second", "seconds");
/** How many of each kind the server sends at most. */
const READY_MOST = 200;

/** A card with a dot per start on one axis, one line per kind. Nothing without starts. */
export function ReadyTimes({ ready, className }: { ready?: { workspace?: number[]; browser?: number[] }; className?: string }) {
  const lines = (["workspace", "browser"] as const).map((kind) => ({ kind, values: ready?.[kind] || [] })).filter((l) => l.values.length);
  const all = lines.flatMap((l) => l.values).sort((a, b) => a - b);
  if (!all.length) return null;
  const slowest = all.at(-1)!;
  const step = roundStep(slowest);
  const max = Math.max(step, Math.ceil(slowest / step) * step);
  const ticks = Array.from({ length: Math.round(max / step) + 1 }, (_, i) => i * step);
  const at = (value: number) => `${((value / max) * 100).toFixed(2)}%`;
  const faint = all.length > 80 ? 0.3 : all.length > 20 ? 0.55 : 1;
  // The same middle value the server calls the median.
  const typical = all[Math.floor(all.length / 2)]!;
  const labelled = lines.find((l) => l.values.includes(slowest))!.kind;
  const sentence = all.length === 1 ? `One start, ready in ${seconds(typical)}.` : `Each dot is one start. Half were ready within ${seconds(typical)}.`;
  const spoken = lines
    .map((l) => {
      const low = Math.round(Math.min(...l.values));
      const high = Math.round(Math.max(...l.values));
      return `${count(l.values.length, `${l.kind} start`, `${l.kind} starts`)} took ${low === high ? seconds(low) : `${num(low)} to ${seconds(high)}`}.`;
    })
    .join(" ");
  return (
    <section className={cn("grid min-w-0 content-start gap-5 rounded-lg border bg-card p-4 sm:p-5", className)}>
      <div>
        <h2 className="text-base font-semibold">Time until ready</h2>
        <p className="mt-1 text-sm text-muted-foreground">
          {sentence}
          {lines.some((l) => l.values.length >= READY_MOST) && ` Only the newest ${READY_MOST} of each kind are drawn.`}
        </p>
      </div>
      <div role="img" aria-label={`Seconds until each pod was ready. ${spoken}`} className="grid gap-1.5 pr-1.5">
        {lines.map((l) => (
          <div key={l.kind} className="flex items-center gap-3">
            <span className="w-20 shrink-0 text-sm">{KIND[l.kind].name}</span>
            <div className="relative h-7 flex-1">
              <span className="absolute inset-x-0 top-1/2 h-px bg-border" />
              {l.values.map((value, i) => (
                <span
                  key={i}
                  data-dot={l.kind}
                  title={seconds(value)}
                  className="absolute top-1/2 -mt-[5px] -ml-[5px] size-2.5 rounded-full"
                  style={{ left: at(value), background: KIND[l.kind].color, opacity: faint }}
                />
              ))}
              {l.kind === labelled && (
                <span
                  className={cn("absolute -top-2 text-2xs font-semibold whitespace-nowrap", slowest / max > 0.9 ? "-translate-x-full" : slowest / max > 0.1 && "-translate-x-1/2")}
                  style={{ left: at(slowest) }}
                >
                  {num(Math.round(slowest))} s
                </span>
              )}
            </div>
          </div>
        ))}
        <div className="flex gap-3 text-2xs text-muted-foreground">
          <span className="w-20 shrink-0" />
          <div className="relative h-4 flex-1">
            {ticks.map((t, i) => (
              <span key={t} className={cn("absolute whitespace-nowrap", i === ticks.length - 1 ? "-translate-x-full" : i > 0 && "-translate-x-1/2")} style={{ left: at(t) }}>
                {num(t)} s
              </span>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}
