"use client";

// Administration › System › Decisions: where Chat's yes/no and pick-one questions go,
// with which model, and which features ask them.

import { useState } from "react";
import { toast } from "sonner";
import { Columns, FormError, SaveRow, Section, SelectField, SwitchRow, TextField, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api";

export interface Decisions {
  error?: string;
  endpoint: "gateway" | "custom" | "off";
  url?: string | null;
  hasKey?: boolean;
  keyUnreadable?: boolean;
  canStoreKey?: boolean;
  model?: string | null;
  models?: string[];
  checkRuns?: boolean;
  checkTree?: boolean;
  checkReports?: boolean;
  pickSections?: boolean;
  checkMemories?: boolean;
  checkActions?: boolean;
  gateway?: boolean;
}
export const decisionsUsage = (endpoint: string) =>
  ({
    gateway: "Questions go to the gateway as the person they are for, so they count toward that person’s usage and limits.",
    custom: "Questions go with this endpoint’s key, so their usage counts against the key, not against people.",
    off: "Nothing is asked. Features that use decisions run without them.",
  })[endpoint] || "";

/** The form as a settings change. The URL and key count only for another endpoint, and a blank key keeps the saved one. */
export function decisionsBody(form: FormData) {
  const on = (name: string) => form.get(name) === "on";
  const body: Record<string, unknown> = {
    endpoint: String(form.get("decisions-endpoint") || ""),
    model: String(form.get("decisions-model") || "").trim() || null,
    checkRuns: on("decisions-check-runs"),
    checkTree: on("decisions-check-tree"),
    checkReports: on("decisions-check-reports"),
    pickSections: on("decisions-pick-sections"),
    checkMemories: on("decisions-check-memories"),
    checkActions: on("decisions-check-actions"),
  };
  if (body.endpoint !== "custom") return body;
  const url = String(form.get("decisions-url") || "").trim();
  const key = String(form.get("decisions-key") || "").trim();
  if (url) body.url = url;
  if (key) body.key = key;
  else if (on("decisions-remove-key")) body.key = null;
  return body;
}
/** What Check found, in one sentence. */
export function checkResult(r: { ok: boolean; model?: string; yes?: number; ms?: number; error?: string }) {
  const who = r.model || "The endpoint";
  const yes = Math.round((r.yes || 0) * 100);
  return !r.ok
    ? `No answer: ${r.error}`
    : (r.yes || 0) >= 0.5
      ? `Working. ${who} answered a sample true statement correctly (${yes}% yes) in ${r.ms} ms.`
      : `${who} answered a sample true statement wrongly (${yes}% yes). Try another model.`;
}

export function DecisionsCard({ decisions: d, onSaved }: { decisions: Decisions; onSaved: (d: Decisions) => void }) {
  const [endpoint, setEndpoint] = useState(d.endpoint);
  const [result, setResult] = useState("");
  const form = useSubmit(async (values) => {
    onSaved(await api.request<Decisions>("/api/admin/decisions", { method: "PATCH", body: decisionsBody(values) }));
    toast("Decisions saved");
  });
  const keyHelp = d.keyUnreadable
    ? "The saved key can’t be read because this server’s secret key changed. Enter it again."
    : d.hasKey
      ? "A key is saved. Leave this blank to keep it."
      : d.canStoreKey
        ? "Sent as a bearer token. Leave blank if the endpoint needs none."
        : "Saving a key needs OBLETH_CHAT_SECRET_KEY_FILE, which encrypts it.";
  async function check(button: HTMLButtonElement) {
    const f = button.form;
    if (!f) return;
    setResult("Asking…");
    try {
      setResult(checkResult(await api.request("/api/admin/decisions/check", { method: "POST", body: decisionsBody(new FormData(f)) })));
    } catch (e) {
      setResult(`No answer: ${(e as Error).message}`);
    }
  }
  return (
    <Section
      title="Decisions"
      description="Short yes/no and pick-one questions Chat asks a model, such as whether a research run really tested its idea or a report matches its runs. Chat asks them in the verdicts format, so your gateway or any service that speaks it can answer. When decisions are off or fail, work goes on without them."
    >
      <form onSubmit={form.onSubmit} className="grid gap-4">
        <Columns>
          <SelectField
            id="decisions-endpoint"
            label="Ask"
            value={endpoint}
            onChange={(e) => setEndpoint(e.target.value as Decisions["endpoint"])}
            help={decisionsUsage(endpoint)}
            options={[
              ["gateway", "This gateway"],
              ["custom", "Another endpoint"],
              ["off", "Off"],
            ]}
          />
          <TextField
            id="decisions-model"
            label="Model"
            maxLength={160}
            list="decisions-models"
            placeholder="The endpoint’s default"
            spellCheck={false}
            autoComplete="off"
            defaultValue={d.model || ""}
            help="Leave blank to let the endpoint choose. The model must return token probabilities (logprobs): most self-hosted servers do, and many hosted APIs don’t."
          />
        </Columns>
        <datalist id="decisions-models">
          {(d.models || []).map((id) => (
            <option key={id} value={id} />
          ))}
        </datalist>
        <div className="grid gap-4" hidden={endpoint !== "custom"} data-testid="decisions-custom">
          <TextField
            id="decisions-url"
            label="Endpoint URL"
            type="url"
            maxLength={2048}
            placeholder="https://decisions.example.com"
            spellCheck={false}
            autoComplete="off"
            defaultValue={d.url || ""}
            help="An address that takes POST requests in the verdicts format. An address with no path, or one ending in /v1, gets /v1/verdicts added."
          />
          <TextField
            id="decisions-key"
            label="Key"
            type="password"
            maxLength={4096}
            autoComplete="off"
            disabled={!d.canStoreKey}
            placeholder={d.hasKey && !d.keyUnreadable ? "Saved key kept" : ""}
            help={keyHelp}
          />
          {d.hasKey && <SwitchRow id="decisions-remove-key" label="Remove the saved key" />}
        </div>
        <SwitchRow
          id="decisions-check-runs"
          label="Check research runs"
          defaultChecked={!!d.checkRuns}
          description="When a run finishes, ask whether it really tested its idea, and tell the chat when it may not have. The result shows on the project’s Experiments tab."
        />
        <SwitchRow
          id="decisions-check-tree"
          label="Check where new experiments go"
          defaultChecked={!!d.checkTree}
          description="Before a new experiment is made, ask whether it builds on its parent, and refuse it once when it may belong somewhere else."
        />
        <SwitchRow
          id="decisions-check-reports"
          label="Check research reports"
          defaultChecked={!!d.checkReports}
          description="Ask whether comparisons and causes in a research reply follow from its runs. Values a reply quotes from runs are checked either way."
        />
        <SwitchRow
          id="decisions-pick-sections"
          label="Pick sections of papers"
          defaultChecked={!!d.pickSections}
          description="When research reads a paper, ask which of its sections answer what the chat is looking for, and return those. Off, the chat gets the outline and chooses itself."
        />
        <SwitchRow
          id="decisions-check-memories"
          label="Check memories before they are kept"
          defaultChecked={!!d.checkMemories}
          description="When Memory reads a chat, ask whether each thing it would remember lasts beyond that chat, such as a person’s field, project or a way they always want answers, and keep only those. Off, Memory keeps what it picks."
        />
        <SwitchRow
          id="decisions-check-actions"
          label="Let decisions allow changes the person asked for"
          defaultChecked={!!d.checkActions}
          description="When a cluster tool would submit a job, write a new file or move one, ask whether the person asked for it in their own messages, whether it stays within that request, keeps existing data and is easy to undo, and run it without the Allow card only on a sure yes to all four. Changes that delete or replace something, and tools of other services, always ask. Off, every change asks."
        />
        <p className="text-sm text-muted-foreground" aria-live="polite">
          {result}
        </p>
        <FormError message={form.error} />
        <SaveRow>
          <Button type="button" variant="outline" size="sm" onClick={(e) => check(e.currentTarget)}>
            Check
          </Button>
          <Button type="submit" disabled={form.busy}>
            Save
          </Button>
        </SaveRow>
      </form>
    </Section>
  );
}
