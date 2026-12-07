"use client";

// Comments in the paper's margin: the open threads of the file in the order of its
// text, then those whose words have changed (kept, never dropped), then resolved ones.
// Anyone in the project may comment, reply and resolve; only the writer edits or
// deletes a comment of theirs.

import { Check, ChevronDown, ChevronRight, Ellipsis, Pencil, RotateCcw, Trash2 } from "lucide-react";
import { useState } from "react";
import { messageOf, PersonAvatar } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Textarea } from "@/components/ui/textarea";
import { ago } from "@/lib/format";
import { cn } from "@/lib/utils";
import { type Comment, LIMITS } from "./api";
import type { Thread } from "./model";

export interface NewAnchor {
  path: string;
  quote: string;
  prefix: string;
  suffix: string;
  position: number;
  line: number;
}

interface Actions {
  add: (anchor: NewAnchor, body: string) => Promise<unknown>;
  reply: (first: Comment, body: string) => Promise<unknown>;
  resolve: (first: Comment, resolved: boolean) => Promise<unknown>;
  edit: (comment: Comment, body: string) => Promise<unknown>;
  remove: (comment: Comment) => Promise<unknown>;
}

function Composer({ placeholder, submit, cancel, initial = "", label }: { placeholder: string; submit: (body: string) => Promise<unknown>; cancel?: () => void; initial?: string; label: string }) {
  const [text, setText] = useState(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function send() {
    if (!text.trim()) return;
    setBusy(true);
    setError("");
    try {
      await submit(text.trim());
      setText("");
      cancel?.();
    } catch (e) {
      setError(messageOf(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="grid gap-1.5">
      <Textarea
        value={text}
        onChange={(e) => setText(e.target.value)}
        placeholder={placeholder}
        maxLength={LIMITS.comment}
        rows={2}
        aria-label={label}
        className="min-h-14 text-md"
        autoFocus
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void send();
          if (e.key === "Escape") cancel?.();
        }}
      />
      {error && <p className="text-xs text-destructive-foreground">{error}</p>}
      <div className="flex justify-end gap-1.5">
        {cancel && (
          <Button size="sm" variant="ghost" onClick={cancel} disabled={busy}>
            Cancel
          </Button>
        )}
        <Button size="sm" onClick={send} disabled={busy || !text.trim()}>
          {label}
        </Button>
      </div>
    </div>
  );
}

function One({ comment, actions, first }: { comment: Comment; actions: Actions; first?: Comment }) {
  const [editing, setEditing] = useState(false);
  const name = comment.author?.name || "Someone";
  return (
    <div className="grid gap-1">
      <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
        <PersonAvatar name={name} size="sm" />
        <span className="min-w-0 truncate font-medium text-text-2">{name}</span>
        <span className="shrink-0">· {ago(comment.createdAt)}</span>
        {comment.editedAt && <span className="shrink-0">· edited</span>}
        {comment.mine && !editing && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button size="icon" variant="ghost" className="ml-auto size-6 shrink-0" aria-label={first ? "Change this reply" : "Change this comment"}>
                <Ellipsis className="size-3.5" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onSelect={() => setEditing(true)}>
                <Pencil /> Edit
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => actions.remove(comment)}>
                <Trash2 /> {first ? "Delete the reply" : "Delete with its replies"}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </div>
      {editing ? (
        <Composer label="Save" placeholder="Comment" initial={comment.body} submit={(body) => actions.edit(comment, body)} cancel={() => setEditing(false)} />
      ) : (
        <p className="text-md break-words whitespace-pre-wrap">{comment.body}</p>
      )}
    </div>
  );
}

function ThreadCard({ thread, actions, active, onFocus, changed }: { thread: Thread; actions: Actions; active: boolean; onFocus?: () => void; changed?: boolean }) {
  const [replying, setReplying] = useState(false);
  const { first, replies } = thread;
  const resolved = !!first.resolvedAt;
  return (
    <li
      className={cn("grid gap-2 rounded-lg border bg-card p-2.5", active && "border-line-strong bg-secondary", resolved && "opacity-75")}
      aria-label={`Comment by ${first.author?.name || "someone"}`}
    >
      {first.quote && (
        <button
          type="button"
          onClick={onFocus}
          disabled={!onFocus}
          className="flex min-w-0 items-baseline gap-2 text-left text-xs text-muted-foreground enabled:hover:text-foreground"
          title={changed ? "The text it was on has changed" : `Go to line ${thread.line ?? first.line}`}
        >
          <span className="shrink-0 font-mono text-faint">{changed ? `was L${first.line}` : `L${thread.line ?? first.line}`}</span>
          <span className={cn("min-w-0 flex-1 truncate border-l-2 pl-1.5 font-mono", changed ? "border-line-strong line-through decoration-faint" : "border-amber")}>{first.quote}</span>
        </button>
      )}
      <One comment={first} actions={actions} />
      {replies.map((r) => (
        <div key={r.id} className="border-l border-line-soft pl-2.5">
          <One comment={r} actions={actions} first={first} />
        </div>
      ))}
      {resolved && (
        <p className="text-xs text-muted-foreground">
          Resolved by {first.resolvedBy?.name || "someone"} · {ago(first.resolvedAt)}
        </p>
      )}
      {replying ? (
        <Composer label="Reply" placeholder="Reply" submit={(body) => actions.reply(first, body)} cancel={() => setReplying(false)} />
      ) : (
        <div className="flex gap-1">
          {!resolved && (
            <Button size="sm" variant="ghost" className="h-7 px-2" onClick={() => setReplying(true)}>
              Reply
            </Button>
          )}
          <Button size="sm" variant="ghost" className="h-7 px-2" onClick={() => actions.resolve(first, !resolved)}>
            {resolved ? <RotateCcw /> : <Check />} {resolved ? "Reopen" : "Resolve"}
          </Button>
        </div>
      )}
    </li>
  );
}

export function CommentsPanel({
  placed,
  changed,
  draft,
  actions,
  active,
  focus,
  cancelDraft,
  className,
  fileName,
}: {
  placed: Thread[];
  changed: Thread[];
  draft: NewAnchor | null;
  actions: Actions;
  active: string | null;
  focus: (thread: Thread) => void;
  cancelDraft: () => void;
  className?: string;
  fileName: string;
}) {
  const [showResolved, setShowResolved] = useState(false);
  const open = placed.filter((t) => !t.first.resolvedAt);
  const lost = changed.filter((t) => !t.first.resolvedAt);
  const resolved = [...placed, ...changed].filter((t) => t.first.resolvedAt);
  const empty = !draft && !open.length && !lost.length && !resolved.length;
  return (
    <section aria-label="Comments" className={cn("flex min-h-0 flex-col gap-2 overflow-y-auto", className)}>
      {draft && (
        <div className="grid gap-2 rounded-lg border border-line-strong bg-card p-2.5">
          <p className="flex min-w-0 items-baseline gap-2 text-xs text-muted-foreground">
            <span className="shrink-0 font-mono text-faint">L{draft.line}</span>
            <span className="min-w-0 flex-1 truncate border-l-2 border-amber pl-1.5 font-mono">{draft.quote}</span>
          </p>
          <Composer label="Comment" placeholder="Comment on these words" submit={(body) => actions.add(draft, body)} cancel={cancelDraft} />
        </div>
      )}
      {empty && <p className="px-1 py-2 text-xs text-muted-foreground">No comments on {fileName}. Select words in the text to comment on them.</p>}
      {open.length > 0 && (
        <ul className="grid gap-2">
          {open.map((t) => (
            <ThreadCard key={t.first.id} thread={t} actions={actions} active={active === t.first.id} onFocus={() => focus(t)} />
          ))}
        </ul>
      )}
      {lost.length > 0 && (
        <div className="grid gap-2">
          <h3 className="px-1 pt-1 text-xs font-medium text-muted-foreground">The text it was on has changed</h3>
          <ul className="grid gap-2">
            {lost.map((t) => (
              <ThreadCard key={t.first.id} thread={t} actions={actions} active={false} changed />
            ))}
          </ul>
        </div>
      )}
      {resolved.length > 0 && (
        <div className="grid gap-2">
          <button type="button" className="flex items-center gap-1 px-1 pt-1 text-xs font-medium text-muted-foreground hover:text-foreground" onClick={() => setShowResolved((v) => !v)} aria-expanded={showResolved}>
            {showResolved ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />} Resolved ({resolved.length})
          </button>
          {showResolved && (
            <ul className="grid gap-2">
              {resolved.map((t) => (
                <ThreadCard key={t.first.id} thread={t} actions={actions} active={active === t.first.id} onFocus={t.range ? () => focus(t) : undefined} changed={!t.range} />
              ))}
            </ul>
          )}
        </div>
      )}
    </section>
  );
}
