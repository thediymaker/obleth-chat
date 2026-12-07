"use client";

// The Paper tab's dialogs: starting a paper, saving, and choosing what to keep when
// someone else saved changes to the same lines.

import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Field, FormActions, FormDialog, FormError, RadioCards, TextField, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { api } from "@/lib/api";
import { cn } from "@/lib/utils";
import { type Conflict, LIMITS, type Paper, startPaper, type TemplateId } from "./api";

const TEMPLATES: readonly (readonly [string, string, string])[] = [
  ["article", "Plain article", "A one-column article with an abstract, four sections and a bibliography."],
  ["acm", "ACM conference paper", "acmart in sigconf, two columns, with the ACM reference format."],
  ["ieee", "IEEE conference paper", "IEEEtran in conference mode, two columns, with IEEE references."],
  ["existing", "Use files already in the project", "Pick a .tex file in the project's code as the paper's main file."],
];

export function StartPaperDialog({ open, onOpenChange, projectId, onStarted }: { open: boolean; onOpenChange: (open: boolean) => void; projectId: string; onStarted: (paper: Paper) => void }) {
  const [kind, setKind] = useState("article");
  const [main, setMain] = useState("");
  const files = useQuery({
    queryKey: ["paper-tex-files", projectId],
    queryFn: () => api.request<{ files: { path: string }[] }>(`/api/projects/${encodeURIComponent(projectId)}/code/files`),
    enabled: open && kind === "existing",
  });
  const tex = (files.data?.files || []).map((f) => f.path).filter((p) => p.toLowerCase().endsWith(".tex"));
  const { busy, error, onSubmit } = useSubmit(async (data) => {
    const title = String(data.get("paper-title") || "").trim();
    const folder = String(data.get("paper-folder") || "").trim();
    const body =
      kind === "existing"
        ? { title, main: main || tex[0] }
        : { title, template: kind as TemplateId, ...(folder ? { folder } : {}) };
    const made = await startPaper(projectId, body);
    onStarted(made.paper);
    onOpenChange(false);
  });
  return (
    <FormDialog open={open} onOpenChange={onOpenChange} title="Start a paper" description="Its files go in the project's code, where the project's chats can read and edit them too." wide>
      <form onSubmit={onSubmit} className="grid gap-4">
        <TextField id="paper-title" label="Title" defaultValue="Paper" required maxLength={LIMITS.title} />
        <Field id="paper-start" label="Start from">
          <RadioCards label="Start from" name="paper-start" value={kind} onChange={setKind} options={TEMPLATES} />
        </Field>
        {kind === "existing" ? (
          <Field id="paper-main" label="Main file" help={tex.length ? "The file that is built. Its folder becomes the paper's folder." : undefined}>
            {files.isPending ? (
              <p className="text-md text-muted-foreground">Reading the project's files…</p>
            ) : tex.length ? (
              <select id="paper-main" value={main || tex[0]} onChange={(e) => setMain(e.target.value)} className="h-9 w-full min-w-0 truncate rounded-md border border-input bg-transparent px-2 text-md">
                {tex.map((path) => (
                  <option key={path} value={path}>
                    {path}
                  </option>
                ))}
              </select>
            ) : (
              <p className="text-md text-muted-foreground">There is no .tex file in the project's code yet. Start from a template instead.</p>
            )}
          </Field>
        ) : (
          <TextField id="paper-folder" label="Folder" placeholder="paper" help="Where its files go in the project. Leave it empty for the first free one of paper, paper-2…" maxLength={200} />
        )}
        <FormError message={error} />
        <FormActions>
          <Button type="submit" disabled={busy || (kind === "existing" && !tex.length)}>
            Start the paper
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}

/** Save, and when someone else saved changes to the same lines, the choice of what
 *  to keep, in one dialog: `conflicts` switches it from the one to the other. */
export function SaveDialog({
  open,
  onOpenChange,
  paths,
  placeholder,
  onSave,
  conflicts,
  onChoose,
  onEdit,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  paths: string[];
  placeholder: string;
  onSave: (message: string) => Promise<unknown>;
  conflicts: Conflict[] | null;
  onChoose: (choices: Record<string, Choice>) => Promise<unknown>;
  onEdit: (conflict: Conflict) => Promise<unknown>;
}) {
  const list = conflicts || [];
  return (
    <FormDialog
      open={open || !!conflicts}
      onOpenChange={onOpenChange}
      title={!conflicts ? "Save to the project" : list.length === 1 ? "Someone else changed the same lines" : `${list.length} files were changed by someone else too`}
      description={
        !conflicts
          ? "Your changes become one commit on main, as you. Others see them on their next look."
          : "Nothing was saved yet. For each file, keep your version, take the saved one, or combine the two in the editor."
      }
      wide={!!conflicts}
    >
      {conflicts ? <ConflictView key={list.map((c) => c.path).join("|")} conflicts={list} onChoose={onChoose} onEdit={onEdit} close={() => onOpenChange(false)} /> : <SaveForm paths={paths} placeholder={placeholder} onSave={onSave} />}
    </FormDialog>
  );
}

function SaveForm({ paths, placeholder, onSave }: { paths: string[]; placeholder: string; onSave: (message: string) => Promise<unknown> }) {
  const { busy, error, onSubmit } = useSubmit(async (data) => {
    await onSave(String(data.get("message") || "").trim());
  });
  return (
    <form onSubmit={onSubmit} className="grid gap-4">
      <div className="grid gap-1">
        <p className="text-xs font-medium text-muted-foreground">{paths.length === 1 ? "1 file with unsaved changes" : `${paths.length} files with unsaved changes`}</p>
        <ul className="max-h-40 overflow-y-auto rounded-md border bg-muted/40 px-2 py-1">
          {paths.map((path) => (
            <li key={path} className="truncate py-0.5 font-mono text-xs" title={path}>
              {path}
            </li>
          ))}
        </ul>
      </div>
      <Field id="save-message" label="Message">
        <Input id="save-message" name="message" placeholder={placeholder} maxLength={2000} autoFocus />
      </Field>
      <FormError message={error} />
      <FormActions>
        <Button type="submit" disabled={busy || !paths.length}>
          Save
        </Button>
      </FormActions>
    </form>
  );
}

type Choice = "mine" | "theirs";

function Version({ label, text }: { label: string; text: string | null }) {
  return (
    <div className="grid min-w-0 gap-1">
      <span className="text-xs font-medium text-muted-foreground">{label}</span>
      <pre className="max-h-56 min-h-16 overflow-auto rounded-md border bg-code p-2 font-mono text-xs whitespace-pre-wrap break-words">{text ?? "This file was removed."}</pre>
    </div>
  );
}

function ConflictView({
  conflicts,
  onChoose,
  onEdit,
  close,
}: {
  conflicts: Conflict[];
  onChoose: (choices: Record<string, Choice>) => Promise<unknown>;
  onEdit: (conflict: Conflict) => Promise<unknown>;
  close: () => void;
}) {
  const [choices, setChoices] = useState<Record<string, Choice>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const all = conflicts.length > 0 && conflicts.every((c) => choices[c.path]);
  async function run(action: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="grid gap-5">
      {conflicts.map((c) => (
        <section key={c.path} className="grid min-w-0 gap-2" aria-label={c.path}>
          <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
            <h3 className="min-w-0 truncate font-mono text-md" title={c.path}>
              {c.path}
            </h3>
            <span className="text-xs text-muted-foreground">
              {c.removed ? "removed" : "changed"} by {c.by.length ? c.by.join(", ") : "someone"} since you began
            </span>
          </div>
          <div className="grid gap-2 md:grid-cols-2">
            <Version label="Your version" text={c.mine} />
            <Version label="Saved version" text={c.theirs} />
          </div>
          <div className="flex flex-wrap gap-1.5">
            {(["mine", "theirs"] as const).map((choice) => (
              <Button
                key={choice}
                size="sm"
                variant={choices[c.path] === choice ? "default" : "outline"}
                onClick={() => setChoices((all) => ({ ...all, [c.path]: choice }))}
                aria-pressed={choices[c.path] === choice}
              >
                {choice === "mine" ? "Keep mine" : "Take theirs"}
              </Button>
            ))}
            {c.merged != null && (
              <Button size="sm" variant="ghost" disabled={busy} onClick={() => run(() => onEdit(c))}>
                Edit the combined text
              </Button>
            )}
          </div>
        </section>
      ))}
      <FormError message={error} />
      <div className={cn("flex flex-wrap items-center justify-end gap-2")}>
        <Button variant="ghost" onClick={close}>
          Not now
        </Button>
        <Button disabled={!all || busy} onClick={() => run(() => onChoose(choices))}>
          Save with these choices
        </Button>
      </div>
    </div>
  );
}
