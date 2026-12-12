// A new chat's tool choices: the switched-off connections are saved before Auto, and a
// failure keeps them for the next try instead of being swallowed.
import { afterEach, describe, expect, it, vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
import { applyToolsDraft, clearHeldTools, dropHeldTool, heldTools, holdToolsDraft, resetToolsDraft, saveHeldTools, setToolsDraft, toolsDraft } from "./tools-draft";

afterEach(() => {
  apiRequest.mockReset();
  resetToolsDraft();
  clearHeldTools();
});

describe("saving a new chat's tool choices", () => {
  it("saves the exclusions before turning Auto on", async () => {
    const calls: unknown[] = [];
    apiRequest.mockImplementation(async (_path: string, init: { body: unknown }) => {
      calls.push(init.body);
    });
    setToolsDraft({ auto: true, off: new Set(["conn-1"]) });
    await applyToolsDraft("c1");
    expect(calls).toEqual([{ connectionId: "conn-1", on: false }, { auto: true }]);
    expect(heldTools("c1")).toBeUndefined();
    expect(toolsDraft()).toEqual({ off: new Set(), auto: false });
  });

  it("does not turn Auto on when an exclusion fails, and keeps the choices for the next try", async () => {
    const calls: unknown[] = [];
    apiRequest.mockImplementation(async (_path: string, init: { body: { connectionId?: string } }) => {
      calls.push(init.body);
      if (init.body.connectionId) throw new Error("503 Service Unavailable");
    });
    setToolsDraft({ auto: true, off: new Set(["conn-1"]) });
    await expect(applyToolsDraft("c1")).rejects.toThrow("503");
    expect(calls).toEqual([{ connectionId: "conn-1", on: false }]);
    expect(heldTools("c1")).toEqual({ auto: true, off: new Set(["conn-1"]) });

    apiRequest.mockImplementation(async (_path: string, init: { body: unknown }) => {
      calls.push(init.body);
    });
    await saveHeldTools("c1");
    expect(calls.slice(1)).toEqual([{ connectionId: "conn-1", on: false }, { auto: true }]);
    expect(heldTools("c1")).toBeUndefined();
  });

  it("leaves a draft opened meanwhile alone", () => {
    const chosen = { auto: true, off: new Set(["conn-1"]) };
    setToolsDraft(chosen);
    resetToolsDraft();
    setToolsDraft({ off: new Set(["conn-2"]) });
    holdToolsDraft("c1", chosen);
    expect(heldTools("c1")).toEqual(chosen);
    expect(toolsDraft().off).toEqual(new Set(["conn-2"]));
  });

  it("forgets a held choice the person changed themselves", () => {
    holdToolsDraft("c1", { auto: true, off: new Set(["conn-1", "conn-2"]) });
    dropHeldTool("c1", { connectionId: "conn-1" });
    dropHeldTool("c1", "auto");
    expect(heldTools("c1")).toEqual({ auto: false, off: new Set(["conn-2"]) });
    dropHeldTool("c1", { connectionId: "conn-2" });
    expect(heldTools("c1")).toBeUndefined();
  });
});
