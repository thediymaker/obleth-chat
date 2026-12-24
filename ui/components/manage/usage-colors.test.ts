import { ColorSlots, colorOf, seriesOf } from "./usage-colors";

const model: [string, string] = ["model", "models"];
const name = (n: string | null) => n ?? "Earlier chats";

test("a name keeps its color when the period or a filter changes who is shown", () => {
  const slots = new ColorSlots();
  expect([...slots.assign(["a", "b", "c", "d", "e"]).values()]).toEqual([0, 1, 2, 3, 4]);
  // Another order, and only some of them.
  expect(Object.fromEntries(slots.assign(["e", "b"]))).toEqual({ b: 1, e: 4 });
  // New names take the places of those out of sight, never of one that is shown.
  const next = slots.assign(["f", "c", "a", "g", "b"]);
  expect(Object.fromEntries(next)).toEqual({ a: 0, b: 1, c: 2, f: 3, g: 4 });
  // And the ones that were away come back to their own.
  expect(Object.fromEntries(slots.assign(["e", "d", "c", "b", "a"]))).toEqual({ a: 0, b: 1, c: 2, d: 3, e: 4 });
});

test("two names that had one color are told apart when they are shown together", () => {
  const slots = new ColorSlots();
  slots.assign(["a", "b", "c", "d", "e"]);
  slots.assign(["f", "g"]);
  const both = slots.assign(["f", "a", "b"]);
  expect(both.get("a")).toBe(0);
  expect(new Set(both.values()).size).toBe(3);
  // Asking again changes nothing.
  expect(slots.assign(["f", "a", "b"])).toEqual(both);
  // There are only five colors, so a sixth name has none.
  expect(slots.assign(["a", "b", "c", "d", "e", "f"]).size).toBe(5);
});

test("series come in the order of the colors, with the folded rest last and gray", () => {
  const slots = new ColorSlots();
  seriesOf([{ name: "a" }, { name: "b" }], slots, name, model);
  const list = seriesOf([{ name: null, other: 6 }, { name: "b" }, { name: null }, { name: "a" }], slots, name, model);
  expect(list.map((s) => [s.label, s.color])).toEqual([
    ["a", "var(--chart-1)"],
    ["b", "var(--chart-2)"],
    ["Earlier chats", "var(--chart-3)"],
    ["Other, 6 models", "var(--chart-other)"],
  ]);
  expect(colorOf(list, "b")).toBe("var(--chart-2)");
  expect(colorOf(list, "z")).toBe("var(--chart-other)");
  expect(seriesOf([{ name: null, other: 1 }], slots, name, model)[0]!.label).toBe("Other, 1 model");
  expect(seriesOf(undefined, slots, name, model)).toEqual([]);
});

test("two people with the same name are two series", () => {
  const list = seriesOf([{ name: "Sam" }, { name: "Sam" }], new ColorSlots(), name, ["person", "people"]);
  expect(new Set(list.map((s) => s.key)).size).toBe(2);
  expect(new Set(list.map((s) => s.color)).size).toBe(2);
});
