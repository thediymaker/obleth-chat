// The commit graph of a project's history: which lane each commit sits in and which
// lines cross its row, from the commits newest first with their parents (the order
// `git log --topo-order` gives). Each row is drawn on its own, so a long history
// stays a plain list.

export interface GraphCommit {
  sha: string;
  parents?: string[];
}

export interface GraphRow {
  /** The lane the commit's dot sits in. */
  lane: number;
  /** Lanes that pass this row from top to bottom without touching the commit. */
  through: number[];
  /** Lanes that arrive at the dot from the row above: the commit's children. */
  from: number[];
  /** Lanes that leave the dot for the row below: the commit's parents. */
  to: number[];
  /** How many lanes the row is wide. */
  width: number;
}

/**
 * Lanes for `commits`, newest first. A lane is a column that waits for one commit:
 * a commit takes the leftmost lane waiting for it (or a new one, for a tip), hands
 * it to its first parent, and opens a lane for each further parent that no lane
 * waits for yet. Lanes keep their column while they live, so lines stay straight;
 * where two lines meet, the one on the right bends into the one on the left, so the
 * project's own line runs down the first column.
 */
export function graphRows(commits: GraphCommit[]): GraphRow[] {
  const known = new Set(commits.map((c) => c.sha));
  // What each lane waits for; null is a free column.
  const lanes: (string | null)[] = [];
  const free = () => {
    const i = lanes.indexOf(null);
    if (i >= 0) return i;
    lanes.push(null);
    return lanes.length - 1;
  };
  return commits.map((commit) => {
    const from: number[] = [];
    lanes.forEach((waiting, i) => {
      if (waiting === commit.sha) from.push(i);
    });
    const lane = from.length ? from[0]! : free();
    // Every lane that waited for this commit ends here; the first carries on.
    for (const i of from) lanes[i] = null;
    const through: number[] = [];
    lanes.forEach((waiting, i) => {
      if (waiting !== null) through.push(i);
    });
    const to: number[] = [];
    // A parent outside the list (the history was cut off) still gets its line.
    const parents = commit.parents ?? [];
    parents.forEach((parent, n) => {
      const waiting = lanes.indexOf(parent);
      // A lane already waits for this parent: join it, unless this commit's own
      // line is the one further left, which then runs on and takes the other in
      // at the parent.
      if (waiting >= 0 && !(n === 0 && waiting > lane)) {
        to.push(waiting);
        return;
      }
      const at = n === 0 ? lane : free();
      lanes[at] = parent;
      to.push(at);
    });
    // Lanes waiting for commits beyond the end of the list stop with it.
    const row: GraphRow = { lane, through, from, to, width: 0 };
    row.width = Math.max(lane, ...through, ...from, ...to) + 1;
    lanes.forEach((waiting, i) => {
      if (waiting !== null && !known.has(waiting) && !to.includes(i)) lanes[i] = null;
    });
    while (lanes.length && lanes[lanes.length - 1] === null) lanes.pop();
    return row;
  });
}

/** The widest row, for a column all rows share. */
export const graphWidth = (rows: GraphRow[]) => rows.reduce((max, r) => Math.max(max, r.width), 1);
