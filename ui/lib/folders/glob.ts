// Globs for search: * and ? within one folder, ** across folders, {a,b} alternatives.
// A glob compiles to a small automaton that is run over a path one character at a
// time, so matching takes time in proportion to the path times the glob, whatever
// the glob: a pattern full of stars cannot stall the tab.

import { holdsInvisible } from "./names";

export const GLOB_MAX_BYTES = 256;
const GLOB_MAX_STARS = 16;
const GLOB_MAX_ALTERNATIVES = 32;
const REFUSED = "That glob is not allowed: use names with *, ?, ** and {a,b}, at most 16 stars.";

export interface Glob {
  /** Whether a path (relative to the searched folder, or a bare file name) matches. */
  matches(relativeToPath: string): boolean;
  /** The glob holds a /, so it matches paths rather than names. */
  slash: boolean;
}

type Node =
  | { t: "lit"; c: string; next: number }
  | { t: "one"; next: number }
  | { t: "star"; next: number }
  | { t: "any"; next: number }
  | { t: "split"; outs: number[] }
  | { t: "match" };

type Token = { t: "lit"; c: string } | { t: "one" } | { t: "star" } | { t: "any" } | { t: "anyDir" } | { t: "group"; alternatives: Token[][] };

function tokens(chars: string[], from: number, inGroup: boolean): { list: Token[]; end: number } {
  const list: Token[] = [];
  let i = from;
  while (i < chars.length) {
    const c = chars[i];
    if (inGroup && (c === "," || c === "}")) break;
    if (c === "*") {
      if (chars[i + 1] === "*") {
        if (chars[i + 2] === "/") {
          list.push({ t: "anyDir" });
          i += 3;
        } else {
          list.push({ t: "any" });
          i += 2;
        }
      } else {
        list.push({ t: "star" });
        i++;
      }
    } else if (c === "?") {
      list.push({ t: "one" });
      i++;
    } else if (c === "{") {
      if (inGroup) throw new Error(REFUSED);
      const alternatives: Token[][] = [];
      let j = i + 1;
      for (;;) {
        const part = tokens(chars, j, true);
        alternatives.push(part.list);
        if (part.end >= chars.length) throw new Error(REFUSED);
        j = part.end + 1;
        if (chars[part.end] === "}") break;
      }
      list.push({ t: "group", alternatives });
      i = j;
    } else if (c === "}") {
      throw new Error(REFUSED);
    } else {
      list.push({ t: "lit", c });
      i++;
    }
  }
  return { list, end: i };
}

/** Compiles a glob; throws Error with the sentence the model gets when the glob is refused. */
export function compileGlob(glob: string, ignoreCase: boolean): Glob {
  if (typeof glob !== "string" || new TextEncoder().encode(glob).length > GLOB_MAX_BYTES || holdsInvisible(glob) || glob.includes("\\") || glob.includes(":") || glob.startsWith("/") || glob.split("/").includes("..")) throw new Error(REFUSED);
  if ((glob.match(/\*/g)?.length ?? 0) > GLOB_MAX_STARS) throw new Error(REFUSED);
  const source = ignoreCase ? glob.toLowerCase() : glob;
  const list = tokens([...source], 0, false).list;
  let alternatives = 0;
  for (const t of list) if (t.t === "group") alternatives += t.alternatives.length;
  if (alternatives > GLOB_MAX_ALTERNATIVES) throw new Error(REFUSED);

  const nodes: Node[] = [{ t: "match" }];
  const add = (n: Node) => nodes.push(n) - 1;
  // Builds from the end: each token's node leads to the node of what follows it.
  const build = (seq: Token[], next: number): number => {
    for (let k = seq.length - 1; k >= 0; k--) {
      const t = seq[k];
      if (t.t === "lit") next = add({ t: "lit", c: t.c, next });
      else if (t.t === "one") next = add({ t: "one", next });
      else if (t.t === "star") next = add({ t: "star", next });
      else if (t.t === "any") next = add({ t: "any", next });
      else if (t.t === "anyDir") {
        // **/ matches nothing, or anything that ends with a /.
        const slash = add({ t: "lit", c: "/", next });
        const any = add({ t: "any", next: slash });
        next = add({ t: "split", outs: [next, any] });
      } else {
        const outs = t.alternatives.map((alt) => build(alt, next));
        next = add({ t: "split", outs });
      }
    }
    return next;
  };
  const start = build(list, 0);

  // What each node reaches without reading a character, worked out once.
  const closures: number[][] = nodes.map((_, i) => {
    const seen = new Set<number>();
    const visit = (k: number) => {
      if (seen.has(k)) return;
      seen.add(k);
      const n = nodes[k];
      if (n.t === "split") for (const o of n.outs) visit(o);
      else if (n.t === "star" || n.t === "any") visit(n.next);
    };
    visit(i);
    return [...seen];
  });

  return {
    slash: glob.includes("/"),
    matches(path: string) {
      const mark = new Uint32Array(nodes.length);
      let round = 1;
      let states: number[] = [];
      const reach = (into: number[], i: number) => {
        for (const k of closures[i]) {
          if (mark[k] === round) continue;
          mark[k] = round;
          into.push(k);
        }
      };
      reach(states, start);
      for (const c of ignoreCase ? path.toLowerCase() : path) {
        round++;
        const next: number[] = [];
        for (const i of states) {
          const n = nodes[i];
          if (n.t === "lit") {
            if (n.c === c) reach(next, n.next);
          } else if (n.t === "one") {
            if (c !== "/") reach(next, n.next);
          } else if (n.t === "star") {
            if (c !== "/") reach(next, i);
          } else if (n.t === "any") reach(next, i);
        }
        if (!next.length) return false;
        states = next;
      }
      return states.includes(0);
    },
  };
}
