"use client";

// Administration › System › Knowledge search: the embedding model and the prefixes put
// before searches and passages. Changing any of them indexes everything again.

import { useState } from "react";
import { toast } from "sonner";
import { Dropdown, Field, FormError, Note, SaveRow, Section, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { api } from "@/lib/api";

interface Prefixes {
  queryPrefix: string;
  documentPrefix: string;
}
export interface Embedding {
  error?: string;
  chosen?: { model: string | null; queryPrefix: string | null; documentPrefix: string | null };
  defaults: Prefixes & { model: string };
  effective: Prefixes & { model: string };
  models?: string[] | null;
  prefixes?: Record<string, Prefixes>;
  index: { documents: number; pendingDocuments: number; savedItems: number; pendingSavedItems: number };
  reindexed?: boolean;
}
const n = (count: number, one: string, many = `${one}s`) => `${count} ${count === 1 ? one : many}`;
const crlf = (s: string) => s.replace(/\r\n/g, "\n");

/** A new model brings its own prefixes, unless the ones shown were changed by hand. */
export function nextPrefixes(prefixes: Embedding["prefixes"], previous: string, next: string, current: Prefixes): Prefixes {
  const before = prefixes?.[previous] || ({} as Partial<Prefixes>);
  const after = prefixes?.[next] || { queryPrefix: "", documentPrefix: "" };
  return {
    queryPrefix: crlf(current.queryPrefix) === (before.queryPrefix ?? "") ? after.queryPrefix : current.queryPrefix,
    documentPrefix: crlf(current.documentPrefix) === (before.documentPrefix ?? "") ? after.documentPrefix : current.documentPrefix,
  };
}
/** What to save: a value equal to the default follows the default (the environment's model, the model's own prefixes). */
export function embeddingBody(e: Embedding, next: Prefixes & { model: string }) {
  const pick = (value: string, fallback: string) => (value === fallback ? null : value);
  const own = e.prefixes?.[next.model] || { queryPrefix: "", documentPrefix: "" };
  return { model: pick(next.model, e.defaults.model), queryPrefix: pick(crlf(next.queryPrefix), own.queryPrefix), documentPrefix: pick(crlf(next.documentPrefix), own.documentPrefix) };
}
export const embeddingStatus = (e: Embedding) => {
  const i = e.index;
  return i.pendingDocuments || i.pendingSavedItems
    ? `Indexing again: ${n(i.pendingDocuments, "document")} of ${i.documents} and ${n(i.pendingSavedItems, "saved item")} of ${i.savedItems} still to do. Until then, search finds only what is done.`
    : `${n(i.documents, "document")} and ${n(i.savedItems, "saved item")} are indexed with ${e.effective.model}.`;
};

export function EmbeddingCard({ embedding: e, onSaved, confirm }: { embedding: Embedding; onSaved: (e: Embedding) => void; confirm: ReturnType<typeof useConfirm>["ask"] }) {
  const current = e.effective.model;
  const [model, setModel] = useState(current);
  const [prefixes, setPrefixes] = useState<Prefixes>({ queryPrefix: e.effective.queryPrefix, documentPrefix: e.effective.documentPrefix });
  const models = [...new Set([...(e.models || []), current, e.defaults.model])].sort();
  /** Any change to what makes the vectors re-indexes everything, so it is confirmed first. */
  async function save(body: ReturnType<typeof embeddingBody>, next: Prefixes & { model: string }) {
    const run = async () => {
      const r = await api.request<Embedding>("/api/admin/knowledge/embedding", { method: "PATCH", body });
      onSaved(r);
      toast(r.reindexed ? "Saved. Knowledge is being indexed again." : "Saved");
    };
    const now = e.effective;
    if (next.model === now.model && crlf(next.queryPrefix) === now.queryPrefix && crlf(next.documentPrefix) === now.documentPrefix) return run();
    confirm({
      title: "Index everything again?",
      text: `Chat will index all ${n(e.index.documents, "document")} and ${n(e.index.savedItems, "saved item")} again with ${next.model}. Vectors from the old and new settings can't be compared, so until it finishes, people's searches find only what has been redone. This can't be undone by switching back: that indexes everything again too.`,
      label: "Change and re-index",
      action: run,
    });
  }
  const form = useSubmit(async () => {
    const next = { model, ...prefixes };
    await save(embeddingBody(e, next), next);
  });
  return (
    <Section
      title="Knowledge search"
      description="Chat turns documents and saved items into vectors with an embedding model, so search can find passages by meaning."
    >
      <Note>{embeddingStatus(e)}</Note>
      <form onSubmit={form.onSubmit} className="grid gap-4">
        <Field
          id="embedding-model"
          label="Embedding model"
          help={e.models ? "Embedding models your gateway offers." : "The gateway could not list its embedding models, so only the current and default models are shown."}
        >
          <Dropdown
            id="embedding-model"
            name="embedding-model"
            value={model}
            onChange={(event) => {
              setPrefixes((old) => nextPrefixes(e.prefixes, model, event.target.value, old));
              setModel(event.target.value);
            }}
          >
            {models.map((id) => (
              <option key={id} value={id}>
                {id}
                {id === e.defaults.model ? " (default)" : ""}
              </option>
            ))}
          </Dropdown>
        </Field>
        <Field id="embedding-query" label="Search prefix" help="Put before each search. Chat fills in the prefix the model’s makers publish; change it only if the model’s documentation says otherwise.">
          <Textarea
            id="embedding-query"
            name="embedding-query"
            rows={2}
            maxLength={500}
            spellCheck={false}
            className="font-mono text-sm"
            value={prefixes.queryPrefix}
            onChange={(ev) => setPrefixes((old) => ({ ...old, queryPrefix: ev.target.value }))}
          />
        </Field>
        <Field id="embedding-document" label="Passage prefix" help="Put before each passage and saved item. Many models use none.">
          <Textarea
            id="embedding-document"
            name="embedding-document"
            rows={2}
            maxLength={500}
            spellCheck={false}
            className="font-mono text-sm"
            value={prefixes.documentPrefix}
            onChange={(ev) => setPrefixes((old) => ({ ...old, documentPrefix: ev.target.value }))}
          />
        </Field>
        <Note className="rounded-md border border-amber/40 bg-amber/10 px-3 py-2 text-amber">
          Changing the model or a prefix makes Chat index every document and saved item again: vectors from different models can’t be compared. Until that finishes, search finds only what has been redone, and a large library
          takes a while and uses the gateway’s embedding capacity.
        </Note>
        <FormError message={form.error} />
        <SaveRow>
          <Button
            type="button"
            variant="outline"
            onClick={() =>
              save({ model: null, queryPrefix: null, documentPrefix: null }, e.defaults).catch((err) => toast(err.message))
            }
          >
            Use defaults
          </Button>
          <Button type="submit" disabled={form.busy}>
            Save
          </Button>
        </SaveRow>
      </form>
    </Section>
  );
}
