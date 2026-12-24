// The arithmetic behind the bars: round tick values, how tall each part of a stacked
// bar is, how strong a tile is, and the days or hours a period is made of.

/** The pixels kept free above the top line, for the label on the highest bar. */
export const HEADROOM = 20;
/** The gap between two parts of one bar, in pixels; also the least a part is drawn. */
const GAP = 2;

/** Round values from 0 to at or above `max`, about three steps apart; only 0 when there
 *  is nothing. `whole` keeps to whole numbers, for counts. */
export function niceTicks(max: number, whole = true): number[] {
  if (!(max > 0)) return [0];
  const raw = max / 3;
  const power = 10 ** Math.floor(Math.log10(raw));
  const fits = (k: number) => k * power >= raw * (1 - 1e-9) && (!whole || Number.isInteger(k * power));
  const step = whole && raw <= 1 ? 1 : ([1, 2, 2.5, 5, 10].find(fits) ?? 10) * power;
  const steps = Math.max(1, Math.ceil(max / step - 1e-9));
  return Array.from({ length: steps + 1 }, (_, i) => Number((i * step).toPrecision(12)));
}

/** The parts of one bar that hold something, from the bottom up, with their heights in
 *  pixels. A part under another gives up the gap between them, so the bar's height still
 *  reads as its total. */
export function stackHeights(values: number[], top: number, room: number): { index: number; height: number }[] {
  const present = values.map((value, index) => ({ value, index })).filter((v) => v.value > 0);
  return present.map(({ value, index }, k) => {
    const height = top > 0 ? Math.round((value / top) * room) : 0;
    return { index, height: Math.max(GAP, k < present.length - 1 ? height - GAP : height) };
  });
}

/** How strong a tile is, from 0 (nothing) to 5 (the most). Follows the square root, so a
 *  quiet day still differs from an empty one beside a very busy one. */
export function heatLevel(value: number, max: number): number {
  if (!(value > 0) || !(max > 0)) return 0;
  return Math.min(5, Math.max(1, Math.ceil(5 * Math.sqrt(value / max))));
}
/** A tile's color and the text color that reads on it. */
export const heatStyle = (level: number) => ({
  background: `var(--heat-${level})`,
  color: `var(--heat-ink-${level <= 2 ? "low" : level === 3 ? "mid" : "high"})`,
});

/** One day, or one hour of a single day. */
export interface Moment {
  /** "2026-12-22", or "2026-12-22T13" for an hour: how the server names it. */
  key: string;
  /** "Dec 22", or "13:00". */
  label: string;
  /** "Tuesday, Dec 22", or "13:00 UTC". */
  long: string;
  at: Date;
}
/** Every day of a period, or every hour when it is one day, all in UTC. */
export function moments(days: number, start?: string | null, today = new Date()): Moment[] {
  const hourly = days === 1;
  const given = start ? new Date(start) : null;
  const from = given && !Number.isNaN(given.getTime()) ? given.getTime() : Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate() - (days - 1));
  return Array.from({ length: hourly ? 24 : days }, (_, i) => {
    const at = new Date(from + i * (hourly ? 3_600_000 : 86_400_000));
    if (hourly) {
      const label = `${String(at.getUTCHours()).padStart(2, "0")}:00`;
      return { key: at.toISOString().slice(0, 13), label, long: `${label} UTC`, at };
    }
    const label = at.toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" });
    return { key: at.toISOString().slice(0, 10), label, long: `${at.toLocaleDateString(undefined, { weekday: "long", timeZone: "UTC" })}, ${label}`, at };
  });
}

/** The words for a period inside a sentence: "today", "the last 30 days". */
export const periodName = (days: number) => (days === 1 ? "today" : `the last ${days} days`);
/** When something happened in it: "today", "in the last 30 days". */
export const during = (days: number) => (days === 1 ? "today" : `in ${periodName(days)}`);
/** The period as a heading of its own. */
export const periodTitle = (days: number) => (days === 1 ? "Today" : `Last ${days} days`);
