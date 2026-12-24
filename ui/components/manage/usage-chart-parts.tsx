"use client";

// The pieces every bar chart in Settings is drawn from: the grid with its values, one
// stacked bar, the labels under the bars, a small trend for a table row, and the
// switch between a few choices.

import { cn } from "@/lib/utils";
import { stackHeights } from "./usage-scale";

/** Hairlines at round values, with the bars on top. `height` includes the room above
 *  the top line. */
export function Plot({ ticks, room, height, format, children }: { ticks: number[]; room: number; height: number; format: (value: number) => string; children: React.ReactNode }) {
  const top = ticks.at(-1) || 1;
  // Two lines that would read the same say it once.
  const lines = ticks.map((t) => ({ value: t, text: format(t) })).filter((t, i, all) => i === 0 || t.text !== all[i - 1]!.text);
  return (
    <div className="relative ml-11" style={{ height }}>
      <div aria-hidden>
        {lines.map((t) => (
          <div key={t.value} className="absolute inset-x-0 h-px bg-border" style={{ bottom: Math.round((t.value / top) * room) }}>
            <span className="absolute -top-2 right-full mr-2.5 text-xs leading-4 whitespace-nowrap text-muted-foreground tabular-nums">{t.text}</span>
          </div>
        ))}
      </div>
      {children}
    </div>
  );
}

/** One bar: its parts from the bottom up, rounded at the top, or a faint stub when
 *  nothing was used. */
export function Bar({ values, colors, top, room, faded = false }: { values: number[]; colors: string[]; top: number; room: number; faded?: boolean }) {
  const parts = stackHeights(values, top, room);
  return (
    <span className={cn("flex w-[68%] max-w-6 flex-col-reverse gap-0.5 transition-opacity motion-reduce:transition-none", faded && "opacity-35")}>
      {parts.length ? (
        parts.map((p, k) => <span key={p.index} data-part className={cn("block", k === parts.length - 1 && "rounded-t-[4px]")} style={{ height: p.height, background: colors[p.index] }} />)
      ) : (
        <span data-stub className="block h-0.5 rounded-[1px] bg-line-strong" />
      )}
    </span>
  );
}

/** Where the middle of one bar is, kept `inset` pixels from the edges so its label stays
 *  inside the card. */
export const middle = (index: number, n: number, inset: number) => `clamp(${inset}px, ${(((index + 0.5) / n) * 100).toFixed(3)}%, calc(100% - ${inset}px))`;

/** The labels under the bars: every `every`-th, ending on the latest, or from the first
 *  for the hours of a day. A phone shows every second one. */
export function BarLabels({ labels, every, active, fromStart = false }: { labels: string[]; every: number; active?: number | null; fromStart?: boolean }) {
  const n = labels.length;
  const shown = labels.map((label, i) => ({ label, i, nth: fromStart ? i / every : (n - 1 - i) / every })).filter((l) => Number.isInteger(l.nth));
  return (
    <div aria-hidden className="relative ml-11 h-4 text-xs leading-4 text-muted-foreground">
      {shown.map((l) => (
        <span
          key={l.i}
          className={cn("absolute top-0 -translate-x-1/2 whitespace-nowrap", l.i === active && "text-foreground", shown.length > 5 && l.nth % 2 === 1 && "max-sm:hidden")}
          style={{ left: middle(l.i, n, 18) }}
        >
          {l.label}
        </span>
      ))}
    </div>
  );
}

/** A small run of bars for one row of a table. The row's figures say the same in words. */
export function Trend({ values, color = "var(--chart-1)" }: { values?: number[]; color?: string }) {
  if (!values?.length) return null;
  const max = Math.max(1, ...values.map((v) => Number(v) || 0));
  return (
    <span aria-hidden data-trend className={cn("flex h-[22px] w-[120px] items-end", values.length <= 60 && "gap-px")}>
      {values.map((v, i) => (
        <span key={i} className={cn("min-w-0 flex-1", v > 0 && "rounded-t-[1px]")} style={{ height: v > 0 ? Math.max(3, Math.round((22 * v) / max)) : 1, background: v > 0 ? color : "var(--line-strong)" }} />
      ))}
    </span>
  );
}

/** A few choices side by side, one of them on, such as the period. */
export function Segmented<T extends string | number>({ label, options, value, onChange, className }: { label: string; options: readonly (readonly [T, string])[]; value: T | null; onChange: (value: T) => void; className?: string }) {
  return (
    <div role="group" aria-label={label} className={cn("inline-flex max-w-full gap-0.5 rounded-lg bg-secondary p-[3px]", className)}>
      {options.map(([id, name]) => (
        <button
          key={String(id)}
          type="button"
          aria-pressed={id === value}
          onClick={() => onChange(id)}
          className={cn(
            "h-[30px] rounded-md px-2.5 text-md whitespace-nowrap text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring sm:px-3",
            id === value && "bg-card text-foreground shadow-xs dark:bg-control",
          )}
        >
          {name}
        </button>
      ))}
    </div>
  );
}
