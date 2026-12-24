"use client";

// Administration › System › Data retention: after how many days Chat deletes inactive
// chats, unused files and audit activity. Empty keeps everything, and any number is
// confirmed before it is saved.

import { toast } from "sonner";
import { FormError, Note, NumberRow, SaveRow, Section, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { when } from "@/lib/format";

export interface Retention {
  conversationDays: number | null;
  unusedFileDays: number | null;
  auditDays: number | null;
  lastRun?: string | { at?: string } | null;
}
export function retentionBody(form: FormData): Pick<Retention, "conversationDays" | "unusedFileDays" | "auditDays"> {
  const read = (id: string) => (String(form.get(id) ?? "").trim() ? Number(form.get(id)) : null);
  return { conversationDays: read("retention-conversations"), unusedFileDays: read("retention-files"), auditDays: read("retention-audit") };
}
/** "Inactive chats: delete after 365 days. Unused files: keep forever. …" */
export const retentionSummary = (body: ReturnType<typeof retentionBody>) =>
  (
    [
      ["Inactive chats", body.conversationDays],
      ["Unused files", body.unusedFileDays],
      ["Audit activity", body.auditDays],
    ] as const
  )
    .map(([label, days]) => `${label}: ${days == null ? "keep forever" : `delete after ${days} days`}`)
    .join(". ");

export function RetentionCard({ retention: r, onSaved, confirm }: { retention: Retention; onSaved: (r: Retention) => void; confirm: ReturnType<typeof useConfirm>["ask"] }) {
  const lastRun = typeof r.lastRun === "string" ? r.lastRun : r.lastRun?.at;
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    const body = retentionBody(form);
    const save = async () => {
      onSaved(await api.request<Retention>("/api/admin/retention", { method: "PATCH", body }));
      toast("Retention policy saved");
    };
    if (Object.values(body).some((v) => v != null))
      confirm({
        title: "Enable automatic deletion?",
        text: `${retentionSummary(body)}. This applies to all accounts and permanently deletes eligible data during scheduled cleanup. Backup retention is managed separately.`,
        label: "Apply deletion policy",
        action: save,
      });
    else await save();
  });
  return (
    <Section title="Data retention" description="Chat deletes nothing by itself unless you set a number of days here.">
      <form onSubmit={onSubmit} className="grid gap-3">
        <NumberRow
          id="retention-conversations"
          label="Inactive chats"
          unit="days"
          min={1}
          max={3650}
          step={1}
          placeholder="Never"
          defaultValue={r.conversationDays ?? ""}
          help="Chats with no recent activity, archived ones too. Active responses are excluded."
        />
        <NumberRow id="retention-files" label="Unused files" unit="days" min={1} max={3650} step={1} placeholder="Never" defaultValue={r.unusedFileDays ?? ""} help="Only uploads that no saved chat uses." />
        <NumberRow id="retention-audit" label="Audit activity" unit="days" min={30} max={3650} step={1} placeholder="Never" defaultValue={r.auditDays ?? ""} help="At least 30 days when set." />
        <Note className="rounded-md border border-amber/40 bg-amber/10 px-3 py-2 text-amber">
          Automatic deletion is permanent and applies to all accounts. Leave fields blank to keep data forever. Backup retention is managed separately.
        </Note>
        {lastRun && <Note>Last cleanup: {when(lastRun)}</Note>}
        <FormError message={error} />
        <SaveRow>
          <Button type="submit" disabled={busy}>
            Save
          </Button>
        </SaveRow>
      </form>
    </Section>
  );
}
