"use client";

// Administration › System: a list of how this server runs, each item with its present
// state, and the chosen item's form beside it. The address names the item
// (?show=<id>). The guides for everything set where Chat runs are linked underneath.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Archive, ArrowLeft, ArrowLeftRight, BookOpen, Brain, CalendarClock, Check, Columns3, GitBranch, Info, Megaphone, MonitorSmartphone, NotebookPen, Quote, Search, Split } from "lucide-react";
import { useSearchParams } from "next/navigation";
import { useCallback, useEffect, useRef, useState } from "react";
import { ErrorBox, Loading } from "@/components/app-shell/page";
import { Section, useConfirm } from "@/components/manage/kit";
import { SettingsHeader } from "@/components/settings/settings-header";
import { SETTINGS } from "@/components/settings/settings-index";
import { useShowAgain } from "@/components/settings/shown-setting";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { api } from "@/lib/api";
import { useGithub } from "@/lib/code/github";
import { count } from "@/lib/format";
import { useGlobus } from "@/lib/globus";
import { useCapabilities, useFeature } from "@/lib/queries";
import { useSession, type Banner } from "@/lib/session";
import { cn } from "@/lib/utils";
import { AboutCard, type Health } from "./about-card";
import { BannerCard, type BannerSettings } from "./banner-card";
import { CompareCard, compareOn, type CompareSettings } from "./compare-card";
import { DecisionsCard, type Decisions } from "./decisions-card";
import { EmbeddingCard, type Embedding } from "./embedding-card";
import { GithubSetupCard } from "./github-card";
import { GlobusSetupCard } from "./globus-card";
import { LogCard, type LogSettings } from "./log-card";
import { MemoryCard, type MemorySettings } from "./memory-card";
import { NotebookCard, type NotebookSettings } from "./notebook-card";
import { RetentionCard, type Retention } from "./retention-card";
import { RoutinesCard, type RoutineSettings } from "./routines-card";
import { SignInsCard, type SignInSettings } from "./sign-ins-card";
import { SourceCheckCard, type SourceCheckSettings } from "./source-check-card";
import { SystemPanel } from "./system-panel";

const DOCS = "https://www.obleth.com/docs/run-chat";
/** The guides for what is set where Chat is deployed: name, page, what it covers. */
const GUIDES = [
  ["Gateway", "/connect-gateway", "Model access and inference through Obleth"],
  ["Sign-in", "/accounts", "Local accounts and single sign-on"],
  ["Knowledge", "/enable-knowledge", "Collections and saved items in S3"],
  ["Workspaces", "/enable-workspaces", "Linux workspaces and each person’s browser on Kubernetes"],
  ["Connections", "/enable-connections", "MCP servers, Slurm, Kubernetes and Globus"],
  ["Reverse proxies", "/reverse-proxies", "Client addresses and sign-in limits"],
  ["Operations", "/operations", "Health checks, metrics and backups"],
  ["Environment variables", "/environment-variables", "Every setting in one list"],
] as const;

/** What an item shows: its state in words on its row, and its form. */
interface Item {
  id: string;
  name: string;
  icon: typeof Info;
  state: string;
  on?: boolean;
  failed?: boolean;
  /** Changes when the saved settings do, so the form starts again from them. */
  saved?: string;
  form: () => React.ReactNode;
}

/** The item an address names; GitHub and Globus send people back with their own word. */
export function itemFrom(search: string) {
  const params = new URLSearchParams(search);
  return params.get("show") || (params.has("github") ? "github" : params.has("globus") ? "globus" : null);
}

/** The name of an item that this server may not list. */
const findName = (id: string) => SETTINGS.find((s) => s.href === `/settings/admin/system?show=${id}`)?.label;

/** Puts the item in the address, with no new history entry and no reload. */
function address(id: string | null) {
  const url = new URL(window.location.href);
  url.searchParams.delete("github");
  url.searchParams.delete("globus");
  if (id) url.searchParams.set("show", id);
  else url.searchParams.delete("show");
  window.history.replaceState(null, "", `${url.pathname}${url.search}${url.hash}`);
}

const wide = () => !!window.matchMedia?.("(min-width: 1024px)")?.matches;

const onOff = (on: boolean) => ({ state: on ? "On" : "Off", on });

export function SystemTab() {
  const queries = useQueryClient();
  const session = useSession();
  const knowledge = useFeature("knowledge");
  const connections = useFeature("connections");
  const capabilities = useCapabilities();
  const confirm = useConfirm();
  const retention = useQuery({ queryKey: ["admin", "retention"], queryFn: () => api.request<Retention>("/api/admin/retention") });
  const signIns = useQuery({ queryKey: ["admin", "sign-ins"], queryFn: () => api.request<SignInSettings>("/api/admin/sign-ins") });
  const embedding = useQuery({ queryKey: ["admin", "embedding"], queryFn: () => api.request<Embedding>("/api/admin/knowledge/embedding"), enabled: knowledge });
  const health = useQuery({ queryKey: ["admin", "health"], queryFn: () => api.request<Health>("/api/admin/health").catch(() => null) });
  const decisions = useQuery({ queryKey: ["admin", "decisions"], queryFn: () => api.request<Decisions>("/api/admin/decisions") });
  const memory = useQuery({ queryKey: ["admin", "memory"], queryFn: () => api.request<MemorySettings>("/api/admin/memory") });
  const compare = useQuery({ queryKey: ["admin", "compare"], queryFn: () => api.request<CompareSettings>("/api/admin/compare") });
  const notebook = useQuery({ queryKey: ["admin", "notebook"], queryFn: () => api.request<NotebookSettings>("/api/admin/notebook"), enabled: knowledge });
  const sourceCheck = useQuery({ queryKey: ["admin", "source-check"], queryFn: () => api.request<SourceCheckSettings>("/api/admin/source-check") });
  const banner = useQuery({ queryKey: ["admin", "banner"], queryFn: () => api.request<BannerSettings>("/api/admin/banner") });
  const log = useQuery({ queryKey: ["admin", "log"], queryFn: () => api.request<LogSettings>("/api/admin/log") });
  const routines = useQuery({ queryKey: ["admin", "routines"], queryFn: () => api.request<RoutineSettings>("/api/admin/routines") });
  const github = useGithub();
  const globus = useGlobus();

  // ---- Which item is shown ----

  const params = useSearchParams();
  const named = itemFrom(params ? params.toString() : typeof window === "undefined" ? "" : window.location.search);
  const [seen, setSeen] = useState(named);
  const [chosen, setChosen] = useState(named ?? "about");
  // On a narrow screen the list and the panel take turns.
  const [open, setOpen] = useState(!!named);
  const focus = useRef<"heading" | "row" | "undone" | "saved" | null>(named ? "heading" : null);
  if (named !== seen) {
    setSeen(named);
    if (named) setChosen(named);
    setOpen(!!named);
  }

  const page = useRef<HTMLDivElement>(null);
  const [filter, setFilter] = useState("");
  // Typing in the filter puts the list back while the address still names the item.
  useShowAgain(() => {
    if (!named) return;
    focus.current = "heading";
    setFilter("");
    setChosen(named);
    setOpen(true);
  });
  const [unsaved, setUnsaved] = useState<Record<string, boolean>>({});
  const [versions, setVersions] = useState<Record<string, number>>({});
  const onUnsaved = useCallback((id: string, value: boolean) => setUnsaved((old) => (!!old[id] === value ? old : { ...old, [id]: value })), []);
  /** Starts an item's form again from what is saved: after a save, and for Undo. */
  const renew = useCallback((id: string) => setVersions((old) => ({ ...old, [id]: (old[id] ?? 0) + 1 })), []);
  const undo = useCallback(
    (id: string) => {
      focus.current = "undone";
      renew(id);
    },
    [renew],
  );
  const saved = <T,>(id: string, key: string) => (value: T) => {
    queries.setQueryData(["admin", key], value);
    // The pressed button goes with the old form. Someone who moved on meanwhile stays there.
    const at = document.activeElement;
    const panel = page.current?.querySelector<HTMLElement>(`[data-panel="${id}"]`);
    if (panel && !panel.hidden && (!at || at === document.body || panel.contains(at))) focus.current = "saved";
    renew(id);
  };
  const feature = <T,>(id: string, key: string) => (value: T) => {
    saved<T>(id, key)(value);
    queries.invalidateQueries({ queryKey: ["capabilities"] });
  };

  // ---- The items ----

  /** An item whose settings come from one query: loading, failed, or ready. */
  function part<T>(
    base: Pick<Item, "id" | "name" | "icon">,
    query: { data?: T; error?: unknown; refetch: () => unknown },
    ready: (data: T) => Pick<Item, "state" | "on" | "saved" | "form">,
  ): Item {
    const data = query.data;
    // A look that fails later leaves the form, and what is typed in it, as it was.
    if (!data && query.error)
      return {
        ...base,
        state: "Could not load",
        failed: true,
        form: () => (
          <Section title={base.name}>
            <ErrorBox error={query.error} onRetry={() => query.refetch()} compact />
          </Section>
        ),
      };
    if (!data)
      return {
        ...base,
        state: "Loading…",
        form: () => (
          <Section title={base.name}>
            <Loading compact />
          </Section>
        ),
      };
    return { ...base, ...ready(data) };
  }

  const about: Item = {
    id: "about",
    name: "About",
    icon: Info,
    state: health.data?.about ? `v${health.data.about.version}` : health.isLoading ? "Loading…" : "Not readable",
    form: () =>
      health.data?.about ? (
        <AboutCard health={health.data} />
      ) : (
        <Section title="About">
          {health.isLoading ? (
            <Loading compact />
          ) : (
            <ErrorBox error="This server’s details could not be read." onRetry={() => health.refetch()} compact />
          )}
        </Section>
      ),
  };

  const groups: [string, (Item | false)[]][] = [
    [
      "Server",
      [
        about,
        part({ id: "banner", name: "Banner", icon: Megaphone }, banner, (b) => ({
          ...onOff(!!b.text),
          saved: JSON.stringify([b.text, b.link, b.tone, b.signedOut, b.dismissible]),
          form: () => (
            <BannerCard
              banner={b}
              onSaved={(value) => {
                saved<BannerSettings>("banner", "banner")(value);
                session.setBanner(value.text ? (value as Banner) : null);
              }}
            />
          ),
        })),
        part({ id: "retention", name: "Data retention", icon: Archive }, retention, (r) => {
          const days = [r.conversationDays, r.unusedFileDays, r.auditDays];
          const on = days.some((v) => v != null);
          return {
            state: on ? count(days.filter((v) => v != null).length, "limit") + " set" : "Keep everything",
            on,
            saved: JSON.stringify(days),
            form: () => <RetentionCard retention={r} onSaved={saved<Retention>("retention", "retention")} confirm={confirm.ask} />,
          };
        }),
        part({ id: "sign-ins", name: "Sign-ins", icon: MonitorSmartphone }, signIns, (s) => ({
          state: s.idleDays ? `End after ${count(s.idleDays, "day")} unused` : "Last until they expire",
          on: !!s.idleDays,
          saved: JSON.stringify([s.idleDays]),
          form: () => <SignInsCard signIns={s} onSaved={saved<SignInSettings>("sign-ins", "sign-ins")} />,
        })),
      ],
    ],
    [
      "Connected services",
      [
        // Listed only where this server keeps connections.
        connections &&
          github.data?.available !== false &&
          part({ id: "github", name: "GitHub", icon: GitBranch }, github, (g) => ({
            state: g.app ? "Registered" : "Not set up",
            on: !!g.app,
            form: () => <GithubSetupCard />,
          })),
        connections &&
          part({ id: "globus", name: "Globus", icon: ArrowLeftRight }, globus, (g) => ({
            state: g.configured ? `${count(g.people ?? 0, "person", "people")} connected` : "Not set up",
            on: g.configured,
            form: () => <GlobusSetupCard />,
          })),
      ],
    ],
    [
      "Search and checks",
      [
        knowledge &&
          part({ id: "search", name: "Knowledge search", icon: Search }, embedding, (e) => {
            const i = e.index;
            const pending = i.pendingDocuments + i.pendingSavedItems;
            return {
              state: pending ? `Indexing, ${count(pending, "item")} to do` : `${count(i.documents + i.savedItems, "item")} up to date`,
              on: !pending,
              saved: JSON.stringify(e.effective),
              form: () => <EmbeddingCard embedding={e} onSaved={saved<Embedding>("search", "embedding")} confirm={confirm.ask} />,
            };
          }),
        part({ id: "source", name: "Source check", icon: Quote }, sourceCheck, (c) => ({
          ...onOff(c.enabled),
          saved: JSON.stringify([c.enabled, c.model, c.dailyLimit]),
          form: () => <SourceCheckCard check={c} onSaved={feature<SourceCheckSettings>("source", "source-check")} />,
        })),
        part({ id: "decisions", name: "Decisions", icon: Split }, decisions, (d) => {
          const features = [d.checkRuns, d.checkTree, d.checkReports, d.pickSections, d.checkMemories, d.checkActions];
          const off = d.endpoint === "off";
          return {
            state: off ? "Off" : `${features.filter(Boolean).length} of ${features.length} on`,
            on: !off && features.some(Boolean),
            saved: JSON.stringify([d.endpoint, d.url, d.hasKey, d.keyUnreadable, d.model, features]),
            form: () => <DecisionsCard decisions={d} onSaved={saved<Decisions>("decisions", "decisions")} />,
          };
        }),
      ],
    ],
    [
      "Features people see",
      [
        part({ id: "memory", name: "Memory", icon: Brain }, memory, (m) => ({
          ...onOff(m.enabled),
          saved: JSON.stringify([m.enabled, m.defaultOn, m.model]),
          form: () => <MemoryCard memory={m} onSaved={feature<MemorySettings>("memory", "memory")} />,
        })),
        part({ id: "routines", name: "Routines", icon: CalendarClock }, routines, (r) => ({
          ...onOff(r.enabled),
          saved: JSON.stringify([r.enabled, r.minHours, r.maxDays, r.idleDays, r.perPerson, r.maxMinutes, r.atOnce]),
          form: () => <RoutinesCard routines={r} onSaved={feature<RoutineSettings>("routines", "routines")} />,
        })),
        part({ id: "log", name: "Project log", icon: NotebookPen }, log, (l) => ({
          ...onOff(l.enabled),
          saved: JSON.stringify([l.enabled, l.model]),
          form: () => <LogCard log={l} onSaved={feature<LogSettings>("log", "log")} />,
        })),
        knowledge &&
          part({ id: "notebook", name: "Notebook guides", icon: BookOpen }, notebook, (n) => ({
            state: n.model ? "On" : "No model chosen",
            on: !!n.model,
            saved: JSON.stringify([n.model]),
            form: () => <NotebookCard notebook={n} onSaved={saved<NotebookSettings>("notebook", "notebook")} />,
          })),
        part({ id: "compare", name: "Comparing answers", icon: Columns3 }, compare, (c) => ({
          ...onOff(compareOn(c)),
          saved: JSON.stringify([c.closeCall, c.closeGap, c.hard, c.sampleEvery, c.dailyLimit]),
          form: () => <CompareCard compare={c} onSaved={saved<CompareSettings>("compare", "compare")} />,
        })),
      ],
    ],
  ];
  const listed = groups.map(([group, items]) => [group, items.filter((i): i is Item => !!i)] as const);
  const items = listed.flatMap(([, list]) => list);
  // An item that is not on this server, or not yet known to be, shows About instead.
  const missing = !!capabilities.data && !github.isLoading && !items.some((i) => i.id === chosen);
  const current = items.some((i) => i.id === chosen) ? chosen : "about";

  const [visited, setVisited] = useState<string[]>([]);
  if (!visited.includes(current)) setVisited([...visited, current]);

  const words = filter.trim().toLowerCase();
  const shown = listed
    .map(([group, list]) => [group, list.filter((i) => !words || `${group} ${i.name} ${i.state}`.toLowerCase().includes(words))] as const)
    .filter(([, list]) => list.length);

  // On a narrow screen one side replaces the other, so focus follows. After a save or
  // Undo the form with the button is a new one, on every screen.
  useEffect(() => {
    const target = focus.current;
    if (!target) return;
    const element = page.current?.querySelector<HTMLElement>(target === "row" ? `[data-item="${current}"]` : `[data-panel="${current}"] h2`);
    // A named item may not be listed yet while the server's features load.
    if (!element || current !== chosen) return;
    focus.current = null;
    const renewed = target === "undone" || target === "saved";
    if (!renewed && wide()) return;
    if (target !== "row") element.tabIndex = -1;
    element.focus({ preventScroll: target === "saved" });
  });

  function choose(id: string) {
    focus.current = "heading";
    setChosen(id);
    setOpen(true);
    address(id);
  }
  function back() {
    focus.current = "row";
    setOpen(false);
    address(null);
  }

  return (
    <div ref={page}>
      {confirm.element}
      <SettingsHeader
        title="System"
        description="How this server runs. Pick a setting to change it."
        actions={
          <div className="relative w-64 max-w-full">
            <Search aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input
              type="search"
              aria-label="Filter this page"
              placeholder="Filter this page"
              value={filter}
              onChange={(e) => {
                setFilter(e.target.value);
                setOpen(false);
              }}
              className="pl-8"
            />
          </div>
        }
      />
      <div className="grid items-start gap-5 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
        <nav aria-label="System settings" className={cn("grid min-w-0 gap-3 rounded-lg border bg-card p-2", open && "max-lg:hidden")}>
          {shown.map(([group, list]) => (
            <div key={group}>
              <p id={`system-${group.replace(/\W+/g, "-")}`} className="px-3 py-2 text-xs font-medium text-muted-foreground">
                {group}
              </p>
              <ul aria-labelledby={`system-${group.replace(/\W+/g, "-")}`}>
                {list.map((i) => (
                  <li key={i.id}>
                    <button
                      type="button"
                      data-item={i.id}
                      aria-current={i.id === current ? "true" : undefined}
                      onClick={() => choose(i.id)}
                      className={cn("flex min-h-10 w-full items-center gap-3 rounded-md px-3 py-2 text-left hover:bg-accent", i.id === current && "bg-secondary")}
                    >
                      <i.icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                      <span className="min-w-0 grow text-md font-medium">{i.name}</span>
                      <span className="flex min-w-0 flex-wrap items-center justify-end gap-x-2 text-right text-xs">
                        {unsaved[i.id] && <span className="text-amber">Not saved yet</span>}
                        <span className={cn("flex items-center gap-1.5", i.failed ? "text-destructive-foreground" : i.on ? "text-foreground" : "text-muted-foreground")}>
                          {i.on && <Check aria-hidden className="size-3.5 text-success" />}
                          {i.state}
                        </span>
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          ))}
          {!shown.length && <p className="px-3 py-2 text-sm text-muted-foreground">Nothing on this page matches.</p>}
        </nav>
        <div className={cn("grid min-w-0 gap-3", !open && "max-lg:hidden")}>
          <Button type="button" variant="ghost" size="sm" className="justify-self-start lg:hidden" onClick={back}>
            <ArrowLeft /> All settings
          </Button>
          {missing && (
            <p role="status" className="rounded-lg border bg-card px-4 py-3 text-sm">
              {findName(chosen) ? `${findName(chosen)} is not available on this server.` : "That setting is not on this page."}
            </p>
          )}
          {items
            .filter((i) => i.id === current || visited.includes(i.id))
            .map((i) => (
              <SystemPanel key={i.id} id={i.id} hidden={i.id !== current} onUnsaved={onUnsaved} onUndo={undo}>
                <div key={`${i.saved ?? ""} ${versions[i.id] ?? 0}`}>{i.form()}</div>
              </SystemPanel>
            ))}
        </div>
      </div>
      <p className="mt-6 flex flex-wrap gap-x-4 gap-y-2 text-sm text-muted-foreground">
        <span>Everything else is set where Chat is deployed:</span>
        {GUIDES.map(([name, path, covers]) => (
          <a key={path} href={`${DOCS}${path}`} title={covers} target="_blank" rel="noopener" className="text-foreground underline underline-offset-2">
            {name}
          </a>
        ))}
      </p>
    </div>
  );
}
