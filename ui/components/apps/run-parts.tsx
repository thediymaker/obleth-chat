"use client";

// What the Try panel and an app's page both show of a run.

import { LoaderCircle } from "lucide-react";
import { NeedCard } from "@/components/chat/transfer-card";
import type { GlobusNeed } from "@/lib/chat/transfer-card";
import type { RunNow } from "./api";

/** How long something took: "80 ms", "12 s", "5 min", "2 h 10 min". */
export function took(ms: number | null | undefined): string {
  if (ms == null) return "";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const s = Math.round(ms / 1000);
  if (s < 90) return `${s} s`;
  const min = Math.round(s / 60);
  if (min < 90) return `${min} min`;
  return `${Math.floor(min / 60)} h${min % 60 ? ` ${min % 60} min` : ""}`;
}

/** The step a run is on, or what it waits for. */
export function RunNowLine({ now }: { now: RunNow | null | undefined }) {
  return (
    <div className="grid gap-2">
      <p role="status" className="flex items-center gap-2 text-sm text-text-2">
        <LoaderCircle className="size-3.5 shrink-0 animate-spin text-muted-foreground" aria-hidden="true" />
        <span className="min-w-0">
          {now?.title || "Working"}
          {now?.paused && <span className="block text-amber">Globus has stopped the transfer until you act there: {now.paused}. The run then goes on by itself.</span>}
          {now?.waiting && !now.need && <span className="block text-amber">Waiting to try again: {now.waiting}</span>}
        </span>
      </p>
      {now?.need && <NeedCard need={{ ...now.need, key: "run" } as GlobusNeed} then="The run then goes on by itself." />}
    </div>
  );
}
