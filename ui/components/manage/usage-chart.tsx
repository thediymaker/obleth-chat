"use client";

// The usage chart of Your usage and Usage & limits: figures across the top that choose
// what is shown, a bar (or a tile) for every day, and beside it a list that is the
// legend and the breakdown at once. The list covers the whole period until a day is
// pointed at, tapped or reached with the arrow keys; the days are one tab stop.

import { useRef, useState } from "react";
import { compact, count, num } from "@/lib/format";
import { cn } from "@/lib/utils";
import { DataTable, Note } from "./kit";
import { Bar, BarLabels, Plot, Segmented, middle } from "./usage-chart-parts";
import { BAD_COLOR, type UsageSeries } from "./usage-colors";
import { HEADROOM, during, heatLevel, heatStyle, moments, niceTicks, periodName, periodTitle, type Moment } from "./usage-scale";

export type UsageMetric = "tokens" | "requests" | "people" | "failed";
export type UsageView = "bars" | "days";
export interface UsageTile {
  id: UsageMetric;
  label: string;
  value: React.ReactNode;
  note?: React.ReactNode;
}
export interface TokenFlow {
  promptTokens?: number[];
  completionTokens?: number[];
}
/** How many people used Chat, and which of them, for the People figure. */
export interface UsagePeople {
  counts: number[];
  total: number;
  series: UsageSeries[];
}

const VIEWS = [
  ["bars", "Bars"],
  ["days", "Days"],
] as const;
const PLOT = 280;
const ROOM = PLOT - HEADROOM;
const FIELD = { tokens: "tokens", requests: "requests", failed: "errors" } as const;

const amount = (series: UsageSeries, metric: UsageMetric, i: number) => (metric === "people" ? 0 : Math.max(0, Number(series.split[FIELD[metric]]?.[i]) || 0));
const sum = (list: number[]) => list.reduce((a, b) => a + b, 0);
/** "27%", "<1%", or nothing when there is no whole to take a share of. */
const part = (value: number, whole: number) => (!whole ? "" : value > 0 && value / whole < 0.01 ? "<1%" : `${Math.round((100 * value) / whole)}%`);
const tick = (metric: UsageMetric) => (v: number) => (metric === "tokens" ? compact(v).replace(".0", "") : num(v));

/** A figure with its unit: "1.2M tokens", "1 request", "3 failed". */
const said = (metric: UsageMetric, n: number) =>
  metric === "tokens" ? `${compact(n)} ${n === 1 ? "token" : "tokens"}` : metric === "requests" ? count(n, "request") : metric === "people" ? count(n, "person", "people") : `${num(n)} failed`;

interface Row {
  key: string;
  label: string;
  color: string;
  value: string;
  share: string;
  width: number;
  none: boolean;
}

/** The figures over the chart; pressing one shows it. */
function StatTiles({ tiles, metric, onMetric }: { tiles: UsageTile[]; metric: UsageMetric; onMetric: (m: UsageMetric) => void }) {
  return (
    <div role="group" aria-label="What the chart shows" className={cn("grid grid-cols-2 gap-px border-b bg-border", tiles.length === 3 ? "sm:grid-cols-3" : "lg:grid-cols-4")}>
      {tiles.map((t) => (
        <button
          key={t.id}
          type="button"
          aria-pressed={t.id === metric}
          onClick={() => onMetric(t.id)}
          className={cn(
            "flex min-w-0 flex-col items-start gap-1.5 bg-card px-4 py-4 text-left transition-colors hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring sm:px-5",
            tiles.length % 2 === 1 && "last:max-sm:col-span-2",
            t.id === metric && "bg-accent shadow-[inset_0_-2px_0_var(--foreground)]",
          )}
        >
          <span className="text-md text-muted-foreground">{t.label}</span>
          <strong className="text-[28px] leading-tight font-semibold tracking-[-0.02em] tabular-nums">{t.value}</strong>
          <span className="min-h-4 text-sm text-muted-foreground">{t.note}</span>
        </button>
      ))}
    </div>
  );
}

function Breakdown({ title, total, rows, swatches, empty, foot }: { title: string; total: string; rows: Row[]; swatches: boolean; empty: string; foot?: string }) {
  return (
    <div data-testid="usage-breakdown" className="flex min-w-0 flex-col gap-3.5">
      <div className="flex items-baseline justify-between gap-3 border-b pb-3">
        <span className="text-md text-muted-foreground">{title}</span>
        <strong className="text-lg font-semibold tabular-nums">{total}</strong>
      </div>
      {rows.length ? (
        <ul className="grid gap-3.5">
          {rows.map((r) => (
            <li key={r.key} className="grid gap-1.5">
              <span className={cn("flex items-center gap-2 text-md", r.none && "text-muted-foreground")}>
                {swatches && <i aria-hidden className="size-2.5 shrink-0 rounded-[3px]" style={{ background: r.color }} />}
                <span className="min-w-0 truncate" title={r.label}>
                  {r.label}
                </span>
                <span className="ml-auto shrink-0 font-medium tabular-nums">{r.value}</span>
                {r.share && <span className="w-9 shrink-0 text-right text-muted-foreground tabular-nums">{r.share}</span>}
              </span>
              <span aria-hidden className="block h-1 overflow-hidden rounded-[2px] bg-secondary">
                <span className="block h-full rounded-[2px]" style={{ width: `${r.width.toFixed(1)}%`, background: r.color }} />
              </span>
            </li>
          ))}
        </ul>
      ) : (
        <Note>{empty}</Note>
      )}
      {foot && rows.length > 0 && <Note>{foot}</Note>}
    </div>
  );
}

export function UsageChart({
  tiles,
  metric,
  onMetric,
  days,
  start,
  series,
  people,
  flow,
  most,
  view = "bars",
  onView,
  controls,
  note,
}: {
  tiles: UsageTile[];
  metric: UsageMetric;
  onMetric: (metric: UsageMetric) => void;
  /** 1 shows the hours of today. */
  days: number;
  /** The first day (or hour) of the period, as the server says it. */
  start?: string | null;
  series: UsageSeries[];
  people?: UsagePeople;
  /** Tokens read and written per day, for the table and a chosen day. */
  flow?: TokenFlow | null;
  /** The table's column for the largest series of a day: "Most used model". */
  most: string;
  view?: UsageView;
  /** Offers the days as tiles, for a period of whole weeks. */
  onView?: (view: UsageView) => void;
  /** What sits over the chart on the left; the table button then moves up beside it. */
  controls?: React.ReactNode;
  note?: React.ReactNode;
}) {
  const period = moments(days, start);
  const n = period.length;
  const hourly = days === 1;
  // A day that was pointed at in another period is not one of this one.
  const scope = `${days}:${period[0]?.key}`;
  const [hovered, setHovered] = useState<{ scope: string; i: number } | null>(null);
  const [picked, setPicked] = useState<{ scope: string; i: number } | null>(null);
  // The day that has the focus, which Escape lets go of without leaving it.
  const [focused, setFocused] = useState<{ scope: string; i: number } | null>(null);
  const [table, setTable] = useState(false);
  const pressedOn = useRef<number | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const within = (x: typeof hovered) => (x?.scope === scope ? x.i : null);
  const pickedAt = within(picked);
  const active = within(hovered) ?? pickedAt;

  const calendar = view === "days" && !!onView && days >= 28;
  const byPeople = metric === "people";
  const values = byPeople ? period.map((_, i) => [Math.max(0, Number(people?.counts[i]) || 0)]) : period.map((_, i) => series.map((s) => amount(s, metric, i)));
  const colors = byPeople ? ["var(--chart-1)"] : series.map((s) => (metric === "failed" ? BAD_COLOR : s.color));
  const totals = values.map(sum);
  const max = Math.max(0, ...totals);
  const peak = max > 0 ? totals.indexOf(max) : null;
  const whole = byPeople ? (people?.total ?? 0) : sum(totals);
  const ticks = niceTicks(max);
  const top = ticks.at(-1) || 1;
  const short = (v: number) => (metric === "tokens" ? compact(v) : num(v));

  /** The list for the whole period, or for one day. */
  const rowsAt = (i: number | null): Row[] => {
    if (byPeople) {
      const list = (people?.series ?? []).map((s) => ({ s, used: period.filter((_, k) => (i === null || k === i) && Number(s.split.requests?.[k]) > 0).length }));
      const longest = Math.max(1, ...list.map((r) => r.used));
      return list.map(({ s, used }) => ({
        key: s.key,
        label: s.label,
        color: colors[0]!,
        value: i === null ? count(used, hourly ? "hour" : "day") : used ? "Used Chat" : "No use",
        share: "",
        width: (100 * used) / longest,
        none: !used,
      }));
    }
    const list = series.map((s, k) => ({ s, k, v: i === null ? sum(values.map((v) => v[k]!)) : values[i]![k]! })).filter((r) => metric !== "failed" || r.v > 0);
    const total = sum(list.map((r) => r.v));
    const largest = Math.max(1, ...list.map((r) => r.v));
    return list.map(({ s, k, v }) => ({ key: s.key, label: s.label, color: colors[k]!, value: short(v), share: part(v, total), width: (100 * v) / largest, none: !v }));
  };
  const nothing = (i: number | null) => {
    // An older server counts the people but does not name them.
    if (byPeople && !people?.series.length && (i === null ? whole : totals[i]!) > 0) return "This server does not say who they are.";
    const when = i === null ? during(days) : `${hourly ? "at" : "on"} ${hourly ? period[i]!.long : period[i]!.label}`;
    return `${metric === "failed" ? "Nothing failed" : "Nothing used"} ${when}.`;
  };
  /** One day in words, for the live text. */
  const spoken = (i: number) => {
    const rows = rowsAt(i).filter((r) => !r.none);
    return `${period[i]!.long}: ${said(metric, totals[i]!)}.${rows.length ? ` ${rows.map((r) => (byPeople ? r.label : `${r.label} ${r.value}`)).join(", ")}.` : ""}`;
  };

  /** Of the chosen day, or of the whole period: the line stays, so nothing below it moves. */
  const flowed = (list?: number[]) => (active === null ? sum(list ?? []) : list?.[active]);

  const each = hourly ? "hour" : "day";
  const measure = tiles.find((t) => t.id === metric)?.label ?? "Use";
  const summary = `${measure} per ${each}, ${periodName(days)}: ${short(whole)} in all${peak === null ? "" : `, most ${hourly ? "at" : "on"} ${period[peak]!.label} with ${short(max)}`}`;

  const go = (to: number) => {
    const i = Math.min(n - 1, Math.max(0, to));
    box.current?.querySelectorAll<HTMLButtonElement>("button[data-moment]")[i]?.focus();
  };
  const onKeyDown = (e: React.KeyboardEvent) => {
    // From the day that has the focus: Escape lets go of a day without leaving it.
    const at = [...(box.current?.querySelectorAll("button[data-moment]") ?? [])].indexOf(document.activeElement as Element);
    const from = at >= 0 ? at : (pickedAt ?? n - 1);
    const steps: Record<string, number> = { ArrowLeft: from - 1, ArrowRight: from + 1, Home: 0, End: n - 1, ...(calendar && { ArrowUp: from - 7, ArrowDown: from + 7 }) };
    if (e.key === "Escape") setPicked(null);
    else if (e.key in steps) {
      e.preventDefault();
      // A week up or down from the edge stays on its day instead of jumping to the end.
      const to = steps[e.key]!;
      if ((e.key === "ArrowUp" || e.key === "ArrowDown") && (to < 0 || to >= n)) return;
      go(to);
    }
  };
  /** What every day's button does, as a bar and as a tile. */
  const button = (i: number) => ({
    type: "button" as const,
    "data-moment": period[i]!.key,
    "aria-label": `${period[i]!.long}: ${said(metric, totals[i]!)}`,
    tabIndex: i === (within(focused) ?? n - 1) ? 0 : -1,
    onPointerEnter: (e: React.PointerEvent) => {
      if (e.pointerType !== "touch") setHovered({ scope, i });
    },
    onPointerDown: () => {
      pressedOn.current = pickedAt;
    },
    onFocus: () => {
      setPicked({ scope, i });
      setFocused({ scope, i });
    },
    // A second press on the same day lets go of it again.
    onClick: () => {
      setPicked(pressedOn.current === i ? null : { scope, i });
      pressedOn.current = null;
    },
  });
  const group = {
    ref: box,
    role: "group",
    "aria-label": summary,
    onKeyDown,
    onPointerLeave: () => setHovered(null),
    onBlur: (e: React.FocusEvent) => {
      if (e.currentTarget.contains(e.relatedTarget)) return;
      setPicked(null);
      setFocused(null);
    },
  };

  const tableButton = (
    <button
      type="button"
      aria-expanded={table}
      // Keeps the focus on a chosen day until the click: letting go of it first can move
      // the button from under the pointer.
      onMouseDown={(e) => e.preventDefault()}
      onClick={(e) => {
        // The day goes away with the chart, so it is let go of here.
        e.currentTarget.focus();
        setPicked(null);
        setFocused(null);
        setHovered(null);
        setTable((v) => !v);
      }}
      className="inline-flex h-[30px] shrink-0 items-center rounded-lg border border-line-strong px-2.5 text-sm hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring"
    >
      {table ? "Show as a chart" : "Show as a table"}
    </button>
  );
  const views = onView && days >= 28 && !table && <Segmented label="How the days are drawn" options={VIEWS} value={calendar ? "days" : "bars"} onChange={onView} />;

  return (
    <section aria-label="Usage over time" className="min-w-0 overflow-hidden rounded-lg border bg-card">
      <StatTiles tiles={tiles} metric={metric} onMetric={onMetric} />
      <div className="grid gap-4 p-4 sm:p-5 [&>*]:min-w-0">
        {(controls || views) && (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-3">
              {controls}
              {views}
            </div>
            {controls && tableButton}
          </div>
        )}
        {table ? (
          <MomentsTable flow={flow} period={period} hourly={hourly} series={series} people={people} most={most} empty={nothing(null)} />
        ) : (
          <div className="grid gap-7 lg:grid-cols-[minmax(0,2fr)_minmax(270px,1fr)] [&>*]:min-w-0">
            {calendar ? (
              <div {...group}>
                <Calendar period={period} totals={totals} max={max} failed={metric === "failed"} active={active} text={short} button={button} />
              </div>
            ) : (
              <div className="grid content-start gap-2">
                <Plot ticks={ticks} room={ROOM} height={PLOT} format={tick(metric)}>
                  <div {...group} className="absolute inset-0 flex">
                    {values.map((v, i) => (
                      <button
                        key={period[i]!.key}
                        {...button(i)}
                        className={cn("flex h-full min-w-0 flex-1 items-end justify-center rounded-t-md outline-none focus-visible:shadow-[inset_0_0_0_2px_var(--ring)]", i === active && "bg-accent")}
                      >
                        <Bar values={v} colors={colors} top={top} room={ROOM} faded={active !== null && active !== i} />
                      </button>
                    ))}
                  </div>
                  <PeakLabel index={active ?? peak} totals={totals} top={top} text={short} />
                </Plot>
                <BarLabels labels={period.map((p) => p.label)} every={hourly ? 6 : n <= 7 ? 1 : n <= 31 ? 7 : 14} fromStart={hourly} active={active} />
              </div>
            )}
            <Breakdown
              title={active === null ? periodTitle(days) : period[active]!.long}
              total={active === null ? said(metric, whole) : said(metric, totals[active]!)}
              rows={(active === null ? whole : totals[active]!) > 0 || (metric !== "failed" && whole > 0) ? rowsAt(active) : []}
              swatches={!byPeople}
              empty={nothing(active)}
              foot={metric === "tokens" && flow ? `${compact(flowed(flow.promptTokens))} read, ${compact(flowed(flow.completionTokens))} written` : ""}
            />
          </div>
        )}
        <p role="status" className="sr-only">
          {!table && pickedAt !== null && spoken(pickedAt)}
        </p>
        {(note || !controls) && (
          <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line-soft pt-3">
            <p className="min-w-0 flex-1 basis-64 text-sm text-muted-foreground">{note}</p>
            {!controls && tableButton}
          </div>
        )}
      </div>
    </section>
  );
}

/** The figure over the highest bar, or over the one that is pointed at. */
function PeakLabel({ index, totals, top, text }: { index: number | null; totals: number[]; top: number; text: (v: number) => string }) {
  const value = index === null ? 0 : totals[index]!;
  if (index === null || !value) return null;
  return (
    <span aria-hidden data-peak className="pointer-events-none absolute -translate-x-1/2 text-xs leading-[18px] font-semibold whitespace-nowrap tabular-nums" style={{ left: middle(index, totals.length, 16), bottom: Math.max(2, Math.round((value / top) * ROOM)) + 1 }}>
      {text(value)}
    </span>
  );
}

const mondayFirst = (at: Date) => (at.getUTCDay() + 6) % 7;
/** The seven weekdays from Monday, short. */
export const WEEKDAYS = () => Array.from({ length: 7 }, (_, i) => new Date(Date.UTC(2024, 0, 1 + i)).toLocaleDateString(undefined, { weekday: "short", timeZone: "UTC" }));

/** The days as a calendar of whole weeks, each tile as strong as its day was busy. */
function Calendar({ period, totals, max, failed, active, text, button }: { period: Moment[]; totals: number[]; max: number; failed: boolean; active: number | null; text: (v: number) => string; button: (i: number) => object }) {
  const blanks = period.length ? mondayFirst(period[0]!.at) : 0;
  // A quarter is thirteen weeks: its tiles are low, so they fit without a long scroll.
  const low = period.length > 42;
  return (
    <div className={cn("grid grid-cols-7", low ? "gap-1" : "gap-[5px]")}>
      {WEEKDAYS().map((d) => (
        <span key={d} aria-hidden className="text-xs text-muted-foreground">
          {d}
        </span>
      ))}
      {blanks > 0 && <span aria-hidden style={{ gridColumn: `span ${blanks}` }} />}
      {period.map((p, i) => {
        const value = totals[i]!;
        const level = failed ? 0 : heatLevel(value, max);
        const first = i === 0 || p.at.getUTCDate() === 1;
        return (
          <button
            key={p.key}
            {...button(i)}
            data-level={level}
            className={cn(
              "flex min-w-0 overflow-hidden rounded-md px-1 text-left leading-tight whitespace-nowrap outline-none focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring sm:px-1.5",
              low ? "h-[30px] flex-col justify-center text-2xs sm:h-6 sm:flex-row sm:items-center sm:justify-between sm:gap-1" : "h-[41px] flex-col justify-between py-1 text-xs",
              i === active && "ring-1 ring-foreground",
            )}
            style={{ ...heatStyle(level), ...(failed && value > 0 && i !== active && { boxShadow: `inset 0 0 0 1.5px ${BAD_COLOR}` }) }}
          >
            <span className={cn(!value && "text-muted-foreground")}>{first ? p.label : p.at.getUTCDate()}</span>
            {value > 0 && <strong className="font-semibold tabular-nums">{text(value)}</strong>}
          </button>
        );
      })}
    </div>
  );
}

/** Every day (or hour) something was used, newest first, with what the chart shows. */
function MomentsTable({ flow, period, hourly, series, people, most, empty }: { flow?: TokenFlow | null; period: Moment[]; hourly: boolean; series: UsageSeries[]; people?: UsagePeople; most: string; empty: string }) {
  const rows = period
    .map((p, i) => {
      const of = (metric: UsageMetric) => sum(series.map((s) => amount(s, metric, i)));
      const largest = series.filter((s) => !s.other).reduce<UsageSeries | null>((a, s) => (amount(s, "tokens", i) > (a ? amount(a, "tokens", i) : 0) ? s : a), null);
      return { p, read: Number(flow?.promptTokens?.[i]) || 0, written: Number(flow?.completionTokens?.[i]) || 0, tokens: of("tokens"), requests: of("requests"), failed: of("failed"), people: Number(people?.counts[i]) || 0, largest: largest?.label ?? (series.some((s) => s.other && amount(s, "tokens", i) > 0) ? "Other" : "—") };
    })
    .filter((r) => r.tokens || r.requests)
    .reverse();
  const right = "text-right tabular-nums";
  return (
    <div className="grid gap-2">
      <DataTable
        label={hourly ? "Use by hour" : "Use by day"}
        minWidth={flow ? "min-w-[680px]" : "min-w-[560px]"}
        empty={empty}
        columns={[hourly ? "Hour (UTC)" : "Day (UTC)", { head: "Tokens", className: right }, ...(flow ? [{ head: "Read", className: right }, { head: "Written", className: right }] : []), { head: "Requests", className: right }, ...(people ? [{ head: "People", className: right }] : []), { head: "Failed", className: right }, most]}
        rows={rows.map((r) => ({ key: r.p.key, cells: [r.p.label, num(r.tokens), ...(flow ? [num(r.read), num(r.written)] : []), num(r.requests), ...(people ? [num(r.people)] : []), num(r.failed), r.largest] }))}
      />
      {rows.length > 0 && rows.length < period.length && <Note>{hourly ? "Hours" : "Days"} with no use are left out.</Note>}
    </div>
  );
}
