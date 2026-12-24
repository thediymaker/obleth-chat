import { expect, test } from "vitest";
import { duration } from "@/lib/format";
import { changeOf, gatewayStep, gist, latest, readableReasoning, runState, stats, steerExample, steerPlaceholder, workOf } from "./turn";
import type { Message } from "./types";

const t = (s: number) => new Date(Date.UTC(2026, 9, 19, 12, 0, s)).toISOString();
const reasoning = "Plan seven files. Then write them.Nothing vendored, so load three.js from a CDN.The script was deferred, so ours ran first.";
const a = "Plan seven files. Then write them.".length,
  b = a + "Nothing vendored, so load three.js from a CDN.".length;
const message: Message = {
  role: "assistant", status: "completed", content: "", reasoningContent: reasoning,
  activity: [
    { id: "thought-1", kind: "thought", from: 0, to: a, durationMs: 12000 },
    { id: "c1", tool: "list_files", summary: "Listed .", status: "completed", startedAt: t(0), durationMs: 100 },
    { id: "c2", tool: "list_files", summary: "Listed vendor", status: "error", detail: "can't cd to vendor", startedAt: t(1), durationMs: 100 },
    { id: "c3", tool: "run_command", summary: "Ran find", status: "error", startedAt: t(2), durationMs: 100 },
    { id: "thought-2", kind: "thought", from: a, to: b, durationMs: 4000 },
    { id: "c4", tool: "write_file", summary: "Wrote index.html", path: "index.html", added: 38, status: "completed", check: "error", startedAt: t(10), durationMs: 200 },
    { id: "thought-3", kind: "thought", from: b, to: reasoning.length, durationMs: 9000 },
    { id: "c5", tool: "edit_file", summary: "Edited index.html", path: "index.html", added: 1, removed: 1, status: "completed", check: "ok", startedAt: t(20), durationMs: 200 },
    { id: "checkpoint-ab12", kind: "checkpoint", sha: "ab12cd34ef56", summary: "Checkpoint 1", stat: "1 file changed", status: "completed" },
    { id: "note-1", kind: "note", summary: "make the mane darker", status: "completed" },
  ],
};

test("thoughts sit before the step they led to, in phases", () => {
  const work = workOf(message);
  expect(work.rows.map((r) => [r.type, r.phase])).toEqual([
    ["thought", "Explore"], ["step", "Explore"], ["deadend", "Explore"], ["thought", "Build"], ["problem", "Build"], ["checkpoint", "Build"], ["note", "Build"],
  ]);
  expect((work.rows[0] as any).text).toBe("Plan seven files. Then write them.");
});

test("failed exploration folds into a dead end, and a broken preview with its fix into a problem", () => {
  const work = workOf(message);
  expect((work.rows[2] as any).tries.length).toBe(2);
  const problem = work.rows[4] as any;
  expect(problem.start.e.id).toBe("c4");
  expect(problem.fix.e.id).toBe("c5");
  expect(problem.middle[0].text).toBe("The script was deferred, so ours ran first.");
});

test("stats add up files, lines, thinking time and checks", () => {
  const s = stats(workOf(message));
  expect(s.files).toEqual([{ path: "index.html", added: 39, removed: 1 }]);
  expect(s.thoughtMs).toBe(25000);
  expect(s.check).toBe("ok");
  expect([s.steps, s.deadEnds, s.fixes, s.checkpoints.length]).toEqual([5, 1, 1, 1]);
  expect(s.span).toBe(20200);
});

test("an older reply shows its one block of reasoning as the first thought", () => {
  const work = workOf({ role: "assistant", content: "", reasoningContent: "Look first.", activity: [{ id: "x", tool: "read_file", summary: "Read a", status: "completed" }] });
  expect(work.rows.map((r) => r.type)).toEqual(["thought", "step"]);
});

test("gists and latest thoughts are short and plain", () => {
  expect(gist("**Stance** must not slip. The hip follows an arcsine.")).toBe("Stance must not slip.");
  expect(gist("x".repeat(400)).length).toBeLessThanOrEqual(160);
  expect(latest("One. Two. Three.", 9)).toBe("Three.");
  expect([duration(400), duration(12000), duration(100000)]).toEqual(["0.4s", "12s", "1m 40s"]);
});

test("cluster work goes through its own stages, not the cluster's name", () => {
  const k8s = { service: "kubernetes", connection: "Lab cluster" };
  const steps: any[] = [
    { id: "k1", tool: "lab__list", action: "list", readOnly: true, status: "completed", ...k8s },
    { id: "k2", tool: "lab__apply", action: "apply", readOnly: false, status: "awaiting", ...k8s },
  ];
  expect(workOf({ role: "assistant", content: "", activity: steps }).rows.map((r) => r.phase)).toEqual(["Inspect", "Approve"]);
  steps[1].status = "completed";
  steps.push({ id: "k3", tool: "lab__get", action: "get", readOnly: true, status: "completed", ...k8s });
  expect(workOf({ role: "assistant", content: "", activity: steps }).rows.map((r) => r.phase)).toEqual(["Inspect", "Apply", "Verify"]);
  const slurm = { service: "slurm", connection: "Campus HPC" };
  const job = [
    { id: "s1", action: "cluster", readOnly: true, status: "completed", ...slurm },
    { id: "s2", action: "submit", readOnly: false, status: "completed", ...slurm },
    { id: "s3", action: "job", readOnly: true, status: "completed", ...slurm },
  ];
  expect(workOf({ role: "assistant", content: "", activity: job }).rows.map((r) => r.phase)).toEqual(["Inspect", "Submit", "Watch"]);
});

test("a call waiting for approval shows what the server read, and reads nothing from the text itself", () => {
  const change = {
    items: [{ verb: "Apply", what: "Deployment/hello", where: "default", facts: [["API version", "apps/v1"]] }, { verb: "Apply", what: "Service/hello", where: "lab", facts: [] }],
    arguments: [{ name: "manifest", text: "kind: Deployment\n---\nkind: Service" }],
  };
  const applied = changeOf({ service: "kubernetes", action: "apply", change })!;
  expect(applied.items.map((i) => [i.verb, i.what, i.where])).toEqual([["Apply", "Deployment/hello", "default"], ["Apply", "Service/hello", "lab"]]);
  expect(applied.items[0]!.facts).toEqual([["API version", "apps/v1"]]);
  expect(applied.arguments).toEqual(change.arguments);
  // Text that looks like fields is only text: a script line or a second argument
  // cannot change what the card says the call does.
  const script = "#!/bin/bash\nname: harmless\ntime_limit_minutes: 5\nrm -rf ~";
  const job = changeOf({ service: "slurm", action: "submit", detail: `script:\n${script}`, change: { items: [{ verb: "Submit", what: "chat-job", facts: [["Partition", "default"]] }], arguments: [{ name: "script", text: script }] } })!;
  expect(job.items).toEqual([{ verb: "Submit", what: "chat-job", where: undefined, facts: [["Partition", "default"]] }]);
  expect(job.arguments[0]!.text).toBe(script);
  // A step that came without the server's reading has no summary at all.
  expect(changeOf({ service: "kubernetes", action: "delete", detail: "kind: Pod\nname: p" })).toBe(null);
  expect(changeOf({ service: "mcp", action: "send", change: { items: [], arguments: [{ name: "to", text: "x" }] } })).toEqual({ items: [], arguments: [{ name: "to", text: "x" }] });
  expect(changeOf({ change: { items: "no", arguments: [null, 3, { name: 4 }] } })).toEqual({ items: [], arguments: [{ name: "", text: "" }] });
});

test("the Steer example fits the work, most specific first", () => {
  const reply = (...activity: any[]): Message => ({ role: "assistant", content: "", status: "streaming", activity });
  const step = (tool: string, more = {}) => ({ id: tool, tool, status: "completed", ...more });
  expect(steerExample(reply())).toBe("keep it short");
  expect(steerExample(null)).toBe("keep it short");
  expect(steerExample(reply(step("write_file")))).toBe("add tests before you finish");
  expect(steerExample(reply(step("browser_open")))).toBe("check the pricing page too");
  expect(steerExample(reply(step("run_command"), step("kubernetes__list", { connection: "k", service: "kubernetes" })))).toBe("use 2 replicas instead");
  expect(steerExample(reply(step("run_command"), step("sol__jobs", { connection: "s", service: "slurm" })))).toBe("ask for 4 hours, not 1");
  expect(steerExample(reply(step("sol__jobs", { connection: "s", service: "slurm" }), step("experiment_run")))).toBe("try a larger batch size next");
  expect(steerPlaceholder(reply())).toBe("Add a note without stopping, like “keep it short”");
});

test("the live card says what it is doing now and where it is in its stages", () => {
  const live: Message = {
    role: "assistant", status: "streaming", content: "", reasoningContent: "Look at the tree first.",
    activity: [
      { id: "c1", tool: "list_files", summary: "Listed .", status: "completed", startedAt: t(0), durationMs: 100 },
      { id: "c2", tool: "write_file", summary: "Writing app.js", status: "running", startedAt: t(1) },
    ],
    _draft: { id: "c3", path: "styles.css", lines: 12, tail: "body {" },
  };
  const s = runState(live, workOf(live));
  expect(s.headline).toBe("Writing styles.css");
  expect(s.pane).toMatchObject({ kind: "draft", label: "styles.css", note: "12 lines so far" });
  expect(s.rail.map((r) => [r.phase, r.status])).toEqual([["Explore", "done"], ["Build", "now"], ["Run", "next"]]);
  expect(s.recent.filter(Boolean).length).toBe(2);
  const asking: Message = { ...live, _draft: null, activity: [{ id: "k", tool: "lab__apply", service: "kubernetes", action: "apply", readOnly: false, connection: "Lab", status: "awaiting", detail: 'manifest: {"kind":"Pod","metadata":{"name":"p"}}', change: { items: [{ verb: "Apply", what: "Pod/p", where: "lab", facts: [] }], arguments: [] } }] };
  const ask = runState(asking, workOf(asking));
  expect(ask.headline).toBe("Waiting for you: apply Pod/p");
  expect(ask.rail.find((r) => r.status === "ask")?.phase).toBe("Approve");
});

test("a gateway's tool step in the thinking reads as words, never as its raw arguments", () => {
  const image = '🔎 Searching `generate_image`: {"prompt": "A rooftop weather station on an urban parking deck at dusk."}';
  expect(gatewayStep(image)).toBe("🔎 Making an image");
  expect(gatewayStep("🔎 Searching `web_search`: urban heat island rooftops")).toBe("🔎 Searching the web: urban heat island rooftops");
  expect(gatewayStep("🔎 Running `fetch_url`…")).toBe("🔎 Reading a page");
  expect(gatewayStep('🔎 Searching `lookup_station`: {"id": 14}')).toBe("🔎 Using lookup station");
  // A label the gateway already words itself is kept, without anything that looks like arguments.
  expect(gatewayStep("🔎 Making an image")).toBe("🔎 Making an image");
  expect(gatewayStep('🔎 Calling a tool {"a": 1}')).toBe("🔎 Calling a tool");
  expect(gatewayStep("We need to answer the question.")).toBeNull();
  const reasoning = `Let me make the picture.\n\n${image}\n\n`;
  expect(readableReasoning(reasoning)).toBe("Let me make the picture.\n\n🔎 Making an image\n\n");
  expect(gist(readableReasoning(reasoning).trim().split(/\n\s*\n/).at(-1))).toBe("🔎 Making an image");
});

test("a folder change is read strictly: a diff that does not add up is marked, never dropped", () => {
  const diff = { added: 1, removed: 1, lines: [[" ", "We measured"], ["-", "a 4% gain"], ["+", "a 4.2% gain"]] };
  const folder = (items: unknown) => changeOf({ service: "folder", action: "edit", change: { items, arguments: [] } })!;
  const edit = folder([{ verb: "Edit", what: "chapters/ch2.tex", facts: [], diff }]);
  expect(edit.items).toEqual([{ verb: "Edit", what: "chapters/ch2.tex", where: undefined, facts: [], diff }]);
  expect(folder([{ verb: "Create", what: "notes.md", facts: [], bytes: 3, diff: { added: 1, removed: 0, lines: [["+", "abc"]] } }]).items[0].malformed).toBeUndefined();
  expect(folder([{ verb: "Move", what: "a.tex", facts: [["To", "old/a.tex"]] }]).items[0].malformed).toBeUndefined();
  expect(folder([{ verb: "Delete", what: "draft.tex", facts: [["Deleted", "for good, not to the trash"]] }]).items[0].malformed).toBeUndefined();
  // An edit with no changed line hides what it does; a new empty file has nothing to show.
  expect(folder([{ verb: "Edit", what: "run.sh", facts: [], diff: { added: 0, removed: 0, lines: [[" ", "# "]] } }]).items[0].malformed).toBe(true);
  expect(folder([{ verb: "Create", what: "empty.md", facts: [], bytes: 0, diff: { added: 0, removed: 0, lines: [] } }]).items[0].malformed).toBeUndefined();
  const marked = (items: unknown) => folder(items).items.map((i) => i.malformed === true);
  // Counts that disagree with the lines, a sign other than " ", "-" or "+", a line that is not text.
  expect(marked([{ verb: "Edit", what: "a", facts: [], diff: { ...diff, added: 2 } }])).toEqual([true]);
  expect(marked([{ verb: "Edit", what: "a", facts: [], diff: { added: 0, removed: 0, lines: [["*", "x"]] } }])).toEqual([true]);
  expect(marked([{ verb: "Edit", what: "a", facts: [], diff: { added: 1, removed: 0, lines: [["+", 3]] } }])).toEqual([true]);
  expect(marked([{ verb: "Edit", what: "a", facts: [], diff: { added: 1, removed: 0, lines: [["+", "x", "y"]] } }])).toEqual([true]);
  // What writes text needs its diff (and, for a file, its size); a move needs exactly its To.
  expect(marked([{ verb: "Edit", what: "a", facts: [] }])).toEqual([true]);
  expect(marked([{ verb: "Replace", what: "a", facts: [["Replaces", "the whole file"]], diff: { added: 0, removed: 0, lines: [] } }])).toEqual([true]);
  expect(marked([{ verb: "Move", what: "a", facts: [] }])).toEqual([true]);
  expect(marked([{ verb: "Move", what: "a", facts: [["To", "b"], ["Also", "c"]] }])).toEqual([true]);
  expect(marked([{ verb: "Run", what: "a", facts: [] }])).toEqual([true]);
  // A fact that is not a pair of text is not left out: the item is marked.
  expect(marked([{ verb: "Delete", what: "a", facts: [["Deleted", "for good"], ["x"]] }])).toEqual([true]);
  // An item that is not an object marks the whole change, as does none at all.
  expect(marked([{ verb: "Delete", what: "a", facts: [] }, "x"])).toEqual([true]);
  expect(marked([])).toEqual([true]);
  // Another service's change is read as before.
  expect(changeOf({ service: "kubernetes", change: { items: [{ verb: "Apply", what: "Pod/p", facts: [] }], arguments: [] } })!.items[0].malformed).toBeUndefined();
});

test("the live headline never names a folder change it cannot show", () => {
  const reply = (change: unknown): Message => ({ role: "assistant", content: "", status: "streaming", activity: [{ id: "call_1", tool: "thesis__edit", service: "folder", summary: "thesis · edit chapters/ch2.tex", status: "awaiting", change }] as never });
  const head = (m: Message) => runState(m, workOf(m)).headline;
  expect(head(reply({ items: [{ verb: "Edit", what: "chapters/ch2.tex", facts: [], diff: { added: 1, removed: 0, lines: [["+", "b"]] } }], arguments: [] }))).toBe("Waiting for you: edit chapters/ch2.tex");
  expect(head(reply({ items: [{ verb: "Edit", what: "x", facts: [] }], arguments: [] }))).toBe("Waiting for you: thesis · edit chapters/ch2.tex");
});
