// Where a source check's words are in a reply, and how its result reads.

import { describe, expect, it } from "vitest";
import { anchorOf, compact, explanation, headline, locate, markChecks, textNodes, toneOf, type Check } from "./checks";
import { markdown } from "./markdown";

const check = (over: Partial<Check> = {}): Check => ({
  id: "k1",
  messageId: "a1",
  statement: "the knee is at 320",
  prefix: "",
  suffix: "",
  position: 0,
  status: "done",
  outcome: "found",
  result: { findings: [] },
  ...over,
});

/** A reply drawn into the page, as the chat shows it. */
function drawn(md: string) {
  const root = document.createElement("div");
  root.className = "chat-prose";
  root.innerHTML = markdown(md);
  document.body.replaceChildren(root);
  return root;
}

/** A range over the `n`th time `words` appear in the root's text node that holds them. */
function select(root: Element, words: string, n = 0) {
  let seen = 0;
  for (const node of textNodes(root)) {
    for (let at = node.data.indexOf(words); at >= 0; at = node.data.indexOf(words, at + 1)) {
      if (seen++ === n) {
        const range = document.createRange();
        range.setStart(node, at);
        range.setEnd(node, at + words.length);
        return range;
      }
    }
  }
  throw new Error(`no ${words}`);
}

describe("where the words are", () => {
  it("reads the selection, a little either side and how far in it starts", () => {
    const root = drawn("Batching **helps** until the knee.\n\nThe knee is at 320 sequences.");
    const anchor = anchorOf(root, select(root, "knee is at 320"));
    expect(anchor.statement).toBe("knee is at 320");
    expect(anchor.prefix).toBe(compact("Batching helps until the knee.The").slice(-32));
    expect(anchor.suffix).toBe("sequences.");
    expect(anchor.position).toBe(compact("Batching helps until the knee.The ").length);
  });

  it("leaves code labels and buttons out of the reply's text", () => {
    const root = drawn("Before.\n\n```python\nx = 1\n```\n\nAfter the code.");
    const anchor = anchorOf(root, select(root, "After the code"));
    expect(anchor.prefix).toBe("Before.x=1");
  });

  it("finds the right one of the same words by what is around them, then by place", () => {
    const text = compact("The knee is at 320 in run one. Later, the knee is at 320 in run two.");
    const second = locate(text, { statement: "the knee is at 320", prefix: "Later,", suffix: "inruntwo", position: 0 });
    expect(second).toBe(text.lastIndexOf("thekneeisat320"));
    const first = locate(text, { statement: "the knee is at 320", prefix: "", suffix: "", position: 3 });
    expect(first).toBe(text.indexOf("thekneeisat320"));
    expect(locate(text, { statement: "not there", prefix: "", suffix: "", position: 0 })).toBe(-1);
  });
});

describe("marks in the reply", () => {
  it("wraps the words, across bold and links, in a mark that opens the result", () => {
    const html = markdown("Throughput is **flat beyond 320** [sequences](https://example.org) on all models.");
    const out = markChecks(html, [check({ statement: "flat beyond 320 sequences", outcome: "quote_found" })]);
    const root = document.createElement("div");
    root.innerHTML = out;
    const marks = [...root.querySelectorAll("mark[data-check='k1']")];
    expect(marks.map((m) => m.textContent).join("")).toBe("flat beyond 320 sequences");
    expect(marks[0]!.getAttribute("data-tone")).toBe("verified");
    expect(marks[0]!.getAttribute("role")).toBe("button");
    expect(root.querySelector("a")?.getAttribute("href")).toBe("https://example.org");
    expect(root.textContent?.trim()).toBe("Throughput is flat beyond 320 sequences on all models.");
  });

  it("puts a check back on the same words when the reply says them twice", () => {
    const md = "In short, the knee is at 320 for the small model.\n\nFor the large one, the knee is at 320 as well.";
    const where = (n: number) => {
      // Selected the nth time, as the person did before the chat was opened again.
      const root = drawn(md);
      const anchor = anchorOf(root, select(root, "the knee is at 320", n));
      expect(anchor.statement).toBe("the knee is at 320");
      const after = document.createElement("div");
      after.innerHTML = markChecks(markdown(md), [check({ ...anchor })]);
      expect(after.querySelectorAll("mark[data-check='k1']")).toHaveLength(1);
      return after.querySelector("mark[data-check='k1']")!.closest("p")?.textContent;
    };
    expect(where(1)).toContain("large one");
    expect(where(0)).toContain("small model");
  });

  it("leaves a reply alone when the words are gone, and never marks words twice", () => {
    const html = markdown("Nothing to see.");
    expect(markChecks(html, [check({ statement: "the knee is at 320" })])).toBe(html);
    const twice = markChecks(markdown("the knee is at 320 now"), [check({ id: "k1" }), check({ id: "k2", statement: "knee is at" })]);
    expect(twice).toContain('data-check="k1"');
    expect(twice).not.toContain('data-check="k2"');
  });
});

describe("how a result reads", () => {
  it("is green only for what code established", () => {
    expect(toneOf(check({ outcome: "quote_found" }))).toBe("verified");
    expect(toneOf(check({ outcome: "run_matches" }))).toBe("verified");
    expect(toneOf(check({ outcome: "found" }))).toBe("reading");
    expect(toneOf(check({ outcome: "contradicted" }))).toBe("reading");
    expect(toneOf(check({ outcome: "run_differs" }))).toBe("reading");
    expect(toneOf(check({ outcome: "not_found" }))).toBe("none");
    expect(toneOf(check({ outcome: "no_sources" }))).toBe("none");
    expect(toneOf(check({ status: "running", outcome: null }))).toBe("now");
    expect(toneOf(check({ status: "failed", outcome: null }))).toBe("none");
  });

  it("says what was established, and what was not", () => {
    const found = check({ result: { findings: [{ kind: "reading", source: { kind: "document", id: "d", name: "Serving stack.pdf", page: 4 } }] } });
    expect(headline(found)).toBe("Found in a source");
    expect(explanation(found)).toContain("Chat found the quoted words in Serving stack.pdf, page 4. This shows where the statement comes from, not that it is true.");
    expect(headline(check({ outcome: "contradicted" }))).toBe("A source says otherwise");
    expect(headline(check({ outcome: "not_found" }))).toBe("Not found in this chat’s sources");
    expect(explanation(check({ outcome: "not_found" }))).toContain("That does not mean it is false.");
    expect(explanation(check({ outcome: "not_found", result: { setAside: 1 } }))).toContain("its reading was set aside");
    expect(headline(check({ outcome: "no_sources" }))).toBe("This chat has no sources to check against");
    const run = (outcome: Check["outcome"], matches: boolean) => check({ outcome, result: { findings: [{ kind: "run", name: "loss", written: "2.31", printed: [{ run: 4, value: "2.3148" }], matches }] } });
    expect(headline(run("run_matches", true))).toBe("Matches run 4");
    expect(headline(run("run_differs", false))).toBe("Does not match run 4");
    expect(headline(check({ outcome: "run_differs", result: { findings: [{ kind: "run", run: 9, matches: false, problem: "There is no run 9." }] } }))).toBe("Does not match run 9");
    expect(headline(check({ status: "failed", outcome: null, error: "The model did not answer" }))).toBe("The check did not finish");
    expect(explanation(check({ status: "failed", outcome: null, error: "The model did not answer" }))).toBe("The model did not answer");
  });

  it("says how quoted words are matched, without claiming character for character", () => {
    for (const outcome of ["quote_found", "quote_missing"] as const) {
      const words = explanation(check({ outcome }));
      expect(words).toContain("ignoring case, spacing and the styles of quotation marks, apostrophes and dashes");
      expect(words).not.toContain("character for character");
    }
  });
});
