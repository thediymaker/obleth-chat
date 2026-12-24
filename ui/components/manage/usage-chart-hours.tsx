"use client";

// "When you use Chat": requests by weekday and hour in the person's own time zone, as
// a grid of tiles from quiet to busy.

import { count, num } from "@/lib/format";
import { Note, Section } from "./kit";
import { WEEKDAYS } from "./usage-chart";
import { during, heatLevel, periodName } from "./usage-scale";

/** One hour of a weekday: ISO weekday 1 to 7, hour 0 to 23, requests. */
export type HourCount = [number, number, number];

const HOURS = Array.from({ length: 24 }, (_, h) => h);
/** "5 AM", or "05" where the clock runs to 24. */
const hourName = (h: number) => new Date(2024, 0, 1, h).toLocaleTimeString(undefined, { hour: "numeric" });
const weekday = (d: number) => new Date(Date.UTC(2024, 0, d)).toLocaleDateString(undefined, { weekday: "long", timeZone: "UTC" });

const OWN_ZONE = "in your own time zone";

/** The grid in one sentence. */
export function hoursSentence(hours: HourCount[], where = OWN_ZONE) {
  const total = hours.reduce((n, [, , r]) => n + r, 0);
  const [day, hour, most] = hours.reduce((a, b) => (b[2] > a[2] ? b : a));
  return `Requests by weekday and hour, ${where}: ${num(total)} in all. Busiest is ${weekday(day)} at ${hourName(hour)}, with ${count(most, "request")}.`;
}

export function UsageHours({ hours, days, zone }: { hours?: HourCount[] | null; days: number; zone?: string }) {
  // Said only when the server did not know the browser's time zone, or the browser is on UTC.
  const where = zone === "UTC" ? "in UTC" : OWN_ZONE;
  const used = (hours ?? []).filter(([, , n]) => n > 0);
  const by = new Map(used.map(([d, h, n]) => [`${d}-${h}`, n]));
  const max = Math.max(0, ...used.map(([, , n]) => n));
  const names = WEEKDAYS();
  return (
    <Section
      title="When you use Chat"
      description={`Requests by hour ${days === 1 ? "today" : `over ${periodName(days)}`}, ${where}.`}
      actions={
        used.length > 0 && (
          <span aria-hidden className="flex items-center gap-1 text-xs text-muted-foreground">
            <span className="mr-1">Fewer</span>
            {[0, 1, 2, 3, 4, 5].map((level) => (
              <i key={level} className="size-3.5 rounded-[3px]" style={{ background: `var(--heat-${level})` }} />
            ))}
            <span className="ml-1">More</span>
          </span>
        )
      }
    >
      {used.length ? (
        <div role="img" aria-label={hoursSentence(used, where)} className="grid grid-cols-[32px_repeat(24,minmax(0,1fr))] items-center gap-[3px] text-xs text-muted-foreground">
          {names.map((name, d) => [
            <span key={name}>{name}</span>,
            ...HOURS.map((h) => {
              const n = by.get(`${d + 1}-${h}`) ?? 0;
              const level = heatLevel(n, max);
              return <span key={`${name}-${h}`} data-level={level} title={`${name} ${hourName(h)}: ${count(n, "request")}`} className="h-5 rounded-[4px]" style={{ background: `var(--heat-${level})` }} />;
            }),
          ])}
          <span />
          {HOURS.map((h) => (
            <span key={h} className="whitespace-nowrap">
              {h % 6 === 0 && hourName(h)}
            </span>
          ))}
        </div>
      ) : (
        <Note>No requests {during(days)}.</Note>
      )}
    </Section>
  );
}
