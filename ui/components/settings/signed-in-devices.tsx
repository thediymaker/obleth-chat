"use client";

// Settings › Personal › Security, Signed-in devices: the person's sign-ins, one row for
// each kind of browser, since every private window or cleared cookie leaves a sign-in
// behind until it ends. This one comes first; the others open to their single sign-ins.

import { ChevronDown, RefreshCw } from "lucide-react";
import { useId, useRef, useState } from "react";
import { toast } from "sonner";
import { ErrorBox, Loading } from "@/components/app-shell/page";
import { DangerButton, Note, Pill, useConfirm } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { browserName } from "@/lib/browser-name";
import { ago, count, when } from "@/lib/format";
import { cn } from "@/lib/utils";

export interface DeviceSession {
  id: string;
  current?: boolean;
  userAgent?: string;
  createdAt?: string;
  expiresAt?: string;
  /** To within ten minutes; none for one not used since the server began to note it. */
  lastUsedAt?: string | null;
}

/** A day, such as "Dec 21, 2026". */
const day = (value: string | null | undefined) => (value ? new Date(value).toLocaleDateString(undefined, { dateStyle: "medium" }) : "");
const IDLE_DAYS = 30;
const DAY = 86_400_000;
const lately = (s: DeviceSession) => new Date(s.lastUsedAt || s.createdAt || 0).getTime();
/** Not used for 30 days. One without a last use was not used since the server began to
 *  note it (`since`), whatever came before. */
export const isIdle = (s: DeviceSession, since?: string | null, now = Date.now()) => {
  const last = s.lastUsedAt || since;
  return !s.current && !!last && now - new Date(last).getTime() > IDLE_DAYS * DAY;
};

/** The sign-ins other than this one, by browser: the one used last comes first. */
export function byBrowser(sessions: DeviceSession[]) {
  const groups = new Map<string, DeviceSession[]>();
  for (const s of sessions.filter((s) => !s.current).sort((a, b) => lately(b) - lately(a))) {
    const name = browserName(s.userAgent) || "Unknown browser";
    groups.set(name, [...(groups.get(name) ?? []), s]);
  }
  return [...groups].map(([name, list]) => ({ name, list }));
}

/** When it was last used, or since when it was not; nothing on the first day of noting it. */
const used = (s: DeviceSession, since?: string | null) =>
  s.lastUsedAt ? `last used ${ago(s.lastUsedAt)}` : since && Date.now() - new Date(since).getTime() > DAY ? `not used since ${day(since)}` : "";
const made = (s: DeviceSession) => (s.createdAt ? `signed in ${day(s.createdAt)}` : "");
const line = (...parts: string[]) => {
  const text = parts.filter(Boolean).join(" · ");
  return text.charAt(0).toUpperCase() + text.slice(1);
};
const exact = (s: DeviceSession) => [s.userAgent, s.createdAt && `Signed in ${when(s.createdAt)}`, s.lastUsedAt && `Last used ${when(s.lastUsedAt)}`, s.expiresAt && `Ends ${when(s.expiresAt)}`].filter(Boolean).join("\n");

function Browser({ name, list, since, onSignOut }: { name: string; list: DeviceSession[]; since?: string | null; onSignOut: (sessions: DeviceSession[], name: string) => void }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const [last] = list;
  const several = list.length > 1;
  return (
    <li className="px-3 py-2.5">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <div className="min-w-0 grow basis-40">
          <h4 className="truncate text-md font-medium" title={several ? undefined : exact(last!)}>
            {name}
          </h4>
          <p className="text-xs text-muted-foreground">{several ? line(count(list.length, "sign-in"), used(last!, since)) : line(used(last!, since), made(last!))}</p>
        </div>
        <div className="flex gap-1.5">
          {several && (
            <Button size="xs" variant="ghost" aria-expanded={open} aria-controls={id} aria-label={`${open ? "Hide" : "Show"} the sign-ins of ${name}`} onClick={() => setOpen((v) => !v)}>
              {open ? "Hide" : "Show"} <ChevronDown className={cn("transition-transform", open && "rotate-180")} />
            </Button>
          )}
          <Button size="xs" variant="outline" aria-label={several ? `Sign out all ${list.length} of ${name}` : `Sign out ${name}`} onClick={() => onSignOut(list, name)}>
            {several ? "Sign out all" : "Sign out"}
          </Button>
        </div>
      </div>
      {several && open && (
        <ul id={id} aria-label={`Sign-ins of ${name}`} className="mt-2 max-h-64 divide-y divide-line-soft overflow-y-auto border-t border-line-soft">
          {list.map((s) => (
            <li key={s.id} className="flex items-center justify-between gap-3 py-1.5 pl-3 text-xs text-muted-foreground" title={exact(s)}>
              <span className="min-w-0">{line(used(s, since), made(s), s.expiresAt ? `ends ${day(s.expiresAt)}` : "")}</span>
              <Button size="xs" variant="ghost" aria-label={`Sign out ${name}, signed in ${when(s.createdAt)}`} onClick={() => onSignOut([s], name)}>
                Sign out
              </Button>
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

export function SignedInDevices({ sessions, since, idleDays, loading, error, onRefresh }: { sessions: DeviceSession[]; since?: string | null; /** After how many days unused one ends by itself; none when it only expires. */ idleDays?: number | null; loading: boolean; error: unknown; onRefresh: () => void }) {
  const confirm = useConfirm();
  const heading = useRef<HTMLHeadingElement>(null);
  const current = sessions.find((s) => s.current);
  const groups = byBrowser(sessions);
  const others = sessions.filter((s) => !s.current);
  const idle = others.filter((s) => isIdle(s, since));
  /** Asks, then ends them, with every API token made on them. */
  const end = (title: string, list: DeviceSession[] | null, done: string) =>
    confirm.ask({
      title,
      text: `${list?.length === 1 ? "It has to sign in again, and API tokens made on it stop working." : "They have to sign in again, and API tokens made on them stop working."}`,
      label: "Sign out",
      action: async () => {
        // One that has ended meanwhile is passed over, so a list that is out of date is no error.
        if (!list) await api.request("/api/auth/sessions/revoke-others", { method: "POST" });
        else await api.request("/api/auth/sessions/revoke", { method: "POST", body: { ids: list.map((s) => s.id) } });
        onRefresh();
        toast(done);
      },
      focusAfter: () => heading.current,
    });
  const signOut = (list: DeviceSession[], name: string) => {
    const all = groups.find((g) => g.name === name)?.list.length === list.length;
    if (list.length > 1) end(`Sign out all ${list.length} sign-ins of ${name}?`, list, `${list.length} sign-ins of ${name} ended`);
    else if (all) end(`Sign out ${name}?`, list, `${name} signed out`);
    // One of several: said by its date, since the others stay.
    else end(`Sign out the ${name} sign-in from ${day(list[0]!.createdAt)}?`, list, `1 sign-in of ${name} ended`);
  };
  return (
    <>
      {confirm.element}
      <div className="flex items-center justify-between gap-2 border-t pt-3">
        <h3 ref={heading} tabIndex={-1} className="text-md font-medium outline-none">
          Signed-in devices
        </h3>
        <Button size="sm" variant="ghost" onClick={onRefresh}>
          <RefreshCw /> Refresh
        </Button>
      </div>
      <ErrorBox compact error={error} onRetry={onRefresh} />
      {loading ? (
        <Loading compact label="Loading sessions…" />
      ) : !sessions.length ? (
        <Note>No sessions to display.</Note>
      ) : (
        <>
          <ul aria-label="Signed-in devices" className="divide-y rounded-md border">
            {current && (
              <li className="px-3 py-2.5">
                <h4 className="flex min-w-0 items-center gap-2 text-md font-medium" title={exact(current)}>
                  <span className="truncate">{browserName(current.userAgent) || "This browser"}</span> <Pill tone="accent">This device</Pill>
                </h4>
                <p className="text-xs text-muted-foreground">{line(made(current), current.expiresAt ? `ends ${day(current.expiresAt)}` : "")}</p>
              </li>
            )}
            {groups.map((g) => (
              <Browser key={g.name} name={g.name} list={g.list} since={since} onSignOut={signOut} />
            ))}
          </ul>
          {(others.length > groups.length || !!idleDays) && (
            <Note>
              {others.length > groups.length && "Every sign-in stays here until it ends or you sign it out. Private windows and cleared cookies leave one behind each time. "}
              {!!idleDays && `A sign-in not used for ${count(idleDays, "day")} ends by itself, unless an API token or a routine still needs it.`}
            </Note>
          )}
          {others.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {idle.length > 0 && idle.length < others.length && (
                <Button size="sm" variant="outline" onClick={() => end(`Sign out ${count(idle.length, "sign-in")} not used for ${IDLE_DAYS} days?`, idle, `${count(idle.length, "sign-in")} ended`)}>
                  Sign out {idle.length} not used for {IDLE_DAYS} days
                </Button>
              )}
              <DangerButton onClick={() => end("Sign out your other devices?", null, "Other devices signed out")}>Sign out other devices</DangerButton>
            </div>
          )}
        </>
      )}
    </>
  );
}
