import { describe, expect, it } from "vitest";
import { pickedElement, pickedText, versionAt, versionLabels, versionsOf, withContext, withoutContext, withPicked } from "./build-view";
import type { Message } from "./types";

const reply = (id: string, activity: Record<string, unknown>[]): Message => ({ id, role: "assistant", content: "", createdAt: `2026-11-21T10:0${id}:00Z`, activity } as Message);

describe("versionsOf", () => {
  const messages = [
    { id: "u", role: "user", content: "build it" } as Message,
    reply("1", [{ id: "s1", kind: "tool", tool: "write_file" }, { id: "checkpoint-aaaaaaa1", kind: "checkpoint", sha: "aaaaaaa1", summary: "Checkpoint 1", stat: "3 files changed" }]),
    reply("2", [{ id: "checkpoint-bbbbbbb2", kind: "checkpoint", sha: "bbbbbbb2", summary: "Checkpoint 2" }, { id: "checkpoint-aaaaaaa1", kind: "checkpoint", sha: "aaaaaaa1", summary: "Checkpoint 1" }, { id: "x", kind: "checkpoint", sha: "not a sha" }]),
  ];
  it("lists every checkpoint of the chat once, oldest first", () => {
    expect(versionsOf(messages)).toEqual([
      { sha: "aaaaaaa1", label: "Checkpoint 1", stat: "3 files changed", at: "2026-11-21T10:01:00Z" },
      { sha: "bbbbbbb2", label: "Checkpoint 2", stat: "", at: "2026-11-21T10:02:00Z" },
    ]);
    expect(versionsOf(undefined)).toEqual([]);
  });
  it("numbers checkpoints across the chat, though each reply counts its own from 1", () => {
    const turns = [
      reply("1", [{ kind: "checkpoint", sha: "aaaaaaa1", summary: "Checkpoint 1" }, { kind: "checkpoint", sha: "aaaaaaa2", summary: "Checkpoint 2" }]),
      reply("2", [{ kind: "checkpoint", sha: "bbbbbbb1", summary: "Checkpoint 1" }]),
      reply("3", [{ kind: "checkpoint", sha: "ccccccc1", summary: "Checkpoint 1" }, { kind: "checkpoint", sha: "ccccccc2", summary: "Checkpoint 2" }]),
    ];
    expect(versionsOf(turns).map((v) => v.label)).toEqual(["Checkpoint 1", "Checkpoint 2", "Checkpoint 3", "Checkpoint 4", "Checkpoint 5"]);
    expect(versionLabels(turns).get("ccccccc1")).toBe("Checkpoint 4");
    expect(versionLabels(undefined).size).toBe(0);
  });
  it("names a checkpoint of the untouched starter page so, outside the count", () => {
    const turns = [
      reply("1", [{ kind: "checkpoint", sha: "aaaaaaa1", summary: "Checkpoint 1", starter: true }, { kind: "checkpoint", sha: "aaaaaaa2", summary: "Checkpoint 2" }]),
      reply("2", [{ kind: "checkpoint", sha: "bbbbbbb1", summary: "Checkpoint 1" }]),
    ];
    expect(versionsOf(turns).map((v) => v.label)).toEqual(["Starter page", "Checkpoint 1", "Checkpoint 2"]);
  });
  it("is at the newest version unless one was restored", () => {
    const versions = versionsOf(messages);
    expect(versionAt(versions, "")).toBe(1);
    expect(versionAt(versions, "aaaaaaa1")).toBe(0);
    expect(versionAt(versions, "gone")).toBe(1);
    expect(versionAt([], "")).toBe(-1);
  });
});

describe("point and say", () => {
  it("keeps a picked element as clipped text, and refuses what is not one", () => {
    expect(pickedElement({ element: { tag: "BUTTON", selector: " #hero > button.cta ", text: "Sign\n up `now`", path: "/pricing?x=1", width: 120.4, height: 40, extra: "<script>" } })).toEqual({
      tag: "button",
      selector: "#hero > button.cta",
      text: "Sign up now",
      path: "/pricing?x=1",
      width: 120,
      height: 40,
    });
    expect(pickedElement({ element: { tag: "a b", selector: "x" } })).toBeNull();
    expect(pickedElement({ element: { tag: "div", selector: "" } })).toBeNull();
    expect(pickedElement({ element: "div" })).toBeNull();
    expect(pickedElement(null)).toBeNull();
    expect(pickedElement({ element: { tag: "p", selector: "p", text: "x".repeat(500) } })?.text).toHaveLength(140);
  });
  it("puts the element into the message box in words, ahead of what was typed", () => {
    const el = { tag: "button", selector: "#hero > button.cta", text: "Sign up", path: "/pricing", width: 120, height: 40 };
    expect(pickedText(el)).toBe("In the preview on `/pricing`, the “Sign up” button: ");
    expect(pickedText({ ...el, text: "", path: "/" })).toBe("In the preview, the button: ");
    expect(pickedText({ ...el, tag: "a", text: "Docs", path: "" })).toBe("In the preview, the “Docs” link: ");
    expect(pickedText({ ...el, tag: "section", text: "", path: "" })).toBe("In the preview, the `section` element: ");
    expect(withPicked("  make it bigger ", el)).toBe("In the preview on `/pricing`, the “Sign up” button: make it bigger");
    expect(withPicked("", el)).toBe(pickedText(el));
    for (const text of [pickedText(el), withPicked("x", el)]) expect(text).not.toContain("#hero");
  });
  it("gives the model the element's selector, which the transcript leaves out", () => {
    const el = { tag: "button", selector: "#hero > button.cta", text: "Sign up", path: "/pricing", width: 120, height: 40 };
    const other = { ...el, selector: "#footer > a", tag: "a", text: "Docs" };
    const sent = withContext("In the preview on `/pricing`, the “Sign up” button: make it bigger", [el, other]);
    expect(sent).toBe("In the preview on `/pricing`, the “Sign up” button: make it bigger\n\n[Pointed at in the preview: the “Sign up” button, `#hero > button.cta`]");
    expect(withoutContext(sent)).toBe("In the preview on `/pricing`, the “Sign up” button: make it bigger");
    expect(withContext("make it bigger", [])).toBe("make it bigger");
    expect(withoutContext("A [Pointed at in the preview: x] in the middle stays")).toBe("A [Pointed at in the preview: x] in the middle stays");
  });
});
