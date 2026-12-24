// A Globus transfer as a card in the reply. A step that started a transfer, or looked
// at one a chat started, leaves the transfer's record on the step (`card`). The card
// starts from that and, until the transfer ends, asks Chat how it is going: after ten
// seconds, then less often, up to once a minute.
//
// A step Globus turned down leaves a card of its own (`globus-consent`): what Globus
// needs from the person, with a button that sends them through Globus again.

import { ApiError } from "@/lib/api";
import type { ActivityEntry } from "./types";

export interface Collection {
  id: string;
  name: string;
}
export interface TransferItem {
  from: string;
  to: string;
  folder?: boolean;
}
/** A transfer as api/src/connections/globus gives it: its record and Globus's last word on it. */
export interface Transfer {
  id: string;
  taskId: string;
  label?: string | null;
  source: Collection;
  destination: Collection;
  items?: TransferItem[];
  itemCount?: number;
  options?: { notes?: string[] } | null;
  status: string;
  niceStatus?: string;
  niceStatusText?: string;
  files?: number | null;
  filesTransferred?: number | null;
  filesSkipped?: number | null;
  bytes?: number | null;
  totalBytes?: number | null;
  rate?: number | null;
  faults?: number | null;
  fatal?: { code?: string; description?: string } | null;
  requested?: string;
  completed?: string;
  checkedAt?: string | null;
  link: string;
}

export interface TransferRef {
  key: string;
  connectionId: string;
  transfer: Transfer;
}

export type TransferTone = "queued" | "moving" | "trouble" | "needs" | "done" | "failed" | "cancelled";

export const TONE_LABEL: Record<TransferTone, string> = {
  queued: "Queued",
  moving: "Moving",
  trouble: "Retrying",
  needs: "Needs you",
  done: "Finished",
  failed: "Failed",
  cancelled: "Cancelled",
};

const quiet = (nice: string | undefined) => !nice || /^ok$/i.test(nice);

/** Where a transfer stands, in one word: Globus's status read with its nice status. */
export function transferTone(t: Pick<Transfer, "status" | "niceStatus" | "fatal">): TransferTone {
  const status = String(t.status || "").toUpperCase();
  if (status === "SUCCEEDED") return "done";
  if (status === "FAILED") return /^CANCEL+ED$/i.test(t.fatal?.code || "") ? "cancelled" : "failed";
  if (status === "INACTIVE") return "needs";
  if (/^queued$/i.test(t.niceStatus || "")) return "queued";
  return quiet(t.niceStatus) ? "moving" : "trouble";
}
export const transferEnded = (t: Transfer) => ["done", "failed", "cancelled"].includes(transferTone(t));

/** A size as Globus counts it, in powers of 1000: "812 B", "4.2 GB", "1.31 TB". */
export function size(value: number | null | undefined): string {
  let n = Math.max(0, Number(value) || 0);
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let unit = 0;
  while (n >= 1000 && unit < units.length - 1) {
    n /= 1000;
    unit++;
  }
  if (!unit) return `${Math.round(n)} B`;
  return `${n >= 100 ? n.toFixed(0) : n >= 10 ? n.toFixed(1) : n.toFixed(2)} ${units[unit]}`;
}

const plural = (n: number, one: string) => `${n.toLocaleString()} ${one}${n === 1 ? "" : "s"}`;

export interface TransferView {
  tone: TransferTone;
  state: string;
  /** How much of the estimate has moved, 0 to 1, while it moves and an estimate is known. */
  share: number | null;
  /** "4.20 GB of about 9.80 GB · 5 of 12 files", "Moved 9.80 GB · 12 files". */
  line: string;
  /** "120 MB/s", while it moves. */
  rate: string;
  /** Faults Globus retried, when there were any: "1 fault, retried". */
  faults: string;
  /** Why it waits, fails or struggles, in Globus's words. */
  why: string;
}

export function transferView(t: Transfer): TransferView {
  const tone = transferTone(t);
  const moved = Number(t.bytes) || 0,
    total = Number(t.totalBytes) || 0;
  const files = Number(t.files) || 0,
    done = Number(t.filesTransferred) || 0;
  const going = tone === "moving" || tone === "trouble" || tone === "queued" || tone === "needs";
  const data = going ? (total > 0 ? `${size(moved)} of about ${size(total)}` : moved > 0 ? `${size(moved)} moved` : "") : moved > 0 ? `Moved ${size(moved)}` : "";
  // An ended transfer that moved fewer files than it had, none among them, says so;
  // a record that never counted what moved shows the total.
  const partly = going || (t.filesTransferred != null && done !== files);
  const count = files > 0 ? (partly ? `${done.toLocaleString()} of ${plural(files, "file")}` : plural(files, "file")) : "";
  const skipped = Number(t.filesSkipped) > 0 ? `${Number(t.filesSkipped).toLocaleString()} skipped` : "";
  const share = (tone === "moving" || tone === "trouble") && total > 0 ? Math.min(1, Math.max(0, moved / total)) : null;
  const faults = Number(t.faults) || 0;
  const why =
    tone === "failed"
      ? t.fatal?.description || t.niceStatusText || ""
      : tone === "needs" || tone === "trouble"
        ? t.niceStatusText && t.niceStatusText !== t.niceStatus
          ? t.niceStatusText
          : (t.niceStatus || "").replace(/_/g, " ").toLowerCase()
        : "";
  return {
    tone,
    state: TONE_LABEL[tone],
    share,
    line: [data, count, skipped].filter(Boolean).join(" · "),
    rate: (tone === "moving" || tone === "trouble") && Number(t.rate) > 0 ? `${size(t.rate)}/s` : "",
    faults: faults > 0 && tone !== "done" ? `${plural(faults, "fault")}${tone === "failed" ? "" : ", retried"}` : "",
    why,
  };
}

/** The transfers a reply's steps left, the newest word on each, in the order they first showed. */
export function transferCards(activity: ActivityEntry[] | undefined): TransferRef[] {
  const found = new Map<string, TransferRef>();
  for (const step of activity || []) {
    const card = step.card;
    if (!card || card.kind !== "globus-transfer" || !card.transfer?.id || step.status !== "completed") continue;
    const key = String(card.transfer.id);
    found.set(key, { key, connectionId: String(card.connectionId ?? ""), transfer: { ...found.get(key)?.transfer, ...card.transfer } });
  }
  return [...found.values()];
}

/** What Globus needs from the person, as a step left it. */
export interface GlobusNeed {
  key: string;
  reason: "consent" | "authorization" | "reconnect";
  scopes: string[];
  parameters: Record<string, unknown>;
  /** Globus's own words, shown as they are. */
  message: string;
  collections: { id: string; name?: string | null }[];
}

/** The things Globus asked of the person in a reply, each once. */
export function globusNeeds(activity: ActivityEntry[] | undefined): GlobusNeed[] {
  const found = new Map<string, GlobusNeed>();
  for (const step of activity || []) {
    const card = step.card;
    if (!card || card.kind !== "globus-consent") continue;
    const reason = card.reason === "authorization" || card.reason === "reconnect" ? card.reason : "consent";
    const scopes = Array.isArray(card.scopes) ? card.scopes.filter((s: unknown): s is string => typeof s === "string") : [];
    const parameters = card.parameters && typeof card.parameters === "object" && !Array.isArray(card.parameters) ? (card.parameters as Record<string, unknown>) : {};
    const key = `${reason}:${scopes.join(" ")}:${JSON.stringify(parameters)}`;
    const collections = Array.isArray(card.collections) ? card.collections.filter((c: any) => c && typeof c.id === "string") : [];
    found.set(key, { key, reason, scopes, parameters, message: typeof card.message === "string" ? card.message : "", collections });
  }
  return [...found.values()];
}

/** What the button says and what the card asks, in words. */
export function needWords(need: GlobusNeed, then = "Then ask again in this chat."): { title: string; text: string; button: string } {
  const names = need.collections.map((c) => c.name || c.id);
  const what = names.length ? names.join(" and ") : "this collection";
  if (need.reason === "reconnect")
    return { title: "Connect Globus again", text: `Your Globus sign-in has ended. It was revoked, or not used for six months. ${then}`, button: "Connect again" };
  // Globus often asks for consent as a sign-in: only a sign-in it names a condition for
  // is about how the person signed in.
  const session = Object.keys(need.parameters).some((k) => k.startsWith("session_required_"));
  if (need.reason === "authorization" && (session || !need.scopes.length)) {
    const identity = "session_required_identities" in need.parameters || "session_required_single_domain" in need.parameters;
    return {
      title: "Sign in to Globus again",
      text: `Globus asks for a fresh sign-in${identity ? " with a particular identity" : ""} before Chat can use ${what}. ${then}`,
      button: "Continue to Globus",
    };
  }
  if (need.scopes.some((s) => s.endsWith("/https")))
    return { title: `Allow Chat to open files on ${what}`, text: `Chat can list and transfer files there already. Reading and writing a file takes your consent for this collection. ${then}`, button: "Continue to Globus" };
  return { title: `Allow Chat to reach ${what}`, text: `Globus asks for your consent before Chat can use this collection for you. ${then}`, button: "Continue to Globus" };
}

/** Why a transfer's card stops asking Chat, from an error answer: Globus taken off
 *  the server (feature_off), or no record of the transfer for this person, as for a reader of a shared chat (404).
 *  Null for an error that may pass, which is asked again later. */
export function goneWords(error: unknown): string | null {
  if (!(error instanceof ApiError)) return null;
  if (error.code === "feature_off") return `${error.message.replace(/\.$/, "")}. This card no longer follows the transfer.`;
  if (error.status === 404) return "Chat cannot follow this transfer for you, so this card shows what was last known.";
  return null;
}

/** How long a card waits before it asks again: ten seconds at first, then half as long again each time, at most a minute. */
export function nextDelay(previous: number | null): number {
  return previous == null ? 10_000 : Math.min(60_000, Math.round(previous * 1.5));
}

/** What a trip back from Globus says, by the `globus` it came back with. */
export function returnMessage(outcome: string | null): string | null {
  switch (outcome) {
    case "connected":
      return "Globus is connected";
    case "cancelled":
      return "Globus was not connected";
    case "expired":
      return "That Globus sign-in had expired. Try again.";
    case "failed":
      return "Globus could not be connected. Try again.";
    default:
      return null;
  }
}
