// Which color each name has in the usage charts. A color follows the name, not its
// rank: it stays the same when the period or a filter changes, for as long as the page
// is open. There are five; everything folded together is always the gray one.

import type { Split } from "@/lib/queries";

export type { Split };
export interface UsageSeries {
  key: string;
  /** The name as the server gave it. */
  id: string | null;
  label: string;
  color: string;
  other: boolean;
  split: Split;
}

export const OTHER_COLOR = "var(--chart-other)";
export const BAD_COLOR = "var(--chart-bad)";
const SLOTS = 5;
export const slotColor = (slot: number | undefined) => (slot === undefined ? OTHER_COLOR : `var(--chart-${slot + 1})`);

/** Remembers the color of every name it has seen. */
export class ColorSlots {
  private held = new Map<string, number>();

  /** The slot (0 to 4) of each of these names, shown together. A name keeps the slot it
   *  had. Two names that once had the same one cannot both keep it: the one seen first
   *  does, and the other moves to a free slot. */
  assign(names: string[]): Map<string, number> {
    const shown = new Set(names);
    const out = new Map<string, number>();
    const taken = new Set<number>();
    const homeless: string[] = [];
    for (const [name, slot] of this.held) {
      if (!shown.has(name)) continue;
      if (taken.has(slot)) homeless.push(name);
      else {
        taken.add(slot);
        out.set(name, slot);
      }
    }
    for (const name of shown) if (!this.held.has(name)) homeless.push(name);
    for (const name of homeless) {
      const free = Array.from({ length: SLOTS }, (_, i) => i).filter((i) => !taken.has(i));
      if (!free.length) break;
      // One nobody has had comes first, so a name out of sight can come back to its own.
      const had = new Set(this.held.values());
      const slot = free.find((i) => !had.has(i)) ?? free[0]!;
      taken.add(slot);
      this.held.set(name, slot);
      out.set(name, slot);
    }
    return out;
  }
}

/** What the server sent, as series in the fixed order of the colors, the folded rest
 *  last. `label` names one, and `noun` is what the rest are: "Other, 6 models". */
export function seriesOf(splits: Split[] | null | undefined, slots: ColorSlots, label: (name: string | null) => string, noun: [string, string]): UsageSeries[] {
  const seen = new Map<string, number>();
  const list = (splits ?? []).map((split) => {
    const other = split.name === null && split.other != null;
    const name = other ? "other:" : split.name === null ? "none:" : `name:${split.name}`;
    // Two people can have the same name, and are still two people.
    const n = (seen.get(name) ?? 0) + 1;
    seen.set(name, n);
    return { split, other, key: n > 1 ? `${name}#${n}` : name };
  });
  const colors = slots.assign(list.filter((s) => !s.other).map((s) => s.key));
  const place = (s: { key: string; other: boolean }) => (s.other ? SLOTS + 1 : (colors.get(s.key) ?? SLOTS));
  return list
    .sort((a, b) => place(a) - place(b))
    .map(({ split, other, key }) => ({
      key,
      other,
      split,
      id: split.name,
      color: other ? OTHER_COLOR : slotColor(colors.get(key)),
      label: other ? `Other, ${split.other} ${split.other === 1 ? noun[0] : noun[1]}` : label(split.name),
    }));
}

/** The color a name has in the chart, gray when it is folded into the rest. */
export const colorOf = (series: UsageSeries[], name: string | null) => series.find((s) => !s.other && s.id === name)?.color ?? OTHER_COLOR;
