import { describe, expect, it } from "vitest";
import type { Build, Comment } from "./api";
import { askPrompt, buildLine, commentAnchor, hasMarkers, inputsOf, lineOf, othersHere, outline, placeComment, plainTitle, saveMessage, stripComment, threadsOf } from "./model";

const main = String.raw`\documentclass{article}
\begin{document}
\section{Introduction}
Decode throughput rises with max-num-seqs. % \section{Not this one}
\input{sections/method}
\section*{Results and \emph{what} they mean\label{sec:results}}
\subsection{Throughput at 128 sequences}
\end{document}
`;
const method = String.raw`\section{Method}
\subsection{Runs}
\subsubsection{Settings}
`;

const comment = (rest: Partial<Comment>): Comment => ({
  id: "c1",
  parentId: null,
  path: "paper/main.tex",
  quote: "",
  prefix: "",
  suffix: "",
  position: 0,
  line: 1,
  body: "Hm",
  madeBy: "person",
  author: { id: "u1", name: "Ana" },
  mine: true,
  createdAt: "2026-12-01T10:00:00Z",
  editedAt: null,
  resolvedBy: null,
  resolvedAt: null,
  ...rest,
});

describe("the outline", () => {
  it("lists sections in reading order, following \\input, and leaves out comments", () => {
    const entries = outline({ "paper/main.tex": main, "paper/sections/method.tex": method }, "paper/main.tex", "paper");
    expect(entries.map((e) => [e.level, e.title, e.path, e.line])).toEqual([
      [1, "Introduction", "paper/main.tex", 3],
      [1, "Method", "paper/sections/method.tex", 1],
      [2, "Runs", "paper/sections/method.tex", 2],
      [3, "Settings", "paper/sections/method.tex", 3],
      [1, "Results and what they mean", "paper/main.tex", 6],
      [2, "Throughput at 128 sequences", "paper/main.tex", 7],
    ]);
  });
  it("passes over a file it has not read yet", () => {
    expect(outline({ "paper/main.tex": main }, "paper/main.tex", "paper")).toHaveLength(3);
  });
  it("finds inputs and strips TeX comments", () => {
    expect(inputsOf("\\input{a}\n% \\input{b}\n\\include{c.tex}", "paper")).toEqual(["paper/a.tex", "paper/c.tex"]);
    expect(stripComment("50\\% of runs % not this")).toBe("50\\% of runs ");
    expect(plainTitle("A \\textbf{bold}~title\\cite{x}")).toBe("A bold title");
  });
});

describe("comments find their words", () => {
  const text = "Decode throughput rises with max-num-seqs at every setting we ran,\nbut each doubling buys less.";
  it("keeps the words with a little before and after, and the line", () => {
    const from = text.indexOf("each doubling");
    const anchor = commentAnchor(text, from, from + "each doubling".length);
    expect(anchor.quote).toBe("each doubling");
    expect(anchor.line).toBe(2);
    expect(anchor.prefix.endsWith("weran,but")).toBe(true);
    expect(anchor.suffix.startsWith("buysless.")).toBe(true);
    expect(placeComment(text, anchor)).toEqual([from, from + "each doubling".length]);
  });
  it("takes the words around them from the saved text only, none beside unsaved text", () => {
    const draft = text.replace("Decode", "Decode (private note)") + "\nA new paragraph not saved yet.";
    // Unsaved words before them: that side is left out, the saved side kept.
    const early = draft.indexOf("throughput rises");
    const first = commentAnchor(draft, early, early + "throughput rises".length, text);
    expect(first.prefix).toBe("");
    expect(first.suffix.startsWith("withmax-num-seqsatevery")).toBe(true);
    // Unsaved words after them.
    const late = draft.indexOf("each doubling");
    const second = commentAnchor(draft, late, late + "each doubling".length, text);
    expect(second.prefix.endsWith("weran,but")).toBe(true);
    expect(second.suffix).toBe("");
    expect(placeComment(draft, second)).toEqual([late, late + "each doubling".length]);
    // In a part only the draft has: the words, and nothing around them.
    const fresh = draft.indexOf("new paragraph");
    expect(commentAnchor(draft, fresh, fresh + "new paragraph".length, text)).toMatchObject({ quote: "new paragraph", prefix: "", suffix: "" });
    // With nothing unsaved, as before.
    expect(commentAnchor(text, 0, 6, text)).toEqual(commentAnchor(text, 0, 6));
    expect(commentAnchor(text, 0, 6).suffix).not.toBe("");
  });
  it("finds them again after the text around them changes", () => {
    const from = text.indexOf("each doubling");
    const anchor = commentAnchor(text, from, from + 13);
    const edited = "A new first line.\n\n" + text.replace("max-num-seqs", "the number of sequences");
    const [at, end] = placeComment(edited, anchor)!;
    expect(edited.slice(at, end)).toBe("each doubling");
  });
  it("picks the place whose surroundings match when the words appear twice", () => {
    const twice = "the run was fast. Later the run was slow.";
    const from = twice.lastIndexOf("the run");
    const anchor = commentAnchor(twice, from, from + 7);
    expect(placeComment(twice, anchor)![0]).toBe(from);
  });
  it("lists a comment whose words are gone as changed, not dropped", () => {
    const placed = comment({ id: "a", quote: "each doubling", prefix: "", suffix: "", position: 60 });
    const gone = comment({ id: "b", quote: "words that were deleted" });
    const reply = comment({ id: "r", parentId: "a", body: "Agreed" });
    const other = comment({ id: "o", path: "paper/other.tex", quote: "each doubling" });
    const { placed: here, changed } = threadsOf([placed, gone, reply, other], "paper/main.tex", text);
    expect(here.map((t) => t.first.id)).toEqual(["a"]);
    expect(here[0]!.replies.map((r) => r.id)).toEqual(["r"]);
    expect(here[0]!.line).toBe(2);
    expect(changed.map((t) => t.first.id)).toEqual(["b"]);
  });
});

describe("a file's comment threads", () => {
  it("places many threads in the order of the text, with their replies and lines, in any script", () => {
    // Accents, CJK, an emoji (two UTF-16 units) and a no-break space among the words.
    const line = (i: number) => `Line ${i}: café 日本語 😀 naïve\u00a0text number ${i} ends here.`;
    const text = Array.from({ length: 400 }, (_, i) => line(i)).join("\n");
    const firsts = [310, 5, 77, 199, 0, 398].map((n, k) => {
      const from = text.indexOf(`number ${n} ends`);
      return comment({ id: `t${k}`, ...commentAnchor(text, from - 22, from + `number ${n}`.length) });
    });
    const replies = firsts.flatMap((f, k) => Array.from({ length: k % 3 }, (_, j) => comment({ id: `${f.id}-r${j}`, parentId: f.id, body: `reply ${j}` })));
    // Replies arrive interleaved with the threads, as the list is ordered by time.
    const all = [...replies.slice(0, 2), ...firsts, ...replies.slice(2)];
    const { placed, changed } = threadsOf(all, "paper/main.tex", text);
    expect(changed).toEqual([]);
    expect(placed.map((t) => t.first.id)).toEqual(["t4", "t1", "t2", "t3", "t0", "t5"]);
    for (const t of placed) {
      expect(t.range).toEqual(placeComment(text, t.first));
      expect(text.slice(t.range![0], t.range![1])).toBe(t.first.quote);
      expect(t.line).toBe(lineOf(text, t.range![0]));
      expect(t.replies.map((r) => r.id)).toEqual(replies.filter((r) => r.parentId === t.first.id).map((r) => r.id));
    }
    expect(placed.find((t) => t.first.id === "t0")!.line).toBe(311);
  });
});

describe("the status line", () => {
  const now = Date.parse("2026-12-06T12:00:12Z");
  const build = (rest: Partial<Build>): Build => ({ status: "done", waiting: false, problems: [], pdf: true, finishedAt: "2026-12-06T12:00:00Z", pages: 8, ...rest });
  it("says when it was built, how many pages, and whether there were errors", () => {
    expect(buildLine(build({}), now)).toBe("Built 12 s ago · 8 pages · no errors");
    expect(buildLine(build({ pages: 1, problems: [{ file: "main.tex", path: null, line: 3, severity: "warning", message: "x" }] }), now)).toBe("Built 12 s ago · 1 page · no errors · 1 warning");
    expect(buildLine(build({ status: "failed", problems: [{ file: "main.tex", path: null, line: 3, severity: "error", message: "x" }] }), now)).toBe("Build failed · 1 error");
    expect(buildLine(build({ status: "failed", error: "The build took longer than 5 minutes and was stopped" }), now)).toBe("Build failed · The build took longer than 5 minutes and was stopped");
    expect(buildLine(build({ status: "running" }), now)).toBe("Building…");
    expect(buildLine(build({ status: "waiting", waiting: true }), now, "Other paper")).toBe("Waiting for “Other paper” to finish building");
    expect(buildLine(null, now)).toBe("Not built yet");
  });
});

describe("small wordings", () => {
  it("names who else has unsaved changes in a file", () => {
    const at = "2026-12-06T12:00:00Z";
    const o = (name: string, path = "paper/main.tex") => ({ path, person: { id: name, name }, updatedAt: at });
    expect(othersHere([o("Maria")], "paper/main.tex")).toBe("Maria has unsaved changes here");
    expect(othersHere([o("Maria"), o("Ben")], "paper/main.tex")).toBe("Maria and Ben have unsaved changes here");
    expect(othersHere([o("Maria"), o("Ben"), o("Kim")], "paper/main.tex")).toBe("Maria and 2 others have unsaved changes here");
    expect(othersHere([o("Maria", "paper/refs.bib")], "paper/main.tex")).toBeNull();
  });
  it("drafts a save message as the server does", () => {
    expect(saveMessage(["paper/main.tex"], new Set(["paper/main.tex"]))).toBe("Update paper/main.tex");
    expect(saveMessage(["paper/new.tex"], new Set())).toBe("Add paper/new.tex");
    expect(saveMessage(["paper/main.tex", "paper/refs.bib", "paper/a.tex"], new Set(["paper/main.tex", "paper/refs.bib"]))).toBe("Update paper/a.tex and 2 more files");
  });
  it("quotes the selected lines for the assistant", () => {
    expect(askPrompt("paper/main.tex", 12, 13, "one\ntwo\n")).toBe("In paper/main.tex, lines 12–13:\n\n> one\n> two\n\n");
  });
  it("knows a text still holds a merge's marker lines", () => {
    expect(hasMarkers("a\n<<<<<<< your version\nb")).toBe(true);
    expect(hasMarkers("a <<<<<<< b")).toBe(false);
  });
});
