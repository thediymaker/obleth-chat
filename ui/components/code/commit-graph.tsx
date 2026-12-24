"use client";

// A project's history as a graph: each commit a dot in its lane, with the lines to
// the commits it grew from, and labels where something stands — main, the linked
// branch on GitHub, each chat's last Sync. The lanes come from lib/code/graph.

import Link from "next/link";
import { memo, useMemo } from "react";
import { Pill } from "@/components/manage/kit";
import { type GraphRow, graphRows, graphWidth } from "@/lib/code/graph";
import { type CommitEntry, codeHref, short } from "@/lib/code/model";
import { ago } from "@/lib/format";
import { cn } from "@/lib/utils";

/** Something that stands at a commit. */
export interface GraphLabel {
  text: string;
  title?: string;
  /** The linked branch on GitHub, shown in blue. */
  github?: boolean;
}

const LANE = 14;
const ROW = 44;
const MID = ROW / 2;
/** Past this many lanes the graph is cut off at the side, so the list stays readable. */
const MAX_LANES = 8;
/** Lane colours, all from the theme; the first lane is the project's own line. */
const TONES = ["text-muted-foreground", "text-blue", "text-amber", "text-success"];
const tone = (lane: number) => TONES[lane % TONES.length]!;
const x = (lane: number) => lane * LANE + LANE / 2;

/** One row of the graph: the lines that cross it and the commit's dot. */
const Lanes = memo(function Lanes({ row, width, merge }: { row: GraphRow; width: number; merge: boolean }) {
  return (
    <svg width={Math.min(width, MAX_LANES) * LANE} height={ROW} viewBox={`0 0 ${Math.min(width, MAX_LANES) * LANE} ${ROW}`} className="shrink-0 overflow-hidden" aria-hidden fill="none" strokeWidth={1.5} strokeLinecap="round">
      {row.through.map((lane) => (
        <path key={`t${lane}`} d={`M${x(lane)} 0V${ROW}`} stroke="currentColor" className={tone(lane)} />
      ))}
      {row.from.map((lane) => (
        <path key={`f${lane}`} d={lane === row.lane ? `M${x(lane)} 0V${MID}` : `M${x(lane)} 0C${x(lane)} ${MID * 0.7} ${x(row.lane)} ${MID * 0.3} ${x(row.lane)} ${MID}`} stroke="currentColor" className={tone(lane)} />
      ))}
      {row.to.map((lane) => (
        <path key={`p${lane}`} d={lane === row.lane ? `M${x(lane)} ${MID}V${ROW}` : `M${x(row.lane)} ${MID}C${x(row.lane)} ${MID * 1.7} ${x(lane)} ${MID * 1.3} ${x(lane)} ${ROW}`} stroke="currentColor" className={tone(lane)} />
      ))}
      <circle cx={x(row.lane)} cy={MID} r={merge ? 3.5 : 4} stroke="currentColor" fill={merge ? "var(--card)" : "currentColor"} className={tone(row.lane)} />
    </svg>
  );
});

export function CommitGraph({ projectId, commits, selected = "", labels }: { projectId: string; commits: CommitEntry[]; selected?: string; labels?: Map<string, GraphLabel[]> }) {
  const rows = useMemo(() => graphRows(commits), [commits]);
  const width = graphWidth(rows);
  return (
    <ol aria-label="Commits">
      {commits.map((e, i) => {
        const at = labels?.get(e.sha) ?? [];
        const merge = (e.parents?.length || 0) > 1;
        return (
          <li key={e.sha}>
            <Link
              href={codeHref(projectId, { view: "history", sha: e.sha })}
              prefetch={false}
              aria-current={selected === e.sha ? "page" : undefined}
              className={cn("flex items-center gap-2 rounded-md pr-2 hover:bg-accent", selected === e.sha && "bg-secondary")}
              style={{ height: ROW }}
            >
              <Lanes row={rows[i]!} width={width} merge={merge} />
              <span className="min-w-0 flex-1">
                <span className="flex min-w-0 items-center gap-1.5">
                  <span className="truncate text-md">{e.subject}</span>
                  {at.slice(0, 3).map((l) => (
                    <Pill key={l.text} title={l.title} className={cn(l.github && "border-blue/30 bg-blue/10 text-blue")}>
                      {l.text}
                    </Pill>
                  ))}
                  {at.length > 3 && <Pill title={at.slice(3).map((l) => l.text).join(", ")}>+{at.length - 3}</Pill>}
                </span>
                <small className="block truncate text-xs text-muted-foreground">
                  {e.author} · {ago(e.time, Date.now(), { seconds: true })}
                  {merge ? " · combined two lines of work" : ""}
                  {e.chat ? ` · ${e.chat.readable ? e.chat.title || "chat" : `${e.chat.ownerName}’s chat`}` : ""}
                </small>
              </span>
              <code className="shrink-0 font-mono text-xs text-faint">{short(e.sha)}</code>
            </Link>
          </li>
        );
      })}
    </ol>
  );
}

/** The labels of a history: main at its tip, GitHub where the linked branch stands,
 *  and each chat where it last synced. */
export function graphLabels({
  main,
  github,
  chats,
}: {
  main?: string | null;
  github?: { sha?: string | null; repository: string; branch: string } | null;
  chats?: { tip?: string | null; name: string }[];
}): Map<string, GraphLabel[]> {
  const labels = new Map<string, GraphLabel[]>();
  const add = (sha: string | null | undefined, label: GraphLabel) => {
    if (!sha) return;
    labels.set(sha, [...(labels.get(sha) ?? []), label]);
  };
  add(main, { text: "main", title: "The project’s latest code" });
  if (github) add(github.sha, { text: "GitHub", github: true, title: `${github.repository}, branch ${github.branch}, as last seen` });
  for (const chat of chats ?? []) add(chat.tip, { text: chat.name, title: `${chat.name} last synced here` });
  return labels;
}
