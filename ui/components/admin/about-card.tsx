"use client";

// Administration › System › About: which Chat this is, and whether this replica runs
// workspaces. Read from GET /api/admin/health.

import { ExternalLink } from "lucide-react";
import { Section } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { when } from "@/lib/format";

export interface Health {
  workspaces?: { enabled: boolean; namespace?: string | null; browser?: boolean; off?: string | null };
  about?: {
    version: string;
    repository: string;
    migration?: { version: number; description: string } | null;
    buildMigration?: number | null;
    replica?: string;
    startedAt?: string;
    images?: { workspace?: string | null; browser?: string | null };
  };
}

/** Whether this replica runs workspaces, and if not, why. */
export function workspaceStatus(health: Health | null | undefined) {
  const w = health?.workspaces;
  if (!w) return "Linux workspaces and each person’s browser on Kubernetes";
  if (w.enabled) return `On, in namespace ${w.namespace}${w.browser ? ", with the browser" : ""}`;
  return `Off: ${w.off || "not set up"}`;
}

function Image({ value }: { value: string }) {
  const [name, digest] = value.split("@");
  return (
    <>
      <code title={value} className="font-mono text-sm">
        {name!.split("/").pop()}
      </code>
      {digest && <small className="ml-1.5 font-mono text-xs text-faint">{digest.slice(7, 19)}</small>}
    </>
  );
}

function Out({ href, label, children }: { href: string; label?: string; children: React.ReactNode }) {
  return (
    <Button variant="outline" size="sm" asChild>
      <a href={href} target="_blank" rel="noopener" aria-label={label}>
        <ExternalLink /> {children}
      </a>
    </Button>
  );
}

/** Which Chat this is: its version and source, the database's migrations, this replica and whether it runs workspaces. */
export function AboutCard({ health }: { health: Health | null | undefined }) {
  const a = health?.about;
  if (!a) return null;
  const tag = `v${a.version}`;
  const m = a.migration;
  const ahead = m && a.buildMigration != null && m.version > a.buildMigration;
  const rows: [string, React.ReactNode][] = [
    ["Version", <strong className="font-semibold">{tag}</strong>],
    [
      "Database",
      m ? (
        <>
          Migration {String(m.version).padStart(3, "0")}, {m.description}
          {ahead && <small className="text-xs text-faint"> · newer than this replica: another one runs a newer Chat</small>}
        </>
      ) : (
        "Not readable"
      ),
    ],
    ...(a.replica ? ([["This replica", <code className="font-mono text-sm">{a.replica}</code>]] as [string, React.ReactNode][]) : []),
    ["Started", when(a.startedAt)],
    ...(health.workspaces ? ([["Workspaces and the browser", workspaceStatus(health)]] as [string, React.ReactNode][]) : []),
    ...(a.images?.workspace ? ([["Workspace image", <Image value={a.images.workspace} />]] as [string, React.ReactNode][]) : []),
    ...(a.images?.browser ? ([["Browser image", <Image value={a.images.browser} />]] as [string, React.ReactNode][]) : []),
  ];
  return (
    <Section title="About" description="What is running, and since when.">
      <dl className="text-md">
        {rows.map(([k, v]) => (
          <div key={k} className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 border-t border-line-soft py-3">
            <dt className="text-muted-foreground">{k}</dt>
            <dd className="ml-auto min-w-0 text-right break-words [&_code]:break-all">{v}</dd>
          </div>
        ))}
      </dl>
      <div className="flex flex-wrap gap-2">
        <Out href={`${a.repository}/releases/tag/${tag}`}>Release notes</Out>
        <Out href={a.repository} label={`Source, ${a.repository.replace(/^https:\/\//, "")}`}>
          Source
        </Out>
      </div>
    </Section>
  );
}
