"use client";

// Settings › Usage: the person's own requests and tokens over a period, by model and by
// day, when in the week they use Chat, and what is left of today's allowance.

import { useMemo, useState } from "react";
import { usePageChrome } from "@/components/app-shell/chrome";
import { ErrorBox, Loading } from "@/components/app-shell/page";
import { useKept } from "@/components/admin/state";
import { DataTable, Note, Quota, Section } from "@/components/manage/kit";
import { UsageChart, type UsageMetric, type UsageView } from "@/components/manage/usage-chart";
import { UsageHours } from "@/components/manage/usage-chart-hours";
import { Segmented, Trend } from "@/components/manage/usage-chart-parts";
import { ColorSlots, colorOf, seriesOf, type UsageSeries } from "@/components/manage/usage-colors";
import { periodName } from "@/components/manage/usage-scale";
import { SettingsHeader } from "@/components/settings/settings-header";
import { compact, count, num } from "@/lib/format";
import { useModels, useUsageOverview, type Model, type OwnUsageOverview } from "@/lib/queries";

const PERIODS = [
  [1, "Today"],
  [7, "7 days"],
  [30, "30 days"],
  [90, "90 days"],
] as const;

/** "87 replies, 71 follow-ups, 8 checks", from what the requests were for. */
export function requestsNote(byPurpose: OwnUsageOverview["byPurpose"]) {
  const of = (...names: string[]) => (byPurpose ?? []).filter((p) => names.includes(p.name)).reduce((n, p) => n + (Number(p.requests) || 0), 0);
  const all = (byPurpose ?? []).reduce((n, p) => n + (Number(p.requests) || 0), 0);
  const [replies, followUps, checks] = [of("chat"), of("follow_up"), of("check", "verdict")];
  const rest = all - replies - followUps - checks;
  return [replies && count(replies, "reply", "replies"), followUps && count(followUps, "follow-up"), checks && count(checks, "check"), rest && `${num(rest)} other`].filter(Boolean).join(", ");
}

function Allowance({ label, used, limit, value = used }: { label: string; used?: number; limit?: number | null; value?: number }) {
  return (
    <div className="grid gap-2">
      <div className="flex justify-between gap-3 text-base">
        <span>{label}</span>
        <span className="text-muted-foreground tabular-nums">
          <strong className="font-semibold text-foreground">{num(used)}</strong> {limit == null ? "no limit" : `of ${num(limit)}`}
        </span>
      </div>
      {!!limit && <Quota value={Number(value || 0)} max={Number(limit)} label={label} />}
    </div>
  );
}

function Today({ usage }: { usage: OwnUsageOverview }) {
  const today = usage.today || {};
  const limits = usage.limits || {};
  // Output held for replies being written counts against the allowance until they finish.
  const held = Number(today.reservedTokens) || 0;
  return (
    <Section title="Today" description="Starts again at 00:00 UTC.">
      <Allowance label="Requests" used={today.requests} limit={limits.dailyRequests} />
      <Allowance label="Tokens" used={today.totalTokens} limit={limits.dailyTokens} value={Number(today.totalTokens || 0) + held} />
      <Allowance label="Replies at once" used={today.activeGenerations} limit={limits.concurrentRequests || 12} />
      {held > 0 && <Note>{num(held)} output tokens are held for responses running now.</Note>}
    </Section>
  );
}

const modelName = (models: Model[], id: string | null) => (id === null ? "Earlier chats" : models.find((m) => m.id === id)?.name || id);

/** Every model by name, for someone who used more than the chart shows. */
function AllModels({ usage, days, series, models }: { usage: OwnUsageOverview; days: number; series: UsageSeries[]; models: Model[] }) {
  const list = usage.byModel ?? [];
  const used = series.reduce((n, s) => n + (s.other ? Number(s.split.other) || 0 : 1), 0);
  const right = "text-right tabular-nums";
  return (
    <Section title="Models" description={list.length < used ? `The ${list.length} you used most, of ${used}.` : `Every model you used ${days === 1 ? "today" : `over ${periodName(days)}`}.`}>
      <DataTable
        label="Models"
        minWidth="min-w-[560px]"
        empty="No models."
        columns={["Model", days === 1 ? "Today" : `Last ${days} days`, { head: "Tokens", className: right }, { head: "Requests", className: right }, { head: "Failed", className: right }]}
        rows={list.map((m) => ({
          key: m.name ?? "earlier",
          cells: [
            <span key="name" className="flex items-center gap-2 font-medium">
              <i aria-hidden className="size-2.5 shrink-0 rounded-[3px]" style={{ background: colorOf(series, m.name) }} />
              {modelName(models, m.name)}
            </span>,
            <Trend key="trend" values={m.trend} color={colorOf(series, m.name)} />,
            num(m.totalTokens),
            num(m.requests),
            num(m.errors),
          ],
        }))}
      />
    </Section>
  );
}

/** Everything under the heading, from one overview. */
export function OwnUsageView({ usage, days: asked, models }: { usage: OwnUsageOverview; days: number; models: Model[] }) {
  // The figures of the last period stay up while the next one loads, with its days.
  const days = Number(usage.days) || asked;
  const [metric, setMetric] = useKept<UsageMetric>("own-usage.metric", "tokens");
  const [view, setView] = useKept<UsageView>("own-usage.view", "bars");
  const [slots] = useState(() => new ColorSlots());
  const series = useMemo(
    () => seriesOf(usage.splits?.model, slots, (id) => modelName(models, id), ["model", "models"]),
    [usage.splits, slots, models],
  );
  const totals = usage.totals || {};
  const [errors, stopped, silent] = [Number(totals.errors) || 0, Number(totals.stopped) || 0, Number(totals.incompleteUsage) || 0];
  return (
    <div className="grid gap-5">
      <UsageChart
        tiles={[
          { id: "tokens", label: "Tokens", value: compact(totals.totalTokens), note: `${compact(totals.promptTokens)} read, ${compact(totals.completionTokens)} written` },
          { id: "requests", label: "Requests", value: num(totals.requests), note: requestsNote(usage.byPurpose) },
          { id: "failed", label: "Failed", value: num(errors), note: stopped ? `${num(stopped)} more stopped early, not failed` : "" },
        ]}
        metric={metric}
        flow={usage.perBucket}
        onMetric={setMetric}
        days={days}
        start={usage.start}
        series={series}
        most="Most used model"
        view={view}
        onView={setView}
        note={`Point at ${days === 1 ? "an hour" : "a day"} to see its models. ${days === 1 ? "Hours are" : "Days run"} in UTC.${silent ? ` ${count(silent, "request")} did not report ${silent === 1 ? "its" : "their"} tokens.` : ""}`}
      />
      <div className="grid gap-5 lg:grid-cols-[minmax(0,2fr)_minmax(270px,1fr)] [&>*]:min-w-0">
        <UsageHours hours={usage.hours} days={days} zone={usage.zone} />
        <Today usage={usage} />
      </div>
      {series.some((s) => s.other) && <AllModels usage={usage} days={days} series={series} models={models} />}
    </div>
  );
}

const NO_MODELS: Model[] = [];
export function UsagePage() {
  usePageChrome("Settings › Usage");
  const [days, setDays] = useKept<number>("own-usage.days", 30);
  const { data: models = NO_MODELS } = useModels();
  const usage = useUsageOverview(days);
  return (
    <div className="min-w-0">
      <SettingsHeader title="Your usage" description="What you used in Chat, as your providers report it." actions={<Segmented label="Period" options={PERIODS} value={days} onChange={setDays} />} />
      <ErrorBox error={usage.error} onRetry={() => usage.refetch()} />
      {usage.data ? <OwnUsageView usage={usage.data} days={days} models={models} /> : !usage.error && <Loading label="Loading your usage…" />}
    </div>
  );
}
