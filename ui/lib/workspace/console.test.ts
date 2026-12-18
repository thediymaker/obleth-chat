import { describe, expect, it, vi } from "vitest";
import { CONSOLE_LINES, type ConsoleEntry, PreviewConsole, consoleMessage } from "./console";

const ORIGIN = "https://abc.preview.example.org";
const frame = {} as Window;
const message = (data: unknown, origin = ORIGIN, source: unknown = frame) => new MessageEvent("message", { data, origin, source: source as MessageEventSource });
const entry = (level: ConsoleEntry["level"], text: string, at = 1_700_000_000_000): ConsoleEntry => ({ level, text, at });

describe("console messages from the preview", () => {
  it("are taken only from the chat's own preview frame", () => {
    const data = { source: "obleth-preview", type: "console", page: "k1-abc", entries: [entry("error", "boom")] };
    expect(consoleMessage(message(data), ORIGIN, frame)).toEqual({ page: "k1-abc", entries: [entry("error", "boom")] });
    // Another origin, another window on the right origin, or no preview yet.
    expect(consoleMessage(message(data, "https://elsewhere.example.org"), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message(data, ORIGIN, {}), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message(data), "", frame)).toBeNull();
    expect(consoleMessage(message(data), ORIGIN, null)).toBeNull();
    // The picker's messages and other shapes are not console messages.
    expect(consoleMessage(message({ source: "obleth-preview", type: "ready" }), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message({ ...data, source: "obleth-chat" }), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message({ ...data, page: "has space" }), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message({ ...data, entries: "boom" }), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message("boom"), ORIGIN, frame)).toBeNull();
    expect(consoleMessage(message(null), ORIGIN, frame)).toBeNull();
  });

  it("keep only well-formed entries, clipped", () => {
    const entries = [{ level: "fatal", text: "x", at: 1 }, { level: "log", text: 5 }, null, entry("log", "y".repeat(5000)), { level: "warning", text: "no time", at: "soon" }];
    const got = consoleMessage(message({ source: "obleth-preview", type: "console", page: "p", entries }), ORIGIN, frame)!;
    expect(got.entries.map((e) => e.level)).toEqual(["log", "warning"]);
    expect(got.entries[0]!.text).toHaveLength(2000);
    expect(got.entries[1]!.at).toBeGreaterThan(0);
    const many = Array.from({ length: 400 }, () => entry("log", "x"));
    expect(consoleMessage(message({ source: "obleth-preview", type: "console", page: "p", entries: many }), ORIGIN, frame)).toBeNull();
  });
});

function fakeConsole() {
  const sent: { page: string; texts: string[] }[] = [];
  const cleared = vi.fn(async () => {});
  let pending: (() => void) | null = null;
  const log = new PreviewConsole({
    send: async (page, entries) => sent.push({ page, texts: entries.map((e) => e.text) }),
    clear: cleared,
    later: (run) => {
      pending = run;
      return 1;
    },
    cancel: () => {
      pending = null;
    },
  });
  return { log, sent, cleared, tick: () => pending?.() };
}

describe("the preview console", () => {
  it("marks page loads, counts repeats and errors, and tells its readers", () => {
    const { log } = fakeConsole();
    const heard = vi.fn();
    log.subscribe(heard);
    log.add("p1", [entry("log", "start"), entry("error", "boom"), entry("error", "boom"), entry("error", "boom")]);
    log.add("p2", [entry("warning", "again")]);
    expect(log.lines.map((l) => (l.kind === "page" ? "--" : `${l.level}:${l.text}x${l.count}`))).toEqual(["log:startx1", "error:boomx3", "--", "warning:againx1"]);
    expect(log.errors).toBe(3);
    expect(heard).toHaveBeenCalledTimes(2);
  });

  it("keeps a bounded number of lines", () => {
    const { log } = fakeConsole();
    log.add("p1", [entry("error", "first")]);
    log.add(
      "p1",
      Array.from({ length: CONSOLE_LINES + 10 }, (_, n) => entry("log", `line ${n}`)),
    );
    expect(log.lines).toHaveLength(CONSOLE_LINES);
    expect(log.errors).toBe(0);
    expect(log.lines[log.lines.length - 1]).toMatchObject({ text: `line ${CONSOLE_LINES + 9}` });
  });

  it("sends new entries to Chat about once a second, a page at a time, and clears both", async () => {
    const { log, sent, cleared, tick } = fakeConsole();
    log.add("p1", [entry("log", "a")]);
    log.add("p1", [entry("log", "b")]);
    log.add("p2", [entry("error", "c")]);
    expect(sent).toEqual([]);
    tick();
    await Promise.resolve();
    expect(sent).toEqual([
      { page: "p1", texts: ["a", "b"] },
      { page: "p2", texts: ["c"] },
    ]);
    log.add("p2", [entry("log", "d")]);
    log.clear();
    tick();
    expect(sent).toHaveLength(2);
    expect(cleared).toHaveBeenCalledTimes(1);
    expect(log.lines).toEqual([]);
    expect(log.errors).toBe(0);
  });

  it("splits a large send to stay under what Chat accepts in one request", () => {
    const { log, sent, tick } = fakeConsole();
    for (let n = 0; n < 100; n++) log.add("p1", [entry("log", `${n} ${"x".repeat(1990)}`)]);
    tick();
    expect(sent.map((s) => s.texts.length)).toEqual([48, 48, 4]);
    expect(sent.every((s) => JSON.stringify(s.texts).length < 128 * 1024)).toBe(true);
  });
});
