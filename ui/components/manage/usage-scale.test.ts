import { heatLevel, moments, niceTicks, stackHeights } from "./usage-scale";

test("the values beside the grid are round and reach the highest bar", () => {
  expect(niceTicks(633_000)).toEqual([0, 250_000, 500_000, 750_000]);
  expect(niceTicks(9)).toEqual([0, 5, 10]);
  expect(niceTicks(7)).toEqual([0, 5, 10]);
  // Counts have no halves.
  expect(niceTicks(1)).toEqual([0, 1]);
  expect(niceTicks(3)).toEqual([0, 1, 2, 3]);
  expect(niceTicks(0.4, false)).toEqual([0, 0.2, 0.4]);
  expect(niceTicks(0)).toEqual([0]);
  for (const max of [2, 13, 27, 88, 101, 999, 12_345]) {
    const ticks = niceTicks(max);
    expect(ticks.at(-1)).toBeGreaterThanOrEqual(max);
    expect(ticks.every(Number.isInteger)).toBe(true);
    expect(ticks.length).toBeLessThanOrEqual(5);
  }
});

test("a bar is as tall as its total, gaps included, and leaves out what is empty", () => {
  const parts = stackHeights([50, 0, 30, 20], 100, 200);
  expect(parts).toEqual([
    { index: 0, height: 98 },
    { index: 2, height: 58 },
    { index: 3, height: 40 },
  ]);
  expect(parts.reduce((n, p) => n + p.height, 0) + 2 * (parts.length - 1)).toBe(200);
  // Something small still shows.
  expect(stackHeights([1], 1_000_000, 200)).toEqual([{ index: 0, height: 2 }]);
  expect(stackHeights([0, 0], 10, 200)).toEqual([]);
});

test("tiles go from nothing to the most", () => {
  expect(heatLevel(0, 10)).toBe(0);
  expect(heatLevel(10, 10)).toBe(5);
  expect(heatLevel(1, 1_000_000)).toBe(1);
  expect(heatLevel(3, 0)).toBe(0);
});

test("a period is every day from its start, and one day is its hours, in UTC", () => {
  const days = moments(7, "2026-10-27T00:00:00Z");
  expect(days).toHaveLength(7);
  expect(days[6]!.key).toBe("2026-11-02");
  expect(days[6]!.long).toContain("Monday");
  const hours = moments(1, "2026-11-02T00:00:00Z");
  expect(hours).toHaveLength(24);
  expect(hours[13]).toMatchObject({ key: "2026-11-02T13", label: "13:00", long: "13:00 UTC" });
  // Without a start it ends today.
  expect(moments(30, undefined, new Date("2026-11-03T12:00:00Z")).at(-1)!.key).toBe("2026-11-03");
});
