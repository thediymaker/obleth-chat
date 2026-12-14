import { describe, expect, it } from "vitest";
import type { NumberItem, Numbers } from "./api";
import { applyFix, insertRunNumber, lineEnd, numberMarks, numbersLine, outcomeText, styleOf } from "./numbers";

const item = (rest: Partial<NumberItem>): NumberItem => ({
  path: "slides/main.tex",
  line: 4,
  lineText: "Throughput rose to 4,950 tokens/s. % run 3",
  sentence: "Throughput rose to 4,950 tokens/s.",
  marker: { text: "run 3", run: 3, name: null },
  outcome: "matches",
  name: "tokens_per_s",
  printed: "4920.4",
  status: "completed",
  number: { written: "4,950", relative: 0.006 },
  fix: null,
  newer: null,
  ...rest,
});

const counts = (rest: Partial<Extract<Numbers, { available: true }>["counts"]>) => ({
  available: true as const,
  metric: "tokens_per_s",
  counts: { total: 0, matches: 0, differs: 0, noRun: 0, noValue: 0, unfinished: 0, newer: 0, ...rest },
  items: [],
  runs: [],
});

describe("numbers tied to runs", () => {
  it("sums them up in one line, saying nothing without research", () => {
    expect(numbersLine({ available: false })).toBeNull();
    expect(numbersLine(counts({}))).toBe("No numbers are tied to runs yet");
    expect(numbersLine(counts({ total: 14, matches: 12, differs: 1, newer: 1, noRun: 1 }))).toBe("12 numbers match their runs · 1 differs · 1 has a newer run · 1 names no such run");
    expect(numbersLine(counts({ total: 4, matches: 1, differs: 2, noValue: 1, unfinished: 2 }))).toBe("1 number matches its run · 2 differ · 1 names no such value · 2 are from runs that did not finish");
  });

  it("says what each marker came to", () => {
    expect(outcomeText(item({}))).toBe("Matches run 3: tokens_per_s 4920.4");
    expect(outcomeText(item({ outcome: "differs" }))).toBe("Run 3 printed tokens_per_s 4920.4; the nearest number here is 4,950, 0.60% off");
    expect(outcomeText(item({ outcome: "differs", number: null }))).toBe("Run 3 printed tokens_per_s 4920.4; there is no number on this line");
    expect(outcomeText(item({ outcome: "no-run", marker: { text: "run 9", run: 9, name: null } }))).toBe("There is no run 9");
    expect(outcomeText(item({ outcome: "no-value", name: "p99_ms", marker: { text: "run 3: p99_ms", run: 3, name: "p99_ms" } }))).toBe("Run 3 printed no p99_ms");
    expect(outcomeText(item({ outcome: "no-value" }))).toBe("Run 3 printed no tokens_per_s (the main metric)");
    expect(outcomeText(item({ outcome: "unfinished", status: "running" }))).toBe("Run 3 is still running");
    expect(outcomeText(item({ outcome: "unfinished", status: "failed" }))).toBe("Run 3 did not finish: it failed");
    expect(outcomeText(item({ outcome: "unfinished", status: "lost" }))).toBe("Run 3 did not finish: it was lost");
  });

  it("marks each line once, quietly unless something on it needs a look", () => {
    const marks = numberMarks(
      [item({ line: 2 }), item({ line: 4 }), item({ line: 4, outcome: "differs" }), item({ line: 6, newer: { run: 7, printed: "5012", fix: { label: "Use run 7", edits: [] } } }), item({ path: "slides/other.tex", line: 9, outcome: "no-run" })],
      "slides/main.tex",
    );
    expect(marks.map((m) => [m.line, m.look])).toEqual([
      [2, false],
      [4, true],
      [6, true],
    ]);
    expect(marks[2]!.title).toBe("Matches run 3: tokens_per_s 4920.4. Run 7 is newer: tokens_per_s 5012");
  });

  it("applies a fix to the person's text while the line is as it was read", () => {
    const text = "\\begin{frame}\nIntro.\n\nThroughput rose to 4,950 tokens/s. % run 3\n";
    const fix = { label: "Use 4,920", edits: [{ from: 19, to: 24, text: "4,920" }] };
    expect(applyFix(text, item({}), fix)).toBe("\\begin{frame}\nIntro.\n\nThroughput rose to 4,920 tokens/s. % run 3\n");
    // Run 7's: its number and the marker's run, counted on the line as it was.
    const newer = {
      label: "Use run 7",
      edits: [
        { from: 41, to: 42, text: "7" },
        { from: 19, to: 24, text: "5,012" },
      ],
    };
    expect(applyFix(text, item({}), newer)).toBe("\\begin{frame}\nIntro.\n\nThroughput rose to 5,012 tokens/s. % run 7\n");
    expect(applyFix(text.replace("rose", "grew"), item({}), fix)).toBeNull();
    // Text before the number in another script still counts in the same units.
    const wide = "Durchsatz 𝛼: 4,950 % run 3";
    expect(applyFix(wide, item({ line: 1, lineText: wide }), { label: "Use 4,920", edits: [{ from: 14, to: 19, text: "4,920" }] })).toBe("Durchsatz 𝛼: 4,920 % run 3");
  });

  it("finds where a line's text ends and its markers begin", () => {
    expect(styleOf("slides/main.tex")).toBe("latex");
    expect(styleOf("slides/slides.md")).toBe("markdown");
    expect(styleOf("refs.bib")).toBeNull();
    expect(lineEnd("Decode & 4{,}920 \\\\ % run 3: tokens_per_s; RUN #4", "latex")).toEqual({ contentEnd: 20, markers: true, otherComment: false });
    expect(lineEnd("Hits were 93.1\\% here", "latex")).toEqual({ contentEnd: 21, markers: false, otherComment: false });
    expect(lineEnd("A line % TODO check", "latex")).toEqual({ contentEnd: 7, markers: false, otherComment: true });
    expect(lineEnd("| 4,920 | <!-- run 3 --> <!-- run 4: p50_ms -->  ", "markdown")).toEqual({ contentEnd: 9, markers: true, otherComment: false });
    expect(lineEnd("Words <!-- a note -->", "markdown")).toEqual({ contentEnd: 21, markers: false, otherComment: false });
  });

  it("inserts a run's number at the cursor and its marker at the end of the line", () => {
    const latex = "\\begin{frame}\nDecode ran at  tokens/s.\n\\end{frame}\n";
    const cursor = latex.indexOf(" tokens/s");
    expect(insertRunNumber(latex, cursor, "latex", 3, "tokens_per_s", "4920.4")).toEqual({
      text: "\\begin{frame}\nDecode ran at 4920.4 tokens/s. % run 3: tokens_per_s\n\\end{frame}\n",
      cursor: cursor + 6,
    });
    // A line with markers gets one more; the number never touches the comment.
    const row = "Decode & 4,920 & \\\\ % run 3: tokens_per_s";
    const at = row.indexOf(" \\\\");
    expect(insertRunNumber(row, at, "latex", 3, "p50_ms", "12.1")).toEqual({ text: "Decode & 4,920 & 12.1 \\\\ % run 3: tokens_per_s; run 3: p50_ms", cursor: at + 5 });
    expect(insertRunNumber("Hits ", 5, "latex", 3, "hit_rate", "0.931")).toEqual({ text: "Hits 0.931 % run 3: hit_rate", cursor: 10 });
    // A cursor inside the markers puts the number before them.
    const md = "Decode ran at **** tokens/s. <!-- run 3 -->";
    expect(insertRunNumber(md, md.length - 3, "markdown", 7, "tokens_per_s", "5012")).toEqual({
      text: "Decode ran at **** tokens/s. 5012 <!-- run 3; run 7: tokens_per_s -->",
      cursor: 33,
    });
    expect(insertRunNumber("| Decode | ", 11, "markdown", 3, "p50_ms", "12.1")).toEqual({ text: "| Decode | 12.1 <!-- run 3: p50_ms -->", cursor: 15 });
    expect(insertRunNumber("Words % a note", 5, "latex", 3, "p50_ms", "12.1")).toEqual({ error: expect.stringContaining("comment of its own") });
  });
});
