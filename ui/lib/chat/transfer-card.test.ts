import { describe, expect, it } from "vitest";
import { changeOf } from "./turn";
import { globusNeeds, needWords, nextDelay, returnMessage, size, transferCards, transferTone, transferView, type Transfer } from "./transfer-card";

const transfer = (more: Partial<Transfer> = {}): Transfer => ({
  id: "t1",
  taskId: "7a5c7a5c-0000-4000-8000-000000000007",
  label: "Run 7 to archive",
  source: { id: "s", name: "Archive" },
  destination: { id: "d", name: "Lab scratch" },
  status: "ACTIVE",
  niceStatus: "OK",
  link: "https://app.globus.org/activity/7a5c7a5c-0000-4000-8000-000000000007",
  ...more,
});

describe("transferTone", () => {
  it("reads Globus's status with its nice status", () => {
    const tone = (status: string, niceStatus = "", fatal?: Transfer["fatal"]) => transferTone({ status, niceStatus, fatal });
    expect([tone("ACTIVE", "Queued"), tone("ACTIVE", "OK"), tone("ACTIVE"), tone("ACTIVE", "PERMISSION_DENIED"), tone("INACTIVE", "CREDENTIALS_EXPIRED")]).toEqual(["queued", "moving", "moving", "trouble", "needs"]);
    expect([tone("SUCCEEDED"), tone("FAILED", "", { code: "ENDPOINT_ERROR" }), tone("FAILED", "", { code: "CANCELED" })]).toEqual(["done", "failed", "cancelled"]);
  });
});

describe("transferView", () => {
  it("says how much has moved of the estimate while it moves", () => {
    const view = transferView(transfer({ bytes: 4_200_000_000, totalBytes: 9_800_000_000, files: 12, filesTransferred: 5, filesSkipped: 1, rate: 120_000_000, faults: 1 }));
    expect(view).toEqual({ tone: "moving", state: "Moving", share: 4.2 / 9.8, line: "4.20 GB of about 9.80 GB · 5 of 12 files · 1 skipped", rate: "120 MB/s", faults: "1 fault, retried", why: "" });
  });
  it("says what it moved once it is done, and why it failed or waits", () => {
    expect(transferView(transfer({ status: "SUCCEEDED", bytes: 9_800_000_000, files: 12, filesTransferred: 12, rate: 5 })).line).toBe("Moved 9.80 GB · 12 files");
    // An ended transfer that moved none of its files does not show the total as moved.
    expect(transferView(transfer({ status: "FAILED", files: 12, filesTransferred: 0 })).line).toBe("0 of 12 files");
    expect(transferView(transfer({ status: "SUCCEEDED", bytes: 9_800_000_000, files: 12, filesTransferred: 10, filesSkipped: 2 })).line).toBe("Moved 9.80 GB · 10 of 12 files · 2 skipped");
    expect(transferView(transfer({ status: "SUCCEEDED", files: 12 })).line).toBe("12 files");
    const failed = transferView(transfer({ status: "FAILED", fatal: { code: "PERMISSION_DENIED", description: "Permission denied on the destination" }, faults: 3 }));
    expect([failed.state, failed.why, failed.faults, failed.share]).toEqual(["Failed", "Permission denied on the destination", "3 faults", null]);
    const needs = transferView(transfer({ status: "INACTIVE", niceStatus: "CREDENTIALS_EXPIRED", niceStatusText: "The credentials for the destination have expired" }));
    expect([needs.state, needs.why]).toEqual(["Needs you", "The credentials for the destination have expired"]);
    expect(transferView(transfer({ niceStatus: "CONNECT_FAILED", niceStatusText: "CONNECT_FAILED" })).why).toBe("connect failed");
    expect(transferView(transfer({ niceStatus: "Queued" })).share).toBe(null);
  });
  it("counts in powers of 1000, as Globus does", () => {
    expect([812, 4_200_000, 1_310_000_000_000, 0].map(size)).toEqual(["812 B", "4.20 MB", "1.31 TB", "0 B"]);
  });
});

describe("transferCards and globusNeeds", () => {
  it("keeps the newest word on each transfer a step completed", () => {
    const found = transferCards([
      { status: "completed", card: { kind: "globus-transfer", connectionId: "g", transfer: transfer({ niceStatus: "Queued" }) } },
      { status: "completed", card: { kind: "globus-transfer", connectionId: "g", transfer: { id: "t1", status: "SUCCEEDED" } } },
      { status: "error", card: { kind: "globus-transfer", transfer: transfer({ id: "t2" }) } },
      { status: "completed", card: { kind: "slurm-job", job: { id: 1 } } },
    ]);
    expect(found.map((f) => [f.key, f.transfer.status, f.transfer.label])).toEqual([["t1", "SUCCEEDED", "Run 7 to archive"]]);
    expect(transferCards(undefined)).toEqual([]);
  });
  it("shows what Globus asked once, with its words", () => {
    const scope = "urn:globus:auth:scope:transfer.api.globus.org:all[*https://auth.globus.org/scopes/c0/data_access]";
    const consent = { kind: "globus-consent", reason: "consent", scopes: [scope], parameters: {}, message: "Missing consent", collections: [{ id: "c0", name: "Imaging archive" }] };
    const needs = globusNeeds([
      { status: "error", card: consent },
      { status: "error", card: consent },
      { status: "error", card: { kind: "globus-consent", reason: "authorization", scopes: [], parameters: { session_required_identities: ["x"] }, message: "Recent sign-in needed" } },
      { status: "error", card: { kind: "globus-consent", reason: "reconnect" } },
    ]);
    expect(needs.map((n) => n.reason)).toEqual(["consent", "authorization", "reconnect"]);
    expect(needWords(needs[0]!).title).toBe("Allow Chat to reach Imaging archive");
    expect(needWords(needs[1]!).text).toContain("with a particular identity");
    expect(needWords(needs[2]!).button).toBe("Connect again");
  });
});

it("asks gently: ten seconds, then less often, up to a minute", () => {
  const delays: number[] = [];
  let delay: number | null = null;
  for (let i = 0; i < 8; i++) delays.push((delay = nextDelay(delay)));
  expect(delays).toEqual([10000, 15000, 22500, 33750, 50625, 60000, 60000, 60000]);
});

it("says how a trip to Globus went, and nothing for anything else", () => {
  expect(["connected", "cancelled", "expired", "failed", "other", null].map(returnMessage)).toEqual(["Globus is connected", "Globus was not connected", "That Globus sign-in had expired. Try again.", "Globus could not be connected. Try again.", null, null]);
});

it("reads a transfer waiting for approval as the server read it", () => {
  const change = {
    items: [{ verb: "Transfer", what: "Run 7", facts: [["From", "Archive"]], transfer: { from: { id: "s", name: "Archive" }, to: { id: "d" }, items: [{ from: "/a/", to: "/b/", folder: true }, { from: "/n.txt", to: "/m.txt", folder: "yes" }, null], notes: ["Copies every file", 3] } }],
    arguments: [],
  };
  expect(changeOf({ service: "globus", change })!.items[0]!.transfer).toEqual({
    from: { id: "s", name: "Archive" },
    to: { id: "d", name: "d" },
    items: [
      { from: "/a/", to: "/b/", folder: true },
      { from: "/n.txt", to: "/m.txt", folder: false },
    ],
    notes: ["Copies every file"],
  });
  expect(changeOf({ service: "slurm", change: { items: [{ verb: "Cancel", what: "job 1", facts: [] }], arguments: [] } })!.items[0]).not.toHaveProperty("transfer");
});
