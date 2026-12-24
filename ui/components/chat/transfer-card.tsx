"use client";

// Globus transfers as cards in a reply. A step that started a transfer, or looked at
// one a chat started, leaves the transfer's record; the card shows it and, until the
// transfer ends, asks Chat how it is going: queued, moving with how much of the
// estimate has moved, needing the person, then how it ended. A step Globus turned
// down leaves a card that sends the person through Globus for what it needs.

import { ArrowRight, ExternalLink } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { globusNeeds, goneWords, needWords, nextDelay, transferCards, transferEnded, transferView, type GlobusNeed, type Transfer, type TransferRef, type TransferTone } from "@/lib/chat/transfer-card";
import type { Message } from "@/lib/chat/types";
import { cn } from "@/lib/utils";

// The accent is for a transfer that moves; a queued one is drawn, not lit.
const DOT: Record<TransferTone, string> = {
  moving: "bg-signal",
  trouble: "bg-amber",
  queued: "border border-dashed border-focus-border",
  needs: "bg-amber",
  done: "bg-focus-border",
  failed: "bg-destructive",
  cancelled: "bg-line-strong",
};
const STATE: Record<TransferTone, string> = {
  moving: "text-foreground",
  trouble: "text-amber",
  queued: "text-text-2",
  needs: "text-amber",
  done: "text-text-2",
  failed: "text-destructive-foreground",
  cancelled: "text-muted-foreground",
};

/** Follows a transfer until it ends: what the step left, then what Chat says now. An
 *  answer that Chat no longer has the transfer, as when Globus was taken off the
 *  server, stops it with the reason. */
function useTransfer(start: Transfer): { transfer: Transfer; problem: string } {
  const [transfer, setTransfer] = useState(start);
  const [problem, setProblem] = useState("");
  const [stopped, setStopped] = useState(false);
  const ended = transferEnded(transfer) || stopped;
  const delay = useRef<number | null>(null);
  useEffect(() => {
    if (ended) return;
    let gone = false;
    let timer: ReturnType<typeof setTimeout>;
    const ask = async () => {
      try {
        const answer = await api.request<{ card?: { transfer?: Transfer }; error?: string }>(`/api/globus/transfers/${encodeURIComponent(start.id)}`);
        if (gone) return;
        if (answer.card?.transfer) setTransfer((was) => ({ ...was, ...answer.card!.transfer! }));
        setProblem(answer.error || "");
      } catch (e) {
        if (gone) return;
        const gave = goneWords(e);
        if (gave) {
          setProblem(gave);
          setStopped(true);
          return;
        }
        setProblem((e as Error).message);
      }
      if (gone) return;
      delay.current = nextDelay(delay.current);
      timer = setTimeout(ask, delay.current);
    };
    delay.current = nextDelay(delay.current);
    timer = setTimeout(ask, delay.current);
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, [ended, start.id]);
  return { transfer, problem };
}

function Side({ label, name, path }: { label: string; name: string; path?: string }) {
  return (
    <div className="grid min-w-0 grid-cols-[2.75rem_minmax(0,1fr)] items-baseline gap-x-2">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="grid min-w-0 gap-0.5">
        <span className="truncate text-md font-medium" title={name}>
          {name}
        </span>
        {path && <span className="font-mono text-xs break-all text-text-2">{path}</span>}
      </dd>
    </div>
  );
}

export function TransferCard({ item }: { item: TransferRef }) {
  const { transfer, problem } = useTransfer(item.transfer);
  const view = transferView(transfer);
  const first = transfer.items?.[0];
  const more = Math.max(0, (transfer.itemCount ?? transfer.items?.length ?? 0) - 1);
  const name = transfer.label || "Transfer";
  return (
    <article className="min-w-0 rounded-lg border bg-card px-4 py-3" data-transfer-card={view.tone} aria-label={`Transfer ${name}: ${view.state}`}>
      <div className="flex items-center gap-2 text-2xs font-medium tracking-[.08em] text-muted-foreground uppercase">
        <span className="relative inline-flex size-2 shrink-0" aria-hidden="true">
          {view.tone === "moving" && <span className="signal-pulse absolute inset-0 rounded-full bg-signal" />}
          <span className={cn("absolute inset-0 rounded-full", DOT[view.tone])} />
        </span>
        <span className="min-w-0 flex-1 truncate">Transfer · Globus</span>
        <span className={cn("shrink-0 tracking-normal normal-case", STATE[view.tone])}>{view.state}</span>
      </div>
      <div className="mt-2 flex min-w-0 items-baseline gap-2">
        <strong className="min-w-0 truncate text-base leading-[normal] font-medium" title={name}>
          {name}
        </strong>
        <span className="shrink-0 font-mono text-xs text-muted-foreground" title={transfer.taskId}>
          {transfer.taskId.slice(0, 8)}
        </span>
      </div>
      <dl className="mt-2 grid gap-1.5">
        <Side label="From" name={transfer.source.name} path={first?.from} />
        <Side label="To" name={transfer.destination.name} path={first?.to} />
      </dl>
      {(view.tone === "moving" || view.tone === "trouble" || view.tone === "queued") && (
        <div
          className={cn("mt-2.5 h-1.5 overflow-hidden rounded-full", view.tone === "queued" ? "border border-dashed border-line-strong" : "bg-line-strong")}
          {...(view.share != null ? { role: "meter", "aria-label": "Data moved", "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": Math.round(view.share * 100) } : { "aria-hidden": true })}
        >
          {view.tone !== "queued" && (
            <div className={cn("h-full rounded-full", view.tone === "trouble" ? "bg-amber" : "bg-signal", view.share == null && "signal-breathe w-full opacity-40")} style={view.share != null ? { width: `${Math.max(2, view.share * 100)}%` } : undefined} />
          )}
        </div>
      )}
      {(view.why || problem) && (
        <p className={cn("mt-2 text-sm break-words", view.tone === "failed" ? "text-destructive-foreground" : "text-amber")}>
          {view.tone === "needs" ? "Stopped until you act on Globus: " : view.tone === "trouble" ? "Globus keeps retrying: " : ""}
          {view.why || problem}
        </p>
      )}
      {view.tone === "queued" && <p className="mt-2 text-sm text-muted-foreground">Globus runs three of your transfers at a time. This one starts when one ends.</p>}
      <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm leading-normal text-muted-foreground">
        {view.line && <span className="font-mono text-xs text-text-2 tabular-nums">{view.line}</span>}
        {view.rate && <span className="font-mono text-xs tabular-nums">{view.rate}</span>}
        {view.faults && <span>{view.faults}</span>}
        {more > 0 && <span>and {more} more item{more === 1 ? "" : "s"}</span>}
        <a href={transfer.link} target="_blank" rel="noopener noreferrer" className="ml-auto inline-flex shrink-0 items-center gap-1 hover:text-foreground">
          Open on Globus <ExternalLink className="size-3.5" />
        </a>
      </div>
    </article>
  );
}

/** Sends the person through Globus for what it asked, and back to this chat. */
export async function continueToGlobus(need: Pick<GlobusNeed, "scopes" | "parameters">) {
  try {
    const next = typeof window === "undefined" ? undefined : window.location.pathname;
    const answer = await api.request<{ url: string }>("/api/globus/connect", { method: "POST", body: { scopes: need.scopes, parameters: need.parameters, next } });
    window.location.assign(answer.url);
  } catch (e) {
    toast((e as Error).message);
  }
}

export function NeedCard({ need, then }: { need: GlobusNeed; then?: string }) {
  const words = needWords(need, then);
  const [going, setGoing] = useState(false);
  return (
    <article className="grid min-w-0 gap-2 rounded-lg border border-amber/40 bg-amber/[0.06] p-3.5" aria-label={words.title}>
      <span className="text-2xs font-medium tracking-[.08em] text-amber uppercase">Globus needs you</span>
      <strong className="text-base font-semibold break-words">{words.title}</strong>
      <p className="text-sm text-muted-foreground">{words.text}</p>
      {need.message && (
        <p className="border-l-2 border-line-strong pl-2.5 text-sm break-words text-text-2">
          <span className="text-muted-foreground">Globus says: </span>
          {need.message}
        </p>
      )}
      <div>
        <Button
          size="sm"
          disabled={going}
          onClick={async () => {
            setGoing(true);
            await continueToGlobus(need);
            setGoing(false);
          }}
        >
          {words.button} <ArrowRight />
        </Button>
      </div>
    </article>
  );
}

/** Every transfer this reply started or looked at, and all Globus needs from the person:
 *  any of them may need the person. */
export function TransferCards({ m }: { m: Message }) {
  const transfers = transferCards(m.activity);
  const needs = globusNeeds(m.activity);
  if (!transfers.length && !needs.length) return null;
  return (
    <>
      {transfers.length > 0 && (
        <div className={cn("grid gap-2", transfers.length > 1 && "min-[900px]:grid-cols-2")}>
          {transfers.map((item) => (
            <TransferCard key={item.key} item={item} />
          ))}
        </div>
      )}
      {needs.map((need) => (
        <NeedCard key={need.key} need={need} />
      ))}
    </>
  );
}
