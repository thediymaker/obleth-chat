"use client";

// Administration › System › Source check: whether people can check a statement in a reply
// against the chat's sources, the model that reads the passages, and how many checks one
// person may start in a day. Endpoint in api/src/check/mod.rs.

import { toast } from "sonner";
import { CheckField, FormActions, FormError, Note, Pill, Section, TextField, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";
import { useModels } from "@/lib/queries";

export interface SourceCheckSettings {
  enabled: boolean;
  model: string | null;
  dailyLimit: number;
  gateway?: boolean;
  updatedAt?: string;
  error?: string;
}

/** What the form says, as the API takes it. */
export function sourceCheckBody(form: FormData): Pick<SourceCheckSettings, "enabled" | "model" | "dailyLimit"> {
  return {
    enabled: form.get("check-on") === "on",
    model: String(form.get("check-model") || "").trim() || null,
    dailyLimit: Number(form.get("check-daily")),
  };
}

export function SourceCheckCard({ check: c, onSaved }: { check: SourceCheckSettings; onSaved: (c: SourceCheckSettings) => void }) {
  const models = useModels();
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    onSaved(await api.request<SourceCheckSettings>("/api/admin/source-check", { method: "PUT", body: sourceCheckBody(form) }));
    toast("Source check saved");
  });
  return (
    <Section
      title="Source check"
      description="People can select a statement in a reply and press Check this. Chat looks for it in the chat’s own files, collections and research runs, never on the web. Quoted words and run numbers are checked by Chat itself, the words ignoring case, spacing and the styles of quotation marks, apostrophes and dashes; anything else is read by a model, and its reading is shown only beside a passage in which Chat found the words the model quotes."
      actions={<Pill tone={c.enabled ? "accent" : ""}>{c.enabled ? "On" : "Off"}</Pill>}
    >
      <form onSubmit={onSubmit} className="grid gap-4">
        <CheckField id="check-on" label="Offer Check this" defaultChecked={c.enabled} description="Turned off, the button goes away and checks already made still show." />
        <TextField
          id="check-model"
          label="Check model"
          maxLength={160}
          list="check-models"
          spellCheck={false}
          autoComplete="off"
          defaultValue={c.model || ""}
          help="The model that reads the passages found for a statement. Leave it empty to use the chat’s own model. Each check that needs a model is one short request, charged to the person who pressed the button."
        />
        <datalist id="check-models">
          {(models.data || [])
            .map((x) => x.id)
            .filter((id) => id && id !== "auto")
            .map((id) => (
              <option key={id} value={id} />
            ))}
        </datalist>
        <TextField
          id="check-daily"
          label="Checks started a day, for one person"
          type="number"
          min={1}
          max={10000}
          required
          defaultValue={c.dailyLimit}
          help="Checks count toward this when they start, including ones checked again. One check runs in a chat at a time."
        />
        {c.gateway === false && <Note>Checks ask models through the gateway; connect one first.</Note>}
        <FormError message={error} />
        <FormActions>
          <Button type="submit" disabled={busy}>
            Save
          </Button>
        </FormActions>
      </form>
    </Section>
  );
}
