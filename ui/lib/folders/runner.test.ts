import { vi } from "vitest";
import { fakeFolder, read } from "./fake-fs";
import { createRunner, type RunJob, type ToWorker } from "./runner";
import { PermissionLost } from "./tools";

/** A Worker whose answers the test gives by hand. */
class FakeWorker {
  sent: ToWorker[] = [];
  terminated = false;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  postMessage(message: ToWorker) {
    this.sent.push(message);
  }
  terminate() {
    this.terminated = true;
  }
  say(data: unknown) {
    this.onmessage?.({ data });
  }
}

const job = (tool: string, args: Record<string, any> = {}): RunJob => ({ handle: fakeFolder("thesis", { "a.tex": "A\n" }).handle, request: { tool, arguments: args }, mode: "change", folder: "thesis" });
const settle = () => new Promise((r) => setImmediate(r));

afterEach(() => {
  vi.useRealTimers();
});

test("a_read_is_stopped_after_its_time_and_its_worker_ended", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  const worker = new FakeWorker();
  const runner = createRunner({ makeWorker: () => worker as unknown as Worker });
  const outcome = runner.run(job("search", { text: "x" }), { commit: async () => true });
  expect(worker.sent[0]).toMatchObject({ type: "run", request: { tool: "search" }, mode: "change", folder: "thesis" });
  await vi.advanceTimersByTimeAsync(30_000);
  await expect(outcome).resolves.toEqual({ ok: false, output: "The browser stopped this call after 30 seconds. Narrow it with path or glob." });
  expect(worker.terminated).toBe(true);
});

test("a_change_past_its_commit_point_is_waited_for", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  const worker = new FakeWorker();
  let commits = 0;
  const runner = createRunner({ makeWorker: () => worker as unknown as Worker });
  const outcome = runner.run(job("write", { path: "n.md", content: "x" }), { commit: async () => (commits++, true) });
  await vi.advanceTimersByTimeAsync(20_000);
  worker.say({ type: "commit" });
  await settle();
  expect(worker.sent[1]).toEqual({ type: "commit", go: true });
  await vi.advanceTimersByTimeAsync(60_000);
  expect(worker.terminated).toBe(false);
  worker.say({ type: "done", outcome: { ok: true, output: "Created n.md (1 line, 1 B).", note: "1 line, 1 B" } });
  await expect(outcome).resolves.toEqual({ ok: true, output: "Created n.md (1 line, 1 B).", note: "1 line, 1 B" });
  expect(commits).toBe(1);
  expect(worker.terminated).toBe(true);
});

test("a_change_not_yet_committed_is_stopped_and_a_refused_commit_says_no", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  const slow = new FakeWorker();
  const runner = createRunner({ makeWorker: () => slow as unknown as Worker });
  const stopped = runner.run(job("edit", { path: "a.tex", old_text: "A", new_text: "B" }), { commit: async () => true });
  await vi.advanceTimersByTimeAsync(30_000);
  await expect(stopped).resolves.toEqual({ ok: false, output: "The browser stopped this call after 30 seconds; nothing was changed." });
  const refused = new FakeWorker();
  const other = createRunner({ makeWorker: () => refused as unknown as Worker });
  const outcome = other.run(job("delete", { path: "a.tex" }), { commit: async () => false });
  refused.say({ type: "commit" });
  await settle();
  expect(refused.sent[1]).toEqual({ type: "commit", go: false });
  refused.say({ type: "lost" });
  await expect(outcome).rejects.toBeInstanceOf(PermissionLost);
});

test("without_workers_a_call_runs_on_the_page_under_the_same_rules", async () => {
  const runner = createRunner({ makeWorker: () => null });
  const f = fakeFolder("thesis", { "a.tex": "A\n" });
  const outcome = await runner.run({ handle: f.handle, request: { tool: "edit", arguments: { path: "a.tex", old_text: "A", new_text: "B" } }, mode: "change", folder: "thesis" }, { commit: async () => true });
  expect(outcome).toEqual({ ok: true, output: "Edited a.tex: +1 −1 lines.", note: "+1 −1" });
  expect(read(f, "a.tex")).toBe("B\n");
  // A commit answered only after the time ran out does not change the file.
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  const g = fakeFolder("thesis", { "a.tex": "A\n" });
  let answer: (go: boolean) => void = () => {};
  const late = createRunner({ makeWorker: () => null }).run({ handle: g.handle, request: { tool: "delete", arguments: { path: "a.tex" } }, mode: "change", folder: "thesis" }, { commit: () => new Promise<boolean>((r) => (answer = r)) });
  await vi.advanceTimersByTimeAsync(30_000);
  await expect(late).resolves.toEqual({ ok: false, output: "The browser stopped this call after 30 seconds; nothing was changed." });
  answer(true);
  await settle();
  expect(read(g, "a.tex")).toBe("A\n");
});
