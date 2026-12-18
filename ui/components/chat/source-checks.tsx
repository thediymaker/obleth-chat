"use client";

// Source checks in a reply (lib/chat/checks.ts, api/src/check): the result of one, which
// opens beside its marked words, and the list of a reply's checks under it. Anyone who
// can read the chat sees them; its owner can check again, remove one, or ask the model
// to find sources when none backed it.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronDown, FileText, FlaskConical, Paperclip, RotateCcw, Search, Trash2 } from "lucide-react";
import { useState, useSyncExternalStore } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { messageOf } from "@/components/manage/kit";
import { api } from "@/lib/api";
import { askForSources, checksKey, checksPath, explanation, headline, inQuotes, placeOf, toneOf, type Check, type CheckFinding, type CheckTone } from "@/lib/chat/checks";
import type { Message } from "@/lib/chat/types";
import { cn } from "@/lib/utils";
import { useChatStore } from "./chat-provider";

interface ChecksPage {
  checks: Check[];
  mine: boolean;
}

/** A chat's checks; asked again every two seconds while one is running. */
export function useChecks(chatId: string | null | undefined) {
  return useQuery({
    queryKey: checksKey(chatId || ""),
    queryFn: () => api.request<ChecksPage>(checksPath(chatId!)),
    enabled: !!chatId,
    staleTime: 30_000,
    refetchInterval: (query) => (query.state.data?.checks?.some((c) => c.status === "running") ? 2000 : false),
  });
}

// ---- Which result is open ----

let openId: string | null = null;
const watchers = new Set<() => void>();
const subscribe = (watcher: () => void) => {
  watchers.add(watcher);
  return () => watchers.delete(watcher);
};
/** Opens a check's result beside its marked words; null closes it. */
export function openCheck(id: string | null) {
  openId = id;
  watchers.forEach((w) => w());
}
export const useOpenCheck = () =>
  useSyncExternalStore(
    subscribe,
    () => openId,
    () => null,
  );

/** Puts a check, new or changed, into the chat's list. */
export function keepCheck(queries: ReturnType<typeof useQueryClient>, chatId: string, check: Check) {
  queries.setQueryData<ChecksPage>(checksKey(chatId), (page) => {
    const checks = page?.checks || [];
    return { mine: page?.mine ?? true, checks: checks.some((c) => c.id === check.id) ? checks.map((c) => (c.id === check.id ? check : c)) : [...checks, check] };
  });
}

// ---- One result ----

const DOT: Record<CheckTone, string> = {
  now: "bg-signal",
  verified: "bg-success",
  reading: "bg-amber",
  none: "border border-faint bg-transparent",
};

function Dot({ tone }: { tone: CheckTone }) {
  return (
    <span className="relative mt-1.5 inline-flex size-2 shrink-0" aria-hidden="true">
      {tone === "now" && <span className="signal-pulse absolute inset-0 rounded-full bg-signal" />}
      <span className={cn("absolute inset-0 rounded-full", DOT[tone])} />
    </span>
  );
}

const SOURCE_ICON = { attachment: Paperclip, document: FileText, runs: FlaskConical };

function Passage({ f, tone }: { f: CheckFinding; tone: "verified" | "reading" }) {
  const Icon = SOURCE_ICON[f.source?.kind || "document"] || FileText;
  const place = placeOf(f.source);
  return (
    <figure className="min-w-0 rounded-md border bg-muted px-3 py-2" data-finding={f.kind}>
      <figcaption className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
        <Icon className="size-3.5 shrink-0" />
        <span className="min-w-0 truncate" title={f.source?.name}>
          {f.source?.name}
        </span>
        {place && <span className="max-w-[45%] shrink-0 truncate">· {place}</span>}
      </figcaption>
      <blockquote className="mt-1.5 max-h-44 overflow-y-auto text-sm leading-relaxed text-text-2 [overflow-wrap:anywhere]">
        {f.passage ? (
          <>
            {f.passage.before}
            <mark className={cn("rounded-sm px-0.5 text-foreground", tone === "verified" ? "bg-success/20" : "bg-amber/20")}>{f.passage.match}</mark>
            {f.passage.after}
          </>
        ) : (
          <mark className="rounded-sm bg-amber/20 px-0.5 text-foreground">{f.quote}</mark>
        )}
      </blockquote>
    </figure>
  );
}

function Finding({ f }: { f: CheckFinding }) {
  if (f.kind === "run") {
    const printed = (f.printed || []).map((p) => `run ${p.run} printed ${f.name} ${p.value}`).join(", ");
    return (
      <p className="rounded-md border bg-muted px-3 py-2 text-sm text-text-2" data-finding="run">
        {f.matches ? `${printed[0]?.toUpperCase()}${printed.slice(1)}. The reply says ${f.written}.` : f.problem}
      </p>
    );
  }
  if (f.kind === "quote" && !f.found)
    return (
      <p className="rounded-md border border-dashed px-3 py-2 text-sm text-text-2" data-finding="missing">
        “{f.quote}” <span className="text-muted-foreground">is not in this chat’s sources.</span>
      </p>
    );
  return <Passage f={f} tone={f.kind === "quote" ? "verified" : "reading"} />;
}

/** One check's result, with what it established and what it did not. `bare` leaves out
 *  the result in a few words and the statement, which a list row already shows. */
export function CheckResult({ check, chatId, mine, bare = false }: { check: Check; chatId: string; mine: boolean; bare?: boolean }) {
  const store = useChatStore();
  const queries = useQueryClient();
  const [busy, setBusy] = useState(false);
  const tone = toneOf(check);
  const findings = check.result?.findings || [];
  const searched = check.result?.searched || [];
  const unread = check.result?.unread || [];
  const reading = (check.outcome === "found" || check.outcome === "contradicted") && check.result?.reading;
  const nothing = check.status === "done" && (check.outcome === "no_sources" || check.outcome === "not_found" || check.outcome === "quote_missing");
  const act = async (work: () => Promise<void>) => {
    setBusy(true);
    try {
      await work();
    } catch (e) {
      toast(messageOf(e));
    } finally {
      setBusy(false);
    }
  };
  const again = () =>
    act(async () => {
      const r = await api.request<{ check: Check }>(`${checksPath(chatId)}/${encodeURIComponent(check.id)}/again`, { method: "POST" });
      keepCheck(queries, chatId, r.check);
    });
  const remove = () =>
    act(async () => {
      await api.request(`${checksPath(chatId)}/${encodeURIComponent(check.id)}`, { method: "DELETE" });
      openCheck(null);
      queries.setQueryData<ChecksPage>(checksKey(chatId), (page) => page && { ...page, checks: page.checks.filter((c) => c.id !== check.id) });
    });
  return (
    <div className="grid min-w-0 gap-2.5 text-sm" data-check-result={check.id} data-tone={tone}>
      <div className={cn("flex min-w-0 items-start gap-2.5", bare && "sr-only")}>
        <Dot tone={tone} />
        <div className="min-w-0 flex-1">
          <p className="font-medium text-foreground" role={tone === "now" ? "status" : undefined}>
            {headline(check)}
          </p>
          <p className="mt-0.5 line-clamp-3 text-text-2 [overflow-wrap:anywhere]">{inQuotes(check.statement)}</p>
        </div>
      </div>
      {findings.map((f, i) => (
        <Finding key={i} f={f} />
      ))}
      {reading && (
        <p className="text-text-2">
          <span className="text-muted-foreground">How the model read it: </span>
          {reading}
        </p>
      )}
      <p className="leading-normal text-muted-foreground">{explanation(check)}</p>
      {searched.length > 0 && check.outcome !== "no_sources" && (
        <p className="truncate text-xs text-faint" title={searched.join(", ")}>
          Checked against {searched.join(", ")}
        </p>
      )}
      {unread.length > 0 && (
        <p className="text-xs text-text-2 [overflow-wrap:anywhere]" data-unread>
          Could not be read, so not checked: {unread.join(", ")}
        </p>
      )}
      {mine && check.status !== "running" && (
        <div className="flex flex-wrap gap-1.5">
          {nothing && (
            <Button
              size="xs"
              variant="outline"
              disabled={busy || store.streaming}
              onClick={() => {
                openCheck(null);
                void store.say(chatId, askForSources(check.statement));
              }}
            >
              <Search /> Ask the model to find sources
            </Button>
          )}
          {store.feature("sourceCheck") && (
            <Button size="xs" variant="ghost" disabled={busy} onClick={again}>
              <RotateCcw /> Check again
            </Button>
          )}
          <Button size="xs" variant="ghost" disabled={busy} onClick={remove}>
            <Trash2 /> Remove
          </Button>
        </div>
      )}
    </div>
  );
}

// ---- Under a reply ----

/** The checks of one reply, each opening to its result. */
export function SourceChecks({ m }: { m: Message }) {
  const store = useChatStore();
  const chatId = store.active?.id;
  const checks = useChecks(m.role === "assistant" && m.id ? chatId : null);
  const [shown, setShown] = useState<string | null>(null);
  const mine = (checks.data?.checks || []).filter((c) => c.messageId === m.id);
  if (!chatId || !mine.length) return null;
  const owner = !!checks.data?.mine && !store.shared;
  return (
    <section className="mt-3 rounded-lg border bg-card" aria-label="Source checks">
      <ul className="divide-y">
        {mine.map((check) => {
          const tone = toneOf(check),
            open = shown === check.id;
          return (
            <li key={check.id} data-check-row={check.id}>
              <button type="button" aria-expanded={open} onClick={() => setShown(open ? null : check.id)} className="flex w-full min-w-0 items-start gap-2.5 px-3 py-2 text-left hover:bg-accent">
                <Dot tone={tone} />
                <span className="min-w-0 flex-1">
                  <span className="block text-sm font-medium text-foreground">{headline(check)}</span>
                  <span className="block truncate text-xs text-muted-foreground">{inQuotes(check.statement)}</span>
                </span>
                <ChevronDown className={cn("mt-1 size-4 shrink-0 text-muted-foreground transition-transform", open && "rotate-180")} />
              </button>
              {open && (
                <div className="border-t border-line-soft px-3 py-3">
                  <CheckResult check={check} chatId={chatId} mine={owner} bare />
                </div>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
