"use client";

// Administration › Usage & limits: requests and tokens over a period, by model, by
// purpose and by person; what failed and what was only stopped; what the tokens went to
// (from Insights labels); who is at or near a daily limit; and the daily limits, for
// everyone and for one person.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleCheck, Info, SlidersHorizontal, TriangleAlert } from "lucide-react";
import Link from "next/link";
import { useMemo, useState } from "react";
import { toast } from "sonner";
import { EmptyState, ErrorBox, Loading } from "@/components/app-shell/page";
import { Button } from "@/components/ui/button";
import { Legend } from "@/components/manage/chart-legend";
import { UsageChart, type UsageMetric } from "@/components/manage/usage-chart";
import { Segmented, Trend } from "@/components/manage/usage-chart-parts";
import { ColorSlots, colorOf, seriesOf, type UsageSeries } from "@/components/manage/usage-colors";
import { CheckField, FormActions, FormDialog, FormError, Dropdown, Note, Pill, Quota, Section, TextField, displayName, td, th, useSubmit, SearchForm } from "@/components/manage/kit";
import { SettingsHeader } from "@/components/settings/settings-header";
import { api } from "@/lib/api";
import { ago, when, num, count, compact, PERIOD_DAYS } from "@/lib/format";
import { cn } from "@/lib/utils";
import { ChangeNote, GroupPicker, KindBar } from "./parts";
import { KINDS, change, kindColor, percent, share } from "./insights";
import { useKept } from "./state";
import {
  SORTS,
  SPLITS,
  USAGE_PERIODS,
  allowance,
  buckets,
  during,
  limitsLine,
  periodName,
  purposeCount,
  purposeName,
  purposeNotes,
  sortPeople,
  wholeSeries,
  type Limits,
  type Sort,
  type SplitBy,
  type UsageOverview,
  type UsagePerson,
} from "./usage";

export interface UsageState {
  days: number;
  group: string;
  model: string;
  query: string;
  sort: Sort;
  metric: UsageMetric;
  split: SplitBy;
}
interface Handlers {
  setDays: (d: number) => void;
  setGroup: (g: string) => void;
  setModel: (m: string) => void;
  setQuery: (q: string) => void;
  setSort: (s: Sort) => void;
  setMetric: (m: UsageMetric) => void;
  setSplit: (s: SplitBy) => void;
  editLimits: (userId?: string) => void;
}

/** How many rows of the Models table show before "Show more". */
const MODELS = 8;
const modelName = (name: string | null | undefined) => name || "Earlier chats";
const right = "text-right tabular-nums";

/** The group, the model and the period, beside the heading. */
function Controls({ data, state, on }: { data?: UsageOverview; state: UsageState; on: Handlers }) {
  const models = [...new Set([...(data?.models || []), ...(state.model ? [state.model] : [])])];
  return (
    <>
      <GroupPicker id="admin-usage-group" groups={data?.groups} value={state.group} onChange={on.setGroup} />
      {models.length > 0 && (
        <>
          <label className="sr-only" htmlFor="admin-usage-model">
            Model
          </label>
          <Dropdown id="admin-usage-model" value={state.model} onChange={(e) => on.setModel(e.target.value)} className="w-auto max-w-64 min-w-36 text-sm">
            <option value="">All models</option>
            {models.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </Dropdown>
        </>
      )}
      <Segmented label="Period" options={USAGE_PERIODS} value={state.days} onChange={on.setDays} />
    </>
  );
}

/** A table inside a card, scrolling sideways on a phone instead of the page. */
function CardTable({ children, className, ...rest }: React.ComponentProps<"table">) {
  return (
    <div className="relative -mx-3 min-w-0 overflow-x-auto">
      <table className={cn("w-full text-left", className)} {...rest}>
        {children}
      </table>
    </div>
  );
}
const headRow = "border-b";
const bodyRow = "border-b border-line-soft last:border-0";

/** "3 of 20" with a warning sign, or None. */
function FailedOf({ errors, requests }: { errors?: number; requests?: number }) {
  if (!Number(errors)) return <span className="text-muted-foreground">None</span>;
  return (
    <span className="inline-flex items-center gap-1.5 whitespace-nowrap text-destructive-foreground tabular-nums">
      <TriangleAlert aria-hidden className="size-3.5" />
      {num(errors)} of {num(requests)}
    </span>
  );
}

function Finding({ icon: Icon, tone, title, children }: { icon: React.ComponentType<{ className?: string }>; tone?: string; title: string; children?: React.ReactNode }) {
  return (
    <li className="flex gap-3 border-b border-line-soft pb-4 last:border-0 last:pb-0">
      <Icon aria-hidden className={cn("mt-0.5 size-[18px] shrink-0 text-muted-foreground", tone)} />
      <div className="grid min-w-0 gap-1.5">
        <h3 className="text-base font-medium break-words">{title}</h3>
        {children}
      </div>
    </li>
  );
}

/** What failed, by model and purpose, and what only stopped early. */
function NeedsLook({ data, days, model, on }: { data: UsageOverview; days: number; model: string; on: Handlers }) {
  const problems = data.problems || [];
  const errors = Number(data.totals?.errors) || 0;
  const stopped = Number(data.totals?.stopped) || 0;
  const by = (data.byPurpose || []).map((p) => ({ name: p.name, n: Number(p.stopped) || 0 })).filter((p) => p.n);
  const of = (name: string) => by.find((p) => p.name === name)?.n ?? 0;
  const [followUps, replies] = [of("follow_up"), of("chat")];
  const others = by.reduce((n, p) => n + p.n, 0) - followUps - replies;
  const why = [
    followUps && `${purposeCount(followUps, "follow_up")} gave way because the person sent their next message first.`,
    replies && `${purposeCount(replies, "chat")} stopped before ${replies === 1 ? "it was" : "they were"} finished.`,
    others > 0 && `${count(others, "other request")} ended before ${others === 1 ? "it was" : "they were"} finished.`,
  ].filter(Boolean);
  return (
    <Section title="What needs a look">
      <ul className="grid gap-4">
        {problems.map((p) => (
          <Finding key={`${p.model}:${p.purpose}`} icon={TriangleAlert} tone="text-destructive-foreground" title={`${purposeCount(p.errors, p.purpose)} failed on ${p.model || "an unnamed model"}`}>
            <Note>
              This model had {count(p.requests, "request")} in all {during(days)}.{p.lastAt ? ` The last failure was ${when(p.lastAt)}.` : ""}
            </Note>
            {p.model && p.model !== model && (
              <Button size="sm" variant="outline" className="mt-1 w-fit" onClick={() => on.setModel(p.model!)}>
                Show only this model
              </Button>
            )}
          </Finding>
        ))}
        {!problems.length &&
          (errors ? (
            <Finding icon={TriangleAlert} tone="text-destructive-foreground" title={`${count(errors, "request")} failed`}>
              <Note>Choose Failed above to see when, and on which models.</Note>
            </Finding>
          ) : (
            <Finding icon={CircleCheck} title={`Nothing failed ${during(days)}`} />
          ))}
        {stopped > 0 && (
          <Finding icon={Info} title={`${count(stopped, "request was", "requests were")} stopped, not failed`}>
            {why.length > 0 && <Note>{why.join(" ")}</Note>}
          </Finding>
        )}
      </ul>
    </Section>
  );
}

/** What requests were for, with bars by requests: tokens would hide the short ones. */
function Purposes({ data, series }: { data: UsageOverview; series: UsageSeries[] }) {
  const list = [...(data.byPurpose || [])].sort((a, b) => (Number(b.requests) || 0) - (Number(a.requests) || 0));
  const most = Math.max(1, ...list.map((r) => Number(r.requests) || 0));
  return (
    <Section title="What requests were for">
      {list.length ? (
        <>
          <ul className="grid gap-4">
            {list.map((r) => (
              <li key={r.name} className="grid gap-1.5">
                <div className="flex items-baseline justify-between gap-3 text-base">
                  <span className="min-w-0 truncate">{purposeName(r.name)}</span>
                  <span className="shrink-0 tabular-nums">
                    <strong className="font-semibold">{num(r.requests)}</strong> <span className="ml-1 text-muted-foreground">{compact(r.totalTokens)} tokens</span>
                  </span>
                </div>
                <span aria-hidden className="block h-2 overflow-hidden rounded-[3px] bg-secondary">
                  <span className="block h-full rounded-[3px]" style={{ width: `${((100 * (Number(r.requests) || 0)) / most).toFixed(1)}%`, background: colorOf(series, r.name) }} />
                </span>
                <small className="text-sm text-muted-foreground">
                  {count(r.people, "person", "people")}
                  {Number(r.errors) ? `, ${num(r.errors)} failed` : ""}
                </small>
              </li>
            ))}
          </ul>
          <Note>Bars show requests. {purposeNotes(list.map((r) => r.name)).join(" ")}</Note>
        </>
      ) : (
        <Note>Nothing yet.</Note>
      )}
    </Section>
  );
}

function Models({ data, days, model, series, on }: { data: UsageOverview; days: number; model: string; series: UsageSeries[]; on: Handlers }) {
  const [all, setAll] = useState(false);
  const list = data.byModel || [];
  const total = Number(data.totals?.totalTokens) || 0;
  const more = list.length - MODELS;
  return (
    <Section
      title="Models"
      description={model ? `Only ${model} is shown.` : "Pick a model to see only its use."}
      actions={
        model && (
          <Button size="sm" variant="outline" onClick={() => on.setModel("")}>
            Show all models
          </Button>
        )
      }
    >
      {list.length ? (
        <CardTable className="min-w-[680px]" aria-label="Models" data-testid="usage-models">
          <thead>
            <tr className={headRow}>
              <th className={th}>Model</th>
              <th className={th}>{days === 1 ? "Today" : `Last ${days} days`}</th>
              <th className={cn(th, right)}>Tokens</th>
              <th className={cn(th, right)}>Requests</th>
              <th className={cn(th, right)}>People</th>
              <th className={th}>Failed</th>
            </tr>
          </thead>
          <tbody>
            {(all ? list : list.slice(0, MODELS)).map((r) => (
              <tr key={r.name ?? "none"} className={bodyRow}>
                <td className={td}>
                  <span className="flex items-center gap-2 font-medium">
                    <i aria-hidden className="size-2.5 shrink-0 rounded-[3px]" style={{ background: colorOf(series, r.name) }} />
                    {r.name ? (
                      <button type="button" className="text-left underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring" title={r.name === model ? "Show all models" : "Show only this model"} onClick={() => on.setModel(r.name === model ? "" : r.name!)}>
                        {r.name}
                      </button>
                    ) : (
                      modelName(r.name)
                    )}
                  </span>
                </td>
                <td className={td}>
                  <Trend values={r.trend} color={colorOf(series, r.name)} />
                </td>
                <td className={cn(td, right)}>
                  {compact(r.totalTokens)} <span className="text-muted-foreground">{percent(share(r.totalTokens, total))}</span>
                </td>
                <td className={cn(td, right)}>{num(r.requests)}</td>
                <td className={cn(td, right)}>{num(r.people)}</td>
                <td className={td}>
                  <FailedOf errors={r.errors} requests={r.requests} />
                </td>
              </tr>
            ))}
          </tbody>
        </CardTable>
      ) : (
        <Note>Nothing yet.</Note>
      )}
      {more > 0 && (
        <Button size="sm" variant="outline" className="w-fit" aria-expanded={all} onClick={() => setAll((v) => !v)}>
          {all ? "Show fewer" : `Show ${more} more`}
        </Button>
      )}
    </Section>
  );
}

function Mix({ data, days }: { data: UsageOverview; days: number }) {
  const m = data.mix || {};
  const head = { title: "What the tokens went to", description: "Kind of use from Insights labels, by tokens." };
  if (!m.enabled)
    return (
      <Section {...head}>
        <Note>Turn on Insights to see whether tokens went to research, learning, work or play, for each model and for the people who use the most.</Note>
        <Button size="sm" variant="outline" className="w-fit" asChild>
          <Link href="/settings/admin/insights">Open Insights</Link>
        </Button>
      </Section>
    );
  if (m.tooFew)
    return (
      <Section {...head}>
        <Note>
          This group has labelled chats from {count(m.people, "person", "people")} {during(days)}. Kinds of use show from {m.minPeople} people, so nobody can be singled out.
        </Note>
      </Section>
    );
  if (!m.sessions)
    return (
      <Section {...head}>
        <Note>No chats from {periodName(days)} are labelled yet.</Note>
      </Section>
    );
  const Line = ({ label, note, kinds }: { label: string; note: string; kinds?: { name: string; tokens?: number }[] }) => (
    <li className="grid gap-1.5">
      <div className="flex flex-wrap items-baseline justify-between gap-2 text-sm">
        <span>{label}</span>
        <small className="text-xs text-muted-foreground">{note}</small>
      </div>
      <KindBar kinds={kinds} label={label} />
    </li>
  );
  return (
    <Section {...head} actions={<Legend className="gap-x-4 gap-y-1.5 text-sm text-foreground" items={KINDS.filter(([id]) => (m.kinds || []).some((k) => k.name === id)).map(([, name, color]) => ({ name, color: kindColor(color) }))} />}>
      <ul className="grid gap-3">
        <Line label="All labelled chats" note={`${count(m.sessions, "chat", "chats")} · ${count(m.people, "person", "people")}`} kinds={m.kinds} />
      </ul>
      <h3 className="text-md font-medium">By model</h3>
      <ul className="grid gap-3">
        {(m.byModel || []).map((r) => (
          <Line key={r.model ?? "none"} label={r.model || "Unknown model"} note={`${count(r.sessions, "chat", "chats")} · ${compact(r.tokens)} tokens`} kinds={r.kinds} />
        ))}
      </ul>
      {m.heavy ? (
        <>
          <h3 className="text-md font-medium">People who use the most</h3>
          <ul className="grid gap-3">
            <Line label={`The ${num(m.heavy.top.people)} who used the most`} note={`${percent(share(m.heavy.top.tokens, m.tokens))} of tokens`} kinds={m.heavy.top.kinds} />
            <Line label={`Everyone else (${num(m.heavy.rest.people)})`} note={`${percent(share(m.heavy.rest.tokens, m.tokens))} of tokens`} kinds={m.heavy.rest.kinds} />
          </ul>
        </>
      ) : (
        <Note>The split for the people who use the most shows once {num(2 * Number(m.minPeople || 0))} people have labelled chats.</Note>
      )}
      <Note>Counts chat replies in labelled chats only, by the model each chat used most, so totals differ from the figures above. No chat or person is shown.</Note>
    </Section>
  );
}

function Allowance({ person }: { person: UsagePerson }) {
  const a = allowance(person.today, person.limits);
  if (!a)
    return (
      <span className="grid gap-0.5">
        <span className="tabular-nums">{compact(person.today?.totalTokens)}</span> <small className="text-xs text-muted-foreground">No daily limit</small>
      </span>
    );
  const show = (n: number) => (a.what === "tokens" ? compact(n) : num(n));
  return (
    <span className="grid min-w-28 gap-1" data-level={a.level || undefined}>
      <Quota value={Math.min(a.used, a.limit)} max={a.limit} label={`Today’s ${a.what}`} />
      <small className="text-xs text-muted-foreground">
        {show(a.used)} / {show(a.limit)} {a.what}
      </small>
    </span>
  );
}

/** Who is at or near a daily limit now, whatever the period and the model above. */
function Limited({ data, on }: { data: UsageOverview; on: Handlers }) {
  if (!data.limited?.length) return null;
  return (
    <div className="grid gap-2">
      <h3 className="text-md font-medium">At or near a limit today</h3>
      <ul className="grid gap-2">
        {data.limited.map((p) => (
          <li key={p.id} className="flex items-center gap-3 rounded-md border px-3 py-2">
            <span className="grid min-w-0 grow">
              <span className="flex items-center gap-1.5">
                <strong className="truncate font-medium">{displayName(p)}</strong> {p.atLimit ? <Pill tone="danger">At limit</Pill> : <Pill tone="amber">Near limit</Pill>}
              </span>
              <small className="text-xs text-muted-foreground">{p.username}</small>
            </span>
            <Button size="xs" variant="outline" aria-label={`Limits for ${displayName(p)}`} onClick={() => on.editLimits(p.id)}>
              Limits
            </Button>
          </li>
        ))}
      </ul>
    </div>
  );
}

function People({ data, days, state, on }: { data: UsageOverview; days: number; state: UsageState; on: Handlers }) {
  const list = sortPeople(data.people || [], state.sort);
  const total = Number(data.totals?.totalTokens) || 0;
  return (
    <Section
      title="People"
      description={`Default limits: ${limitsLine(data.limits)}. Days start again at 00:00 UTC.${data.overrides ? ` ${count(data.overrides, "person has", "people have")} their own limits.` : ""}${data.limited?.length ? "" : " Nobody is near a daily limit today."}`}
      actions={
        <Button size="sm" variant="outline" onClick={() => on.editLimits()}>
          <SlidersHorizontal /> Edit default limits
        </Button>
      }
    >
      <Limited data={data} on={on} />
      <div className="flex flex-wrap items-center justify-between gap-3">
        <SearchForm id="usage-query" label="Search people" placeholder="Search people…" value={state.query} onSearch={on.setQuery} />
        <Segmented label="Sort people" options={SORTS} value={state.sort} onChange={on.setSort} />
      </div>
      {list.length ? (
        <CardTable className="min-w-[860px]" aria-label="People" data-testid="usage-people">
          <thead>
            <tr className={headRow}>
              <th className={th}>Person</th>
              <th className={th}>{days === 1 ? "By hour" : `Last ${days} days`}</th>
              <th className={cn(th, right)}>Tokens</th>
              <th className={cn(th, right)}>Requests</th>
              <th className={th}>Today</th>
              <th className={th}>Failed</th>
              <th className={th}>Last used</th>
              <th className={th}>
                <span className="sr-only">Limits</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {list.map((p) => (
              <tr key={p.id} className={bodyRow}>
                <td className={td}>
                  <span className="flex flex-wrap items-center gap-1.5">
                    <strong className="font-medium">{displayName(p)}</strong>
                    {p.enabled === false && <Pill>Disabled</Pill>}
                    {p.override && <Pill>Own limits</Pill>}
                  </span>
                  <small className="text-xs text-muted-foreground">{p.username}</small>
                </td>
                <td className={td}>
                  <Trend values={p.trend} />
                </td>
                <td className={cn(td, right)}>
                  {compact(p.totalTokens)} <span className="text-muted-foreground">{percent(share(p.totalTokens, total))}</span>
                </td>
                <td className={cn(td, right)}>{num(p.requests)}</td>
                <td className={td}>
                  <Allowance person={p} />
                </td>
                <td className={td}>
                  <FailedOf errors={p.errors} requests={p.requests} />
                </td>
                <td className={cn(td, "whitespace-nowrap")}>
                  <span title={when(p.lastActive)}>{ago(p.lastActive) || "—"}</span>
                </td>
                <td className={cn(td, "text-right")}>
                  <Button size="xs" variant="outline" aria-label={`Limits for ${displayName(p)}`} onClick={() => on.editLimits(p.id)}>
                    Limits
                  </Button>
                </td>
              </tr>
            ))}
          </tbody>
        </CardTable>
      ) : (
        <EmptyState title={state.query ? "No matching people" : "Nobody used Chat"} text={state.query ? "Try another username or display name." : `No requests ${during(days)}.`} />
      )}
      {data.hasMore && <Note>Showing the {num(list.length)} people who used the most tokens. Search to find someone else.</Note>}
    </Section>
  );
}

/** One memory of colors per kind of name, for as long as the page is open. */
const newSlots = () => ({ model: new ColorSlots(), purpose: new ColorSlots(), person: new ColorSlots() });

/** Everything under the heading, from one overview. */
export function UsageView({ data, state, on }: { data: UsageOverview; state: UsageState; on: Handlers }) {
  // The figures of the last period stay up while the next one loads, with its days.
  const days = Number(data.days) || state.days;
  const { model, metric, split } = state;
  const [slots] = useState(newSlots);
  const by = useMemo(
    () => ({
      model: seriesOf(data.splits?.model, slots.model, modelName, ["model", "models"]),
      purpose: seriesOf(data.splits?.purpose, slots.purpose, purposeName, ["purpose", "purposes"]),
      person: seriesOf(data.splits?.person, slots.person, (name) => name || "Unknown account", ["person", "people"]),
    }),
    [data.splits, slots],
  );
  const points = useMemo(() => buckets(data.series, days, data.start), [data.series, data.start, days]);
  const t = data.totals || {};
  const p = data.previous || {};
  const before = days === 1 ? "yesterday" : `the ${days} days before`;
  const running = Number(t.activeGenerations) || 0;
  return (
    <div className="grid gap-5">
      <UsageChart
        tiles={[
          {
            id: "tokens",
            label: "Tokens",
            value: compact(t.totalTokens),
            note: (
              <>
                <span className="block">
                  {compact(t.promptTokens)} read, {compact(t.completionTokens)} written
                </span>
                <ChangeNote change={change(t.totalTokens, p.totalTokens, days)} />
              </>
            ),
          },
          { id: "requests", label: "Requests", value: num(t.requests), note: <ChangeNote change={change(t.requests, p.requests, days)} /> },
          { id: "people", label: "People", value: num(t.people), note: <ChangeNote change={change(t.people, p.people, days)} /> },
          {
            id: "failed",
            label: "Failed",
            value: num(t.errors),
            // More failures are never good news, so this change has no green arrow.
            note: [t.requests ? `${percent(share(t.errors, t.requests))} of requests` : "", p.requests ? `${num(p.errors)} ${days === 1 ? before : `in ${before}`}` : ""].filter(Boolean).join(", "),
          },
        ]}
        metric={metric}
        flow={data.perBucket}
        onMetric={on.setMetric}
        days={days}
        start={data.start}
        series={data.splits?.[split] ? by[split] : wholeSeries(points)}
        people={{ counts: points.map((b) => b.people), total: Number(t.people) || 0, series: by.person }}
        most={split === "model" ? "Most used model" : split === "purpose" ? "Mostly for" : "Used most by"}
        controls={
          <>
            <span className="text-md text-muted-foreground">Split by</span>
            <Segmented
              label="Split by"
              options={SPLITS}
              value={metric === "people" ? null : split}
              onChange={(s) => {
                on.setSplit(s);
                // People are counted, not split: choosing a split goes back to tokens.
                if (metric === "people") on.setMetric("tokens");
              }}
            />
          </>
        }
        note={`Point at ${days === 1 ? "an hour" : "a day"} to see what it was made of. ${days === 1 ? "Hours are" : "Days run"} in UTC, and tokens are as providers report them.${model ? ` Only ${model} is counted.` : ""}${t.incompleteUsage ? ` ${count(t.incompleteUsage, "request")} did not report usage.` : ""}${running ? ` ${count(running, "reply is", "replies are")} being written now.` : ""}`}
      />
      <div className="grid gap-5 lg:grid-cols-2 [&>*]:min-w-0">
        <NeedsLook data={data} days={days} model={model} on={on} />
        <Purposes data={data} series={by.purpose} />
      </div>
      <Models data={data} days={days} model={model} series={by.model} on={on} />
      <Mix data={data} days={days} />
      <People data={data} days={days} state={state} on={on} />
    </div>
  );
}

interface LimitsResponse {
  limits?: Limits;
  overrides?: { userId: string; limits: Limits }[];
}

/** The limits form's body (admin.js submit for admin-limits-form). */
export function limitsBody(form: FormData, userId: string | null) {
  const body: Record<string, number | null> = {};
  for (const [name, key] of [
    ["requests", "dailyRequests"],
    ["tokens", "dailyTokens"],
    ["concurrent", "concurrentRequests"],
  ] as const) {
    const value = String(form.get(`limit-${name}`) ?? "");
    if (userId && name !== "concurrent" && form.get(`limit-${name}-unlimited`) === "on") body[key] = null;
    else if (value) body[key] = Number(value);
    else if (!userId && name !== "concurrent") body[key] = null;
  }
  return body;
}

function LimitsDialog({ userId, person, data, onClose, onSaved }: { userId: string | null; person?: UsagePerson; data?: LimitsResponse; onClose: () => void; onSaved: () => void }) {
  const limits: Limits = (userId ? data?.overrides?.find((o) => o.userId === userId)?.limits : data?.limits) || {};
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    await api.request(`/api/admin/limits${userId ? `/${encodeURIComponent(userId)}` : ""}`, { method: userId ? "PUT" : "PATCH", body: limitsBody(form, userId) });
    onSaved();
    toast("Usage limits saved");
  });
  const placeholder = userId ? "Inherit the default" : "Unlimited";
  return (
    <FormDialog open onOpenChange={(o) => !o && onClose()} title={userId ? `Limits for ${displayName(person)}` : "Default limits"}>
      <form onSubmit={onSubmit} className="grid gap-4">
        <Note>{userId ? "Leave a field blank to use the default limits." : "Leave daily limits blank for unlimited usage."} Concurrent responses must be between 1 and 32.</Note>
        <TextField id="limit-requests" label="Requests per day" type="number" min={1} max={1000000} placeholder={placeholder} defaultValue={limits.dailyRequests ?? ""} />
        {userId && <CheckField id="limit-requests-unlimited" label="Unlimited daily requests" defaultChecked={Object.hasOwn(limits, "dailyRequests") && limits.dailyRequests === null} />}
        <TextField id="limit-tokens" label="Tokens per day" type="number" min={1} max={1000000000} placeholder={placeholder} defaultValue={limits.dailyTokens ?? ""} />
        {userId && <CheckField id="limit-tokens-unlimited" label="Unlimited daily tokens" defaultChecked={Object.hasOwn(limits, "dailyTokens") && limits.dailyTokens === null} />}
        <TextField id="limit-concurrent" label="Concurrent responses" type="number" min={1} max={32} placeholder="Inherit the default" required={!userId} defaultValue={limits.concurrentRequests ?? ""} />
        <Note>Token allowances include reported usage and reserved output tokens for active responses.</Note>
        <FormError message={error} />
        <FormActions>
          {userId && (
            <Button
              type="button"
              variant="ghost"
              onClick={async () => {
                try {
                  await api.request(`/api/admin/limits/${encodeURIComponent(userId)}`, { method: "DELETE" });
                  onSaved();
                  toast("Account uses the default limits");
                } catch (e) {
                  toast((e as Error).message);
                }
              }}
            >
              Remove all overrides
            </Button>
          )}
          <Button type="submit" disabled={busy}>
            Save limits
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}

export function UsageTab() {
  const queries = useQueryClient();
  const [days, setDays] = useKept<number>("usage.days", PERIOD_DAYS);
  const [group, setGroup] = useKept("usage.group", "");
  const [model, setModel] = useKept("usage.model", "");
  const [query, setQuery] = useKept("usage.query", "");
  const [sort, setSort] = useKept<Sort>("usage.sort", "totalTokens");
  const [metric, setMetric] = useKept<UsageMetric>("usage.metric", "tokens");
  const [split, setSplit] = useKept<SplitBy>("usage.split", "model");
  const [limitsFor, setLimitsFor] = useState<string | null | undefined>(undefined);
  const params = new URLSearchParams({ days: String(days) });
  if (group) params.set("group", group);
  if (model) params.set("model", model);
  if (query) params.set("q", query);
  const overview = useQuery({
    queryKey: ["admin", "usage", String(params)],
    // A filter chosen meanwhile gives up this one's place in the server's line.
    queryFn: ({ signal }) => api.request<UsageOverview>(`/api/admin/usage/overview?${params}`, { signal }),
    placeholderData: (old) => old,
    // On a large server this reads for a while, and one that took too long does so again.
    retry: false,
  });
  const limits = useQuery({ queryKey: ["admin", "limits"], queryFn: () => api.request<LimitsResponse>("/api/admin/limits") });
  const state: UsageState = { days, group, model, query, sort, metric, split };
  const on: Handlers = { setDays, setGroup, setModel, setQuery, setSort, setMetric, setSplit, editLimits: (id) => setLimitsFor(id ?? null) };
  const data = overview.data;
  const people = [...(data?.people || []), ...(data?.limited || [])];
  return (
    <div className="min-w-0">
      <SettingsHeader title="Usage & limits" description="What everyone used, and who is near a limit." actions={<Controls data={data} state={state} on={on} />} />
      <ErrorBox
        error={overview.error || limits.error}
        onRetry={() => {
          overview.refetch();
          limits.refetch();
        }}
      />
      {data ? <UsageView data={data} state={state} on={on} /> : !overview.error && <Loading label="Loading administration…" />}
      {limitsFor !== undefined && (
        <LimitsDialog
          userId={limitsFor}
          person={people.find((p) => p.id === limitsFor)}
          data={limits.data}
          onClose={() => setLimitsFor(undefined)}
          onSaved={() => {
            setLimitsFor(undefined);
            queries.invalidateQueries({ queryKey: ["admin", "usage"] });
            queries.invalidateQueries({ queryKey: ["admin", "limits"] });
          }}
        />
      )}
    </div>
  );
}
