"use client";

// Administration › Workspaces: the slots and the pods open now, with what they use and a
// Stop button; the period's pod hours, busiest moment against the slots, starts that
// failed or were turned away and when each pod ran; how long starts took; and the
// settings in effect.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader, RefreshCw, X } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { EmptyState, ErrorBox, Loading } from "@/components/app-shell/page";
import { Button } from "@/components/ui/button";
import { TimeBars } from "@/components/manage/bar-chart";
import { INPUT, Legend, OUTPUT } from "@/components/manage/chart-legend";
import { Segmented } from "@/components/manage/usage-chart-parts";
import { Chips, Meter, Note, Pill, Quota, Section, displayName, td, th, useConfirm, type Tone } from "@/components/manage/kit";
import { SettingsHeader } from "@/components/settings/settings-header";
import { api } from "@/lib/api";
import { when, num, count, bytes } from "@/lib/format";
import { cn } from "@/lib/utils";
import { useKept } from "./state";
import { PodTimeline, ReadyTimes, TimelineKey } from "./workspace-timeline";
import { WORKSPACE_PERIODS, cores, hours, pointLabel, pointTip, quantity, since, until, type OpenPod, type PodCounts, type WorkspacesOverview } from "./workspaces";

const STATUS: Record<string, [string, Tone]> = { running: ["Running", "accent"], starting: ["Starting", ""], error: ["Failed", "danger"] };
type Metric = "hours" | "peak";
type Kind = OpenPod["kind"];
const CARD = "grid min-w-0 content-start gap-4 rounded-lg border bg-card p-4 sm:p-5 [&>*]:min-w-0";
/** Above this many, the slots are a meter instead of one box each. */
const BOXES = 32;

const color = (kind: Kind) => (kind === "browser" ? "var(--chart-3)" : "var(--chart-1)");
const kindName = (kind: Kind) => (kind === "browser" ? "Browser" : "Workspace");

/** One box per slot: taken ones filled by kind, a starting pod outlined with a spinner
 *  mark, and a failed pod, which holds no slot, as a cross in a free box. */
function Slots({ data, slots, used }: { data: WorkspacesOverview; slots: number; used: number }) {
  const ws = data.now?.workspaces || {};
  const br = data.now?.browsers || {};
  const many = (n: number | undefined, kind: Kind, state: "running" | "starting" | "error") => Array.from({ length: Number(n) || 0 }, () => ({ kind, state }));
  const taken = [...many(ws.running, "workspace", "running"), ...many(br.running, "browser", "running"), ...many(ws.starting, "workspace", "starting"), ...many(br.starting, "browser", "starting")].slice(0, slots);
  const broken = [...many(ws.error, "workspace", "error"), ...many(br.error, "browser", "error")];
  const boxes = Array.from({ length: slots }, (_, i) => taken[i] ?? broken[i - taken.length]);
  const columns = slots <= 8 ? slots : slots <= 16 ? 8 : 16;
  return (
    <div role="img" aria-label={`${num(used)} of ${num(slots)} pod slots in use`} className="grid gap-1.5" style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}>
      {boxes.map((box, i) => (
        <span
          key={i}
          data-box={box?.state ?? "free"}
          data-kind={box?.kind}
          title={box ? `${kindName(box.kind)}, ${STATUS[box.state]![0].toLowerCase()}` : "Free slot"}
          className={cn(
            "flex min-w-0 items-center justify-center overflow-hidden rounded-md",
            slots <= 8 ? "h-[34px]" : "h-5",
            !box && "border border-dashed border-line-strong",
            box?.state === "starting" && "border-2",
            box?.state === "error" && "border border-destructive text-destructive-foreground",
          )}
          style={box?.state === "running" ? { background: color(box.kind) } : box?.state === "starting" ? { borderColor: color(box.kind) } : undefined}
        >
          {box?.state === "starting" && <Loader aria-hidden className="size-3" />}
          {box?.state === "error" && <X aria-hidden className="size-3" />}
        </span>
      ))}
    </div>
  );
}

/** What is open, in words: "2 workspaces and 1 browser, for 2 people." */
function running(data: WorkspacesOverview) {
  const n = data.now || {};
  const ws = n.workspaces || {};
  const br = n.browsers || {};
  const sum = (s: PodCounts) => (Number(s.running) || 0) + (Number(s.starting) || 0);
  const kinds = [sum(ws) && count(sum(ws), "workspace", "workspaces"), sum(br) && count(sum(br), "browser", "browsers")].filter(Boolean).join(" and ");
  const people = new Set((data.open || []).filter((o) => o.status !== "error").map((o) => o.ownerId)).size;
  return kinds && `${kinds}${people ? `, for ${count(people, "person", "people")}` : ""}.`;
}

function Meters({ value, limit, format, label, kind }: { value: number | null | undefined; limit: number | null; format: (v: number) => string; label: string; kind: Kind }) {
  if (value == null) return <>—</>;
  return (
    <span className="grid min-w-20 gap-1.5">
      <span className="whitespace-nowrap">
        {format(value)}
        {limit ? <span className="text-muted-foreground"> of {format(limit)}</span> : null}
      </span>
      {limit ? <Meter value={value} max={limit} label={label} tone={kind === "browser" ? "gold" : "blue"} /> : null}
    </span>
  );
}

function OpenPods({ data, onStop }: { data: WorkspacesOverview; onStop: (o: OpenPod) => void }) {
  const l = data.limits || {};
  const millis = (v: string | undefined) => {
    const q = quantity(v);
    return q == null ? null : q * 1000;
  };
  return (
    <div role="region" aria-label="Open pods, scrolls sideways" tabIndex={0} className="relative overflow-x-auto">
      <table aria-label="Open pods" className="w-full min-w-[820px] text-left [&_td]:px-2 [&_th]:px-2">
        <thead className="border-b">
          <tr>
            {["Person", "Kind", "Status", "Last used", "Stops if unused", "CPU", "Memory", "Disk"].map((h) => (
              <th key={h} scope="col" className={th}>
                {h}
              </th>
            ))}
            <th scope="col" className={th}>
              <span className="sr-only">Stop</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {(data.open || []).map((o) => {
            const [label, tone] = STATUS[o.status] || [o.status, ""];
            const what = o.kind === "browser" ? `${count(o.chats, "chat", "chats")} with a tab` : `${count(o.chats, "chat", "chats")}${o.previews ? ` · ${count(o.previews, "preview", "previews")}` : ""}`;
            const name = displayName(o);
            return (
              <tr key={`${o.kind}-${o.ownerId}`} className="border-b border-line-soft last:border-0">
                <th scope="row" className={`${td} text-left font-normal whitespace-nowrap`}>
                  <strong className="block font-medium">{name}</strong>
                  <small className="text-xs text-muted-foreground">{o.username}</small>
                </th>
                <td className={td}>
                  <span className="flex items-center gap-2">
                    <i aria-hidden className="size-2.5 shrink-0 rounded-[3px]" style={{ background: color(o.kind) }} />
                    {kindName(o.kind)}
                  </span>
                  <small className="block text-xs whitespace-nowrap text-muted-foreground">{what}</small>
                </td>
                <td className={td}>
                  <Pill tone={tone}>{label}</Pill>
                  {o.status === "error" && (
                    <small className="mt-1 block max-w-40 truncate text-xs text-destructive-foreground" title={o.errorMessage || ""}>
                      {o.errorMessage || "Did not start"}
                    </small>
                  )}
                </td>
                <td className={`${td} text-sm whitespace-nowrap`}>
                  {since(o.lastUsedAt)}
                  <small className="block text-xs text-muted-foreground">started {since(o.startedAt)}</small>
                </td>
                <td className={`${td} text-sm whitespace-nowrap`}>{o.status === "running" ? until(o.stopsAt) : "—"}</td>
                <td className={td}>
                  <Meters value={o.cpuMillis} limit={millis(o.kind === "browser" ? l.browserCpu : l.cpu)} format={cores} label={`CPU of ${name}’s ${o.kind}`} kind={o.kind} />
                </td>
                <td className={td}>
                  <Meters value={o.memoryBytes} limit={quantity(o.kind === "browser" ? l.browserMemory : l.memory)} format={bytes} label={`Memory of ${name}’s ${o.kind}`} kind={o.kind} />
                </td>
                <td className={`${td} whitespace-nowrap`}>{o.diskBytes == null ? "—" : bytes(o.diskBytes)}</td>
                <td className={`${td} text-right`}>
                  <Button size="xs" variant="outline" onClick={() => onStop(o)} aria-label={`Stop ${name}’s ${o.kind}`}>
                    Stop
                  </Button>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** What is open now: the slots, the idle rule and the open pods. */
function Now({ data, onStop }: { data: WorkspacesOverview; onStop: (o: OpenPod) => void }) {
  const n = data.now || {};
  const used = Number(n.inUse) || 0;
  const slots = Number(data.slots) || 0;
  const idle = data.idleMinutes || {};
  const sum = (key: "starting" | "error") => (Number(n.workspaces?.[key]) || 0) + (Number(n.browsers?.[key]) || 0);
  const notes = [
    running(data),
    (sum("starting") > 0 || sum("error") > 0) && `${[sum("starting") && `${num(sum("starting"))} starting`, sum("error") && `${num(sum("error"))} failed`].filter(Boolean).join(", ")}.`,
    n.previews ? `${count(n.previews, "preview", "previews")} open.` : "",
    data.metrics && used > 0 ? `Using ${cores(n.cpuMillis)} of CPU and ${bytes(n.memoryBytes) || "—"} of memory now.` : "",
  ].filter(Boolean);
  const rule = data.browsers
    ? `A workspace stops after ${num(idle.workspace)} minutes without use, a browser after ${num(idle.browser)}. Files and browser profiles are kept.`
    : `A workspace stops after ${num(idle.workspace)} minutes without use. Files are kept. The browser is turned off.`;
  const heading = used ? `${num(used)} of ${num(slots)} slots in use` : `Nothing is running. ${slots === 1 ? "The one slot is free." : `All ${num(slots)} slots are free.`}`;
  return (
    <section className={CARD}>
      <div className="flex flex-wrap items-center gap-x-8 gap-y-4">
        <div className="min-w-0 flex-[1_1_16rem]">
          <h2 className="flex items-center gap-2.5 text-lg font-semibold">
            {used > 0 && <span aria-hidden className="size-2 shrink-0 rounded-full bg-signal" />}
            {heading}
          </h2>
          {notes.length > 0 && <p className="mt-1 text-sm text-muted-foreground">{notes.join(" ")}</p>}
          <p className="mt-1 text-sm text-muted-foreground">{rule}</p>
          {!data.metrics && <p className="mt-1 text-sm text-muted-foreground">Chat can’t read pod metrics, so CPU and memory are not shown.</p>}
        </div>
        <div className="grid min-w-0 flex-[1_1_21rem] gap-2">
          {slots > BOXES ? (
            <Quota value={Math.min(used, slots)} max={slots} label="Pods in use" caption={`${num(used)} of ${num(slots)}`} />
          ) : (
            <>
              <Slots data={data} slots={slots} used={used} />
              {used > 0 && (
                <Legend
                  items={[
                    { name: "Workspace", color: color("workspace") },
                    { name: "Browser", color: color("browser") },
                  ]}
                />
              )}
            </>
          )}
        </div>
      </div>
      {!!data.open?.length && <OpenPods data={data} onStop={onStop} />}
    </section>
  );
}

function Figures({ data, days }: { data: WorkspacesOverview; days: number }) {
  const t = data.history?.totals || ({} as NonNullable<NonNullable<WorkspacesOverview["history"]>["totals"]>);
  const people = count(t.people, "person", "people");
  const figures: [string, string, string][] = [
    ["Pod hours", hours((Number(t.workspaceHours) || 0) + (Number(t.browserHours) || 0)), `${hours(t.workspaceHours)} workspaces, ${hours(t.browserHours)} browsers`],
    ["Most at once", t.peak ? `${num(t.peak)} of ${num(data.slots)}` : "0", t.peakAt ? pointLabel(t.peakAt, days) : "No pod ran"],
    // Without the dots below, the typical start is said here.
    ["Starts", num(t.starts), !data.history?.ready && t.medianStartSeconds != null ? `${people}. Ready in ${num(t.medianStartSeconds)} s, typically` : people],
    ["Failed starts", num(t.failed), t.failed ? "Pods that did not start" : "Every pod came up"],
    ["Turned away", num(t.refused), t.refused ? "Every slot was in use" : "Nobody waited for a slot"],
  ];
  return (
    <dl className="grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-5">
      {figures.map(([name, value, note]) => (
        <div key={name} className="grid min-w-0 content-start gap-1">
          <dt className="text-sm text-muted-foreground">{name}</dt>
          <dd className="text-xl leading-tight font-semibold tabular-nums">{value}</dd>
          <dd className="text-xs text-muted-foreground">{note}</dd>
        </div>
      ))}
    </dl>
  );
}

function History({ data, days, metric, setMetric, now }: { data: WorkspacesOverview; days: number; metric: Metric; setMetric: (m: Metric) => void; now: number }) {
  const slots = Number(data.slots) || 0;
  // An older server sends no runs; the bars show the period then.
  const runs = days <= 7 ? data.history?.sessions : undefined;
  const series = (data.history?.series || []).map((p) => ({ ...p, label: pointLabel(p.at, days), ws: Number(p.workspaceHours) || 0, br: Number(p.browserHours) || 0, top: Number(p.peak) || 0 }));
  return (
    <Section
      title={days === 1 ? "Today" : `The last ${days} days`}
      description={runs ? "Each bar is one pod, from its start to its stop. Times are UTC." : "From each pod’s start and stop times. Times are UTC."}
      actions={
        runs ? (
          <TimelineKey runs={runs} />
        ) : (
          <Chips
            label="Show"
            options={[
              ["hours", "Pod hours"],
              ["peak", "Most at once"],
            ]}
            value={metric}
            onChange={setMetric}
          />
        )
      }
    >
      <Figures data={data} days={days} />
      {runs ? (
        <>
          <PodTimeline slots={slots} runs={runs} series={data.history?.series || []} start={data.start} now={now} />
          {data.history?.sessionsCut && <Note>Only the newest {num(runs.length)} pod runs are drawn. The figures and pod hours count all of them.</Note>}
        </>
      ) : (
        <>
          <Legend
            items={
              metric === "peak"
                ? [
                    { name: "Pods at once", color: INPUT },
                    { name: `Slots (${num(slots)})`, color: "var(--destructive)", dashed: true },
                  ]
                : [
                    { name: "Workspaces", color: INPUT },
                    { name: "Browsers", color: OUTPUT },
                  ]
            }
          />
          <TimeBars
            data={series}
            height={170}
            series={
              metric === "peak"
                ? [{ key: "top", name: "Pods at once", color: INPUT }]
                : [
                    { key: "ws", name: "Workspaces", color: INPUT },
                    { key: "br", name: "Browsers", color: OUTPUT },
                  ]
            }
            limit={metric === "peak" && slots ? { value: slots } : undefined}
            format={(v) => (metric === "peak" ? String(Math.round(v)) : hours(v))}
            label={`${metric === "peak" ? "Most pods at once" : "Pod hours"} per ${days === 1 ? "hour" : "day"}`}
            tip={(p) => pointTip(p, days)}
          />
        </>
      )}
      {data.recordedSince && data.start && new Date(data.recordedSince) > new Date(data.start) && <Note>Chat started keeping this history {when(data.recordedSince)}, so earlier days are empty.</Note>}
    </Section>
  );
}

/** A Kubernetes size as the rest of the page writes sizes: "8Gi" is "8 GB". */
const sizeWords = (size?: string | null) => size?.replace(/^([\d.]+)([KMGT])i$/, "$1 $2B") || "—";

function SettingsInEffect({ data }: { data: WorkspacesOverview }) {
  const l = data.limits || {};
  const rows: [string, string][] = [
    ["Who can use them", data.everyone ? "Everyone" : "Administrators only"],
    ["Pods at once", num(data.slots)],
    ["Each workspace", `${l.cpu || "—"} CPU, ${sizeWords(l.memory)} memory, ${sizeWords(l.disk)} of files`],
    ...(data.browsers ? ([["Each browser", `${l.browserCpu || "—"} CPU, ${sizeWords(l.browserMemory)} memory`]] as [string, string][]) : []),
  ];
  return (
    <Section title="Settings in effect" description="Set where Chat is deployed." className="flex-[1_1_20rem]">
      <dl>
        {rows.map(([name, value]) => (
          <div key={name} className="flex items-baseline justify-between gap-4 border-t border-line-soft py-2 text-sm">
            <dt className="text-muted-foreground">{name}</dt>
            <dd className="text-right">{value}</dd>
          </div>
        ))}
      </dl>
      {!data.metrics && <Note>CPU and memory need permission to read pod metrics in the workspace namespace (metrics.k8s.io, pods, get and list).</Note>}
    </Section>
  );
}

/** Everything under the heading, from one overview. `now` is when it was read. */
export function WorkspacesView({ data, days, metric, setMetric, onStop, now }: { data: WorkspacesOverview; days: number; metric: Metric; setMetric: (m: Metric) => void; onStop: (o: OpenPod) => void; now?: number }) {
  const [opened] = useState(() => Date.now());
  if (!data.enabled) return <EmptyState title="Workspaces are off" text={data.off || "Chat runs no workspace or browser pods."} />;
  return (
    <>
      <Now data={data} onStop={onStop} />
      {/* While another period loads, the figures shown are still the last one's. */}
      <History data={data} days={data.days ?? days} metric={metric} setMetric={setMetric} now={now || opened} />
      <div className="flex flex-wrap items-stretch gap-4">
        <ReadyTimes ready={data.history?.ready} className="flex-[1_1_24rem]" />
        <SettingsInEffect data={data} />
      </div>
    </>
  );
}

export function WorkspacesTab() {
  const queries = useQueryClient();
  const confirm = useConfirm();
  const [days, setDays] = useKept("workspaces.days", 7);
  const [metric, setMetric] = useKept<Metric>("workspaces.metric", "hours");
  const key = ["admin", "workspaces", days] as const;
  // What is open now changes, so the tab looks again every 30 seconds while shown.
  const overview = useQuery({
    queryKey: key,
    queryFn: () => api.request<WorkspacesOverview>(`/api/admin/workspaces?days=${days}`),
    refetchInterval: 30_000,
    placeholderData: (old) => old,
  });
  const stop = (o: OpenPod) =>
    confirm.ask({
      title: `Stop ${displayName(o)}’s ${o.kind}?`,
      text:
        o.kind === "browser"
          ? "The browser pod stops now. Their browser profile stays, and it starts again the next time they use it."
          : "The workspace pod stops now, along with any previews. Their files stay, and it starts again the next time they use it.",
      label: "Stop",
      action: async () => {
        await api.request("/api/admin/workspaces/stop", { method: "POST", body: { kind: o.kind, ownerId: o.ownerId } });
        await queries.invalidateQueries({ queryKey: ["admin", "workspaces"] });
        toast("Stopped");
      },
    });
  return (
    <div>
      {confirm.element}
      <SettingsHeader
        title="Workspaces"
        description="The pods people run code and browsers in."
        actions={
          <>
            <Segmented label="Period" options={WORKSPACE_PERIODS} value={days} onChange={setDays} />
            <Button size="sm" variant="outline" onClick={() => overview.refetch()}>
              <RefreshCw /> Refresh
            </Button>
          </>
        }
      />
      <div className="grid gap-4 [&>*]:min-w-0">
        <ErrorBox error={overview.error} onRetry={() => overview.refetch()} />
        {overview.data ? (
          <WorkspacesView data={overview.data} days={days} metric={metric} setMetric={setMetric} onStop={stop} now={overview.dataUpdatedAt} />
        ) : (
          !overview.error && <Loading label="Loading administration…" />
        )}
      </div>
    </div>
  );
}
