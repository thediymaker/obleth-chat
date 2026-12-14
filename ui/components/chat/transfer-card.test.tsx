// Globus transfers as cards above a reply's answer, what Globus asks of the person,
// and the Allow card's account of a transfer.

import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("@/lib/session", () => ({ useSession: () => ({ phase: "ready", isAdmin: false, user: { username: "pat" } }), useUser: () => ({ id: "u1", role: "user" }), onBeforeSignOut: () => () => {} }));
vi.mock("./chat-provider", () => ({ useChatStore: () => ({}) }));
import type { Message } from "@/lib/chat/types";
import { renderWithQueries } from "./test-queries";
import { TransferCards } from "./transfer-card";
import { ApiError } from "@/lib/api";
import { TransferAsk } from "./turn-view";

const LONG = "Research Computing Archive · Long-term Storage for Genomics and Imaging Projects (Tier 2)";
const transfer = (more: Record<string, unknown> = {}) => ({
  id: "t1",
  taskId: "7a5c7a5c-0000-4000-8000-000000000007",
  label: "Run 7 to archive",
  source: { id: "s", name: LONG },
  destination: { id: "d", name: "Lab scratch" },
  items: [{ from: "/projects/genomics/imaging/2026/run-7/raw-frames/", to: "/~/archive/run-7/", folder: true }],
  itemCount: 3,
  status: "ACTIVE",
  niceStatus: "OK",
  bytes: 4_200_000_000,
  totalBytes: 9_800_000_000,
  files: 12,
  filesTransferred: 5,
  rate: 120_000_000,
  link: "https://app.globus.org/activity/7a5c7a5c-0000-4000-8000-000000000007",
  ...more,
});
const message = (activity: unknown[]) => ({ id: "m", role: "assistant", status: "completed", content: "", activity }) as unknown as Message;
const step = (card: unknown, status = "completed") => ({ status, connection: "Globus", service: "globus", card });

beforeEach(() => {
  apiRequest.mockReset();
  apiRequest.mockRejectedValue(new Error("offline"));
});
afterEach(() => vi.useRealTimers());

test("a reply without transfers shows nothing", () => {
  const { container } = renderWithQueries(<TransferCards m={message([step({ kind: "slurm-job", job: { id: 1 } })])} />);
  expect(container.textContent).toBe("");
});

test("a finished transfer is shown as the step left it, without asking again", async () => {
  vi.useFakeTimers();
  renderWithQueries(<TransferCards m={message([step({ kind: "globus-transfer", connectionId: "g", transfer: transfer({ status: "SUCCEEDED", bytes: 9_800_000_000, filesTransferred: 12 }) })])} />);
  const card = screen.getByRole("article", { name: "Transfer Run 7 to archive: Finished" });
  expect(card.textContent).toContain("Moved 9.80 GB · 12 files");
  expect(card.textContent).toContain(LONG);
  expect(card.textContent).toContain("and 2 more items");
  expect(within(card).getByRole("link", { name: /Open on Globus/ })).toHaveAttribute("href", "https://app.globus.org/activity/7a5c7a5c-0000-4000-8000-000000000007");
  await act(async () => void vi.advanceTimersByTime(120_000));
  expect(apiRequest).not.toHaveBeenCalled();
});

test("a moving transfer asks Chat after ten seconds, then less often, and stops once it ends", async () => {
  vi.useFakeTimers();
  const answers = [transfer({ bytes: 7_000_000_000 }), transfer({ status: "SUCCEEDED", bytes: 9_800_000_000, filesTransferred: 12 })];
  apiRequest.mockImplementation(async () => ({ card: { transfer: answers.shift() } }));
  renderWithQueries(<TransferCards m={message([step({ kind: "globus-transfer", connectionId: "g", transfer: transfer() })])} />);
  const moving = screen.getByRole("article", { name: "Transfer Run 7 to archive: Moving" });
  expect(moving.textContent).toContain("4.20 GB of about 9.80 GB · 5 of 12 files");
  expect(moving.textContent).toContain("120 MB/s");
  expect(within(moving).getByRole("meter", { name: "Data moved" })).toHaveAttribute("aria-valuenow", "43");
  await act(async () => void vi.advanceTimersByTime(9_000));
  expect(apiRequest).not.toHaveBeenCalled();
  await act(async () => void vi.advanceTimersByTime(1_000));
  expect(apiRequest).toHaveBeenCalledWith("/api/globus/transfers/t1");
  expect(screen.getByRole("meter", { name: "Data moved" })).toHaveAttribute("aria-valuenow", "71");
  // The next look waits fifteen seconds.
  await act(async () => void vi.advanceTimersByTime(14_000));
  expect(apiRequest).toHaveBeenCalledTimes(1);
  await act(async () => void vi.advanceTimersByTime(1_000));
  expect(screen.getByRole("article", { name: "Transfer Run 7 to archive: Finished" })).toBeInTheDocument();
  await act(async () => void vi.advanceTimersByTime(300_000));
  expect(apiRequest).toHaveBeenCalledTimes(2);
});

test("once Globus is no longer set up, the card says so and stops asking", async () => {
  vi.useFakeTimers();
  apiRequest.mockRejectedValue(new ApiError("Globus is no longer set up on this server", 503, "feature_off"));
  renderWithQueries(<TransferCards m={message([step({ kind: "globus-transfer", connectionId: "g", transfer: transfer() })])} />);
  await act(async () => void vi.advanceTimersByTime(10_000));
  expect(apiRequest).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("article", { name: "Transfer Run 7 to archive: Moving" }).textContent).toContain("Globus is no longer set up on this server. This card no longer follows the transfer.");
  await act(async () => void vi.advanceTimersByTime(600_000));
  expect(apiRequest).toHaveBeenCalledTimes(1);
});

test("a transfer Chat no longer has stops the card asking, and a passing error is asked again", async () => {
  vi.useFakeTimers();
  apiRequest.mockRejectedValueOnce(new ApiError("Chat is busy", 503)).mockRejectedValue(new ApiError("Not found", 404));
  renderWithQueries(<TransferCards m={message([step({ kind: "globus-transfer", connectionId: "g", transfer: transfer() })])} />);
  await act(async () => void vi.advanceTimersByTime(10_000));
  expect(screen.getByText("Chat is busy")).toBeInTheDocument();
  await act(async () => void vi.advanceTimersByTime(15_000));
  expect(apiRequest).toHaveBeenCalledTimes(2);
  expect(screen.getByText("Chat cannot follow this transfer for you, so this card shows what was last known.")).toBeInTheDocument();
  await act(async () => void vi.advanceTimersByTime(600_000));
  expect(apiRequest).toHaveBeenCalledTimes(2);
});

test("queued, needing the person and failed each say so in words", () => {
  renderWithQueries(
    <TransferCards
      m={message([
        step({ kind: "globus-transfer", transfer: transfer({ id: "q", label: "Queued one", niceStatus: "Queued", bytes: 0, filesTransferred: 0 }) }),
        step({ kind: "globus-transfer", transfer: transfer({ id: "n", label: "Stopped one", status: "INACTIVE", niceStatus: "CREDENTIALS_EXPIRED", niceStatusText: "The credentials for Lab scratch have expired" }) }),
        step({ kind: "globus-transfer", transfer: transfer({ id: "f", label: null, status: "FAILED", fatal: { code: "PERMISSION_DENIED", description: "Permission denied writing /~/archive" } }) }),
      ])}
    />,
  );
  expect(screen.getByRole("article", { name: "Transfer Queued one: Queued" }).textContent).toContain("Globus runs three of your transfers at a time");
  expect(screen.getByRole("article", { name: "Transfer Stopped one: Needs you" }).textContent).toContain("Stopped until you act on Globus: The credentials for Lab scratch have expired");
  expect(screen.getByRole("article", { name: "Transfer Transfer: Failed" }).textContent).toContain("Permission denied writing /~/archive");
});

test("what Globus needs is a card whose button goes through Globus and back to this chat", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname: "/chat/c1", assign });
  apiRequest.mockImplementation(async (path: string) => (path === "/api/globus/connect" ? { url: "https://auth.globus.org/v2/oauth2/authorize?x=1" } : {}));
  const scope = "urn:globus:auth:scope:transfer.api.globus.org:all[*https://auth.globus.org/scopes/c0/data_access]";
  renderWithQueries(
    <TransferCards
      m={message([
        step({ kind: "globus-consent", reason: "consent", scopes: [scope], parameters: {}, message: "Missing required data_access consent", collections: [{ id: "c0", name: "Imaging archive" }] }, "error"),
        step({ kind: "globus-consent", reason: "authorization", scopes: [], parameters: { session_required_identities: ["i1"], prompt: "login" }, message: "This collection requires a recent sign-in" }, "error"),
      ])}
    />,
  );
  const consent = screen.getByRole("article", { name: "Allow Chat to reach Imaging archive" });
  expect(consent.textContent).toContain("Globus says: Missing required data_access consent");
  await userEvent.click(within(consent).getByRole("button", { name: /Continue to Globus/ }));
  expect(apiRequest).toHaveBeenCalledWith("/api/globus/connect", { method: "POST", body: { scopes: [scope], parameters: {}, next: "/chat/c1" } });
  expect(assign).toHaveBeenCalledWith("https://auth.globus.org/v2/oauth2/authorize?x=1");
  const again = screen.getByRole("article", { name: "Sign in to Globus again" });
  await userEvent.click(within(again).getByRole("button", { name: /Continue to Globus/ }));
  expect(apiRequest).toHaveBeenLastCalledWith("/api/globus/connect", { method: "POST", body: { scopes: [], parameters: { session_required_identities: ["i1"], prompt: "login" }, next: "/chat/c1" } });
  vi.unstubAllGlobals();
});

test("the Allow card shows a transfer's two collections, every item and what it does to files there", () => {
  renderWithQueries(
    <TransferAsk
      c={{
        verb: "Transfer",
        what: "Run 7 to archive",
        facts: [],
        transfer: {
          from: { id: "6c54cade", name: LONG },
          to: { id: "31ce9ba0", name: "Lab scratch" },
          items: [
            { from: "/projects/run-7/", to: "/~/archive/run-7/", folder: true },
            { from: "/projects/notes.txt", to: "/~/archive/notes.txt", folder: false },
          ],
          notes: ["Copies every file, and replaces files with the same names at the destination", "Checks each file's checksum after copying"],
        },
      }}
    />,
  );
  expect(screen.getByText(LONG)).toBeInTheDocument();
  expect(screen.getByText("6c54cade")).toBeInTheDocument();
  expect(screen.getByText("2 items")).toBeInTheDocument();
  expect(screen.getByText("/projects/run-7/")).toBeInTheDocument();
  expect(screen.getAllByText("Folder, with everything in it")).toHaveLength(1);
  expect(screen.getByText("Copies every file, and replaces files with the same names at the destination")).toBeInTheDocument();
});

test("every transfer of a reply is shown, the first one needing the person among them", () => {
  const ended = (i: number) => step({ kind: "globus-transfer", transfer: transfer({ id: `t${i}`, label: `Run ${i}`, status: "SUCCEEDED", filesTransferred: 12 }) });
  renderWithQueries(
    <TransferCards
      m={message([
        step({ kind: "globus-transfer", transfer: transfer({ id: "n", label: "Stopped one", status: "INACTIVE", niceStatus: "CREDENTIALS_EXPIRED", niceStatusText: "The credentials for Lab scratch have expired" }) }),
        ...[1, 2, 3, 4, 5].map(ended),
      ])}
    />,
  );
  expect(screen.getByRole("article", { name: "Transfer Stopped one: Needs you" })).toBeInTheDocument();
  expect(screen.getAllByRole("article", { name: /^Transfer Run \d/ })).toHaveLength(5);
});
