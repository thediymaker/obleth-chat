"use client";

// What a routine may do without asking: the routine's page and a board's pickup dialog
// list its grants and remove them.

import { useQueryClient } from "@tanstack/react-query";
import { DangerButton, messageOf, Note, Section } from "@/components/manage/kit";
import { api } from "@/lib/api";
import { toast } from "sonner";
import { routineKeys, routinePath, type RoutineDetail, type RoutineGrant } from "./api";

/** The grants, each with Remove; `onChanged` hears the routine as saved. */
export function GrantList({ routineId, grants, onChanged }: { routineId: string; grants: RoutineGrant[]; onChanged?: (saved: RoutineDetail) => void }) {
  const client = useQueryClient();
  async function remove(connectionId: string, tool: string) {
    try {
      const saved = await api.request<RoutineDetail>(`${routinePath(routineId)}/grants`, { method: "DELETE", body: { connectionId, tool } });
      client.setQueryData(routineKeys.one(routineId), saved);
      onChanged?.(saved);
      toast("It asks again from the next run");
    } catch (e) {
      toast(messageOf(e));
    }
  }
  if (grants.length === 0) return <Note>Nothing yet. When a run stops for your say, choose Allow for this routine.</Note>;
  return (
    <ul className="grid">
      {grants.map((g) => (
        <li key={`${g.connectionId}/${g.tool}`} className="flex min-w-0 items-center gap-3 border-b border-line-soft py-2 last:border-b-0">
          <span className="grid min-w-0 grow">
            <span className="truncate text-md">{g.title || g.tool}</span>
            <span className="truncate text-xs text-muted-foreground">{g.connection}</span>
          </span>
          <DangerButton size="xs" onClick={() => remove(g.connectionId, g.tool)} aria-label={`Ask again before ${g.title || g.tool}`}>
            Remove
          </DangerButton>
        </li>
      ))}
    </ul>
  );
}

export const GRANTS_TEXT = "Tools its runs use without stopping for your say. A change that deletes or replaces something waits for you, even with Auto mode or a tool allowed for the run's chat, unless its connection is set not to ask before tools that may change things. Paper edits do not ask: each is saved as a version you can go back to.";

export function GrantsSection({ detail }: { detail: RoutineDetail }) {
  return (
    <Section title="May do without asking" description={GRANTS_TEXT}>
      <GrantList routineId={detail.routine.id} grants={detail.grants} />
    </Section>
  );
}
