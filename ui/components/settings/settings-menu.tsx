"use client";

// The settings menu, in the app sidebar's place on every /settings address: the way
// back to Chat, a field that finds a setting, then your own pages and, for
// administrators, Administration's.

import { ArrowLeft, Search, Shield } from "lucide-react";
import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";
import { useId, useState } from "react";
import { Input } from "@/components/ui/input";
import { useChatPage } from "@/lib/chat-page";
import { useCapabilities } from "@/lib/queries";
import { useSession } from "@/lib/session";
import { cn } from "@/lib/utils";
import { MENU, allowed, findSettings, menuHref, type MenuGroup, type Viewer } from "./settings-index";
import { showAgain } from "./shown-setting";

/** Asks the app shell to open the navigation drawer. */
export const OPEN_NAVIGATION_EVENT = "obleth:open-navigation";

/** Who is looking, for what the menu and its search may show. */
export function useViewer(): Viewer {
  const { isAdmin } = useSession();
  const { data } = useCapabilities();
  return { admin: isAdmin, features: data?.features ?? {} };
}

const row = "flex items-center gap-2.5 rounded-md px-3 py-[7px] text-base leading-[normal] text-muted-foreground transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground";

function Group({ group, viewer, current, onNavigate }: { group: MenuGroup; viewer: Viewer; current: string; onNavigate?: () => void }) {
  const id = useId();
  const pages = group.pages.filter((p) => allowed(p, viewer));
  return (
    <div role="group" aria-labelledby={id} className="grid gap-0.5 pt-3">
      <div id={id} className="px-3 pb-1 text-2xs text-muted-foreground">
        {group.label}
      </div>
      {pages.map(({ href, label, icon: Icon }) => (
        <Link key={href} href={href} onClick={onNavigate} aria-current={current === href ? "page" : undefined} className={cn(row, current === href && "bg-sidebar-accent text-sidebar-accent-foreground")}>
          <Icon className="size-4 shrink-0 opacity-80" />
          {label}
        </Link>
      ))}
    </div>
  );
}

/** `footer` is the bottom of the app sidebar: the profile menu and what sits with it. */
export function SettingsMenu({ onNavigate, footer }: { onNavigate?: () => void; footer?: React.ReactNode }) {
  const path = usePathname();
  const router = useRouter();
  const viewer = useViewer();
  const back = useChatPage();
  const [query, setQuery] = useState("");
  const current = menuHref(path);
  const results = findSettings(query, viewer);
  const leave = () => {
    setQuery("");
    onNavigate?.();
  };
  const show = (href: string) => {
    leave();
    showAgain(href);
  };
  const [own, ...administration] = MENU;
  return (
    <>
      <div className="-mx-2 flex h-14 shrink-0 items-center border-b border-sidebar-border px-2">
        <Link href={back} onClick={leave} className={cn(row, "text-md text-foreground")}>
          <ArrowLeft className="size-4 shrink-0" /> Back to Chat
        </Link>
      </div>
      <div className="relative mt-3 shrink-0">
        <Search aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input
          type="search"
          aria-label="Find a setting"
          placeholder="Find a setting"
          autoComplete="off"
          className="h-[34px] pl-8 text-md md:text-md"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
            if (e.key === "Escape") {
              e.preventDefault();
              setQuery("");
            } else if (e.key === "Enter" && results[0]) {
              e.preventDefault();
              router.push(results[0].href);
              show(results[0].href);
            }
          }}
        />
      </div>
      {/* As wide as the sidebar: the line over Administration reaches both edges without a scroll bar. */}
      <div className="-mx-2 min-h-0 flex-1 overflow-y-auto px-2 pb-3">
        {query.trim() ? (
          <div className="pt-3">
            <p role="status" className={results.length ? "sr-only" : "px-3 py-1.5 text-sm text-muted-foreground"}>
              {results.length ? `${results.length} found` : "Nothing found"}
            </p>
            <ul aria-label="Settings found" className="grid gap-0.5">
              {results.map((s) => (
                <li key={`${s.where} ${s.label}`}>
                  <Link href={s.href} onClick={() => show(s.href)} className={cn(row, "justify-between")}>
                    <span className="min-w-0 text-foreground">{s.label}</span>
                    <span className="shrink-0 text-2xs">{s.where}</span>
                  </Link>
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <nav aria-label="Settings">
            <Group group={own!} viewer={viewer} current={current} onNavigate={onNavigate} />
            {viewer.admin && (
              <>
                <div className="-mx-2 mt-3.5 flex items-center gap-2 border-t border-sidebar-border px-5 pt-3.5 text-md font-medium text-foreground">
                  <Shield aria-hidden className="size-3.5 shrink-0" /> Administration
                </div>
                {administration.map((group) => (
                  <Group key={group.label} group={group} viewer={viewer} current={current} onNavigate={onNavigate} />
                ))}
              </>
            )}
          </nav>
        )}
      </div>
      {footer}
    </>
  );
}
