"use client";

// Chat's page for a preview's address. A preview opened in a tab without its cookie,
// or while its workspace sleeps, sends the browser here: Chat checks the person may
// see it (the owner, or anyone the chat is shared with), wakes the workspace, redeems
// a ticket for the cookie and goes back to the same page of the preview.

import Link from "next/link";
import { useEffect, useState } from "react";
import { ErrorBox } from "@/components/app-shell/page";
import { Brand } from "@/components/brand";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { enterPreview, previewByAddress } from "@/lib/workspace/preview-link";

/** How often to ask again while the workspace or its app starts, and for how long. */
const POLL_MS = 3000;
const GIVE_UP_MS = 5 * 60_000;
/** More trips back here than this within `LOOP_MS` means the cookie is not kept. */
const MAX_TRIPS = 3;
const LOOP_MS = 60_000;

type Phase = { kind: "opening" } | { kind: "starting" } | { kind: "failed"; error: unknown };

/** Counts this tab's recent trips through here for one preview, so a browser that
 * drops the preview's cookie stops here instead of going back and forth. */
function tooManyTrips(slug: string, now = Date.now()) {
  const key = `obleth-preview-trips:${slug}`;
  let trips: number[] = [];
  try {
    trips = (JSON.parse(sessionStorage.getItem(key) || "[]") as number[]).filter((at) => now - at < LOOP_MS);
    trips.push(now);
    sessionStorage.setItem(key, JSON.stringify(trips));
  } catch {
    // Without session storage there is no loop to detect; go on.
  }
  return trips.length > MAX_TRIPS;
}

export function PreviewOpener({ slug, path, query }: { slug: string; path: string | null; query: string | null }) {
  const [phase, setPhase] = useState<Phase>({ kind: "opening" });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let stopped = false;
    const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));
    (async () => {
      if (tooManyTrips(slug)) {
        throw new Error("The preview keeps sending you back here. Your browser may be blocking its cookie: allow cookies for this site, then try again.");
      }
      const started = Date.now();
      for (;;) {
        const link = await previewByAddress(api, slug, { path, query });
        if (stopped) return;
        if (link.running) {
          await enterPreview(link);
          if (!stopped) window.location.replace(link.url);
          return;
        }
        if (link.idle) {
          throw new Error("No app is running in this workspace. Its owner can start it from their chat.");
        }
        if (Date.now() - started > GIVE_UP_MS) {
          throw new Error("The app did not start. Its owner can open it from their chat to see what went wrong.");
        }
        setPhase({ kind: "starting" });
        await wait(POLL_MS);
        if (stopped) return;
      }
    })().catch((error) => {
      if (!stopped) setPhase({ kind: "failed", error });
    });
    return () => {
      stopped = true;
    };
  }, [slug, path, query, attempt]);

  return (
    <main className="grid min-h-dvh place-items-center bg-background px-4">
      <div className="grid w-full max-w-sm justify-items-center gap-5 text-center">
        <Brand />
        {phase.kind === "failed" ? (
          <div className="grid w-full gap-3">
            <ErrorBox error={phase.error} compact />
            <div className="flex justify-center gap-2">
              <Button
                size="sm"
                variant="outline"
                onClick={() => {
                  sessionStorage.removeItem(`obleth-preview-trips:${slug}`);
                  setPhase({ kind: "opening" });
                  setAttempt((n) => n + 1);
                }}
              >
                Try again
              </Button>
              <Button size="sm" variant="ghost" asChild>
                <Link href="/">Go to Chat</Link>
              </Button>
            </div>
          </div>
        ) : (
          <p role="status" className="flex items-center gap-2.5 text-sm text-muted-foreground">
            <span aria-hidden className="size-4 animate-spin rounded-full border-2 border-border border-t-foreground" />
            {phase.kind === "starting" ? "Starting the app. This can take a minute…" : "Opening the preview…"}
          </p>
        )}
      </div>
    </main>
  );
}
