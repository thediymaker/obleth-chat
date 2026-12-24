"use client";

// Bars over time for Insights and Workspaces, drawn with plain elements in the look of
// the usage chart: thin bars, small gaps, round values. Pointing at a bar, or moving
// along them with the arrow keys, says everything about its day (or hour), and the
// wrapper carries a one-line summary for screen readers.

import { useState } from "react";
import type { Series } from "./chart-legend";
import { Bar, BarLabels, Plot } from "./usage-chart-parts";
import { niceTicks } from "./usage-scale";
import { cn } from "@/lib/utils";

/** What the labels under the bars take of the height. */
const LABELS = 24;
/** Room for the top line's own label. */
const ABOVE = 8;

export function TimeBars<T extends { label: string }>({
  data,
  series,
  label,
  tip,
  format = (v) => String(Math.round(v)),
  limit,
  height = 190,
  every,
}: {
  data: T[];
  series: Series[];
  /** What the chart shows, in one sentence. */
  label: string;
  /** The tooltip text of one bar. */
  tip: (point: T) => React.ReactNode;
  format?: (value: number) => string;
  /** A dashed line across, such as the slots. */
  limit?: { value: number; color?: string };
  height?: number;
  /** Show every nth label, ending on the latest. */
  every?: number;
}) {
  const [at, setAt] = useState<number | null>(null);
  const n = data.length;
  const values = data.map((d) => series.map((s) => Math.max(0, Number((d as Record<string, unknown>)[s.key]) || 0)));
  const most = Math.max(limit?.value ?? 0, ...values.map((v) => v.reduce((a, b) => a + b, 0)));
  const ticks = niceTicks(
    most,
    values.every((v) => v.every(Number.isInteger)),
  );
  const top = ticks.at(-1) || 1;
  const plot = height - LABELS;
  const room = plot - ABOVE;
  const point = at === null ? undefined : data[at];
  const move = (key: string) => {
    const from = at ?? n;
    const to = key === "ArrowLeft" ? from - 1 : key === "ArrowRight" ? from + 1 : key === "Home" ? 0 : key === "End" ? n - 1 : null;
    if (to === null || !n) return false;
    setAt(Math.min(n - 1, Math.max(0, to)));
    return true;
  };
  return (
    <div className="w-full min-w-0">
      <div
        role="img"
        aria-label={label}
        tabIndex={n ? 0 : undefined}
        className="grid gap-2 rounded-md focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-ring"
        style={{ height }}
        onKeyDown={(e) => {
          if (e.key === "Escape") setAt(null);
          else if (move(e.key)) e.preventDefault();
        }}
        onBlur={() => setAt(null)}
        onPointerLeave={(e) => e.pointerType !== "touch" && setAt(null)}
      >
        <Plot ticks={ticks} room={room} height={plot} format={format}>
          <div className="absolute inset-0 flex">
            {values.map((v, i) => (
              <div key={i} data-bar className={cn("flex h-full min-w-0 flex-1 items-end justify-center rounded-t-md", i === at && "bg-accent")} onPointerEnter={() => setAt(i)}>
                <Bar values={v} colors={series.map((s) => s.color)} top={top} room={room} faded={at !== null && at !== i} />
              </div>
            ))}
          </div>
          {limit && <div data-limit className="pointer-events-none absolute inset-x-0 border-t border-dashed" style={{ bottom: Math.round((limit.value / top) * room), borderColor: limit.color ?? "var(--destructive)" }} />}
          {point && at !== null && (
            <div
              className="pointer-events-none absolute top-0 z-10 w-max max-w-[min(16rem,48%)] rounded-md border bg-popover px-2.5 py-1.5 text-xs text-popover-foreground shadow-md"
              style={at >= n / 2 ? { right: `calc(${(100 * (n - at)) / n}% + 6px)` } : { left: `calc(${(100 * (at + 1)) / n}% + 6px)` }}
            >
              {tip(point)}
            </div>
          )}
        </Plot>
        <BarLabels labels={data.map((d) => d.label)} every={every ?? Math.max(1, Math.ceil(n / 6))} active={at} />
      </div>
      <p role="status" className="sr-only">
        {point && tip(point)}
      </p>
    </div>
  );
}
