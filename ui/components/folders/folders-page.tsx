"use client";

// Compute › Folders: folders on the person's computer, opened through this browser.
// Each is a connection of kind "folder" whose tools (list, read, search, and in mode
// "change" also edit, write, move, delete) the model uses in chats; this page adds
// them, opens or closes them in this tab, and sets whether their files may change.
// Chat learns only the folder's name: where it is stays in this browser.

import { useQueryClient } from "@tanstack/react-query";
import { FolderOpen, Plus } from "lucide-react";
import { useRouter } from "next/navigation";
import { useEffect, useReducer, useState } from "react";
import { toast } from "sonner";
import { usePageChrome } from "@/components/app-shell/chrome";
import { EmptyState, ErrorBox, isFeatureOff, Loading, Page, PageHeader } from "@/components/app-shell/page";
import { useChatStore } from "@/components/chat/chat-provider";
import { connectionsKey, folderConnection, isFolder, useConnections, type Connection } from "@/components/connections/connections";
import { CheckField, DangerButton, FormActions, FormDialog, FormError, Note, Pill, RadioCards, TextField, useConfirm, useSubmit } from "@/components/manage/kit";
import { Button } from "@/components/ui/button";
import { ComputeOff, ComputeTabs } from "@/components/workspace/compute";
import { api, ApiError } from "@/lib/api";
import { chatDraft } from "@/lib/chat/chat-draft";
import { setToolsDraft, toolsDraft } from "@/lib/chat/tools-draft";
import type { FoldersBridge, FolderMode } from "@/lib/folders/bridge";
import { UNSUPPORTED } from "@/lib/folders/support";
import { count } from "@/lib/format";
import { useCapabilities } from "@/lib/queries";

const MODES = [
  ["read", "Read", "List, read and search. Nothing in the folder can change."],
  ["change", "Read and change", "Also edit, create, move and delete files, each after your Allow."],
] as const;

/** Re-renders when the folders bridge changes (opened, closed, support). */
export function useFolders(): FoldersBridge {
  const store = useChatStore();
  const [, bump] = useReducer((n: number) => n + 1, 0);
  useEffect(() => store.folders.subscribe(bump), [store]);
  return store.folders;
}

const errorName = (e: unknown) => (e as { name?: string })?.name;

/**
 * The browser's folder picker, from a click: the folder picked, or null when the person
 * backed out or the browser refused (said in a toast).
 */
export async function pickFolder(folders: FoldersBridge): Promise<FileSystemDirectoryHandle | null> {
  try {
    return await folders.pick();
  } catch (e) {
    const name = errorName(e);
    if (name === "AbortError") return null;
    toast(name === "SecurityError" || name === "NotAllowedError" ? "Your browser did not allow this folder." : (e as Error).message);
    return null;
  }
}

/** The dialog after the person picked a folder: name it, and whether the model may change its files. */
export function AddFolderDialog({ picked, suggested, onClose, onAdded }: { picked: FileSystemDirectoryHandle | null; suggested?: string; onClose: () => void; onAdded?: (item: Connection) => void }) {
  const queries = useQueryClient();
  const folders = useFolders();
  const [mode, setMode] = useState<string>("read");
  // Each folder picked starts at Read.
  useEffect(() => setMode("read"), [picked]);
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    if (!picked) return;
    const name = String(form.get("folder-name") || "").trim();
    const chosen: FolderMode = mode === "change" ? "change" : "read";
    if (chosen === "change") {
      // Straight from the click: the browser asks for write access before anything else waits.
      const state = await picked.requestPermission({ mode: "readwrite" });
      if (state !== "granted") throw new Error(`Your browser did not allow changes in ${picked.name}. Choose Read, or try again.`);
    }
    const confirmActions = chosen === "change" ? form.get("folder-confirm") === "on" : true;
    let item: Connection;
    try {
      item = await api.request<Connection>("/api/connections", { method: "POST", body: { kind: "folder", name, url: "", confirmActions, options: { mode: chosen, folder: picked.name } } });
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) throw new Error(`You already have a connection named ${name}. Choose another name.`);
      throw e;
    }
    await folders.adopt({ id: item.id, name: item.name, mode: chosen, folder: picked.name }, picked);
    await queries.invalidateQueries({ queryKey: connectionsKey });
    toast(`${item.name} added. Its tools are on in your chats.`);
    if (onAdded) onAdded(item);
    else onClose();
  });
  return (
    <FormDialog open={!!picked} onOpenChange={(o) => !o && onClose()} title="Add a folder" description={picked ? `Folder picked: ${picked.name}.` : undefined}>
      <form className="grid gap-4" onSubmit={onSubmit}>
        <TextField id="folder-name" label="Name" required maxLength={40} autoComplete="off" autoFocus defaultValue={suggested || (picked ? picked.name.slice(0, 40) : "")} help="How chats and the model refer to it." />
        <RadioCards label="The model may" name="folder-mode" value={mode} onChange={setMode} options={MODES} />
        {mode === "change" && <CheckField id="folder-confirm" label="Ask before changing calls" description="Editing, creating, moving and deleting wait for your Allow. Reading never asks." defaultChecked />}
        <Note>The folder is reached only from a browser tab where you opened it: this one, now. Key files, .env files and .git are never read. Once you close every Chat tab, your browser may ask again before the folder opens.</Note>
        <FormError message={error} />
        <FormActions>
          <Button type="submit" disabled={busy}>
            Add folder
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}

/** The name, whether the model may change files, and whether changes ask first. */
export function EditFolderDialog({ folder, onClose }: { folder: Connection | null; onClose: () => void }) {
  const queries = useQueryClient();
  const folders = useFolders();
  const [mode, setMode] = useState<string | null>(null);
  const current = mode ?? (folder?.mode === "change" ? "change" : "read");
  const close = () => {
    setMode(null);
    onClose();
  };
  const { busy, error, onSubmit } = useSubmit(async (form) => {
    if (!folder) return;
    const name = String(form.get("folder-name") || "").trim();
    const chosen: FolderMode = current === "change" ? "change" : "read";
    if (chosen === "change" && folder.mode !== "change" && folders.isOpen(folder.id)) {
      // Straight from the click: the open folder gets write access before the server is told.
      try {
        await folders.allowChanges(folderConnection(folder));
      } catch {
        throw new Error(`Your browser did not allow changes in ${folder.name}.`);
      }
    }
    const confirmActions = chosen === "change" ? form.get("folder-confirm") === "on" : (folder.confirmActions ?? true);
    await api.request(`/api/connections/${encodeURIComponent(folder.id)}`, { method: "PATCH", body: { name, confirmActions, options: { mode: chosen } } });
    await queries.invalidateQueries({ queryKey: connectionsKey });
    toast(`${name} saved`);
    close();
  });
  return (
    <FormDialog open={!!folder} onOpenChange={(o) => !o && close()} title="Edit folder">
      <form className="grid gap-4" onSubmit={onSubmit}>
        <TextField id="folder-name" label="Name" required maxLength={40} autoComplete="off" defaultValue={folder?.name || ""} />
        <RadioCards label="The model may" name="folder-mode" value={current} onChange={setMode} options={MODES} />
        {current === "change" && <CheckField id="folder-confirm" label="Ask before changing calls" description="Editing, creating, moving and deleting wait for your Allow. Reading never asks." defaultChecked={folder?.confirmActions ?? true} />}
        <FormError message={error} />
        <FormActions>
          <Button type="submit" disabled={busy}>
            Save
          </Button>
        </FormActions>
      </form>
    </FormDialog>
  );
}

export function FolderCard({ c, onEdit, onRemove }: { c: Connection; onEdit: () => void; onRemove: () => void }) {
  const store = useChatStore();
  const folders = useFolders();
  const router = useRouter();
  const [busy, setBusy] = useState(false);
  const open = folders.isOpen(c.id);
  const supported = folders.support() === "ok";
  const change = c.mode === "change";
  /** Opens the folder in this tab, straight from the click; false when it did not open. */
  const openHere = async () => {
    setBusy(true);
    try {
      await folders.open(folderConnection(c));
      return true;
    } catch (e) {
      if (errorName(e) !== "AbortError") toast((e as Error).message);
      return false;
    } finally {
      setBusy(false);
    }
  };
  const useInChat = async () => {
    if (!folders.isOpen(c.id) && !(await openHere())) return;
    store.newChat();
    chatDraft.reset();
    const off = new Set(toolsDraft().off);
    off.delete(c.id);
    setToolsDraft({ off });
    router.push("/");
  };
  return (
    <article className="grid gap-3 rounded-lg border bg-card p-4">
      <div className="flex flex-wrap items-start gap-3">
        <FolderOpen className="mt-0.5 size-5 shrink-0 text-muted-foreground" />
        <div className="min-w-0 flex-1">
          <h3 className="flex flex-wrap items-center gap-1.5 text-base font-semibold">
            {c.name}
            {open ? <Pill tone="accent">Open here</Pill> : <Pill>Not open</Pill>}
            <Pill>{change ? "Read and change" : "Read"}</Pill>
          </h3>
          <p className="text-sm text-muted-foreground">{[c.folder, count(c.tools.length, "tool"), change ? (c.confirmActions ? "changes ask first" : "changes run without asking") : ""].filter(Boolean).join(" · ")}</p>
        </div>
        <div className="flex flex-wrap gap-1.5">
          <Button size="sm" disabled={busy || !supported} onClick={useInChat} aria-label={`Use ${c.name} in a chat`}>
            Use in a chat
          </Button>
          {open ? (
            <Button size="sm" variant="ghost" onClick={() => folders.close(c.id)} aria-label={`Close ${c.name}`}>
              Close
            </Button>
          ) : (
            <Button size="sm" variant="outline" disabled={busy || !supported} onClick={() => void openHere()} aria-label={`Open ${c.name}`}>
              Open
            </Button>
          )}
          <Button size="sm" variant="ghost" onClick={onEdit} aria-label={`Edit ${c.name}`}>
            Edit
          </Button>
          <DangerButton variant="ghost" onClick={onRemove} aria-label={`Remove ${c.name}`}>
            Remove
          </DangerButton>
        </div>
      </div>
    </article>
  );
}

export function FoldersPage() {
  const capabilities = useCapabilities();
  const on = !!capabilities.data?.features?.folders;
  const folders = useFolders();
  const queries = useQueryClient();
  const { data, error, isPending, refetch } = useConnections();
  const list = (data ?? []).filter(isFolder);
  const [picked, setPicked] = useState<FileSystemDirectoryHandle | null>(null);
  const [editing, setEditing] = useState<Connection | null>(null);
  const confirm = useConfirm();
  usePageChrome("Compute › Folders");
  const support = folders.support();
  const add = async () => {
    const handle = await pickFolder(folders);
    if (handle) setPicked(handle);
  };
  const remove = (c: Connection) =>
    confirm.ask({
      title: `Remove ${c.name}?`,
      text: "Chats lose its tools. The folder and its files are not touched.",
      label: "Remove",
      tone: "danger",
      action: async () => {
        await api.request(`/api/connections/${encodeURIComponent(c.id)}`, { method: "DELETE" });
        await folders.forget(c.id);
        await queries.invalidateQueries({ queryKey: connectionsKey });
        toast(`${c.name} removed`);
      },
    });
  if ((capabilities.data && !on) || isFeatureOff(error))
    return (
      <Page>
        <PageHeader title="Compute">
          <ComputeTabs />
        </PageHeader>
        <ComputeOff page="folders" />
      </Page>
    );
  const addButton = (
    <Button onClick={add} disabled={support !== "ok"}>
      <Plus /> Add folder
    </Button>
  );
  return (
    <Page>
      <PageHeader
        title="Compute"
        description="Folders on your computer, opened through this browser. In a chat the model can list, read and search the files there, and change them when you allow it. The chat keeps its workspace, its browser and its other tools."
        actions={addButton}
      >
        <ComputeTabs />
      </PageHeader>
      {support !== "ok" && <Note className="mb-4">{UNSUPPORTED[support]}</Note>}
      {error ? (
        <ErrorBox error={error} onRetry={() => refetch()} />
      ) : isPending ? (
        <Loading />
      ) : list.length === 0 ? (
        <EmptyState icon={FolderOpen} title="No folders yet" text="Pick a project folder and add it. Your browser asks you before it opens, and it refuses your whole home, Desktop, Documents or Downloads folder: pick a folder inside one of them." action={addButton} />
      ) : (
        <div className="grid gap-3">
          {list.map((c) => (
            <FolderCard key={c.id} c={c} onEdit={() => setEditing(c)} onRemove={() => remove(c)} />
          ))}
        </div>
      )}
      <AddFolderDialog picked={picked} onClose={() => setPicked(null)} />
      <EditFolderDialog folder={editing} onClose={() => setEditing(null)} />
      {confirm.element}
    </Page>
  );
}
