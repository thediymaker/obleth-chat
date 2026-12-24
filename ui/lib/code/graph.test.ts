import { expect, test } from "vitest";
import { graphRows, graphWidth } from "./graph";

const c = (sha: string, ...parents: string[]) => ({ sha, parents });

test("a straight history stays in one lane", () => {
  const rows = graphRows([c("c", "b"), c("b", "a"), c("a")]);
  expect(rows.map((r) => r.lane)).toEqual([0, 0, 0]);
  expect(rows[0]).toMatchObject({ from: [], to: [0], through: [] });
  expect(rows[1]).toMatchObject({ from: [0], to: [0] });
  expect(rows[2]).toMatchObject({ from: [0], to: [] });
  expect(graphWidth(rows)).toBe(1);
});

test("a merge opens a second lane that closes where the two lines started", () => {
  // m combines x (the project's side) and y (the other side); both grew from a.
  const rows = graphRows([c("m", "x", "y"), c("x", "a"), c("y", "a"), c("a")]);
  expect(rows[0]).toMatchObject({ lane: 0, to: [0, 1], width: 2 });
  // x sits in lane 0 while lane 1 passes by, waiting for y.
  expect(rows[1]).toMatchObject({ lane: 0, from: [0], to: [0], through: [1] });
  // y sits in lane 1 and joins the lane already waiting for a.
  expect(rows[2]).toMatchObject({ lane: 1, from: [1], to: [0], through: [0] });
  // a takes both lines in.
  expect(rows[3]).toMatchObject({ lane: 0, from: [0], to: [] });
  expect(graphWidth(rows)).toBe(2);
});

test("lanes are reused once they close", () => {
  const rows = graphRows([c("m2", "m1", "q"), c("q", "m1"), c("m1", "p", "o"), c("o", "p"), c("p")]);
  expect(rows.map((r) => r.lane)).toEqual([0, 1, 0, 1, 0]);
  expect(graphWidth(rows)).toBe(2);
});

test("a history cut off at the end still draws the line going on", () => {
  const rows = graphRows([c("c", "b"), c("b", "gone")]);
  expect(rows[1]).toMatchObject({ lane: 0, from: [0], to: [0] });
  expect(graphRows([])).toEqual([]);
});

test("the leftmost line runs straight on; a branch to its right bends into it where they met", () => {
  // y, on the right, is listed before x: both grew from a.
  const rows = graphRows([c("m", "x", "y"), c("y", "a"), c("x", "a"), c("a")]);
  expect(rows[1]).toMatchObject({ lane: 1, from: [1], to: [1], through: [0] });
  // x keeps lane 0 although lane 1 waits for a already.
  expect(rows[2]).toMatchObject({ lane: 0, from: [0], to: [0], through: [1] });
  expect(rows[3]).toMatchObject({ lane: 0, from: [0, 1], to: [] });
  expect(graphWidth(rows)).toBe(2);
});
