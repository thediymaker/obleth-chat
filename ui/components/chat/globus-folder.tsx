"use client";

// A folder on Globus as a card in a reply. The person opens folders in it, picks files
// and folders, asks about them, or sends them to another collection: a dialog finds
// the collection and the folder there, and Start transfer starts it, with no model in
// between. The transfers started this way stay under the card, each followed live.

import { ChevronRight, CornerLeftUp, File, Folder, FolderPlus, Home, Link2, LoaderCircle, Search } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { api } from "@/lib/api";
import { askAbout, crumbs, entryPath, folderCards, folderUrl, MAX_PICKED, transferItems, type FolderAnswer, type FolderEntry, type GlobusCollection, type GlobusFolder } from "@/lib/chat/globus-folder";
import { size, type GlobusNeed, type TransferRef } from "@/lib/chat/transfer-card";
import type { Message } from "@/lib/chat/types";
import { cn } from "@/lib/utils";
import { useChatStore } from "./chat-provider";
import { NeedCard, TransferCard } from "./transfer-card";

/** A folder and the way through its neighbours: only the last one asked for is shown. */
export function useFolder(start: GlobusFolder | null) {
  const [folder, setFolder] = useState(start);
  const [need, setNeed] = useState<FolderAnswer["need"] | null>(null);
  const [problem, setProblem] = useState("");
  const [busy, setBusy] = useState(false);
  const [hidden, setHidden] = useState(false);
  const turn = useRef(0);
  const ask = useCallback(async (collection: string, path: string, withHidden: boolean, after?: GlobusFolder) => {
    const mine = ++turn.current;
    setBusy(true);
    setProblem("");
    try {
      const answer = await api.request<FolderAnswer>(folderUrl(collection, path, withHidden, after ? after.offset + after.entries.length : 0));
      if (mine !== turn.current) return;
      setNeed(answer.need ?? null);
      setHidden(withHidden);
      if (answer.folder) setFolder(after ? { ...answer.folder, offset: after.offset, entries: [...after.entries, ...answer.folder.entries] } : answer.folder);
    } catch (e) {
      if (mine === turn.current) setProblem((e as Error).message);
    } finally {
      if (mine === turn.current) setBusy(false);
    }
  }, []);
  return { folder, need, problem, busy, hidden, ask };
}
type Folders = ReturnType<typeof useFolder>;

/** Makes a folder in the one shown, then opens it. */
function NewFolder({ at }: { at: Folders }) {
  const [name, setName] = useState<string | null>(null);
  const [making, setMaking] = useState(false);
  const folder = at.folder!;
  if (name === null)
    return (
      <Button variant="ghost" size="xs" onClick={() => setName("")}>
        <FolderPlus /> New folder
      </Button>
    );
  const wanted = name.trim();
  const make = async () => {
    if (!wanted || wanted.includes("/")) return;
    setMaking(true);
    try {
      const answer = await api.request<{ need?: unknown }>(`/api/globus/collections/${encodeURIComponent(folder.collection.id)}/folder`, { method: "POST", body: { path: `${folder.path}${wanted}` } });
      if (answer.need) toast("Globus needs you to sign in again before Chat can make a folder there");
      else {
        setName(null);
        await at.ask(folder.collection.id, `${folder.path}${wanted}/`, at.hidden);
      }
    } catch (e) {
      toast((e as Error).message);
    }
    setMaking(false);
  };
  return (
    <form
      className="flex items-center gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        void make();
      }}
    >
      <Input autoFocus value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === "Escape" && (e.stopPropagation(), setName(null))} aria-label="Name of the new folder" placeholder="Folder name" className="h-6 w-40 px-2 text-sm" />
      <Button type="submit" size="xs" disabled={making || !wanted || wanted.includes("/")}>
        Make
      </Button>
    </form>
  );
}

const ICON = { dir: Folder, file: File, link: Link2 };

/** A folder's entries, to open and, with `picked`, to pick from; with `onChoose`, a file is chosen by a click. */
export function Entries({ at, picked, onPick, onChoose }: { at: Folders; picked?: Set<string>; onPick?: (next: Set<string>) => void; onChoose?: (file: FolderEntry) => void }) {
  const { folder, busy, hidden, ask } = at;
  const [filter, setFilter] = useState("");
  const path = folder?.path ?? "";
  useEffect(() => setFilter(""), [path]);
  if (!folder) return null;
  const open = (to: string) => ask(folder.collection.id, to, hidden);
  const way = crumbs(folder.path);
  const words = filter.trim().toLowerCase();
  const shown = words ? folder.entries.filter((e) => e.name.toLowerCase().includes(words)) : folder.entries;
  const flip = (name: string) => {
    const next = new Set(picked);
    if (!next.delete(name)) next.add(name);
    onPick?.(next);
  };
  return (
    <div className="grid min-w-0 gap-2" aria-busy={busy}>
      <nav aria-label="Folder" className="flex min-w-0 flex-wrap items-center gap-x-0.5 font-mono text-xs">
        {way.map((crumb, i) => (
          <span key={crumb.path} className="inline-flex min-w-0 items-center gap-0.5">
            {i > 1 && <span aria-hidden="true" className="text-muted-foreground">/</span>}
            {i === way.length - 1 ? (
              <span aria-current="page" className="truncate px-0.5 text-foreground">{crumb.name}</span>
            ) : (
              <button type="button" onClick={() => open(crumb.path)} className="truncate rounded-sm px-0.5 text-muted-foreground hover:text-foreground">
                {crumb.name}
              </button>
            )}
          </span>
        ))}
        {busy && <LoaderCircle className="ml-1 size-3 animate-spin text-muted-foreground" aria-label="Opening" />}
      </nav>
      {folder.home && (
        <button type="button" onClick={() => open(folder.home!)} className="flex min-w-0 items-center gap-2 rounded-md border border-dashed px-2.5 py-1.5 text-left text-sm hover:bg-muted/50">
          <Home className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="min-w-0 truncate">
            Your folder: <span className="font-mono text-xs">{folder.home}</span>
          </span>
        </button>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Input value={filter} onChange={(e) => setFilter(e.target.value)} placeholder="Filter by name" aria-label="Filter by name" className="h-7 max-w-52 min-w-0 flex-1 px-2 text-sm" />
        <Button variant="ghost" size="xs" aria-pressed={hidden} onClick={() => ask(folder.collection.id, folder.path, !hidden)}>
          {hidden ? "Hide hidden" : "Show hidden"}
        </Button>
        <NewFolder key={folder.path} at={at} />
      </div>
      <ul className="max-h-80 overflow-y-auto rounded-md border" aria-label={`In ${folder.path}`}>
        {way.length > 1 && (
          <li className="border-b last:border-b-0">
            <button type="button" onClick={() => open(way[way.length - 2].path)} className="flex w-full items-center gap-2.5 px-2.5 py-1.5 text-left text-sm text-muted-foreground hover:bg-muted/50">
              <CornerLeftUp className="size-3.5" /> Up one folder
            </button>
          </li>
        )}
        {shown.map((entry) => {
          const Icon = ICON[entry.type] ?? File;
          const label = (
            <>
              <Icon className={cn("size-3.5 shrink-0", entry.type === "dir" ? "text-text-2" : "text-muted-foreground")} aria-hidden="true" />
              <span className="min-w-0 flex-1 truncate" title={entry.name}>{entry.name}</span>
            </>
          );
          return (
            <li key={entry.name} className="flex min-w-0 items-center gap-2.5 border-b px-2.5 text-sm last:border-b-0 hover:bg-muted/50">
              {picked && <Checkbox checked={picked.has(entry.name)} disabled={entry.type === "link"} onCheckedChange={() => flip(entry.name)} aria-label={`Pick ${entry.name}`} />}
              {entry.type === "dir" ? (
                <button type="button" onClick={() => open(entryPath(folder.path, entry))} className="flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left">
                  {label}
                  <ChevronRight className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
                </button>
              ) : onChoose && entry.type === "file" ? (
                <button type="button" onClick={() => onChoose(entry)} className="flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left">
                  {label}
                </button>
              ) : (
                <span className="flex min-w-0 flex-1 items-center gap-2 py-1.5">{label}</span>
              )}
              <span className="w-16 shrink-0 text-right font-mono text-xs text-text-2 tabular-nums">{entry.type === "file" ? size(entry.size) : ""}</span>
              <span className="w-24 shrink-0 text-right font-mono text-xs text-muted-foreground tabular-nums max-[560px]:hidden">{entry.modified.slice(0, 10)}</span>
            </li>
          );
        })}
        {!shown.length && <li className="px-2.5 py-3 text-sm text-muted-foreground">{words ? "Nothing here matches." : "This folder is empty."}</li>}
        {folder.more > 0 && (
          <li className="px-2.5 py-1.5">
            <Button variant="ghost" size="xs" disabled={busy} onClick={() => ask(folder.collection.id, folder.path, hidden, folder)}>
              Show more ({folder.more.toLocaleString()} left)
            </Button>
          </li>
        )}
      </ul>
    </div>
  );
}

export function Trouble({ at }: { at: Folders }) {
  return (
    <>
      {at.problem && <p role="alert" className="text-sm break-words text-destructive-foreground">{at.problem}</p>}
      {at.need && <NeedCard need={{ ...at.need, key: "folder" } as GlobusNeed} then="Then open the folder again." />}
    </>
  );
}

/** Finds a collection: the person's recent ones, or by name. */
export function PickCollection({ onPick }: { onPick: (c: GlobusCollection) => void }) {
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<GlobusCollection[] | null>(null);
  const [problem, setProblem] = useState("");
  useEffect(() => {
    let gone = false;
    const timer = setTimeout(
      async () => {
        try {
          const answer = await api.request<{ collections?: GlobusCollection[]; need?: unknown }>(`/api/globus/collections?${new URLSearchParams({ query: query.trim() })}`);
          if (gone) return;
          setFound(answer.collections ?? []);
          setProblem(answer.need ? "Globus needs you to sign in again. Connect again under Settings › Connections." : "");
        } catch (e) {
          if (!gone) setProblem((e as Error).message);
        }
      },
      query ? 300 : 0,
    );
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, [query]);
  return (
    <div className="grid min-w-0 gap-2">
      <div className="relative">
        <Search className="absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" aria-hidden="true" />
        <Input autoFocus value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Search collections" aria-label="Search collections" className="pl-8" />
      </div>
      <p className="text-xs text-muted-foreground">{query.trim() ? "Matching collections" : "Collections you used recently"}</p>
      <ul className="max-h-72 overflow-y-auto rounded-md border" aria-label="Collections">
        {(found ?? []).map((c) => (
          <li key={c.id} className="border-b last:border-b-0">
            <button type="button" onClick={() => onPick(c)} className="grid w-full min-w-0 gap-0.5 px-3 py-2 text-left hover:bg-muted/50">
              <span className="truncate text-sm font-medium">{c.name}</span>
              <span className="truncate text-xs text-muted-foreground">{[c.kind, c.owner, c.organization].filter(Boolean).join(" · ")}</span>
            </button>
          </li>
        ))}
        {found && !found.length && <li className="px-3 py-3 text-sm text-muted-foreground">No collections found.</li>}
        {!found && !problem && <li className="px-3 py-3 text-sm text-muted-foreground">Looking…</li>}
      </ul>
      {problem && <p role="alert" className="text-sm text-destructive-foreground">{problem}</p>}
    </div>
  );
}

/** Lays out one transfer: where the picked files go, and what happens to files already there. */
function SendDialog({ from, picked, message, onClose, onStarted }: { from: GlobusFolder; picked: FolderEntry[]; message: string; onClose: () => void; onStarted: (card: TransferRef) => void }) {
  const [to, setTo] = useState<GlobusCollection | null>(null);
  const at = useFolder(null);
  const [skip, setSkip] = useState(true);
  const [starting, setStarting] = useState(false);
  const [problem, setProblem] = useState("");
  const { ask } = at;
  const folder = to && at.folder?.collection.id === to.id ? at.folder : null;
  const same = folder?.collection.id === from.collection.id && folder.path === from.path;
  const start = async () => {
    if (!folder) return;
    setStarting(true);
    setProblem("");
    try {
      const answer = await api.request<{ card?: TransferRef & { transfer: { id: string } }; need?: unknown }>("/api/globus/transfers", {
        method: "POST",
        timeout: 90_000,
        body: {
          message,
          transfer: {
            source_collection: from.collection.id,
            destination_collection: folder.collection.id,
            items: transferItems(from.path, picked, folder.path),
            ...(skip ? { sync_level: "mtime" } : {}),
          },
        },
      });
      if (answer.card) {
        onStarted({ key: answer.card.transfer.id, connectionId: "", transfer: answer.card.transfer });
        return;
      }
      setProblem("Globus needs you to sign in again before it starts this. Open the destination folder again.");
    } catch (e) {
      setProblem((e as Error).message);
    }
    setStarting(false);
  };
  return (
    <Dialog open onOpenChange={(open) => !open && !starting && onClose()}>
      <DialogContent className="max-h-[90dvh] grid-cols-[minmax(0,1fr)] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Transfer {picked.length === 1 ? picked[0].name : `${picked.length} items`}</DialogTitle>
          <DialogDescription>
            From {from.collection.name}, <span className="font-mono text-xs break-all">{from.path}</span>. Choose where {picked.length === 1 ? "it goes" : "they go"}.
          </DialogDescription>
        </DialogHeader>
        {!to ? (
          <PickCollection
            onPick={(c) => {
              setTo(c);
              void ask(c.id, "", false);
            }}
          />
        ) : (
          <div className="grid min-w-0 gap-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <strong className="min-w-0 truncate text-sm font-medium">{to.name}</strong>
              <Button variant="ghost" size="xs" onClick={() => setTo(null)} disabled={starting}>
                Change
              </Button>
            </div>
            <Trouble at={at} />
            {folder ? <Entries at={at} /> : at.busy && <p className="text-sm text-muted-foreground">Opening…</p>}
            <label className="flex items-start gap-2 text-sm">
              <Checkbox checked={skip} onCheckedChange={(v) => setSkip(v === true)} className="mt-0.5" />
              <span>
                Copy only what is missing there or newer here
                <span className="block text-xs text-muted-foreground">Those replace files of the same name. Without this, every file is copied and replaces the one there.</span>
              </span>
            </label>
          </div>
        )}
        {same && <p className="text-sm text-amber">This is the folder they are in now. Choose another.</p>}
        {problem && <p role="alert" className="text-sm break-words text-destructive-foreground">{problem}</p>}
        <DialogFooter>
          <Button variant="outline" onClick={onClose} disabled={starting}>
            Cancel
          </Button>
          <Button onClick={start} disabled={!folder || same || starting || at.busy}>
            {starting ? "Starting…" : folder ? "Transfer to this folder" : "Transfer"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function FolderCard({ start, message, onStarted }: { start: GlobusFolder; message: string | null; onStarted: (card: TransferRef) => void }) {
  const store = useChatStore();
  const at = useFolder(start);
  const folder = at.folder!;
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [sending, setSending] = useState(false);
  useEffect(() => setPicked(new Set()), [folder.path, at.hidden]);
  const chosen = folder.entries.filter((e) => picked.has(e.name));
  const bytes = chosen.reduce((sum, e) => sum + (e.type === "file" ? e.size : 0), 0);
  const folders = chosen.filter((e) => e.type === "dir").length;
  return (
    <article className="grid min-w-0 gap-2.5 rounded-lg border bg-card px-4 py-3" data-globus-folder aria-label={`Files on ${folder.collection.name}`}>
      <div className="flex items-center gap-2 text-2xs font-medium tracking-[.08em] text-muted-foreground uppercase">
        <span className="min-w-0 flex-1 truncate">Files · Globus</span>
      </div>
      <strong className="min-w-0 truncate text-base leading-[normal] font-medium" title={folder.collection.name}>
        {folder.collection.name}
      </strong>
      <Trouble at={at} />
      <Entries at={at} picked={picked} onPick={setPicked} />
      <div className="flex min-h-8 flex-wrap items-center gap-2 text-sm text-muted-foreground">
        {chosen.length ? (
          <>
            <span className="font-mono text-xs text-text-2 tabular-nums">
              {chosen.length} picked{bytes ? ` · ${size(bytes)}` : ""}
              {folders ? ` · ${folders} folder${folders === 1 ? "" : "s"}` : ""}
            </span>
            <span className="ml-auto flex gap-2">
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  store.draft = askAbout(folder, chosen, store.draft);
                  store.emit();
                }}
              >
                Ask about {chosen.length === 1 ? "it" : "them"}
              </Button>
              <Button size="sm" disabled={!message || chosen.length > MAX_PICKED} onClick={() => setSending(true)}>
                Transfer…
              </Button>
            </span>
            {chosen.length > MAX_PICKED && <span className="basis-full text-amber">One transfer takes at most {MAX_PICKED} items. Pick the folder that holds them instead.</span>}
          </>
        ) : (
          <span>Pick files or folders to transfer them or ask about them.</span>
        )}
      </div>
      {sending && message && (
        <SendDialog
          from={folder}
          picked={chosen}
          message={message}
          onClose={() => setSending(false)}
          onStarted={(card) => {
            setSending(false);
            setPicked(new Set());
            onStarted(card);
          }}
        />
      )}
    </article>
  );
}

/** The folders a reply listed, one card for each collection, and the transfers the
 *  person started from them. */
export function FolderCards({ m }: { m: Message }) {
  const folders = folderCards(m.activity);
  const saved = m.status === "completed" && m.id ? m.id : null;
  const any = folders.length > 0;
  const [started, setStarted] = useState<TransferRef[]>([]);
  useEffect(() => {
    if (!saved || !any) return;
    let gone = false;
    api
      .request<{ cards?: { transfer: TransferRef["transfer"] }[] }>(`/api/globus/transfers?message=${encodeURIComponent(saved)}`)
      .then((answer) => {
        if (gone) return;
        const before = (answer.cards ?? []).map((c) => ({ key: c.transfer.id, connectionId: "", transfer: c.transfer }));
        setStarted((now) => [...before, ...now.filter((n) => !before.some((b) => b.key === n.key))]);
      })
      // Without them the folder still works, and Globus's own site lists every transfer.
      .catch(() => {});
    return () => {
      gone = true;
    };
  }, [saved, any]);
  if (!any) return null;
  return (
    <>
      {folders.map((folder) => (
        <FolderCard key={`${folder.collection.id}:${folder.path}`} start={folder} message={saved} onStarted={(card) => setStarted((now) => [...now.filter((n) => n.key !== card.key), card])} />
      ))}
      {started.map((item) => (
        <TransferCard key={item.key} item={item} />
      ))}
    </>
  );
}
